//! Wire protocol between the Velink shell and the virtual Wayland compositor.
//!
//! Messages are a JSON header followed by an optional binary payload:
//!
//! ```text
//! u32 header_len (big endian) | JSON header | u32 payload_len (big endian) | payload
//! ```
//!
//! The payload is only used for pixel data. Keeping it out of JSON avoids the
//! base64 and parse cost of transferring frames as text.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

/// Upper bound for the JSON header.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Upper bound for a single frame payload (256 MiB).
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Browser {
    Firefox,
    Chromium,
}

/// Lifecycle of one touch contact.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchPhase {
    Down,
    Motion,
    Up,
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Argb8888,
    Xrgb8888,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    /// Launch request that produced this window, when known.
    pub launch: Option<u64>,
    pub title: String,
    pub width: u32,
    pub height: u32,
    /// Incremented for every committed frame.
    pub generation: u64,
    pub mapped: bool,
    /// Parent window for popups.
    pub parent: Option<u64>,
    /// Popup offset relative to the parent window's top-left.
    pub x: i32,
    pub y: i32,
    pub popup: bool,
    /// An xdg_popup grab is active (menus take keyboard focus).
    pub grabbed: bool,
    /// The toplevel is a dialog transient for `parent` (xdg-dialog aware apps
    /// or any plain child toplevel). Dialogs are not tabs.
    #[serde(default)]
    pub dialog: bool,
    /// The dialog asked to be modal: input goes to it until it closes.
    #[serde(default)]
    pub modal: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub struct FrameHeader {
    pub window: u64,
    pub generation: u64,
    /// Full surface size.
    pub width: u32,
    pub height: u32,
    /// Row stride of the client buffer (not of the payload).
    pub stride: u32,
    pub format: PixelFormat,
    /// Damaged region inside the surface. The payload holds only this
    /// tightly packed region (`region_width * 4` bytes per row).
    #[serde(default)]
    pub region_x: u32,
    #[serde(default)]
    pub region_y: u32,
    #[serde(default)]
    pub region_width: u32,
    #[serde(default)]
    pub region_height: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub header: FrameHeader,
    pub data: Vec<u8>,
}

impl Frame {
    /// Convert SHM ARGB8888/XRGB8888 bytes to opaque RGBA for the shell.
    ///
    /// Browser toplevels are opaque, so alpha is forced to 255. Converting
    /// instead of uploading ARGB avoids premultiplication artifacts in egui.
    /// The returned image covers `region_width × region_height` pixels; an
    /// all-zero region means a full frame (older peers).
    pub fn to_rgba_opaque(&self) -> Option<Vec<u8>> {
        let (region_x, region_y, region_width, region_height) = self.header.region();
        let width = self.header.width as usize;
        let height = self.header.height as usize;
        if width == 0
            || height == 0
            || region_x + region_width > width
            || region_y + region_height > height
            || region_width == 0
            || region_height == 0
        {
            return None;
        }
        let row_bytes = region_width * 4;
        if self.data.len() < row_bytes.checked_mul(region_height)? {
            return None;
        }
        let mut rgba = vec![255_u8; region_width * region_height * 4];
        for y in 0..region_height {
            let row = &self.data[y * row_bytes..y * row_bytes + row_bytes];
            for x in 0..region_width {
                let pixel = &row[x * 4..x * 4 + 4];
                let out = &mut rgba[(y * region_width + x) * 4..(y * region_width + x) * 4 + 4];
                out[0] = pixel[2];
                out[1] = pixel[1];
                out[2] = pixel[0];
                out[3] = 255;
            }
        }
        Some(rgba)
    }
}

impl FrameHeader {
    /// Damage region, falling back to the whole surface for legacy frames.
    pub fn region(&self) -> (usize, usize, usize, usize) {
        if self.region_width == 0 || self.region_height == 0 {
            (0, 0, self.width as usize, self.height as usize)
        } else {
            (
                self.region_x as usize,
                self.region_y as usize,
                self.region_width as usize,
                self.region_height as usize,
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    ListWindows,
    Launch {
        browser: Browser,
        url: String,
        /// Open a private/incognito window.
        #[serde(default)]
        private: bool,
        /// Open a chromeless fullscreen (kiosk) window (EB-11).
        #[serde(default)]
        kiosk: bool,
    },
    /// Start an OCI application from a pinned image. The image must carry a
    /// `repository@sha256:<hex>` digest; the compositor rejects anything else.
    /// The new window binds to the returned launch ID like a browser launch.
    LaunchContainer {
        application: String,
        image: String,
        command: Vec<String>,
    },
    /// Start a trusted host GUI command on the virtual display. The command
    /// runs with the compositor's WAYLAND_DISPLAY and appears as a normal
    /// window/tab. This is not an isolation boundary. Environment entries
    /// travel with the request because the compositor spawns the process;
    /// values are resolved by the sender (see spec.env).
    LaunchHost {
        application: String,
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// Launch an application declared by a workspace definition. The
    /// compositor loads the manifest, resolves env/mounts, and starts the
    /// right runtime (host GUI, browser, or container) on the virtual display.
    LaunchEnvironment {
        environment: String,
        application: String,
    },
    /// IME composition result for a window. The compositor forwards it
    /// through the text-input protocol; windows without a text input
    /// ignore it.
    Text {
        window: u64,
        text: String,
    },
    /// IME preedit (uncommitted composition). `cursor` is a byte offset
    /// into `text` where the cursor sits.
    Preedit {
        window: u64,
        text: String,
        cursor: u32,
    },
    GetFrame {
        window: u64,
        /// Ask for the last full-surface frame instead of the latest
        /// damaged region. Shells use this when they have no texture yet.
        #[serde(default)]
        full: bool,
    },
    /// Tell the compositor which windows are on screen. Hidden windows keep
    /// their last frame but stop receiving frame callbacks and new copies.
    SetVisible {
        windows: Vec<u64>,
    },
    Resize {
        window: u64,
        width: u32,
        height: u32,
    },
    CloseWindow {
        window: u64,
    },
    /// Freeze the application behind a window (SS-04). The compositor keeps
    /// the window and its last frame; the runtime pauses the process.
    Suspend {
        window: u64,
    },
    /// Thaw a window suspended with `Suspend` (SS-05).
    Resume {
        window: u64,
    },
    Focus {
        window: u64,
    },
    Key {
        window: u64,
        /// Linux evdev keycode (KEY_A = 30).
        keycode: u32,
        pressed: bool,
    },
    PointerMotion {
        window: u64,
        x: f64,
        y: f64,
    },
    PointerButton {
        window: u64,
        /// Linux evdev button code (BTN_LEFT = 0x110).
        button: u32,
        pressed: bool,
        x: f64,
        y: f64,
    },
    PointerAxis {
        window: u64,
        x: f64,
        y: f64,
        vertical: f64,
        horizontal: f64,
    },
    /// Touch contact for a window. `slot` is stable from down to up.
    Touch {
        window: u64,
        slot: u32,
        phase: TouchPhase,
        x: f64,
        y: f64,
    },
    PointerLeave {
        window: u64,
    },
    /// Replace the compositor-owned clipboard selection. The text is sent as
    /// the binary payload, not in the JSON header.
    SetClipboard,
    /// Read the most recent text copied by a client. The text is returned as
    /// the binary payload.
    GetClipboard,
    /// Read the `ask` export waiting for shell approval, if any. Metadata
    /// only (the text stays in the compositor until approved).
    GetPendingExport,
    /// Approve (`approve: true`, publishes to the host clipboard) or deny
    /// (`false`, drops) the pending `ask` export. Answers whether anything
    /// was pending.
    ResolvePendingExport {
        approve: bool,
    },
    /// Current pointer cursor name (W3C cursor name).
    GetCursor,
    /// Stop every owned application and exit the compositor. The server
    /// answers `Ok` before shutting down when the client is still listening;
    /// fire-and-forget senders must not wait for it (see `Client::shutdown`).
    Shutdown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Windows {
        windows: Vec<WindowInfo>,
    },
    Frame {
        frame: FrameHeader,
    },
    Launched {
        launch: u64,
    },
    Clipboard {
        generation: u64,
    },
    PendingExport {
        app: String,
        bytes: u64,
        age_secs: u64,
    },
    NoPendingExport,
    ResolvedExport {
        had_pending: bool,
    },
    Cursor {
        name: String,
    },
    Ok,
    Error {
        message: String,
    },
}

pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    payload: &[u8],
) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "payload exceeds protocol limit",
        ));
    }
    let header = serde_json::to_vec(value).map_err(io::Error::other)?;
    if header.is_empty() || header.len() > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "header exceeds protocol limit",
        ));
    }
    writer.write_all(&(header.len() as u32).to_be_bytes())?;
    writer.write_all(&header)?;
    writer.write_all(&(payload.len() as u32).to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

pub fn read_message<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<(T, Vec<u8>)> {
    let header_len = read_u32(reader)? as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid header length",
        ));
    }
    let mut header = vec![0_u8; header_len];
    reader.read_exact(&mut header)?;
    let value = serde_json::from_slice(&header).map_err(io::Error::other)?;
    let payload_len = read_u32(reader)? as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "payload exceeds protocol limit",
        ));
    }
    let mut payload = vec![0_u8; payload_len];
    reader.read_exact(&mut payload)?;
    Ok((value, payload))
}

fn read_u32<R: Read>(reader: &mut R) -> io::Result<u32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

/// Blocking client for the compositor socket.
pub struct Client {
    stream: UnixStream,
}

impl Client {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Self { stream })
    }

    pub fn request(&mut self, request: &Request) -> io::Result<Response> {
        let (response, payload) = self.request_with_payload(request)?;
        if !payload.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected payload in response",
            ));
        }
        Ok(response)
    }

    pub fn request_with_payload(&mut self, request: &Request) -> io::Result<(Response, Vec<u8>)> {
        write_message(&mut self.stream, request, &[])?;
        read_message(&mut self.stream)
    }

    /// Send several control requests and wait for their responses.
    ///
    /// Input events are batched per frame to keep pointer motion from costing
    /// one socket round trip per event.
    pub fn batch(&mut self, requests: &[Request]) -> io::Result<()> {
        for request in requests {
            write_message(&mut self.stream, request, &[])?;
        }
        for _ in requests {
            let (response, payload) = read_message::<_, Response>(&mut self.stream)?;
            if !payload.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected payload in response",
                ));
            }
            if let Response::Error { message } = response {
                return Err(io::Error::other(message));
            }
        }
        Ok(())
    }

    pub fn list_windows(&mut self) -> io::Result<Vec<WindowInfo>> {
        match self.request(&Request::ListWindows)? {
            Response::Windows { windows } => Ok(windows),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    pub fn launch(&mut self, browser: Browser, url: &str) -> io::Result<u64> {
        self.launch_with(browser, url, false, false)
    }

    /// Start a private/incognito window on the virtual display.
    pub fn launch_private(&mut self, browser: Browser, url: &str) -> io::Result<u64> {
        self.launch_with(browser, url, true, false)
    }

    /// Start a chromeless fullscreen (kiosk) window on the virtual display.
    pub fn launch_kiosk(&mut self, browser: Browser, url: &str) -> io::Result<u64> {
        self.launch_with(browser, url, false, true)
    }

    fn launch_with(
        &mut self,
        browser: Browser,
        url: &str,
        private: bool,
        kiosk: bool,
    ) -> io::Result<u64> {
        match self.request(&Request::Launch {
            browser,
            url: url.to_owned(),
            private,
            kiosk,
        })? {
            Response::Launched { launch } => Ok(launch),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// Start a host GUI command on the compositor's virtual display.
    pub fn launch_host(
        &mut self,
        application: &str,
        program: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> io::Result<u64> {
        match self.request(&Request::LaunchHost {
            application: application.to_owned(),
            program: program.to_owned(),
            args: args.to_vec(),
            env: env.to_vec(),
        })? {
            Response::Launched { launch } => Ok(launch),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// Launch an application declared by an environment definition.
    pub fn launch_environment(&mut self, environment: &str, application: &str) -> io::Result<u64> {
        match self.request(&Request::LaunchEnvironment {
            environment: environment.to_owned(),
            application: application.to_owned(),
        })? {
            Response::Launched { launch } => Ok(launch),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// Fetch the latest committed frame, or `None` if the window is gone.
    ///
    /// The frame usually carries only the region the client damaged; see
    /// [`Self::frame_full`] for a whole surface.
    pub fn frame(&mut self, window: u64) -> io::Result<Option<Frame>> {
        self.fetch_frame(window, false)
    }

    /// Fetch the last full-surface frame. Use this when there is no existing
    /// texture to apply a partial frame onto.
    pub fn frame_full(&mut self, window: u64) -> io::Result<Option<Frame>> {
        self.fetch_frame(window, true)
    }

    fn fetch_frame(&mut self, window: u64, full: bool) -> io::Result<Option<Frame>> {
        let (response, payload) = self.request_with_payload(&Request::GetFrame { window, full })?;
        match response {
            Response::Frame { frame } => {
                let (_, _, region_width, region_height) = frame.region();
                let expected = region_width
                    .checked_mul(region_height)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
                if payload.len() != expected {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "frame payload size mismatch",
                    ));
                }
                Ok(Some(Frame {
                    header: frame,
                    data: payload,
                }))
            }
            Response::Error { message } => {
                if message == "unknown window" {
                    Ok(None)
                } else {
                    Err(io::Error::other(message))
                }
            }
            other => Err(unexpected(&other)),
        }
    }

    /// Replace the set of windows currently on screen.
    pub fn set_visible(&mut self, windows: &[u64]) -> io::Result<()> {
        expect_ok(self.request(&Request::SetVisible {
            windows: windows.to_vec(),
        })?)
    }

    pub fn resize(&mut self, window: u64, width: u32, height: u32) -> io::Result<()> {
        expect_ok(self.request(&Request::Resize {
            window,
            width,
            height,
        })?)
    }

    pub fn close_window(&mut self, window: u64) -> io::Result<()> {
        expect_ok(self.request(&Request::CloseWindow { window })?)
    }

    /// Freeze the application behind `window` (SS-04).
    pub fn suspend(&mut self, window: u64) -> io::Result<()> {
        expect_ok(self.request(&Request::Suspend { window })?)
    }

    /// Thaw a window frozen with [`Client::suspend`] (SS-05).
    pub fn resume(&mut self, window: u64) -> io::Result<()> {
        expect_ok(self.request(&Request::Resume { window })?)
    }

    pub fn set_clipboard(&mut self, text: &str) -> io::Result<()> {
        write_message(&mut self.stream, &Request::SetClipboard, text.as_bytes())?;
        let (response, payload) = read_message::<_, Response>(&mut self.stream)?;
        if !payload.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected payload in response",
            ));
        }
        expect_ok(response)
    }

    /// Latest text copied by a client, with a generation that only increases.
    pub fn clipboard(&mut self) -> io::Result<(u64, String)> {
        let (response, payload) = self.request_with_payload(&Request::GetClipboard)?;
        match response {
            Response::Clipboard { generation } => {
                Ok((generation, String::from_utf8_lossy(&payload).into_owned()))
            }
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// The `ask` export waiting for approval, if any: application, byte
    /// count and age in seconds. The text itself is never exposed here.
    pub fn pending_export(&mut self) -> io::Result<Option<(String, u64, u64)>> {
        match self.request(&Request::GetPendingExport)? {
            Response::PendingExport {
                app,
                bytes,
                age_secs,
            } => Ok(Some((app, bytes, age_secs))),
            Response::NoPendingExport => Ok(None),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// Approve (publishes to the host clipboard) or deny (drops) the
    /// pending `ask` export. Returns whether anything was pending.
    pub fn resolve_export(&mut self, approve: bool) -> io::Result<bool> {
        match self.request(&Request::ResolvePendingExport { approve })? {
            Response::ResolvedExport { had_pending } => Ok(had_pending),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    pub fn cursor(&mut self) -> io::Result<String> {
        match self.request(&Request::GetCursor)? {
            Response::Cursor { name } => Ok(name),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(unexpected(&other)),
        }
    }

    /// Ask the compositor to stop its runtimes and exit, without waiting
    /// for the answer. The server processes the request even if this end
    /// disconnects first, so shutdown never blocks the caller. Used when
    /// tearing down an owned compositor whose event loop may be wedged.
    pub fn shutdown(&mut self) -> io::Result<()> {
        write_message(&mut self.stream, &Request::Shutdown, &[])
    }
}

fn expect_ok(response: Response) -> io::Result<()> {
    match response {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(io::Error::other(message)),
        other => Err(unexpected(&other)),
    }
}

fn unexpected(response: &Response) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected response: {response:?}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn text_and_preedit_round_trip() {
        for request in [
            Request::Text {
                window: 4,
                text: "こんにちは".into(),
            },
            Request::Preedit {
                window: 4,
                text: "こん".into(),
                cursor: 6,
            },
        ] {
            let mut bytes = Vec::new();
            write_message(&mut bytes, &request, &[]).unwrap();
            let (decoded, payload): (Request, Vec<u8>) =
                read_message(&mut Cursor::new(bytes)).unwrap();
            assert_eq!(decoded, request);
            assert!(payload.is_empty());
        }
    }

    #[test]
    fn container_launches_round_trip() {
        let request = Request::LaunchContainer {
            application: "editor".into(),
            image: "example.com/editor@sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
            command: vec!["/bin/editor".into()],
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn environment_launches_round_trip() {
        let request = Request::LaunchEnvironment {
            environment: "/tmp/env".into(),
            application: "editor".into(),
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn host_launches_round_trip() {
        let request = Request::LaunchHost {
            application: "terminal".into(),
            program: "weston-terminal".into(),
            args: vec!["--font-size=12".into()],
            env: vec![("LOG_LEVEL".into(), "debug".into())],
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn messages_round_trip_without_payload() {
        let request = Request::Launch {
            browser: Browser::Firefox,
            url: "https://example.com".into(),
            private: false,
            kiosk: false,
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn touch_events_round_trip() {
        let request = Request::Touch {
            window: 3,
            slot: 1,
            phase: TouchPhase::Down,
            x: 12.5,
            y: 8.0,
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn kiosk_launches_round_trip() {
        let request = Request::Launch {
            browser: Browser::Firefox,
            url: "https://example.com".into(),
            private: false,
            kiosk: true,
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
        // Senders that predate the kiosk flag still decode: it defaults off.
        let legacy = r#"{"type":"launch","browser":"firefox","url":"https://example.com"}"#;
        let decoded: Request = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            decoded,
            Request::Launch {
                browser: Browser::Firefox,
                url: "https://example.com".into(),
                private: false,
                kiosk: false,
            }
        );
    }

    #[test]
    fn private_launches_round_trip() {
        let request = Request::Launch {
            browser: Browser::Chromium,
            url: "about:blank".into(),
            private: true,
            kiosk: false,
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn frame_payload_round_trips() {
        let header = FrameHeader {
            window: 3,
            generation: 9,
            width: 2,
            height: 1,
            stride: 8,
            format: PixelFormat::Xrgb8888,
            region_x: 0,
            region_y: 0,
            region_width: 2,
            region_height: 1,
        };
        let payload = vec![1, 2, 3, 255, 4, 5, 6, 255];
        let mut bytes = Vec::new();
        write_message(&mut bytes, &Response::Frame { frame: header }, &payload).unwrap();
        let (decoded, decoded_payload): (Response, Vec<u8>) =
            read_message(&mut Cursor::new(bytes)).unwrap();
        assert!(matches!(decoded, Response::Frame { .. }));
        assert_eq!(decoded_payload, payload);
    }

    #[test]
    fn oversized_headers_are_rejected() {
        let mut bytes = ((MAX_HEADER_BYTES + 1) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&[0_u8; 8]);
        let result: io::Result<(Request, Vec<u8>)> = read_message(&mut Cursor::new(bytes));
        assert!(result.is_err());
    }

    #[test]
    fn argb_is_converted_to_opaque_rgba() {
        let frame = Frame {
            header: FrameHeader {
                window: 1,
                generation: 1,
                width: 2,
                height: 1,
                stride: 8,
                format: PixelFormat::Argb8888,
                region_x: 0,
                region_y: 0,
                region_width: 2,
                region_height: 1,
            },
            // B, G, R, A
            data: vec![10, 20, 30, 255, 40, 50, 60, 128],
        };
        let rgba = frame.to_rgba_opaque().unwrap();
        assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn partial_frames_convert_only_the_region() {
        let frame = Frame {
            header: FrameHeader {
                window: 1,
                generation: 2,
                width: 4,
                height: 3,
                stride: 16,
                format: PixelFormat::Xrgb8888,
                region_x: 1,
                region_y: 1,
                region_width: 2,
                region_height: 1,
            },
            // Two pixels of the damaged row: B, G, R, A
            data: vec![10, 20, 30, 0, 40, 50, 60, 0],
        };
        assert_eq!(frame.header.region(), (1, 1, 2, 1));
        let rgba = frame.to_rgba_opaque().unwrap();
        assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        let frame = Frame {
            header: FrameHeader {
                window: 1,
                generation: 1,
                width: 4,
                height: 4,
                stride: 16,
                format: PixelFormat::Xrgb8888,
                region_x: 0,
                region_y: 0,
                region_width: 4,
                region_height: 4,
            },
            data: vec![0; 8],
        };
        assert!(frame.to_rgba_opaque().is_none());
    }

    #[test]
    fn client_round_trips_window_list_over_unix_socket() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(payload.is_empty());
            assert!(matches!(request, Request::ListWindows));
            let response = Response::Windows {
                windows: vec![WindowInfo {
                    id: 7,
                    launch: None,
                    title: "Example".into(),
                    width: 800,
                    height: 600,
                    generation: 3,
                    mapped: true,
                    parent: None,
                    x: 0,
                    y: 0,
                    popup: false,
                    grabbed: false,
                    dialog: false,
                    modal: false,
                }],
            };
            write_message(&mut stream, &response, &[]).unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        let windows = client.list_windows().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, 7);
        server.join().unwrap();
    }

    #[test]
    fn client_receives_frame_payload() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("frame.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(
                request,
                Request::GetFrame {
                    window: 4,
                    full: false
                }
            ));
            let header = FrameHeader {
                window: 4,
                generation: 2,
                width: 1,
                height: 1,
                stride: 4,
                format: PixelFormat::Xrgb8888,
                region_x: 0,
                region_y: 0,
                region_width: 1,
                region_height: 1,
            };
            write_message(
                &mut stream,
                &Response::Frame { frame: header },
                &[1, 2, 3, 255],
            )
            .unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        let frame = client.frame(4).unwrap().unwrap();
        assert_eq!(frame.header.generation, 2);
        assert_eq!(frame.data, vec![1, 2, 3, 255]);
        server.join().unwrap();
    }

    #[test]
    fn pointer_input_round_trips() {
        let request = Request::PointerAxis {
            window: 2,
            x: 12.5,
            y: 8.25,
            vertical: -15.0,
            horizontal: 0.0,
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &request, &[]).unwrap();
        let (decoded, payload): (Request, Vec<u8>) = read_message(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(decoded, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn client_batches_requests() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("batch.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for expected in 0..2 {
                let (request, payload): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
                assert!(payload.is_empty());
                match (expected, request) {
                    (0, Request::Focus { window: 5 }) => {}
                    (
                        1,
                        Request::Key {
                            keycode: 30,
                            pressed: true,
                            ..
                        },
                    ) => {}
                    (_, other) => panic!("unexpected request: {other:?}"),
                }
                write_message(&mut stream, &Response::Ok, &[]).unwrap();
            }
        });

        let mut client = Client::connect(&path).unwrap();
        client
            .batch(&[
                Request::Focus { window: 5 },
                Request::Key {
                    window: 5,
                    keycode: 30,
                    pressed: true,
                },
            ])
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn suspend_and_resume_carry_the_window_id() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("suspend.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for expected in 0..2 {
                let (request, payload): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
                assert!(payload.is_empty());
                match (expected, request) {
                    (0, Request::Suspend { window: 42 }) => {}
                    (1, Request::Resume { window: 42 }) => {}
                    (_, other) => panic!("unexpected request: {other:?}"),
                }
                write_message(&mut stream, &Response::Ok, &[]).unwrap();
            }
        });

        let mut client = Client::connect(&path).unwrap();
        client.suspend(42).unwrap();
        client.resume(42).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn suspend_failure_surfaces_as_an_error() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("suspend-error.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(request, Request::Suspend { window: 9 }));
            write_message(
                &mut stream,
                &Response::Error {
                    message: "window 9 has no application process".to_owned(),
                },
                &[],
            )
            .unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        let error = client.suspend(9).unwrap_err();
        assert!(error.to_string().contains("no application process"));
        server.join().unwrap();
    }

    #[test]
    fn clipboard_text_is_sent_as_a_payload() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clipboard.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, payload): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(request, Request::SetClipboard));
            assert_eq!(String::from_utf8(payload).unwrap(), "hello");
            write_message(&mut stream, &Response::Ok, &[]).unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        client.set_clipboard("hello").unwrap();
        server.join().unwrap();
    }

    #[test]
    fn client_reads_clipboard_text() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clipboard-read.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(request, Request::GetClipboard));
            write_message(
                &mut stream,
                &Response::Clipboard { generation: 7 },
                b"hello",
            )
            .unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        assert_eq!(client.clipboard().unwrap(), (7, "hello".to_owned()));
        server.join().unwrap();
    }

    #[test]
    fn pending_export_round_trips_without_its_text() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pending.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(request, Request::GetPendingExport));
            write_message(
                &mut stream,
                &Response::PendingExport {
                    app: "editor".to_owned(),
                    bytes: 12,
                    age_secs: 3,
                },
                &[],
            )
            .unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(
                request,
                Request::ResolvePendingExport { approve: true }
            ));
            write_message(
                &mut stream,
                &Response::ResolvedExport { had_pending: true },
                &[],
            )
            .unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            assert!(matches!(request, Request::GetPendingExport));
            write_message(&mut stream, &Response::NoPendingExport, &[]).unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        assert_eq!(
            client.pending_export().unwrap(),
            Some(("editor".to_owned(), 12, 3))
        );
        assert!(client.resolve_export(true).unwrap());
        assert_eq!(client.pending_export().unwrap(), None);
        server.join().unwrap();
    }

    #[test]
    fn unknown_window_is_reported_as_none() {
        use std::os::unix::net::UnixListener;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _): (Request, Vec<u8>) = read_message(&mut stream).unwrap();
            let _ = request;
            let response = Response::Error {
                message: "unknown window".into(),
            };
            write_message(&mut stream, &response, &[]).unwrap();
        });

        let mut client = Client::connect(&path).unwrap();
        assert!(client.frame(99).unwrap().is_none());
        server.join().unwrap();
    }
}
