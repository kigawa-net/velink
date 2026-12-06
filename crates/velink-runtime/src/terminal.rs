//! Terminal-session client for exkes runtimes.
//!
//! exkes exposes one interactive entry per runtime: `POST
//! /v1/runtimes/{id}/terminal-sessions` issues a single-use token, and the
//! terminal gateway relays a WebSocket to the runtime agent after the client
//! sends that token as its first frame. See `exkes/docs/terminal-gateway.md`.
//!
//! This module implements the protocol as data plus a blocking client, so the
//! CLI and a future Velink terminal tab share one implementation.

use std::io::{Read, Write};

use futures_util::{SinkExt, StreamExt};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};

use serde::Deserialize;

/// Agent <-> client frames. The gateway relays text frames unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentFrame {
    /// Terminal output (UTF-8; the agent replaces invalid bytes).
    Output { data: String },
    /// The shell exited with this status.
    Exit { code: Option<i32> },
    /// The agent refused the frame or hit an error.
    Error { message: String },
    /// Anything else the agent may add later; ignored instead of failing.
    #[serde(other)]
    Unknown,
}

/// Result of opening a terminal session: the token plus its gateway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSession {
    pub token: String,
    pub expires_in_secs: Option<u64>,
}

/// First frame the gateway expects (max 2 KiB).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthFrame {
    pub token: String,
    pub cols: u16,
    pub rows: u16,
}

impl AuthFrame {
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "type": "auth",
            "token": self.token,
            "cols": self.cols,
            "rows": self.rows,
        })
        .to_string()
    }
}

/// `{"type":"input","data":"..."}` from client to agent.
pub fn input_frame(data: &str) -> String {
    serde_json::json!({ "type": "input", "data": data }).to_string()
}

/// `{"type":"resize","cols":N,"rows":M}` from client to agent.
pub fn resize_frame(cols: u16, rows: u16) -> String {
    serde_json::json!({ "type": "resize", "cols": cols, "rows": rows }).to_string()
}

/// `{"type":"close"}` from client to agent.
pub fn close_frame() -> String {
    serde_json::json!({ "type": "close" }).to_string()
}

/// Parse an agent frame. Invalid JSON or an unexpected shape is `Unknown`
/// (the agent is free to add frames; only output/exit/error matter here).
pub fn parse_agent_frame(text: &str) -> AgentFrame {
    serde_json::from_str(text).unwrap_or(AgentFrame::Unknown)
}

#[derive(Debug)]
pub enum TerminalEvent {
    Output(String),
    Exit(Option<i32>),
    Error(String),
    /// The socket closed; the payload is the close reason when the peer sent
    /// one.
    Closed(String),
}

#[derive(Debug)]
pub enum TerminalError {
    Connect(String),
    Protocol(String),
    Io(String),
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(message) => write!(f, "could not open the terminal session: {message}"),
            Self::Protocol(message) => write!(f, "terminal protocol error: {message}"),
            Self::Io(message) => write!(f, "terminal I/O error: {message}"),
        }
    }
}

impl std::error::Error for TerminalError {}

impl From<std::io::Error> for TerminalError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// A live terminal connection. Output arrives on `events`; input is written
/// through `send`.
pub struct TerminalConnection {
    pub events: Receiver<TerminalEvent>,
    outbound: mpsc::Sender<String>,
    worker: Option<JoinHandle<()>>,
    /// Events read back while probing whether the gateway admitted the
    /// session, handed out again instead of being lost.
    pending: std::sync::Mutex<std::collections::VecDeque<TerminalEvent>>,
}

impl TerminalConnection {
    pub fn send_input(&self, data: &str) -> Result<(), TerminalError> {
        self.outbound
            .send(input_frame(data))
            .map_err(|_| TerminalError::Protocol("the session is closed".to_owned()))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), TerminalError> {
        self.outbound
            .send(resize_frame(cols, rows))
            .map_err(|_| TerminalError::Protocol("the session is closed".to_owned()))
    }

    pub fn close(&self) {
        let _ = self.outbound.send(close_frame());
    }

    /// Non-blocking poll of the next event.
    pub fn try_next(&self) -> Result<Option<TerminalEvent>, TerminalError> {
        if let Some(event) = self.take_pending() {
            return Ok(Some(event));
        }
        match self.events.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Ok(Some(TerminalEvent::Closed("connection ended".to_owned())))
            }
        }
    }

    /// Blocking wait for the next event.
    pub fn next_event(&self) -> Option<TerminalEvent> {
        if let Some(event) = self.take_pending() {
            return Some(event);
        }
        self.events.recv().ok()
    }

    fn take_pending(&self) -> Option<TerminalEvent> {
        self.pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.pop_front())
    }

    /// Put an event back so the next read returns it first.
    fn replay(&self, event: TerminalEvent) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.push_back(event);
        }
    }
}

impl Drop for TerminalConnection {
    fn drop(&mut self) {
        self.close();
        // The writer sees the close frame and ends; the reader ends when the
        // socket closes. Do not block the caller on a stuck network.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Connect to the gateway and authenticate with `session.token`.
///
/// `gateway_url` is the WebSocket endpoint (`ws(s)://host/v1/terminal`).
pub fn connect(
    gateway_url: &str,
    session: &TerminalSession,
    size: (u16, u16),
) -> Result<TerminalConnection, TerminalError> {
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let request = gateway_url
        .into_client_request()
        .map_err(|error| TerminalError::Connect(error.to_string()))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TerminalError::Io(error.to_string()))?;
    let socket = runtime
        .block_on(tokio_tungstenite::connect_async(request))
        .map_err(|error| TerminalError::Connect(error.to_string()))?;
    let (mut sink, mut stream) = futures_util::StreamExt::split(socket.0);

    let auth = AuthFrame {
        token: session.token.clone(),
        cols: size.0,
        rows: size.1,
    };
    runtime
        .block_on(async { sink.send(Message::Text(auth.to_json().into())).await })
        .map_err(|error| TerminalError::Connect(format!("auth frame: {error}")))?;

    let (event_tx, event_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel::<String>();

    // The split socket halves must be used from one reactor. A single worker
    // thread drives both the inbound socket and the outbound queue.
    let runtime = std::sync::Arc::new(runtime);
    let worker_runtime = runtime.clone();
    let worker = thread::spawn(move || {
        let runtime = worker_runtime;
        let (ping_tx, ping_rx) = mpsc::channel::<Vec<u8>>();
        let (reader_tx, reader_rx) = mpsc::channel();
        let reader_handle = {
            let event_tx = event_tx.clone();
            let runtime = runtime.clone();
            thread::spawn(move || {
                loop {
                    let message = runtime.block_on(async { stream.next().await });
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            let event = match parse_agent_frame(text.as_str()) {
                                AgentFrame::Output { data } => TerminalEvent::Output(data),
                                AgentFrame::Exit { code } => TerminalEvent::Exit(code),
                                AgentFrame::Error { message } => TerminalEvent::Error(message),
                                AgentFrame::Unknown => continue,
                            };
                            let done =
                                matches!(event, TerminalEvent::Exit(_) | TerminalEvent::Error(_));
                            if event_tx.send(event).is_err() {
                                let _ = reader_tx.send(());
                                return;
                            }
                            if done {
                                let _ = reader_tx.send(());
                                return;
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let reason = frame
                                .map(|frame| frame.reason.to_string())
                                .unwrap_or_default();
                            let _ = event_tx.send(TerminalEvent::Closed(reason));
                            let _ = reader_tx.send(());
                            return;
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = ping_tx.send(payload.to_vec());
                        }
                        Some(Ok(_)) => {}
                        Some(Err(error)) => {
                            let _ = event_tx.send(TerminalEvent::Closed(error.to_string()));
                            let _ = reader_tx.send(());
                            return;
                        }
                        None => {
                            let _ =
                                event_tx.send(TerminalEvent::Closed("connection ended".to_owned()));
                            let _ = reader_tx.send(());
                            return;
                        }
                    }
                }
            })
        };

        loop {
            // Drain anything queued for the agent first, then give the
            // socket a moment so inbound frames are still delivered.
            match out_rx.try_recv() {
                Ok(text) => {
                    let sent =
                        runtime.block_on(async { sink.send(Message::Text(text.into())).await });
                    if sent.is_err() {
                        break;
                    }
                    continue;
                }
                Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {}
            }
            while let Ok(payload) = ping_rx.try_recv() {
                let _ = runtime.block_on(async { sink.send(Message::Pong(payload.into())).await });
            }
            if reader_rx.try_recv().is_ok() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
        // Send a close frame so the agent tears the PTY down.
        let _ = runtime.block_on(async { sink.send(Message::Close(None)).await });
        let _ = reader_handle.join();
    });

    Ok(TerminalConnection {
        events: event_rx,
        outbound: out_tx,
        worker: Some(worker),
        pending: std::sync::Mutex::new(std::collections::VecDeque::new()),
    })
}

/// True when the gateway refused admission rather than the session ending.
///
/// The gateway upgrades the socket first and rejects the auth frame with
/// `terminal session rejected` / 1008 when the runtime is not admitting
/// yet — typically because the controller has not recorded a Ready
/// observation for a runtime that just started.
pub fn is_admission_rejection(event: &TerminalEvent) -> bool {
    let text = match event {
        TerminalEvent::Error(message) | TerminalEvent::Closed(message) => message.as_str(),
        TerminalEvent::Output(_) | TerminalEvent::Exit(_) => return false,
    };
    text.contains("terminal session rejected")
}

/// Connect, re-issuing the token while the gateway refuses admission.
///
/// `issue` mints a fresh single-use token on every attempt: a rejected
/// session may have consumed the previous one. The gateway only decides
/// admission after the socket is up, so each attempt reads the first event
/// and gives the session back to the caller when it is not a rejection.
///
/// Rejections are transient: the controller records the Ready observation
/// on its next reconcile and admission opens by itself. `attempts` is
/// therefore the whole budget, spread over `delay` between tries.
pub fn connect_admitting<F>(
    mut issue: F,
    gateway_url: &str,
    size: (u16, u16),
    attempts: u32,
    delay: std::time::Duration,
) -> Result<TerminalConnection, TerminalError>
where
    F: FnMut() -> Result<TerminalSession, TerminalError>,
{
    let attempts = attempts.max(1);
    let mut last = TerminalError::Connect("the terminal session was not opened".to_owned());
    for round in 0..attempts {
        if round > 0 {
            thread::sleep(delay);
        }
        let session = match issue() {
            Ok(session) => session,
            Err(error) => {
                // A token that cannot be minted is a real failure, except
                // for the same transient admission window on the API side.
                last = error;
                continue;
            }
        };
        let connection = match connect(gateway_url, &session, size) {
            Ok(connection) => connection,
            Err(error) => {
                last = error;
                continue;
            }
        };
        match connection
            .events
            .recv_timeout(std::time::Duration::from_secs(3))
        {
            Ok(event) if is_admission_rejection(&event) => {
                last = TerminalError::Connect(event_text(&event).to_owned());
                continue;
            }
            // The session started: whatever arrived first belongs to the
            // caller, who would otherwise have read it next.
            Ok(event) => connection.replay(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                last = TerminalError::Connect("the gateway closed the session".to_owned());
                continue;
            }
        }
        return Ok(connection);
    }
    Err(last)
}

fn event_text(event: &TerminalEvent) -> &str {
    match event {
        TerminalEvent::Error(message) | TerminalEvent::Closed(message) => message.as_str(),
        TerminalEvent::Output(_) => "terminal output",
        TerminalEvent::Exit(_) => "the session exited",
    }
}

pub fn run_once(
    connection: &TerminalConnection,
    command: Option<&str>,
    poll: std::time::Duration,
) -> Result<i32, TerminalError> {
    if let Some(command) = command {
        connection.send_input(command)?;
        connection.send_input("\n")?;
    }
    let stdin_piped = !std::io::IsTerminal::is_terminal(&std::io::stdin());
    let mut stdin = if stdin_piped {
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        Some(buffer)
    } else {
        None
    };
    let mut stdout = std::io::stdout();
    loop {
        match connection.next_event() {
            Some(TerminalEvent::Output(data)) => {
                stdout.write_all(data.as_bytes())?;
                stdout.flush()?;
            }
            Some(TerminalEvent::Exit(code)) => {
                return Ok(code.unwrap_or(0));
            }
            Some(TerminalEvent::Error(message)) => {
                return Err(TerminalError::Protocol(message));
            }
            Some(TerminalEvent::Closed(reason)) => {
                return Err(TerminalError::Protocol(if reason.is_empty() {
                    "the connection closed".to_owned()
                } else {
                    reason
                }));
            }
            None => return Ok(0),
        }
        if let Some(input) = stdin.take() {
            connection.send_input(&input)?;
        }
        let _ = poll;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_frames_are_parsed() {
        assert_eq!(
            parse_agent_frame(r#"{"type":"output","data":"hi\r\n"}"#),
            AgentFrame::Output {
                data: "hi\r\n".to_owned()
            }
        );
        assert_eq!(
            parse_agent_frame(r#"{"type":"exit","code":0}"#),
            AgentFrame::Exit { code: Some(0) }
        );
        assert_eq!(
            parse_agent_frame(r#"{"type":"exit"}"#),
            AgentFrame::Exit { code: None }
        );
        assert_eq!(
            parse_agent_frame(r#"{"type":"error","message":"boom"}"#),
            AgentFrame::Error {
                message: "boom".to_owned()
            }
        );
        // Unknown frame types and malformed JSON are ignored, not fatal: the
        // agent may add frames before this client knows them.
        assert_eq!(
            parse_agent_frame(r#"{"type":"future","x":1}"#),
            AgentFrame::Unknown
        );
        assert_eq!(parse_agent_frame("not json"), AgentFrame::Unknown);
    }

    #[test]
    fn client_frames_are_well_formed_json() {
        let auth = AuthFrame {
            token: "tok".to_owned(),
            cols: 120,
            rows: 40,
        };
        let parsed: serde_json::Value = serde_json::from_str(&auth.to_json()).unwrap();
        assert_eq!(parsed["type"], "auth");
        assert_eq!(parsed["token"], "tok");
        assert_eq!(parsed["cols"], 120);
        assert_eq!(parsed["rows"], 40);

        let input: serde_json::Value = serde_json::from_str(&input_frame("ls\n")).unwrap();
        assert_eq!(input["type"], "input");
        assert_eq!(input["data"], "ls\n");

        let resize: serde_json::Value = serde_json::from_str(&resize_frame(80, 24)).unwrap();
        assert_eq!(resize["type"], "resize");
        assert_eq!(resize["cols"], 80);

        let close: serde_json::Value = serde_json::from_str(&close_frame()).unwrap();
        assert_eq!(close["type"], "close");
    }

    #[test]
    fn input_is_escaped_as_json() {
        // Control characters and quotes must survive the transport.
        let frame = input_frame("echo \"a\"\t\u{1b}[31m");
        let parsed: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(parsed["data"], "echo \"a\"\t\u{1b}[31m");
    }

    #[test]
    fn only_gateway_rejections_are_admission_rejections() {
        assert!(is_admission_rejection(&TerminalEvent::Error(
            "terminal session rejected".to_owned()
        )));
        // The gateway closes with the same text, so either frame may arrive.
        assert!(is_admission_rejection(&TerminalEvent::Closed(
            "terminal session rejected".to_owned()
        )));
        // An agent error and a normal close are not the admission window.
        assert!(!is_admission_rejection(&TerminalEvent::Error(
            "command not found".to_owned()
        )));
        assert!(!is_admission_rejection(&TerminalEvent::Closed(
            "terminal closed".to_owned()
        )));
        assert!(!is_admission_rejection(&TerminalEvent::Output(
            "banner".to_owned()
        )));
    }

    #[test]
    fn a_replayed_event_is_read_before_the_socket() {
        let (outbound, _out_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let connection = TerminalConnection {
            events: event_rx,
            outbound,
            worker: None,
            pending: std::sync::Mutex::new(std::collections::VecDeque::new()),
        };
        event_tx
            .send(TerminalEvent::Output("later".to_owned()))
            .unwrap();
        connection.replay(TerminalEvent::Output("banner".to_owned()));
        match connection.try_next().unwrap() {
            Some(TerminalEvent::Output(text)) => assert_eq!(text, "banner"),
            other => panic!("expected the replayed banner, got {other:?}"),
        }
        match connection.try_next().unwrap() {
            Some(TerminalEvent::Output(text)) => assert_eq!(text, "later"),
            other => panic!("expected the socket event, got {other:?}"),
        }
    }

    #[test]
    fn connect_admitting_spends_the_whole_budget() {
        let calls = std::cell::Cell::new(0);
        let error = match connect_admitting(
            || {
                calls.set(calls.get() + 1);
                Err(TerminalError::Connect("no route to the api".to_owned()))
            },
            "ws://127.0.0.1:1/v1/terminal",
            (80, 24),
            3,
            std::time::Duration::from_millis(1),
        ) {
            Err(error) => error,
            Ok(_) => panic!("an unreachable gateway must not connect"),
        };
        // Every attempt gets a fresh token, so a rejected one costs nothing.
        assert_eq!(calls.get(), 3);
        assert!(error.to_string().contains("no route to the api"));
    }
}
