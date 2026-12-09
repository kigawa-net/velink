//! VDSP — the Virtual Display Streaming Protocol.
//!
//! VDSP is the contract between a Velink tab and a GUI runtime, local or
//! remote: control, video, input and feedback. This crate holds the schema
//! and the rules both ends must agree on — nothing here opens a socket or
//! decodes a frame, so the shell, the desktop viewer and a future agent can
//! share one implementation.
//!
//! Three ideas carry the design:
//!
//! * **Epochs** ([`epoch`]). Every frame declares the generations it belongs
//!   to, and a receiver drops anything that does not match. A late frame, a
//!   replayed keystroke or traffic from a runtime that has been rebuilt
//!   cannot be mistaken for current state.
//! * **State machines** ([`state`]). Connection and stream lifecycles are
//!   tables, not vibes: transport recovery returns to `Connected`, a runtime
//!   restart is a generation bump instead.
//! * **A shared session** ([`session`]). Both ends drive the same
//!   [`Session`], so the rules a client enforces are the rules an agent
//!   expects.
//!
//! The wire format and the phase plan live in `docs/architecture/vdsp.md`.

pub mod epoch;
pub mod frame;
pub mod negotiate;
pub mod relay;
pub mod rfb;
pub mod session;
pub mod state;
pub mod stats;

pub use epoch::{ControlStamp, EpochError, Epochs, InputStamp, VideoStamp};
pub use frame::{
    Codec, ControlBody, ControlMessage, FeedbackBody, FeedbackMessage, FrameError, InputBody,
    InputMessage, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, VIDEO_HEADER_LEN, VideoFlags, VideoFrame,
    modifiers,
};
pub use negotiate::{AgentCaps, Agreement, ClientHello, NegotiationError, negotiate};
pub use relay::{AgentAction, AgentRelay, ClientAction, ClientRelay, RelayError};
pub use session::{Applied, Session, SessionError};
pub use state::{ConnectionEvent, ConnectionState, StateError, StreamEvent, StreamState};
pub use stats::{StreamSnapshot, StreamStats};
