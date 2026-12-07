//! The VDSP session: epochs, connection and streams in one place.
//!
//! Both ends use this. The client drives [`Session::accept_video`] to decide
//! whether a frame may be decoded; the agent drives [`Session::accept_input`]
//! to decide whether a keystroke may be delivered. Sharing the tables means
//! neither side can invent a rule the other does not know.

use std::collections::HashMap;

use crate::epoch::{ControlStamp, EpochError, Epochs, InputStamp, VideoStamp};
use crate::frame::{Codec, ControlBody, ControlMessage, FeedbackMessage, InputMessage, VideoFrame};
use crate::state::{ConnectionEvent, ConnectionState, StateError, StreamEvent, StreamState};

/// What applying a control frame changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Applied {
    /// The frame was consistent and changed nothing.
    Unchanged,
    /// A rebuilt display was adopted; video stamped with the older epoch is
    /// now stale.
    DisplayAdvanced {
        display_epoch: u64,
    },
    /// A stream changed state, possibly under a new epoch.
    StreamChanged {
        surface: u32,
        state: StreamState,
        stream_epoch: u64,
    },
    SurfaceClosed {
        surface: u32,
    },
    /// The peer asked to end the session.
    Closing {
        code: u16,
        reason: String,
    },
}

/// A control frame did not fit the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionError {
    Epoch(EpochError),
    State(StateError),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Epoch(error) => write!(f, "stale frame: {error}"),
            Self::State(error) => write!(f, "illegal transition: {error}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<EpochError> for SessionError {
    fn from(error: EpochError) -> Self {
        Self::Epoch(error)
    }
}

impl From<StateError> for SessionError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

/// One GUI session's view of the world.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Session {
    pub epochs: Epochs,
    connection: ConnectionState,
    streams: HashMap<u32, StreamState>,
    /// Codec the handshake settled on; `None` until `handshake_accepted`.
    pub codec: Option<Codec>,
    pub width: u16,
    pub height: u16,
}

impl Session {
    /// A session against runtime `generation` that has not connected yet.
    pub fn new(runtime_generation: u64) -> Self {
        Self {
            epochs: Epochs {
                runtime_generation,
                ..Epochs::default()
            },
            connection: ConnectionState::Disconnected,
            streams: HashMap::new(),
            codec: None,
            width: 0,
            height: 0,
        }
    }

    pub fn connection(&self) -> ConnectionState {
        self.connection
    }

    pub fn stream(&self, surface: u32) -> Option<StreamState> {
        self.streams.get(&surface).copied()
    }

    pub fn surfaces(&self) -> Vec<u32> {
        let mut surfaces: Vec<u32> = self.streams.keys().copied().collect();
        surfaces.sort_unstable();
        surfaces
    }

    // --- connection lifecycle -------------------------------------------

    pub fn begin_connect(&mut self) -> Result<ConnectionState, StateError> {
        // A new attempt always means a new connection epoch, so control and
        // input from the previous socket are stale from here on.
        self.epochs.advance_connection();
        self.connection = self.connection.apply(ConnectionEvent::Connect)?;
        Ok(self.connection)
    }

    pub fn handshake_accepted(
        &mut self,
        codec: Codec,
        width: u16,
        height: u16,
    ) -> Result<(), StateError> {
        self.connection = self.connection.apply(ConnectionEvent::HandshakeAccepted)?;
        self.codec = Some(codec);
        self.width = width;
        self.height = height;
        Ok(())
    }

    pub fn handshake_rejected(&mut self) -> Result<ConnectionState, StateError> {
        self.connection = self.connection.apply(ConnectionEvent::HandshakeRejected)?;
        Ok(self.connection)
    }

    /// The socket went away. Streams stay in whatever state they were in:
    /// reconnecting resumes them, it does not end them.
    pub fn transport_lost(&mut self) -> Result<ConnectionState, StateError> {
        self.connection = self.connection.apply(ConnectionEvent::TransportLost)?;
        Ok(self.connection)
    }

    pub fn retry_exhausted(&mut self) -> Result<ConnectionState, StateError> {
        self.connection = self.connection.apply(ConnectionEvent::RetryExhausted)?;
        Ok(self.connection)
    }

    pub fn close(&mut self) -> Result<ConnectionState, StateError> {
        self.connection = self.connection.apply(ConnectionEvent::Close)?;
        self.streams.clear();
        self.codec = None;
        Ok(self.connection)
    }

    // --- stamps ----------------------------------------------------------

    pub fn video_stamp(&self) -> VideoStamp {
        VideoStamp {
            runtime_generation: self.epochs.runtime_generation,
            display_epoch: self.epochs.display_epoch,
            stream_epoch: self.epochs.stream_epoch,
        }
    }

    pub fn input_stamp(&self) -> InputStamp {
        InputStamp {
            runtime_generation: self.epochs.runtime_generation,
            connection_epoch: self.epochs.connection_epoch,
            focus_epoch: self.epochs.focus_epoch,
        }
    }

    pub fn control_stamp(&self) -> ControlStamp {
        ControlStamp {
            runtime_generation: self.epochs.runtime_generation,
            connection_epoch: self.epochs.connection_epoch,
        }
    }

    // --- inbound frames --------------------------------------------------

    /// Whether a video frame may be decoded and drawn.
    pub fn accept_video(&self, frame: &VideoFrame) -> Result<(), EpochError> {
        self.epochs.accept_video(&frame.stamp)
    }

    /// Whether an input frame may be delivered to the runtime.
    pub fn accept_input(&self, message: &InputMessage) -> Result<(), EpochError> {
        self.epochs.accept_input(&message.stamp)
    }

    /// Whether a feedback frame may be acted on.
    pub fn accept_feedback(&self, message: &FeedbackMessage) -> Result<(), EpochError> {
        self.epochs.accept_control(&message.stamp)
    }

    /// Apply a control frame, adopting the epochs it announces.
    pub fn accept_control(&mut self, message: &ControlMessage) -> Result<Applied, SessionError> {
        self.epochs.accept_control(&message.stamp)?;

        // A rebuilt display invalidates every stream it used to hold; the
        // body's own bookkeeping still runs so the announced surface exists.
        let mut display_advanced = None;
        if let Some(display_epoch) = message.announced_display_epoch() {
            if display_epoch < self.epochs.display_epoch {
                return Err(EpochError::Display {
                    expected: self.epochs.display_epoch,
                    got: display_epoch,
                }
                .into());
            }
            if display_epoch > self.epochs.display_epoch {
                self.epochs.display_epoch = display_epoch;
                self.streams.clear();
                display_advanced = Some(display_epoch);
            }
        }

        if let Some(stream_epoch) = message.announced_stream_epoch() {
            if stream_epoch < self.epochs.stream_epoch {
                return Err(EpochError::Stream {
                    expected: self.epochs.stream_epoch,
                    got: stream_epoch,
                }
                .into());
            }
            if stream_epoch > self.epochs.stream_epoch {
                self.epochs.stream_epoch = stream_epoch;
            }
        }

        let outcome = match &message.body {
            ControlBody::StreamReady { surface, .. } => {
                let surface = *surface;
                let current = self
                    .streams
                    .get(&surface)
                    .copied()
                    .unwrap_or(StreamState::Negotiating);
                // Re-announcing a live stream restarts negotiation under the
                // epoch just adopted, so a reconnect resynchronises instead
                // of erroring on a stream the client still holds.
                let state = if current == StreamState::Active || current == StreamState::Paused {
                    current
                        .apply(StreamEvent::Renegotiate)?
                        .apply(StreamEvent::Ready)?
                } else {
                    current.apply(StreamEvent::Ready)?
                };
                self.streams.insert(surface, state);
                Applied::StreamChanged {
                    surface,
                    state,
                    stream_epoch: self.epochs.stream_epoch,
                }
            }
            ControlBody::StreamPaused { surface, .. } => {
                let surface = *surface;
                self.transition_stream(surface, StreamEvent::Pause)?
            }
            ControlBody::StreamResumed { surface, .. } => {
                let surface = *surface;
                self.transition_stream(surface, StreamEvent::Resume)?
            }
            ControlBody::SurfaceCreated { surface, .. }
            | ControlBody::SurfaceResized { surface, .. } => {
                let surface = *surface;
                // A surface appears without video until `StreamReady`.
                match self.streams.entry(surface) {
                    std::collections::hash_map::Entry::Occupied(_) => Applied::Unchanged,
                    std::collections::hash_map::Entry::Vacant(vacant) => {
                        vacant.insert(StreamState::Negotiating);
                        Applied::StreamChanged {
                            surface,
                            state: StreamState::Negotiating,
                            stream_epoch: self.epochs.stream_epoch,
                        }
                    }
                }
            }
            ControlBody::SurfaceClosed { surface, .. } => {
                let surface = *surface;
                self.streams.remove(&surface);
                Applied::SurfaceClosed { surface }
            }
            ControlBody::Hello { .. }
            | ControlBody::Welcome { .. }
            | ControlBody::KeyframeRequested { .. } => Applied::Unchanged,
            ControlBody::Bye { code, reason } => Applied::Closing {
                code: *code,
                reason: reason.clone(),
            },
        };

        Ok(display_advanced
            .map(|display_epoch| Applied::DisplayAdvanced { display_epoch })
            .unwrap_or(outcome))
    }

    fn transition_stream(
        &mut self,
        surface: u32,
        event: StreamEvent,
    ) -> Result<Applied, SessionError> {
        let current = self
            .streams
            .get(&surface)
            .copied()
            .unwrap_or(StreamState::Negotiating);
        // Pausing a paused stream and resuming an active one are re-syncs
        // after a reconnect, not errors.
        let state = match (current, event) {
            (StreamState::Paused, StreamEvent::Pause)
            | (StreamState::Active, StreamEvent::Resume) => current,
            _ => current.apply(event)?,
        };
        self.streams.insert(surface, state);
        Ok(Applied::StreamChanged {
            surface,
            state,
            stream_epoch: self.epochs.stream_epoch,
        })
    }

    // --- outbound frames -------------------------------------------------

    /// Stamp a video frame with the epochs this session currently holds.
    pub fn video_frame(
        &self,
        surface: u32,
        frame_id: u32,
        timestamp_us: u64,
        codec: Codec,
        payload: Vec<u8>,
    ) -> VideoFrame {
        VideoFrame::keyframe(
            self.video_stamp(),
            surface,
            frame_id,
            timestamp_us,
            codec,
            payload,
        )
    }

    pub fn control(&self, body: ControlBody) -> ControlMessage {
        ControlMessage::new(self.control_stamp(), body)
    }

    pub fn input(&self, body: crate::frame::InputBody) -> InputMessage {
        InputMessage::new(self.input_stamp(), body)
    }

    // --- focus and runtime ----------------------------------------------

    /// Hand focus to a different surface. Input stamped with the old focus is
    /// stale as soon as this returns.
    pub fn advance_focus(&mut self) -> u64 {
        self.epochs.advance_focus()
    }

    /// Adopt a runtime restart: every frame from the previous runtime is
    /// stale, streams are gone, and the handshake must run again.
    pub fn runtime_restarted(&mut self, generation: u64) -> Result<(), EpochError> {
        self.epochs.restart_runtime(generation)?;
        self.streams.clear();
        self.codec = None;
        self.width = 0;
        self.height = 0;
        Ok(())
    }

    /// Adopt the connection epoch announced by a fresh `Welcome`.
    ///
    /// The agent owns the connection: without this a client would reject
    /// every control frame the agent sends, because it would be comparing
    /// against an epoch it made up itself.
    pub fn adopt_connection_epoch(&mut self, connection_epoch: u64) {
        self.epochs.connection_epoch = connection_epoch;
    }

    /// Adopt the runtime generation announced by a fresh `Welcome`.
    ///
    /// A handshake is the authority for what the runtime is now, so an older
    /// generation is not an error here — the runtime was replaced while we
    /// were away. Frames from the previous connection are already stale
    /// because the connection epoch advanced.
    pub fn adopt_generation(&mut self, generation: u64) -> bool {
        if generation == self.epochs.runtime_generation {
            return false;
        }
        self.epochs.runtime_generation = generation;
        self.streams.clear();
        self.codec = None;
        true
    }

    /// Adopt a focus epoch announced by the client that owns input focus.
    ///
    /// Focus is the one epoch the client is authoritative for. A newer value
    /// is a handover the agent has not heard of yet; an older one is a frame
    /// from before the handover and must not be delivered.
    pub fn adopt_focus(&mut self, focus_epoch: u64) -> Result<(), EpochError> {
        if focus_epoch < self.epochs.focus_epoch {
            return Err(EpochError::Focus {
                expected: self.epochs.focus_epoch,
                got: focus_epoch,
            });
        }
        self.epochs.focus_epoch = focus_epoch;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{InputBody, VideoFlags};

    fn live_session() -> Session {
        let mut session = Session::new(4);
        session.begin_connect().unwrap();
        session.handshake_accepted(Codec::H264, 1280, 720).unwrap();
        session
    }

    fn ready(session: &mut Session, surface: u32, stream_epoch: u64) {
        let applied = session
            .accept_control(&session.control(ControlBody::StreamReady {
                surface,
                codec: Codec::H264,
                stream_epoch,
            }))
            .unwrap();
        assert_eq!(
            applied,
            Applied::StreamChanged {
                surface,
                state: StreamState::Active,
                stream_epoch,
            }
        );
    }

    #[test]
    fn a_session_connects_handshakes_and_reports_itself() {
        let mut session = Session::new(4);
        assert_eq!(session.connection(), ConnectionState::Disconnected);
        assert_eq!(
            session.begin_connect().unwrap(),
            ConnectionState::Connecting
        );
        session.handshake_accepted(Codec::H264, 1280, 720).unwrap();
        assert_eq!(session.connection(), ConnectionState::Connected);
        assert_eq!(session.codec, Some(Codec::H264));
        assert_eq!((session.width, session.height), (1280, 720));
    }

    #[test]
    fn video_from_the_current_stream_is_accepted_and_stale_video_is_not() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let frame = session.video_frame(3, 1, 100, Codec::H264, vec![0xAA; 16]);
        assert!(session.accept_video(&frame).is_ok());

        // A new negotiation makes the old frames worthless.
        session.epochs.advance_stream();
        assert_eq!(
            session.accept_video(&frame),
            Err(EpochError::Stream {
                expected: 2,
                got: 1
            })
        );
    }

    #[test]
    fn a_rebuilt_display_invalidates_every_stream() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let frame = session.video_frame(3, 1, 100, Codec::H264, vec![0xAA]);
        let next_display = session.epochs.display_epoch + 1;
        let applied = session
            .accept_control(&session.control(ControlBody::SurfaceCreated {
                surface: 7,
                width: 640,
                height: 480,
                title: "editor".to_owned(),
                parent: None,
                display_epoch: next_display,
            }))
            .unwrap();
        assert_eq!(
            applied,
            Applied::DisplayAdvanced {
                display_epoch: next_display
            }
        );
        assert_eq!(
            session.accept_video(&frame),
            Err(EpochError::Display {
                expected: 1,
                got: 0
            })
        );
        // The announced surface exists, but the old stream does not.
        assert_eq!(session.stream(7), Some(StreamState::Negotiating));
        assert_eq!(session.stream(3), None);
    }

    #[test]
    fn a_control_frame_from_a_previous_connection_is_dropped() {
        let mut session = live_session();
        let stale = ControlMessage::new(
            ControlStamp {
                runtime_generation: 4,
                connection_epoch: 0,
            },
            ControlBody::StreamReady {
                surface: 3,
                codec: Codec::H264,
                stream_epoch: 1,
            },
        );
        assert_eq!(
            session.accept_control(&stale),
            Err(SessionError::Epoch(EpochError::Connection {
                expected: 1,
                got: 0
            }))
        );

        // Reconnecting advances the epoch, so the same frame stays stale.
        session.transport_lost().unwrap();
        session.begin_connect().unwrap();
        assert_eq!(
            session.accept_control(&stale),
            Err(SessionError::Epoch(EpochError::Connection {
                expected: 2,
                got: 0
            }))
        );
    }

    #[test]
    fn input_is_refused_after_a_focus_handover() {
        let mut session = live_session();
        let message = session.input(InputBody::PointerDown {
            x: 10.0,
            y: 20.0,
            button: 1,
        });
        assert!(session.accept_input(&message).is_ok());

        session.advance_focus();
        assert_eq!(
            session.accept_input(&message),
            Err(EpochError::Focus {
                expected: 1,
                got: 0
            })
        );
        assert!(
            session
                .accept_input(&session.input(InputBody::PointerUp {
                    x: 10.0,
                    y: 20.0,
                    button: 1,
                }))
                .is_ok()
        );
    }

    #[test]
    fn a_runtime_restart_invalidates_streams_and_the_codec() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        session.runtime_restarted(5).unwrap();
        assert_eq!(session.codec, None);
        assert_eq!(session.stream(3), None);
        let stale = session.video_frame(3, 1, 100, Codec::H264, vec![0xAA]);
        // The stamp was taken after the restart, so it is current: the point
        // is that nothing from generation 4 can match generation 5.
        assert!(session.accept_video(&stale).is_ok());
        let from_old_runtime = VideoFrame {
            stamp: VideoStamp {
                runtime_generation: 4,
                ..stale.stamp
            },
            surface: 3,
            frame_id: 1,
            timestamp_us: 100,
            codec: Codec::H264,
            flags: VideoFlags::default(),
            payload: vec![],
        };
        assert_eq!(
            session.accept_video(&from_old_runtime),
            Err(EpochError::RuntimeGeneration {
                expected: 5,
                got: 4
            })
        );
    }

    #[test]
    fn reconnecting_keeps_the_streams_it_had() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        session.transport_lost().unwrap();
        assert_eq!(session.connection(), ConnectionState::Reconnecting);
        // The stream itself is untouched: only the connection epoch moved.
        assert_eq!(session.stream(3), Some(StreamState::Active));
        session.begin_connect().unwrap();
        session.handshake_accepted(Codec::H264, 1280, 720).unwrap();
        ready(&mut session, 3, 2);
        assert_eq!(session.stream(3), Some(StreamState::Active));
        assert_eq!(session.epochs.stream_epoch, 2);
    }

    #[test]
    fn re_announcing_a_live_stream_renegotiates_instead_of_failing() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let applied = session
            .accept_control(&session.control(ControlBody::StreamReady {
                surface: 3,
                codec: Codec::Rfb,
                stream_epoch: 2,
            }))
            .unwrap();
        assert_eq!(
            applied,
            Applied::StreamChanged {
                surface: 3,
                state: StreamState::Active,
                stream_epoch: 2,
            }
        );
    }

    #[test]
    fn pause_and_resume_are_idempotent_across_a_reconnect() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let paused = session
            .accept_control(&session.control(ControlBody::StreamPaused {
                surface: 3,
                stream_epoch: 1,
            }))
            .unwrap();
        assert!(matches!(
            paused,
            Applied::StreamChanged {
                state: StreamState::Paused,
                ..
            }
        ));
        // The agent re-sends the same state after a reconnect.
        session.transport_lost().unwrap();
        session.begin_connect().unwrap();
        session.handshake_accepted(Codec::H264, 1280, 720).unwrap();
        let again = session
            .accept_control(&session.control(ControlBody::StreamPaused {
                surface: 3,
                stream_epoch: 1,
            }))
            .unwrap();
        assert!(matches!(
            again,
            Applied::StreamChanged {
                state: StreamState::Paused,
                ..
            }
        ));
        assert!(
            session
                .accept_control(&session.control(ControlBody::StreamResumed {
                    surface: 3,
                    stream_epoch: 1,
                }))
                .is_ok()
        );
        assert_eq!(session.stream(3), Some(StreamState::Active));
    }

    #[test]
    fn a_stale_stream_epoch_is_refused() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        assert_eq!(
            session.accept_control(&session.control(ControlBody::StreamPaused {
                surface: 3,
                stream_epoch: 0,
            })),
            Err(SessionError::Epoch(EpochError::Stream {
                expected: 1,
                got: 0
            }))
        );
    }

    #[test]
    fn closing_clears_the_session() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let applied = session
            .accept_control(&session.control(ControlBody::Bye {
                code: 1000,
                reason: "bye".to_owned(),
            }))
            .unwrap();
        assert_eq!(
            applied,
            Applied::Closing {
                code: 1000,
                reason: "bye".to_owned()
            }
        );
        session.close().unwrap();
        assert_eq!(session.connection(), ConnectionState::Disconnected);
        assert_eq!(session.surfaces(), Vec::<u32>::new());
    }

    #[test]
    fn a_closed_surface_stops_streaming() {
        let mut session = live_session();
        ready(&mut session, 3, 1);
        let applied = session
            .accept_control(&session.control(ControlBody::SurfaceClosed {
                surface: 3,
                display_epoch: 0,
            }))
            .unwrap();
        assert_eq!(applied, Applied::SurfaceClosed { surface: 3 });
        assert_eq!(session.stream(3), None);
    }
}
