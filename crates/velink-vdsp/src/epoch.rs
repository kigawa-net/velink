//! Generation values that make stale traffic harmless.
//!
//! Every frame declares only the epochs it is sensitive to, and a receiver
//! drops anything that does not match its current set instead of trusting the
//! sender. Which epochs a message must carry is part of the schema; see
//! `docs/architecture/vdsp.md`.

use serde::{Deserialize, Serialize};

/// The full generation set of one GUI session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Epochs {
    /// Bumped when the runtime is rebuilt. Invalidates every window, stream
    /// and input from before it.
    pub runtime_generation: u64,
    /// Bumped per connection attempt.
    pub connection_epoch: u64,
    /// Bumped when the display composition is rebuilt.
    pub display_epoch: u64,
    /// Bumped per video stream (re)negotiation.
    pub stream_epoch: u64,
    /// Bumped on focus handover.
    pub focus_epoch: u64,
}

/// What a video frame must match to be rendered.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VideoStamp {
    pub runtime_generation: u64,
    pub display_epoch: u64,
    pub stream_epoch: u64,
}

/// What an input frame must match to be delivered.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InputStamp {
    pub runtime_generation: u64,
    pub connection_epoch: u64,
    pub focus_epoch: u64,
}

/// What a control frame must match to be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ControlStamp {
    pub runtime_generation: u64,
    pub connection_epoch: u64,
}

/// A frame was issued for a different generation than the receiver holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EpochError {
    RuntimeGeneration {
        expected: u64,
        got: u64,
    },
    Connection {
        expected: u64,
        got: u64,
    },
    Display {
        expected: u64,
        got: u64,
    },
    Stream {
        expected: u64,
        got: u64,
    },
    Focus {
        expected: u64,
        got: u64,
    },
    /// A runtime restart must publish a strictly newer generation.
    GenerationNotNewer {
        current: u64,
        got: u64,
    },
}

impl std::fmt::Display for EpochError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RuntimeGeneration { expected, got } => {
                write!(f, "runtime generation {got} is not {expected}")
            }
            Self::Connection { expected, got } => {
                write!(f, "connection epoch {got} is not {expected}")
            }
            Self::Display { expected, got } => write!(f, "display epoch {got} is not {expected}"),
            Self::Stream { expected, got } => write!(f, "stream epoch {got} is not {expected}"),
            Self::Focus { expected, got } => write!(f, "focus epoch {got} is not {expected}"),
            Self::GenerationNotNewer { current, got } => {
                write!(f, "runtime generation {got} is not newer than {current}")
            }
        }
    }
}

impl std::error::Error for EpochError {}

impl Epochs {
    fn expect(got: u64, expected: u64, map: fn(u64, u64) -> EpochError) -> Result<(), EpochError> {
        if got == expected {
            Ok(())
        } else {
            Err(map(expected, got))
        }
    }

    /// A video frame is rendered only when it belongs to the display and the
    /// stream this session is currently showing.
    pub fn accept_video(&self, stamp: &VideoStamp) -> Result<(), EpochError> {
        Self::expect(
            stamp.runtime_generation,
            self.runtime_generation,
            |expected, got| EpochError::RuntimeGeneration { expected, got },
        )?;
        Self::expect(stamp.display_epoch, self.display_epoch, |expected, got| {
            EpochError::Display { expected, got }
        })?;
        Self::expect(stamp.stream_epoch, self.stream_epoch, |expected, got| {
            EpochError::Stream { expected, got }
        })
    }

    /// Input is delivered only to the live connection and the current focus.
    pub fn accept_input(&self, stamp: &InputStamp) -> Result<(), EpochError> {
        Self::expect(
            stamp.runtime_generation,
            self.runtime_generation,
            |expected, got| EpochError::RuntimeGeneration { expected, got },
        )?;
        Self::expect(
            stamp.connection_epoch,
            self.connection_epoch,
            |expected, got| EpochError::Connection { expected, got },
        )?;
        Self::expect(stamp.focus_epoch, self.focus_epoch, |expected, got| {
            EpochError::Focus { expected, got }
        })
    }

    /// Control applies to the live connection to the current runtime.
    pub fn accept_control(&self, stamp: &ControlStamp) -> Result<(), EpochError> {
        Self::expect(
            stamp.runtime_generation,
            self.runtime_generation,
            |expected, got| EpochError::RuntimeGeneration { expected, got },
        )?;
        Self::expect(
            stamp.connection_epoch,
            self.connection_epoch,
            |expected, got| EpochError::Connection { expected, got },
        )
    }

    /// Start a new connection attempt. The previous connection's control and
    /// input frames become stale the moment this is called.
    pub fn advance_connection(&mut self) -> u64 {
        self.connection_epoch = self.connection_epoch.saturating_add(1);
        self.connection_epoch
    }

    /// Rebuild the display composition; video from the old one is dropped.
    pub fn advance_display(&mut self) -> u64 {
        self.display_epoch = self.display_epoch.saturating_add(1);
        self.display_epoch
    }

    /// (Re)negotiate a stream; frames of the previous negotiation are dropped.
    pub fn advance_stream(&mut self) -> u64 {
        self.stream_epoch = self.stream_epoch.saturating_add(1);
        self.stream_epoch
    }

    /// Hand input focus to a different surface.
    pub fn advance_focus(&mut self) -> u64 {
        self.focus_epoch = self.focus_epoch.saturating_add(1);
        self.focus_epoch
    }

    /// Adopt a runtime restart. Every frame from the old runtime is stale
    /// afterwards, whatever its other epochs said.
    pub fn restart_runtime(&mut self, generation: u64) -> Result<u64, EpochError> {
        if generation <= self.runtime_generation {
            return Err(EpochError::GenerationNotNewer {
                current: self.runtime_generation,
                got: generation,
            });
        }
        self.runtime_generation = generation;
        Ok(generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(epochs: &Epochs) -> VideoStamp {
        VideoStamp {
            runtime_generation: epochs.runtime_generation,
            display_epoch: epochs.display_epoch,
            stream_epoch: epochs.stream_epoch,
        }
    }

    #[test]
    fn a_fresh_session_accepts_its_own_stamps() {
        let epochs = Epochs::default();
        assert!(epochs.accept_video(&stamp(&epochs)).is_ok());
        assert!(
            epochs
                .accept_input(&InputStamp {
                    runtime_generation: 0,
                    connection_epoch: 0,
                    focus_epoch: 0,
                })
                .is_ok()
        );
    }

    #[test]
    fn advancing_an_epoch_rejects_the_previous_frames() {
        let mut epochs = Epochs::default();
        let before = stamp(&epochs);
        epochs.advance_stream();
        assert_eq!(
            epochs.accept_video(&before),
            Err(EpochError::Stream {
                expected: 1,
                got: 0
            })
        );
    }

    #[test]
    fn a_restart_invalidates_every_frame_from_the_old_runtime() {
        let mut epochs = Epochs {
            runtime_generation: 3,
            connection_epoch: 7,
            display_epoch: 2,
            stream_epoch: 9,
            focus_epoch: 4,
        };
        let before = stamp(&epochs);
        epochs.restart_runtime(4).unwrap();
        assert_eq!(
            epochs.accept_video(&before),
            Err(EpochError::RuntimeGeneration {
                expected: 4,
                got: 3
            })
        );
        assert_eq!(
            epochs.accept_input(&InputStamp {
                runtime_generation: 3,
                connection_epoch: 7,
                focus_epoch: 4,
            }),
            Err(EpochError::RuntimeGeneration {
                expected: 4,
                got: 3
            })
        );
    }

    #[test]
    fn a_runtime_may_not_restart_into_an_older_generation() {
        let mut epochs = Epochs {
            runtime_generation: 5,
            ..Epochs::default()
        };
        assert_eq!(
            epochs.restart_runtime(5),
            Err(EpochError::GenerationNotNewer { current: 5, got: 5 })
        );
        assert_eq!(epochs.runtime_generation, 5);
    }

    #[test]
    fn epochs_saturate_rather_than_wrap() {
        let mut epochs = Epochs {
            connection_epoch: u64::MAX,
            ..Epochs::default()
        };
        assert_eq!(epochs.advance_connection(), u64::MAX);
    }
}
