mod k8s_manager;
mod vnc_server;

use futures_util::{SinkExt, StreamExt};
use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Request, Response},
    http::StatusCode,
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

struct SessionGuard(Arc<AtomicBool>);
impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// Inspect the request line without consuming bytes needed by the WebSocket handshake.
// Kubernetes probes are plain HTTP and must be handled before tungstenite validates
// the Upgrade headers. Bound both request-line length and time for slow peers.
async fn health_request(stream: &mut TcpStream) -> Result<bool> {
    let mut buffer = [0; 1024];
    let health = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let count = stream.peek(&mut buffer).await?;
            if count == 0 {
                return Err("peer closed before HTTP request".into());
            }
            if let Some(end) = buffer[..count].iter().position(|&byte| byte == b'\n') {
                let line = &buffer[..=end];
                return Result::Ok(
                    line == b"GET /healthz HTTP/1.1\r\n" || line == b"GET /healthz HTTP/1.0\r\n",
                );
            }
            if count == buffer.len() {
                return Err("HTTP request line too long".into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await??;
    if health {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(stream.read_u8().await?);
                if header.len() > 16 * 1024 {
                    return Err("HTTP headers too long".into());
                }
            }
            Result::Ok(())
        })
        .await??;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n")
            .await?;
        stream.shutdown().await?;
    }
    Ok(health)
}

async fn connection(
    mut stream: TcpStream,
    port: u16,
    active: Arc<AtomicBool>,
    allowed: Arc<Vec<String>>,
    width: u16,
    height: u16,
) -> Result<()> {
    if health_request(&mut stream).await? {
        return Ok(());
    }
    stream.set_nodelay(true)?;
    let mut guard = None;
    // Which protocol the accepted socket speaks: `/vnc` relays raw RFB bytes,
    // `/vdsp` speaks the display protocol and carries RFB inside it.
    let mut vdsp = false;
    let websocket = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
            let path = request.uri().path();
            let status = match path {
                "/vnc" | "/vdsp" if !authorized(request, &allowed) => {
                    eprintln!(
                        "velink-remote: rejected forwarded user {:?}",
                        forwarded_user(request)
                    );
                    StatusCode::FORBIDDEN
                }
                "/vnc" | "/vdsp"
                    if active
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok() =>
                {
                    guard = Some(SessionGuard(active.clone()));
                    vdsp = path == "/vdsp";
                    return Ok(response);
                }
                "/vnc" | "/vdsp" => StatusCode::CONFLICT,
                _ => StatusCode::NOT_FOUND,
            };
            let mut response =
                tokio_tungstenite::tungstenite::http::Response::new(Some(format!("{status}\n")));
            *response.status_mut() = status;
            Err(response)
        }),
    )
    .await??;
    let _guard = guard;
    if vdsp {
        return vdsp_connection(websocket, port, width, height).await;
    }
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    tcp.set_nodelay(true)?;
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let (mut ws_write, mut ws_read) = websocket.split();
    let upstream = async {
        while let Some(message) = ws_read.next().await {
            match message? {
                Message::Binary(data) => tcp_write.write_all(&data).await?,
                Message::Close(_) => break,
                Message::Text(_) => return Err("VNC requires binary WebSocket messages".into()),
                _ => {}
            }
        }
        Result::Ok(())
    };
    let downstream = async {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = tcp_read.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            ws_write
                .send(Message::Binary(buffer[..count].to_vec().into()))
                .await?;
        }
        Result::Ok(())
    };
    tokio::select! { result = upstream => result, result = downstream => result }
}

/// Speak VDSP to the client and carry the RFB stream inside it.
///
/// Nothing is relayed before the handshake settles codec and geometry. After
/// that the socket carries video frames towards the client and control or
/// input frames towards us, and the VNC server only ever sees RFB.
async fn vdsp_connection(
    websocket: tokio_tungstenite::WebSocketStream<TcpStream>,
    port: u16,
    width: u16,
    height: u16,
) -> Result<()> {
    use velink_vdsp::{
        AgentAction, AgentCaps, AgentRelay, ClientHello, Codec, ControlMessage, PROTOCOL_VERSION,
    };

    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    tcp.set_nodelay(true)?;
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let (mut ws_write, mut ws_read) = websocket.split();

    let caps = AgentCaps {
        version: PROTOCOL_VERSION,
        // Phase 1 relays the RFB stream; encoding arrives in a later phase.
        codecs: vec![Codec::Rfb],
        max_width: width,
        max_height: height,
        runtime_generation: 0,
    };
    let mut relay = AgentRelay::new(&caps);

    let hello = match ws_read.next().await {
        Some(Ok(Message::Text(text))) => {
            let message = ControlMessage::from_json(text.as_str())
                .map_err(|error| format!("bad hello frame: {error}"))?;
            ClientHello::from_body(&message.body).ok_or("expected a hello frame")?
        }
        Some(Ok(other)) => return Err(format!("expected a hello frame, got {other:?}").into()),
        Some(Err(error)) => return Err(error.into()),
        None => return Err("client closed before the hello".into()),
    };
    for body in relay.accept_hello(&hello, &caps)? {
        let message = ControlMessage::new(relay.session().control_stamp(), body);
        ws_write
            .send(Message::Text(message.to_json()?.into()))
            .await?;
    }

    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = tokio::select! {
            count = tcp_read.read(&mut buffer) => count?,
            message = ws_read.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if let AgentAction::ToServer(bytes) = relay.on_client_text(text.as_str())? {
                            tcp_write.write_all(&bytes).await?;
                        }
                    }
                    Some(Ok(Message::Binary(data))) => {
                        // Phase 1: the viewer's RFB input stream rides binary
                        // frames until the client speaks semantic input.
                        let bytes = relay.on_client_binary(&data);
                        if !bytes.is_empty() {
                            tcp_write.write_all(&bytes).await?;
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
        let frame = relay.on_server_bytes(&buffer[..count]);
        ws_write
            .send(Message::Binary(frame.encode().into()))
            .await?;
    }
    Ok(())
}

fn forwarded_user(request: &Request) -> String {
    request
        .headers()
        .get("x-forwarded-user")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Requests forwarded by oauth2-proxy carry the authenticated user in
/// `X-Forwarded-User`. When `VELINK_ALLOWED_USERS` is configured, anything else
/// is rejected before the single session slot is reserved.
fn authorized(request: &Request, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let user = forwarded_user(request);
    !user.is_empty() && allowed.iter().any(|candidate| candidate == &user)
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = k8s_manager::config_from_env()?;
    let mut desktop = vnc_server::VncServer::start(&config)?;
    let listener = TcpListener::bind(config.listen_address).await?;
    eprintln!(
        "velink-remote: {} / {:?}, ws://{}/vnc",
        config.namespace, config.pod_name, config.listen_address
    );
    let active = Arc::new(AtomicBool::new(false));
    let allowed: Arc<Vec<String>> = Arc::new(
        std::env::var("VELINK_ALLOWED_USERS")
            .unwrap_or_default()
            .split(',')
            .map(|user| user.trim().to_ascii_lowercase())
            .filter(|user| !user.is_empty())
            .collect(),
    );
    if allowed.is_empty() {
        eprintln!("velink-remote: no user allowlist configured");
    } else {
        eprintln!(
            "velink-remote: {} allowed user(s) via X-Forwarded-User",
            allowed.len()
        );
    }
    let mut tasks = tokio::task::JoinSet::new();
    let mut health = tokio::time::interval(Duration::from_secs(1));
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = health.tick() => desktop.check()?,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            result = listener.accept() => {
                let (stream, _) = result?;
                let active = active.clone();
                let allowed = allowed.clone();
                let port = config.vnc_port;
                let (width, height) = (config.width, config.height);
                tasks.spawn(async move {
                    if let Err(error) =
                        connection(stream, port, active, allowed, width, height).await
                    {
                        eprintln!("connection ended: {error}");
                    }
                });
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_with_user(user: Option<&str>) -> Request {
        let mut builder = Request::builder().uri("/vnc");
        if let Some(user) = user {
            builder = builder.header("x-forwarded-user", user);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn allowlist_is_open_when_unconfigured() {
        let allowed: Vec<String> = Vec::new();
        assert!(authorized(&request_with_user(None), &allowed));
        assert!(authorized(
            &request_with_user(Some("anyone@example")),
            &allowed
        ));
    }

    #[test]
    fn allowlist_matches_forwarded_user_case_insensitively() {
        let allowed = vec!["account@kigawa.net".to_string()];
        assert!(authorized(
            &request_with_user(Some("Account@Kigawa.net")),
            &allowed
        ));
        assert!(!authorized(
            &request_with_user(Some("someone@example.com")),
            &allowed
        ));
        assert!(!authorized(&request_with_user(None), &allowed));
    }

    #[tokio::test]
    async fn plain_http_probe_does_not_reserve_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let active = Arc::new(AtomicBool::new(false));
        let server_active = active.clone();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            connection(stream, 1, server_active, Arc::new(Vec::new()), 1280, 720)
                .await
                .unwrap();
        });
        let mut client = TcpStream::connect(address).await.unwrap();
        // Also exercise a fragmented HTTP request line.
        client.write_all(b"GET /heal").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        client
            .write_all(b"thz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(!active.load(Ordering::Acquire));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_bridges_bidirectionally_and_rejects_second_viewer() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let vnc = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = vnc.local_addr().unwrap().port();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let active = Arc::new(AtomicBool::new(false));
            let server_active = active.clone();
            let (finished, done) = tokio::sync::oneshot::channel();
            let acceptor = tokio::spawn(async move {
                let (first, _) = listener.accept().await.unwrap();
                let first_active = server_active.clone();
                let first = tokio::spawn(async move {
                    let _ = connection(first, port, first_active, Arc::new(Vec::new()), 1280, 720)
                        .await;
                    let _ = finished.send(());
                });
                let (second, _) = listener.accept().await.unwrap();
                assert!(
                    connection(second, port, server_active, Arc::new(Vec::new()), 1280, 720)
                        .await
                        .is_err()
                );
                first.await.unwrap();
            });
            let (mut viewer, _) = tokio_tungstenite::connect_async(format!("ws://{address}/vnc"))
                .await
                .unwrap();
            let (mut backend, _) = vnc.accept().await.unwrap();
            backend.write_all(b"RFB 003.008\n").await.unwrap();
            assert_eq!(
                viewer.next().await.unwrap().unwrap().into_data(),
                b"RFB 003.008\n"[..]
            );
            viewer
                .send(Message::Binary(vec![4, 1, 0, 0, 0, 0, 0, 65].into()))
                .await
                .unwrap();
            let mut input = [0; 8];
            backend.read_exact(&mut input).await.unwrap();
            assert_eq!(input, [4, 1, 0, 0, 0, 0, 0, 65]);
            let second = tokio_tungstenite::connect_async(format!("ws://{address}/vnc"))
                .await
                .unwrap_err();
            match second {
                tokio_tungstenite::tungstenite::Error::Http(response) => {
                    assert_eq!(response.status(), StatusCode::CONFLICT)
                }
                error => panic!("expected HTTP conflict, got {error}"),
            }
            viewer.close(None).await.unwrap();
            done.await.unwrap();
            assert!(!active.load(Ordering::Acquire));
            acceptor.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// The display protocol, end to end: handshake, video one way, RFB the
    /// other. The stand-in VNC server only ever sees RFB bytes, so the test
    /// proves VDSP is a layer around it rather than a replacement for it.
    #[tokio::test]
    async fn vdsp_negotiates_then_carries_the_vnc_stream() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let vnc = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = vnc.local_addr().unwrap().port();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let active = Arc::new(AtomicBool::new(false));
            let server_active = active.clone();
            let acceptor = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                connection(stream, port, server_active, Arc::new(Vec::new()), 1280, 720)
                    .await
                    .unwrap();
            });

            let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}/vdsp"))
                .await
                .unwrap();
            let (mut sink, mut source) = ws.split();
            // The agent opens its side of the VNC connection during setup.
            let (mut backend, _) = vnc.accept().await.unwrap();

            // The client adapter drives the handshake, not ad-hoc JSON.
            let mut client = velink_vdsp::ClientRelay::new();
            let hello = client.hello(1920, 1080).unwrap();
            sink.send(Message::Text(hello.to_json().unwrap().into()))
                .await
                .unwrap();
            // Welcome, SurfaceCreated and StreamReady, in that order.
            for _ in 0..3 {
                let Some(Ok(Message::Text(text))) = source.next().await else {
                    panic!("expected control frames after the hello");
                };
                let message = velink_vdsp::ControlMessage::from_json(text.as_str()).unwrap();
                if matches!(message.body, velink_vdsp::ControlBody::Welcome { .. }) {
                    client.accept_welcome(&message).unwrap();
                } else {
                    client.on_agent_text(text.as_str()).unwrap();
                }
            }
            assert_eq!(client.session().codec, Some(velink_vdsp::Codec::Rfb));
            // The agent caps at the framebuffer, not at what the client asked.
            assert_eq!(
                (client.session().width, client.session().height),
                (1280, 720)
            );
            assert_eq!(
                client.session().stream(velink_vdsp::relay::DISPLAY_SURFACE),
                Some(velink_vdsp::StreamState::Active)
            );

            // The VNC greeting arrives wrapped in a video frame.
            backend.write_all(b"RFB 003.008\n").await.unwrap();
            let Some(Ok(Message::Binary(bytes))) = source.next().await else {
                panic!("expected a video frame");
            };
            let frame = velink_vdsp::VideoFrame::decode(&bytes).unwrap();
            assert_eq!(frame.surface, velink_vdsp::relay::DISPLAY_SURFACE);
            assert_eq!(client.on_video(&frame).unwrap(), b"RFB 003.008\n");

            // The viewer's RFB bytes ride binary frames; semantic input is
            // translated into RFB by the agent.
            sink.send(Message::Binary(
                client.on_viewer_bytes(b"RFB 003.008\n").into(),
            ))
            .await
            .unwrap();
            let input = client.session().input(velink_vdsp::InputBody::PointerDown {
                x: 10.0,
                y: 20.0,
                button: 1,
            });
            sink.send(Message::Text(input.to_json().unwrap().into()))
                .await
                .unwrap();

            let mut seen = Vec::new();
            let mut chunk = [0u8; 64];
            while seen.len() < 18 {
                let count = backend.read(&mut chunk).await.unwrap();
                assert!(
                    count > 0,
                    "the VNC server saw only {} of 18 bytes",
                    seen.len()
                );
                seen.extend_from_slice(&chunk[..count]);
            }
            assert_eq!(&seen[..12], b"RFB 003.008\n");
            assert_eq!(
                &seen[12..],
                &velink_vdsp::rfb::pointer_event(velink_vdsp::rfb::BUTTON_LEFT, 10, 20)
            );

            // Semantic keys travel the same path the desktop viewer now uses:
            // stamped by the client, translated by the agent's pressed map.
            // A release without the key leaves the button held, so Up follows.
            let down = client.input(velink_vdsp::InputBody::KeyDown {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
                text: Some("a".to_owned()),
            });
            sink.send(Message::Text(down.to_json().unwrap().into()))
                .await
                .unwrap();
            let up = client.input(velink_vdsp::InputBody::KeyUp {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
            });
            sink.send(Message::Text(up.to_json().unwrap().into()))
                .await
                .unwrap();

            let mut keys = Vec::new();
            let mut chunk = [0u8; 64];
            while keys.len() < 16 {
                let count = backend.read(&mut chunk).await.unwrap();
                assert!(
                    count > 0,
                    "the VNC server saw only {} of 16 key bytes",
                    keys.len()
                );
                keys.extend_from_slice(&chunk[..count]);
            }
            assert_eq!(&keys[..8], &velink_vdsp::rfb::key_event(0x61, true));
            assert_eq!(&keys[8..], &velink_vdsp::rfb::key_event(0x61, false));

            sink.close().await.unwrap();
            acceptor.await.unwrap();
            // The single-session slot is free again for the next client.
            assert!(!active.load(Ordering::Acquire));
        })
        .await
        .unwrap();
    }
}
