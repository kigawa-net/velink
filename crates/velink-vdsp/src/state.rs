//! Connection and stream state machines.
//!
//! Transport recovery and runtime restart are different things: losing the
//! socket moves the connection to `Reconnecting` and back to `Connected`,
//! while a runtime restart invalidates the epochs instead (see
//! [`crate::Session::runtime_restarted`]). These tables are the only place
//! that decides which move is legal.

use serde::{Deserialize, Serialize};

/// Observed state of one connection to the VDSP agent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

/// What happened to the connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionEvent {
    /// Open a socket and start the handshake.
    Connect,
    /// The agent answered `Welcome`.
    HandshakeAccepted,
    /// The agent refused the handshake (or closed during it).
    HandshakeRejected,
    /// The socket went away while the session was live.
    TransportLost,
    /// Reconnection gave up.
    RetryExhausted,
    /// Deliberate shutdown.
    Close,
}

/// Observed state of one surface's video stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum StreamState {
    /// Waiting for `StreamReady`.
    Negotiating,
    Active,
    Paused,
    Closed,
    Failed,
}

/// What happened to a stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamEvent {
    Ready,
    Pause,
    Resume,
    /// The agent re-announced the stream under a new epoch.
    Renegotiate,
    Close,
    Fail,
}

/// A transition the tables do not allow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StateError {
    Connection {
        state: ConnectionState,
        event: ConnectionEvent,
    },
    Stream {
        state: StreamState,
        event: StreamEvent,
    },
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connection { state, event } => {
                write!(f, "connection {state:?} cannot handle {event:?}")
            }
            Self::Stream { state, event } => write!(f, "stream {state:?} cannot handle {event:?}"),
        }
    }
}

impl std::error::Error for StateError {}

impl ConnectionState {
    /// Apply `event`, returning the next state or refusing the move.
    pub fn apply(self, event: ConnectionEvent) -> Result<ConnectionState, StateError> {
        use ConnectionEvent::*;
        use ConnectionState as C;
        let next = match (self, event) {
            (C::Disconnected | C::Failed, Connect) => C::Connecting,
            (C::Reconnecting, Connect) => C::Connecting,
            (C::Connecting | C::Reconnecting, HandshakeAccepted) => C::Connected,
            // A rejected handshake on the first attempt fails outright; a
            // rejected one while reconnecting is already on the retry path.
            (C::Connecting, HandshakeRejected) => C::Failed,
            (C::Reconnecting, HandshakeRejected) => C::Reconnecting,
            (C::Connecting | C::Reconnecting, RetryExhausted) => C::Failed,
            // The socket died: live sessions retry, a socket that never came
            // up has nothing to recover.
            (C::Connected, TransportLost) => C::Reconnecting,
            (C::Connecting, TransportLost) => C::Failed,
            (C::Disconnected, TransportLost) => C::Disconnected,
            (_, Close) => C::Disconnected,
            _ => return Err(StateError::Connection { state: self, event }),
        };
        Ok(next)
    }

    pub fn is_live(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Connected | Self::Reconnecting
        )
    }
}

impl StreamState {
    /// Apply `event`, returning the next state or refusing the move.
    pub fn apply(self, event: StreamEvent) -> Result<StreamState, StateError> {
        use StreamEvent::*;
        use StreamState as S;
        let next = match (self, event) {
            (S::Negotiating, Ready) => S::Active,
            (S::Active, Pause) => S::Paused,
            (S::Paused, Resume) => S::Active,
            // Re-announcing a live stream restarts negotiation; the agent
            // sends a keyframe under the new epoch.
            (S::Active | S::Paused, Renegotiate) => S::Negotiating,
            (S::Negotiating, Renegotiate) => S::Negotiating,
            (S::Negotiating | S::Active | S::Paused, Close) => S::Closed,
            (S::Negotiating | S::Active | S::Paused, Fail) => S::Failed,
            _ => return Err(StateError::Stream { state: self, event }),
        };
        Ok(next)
    }

    pub fn is_live(self) -> bool {
        matches!(self, Self::Negotiating | Self::Active | Self::Paused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_socket_reconnects_and_comes_back() {
        let mut state = ConnectionState::Disconnected;
        state = state.apply(ConnectionEvent::Connect).unwrap();
        assert_eq!(state, ConnectionState::Connecting);
        state = state.apply(ConnectionEvent::HandshakeAccepted).unwrap();
        assert_eq!(state, ConnectionState::Connected);
        state = state.apply(ConnectionEvent::TransportLost).unwrap();
        assert_eq!(state, ConnectionState::Reconnecting);
        state = state.apply(ConnectionEvent::Connect).unwrap();
        state = state.apply(ConnectionEvent::HandshakeAccepted).unwrap();
        assert_eq!(state, ConnectionState::Connected);
    }

    #[test]
    fn a_failed_first_attempt_ends_failed_not_reconnecting() {
        let state = ConnectionState::Connecting;
        assert_eq!(
            state.apply(ConnectionEvent::TransportLost),
            Ok(ConnectionState::Failed)
        );
        assert_eq!(
            ConnectionState::Connecting.apply(ConnectionEvent::HandshakeRejected),
            Ok(ConnectionState::Failed)
        );
        // …and a failure can still be retried deliberately.
        assert_eq!(
            ConnectionState::Failed.apply(ConnectionEvent::Connect),
            Ok(ConnectionState::Connecting)
        );
    }

    #[test]
    fn illegal_connection_moves_are_refused() {
        assert_eq!(
            ConnectionState::Disconnected.apply(ConnectionEvent::HandshakeAccepted),
            Err(StateError::Connection {
                state: ConnectionState::Disconnected,
                event: ConnectionEvent::HandshakeAccepted
            })
        );
        assert_eq!(
            ConnectionState::Failed.apply(ConnectionEvent::TransportLost),
            Err(StateError::Connection {
                state: ConnectionState::Failed,
                event: ConnectionEvent::TransportLost
            })
        );
    }

    #[test]
    fn a_closed_connection_stays_closed_until_a_new_connect() {
        let state = ConnectionState::Connected
            .apply(ConnectionEvent::Close)
            .unwrap();
        assert_eq!(state, ConnectionState::Disconnected);
        assert!(!state.is_live());
    }

    #[test]
    fn a_stream_negotiates_pauses_and_resumes() {
        let mut state = StreamState::Negotiating;
        state = state.apply(StreamEvent::Ready).unwrap();
        assert_eq!(state, StreamState::Active);
        state = state.apply(StreamEvent::Pause).unwrap();
        assert_eq!(state, StreamState::Paused);
        state = state.apply(StreamEvent::Resume).unwrap();
        assert_eq!(state, StreamState::Active);
        state = state.apply(StreamEvent::Renegotiate).unwrap();
        assert_eq!(state, StreamState::Negotiating);
        state = state.apply(StreamEvent::Ready).unwrap();
        assert_eq!(state, StreamState::Active);
    }

    #[test]
    fn terminal_stream_states_are_terminal() {
        for terminal in [StreamState::Closed, StreamState::Failed] {
            for event in [
                StreamEvent::Ready,
                StreamEvent::Pause,
                StreamEvent::Resume,
                StreamEvent::Renegotiate,
                StreamEvent::Close,
                StreamEvent::Fail,
            ] {
                assert!(
                    terminal.apply(event).is_err(),
                    "{terminal:?} must not accept {event:?}"
                );
            }
            assert!(!terminal.is_live());
        }
    }

    #[test]
    fn a_stream_cannot_pause_before_it_is_ready() {
        assert_eq!(
            StreamState::Negotiating.apply(StreamEvent::Pause),
            Err(StateError::Stream {
                state: StreamState::Negotiating,
                event: StreamEvent::Pause
            })
        );
    }
}
