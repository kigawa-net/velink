//! Local terminal backend: PTY session, ANSI/VT parser and screen model.
//!
//! This crate has no UI dependencies. The shell renders [`Screen`] and feeds
//! keystrokes through [`encode_key`]; containers and remote runtimes can
//! reuse the parser and model later.

pub mod pty;
pub mod screen;
pub mod vt;

pub use pty::{PtySession, PtySize};
pub use screen::{
    Cell, Color, Cursor, CursorShape, Key, Modifiers, Screen, encode_key, encode_key_mode,
    encode_key_mods,
};
pub use vt::{Op, Parser};
