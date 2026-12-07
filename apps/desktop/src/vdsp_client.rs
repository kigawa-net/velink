//! VDSP client bridge: negotiate the display protocol around the RFB stream.
//!
//! The viewer does not know which transport it is on. This bridge speaks
//! VDSP to the agent and hands the viewer a plain byte stream, so the same
//! RFB decoder runs against `/vnc` and `/vdsp`.

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderValue, header::AUTHORIZATION},
};
use velink_vdsp::{ClientRelay, ControlMessage, VideoFrame};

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
    loop {
        let count = tokio::select! {
            count = read.read(&mut buffer) => count?,
            message = source.next() => {
                match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        let frame = VideoFrame::decode(&bytes)?;
                        let payload = client.on_video(&frame)?;
                        write.write_all(&payload).await?;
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
}
