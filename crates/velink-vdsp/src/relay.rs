//! Translating between VDSP frames and a raw RFB byte stream.
//!
//! This layer does no IO: it takes bytes or frames and returns frames or
//! bytes, so the WebSocket plumbing stays in the transport that owns it
//! (`velink-remote` on the agent, the desktop viewer on the client) and the
//! translation can be tested on its own.
//!
//! Phase 1 relays the RFB stream in both directions: the server's bytes ride
//! [`VideoFrame`]s, and the viewer's RFB input bytes are passed through as
//! binary client frames. Semantic [`InputBody`]s are already understood, so
//! moving the client onto them is a client change alone.

use std::collections::HashMap;

use crate::epoch::EpochError;
use crate::frame::{
    Codec, ControlBody, ControlMessage, FeedbackBody, FeedbackMessage, InputBody, InputMessage,
    VideoFlags, VideoFrame,
};
use crate::negotiate::{AgentCaps, Agreement, ClientHello, NegotiationError, negotiate};
use crate::session::{Applied, Session, SessionError};
use crate::state::StateError;

/// The whole display is one surface in phase 1.
pub const DISPLAY_SURFACE: u32 = 0;
/// The display's stream epoch once the handshake has settled it.
pub const DISPLAY_STREAM_EPOCH: u64 = 1;

/// Why a relay could not make progress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelayError {
    Negotiation(NegotiationError),
    State(StateError),
    Epoch(EpochError),
    Session(SessionError),
    /// The peer sent something this relay cannot parse or expects.
    Protocol(String),
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Negotiation(error) => write!(f, "handshake failed: {error}"),
            Self::State(error) => write!(f, "illegal transition: {error}"),
            Self::Epoch(error) => write!(f, "stale frame: {error}"),
            Self::Session(error) => write!(f, "control frame refused: {error}"),
            Self::Protocol(message) => write!(f, "protocol error: {message}"),
        }
    }
}

impl std::error::Error for RelayError {}

impl From<NegotiationError> for RelayError {
    fn from(error: NegotiationError) -> Self {
        Self::Negotiation(error)
    }
}
impl From<StateError> for RelayError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}
impl From<EpochError> for RelayError {
    fn from(error: EpochError) -> Self {
        Self::Epoch(error)
    }
}
impl From<SessionError> for RelayError {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

/// What the agent's transport should do with a client's text frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentAction {
    /// Bytes to write to the VNC server.
    ToServer(Vec<u8>),
    /// A control frame was applied; there is nothing to send back.
    Applied(Applied),
    /// Nothing to do (feedback, or a frame with no effect).
    Ignore,
}

/// Agent side: VNC server bytes out as video, VDSP input in as RFB bytes.
pub struct AgentRelay {
    session: Session,
    frame_id: u32,
    started: std::time::Instant,
    /// Button mask last sent, so a move without buttons keeps the held ones.
    buttons: u8,
    /// Last pointer position, so a focus loss can release buttons where the
    /// cursor actually was instead of at the origin.
    pointer: (u16, u16),
    /// Keys currently down, so a key-up can be released without its text.
    pressed: HashMap<String, u32>,
}

impl AgentRelay {
    pub fn new(caps: &AgentCaps) -> Self {
        Self {
            session: Session::new(caps.runtime_generation),
            frame_id: 0,
            started: std::time::Instant::now(),
            buttons: 0,
            pointer: (0, 0),
            pressed: HashMap::new(),
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Answer the client's `Hello`: settle the handshake, open the
    /// connection, and return the control frames to send first.
    pub fn accept_hello(
        &mut self,
        hello: &ClientHello,
        caps: &AgentCaps,
    ) -> Result<Vec<ControlBody>, RelayError> {
        // The hello is the first frame of a connection, so its stamp is not
        // checked: there was nothing to check it against yet.
        let agreement = negotiate(hello, caps)?;
        self.session.begin_connect()?;
        self.session
            .handshake_accepted(agreement.codec, agreement.width, agreement.height)?;
        self.buttons = 0;
        self.pointer = (0, 0);
        self.pressed.clear();
        Ok(vec![
            agreement.clone().to_welcome(1),
            ControlBody::SurfaceCreated {
                surface: DISPLAY_SURFACE,
                width: agreement.width,
                height: agreement.height,
                title: "display".to_owned(),
                parent: None,
                display_epoch: self.session.epochs.display_epoch,
            },
            ControlBody::StreamReady {
                surface: DISPLAY_SURFACE,
                codec: agreement.codec,
                stream_epoch: self.session.epochs.advance_stream(),
            },
        ])
    }

    /// Bytes read from the VNC server, wrapped as one video frame.
    pub fn on_server_bytes(&mut self, bytes: &[u8]) -> VideoFrame {
        self.frame_id = self.frame_id.wrapping_add(1);
        let flags = if self.frame_id == 1 {
            // The first frame is all the client has, so a decoder must not
            // wait for a keyframe that nothing will send.
            VideoFlags::default().with_keyframe().with_discontinuity()
        } else {
            VideoFlags::default()
        };
        VideoFrame {
            stamp: self.session.video_stamp(),
            surface: DISPLAY_SURFACE,
            frame_id: self.frame_id,
            timestamp_us: self.started.elapsed().as_micros() as u64,
            codec: Codec::Rfb,
            flags,
            payload: bytes.to_vec(),
        }
    }

    /// A text frame from the client.
    pub fn on_client_text(&mut self, text: &str) -> Result<AgentAction, RelayError> {
        if let Ok(message) = InputMessage::from_json(text) {
            return self.on_input(&message).map(AgentAction::ToServer);
        }
        if let Ok(message) = ControlMessage::from_json(text) {
            let applied = self.session.accept_control(&message)?;
            return Ok(AgentAction::Applied(applied));
        }
        if let Ok(message) = FeedbackMessage::from_json(text) {
            self.session.accept_feedback(&message)?;
            return Ok(AgentAction::Ignore);
        }
        Err(RelayError::Protocol(format!(
            "unrecognised client frame: {}",
            text.chars().take(80).collect::<String>()
        )))
    }

    /// A binary frame from the client: phase 1 relays the viewer's RFB input
    /// stream untouched. Semantic input uses [`AgentRelay::on_client_text`].
    pub fn on_client_binary(&self, bytes: &[u8]) -> Vec<u8> {
        bytes.to_vec()
    }

    fn on_input(&mut self, message: &InputMessage) -> Result<Vec<u8>, RelayError> {
        // Focus belongs to the client; everything else is the agent's.
        if let InputBody::Focus { .. } = message.body {
            self.session.adopt_focus(message.stamp.focus_epoch)?;
        } else {
            self.session.accept_input(message)?;
        }

        let x = pointer_x(&message.body);
        let y = pointer_y(&message.body);
        if matches!(
            message.body,
            InputBody::PointerMove { .. }
                | InputBody::PointerDown { .. }
                | InputBody::PointerUp { .. }
                | InputBody::Scroll { .. }
        ) {
            self.pointer = (x, y);
        }
        let mut out = Vec::new();
        match &message.body {
            InputBody::PointerMove { .. } => {
                out.extend_from_slice(&crate::rfb::pointer_event(self.buttons, x, y));
            }
            InputBody::PointerDown { button, .. } => {
                self.buttons |= button_mask(*button);
                out.extend_from_slice(&crate::rfb::pointer_event(self.buttons, x, y));
            }
            InputBody::PointerUp { button, .. } => {
                self.buttons &= !button_mask(*button);
                out.extend_from_slice(&crate::rfb::pointer_event(self.buttons, x, y));
            }
            InputBody::Scroll { dx, dy, .. } => {
                // RFB has no scroll: wheel events are momentary button presses
                // around the current mask, one pair per step.
                for (amount, button) in [
                    (*dy, crate::rfb::WHEEL_UP),
                    (-*dy, crate::rfb::WHEEL_DOWN),
                    (*dx, crate::rfb::WHEEL_RIGHT),
                    (-*dx, crate::rfb::WHEEL_LEFT),
                ] {
                    if amount <= 0.0 {
                        continue;
                    }
                    for _ in 0..(amount.ceil() as usize).min(10) {
                        out.extend_from_slice(&crate::rfb::pointer_event(
                            self.buttons | button,
                            x,
                            y,
                        ));
                        out.extend_from_slice(&crate::rfb::pointer_event(self.buttons, x, y));
                    }
                }
            }
            InputBody::KeyDown {
                key,
                code,
                modifiers,
                text,
            } => {
                if let Some(symbol) = crate::rfb::keysym(key, code, *modifiers, text.as_deref()) {
                    self.pressed.insert(code.clone(), symbol);
                    out.extend_from_slice(&crate::rfb::key_event(symbol, true));
                }
            }
            InputBody::KeyUp { code, .. } => {
                // The key-up carries no text, so release what went down.
                if let Some(symbol) = self.pressed.remove(code) {
                    out.extend_from_slice(&crate::rfb::key_event(symbol, false));
                }
            }
            InputBody::Focus { focused } => {
                if !*focused {
                    // Losing focus must not leave keys or buttons stuck down.
                    for symbol in self.pressed.values() {
                        out.extend_from_slice(&crate::rfb::key_event(*symbol, false));
                    }
                    self.pressed.clear();
                    if self.buttons != 0 {
                        self.buttons = 0;
                        out.extend_from_slice(&crate::rfb::pointer_event(
                            0,
                            self.pointer.0,
                            self.pointer.1,
                        ));
                    }
                }
            }
        }
        Ok(out)
    }
}

fn button_mask(button: u8) -> u8 {
    match button {
        1 => crate::rfb::BUTTON_LEFT,
        2 => crate::rfb::BUTTON_MIDDLE,
        3 => crate::rfb::BUTTON_RIGHT,
        _ => 0,
    }
}

fn pointer_x(body: &InputBody) -> u16 {
    match body {
        InputBody::PointerMove { x, .. }
        | InputBody::PointerDown { x, .. }
        | InputBody::PointerUp { x, .. }
        | InputBody::Scroll { x, .. } => *x as u16,
        _ => 0,
    }
}

fn pointer_y(body: &InputBody) -> u16 {
    match body {
        InputBody::PointerMove { y, .. }
        | InputBody::PointerDown { y, .. }
        | InputBody::PointerUp { y, .. }
        | InputBody::Scroll { y, .. } => *y as u16,
        _ => 0,
    }
}

/// What the client's transport should do with a frame from the agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientAction {
    /// Bytes to hand to the viewer's RFB reader.
    ToViewer(Vec<u8>),
    /// A control frame was applied; there is nothing to send back.
    Applied(Applied),
    /// Nothing to do.
    Ignore,
}

/// Client side: negotiate, unwrap video, and stamp what it sends.
pub struct ClientRelay {
    session: Session,
}

impl ClientRelay {
    /// A client that has not connected yet. A reconnect builds a new one, so
    /// the epoch counters start over with the socket they belong to.
    pub fn new() -> Self {
        Self {
            session: Session::new(0),
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The `Hello` to send, opening the connection on the way.
    pub fn hello(&mut self, max_width: u16, max_height: u16) -> Result<ControlMessage, RelayError> {
        self.session.begin_connect()?;
        let hello = ClientHello::new(
            vec![Codec::H264, Codec::Vp8, Codec::Rfb, Codec::Raw],
            max_width,
            max_height,
        );
        Ok(self.session.control(hello.to_body()))
    }

    /// Adopt the agent's `Welcome` and open the session for video.
    pub fn accept_welcome(&mut self, message: &ControlMessage) -> Result<Agreement, RelayError> {
        let agreement = Agreement::from_body(&message.body)
            .ok_or_else(|| RelayError::Protocol("expected a welcome frame".to_owned()))?;
        // The stamp is the authority for both: every control frame carries
        // them, and the welcome is the first one.
        self.session
            .adopt_generation(message.stamp.runtime_generation);
        self.session
            .adopt_connection_epoch(message.stamp.connection_epoch);
        self.session
            .handshake_accepted(agreement.codec, agreement.width, agreement.height)?;
        Ok(agreement)
    }

    /// A frame from the agent: video payload for the viewer, or a control
    /// frame to apply.
    pub fn on_agent_text(&mut self, text: &str) -> Result<ClientAction, RelayError> {
        if let Ok(message) = ControlMessage::from_json(text) {
            let applied = self.session.accept_control(&message)?;
            return Ok(ClientAction::Applied(applied));
        }
        if let Ok(message) = FeedbackMessage::from_json(text) {
            self.session.accept_feedback(&message)?;
            return Ok(ClientAction::Ignore);
        }
        Err(RelayError::Protocol(format!(
            "unrecognised agent frame: {}",
            text.chars().take(80).collect::<String>()
        )))
    }

    /// A video frame from the agent: the viewer's next chunk of RFB bytes.
    pub fn on_video(&self, frame: &VideoFrame) -> Result<Vec<u8>, EpochError> {
        self.session.accept_video(frame)?;
        Ok(frame.payload.clone())
    }

    /// Stamp an input body with this connection's epochs.
    pub fn input(&mut self, body: InputBody) -> InputMessage {
        self.session.input(body)
    }

    /// Stamp a focus handover, advancing the focus epoch first.
    ///
    /// Focus is the one epoch the client owns: the agent adopts whatever we
    /// send, so every handover must move the epoch forward.
    pub fn focus(&mut self, focused: bool) -> InputMessage {
        self.session.advance_focus();
        self.session.input(InputBody::Focus { focused })
    }

    /// Stamp a feedback body with the live connection epochs.
    pub fn feedback(&mut self, body: FeedbackBody) -> FeedbackMessage {
        FeedbackMessage::new(self.session.control_stamp(), body)
    }

    /// RFB bytes the viewer wrote: relayed to the agent untouched.
    ///
    /// Kept for the phase-1 binary path; semantic clients use
    /// [`ClientRelay::input`] instead.
    pub fn on_viewer_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        bytes.to_vec()
    }
}

impl Default for ClientRelay {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epoch::InputStamp;

    /// Whether `haystack` contains `needle` as a contiguous run.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    fn caps() -> AgentCaps {
        AgentCaps {
            version: crate::frame::PROTOCOL_VERSION,
            // Phase 1 relays RFB; the client's H.264 preference must lose.
            codecs: vec![Codec::Rfb],
            max_width: 1280,
            max_height: 720,
            runtime_generation: 0,
        }
    }

    fn connected_pair() -> (AgentRelay, ClientRelay) {
        let caps = caps();
        let mut agent = AgentRelay::new(&caps);
        let mut client = ClientRelay::new();
        let hello = client.hello(1920, 1080).unwrap();
        let bodies = agent
            .accept_hello(&ClientHello::from_body(&hello.body).unwrap(), &caps)
            .unwrap();
        for (index, body) in bodies.into_iter().enumerate() {
            let message = ControlMessage::new(agent.session().control_stamp(), body);
            if index == 0 {
                client.accept_welcome(&message).unwrap();
            } else {
                client.on_agent_text(&message.to_json().unwrap()).unwrap();
            }
        }
        (agent, client)
    }

    #[test]
    fn the_handshake_agrees_on_codec_size_and_generation() {
        let (agent, client) = connected_pair();
        assert_eq!(
            client.session().connection(),
            crate::state::ConnectionState::Connected
        );
        assert_eq!(client.session().codec, Some(Codec::Rfb));
        assert_eq!(
            (client.session().width, client.session().height),
            (1280, 720)
        );
        // The agent's epochs are the ones the client now holds.
        assert_eq!(
            client.session().epochs.connection_epoch,
            agent.session().epochs.connection_epoch
        );
    }

    #[test]
    fn server_bytes_reach_the_viewer_inside_video_frames() {
        let (mut agent, client) = connected_pair();
        let payload = b"RFB 003.008\n".to_vec();
        let frame = agent.on_server_bytes(&payload);
        assert_eq!(frame.flags.0 & VideoFlags::KEYFRAME, VideoFlags::KEYFRAME);
        assert_eq!(client.on_video(&frame).unwrap(), payload);

        let next = agent.on_server_bytes(b"more");
        assert_eq!(next.flags.0 & VideoFlags::KEYFRAME, 0);
        assert_eq!(next.frame_id, 2);
    }

    #[test]
    fn video_from_a_previous_stream_epoch_is_dropped() {
        let (mut agent, client) = connected_pair();
        let frame = agent.on_server_bytes(b"stale");
        let mut stale = frame.clone();
        stale.stamp.stream_epoch = 0;
        assert_eq!(
            client.on_video(&stale),
            Err(EpochError::Stream {
                expected: 1,
                got: 0
            })
        );
        // The relay's own frames stay current.
        assert_eq!(client.on_video(&frame).unwrap(), b"stale");
    }

    #[test]
    fn semantic_pointer_input_becomes_rfb_pointer_events() {
        let (mut agent, _client) = connected_pair();
        let stamp = agent.session().input_stamp();
        let down = InputMessage::new(
            stamp,
            InputBody::PointerDown {
                x: 100.0,
                y: 50.0,
                button: 1,
            },
        );
        assert_eq!(
            agent.on_client_text(&down.to_json().unwrap()).unwrap(),
            AgentAction::ToServer(
                crate::rfb::pointer_event(crate::rfb::BUTTON_LEFT, 100, 50).to_vec()
            )
        );
        // A move carries no buttons, so the agent must remember the hold.
        let moved = InputMessage::new(stamp, InputBody::PointerMove { x: 120.0, y: 60.0 });
        assert_eq!(
            agent.on_client_text(&moved.to_json().unwrap()).unwrap(),
            AgentAction::ToServer(
                crate::rfb::pointer_event(crate::rfb::BUTTON_LEFT, 120, 60).to_vec()
            )
        );
        let up = InputMessage::new(
            stamp,
            InputBody::PointerUp {
                x: 120.0,
                y: 60.0,
                button: 1,
            },
        );
        assert_eq!(
            agent.on_client_text(&up.to_json().unwrap()).unwrap(),
            AgentAction::ToServer(crate::rfb::pointer_event(0, 120, 60).to_vec())
        );
    }

    #[test]
    fn key_down_and_key_up_use_the_keysym_the_down_event_chose() {
        let (mut agent, _client) = connected_pair();
        let stamp = agent.session().input_stamp();
        let down = InputMessage::new(
            stamp,
            InputBody::KeyDown {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
                text: Some("a".to_owned()),
            },
        );
        assert_eq!(
            agent.on_client_text(&down.to_json().unwrap()).unwrap(),
            AgentAction::ToServer(crate::rfb::key_event(0x61, true).to_vec())
        );
        // The key-up arrives without text; the recorded keysym is released.
        let up = InputMessage::new(
            stamp,
            InputBody::KeyUp {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
            },
        );
        assert_eq!(
            agent.on_client_text(&up.to_json().unwrap()).unwrap(),
            AgentAction::ToServer(crate::rfb::key_event(0x61, false).to_vec())
        );
    }

    #[test]
    fn losing_focus_releases_everything_held() {
        let (mut agent, _client) = connected_pair();
        let stamp = agent.session().input_stamp();
        let down = InputMessage::new(
            stamp,
            InputBody::KeyDown {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
                text: Some("a".to_owned()),
            },
        );
        agent.on_client_text(&down.to_json().unwrap()).unwrap();
        let click = InputMessage::new(
            stamp,
            InputBody::PointerDown {
                x: 1.0,
                y: 2.0,
                button: 1,
            },
        );
        agent.on_client_text(&click.to_json().unwrap()).unwrap();

        let mut focus = agent.session().input_stamp();
        focus.focus_epoch = agent.session().epochs.focus_epoch + 1;
        let lost = InputMessage::new(focus, InputBody::Focus { focused: false });
        let action = agent.on_client_text(&lost.to_json().unwrap()).unwrap();
        let AgentAction::ToServer(bytes) = action else {
            panic!("expected bytes to release the held input");
        };
        assert!(contains(&bytes, &crate::rfb::key_event(0x61, false)));
        assert!(contains(&bytes, &crate::rfb::pointer_event(0, 1, 2)));
    }

    #[test]
    fn input_from_another_connection_or_focus_is_refused() {
        let (mut agent, _client) = connected_pair();
        let stale = InputMessage::new(
            InputStamp {
                connection_epoch: agent.session().epochs.connection_epoch - 1,
                ..agent.session().input_stamp()
            },
            InputBody::PointerMove { x: 1.0, y: 1.0 },
        );
        assert!(matches!(
            agent.on_client_text(&stale.to_json().unwrap()),
            Err(RelayError::Epoch(EpochError::Connection { .. }))
        ));

        // Take focus first, so there is an older epoch to fall behind.
        let mut ahead = agent.session().input_stamp();
        ahead.focus_epoch = agent.session().epochs.focus_epoch + 1;
        let gain = InputMessage::new(ahead, InputBody::Focus { focused: true });
        agent.on_client_text(&gain.to_json().unwrap()).unwrap();

        let mut behind = agent.session().input_stamp();
        behind.focus_epoch -= 1;
        let old_focus = InputMessage::new(behind, InputBody::Focus { focused: true });
        assert!(matches!(
            agent.on_client_text(&old_focus.to_json().unwrap()),
            Err(RelayError::Epoch(EpochError::Focus { .. }))
        ));
    }

    #[test]
    fn binary_input_from_the_viewer_is_relayed_untouched() {
        let (agent, _client) = connected_pair();
        let rfb = crate::rfb::pointer_event(crate::rfb::BUTTON_RIGHT, 5, 6);
        assert_eq!(agent.on_client_binary(&rfb), rfb.to_vec());
    }

    #[test]
    fn the_client_stamps_input_and_advances_focus_itself() {
        let (_agent, mut client) = connected_pair();
        let before = client.session().epochs.focus_epoch;
        let message = client.input(InputBody::PointerMove { x: 1.0, y: 2.0 });
        // Plain input does not move the focus epoch.
        assert_eq!(message.stamp.focus_epoch, before);
        assert_eq!(client.session().epochs.focus_epoch, before);

        let lost = client.focus(false);
        assert_eq!(lost.stamp.focus_epoch, before + 1);
        assert_eq!(client.session().epochs.focus_epoch, before + 1);
        let gained = client.focus(true);
        assert_eq!(gained.stamp.focus_epoch, before + 2);
    }

    #[test]
    fn feedback_carries_the_live_connection_epoch() {
        let (mut agent, mut client) = connected_pair();
        let ack = client.feedback(crate::frame::FeedbackBody::FrameAcked {
            surface: crate::relay::DISPLAY_SURFACE,
            frame_id: 7,
        });
        assert_eq!(
            ack.stamp.connection_epoch,
            client.session().epochs.connection_epoch
        );
        // The agent accepts feedback stamped with the live epoch…
        assert!(matches!(
            agent.on_client_text(&ack.to_json().unwrap()),
            Ok(AgentAction::Ignore)
        ));
        // …and rejects feedback from a previous connection.
        let mut stale = ack;
        stale.stamp.connection_epoch -= 1;
        assert!(matches!(
            agent.on_client_text(&stale.to_json().unwrap()),
            Err(RelayError::Epoch(EpochError::Connection { .. }))
        ));
    }

    #[test]
    fn a_frame_that_is_not_a_message_is_a_protocol_error() {
        let (mut agent, _client) = connected_pair();
        assert!(matches!(
            agent.on_client_text("{\"type\":\"teleport\"}"),
            Err(RelayError::Protocol(_))
        ));
    }
}
