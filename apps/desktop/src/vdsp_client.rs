//! VDSP client bridge: negotiate the display protocol around the RFB stream.
//!
//! The viewer does not know which transport it is on. This bridge speaks
//! VDSP to the agent and hands the viewer a plain byte stream, so the same
//! RFB decoder runs against `/vnc` and `/vdsp`.
//!
//! Two input paths exist:
//!
//! * **Binary (phase 1)**: the viewer's RFB bytes ride WebSocket binary
//!   frames untouched. Kept while older agents only speak RFB.
//! * **Semantic**: the viewer emits [`InputBody`]s, the bridge stamps them
//!   with the live epochs and sends them as text frames. The agent already
//!   understands them, so this is the path new code should use.

use futures_util::{SinkExt, StreamExt};
use minifb::{Key, MouseButton, MouseMode, ScaleMode, Window, WindowOptions};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderValue, header::AUTHORIZATION},
};
use velink_core::remote::{RemoteSession, VncConnectionState};
use velink_vdsp::{
    ClientRelay, ControlMessage, FeedbackBody, InputBody, StreamStats, VideoFrame, modifiers,
};

use crate::remote_client::{Credentials, rejected_message};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Largest display the client is willing to decode. The agent caps this at
/// the framebuffer size, and the real size still arrives over RFB.
const MAX_WIDTH: u16 = 4096;
const MAX_HEIGHT: u16 = 2160;

/// Whether an endpoint speaks the display protocol instead of raw RFB.
pub fn is_vdsp(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .is_some_and(|path| path.ends_with("/vdsp"))
}

/// Modifier bits for the currently held keys.
fn held_modifiers(keys: &[Key]) -> u8 {
    let mut modifiers = 0;
    if keys
        .iter()
        .any(|key| matches!(key, Key::LeftShift | Key::RightShift))
    {
        modifiers |= modifiers::SHIFT;
    }
    if keys
        .iter()
        .any(|key| matches!(key, Key::LeftCtrl | Key::RightCtrl))
    {
        modifiers |= modifiers::CONTROL;
    }
    if keys
        .iter()
        .any(|key| matches!(key, Key::LeftAlt | Key::RightAlt))
    {
        modifiers |= modifiers::ALT;
    }
    if keys
        .iter()
        .any(|key| matches!(key, Key::LeftSuper | Key::RightSuper))
    {
        modifiers |= modifiers::META;
    }
    modifiers
}

/// Map a held key to the semantic `(key, code, text)` the agent expects.
///
/// `key` is the W3C `KeyboardEvent.key`, `code` the physical position and
/// `text` the printable character (which already reflects shift). Control
/// chords produce no text, so the agent falls back to the physical code.
fn key_to_semantic(key: Key, shift: bool) -> Option<(String, String, Option<String>)> {
    use Key::*;
    let letters = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    if let Some(i) = letters.iter().position(|&k| k == key) {
        let upper = (b'A' + i as u8) as char;
        let lower = (b'a' + i as u8) as char;
        let (key_char, text_char) = if shift {
            (upper, upper)
        } else {
            (lower, lower)
        };
        return Some((
            key_char.to_string(),
            format!("Key{upper}"),
            Some(text_char.to_string()),
        ));
    }
    let digits = [Key0, Key1, Key2, Key3, Key4, Key5, Key6, Key7, Key8, Key9];
    if let Some(i) = digits.iter().position(|&k| k == key) {
        let plain = (b'0' + i as u8) as char;
        let shifted = b")!@#$%^&*("[i] as char;
        let ch = if shift { shifted } else { plain };
        return Some((ch.to_string(), format!("Digit{i}"), Some(ch.to_string())));
    }
    let (key_name, code_name, text) = match key {
        Space => (" ", "Space", Some(" ".to_owned())),
        Enter | NumPadEnter => ("Enter", "Enter", None),
        Tab => ("Tab", "Tab", None),
        Backspace => ("Backspace", "Backspace", None),
        Escape => ("Escape", "Escape", None),
        Delete => ("Delete", "Delete", None),
        Insert => ("Insert", "Insert", None),
        Home => ("Home", "Home", None),
        End => ("End", "End", None),
        PageUp => ("PageUp", "PageUp", None),
        PageDown => ("PageDown", "PageDown", None),
        Left => ("ArrowLeft", "ArrowLeft", None),
        Up => ("ArrowUp", "ArrowUp", None),
        Right => ("ArrowRight", "ArrowRight", None),
        Down => ("ArrowDown", "ArrowDown", None),
        LeftShift => ("Shift", "ShiftLeft", None),
        RightShift => ("Shift", "ShiftRight", None),
        LeftCtrl => ("Control", "ControlLeft", None),
        RightCtrl => ("Control", "ControlRight", None),
        LeftAlt => ("Alt", "AltLeft", None),
        RightAlt => ("Alt", "AltRight", None),
        LeftSuper => ("Meta", "MetaLeft", None),
        RightSuper => ("Meta", "MetaRight", None),
        CapsLock => ("CapsLock", "CapsLock", None),
        F1 => ("F1", "F1", None),
        F2 => ("F2", "F2", None),
        F3 => ("F3", "F3", None),
        F4 => ("F4", "F4", None),
        F5 => ("F5", "F5", None),
        F6 => ("F6", "F6", None),
        F7 => ("F7", "F7", None),
        F8 => ("F8", "F8", None),
        F9 => ("F9", "F9", None),
        F10 => ("F10", "F10", None),
        F11 => ("F11", "F11", None),
        F12 => ("F12", "F12", None),
        Minus => (if shift { "_" } else { "-" }, "Minus", None),
        Equal => (if shift { "+" } else { "=" }, "Equal", None),
        LeftBracket => (if shift { "{" } else { "[" }, "BracketLeft", None),
        RightBracket => (if shift { "}" } else { "]" }, "BracketRight", None),
        Backslash => (if shift { "|" } else { "\\" }, "Backslash", None),
        Semicolon => (if shift { ":" } else { ";" }, "Semicolon", None),
        Apostrophe => (if shift { "\"" } else { "'" }, "Quote", None),
        Comma => (if shift { "<" } else { "," }, "Comma", None),
        Period => (if shift { ">" } else { "." }, "Period", None),
        Slash => (if shift { "?" } else { "/" }, "Slash", None),
        Backquote => (if shift { "~" } else { "`" }, "Backquote", None),
        _ => return None,
    };
    // Printable punctuation carries its character as text so the agent does
    // not have to reconstruct the layout.
    let text = text.or_else(|| {
        let mut chars = key_name.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) if !ch.is_control() => Some(ch.to_string()),
            _ => None,
        }
    });
    Some((key_name.to_owned(), code_name.to_owned(), text))
}

pub async fn bridge(
    url: &str,
    credentials: Option<Credentials>,
    stream: tokio::io::DuplexStream,
) -> Result<()> {
    let mut request = url.into_client_request()?;
    if let Some(credentials) = &credentials {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", credentials.access_token))?;
        value.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, value);
    }
    let (ws, _) = match tokio_tungstenite::connect_async(request).await {
        Ok(ok) => ok,
        Err(tungstenite::Error::Http(response))
            if matches!(response.status().as_u16(), 401 | 403) =>
        {
            let status = response.status().as_u16();
            if let Some(path) = credentials.as_ref().and_then(|c| c.token_path.as_ref()) {
                crate::auth::forget_token(path);
            }
            return Err(rejected_message(status).into());
        }
        Err(error) => return Err(error.into()),
    };
    let (mut sink, mut source) = ws.split();
    let (mut read, mut write) = tokio::io::split(stream);

    let mut client = ClientRelay::new();
    // The hello must reach the agent before any RFB byte: the agent reads it
    // as the first frame and refuses anything else.
    let hello = client.hello(MAX_WIDTH, MAX_HEIGHT)?;
    sink.send(Message::Text(hello.to_json()?.into())).await?;

    let mut buffer = vec![0u8; 64 * 1024];
    let mut awaiting_welcome = true;
    let mut stats = StreamStats::new();
    let mut stats_surface = 0u32;
    let mut stats_tick = tokio::time::interval(std::time::Duration::from_secs(2));
    loop {
        let count = tokio::select! {
            _ = stats_tick.tick() => {
                if let Some(snapshot) =
                    stats.snapshot_and_reset(std::time::Instant::now())
                {
                    let report = client.feedback(FeedbackBody::Stats {
                        surface: stats_surface,
                        fps: snapshot.fps,
                        bitrate_bps: snapshot.bitrate_bps,
                        dropped: snapshot.dropped,
                    });
                    sink.send(Message::Text(report.to_json()?.into())).await?;
                }
                continue;
            }
            count = read.read(&mut buffer) => count?,
            message = source.next() => {
                match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        let frame = VideoFrame::decode(&bytes)?;
                        let payload = client.on_video(&frame)?;
                        write.write_all(&payload).await?;
                        if frame.surface != stats_surface {
                            // A rebuilt display restarts the stream: old
                            // rates describe a surface that no longer exists.
                            stats_surface = frame.surface;
                            stats = StreamStats::new();
                        }
                        stats.observe(
                            frame.frame_id,
                            frame.payload.len(),
                            std::time::Instant::now(),
                        );
                        // Tell the agent the frame landed; a future adaptive
                        // bitrate reads these instead of flying blind.
                        let ack = client.feedback(FeedbackBody::FrameAcked {
                            surface: frame.surface,
                            frame_id: frame.frame_id,
                        });
                        sink.send(Message::Text(ack.to_json()?.into())).await?;
                    }
                    Some(Ok(Message::Text(text))) => {
                        let message = ControlMessage::from_json(text.as_str())?;
                        if awaiting_welcome {
                            awaiting_welcome = false;
                            client.accept_welcome(&message)?;
                        } else {
                            client.on_agent_text(text.as_str())?;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error.into()),
                }
                continue;
            }
        };
        if count == 0 {
            break;
        }
        let bytes = client.on_viewer_bytes(&buffer[..count]);
        sink.send(Message::Binary(bytes.into())).await?;
    }
    Ok(())
}

/// Semantic bridge: video and the RFB handshake ride the byte stream, input
/// rides text frames stamped with the live epochs.
///
/// The viewer still performs its RFB handshake over `stream` (the handshake
/// responses are forwarded as binary), but post-handshake input arrives on
/// `input` and is sent as semantic text. `serve` gets a dummy input channel
/// so its post-handshake event loop idles while real input flows here.
pub async fn bridge_semantic(
    url: &str,
    credentials: Option<Credentials>,
    stream: tokio::io::DuplexStream,
    mut input: mpsc::Receiver<InputBody>,
) -> Result<()> {
    let mut request = url.into_client_request()?;
    if let Some(credentials) = &credentials {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", credentials.access_token))?;
        value.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, value);
    }
    let (ws, _) = match tokio_tungstenite::connect_async(request).await {
        Ok(ok) => ok,
        Err(tungstenite::Error::Http(response))
            if matches!(response.status().as_u16(), 401 | 403) =>
        {
            let status = response.status().as_u16();
            if let Some(path) = credentials.as_ref().and_then(|c| c.token_path.as_ref()) {
                crate::auth::forget_token(path);
            }
            return Err(rejected_message(status).into());
        }
        Err(error) => return Err(error.into()),
    };
    let (mut sink, mut source) = ws.split();
    let (mut read, mut write) = tokio::io::split(stream);

    let mut client = ClientRelay::new();
    let hello = client.hello(MAX_WIDTH, MAX_HEIGHT)?;
    sink.send(Message::Text(hello.to_json()?.into())).await?;

    let mut buffer = vec![0u8; 64 * 1024];
    let mut awaiting_welcome = true;
    let mut stats = StreamStats::new();
    let mut stats_surface = 0u32;
    let mut stats_tick = tokio::time::interval(std::time::Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = stats_tick.tick() => {
                if let Some(snapshot) =
                    stats.snapshot_and_reset(std::time::Instant::now())
                {
                    let report = client.feedback(FeedbackBody::Stats {
                        surface: stats_surface,
                        fps: snapshot.fps,
                        bitrate_bps: snapshot.bitrate_bps,
                        dropped: snapshot.dropped,
                    });
                    sink.send(Message::Text(report.to_json()?.into())).await?;
                }
            }
            result = read.read(&mut buffer) => {
                let count: usize = result?;
                if count == 0 {
                    break;
                }
                // Handshake responses from the viewer; after the handshake
                // the viewer sends nothing here (its input flows semantically).
                let bytes = client.on_viewer_bytes(&buffer[..count]);
                sink.send(Message::Binary(bytes.into())).await?;
            }
            body = input.recv() => {
                let Some(body) = body else { break };
                let message = match body {
                    InputBody::Focus { focused } => client.focus(focused),
                    body => client.input(body),
                };
                sink.send(Message::Text(message.to_json()?.into())).await?;
            }
            message = source.next() => {
                match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        let frame = VideoFrame::decode(&bytes)?;
                        let payload = client.on_video(&frame)?;
                        write.write_all(&payload).await?;
                        if frame.surface != stats_surface {
                            // A rebuilt display restarts the stream: old
                            // rates describe a surface that no longer exists.
                            stats_surface = frame.surface;
                            stats = StreamStats::new();
                        }
                        stats.observe(
                            frame.frame_id,
                            frame.payload.len(),
                            std::time::Instant::now(),
                        );
                        // Tell the agent the frame landed; a future adaptive
                        // bitrate reads these instead of flying blind.
                        let ack = client.feedback(FeedbackBody::FrameAcked {
                            surface: frame.surface,
                            frame_id: frame.frame_id,
                        });
                        sink.send(Message::Text(ack.to_json()?.into())).await?;
                    }
                    Some(Ok(Message::Text(text))) => {
                        let message = ControlMessage::from_json(text.as_str())?;
                        if awaiting_welcome {
                            awaiting_welcome = false;
                            client.accept_welcome(&message)?;
                        } else {
                            client.on_agent_text(text.as_str())?;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error.into()),
                }
            }
        }
    }
    Ok(())
}

type ViewerState = Arc<Mutex<crate::remote_client::Shared>>;

/// Semantic viewer: the same window and framebuffer as the RFB viewer, but
/// input leaves as [`InputBody`]s instead of RFB bytes.
fn display_semantic(
    state: ViewerState,
    send: mpsc::Sender<InputBody>,
) -> std::result::Result<(), crate::remote_client::DisplayError> {
    use crate::remote_client::{DisplayError, viewer_title};
    use velink_vdsp::InputBody;

    let deadline = Instant::now() + Duration::from_secs(20);
    let (width, height) = loop {
        {
            let shared = state.lock().unwrap();
            match &shared.session.state {
                VncConnectionState::Failed(error) => return Err(error.clone().into()),
                VncConnectionState::Disconnected => {
                    return Err("remote desktop disconnected".into());
                }
                VncConnectionState::Connected { width, height } => break (*width, *height),
                _ => {}
            }
        }
        if Instant::now() > deadline {
            return Err("timed out waiting for the remote desktop".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let options = WindowOptions {
        resize: true,
        scale_mode: ScaleMode::AspectRatioStretch,
        ..WindowOptions::default()
    };
    let endpoint_label = { state.lock().unwrap().session.endpoint.clone() };
    let mut window = Window::new(
        &viewer_title(&endpoint_label, width, height),
        width as usize,
        height as usize,
        options,
    )
    .map_err(|error| DisplayError::Failed(error.to_string()))?;
    window.set_target_fps(60);
    let mut dimensions = (width, height);
    let mut titled_dimensions = dimensions;
    let mut pressed: HashMap<Key, ()> = HashMap::new();
    // RFB button mask, to derive Down/Up transitions from the held state.
    let mut buttons: u8 = 0;
    let mut pointer = (0u16, 0u16);
    let mut focused = window.is_active();
    let transmit = |body: InputBody| send.try_send(body).map_err(|e| format!("input queue: {e}"));
    // Report the initial focus so the agent knows whether input is live.
    transmit(InputBody::Focus { focused })?;
    let mut snapshot: Vec<u32> = Vec::new();
    let mut presented = u64::MAX;
    while window.is_open() {
        {
            let shared = state.lock().unwrap();
            match &shared.session.state {
                VncConnectionState::Failed(error) => return Err(error.clone().into()),
                VncConnectionState::Disconnected => {
                    return Err(DisplayError::Disconnected);
                }
                VncConnectionState::Connected { width, height } => {
                    dimensions = (*width, *height);
                    if titled_dimensions != dimensions {
                        window.set_title(&viewer_title(
                            &endpoint_label,
                            dimensions.0,
                            dimensions.1,
                        ));
                        titled_dimensions = dimensions;
                    }
                    if shared.frame.generation != presented {
                        snapshot.clear();
                        snapshot.extend_from_slice(&shared.frame.pixels);
                    }
                    if shared.frame.generation != presented {
                        presented = shared.frame.generation;
                        window
                            .update_with_buffer(
                                &snapshot,
                                dimensions.0 as usize,
                                dimensions.1 as usize,
                            )
                            .map_err(|error| DisplayError::Failed(error.to_string()))?;
                    } else {
                        window.update();
                    }
                }
                _ => window.update(),
            }
        }
        if dimensions == (0, 0) {
            continue;
        }
        // Focus handover owns an epoch: tell the agent before any key that
        // follows it.
        let active = window.is_active();
        if active != focused {
            focused = active;
            transmit(InputBody::Focus { focused })?;
            if !focused {
                pressed.clear();
                buttons = 0;
            }
        }
        let keys = if active {
            window.get_keys()
        } else {
            Vec::new()
        };
        let released: Vec<_> = pressed
            .keys()
            .copied()
            .filter(|key| !keys.contains(key))
            .collect();
        let modifiers = held_modifiers(&keys);
        for key in released {
            pressed.remove(&key);
            if let Some((key_name, code, _)) = key_to_semantic(key, false) {
                transmit(InputBody::KeyUp {
                    key: key_name,
                    code,
                    modifiers,
                })?;
            }
        }
        let shift = keys.contains(&Key::LeftShift) || keys.contains(&Key::RightShift);
        let mut keys_sorted = keys;
        keys_sorted.sort_by_key(|key| {
            !matches!(
                key,
                Key::LeftShift
                    | Key::RightShift
                    | Key::LeftCtrl
                    | Key::RightCtrl
                    | Key::LeftAlt
                    | Key::RightAlt
                    | Key::LeftSuper
                    | Key::RightSuper
            )
        });
        for key in keys_sorted {
            if pressed.contains_key(&key) {
                continue;
            }
            if let Some((key_name, code, text)) = key_to_semantic(key, shift) {
                // Modifiers include the keys already down plus the current
                // set, so a chord pressed in the same frame carries them.
                let mut held: Vec<Key> = pressed.keys().copied().collect();
                held.push(key);
                transmit(InputBody::KeyDown {
                    key: key_name,
                    code,
                    modifiers: held_modifiers(&held),
                    text,
                })?;
                pressed.insert(key, ());
            }
        }
        if !active {
            continue;
        }
        if let Some((x, y)) = window.get_mouse_pos(MouseMode::Discard) {
            let (window_width, window_height) = window.get_size();
            let scale_x = dimensions.0 as f32 / window_width.max(1) as f32;
            let scale_y = dimensions.1 as f32 / window_height.max(1) as f32;
            let x = ((x * scale_x) as u16).min(dimensions.0.saturating_sub(1));
            let y = ((y * scale_y) as u16).min(dimensions.1.saturating_sub(1));
            let mask = u8::from(window.get_mouse_down(MouseButton::Left))
                | (u8::from(window.get_mouse_down(MouseButton::Middle)) << 1)
                | (u8::from(window.get_mouse_down(MouseButton::Right)) << 2);
            // Button transitions become Down/Up; a bare move becomes Move.
            for (bit, button) in [(1u8, 1u8), (2, 2), (4, 3)] {
                let was = buttons & bit != 0;
                let is = mask & bit != 0;
                if is && !was {
                    transmit(InputBody::PointerDown {
                        x: x as f32,
                        y: y as f32,
                        button,
                    })?;
                } else if !is && was {
                    transmit(InputBody::PointerUp {
                        x: x as f32,
                        y: y as f32,
                        button,
                    })?;
                }
            }
            if (x, y) != pointer && mask == buttons {
                transmit(InputBody::PointerMove {
                    x: x as f32,
                    y: y as f32,
                })?;
            }
            buttons = mask;
            pointer = (x, y);
            if let Some((horizontal, vertical)) = window.get_scroll_wheel() {
                transmit(InputBody::Scroll {
                    x: x as f32,
                    y: y as f32,
                    dx: horizontal,
                    dy: vertical,
                })?;
            }
        }
    }
    Ok(())
}

/// Run a `/vdsp` endpoint with semantic input.
pub fn run_vdsp(
    endpoint: &str,
    credentials: Option<Credentials>,
) -> std::result::Result<(), String> {
    use crate::remote_client::{ConnectingOutcome, Shared, connecting_window, should_reconnect};

    let probe = RemoteSession::new(endpoint)?;
    if probe.is_direct_tcp() {
        return Err("direct TCP endpoints do not speak VDSP".into());
    }
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let mut retries_left = 1u8;
    loop {
        let mut session = RemoteSession::new(endpoint)?;
        session.state = VncConnectionState::Connecting;
        let state = Arc::new(Mutex::new(Shared {
            session,
            frame: crate::remote_client::Frame::default(),
        }));
        // Video/handshake bytes flow through the duplex; input flows
        // semantically. `serve` gets its own request channel for the RFB
        // update loop while real input bypasses RFB entirely.
        let (mut video_viewer, video_transport) = tokio::io::duplex(256 * 1024);
        let (semantic_send, semantic_recv) = mpsc::channel(256);
        let (req_send, req_recv) = mpsc::channel(256);
        let worker_state = state.clone();
        let credentials = credentials.clone();
        let endpoint_owned = endpoint.to_owned();
        let task = runtime.spawn(async move {
            let result = tokio::select! {
                result = crate::remote_client::serve(
                    worker_state.clone(),
                    req_recv,
                    req_send,
                    &mut video_viewer,
                    None,
                ) => result,
                result = bridge_semantic(
                    &endpoint_owned,
                    credentials,
                    video_transport,
                    semantic_recv,
                ) => result,
            };
            worker_state.lock().unwrap().session.state = match result {
                Ok(()) => VncConnectionState::Disconnected,
                Err(error) => VncConnectionState::Failed(error.to_string()),
            };
        });
        match connecting_window(endpoint, state.clone()) {
            ConnectingOutcome::Cancelled => {
                task.abort();
                return Ok(());
            }
            ConnectingOutcome::Failed(error) => {
                task.abort();
                return Err(error);
            }
            ConnectingOutcome::Ready => {}
        }
        let result = display_semantic(state, semantic_send);
        task.abort();
        if !should_reconnect(&result, retries_left) {
            return result.map_err(|error| error.message());
        }
        retries_left -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_vdsp_path_selects_the_display_protocol() {
        assert!(is_vdsp("ws://127.0.0.1:8080/vdsp"));
        assert!(is_vdsp("wss://remote.example/vdsp"));
        assert!(is_vdsp("ws://host/vdsp?session=1"));
        assert!(!is_vdsp("ws://127.0.0.1:8080/vnc"));
        assert!(!is_vdsp("vnc://127.0.0.1:5900"));
        assert!(!is_vdsp("ws://host/notvdsp"));
    }

    #[test]
    fn letters_map_to_their_physical_codes_with_shifted_text() {
        assert_eq!(
            key_to_semantic(Key::A, false),
            Some(("a".to_owned(), "KeyA".to_owned(), Some("a".to_owned())))
        );
        assert_eq!(
            key_to_semantic(Key::A, true),
            Some(("A".to_owned(), "KeyA".to_owned(), Some("A".to_owned())))
        );
        assert_eq!(
            key_to_semantic(Key::Z, false),
            Some(("z".to_owned(), "KeyZ".to_owned(), Some("z".to_owned())))
        );
    }

    #[test]
    fn digits_follow_the_number_row() {
        assert_eq!(
            key_to_semantic(Key::Key1, false),
            Some(("1".to_owned(), "Digit1".to_owned(), Some("1".to_owned())))
        );
        assert_eq!(
            key_to_semantic(Key::Key1, true),
            Some(("!".to_owned(), "Digit1".to_owned(), Some("!".to_owned())))
        );
    }

    #[test]
    fn named_keys_carry_no_text() {
        assert_eq!(
            key_to_semantic(Key::Enter, false),
            Some(("Enter".to_owned(), "Enter".to_owned(), None))
        );
        assert_eq!(
            key_to_semantic(Key::Escape, false),
            Some(("Escape".to_owned(), "Escape".to_owned(), None))
        );
        assert_eq!(
            key_to_semantic(Key::F1, false),
            Some(("F1".to_owned(), "F1".to_owned(), None))
        );
        assert_eq!(
            key_to_semantic(Key::Space, false),
            Some((" ".to_owned(), "Space".to_owned(), Some(" ".to_owned())))
        );
    }

    #[test]
    fn modifiers_combine() {
        assert_eq!(held_modifiers(&[]), 0);
        assert_eq!(held_modifiers(&[Key::LeftShift]), modifiers::SHIFT);
        assert_eq!(held_modifiers(&[Key::LeftCtrl, Key::A]), modifiers::CONTROL);
        assert_eq!(
            held_modifiers(&[Key::LeftShift, Key::LeftAlt, Key::LeftSuper]),
            modifiers::SHIFT | modifiers::ALT | modifiers::META
        );
    }

    #[test]
    fn everything_the_viewer_sends_is_understood_by_the_agent() {
        // The viewer mapping and the agent keysym table are in different
        // crates; this roundtrip keeps them from drifting apart.
        use velink_vdsp::rfb;
        let cases = [
            (Key::A, false, 0),
            (Key::A, true, modifiers::SHIFT),
            (Key::Z, false, 0),
            (Key::Key1, false, 0),
            (Key::Key1, true, modifiers::SHIFT),
            (Key::Key0, true, modifiers::SHIFT),
            (Key::Minus, false, 0),
            (Key::Minus, true, modifiers::SHIFT),
            (Key::Slash, true, modifiers::SHIFT),
            (Key::Space, false, 0),
            (Key::Enter, false, 0),
            (Key::Escape, false, 0),
            (Key::Left, false, 0),
            (Key::F1, false, 0),
            (Key::F12, false, 0),
        ];
        for (key, shift, mods) in cases {
            let (name, code, text) = key_to_semantic(key, shift)
                .unwrap_or_else(|| panic!("{key:?} (shift={shift}) must map"));
            assert!(
                rfb::keysym(&name, &code, mods, text.as_deref()).is_some(),
                "{key:?} (shift={shift}) produced ({name}, {code}, {text:?}) the agent rejects"
            );
        }
        // A control chord carries no text; the physical code still resolves.
        let (name, code, text) = key_to_semantic(Key::A, false).unwrap();
        assert_eq!(text, Some("a".to_owned()));
        assert!(rfb::keysym(&name, &code, modifiers::CONTROL, None).is_some());
    }
}
