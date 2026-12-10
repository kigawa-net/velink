//! RFB 3.8 viewer: ZRLE, Hextile and Raw pixels over binary WebSocket messages.
use eframe::egui;
use futures_util::{SinkExt, StreamExt};
use minifb::{Key, MouseButton, MouseMode, ScaleMode, Window, WindowOptions};
use miniz_oxide::{
    DataFormat, MZError, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    error::Error,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
};
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderValue, header::AUTHORIZATION},
};
use velink_core::remote::{RemoteSession, VncConnectionState};

use crate::theme;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
const MAX_PIXELS: usize = 16_777_216;
const MAX_TEXT: usize = 1024 * 1024;
// Advertised in SetEncodings, most compact first.
const ENCODING_RAW: i32 = 0;
const ENCODING_HEXTILE: i32 = 5;
const ENCODING_ZRLE: i32 = 16;
const PIXEL_BYTES: usize = 4;
// bpp=32 with a 24-bit depth: ZRLE sends 3-byte compressed pixels.
const COMPRESSED_PIXEL_BYTES: usize = 3;
const ZRLE_TILE: usize = 64;
const HEXTILE_TILE: usize = 16;

#[derive(Default)]
pub(crate) struct Frame {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) pixels: Vec<u32>,
    /// Incremented whenever a rectangle is written, so the window only redraws
    /// when something changed.
    pub(crate) generation: u64,
}
pub(crate) struct Shared {
    pub(crate) session: RemoteSession,
    pub(crate) frame: Frame,
}

pub(crate) type State = Arc<Mutex<Shared>>;

/// Bearer credentials for `wss://` endpoints, plus where the token is stored.
#[derive(Clone)]
pub struct Credentials {
    pub access_token: String,
    pub token_path: Option<std::path::PathBuf>,
}

pub(crate) fn rejected_message(status: u16) -> String {
    format!(
        "server rejected the access token (HTTP {status}): the token is invalid or expired. \
         The saved login was discarded; run velink again to log in."
    )
}

async fn bridge(
    url: &str,
    credentials: Option<Credentials>,
    stream: tokio::io::DuplexStream,
) -> Result<()> {
    let mut request = url.into_client_request()?;
    if let Some(c) = &credentials {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", c.access_token))?;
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
        Err(e) => return Err(e.into()),
    };
    let (mut sink, mut source) = ws.split();
    let (mut read, mut write) = tokio::io::split(stream);
    let incoming = async {
        while let Some(message) = source.next().await {
            match message? {
                Message::Binary(data) => write.write_all(&data).await?,
                Message::Close(_) => break,
                Message::Text(_) => return Err("expected binary VNC data".into()),
                _ => {}
            }
        }
        Result::Ok(())
    };
    let outgoing = async {
        let mut buffer = vec![0; 65536];
        loop {
            let n = read.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            sink.send(Message::Binary(buffer[..n].to_vec().into()))
                .await?;
        }
        Result::Ok(())
    };
    tokio::select! { result = incoming => result, result = outgoing => result }
}

async fn bounded_text<R: AsyncRead + Unpin>(read: &mut R) -> Result<Vec<u8>> {
    let length = read.read_u32().await? as usize;
    if length > MAX_TEXT {
        return Err("RFB text exceeds 1 MiB".into());
    }
    let mut text = vec![0; length];
    read.read_exact(&mut text).await?;
    Ok(text)
}

async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    vnc_password: Option<&str>,
) -> Result<Frame> {
    let mut version = [0; 12];
    stream.read_exact(&mut version).await?;
    if &version != b"RFB 003.008\n" {
        return Err("server must support RFB 3.8".into());
    }
    stream.write_all(b"RFB 003.008\n").await?;
    let count = stream.read_u8().await?;
    if count == 0 {
        return Err(String::from_utf8_lossy(&bounded_text(stream).await?)
            .into_owned()
            .into());
    }
    let mut security = vec![0; count as usize];
    stream.read_exact(&mut security).await?;
    // Prefer no authentication; fall back to VNC password authentication.
    let selected = if security.contains(&1) {
        1
    } else if security.contains(&2) && vnc_password.is_some() {
        2
    } else if security.contains(&2) {
        return Err(
            "server requires a VNC password (set VELINK_VNC_PASSWORD or vnc_password in the config file)".into(),
        );
    } else {
        return Err(format!(
            "server offers no supported security type (got {security:?}; need None or VNC password authentication)"
        )
        .into());
    };
    stream.write_all(&[selected]).await?;
    if selected == 2 {
        let mut challenge = [0u8; 16];
        stream.read_exact(&mut challenge).await?;
        let response = vnc_auth_response(vnc_password.unwrap_or_default().as_bytes(), &challenge);
        stream.write_all(&response).await?;
    }
    if stream.read_u32().await? != 0 {
        return Err(String::from_utf8_lossy(&bounded_text(stream).await?)
            .into_owned()
            .into());
    }
    stream.write_all(&[1]).await?; // shared desktop; gateway enforces one viewer
    let width = stream.read_u16().await?;
    let height = stream.read_u16().await?;
    let count = usize::from(width) * usize::from(height);
    if count == 0 || count > MAX_PIXELS {
        return Err("invalid framebuffer dimensions".into());
    }
    let mut format = [0; 16];
    stream.read_exact(&mut format).await?;
    let _name = bounded_text(stream).await?;
    // SetPixelFormat: 32 bpp, 24-bit depth, little endian, true colour, RGB shifts 16/8/0.
    stream
        .write_all(&[
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ])
        .await?;
    // SetEncodings: ZRLE and Hextile keep the bandwidth low over the internet;
    // Raw stays advertised so an older server can still send the desktop.
    let mut encodings = vec![2, 0];
    encodings.extend(3u16.to_be_bytes());
    for encoding in [ENCODING_ZRLE, ENCODING_HEXTILE, ENCODING_RAW] {
        encodings.extend(encoding.to_be_bytes());
    }
    stream.write_all(&encodings).await?;
    stream
        .write_all(&update_request(width, height, false))
        .await?;
    Ok(Frame {
        width,
        height,
        pixels: vec![0; count],
        generation: 0,
    })
}

fn update_request(width: u16, height: u16, incremental: bool) -> Vec<u8> {
    let mut message = vec![3, u8::from(incremental), 0, 0, 0, 0];
    message.extend(width.to_be_bytes());
    message.extend(height.to_be_bytes());
    message
}

/// Single-block DES for RFB VNC Authentication (security type 2), vendored to
/// avoid a new dependency for one ECB encryption per connection.
mod des {
    const IP: [u8; 64] = [
        58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14,
        6, 64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11,
        3, 61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
    ];
    const FP: [u8; 64] = [
        40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62,
        30, 37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19,
        59, 27, 34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
    ];
    const E: [u8; 48] = [
        32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17,
        18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
    ];
    const P: [u8; 32] = [
        16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9,
        19, 13, 30, 6, 22, 11, 4, 25,
    ];
    const S: [[[u8; 16]; 4]; 8] = [
        [
            [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7],
            [0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8],
            [4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0],
            [15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
        ],
        [
            [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10],
            [3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5],
            [0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15],
            [13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
        ],
        [
            [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8],
            [13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1],
            [13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7],
            [1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
        ],
        [
            [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15],
            [13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9],
            [10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4],
            [3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
        ],
        [
            [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9],
            [14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6],
            [4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14],
            [11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
        ],
        [
            [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11],
            [10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8],
            [9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6],
            [4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
        ],
        [
            [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1],
            [13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6],
            [1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2],
            [6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
        ],
        [
            [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7],
            [1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2],
            [7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8],
            [2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
        ],
    ];
    const PC1: [u8; 56] = [
        57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3,
        60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45,
        37, 29, 21, 13, 5, 28, 20, 12, 4,
    ];
    const PC2: [u8; 48] = [
        14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41,
        52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
    ];
    const ROTATIONS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];

    fn permute(input: u64, input_bits: u32, table: &[u8]) -> u64 {
        let mut output = 0u64;
        for &position in table {
            output = (output << 1) | ((input >> (input_bits - u32::from(position))) & 1);
        }
        output
    }

    fn rotate28(value: u32, count: u32) -> u32 {
        ((value << count) | (value >> (28 - count))) & 0x0fff_ffff
    }

    pub(super) fn encrypt_block(key: &[u8; 8], block: &[u8; 8]) -> [u8; 8] {
        let mut subkeys = [0u64; 16];
        let permuted = permute(u64::from_be_bytes(*key), 64, &PC1);
        let (mut c, mut d) = ((permuted >> 28) as u32, (permuted & 0x0fff_ffff) as u32);
        for (index, subkey) in subkeys.iter_mut().enumerate() {
            c = rotate28(c, ROTATIONS[index]);
            d = rotate28(d, ROTATIONS[index]);
            *subkey = permute((u64::from(c) << 28) | u64::from(d), 56, &PC2);
        }
        let block = permute(u64::from_be_bytes(*block), 64, &IP);
        let (mut left, mut right) = ((block >> 32) as u32, (block & 0xffff_ffff) as u32);
        for subkey in subkeys {
            let next_left = right;
            let expanded = permute(u64::from(right), 32, &E);
            let mixed = expanded ^ subkey;
            let mut substituted = 0u32;
            for s in 0..8 {
                let chunk = (mixed >> (42 - s * 6)) & 0x3f;
                let row = (((chunk & 0x20) >> 4) | (chunk & 0x01)) as usize;
                let column = ((chunk >> 1) & 0x0f) as usize;
                substituted = (substituted << 4) | u32::from(S[s as usize][row][column]);
            }
            right = left ^ permute(u64::from(substituted), 32, &P) as u32;
            left = next_left;
        }
        permute((u64::from(right) << 32) | u64::from(left), 64, &FP).to_be_bytes()
    }
}

/// Answer a VNC Authentication challenge: each password byte is bit-mirrored
/// into an 8-byte DES key, then both challenge halves are ECB-encrypted.
fn vnc_password_key(password: &[u8]) -> [u8; 8] {
    let mut key = [0u8; 8];
    for (index, byte) in password.iter().take(8).enumerate() {
        key[index] = byte.reverse_bits();
    }
    key
}

fn vnc_auth_response(password: &[u8], challenge: &[u8; 16]) -> [u8; 16] {
    let key = vnc_password_key(password);
    let mut response = [0u8; 16];
    for (index, half) in challenge.chunks_exact(8).enumerate() {
        let mut block = [0u8; 8];
        block.copy_from_slice(half);
        let encrypted = des::encrypt_block(&key, &block);
        response[index * 8..index * 8 + 8].copy_from_slice(&encrypted);
    }
    response
}

async fn read_updates<R: AsyncRead + Unpin>(
    read: R,
    state: State,
    requests: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    // Small RFB headers are read byte-wise, so buffer the transport once.
    let mut read = BufReader::with_capacity(64 * 1024, read);
    let mut zlib = ZlibStream::new();
    loop {
        match read.read_u8().await? {
            0 => {
                let _padding = read.read_u8().await?;
                let rectangles = read.read_u16().await?;
                for _ in 0..rectangles {
                    let x = read.read_u16().await? as usize;
                    let y = read.read_u16().await? as usize;
                    let width = read.read_u16().await? as usize;
                    let height = read.read_u16().await? as usize;
                    let encoding = read.read_i32().await?;
                    {
                        let shared = state.lock().unwrap();
                        if x + width > shared.frame.width as usize
                            || y + height > shared.frame.height as usize
                        {
                            return Err("rectangle exceeds framebuffer".into());
                        }
                    }
                    let pixels = match encoding {
                        ENCODING_RAW => {
                            let mut data = vec![0; width * height * PIXEL_BYTES];
                            read.read_exact(&mut data).await?;
                            decode_raw(&data, width, height)?
                        }
                        ENCODING_HEXTILE => decode_hextile(&mut read, width, height).await?,
                        ENCODING_ZRLE => {
                            let length = read.read_u32().await? as usize;
                            if length > width * height * PIXEL_BYTES + 64 * 1024 {
                                return Err("ZRLE rectangle is unreasonably large".into());
                            }
                            let mut compressed = vec![0; length];
                            read.read_exact(&mut compressed).await?;
                            let data = zlib.inflate(&compressed, width * height * 4 + 4096)?;
                            decode_zrle(&data, width, height)?
                        }
                        other => {
                            return Err(format!("unexpected encoding {other}").into());
                        }
                    };
                    {
                        let mut shared = state.lock().unwrap();
                        blit(&mut shared.frame, x, y, width, height, &pixels);
                    }
                }
                let request = {
                    let shared = state.lock().unwrap();
                    update_request(shared.frame.width, shared.frame.height, true)
                };
                // An empty update means the desktop did not change: poll at roughly
                // 60 Hz. Real frames are requested again immediately to cut latency.
                if rectangles == 0 {
                    tokio::time::sleep(Duration::from_millis(16)).await;
                }
                requests.send(request).await?;
            }
            2 => {} // Bell
            3 => {
                let mut padding = [0; 3];
                read.read_exact(&mut padding).await?;
                let _clipboard = bounded_text(&mut read).await?;
            }
            message => return Err(format!("unsupported RFB server message {message}").into()),
        }
    }
}

/// Copies a decoded rectangle into the framebuffer row by row.
fn blit(frame: &mut Frame, x: usize, y: usize, width: usize, height: usize, pixels: &[u32]) {
    let stride = frame.width as usize;
    for row in 0..height {
        let destination = (y + row) * stride + x;
        let source = row * width;
        frame.pixels[destination..destination + width]
            .copy_from_slice(&pixels[source..source + width]);
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn fill_tile(
    pixels: &mut [u32],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    pixel: u32,
) {
    for row in 0..height {
        let start = (y0 + row) * stride + x0;
        pixels[start..start + width].fill(pixel);
    }
}

fn decode_raw(data: &[u8], width: usize, height: usize) -> Result<Vec<u32>> {
    if data.len() < width * height * PIXEL_BYTES {
        return Err("raw rectangle data ended early".into());
    }
    let mut pixels = vec![0; width * height];
    for (pixel, bytes) in pixels.iter_mut().zip(data.chunks_exact(PIXEL_BYTES)) {
        *pixel = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) & 0x00ff_ffff;
    }
    Ok(pixels)
}

/// Persistent zlib stream shared by every ZRLE rectangle of a session.
struct ZlibStream {
    state: Box<InflateState>,
}

impl ZlibStream {
    fn new() -> Self {
        Self {
            state: InflateState::new_boxed(DataFormat::Zlib),
        }
    }

    /// Inflates one rectangle. The server flushes at rectangle boundaries, so the
    /// payload can be consumed completely and its output returned.
    fn inflate(&mut self, input: &[u8], limit: usize) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        let mut scratch = vec![0; 16 * 1024];
        let mut offset = 0;
        loop {
            let result = inflate(
                &mut self.state,
                &input[offset..],
                &mut scratch,
                MZFlush::None,
            );
            offset += result.bytes_consumed;
            output.extend_from_slice(&scratch[..result.bytes_written]);
            if output.len() > limit {
                return Err("ZRLE data exceeds the rectangle size".into());
            }
            match result.status {
                Ok(MZStatus::StreamEnd) => {
                    // Some servers end the stream per rectangle; start a new one.
                    self.state.reset(DataFormat::Zlib);
                    return Ok(output);
                }
                Ok(_) => {}
                // More compressed data is needed; it arrives with the next rectangle.
                Err(MZError::Buf) if offset == input.len() => return Ok(output),
                Err(error) => return Err(format!("ZRLE zlib error: {error:?}").into()),
            }
            if result.bytes_consumed == 0 && result.bytes_written == 0 {
                return Ok(output);
            }
            if offset == input.len() && result.bytes_written < scratch.len() {
                return Ok(output);
            }
        }
    }
}

/// Reads a sliced ZRLE payload that was already inflated.
struct Cursor<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn u8(&mut self) -> Result<u8> {
        let byte = *self
            .data
            .get(self.position)
            .ok_or("ZRLE data ended early")?;
        self.position += 1;
        Ok(byte)
    }

    fn compressed_pixel(&mut self) -> Result<u32> {
        let end = self.position + COMPRESSED_PIXEL_BYTES;
        let bytes = self
            .data
            .get(self.position..end)
            .ok_or("ZRLE data ended early")?;
        self.position = end;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]))
    }
}

fn decode_zrle(data: &[u8], width: usize, height: usize) -> Result<Vec<u32>> {
    let mut pixels = vec![0; width * height];
    let mut cursor = Cursor::new(data);
    let mut y = 0;
    while y < height {
        let tile_height = (height - y).min(ZRLE_TILE);
        let mut x = 0;
        while x < width {
            let tile_width = (width - x).min(ZRLE_TILE);
            decode_zrle_tile(
                &mut cursor,
                &mut pixels,
                width,
                x,
                y,
                tile_width,
                tile_height,
            )?;
            x += tile_width;
        }
        y += tile_height;
    }
    Ok(pixels)
}

fn decode_zrle_tile(
    cursor: &mut Cursor<'_>,
    pixels: &mut [u32],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
) -> Result<()> {
    let subencoding = cursor.u8()?;
    let area = width * height;
    match subencoding {
        0 => {
            for row in 0..height {
                let start = (y0 + row) * stride + x0;
                for pixel in &mut pixels[start..start + width] {
                    *pixel = cursor.compressed_pixel()?;
                }
            }
        }
        1 => {
            let pixel = cursor.compressed_pixel()?;
            fill_tile(pixels, stride, x0, y0, width, height, pixel);
        }
        2..=16 => {
            let size = usize::from(subencoding);
            let mut palette = Vec::with_capacity(size);
            for _ in 0..size {
                palette.push(cursor.compressed_pixel()?);
            }
            // Up to two colours use one bit per pixel, up to four use two bits.
            let bits = if size == 2 { 1 } else { 2 };
            let mask = (1u8 << bits) - 1;
            for row in 0..height {
                let start = (y0 + row) * stride + x0;
                let mut bits_left = 0;
                let mut byte = 0;
                for target in &mut pixels[start..start + width] {
                    if bits_left == 0 {
                        byte = cursor.u8()?;
                        bits_left = 8;
                    }
                    bits_left -= bits;
                    let index = usize::from((byte >> bits_left) & mask);
                    *target = *palette
                        .get(index)
                        .ok_or("ZRLE palette index out of range")?;
                }
            }
        }
        128 => {
            let mut index = 0;
            while index < area {
                let pixel = cursor.compressed_pixel()?;
                let length = zrle_run_length(cursor)?;
                if index + length > area {
                    return Err("ZRLE run exceeds the tile".into());
                }
                for offset in index..index + length {
                    let row = offset / width;
                    let column = offset % width;
                    pixels[(y0 + row) * stride + x0 + column] = pixel;
                }
                index += length;
            }
        }
        130..=255 => {
            let size = usize::from(subencoding - 128);
            let mut palette = Vec::with_capacity(size);
            for _ in 0..size {
                palette.push(cursor.compressed_pixel()?);
            }
            let mut index = 0;
            while index < area {
                let entry = usize::from(cursor.u8()?);
                let pixel = *palette
                    .get(entry)
                    .ok_or("ZRLE palette index out of range")?;
                let length = zrle_run_length(cursor)?;
                if index + length > area {
                    return Err("ZRLE run exceeds the tile".into());
                }
                for offset in index..index + length {
                    let row = offset / width;
                    let column = offset % width;
                    pixels[(y0 + row) * stride + x0 + column] = pixel;
                }
                index += length;
            }
        }
        other => return Err(format!("invalid ZRLE subencoding {other}").into()),
    }
    Ok(())
}

/// Reads a run length: every 255 byte continues the run, the final byte adds to it.
fn zrle_run_length(cursor: &mut Cursor<'_>) -> Result<usize> {
    let mut length = 1;
    loop {
        let byte = cursor.u8()?;
        length += usize::from(byte);
        if byte != 255 {
            return Ok(length);
        }
    }
}

async fn decode_hextile<R: AsyncRead + Unpin>(
    read: &mut R,
    width: usize,
    height: usize,
) -> Result<Vec<u32>> {
    let mut pixels = vec![0; width * height];
    // Background and foreground persist across tiles until they are redefined.
    let mut background = 0;
    let mut foreground = 0;
    let mut y = 0;
    while y < height {
        let tile_height = (height - y).min(HEXTILE_TILE);
        let mut x = 0;
        while x < width {
            let tile_width = (width - x).min(HEXTILE_TILE);
            let subencoding = read.read_u8().await?;
            if subencoding & 1 != 0 {
                for row in 0..tile_height {
                    let start = (y + row) * width + x;
                    for pixel in &mut pixels[start..start + tile_width] {
                        *pixel = read_pixel(read).await?;
                    }
                }
            } else {
                if subencoding & 2 != 0 {
                    background = read_pixel(read).await?;
                }
                if subencoding & 4 != 0 {
                    foreground = read_pixel(read).await?;
                }
                fill_tile(
                    &mut pixels,
                    width,
                    x,
                    y,
                    tile_width,
                    tile_height,
                    background,
                );
                if subencoding & 8 != 0 {
                    let count = read.read_u8().await?;
                    let coloured = subencoding & 16 != 0;
                    for _ in 0..count {
                        let position = read.read_u8().await?;
                        let size = read.read_u8().await?;
                        let sub_x = usize::from(position >> 4);
                        let sub_y = usize::from(position & 0x0f);
                        let sub_width = usize::from(size >> 4) + 1;
                        let sub_height = usize::from(size & 0x0f) + 1;
                        if sub_x + sub_width > tile_width || sub_y + sub_height > tile_height {
                            return Err("hextile subrectangle exceeds its tile".into());
                        }
                        let pixel = if coloured {
                            read_pixel(read).await?
                        } else {
                            foreground
                        };
                        for row in sub_y..sub_y + sub_height {
                            let start = (y + row) * width + x + sub_x;
                            pixels[start..start + sub_width].fill(pixel);
                        }
                    }
                }
            }
            x += tile_width;
        }
        y += tile_height;
    }
    Ok(pixels)
}

/// Reads a 32-bit pixel in the negotiated format and drops the unused byte.
async fn read_pixel<R: AsyncRead + Unpin>(read: &mut R) -> Result<u32> {
    Ok(read.read_u32_le().await? & 0x00ff_ffff)
}

async fn protocol(
    url: String,
    credentials: Option<Credentials>,
    state: State,
    input: mpsc::Receiver<Vec<u8>>,
    requests: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    let (mut stream, transport) = tokio::io::duplex(256 * 1024);
    let viewer = serve(state, input, requests, &mut stream, None);
    // The viewer is transport-agnostic: `/vnc` pipes raw RFB bytes and
    // `/vdsp` negotiates the display protocol around them.
    if crate::vdsp_client::is_vdsp(&url) {
        tokio::select! {
            result = crate::vdsp_client::bridge(&url, credentials, transport) => result,
            result = viewer => result,
        }
    } else {
        let bridge = bridge(&url, credentials, transport);
        tokio::select! { result = bridge => result, result = viewer => result }
    }
}

/// Serve a direct TCP VNC server (`vnc://host[:port]`) with an optional VNC
/// password. No WebSocket framing and no Keycloak login are involved.
async fn protocol_direct(
    address: String,
    vnc_password: Option<String>,
    state: State,
    input: mpsc::Receiver<Vec<u8>>,
    requests: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    let stream = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::net::TcpStream::connect(&address),
    )
    .await??;
    stream.set_nodelay(true)?;
    serve(state, input, requests, stream, vnc_password).await
}

pub(crate) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    state: State,
    mut input: mpsc::Receiver<Vec<u8>>,
    requests: mpsc::Sender<Vec<u8>>,
    mut stream: S,
    vnc_password: Option<String>,
) -> Result<()> {
    let frame = tokio::time::timeout(
        Duration::from_secs(15),
        handshake(&mut stream, vnc_password.as_deref()),
    )
    .await??;
    {
        let mut shared = state.lock().unwrap();
        shared.session.state = VncConnectionState::Connected {
            width: frame.width,
            height: frame.height,
        };
        shared.frame = frame;
    }
    let (read, mut write) = tokio::io::split(stream);
    let updates = read_updates(read, state, requests);
    let events = async {
        while let Some(event) = input.recv().await {
            write.write_all(&event).await?;
        }
        Result::Ok(())
    };
    tokio::select! { result = updates => result, result = events => result }
}

fn key_event(keysym: u32, down: bool) -> Vec<u8> {
    let mut message = vec![4, u8::from(down), 0, 0];
    message.extend(keysym.to_be_bytes());
    message
}
fn pointer_event(mask: u8, x: u16, y: u16) -> Vec<u8> {
    let mut message = vec![5, mask];
    message.extend(x.to_be_bytes());
    message.extend(y.to_be_bytes());
    message
}

// US keyboard mapping. IME/preedit and clipboard synchronization are not supported.
fn keysym(key: Key, shift: bool) -> Option<u32> {
    use Key::*;
    let letters = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    if let Some(i) = letters.iter().position(|&k| k == key) {
        return Some((if shift { b'A' } else { b'a' }) as u32 + i as u32);
    }
    let numbers = [Key0, Key1, Key2, Key3, Key4, Key5, Key6, Key7, Key8, Key9];
    if let Some(i) = numbers.iter().position(|&k| k == key) {
        return Some(
            (if shift {
                b")!@#$%^&*("[i]
            } else {
                b'0' + i as u8
            }) as u32,
        );
    }
    Some(match key {
        Space => 0x20,
        Enter | NumPadEnter => 0xff0d,
        Tab => 0xff09,
        Backspace => 0xff08,
        Escape => 0xff1b,
        Delete => 0xffff,
        Insert => 0xff63,
        Home => 0xff50,
        End => 0xff57,
        PageUp => 0xff55,
        PageDown => 0xff56,
        Left => 0xff51,
        Up => 0xff52,
        Right => 0xff53,
        Down => 0xff54,
        LeftShift => 0xffe1,
        RightShift => 0xffe2,
        LeftCtrl => 0xffe3,
        RightCtrl => 0xffe4,
        LeftAlt => 0xffe9,
        RightAlt => 0xffea,
        LeftSuper => 0xffeb,
        RightSuper => 0xffec,
        CapsLock => 0xffe5,
        NumLock => 0xff7f,
        ScrollLock => 0xff14,
        F1 => 0xffbe,
        F2 => 0xffbf,
        F3 => 0xffc0,
        F4 => 0xffc1,
        F5 => 0xffc2,
        F6 => 0xffc3,
        F7 => 0xffc4,
        F8 => 0xffc5,
        F9 => 0xffc6,
        F10 => 0xffc7,
        F11 => 0xffc8,
        F12 => 0xffc9,
        Minus => (if shift { b'_' } else { b'-' }) as u32,
        Equal => (if shift { b'+' } else { b'=' }) as u32,
        LeftBracket => (if shift { b'{' } else { b'[' }) as u32,
        RightBracket => (if shift { b'}' } else { b']' }) as u32,
        Backslash => (if shift { b'|' } else { b'\\' }) as u32,
        Semicolon => (if shift { b':' } else { b';' }) as u32,
        Apostrophe => (if shift { b'"' } else { b'\'' }) as u32,
        Comma => (if shift { b'<' } else { b',' }) as u32,
        Period => (if shift { b'>' } else { b'.' }) as u32,
        Slash => (if shift { b'?' } else { b'/' }) as u32,
        Backquote => (if shift { b'~' } else { b'`' }) as u32,
        NumPad0 => 0xffb0,
        NumPad1 => 0xffb1,
        NumPad2 => 0xffb2,
        NumPad3 => 0xffb3,
        NumPad4 => 0xffb4,
        NumPad5 => 0xffb5,
        NumPad6 => 0xffb6,
        NumPad7 => 0xffb7,
        NumPad8 => 0xffb8,
        NumPad9 => 0xffb9,
        NumPadDot => 0xffae,
        NumPadSlash => 0xffaf,
        NumPadAsterisk => 0xffaa,
        NumPadMinus => 0xffad,
        NumPadPlus => 0xffab,
        _ => return None,
    })
}

pub fn run(
    endpoint: &str,
    credentials: Option<Credentials>,
    vnc_password: Option<String>,
) -> std::result::Result<(), String> {
    // Semantic VDSP input has its own run loop; the RFB path below stays
    // byte-for-byte compatible.
    if crate::vdsp_client::is_vdsp(endpoint) {
        return crate::vdsp_client::run_vdsp(endpoint, credentials);
    }
    let probe = RemoteSession::new(endpoint)?;
    // Direct TCP endpoints never use the WebSocket handshake or Keycloak login.
    let address = probe
        .is_direct_tcp()
        .then(|| probe.vnc_socket())
        .transpose()?;
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    // A session that was up and then dropped (server restart, network blip)
    // gets one silent reconnect before the window gives up. Failures during
    // the first handshake are not retried: they need the user's attention.
    let mut retries_left = 1u8;
    loop {
        let mut session = RemoteSession::new(endpoint)?;
        session.state = VncConnectionState::Connecting;
        let state = Arc::new(Mutex::new(Shared {
            session,
            frame: Frame::default(),
        }));
        let (send, receive) = mpsc::channel(256);
        let worker_state = state.clone();
        let worker_send = send.clone();
        let address = address.clone();
        let credentials = credentials.clone();
        let vnc_password = vnc_password.clone();
        let endpoint_owned = endpoint.to_owned();
        let task = runtime.spawn(async move {
            let result = match address {
                Some(address) => {
                    protocol_direct(
                        address,
                        vnc_password,
                        worker_state.clone(),
                        receive,
                        worker_send,
                    )
                    .await
                }
                None => {
                    protocol(
                        endpoint_owned,
                        credentials,
                        worker_state.clone(),
                        receive,
                        worker_send,
                    )
                    .await
                }
            };
            worker_state.lock().unwrap().session.state = match result {
                Ok(()) => VncConnectionState::Disconnected,
                Err(error) => VncConnectionState::Failed(error.to_string()),
            };
        });
        // The handshake can take up to ~20 s (TCP + RFB setup). Show progress
        // with a Cancel option instead of leaving the app windowless.
        match connecting_window(endpoint, state.clone()) {
            ConnectingOutcome::Cancelled => {
                task.abort();
                return Ok(());
            }
            ConnectingOutcome::Failed(error) => {
                task.abort();
                return Err(error);
            }
            ConnectingOutcome::Ready => {}
        }
        let result = display(state, send);
        task.abort();
        if !should_reconnect(&result, retries_left) {
            return result.map_err(|error| error.message());
        }
        retries_left -= 1;
    }
}

/// Outcome of the pre-viewer connecting window.
pub(crate) enum ConnectingOutcome {
    /// The session reached `Connected`; open the viewer.
    Ready,
    /// The user pressed Cancel; exit quietly.
    Cancelled,
    /// The session failed; the message is shown to the user.
    Failed(String),
}

struct ConnectingWindow {
    endpoint: String,
    state: State,
    outcome: Rc<RefCell<Option<ConnectingOutcome>>>,
}

impl eframe::App for ConnectingWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        theme::apply(ctx);
        let next = {
            let shared = self.state.lock().unwrap();
            match &shared.session.state {
                VncConnectionState::Connected { .. } => Some(ConnectingOutcome::Ready),
                VncConnectionState::Failed(error) => Some(ConnectingOutcome::Failed(error.clone())),
                VncConnectionState::Disconnected => Some(ConnectingOutcome::Failed(
                    "remote desktop disconnected".into(),
                )),
                _ => None,
            }
        };
        if let Some(outcome) = next {
            *self.outcome.borrow_mut() = Some(outcome);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);
                ui.add(egui::Spinner::new().size(28.0));
                ui.add_space(10.0);
                ui.label(egui::RichText::new("Connecting…").strong().size(15.0));
                ui.label(egui::RichText::new(&self.endpoint).weak().size(12.5));
                ui.add_space(10.0);
                if ui
                    .add_sized([110.0, 30.0], egui::Button::new("Cancel"))
                    .clicked()
                {
                    *self.outcome.borrow_mut() = Some(ConnectingOutcome::Cancelled);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        ctx.request_repaint();
    }
}

/// Show connection progress on the main thread until the session settles.
/// minifb (used by the viewer) also needs the main thread, so this window
/// runs first and closes before the viewer opens.
pub(crate) fn connecting_window(endpoint: &str, state: State) -> ConnectingOutcome {
    let outcome = Rc::new(RefCell::new(None));
    let window = ConnectingWindow {
        endpoint: endpoint.to_owned(),
        state,
        outcome: Rc::clone(&outcome),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([340.0, 230.0])
            .with_min_inner_size([300.0, 200.0])
            .with_resizable(false),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    // If no display is available (pure CLI use), skip the progress window and
    // let the viewer wait report the result.
    if eframe::run_native(
        "Velink — Connecting",
        options,
        Box::new(|_| Ok(Box::new(window))),
    )
    .is_err()
    {
        return ConnectingOutcome::Ready;
    }
    outcome
        .borrow_mut()
        .take()
        .unwrap_or(ConnectingOutcome::Cancelled)
}

/// One silent reconnect is allowed for a session that was up and then
/// dropped; a failed handshake (bad host, refused, auth) is never retried
/// because it needs the user's attention.
pub(crate) fn should_reconnect(
    result: &std::result::Result<(), DisplayError>,
    retries_left: u8,
) -> bool {
    matches!(result, Err(DisplayError::Disconnected)) && retries_left > 0
}

/// Why the viewer window closed.
pub(crate) enum DisplayError {
    /// The session was up and then dropped (server restart, network blip).
    /// Worth one silent reconnect attempt.
    Disconnected,
    /// Anything else; the message is shown to the user.
    Failed(String),
}

impl DisplayError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Disconnected => "remote desktop disconnected".into(),
            Self::Failed(message) => message,
        }
    }
}

impl From<String> for DisplayError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for DisplayError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

/// Viewer window title: endpoint plus the negotiated desktop size, so several
/// open viewers (or a desktop that changes resolution) can be told apart.
pub(crate) fn viewer_title(endpoint: &str, width: u16, height: u16) -> String {
    format!("Velink — {endpoint} ({width}×{height})")
}

fn display(state: State, send: mpsc::Sender<Vec<u8>>) -> std::result::Result<(), DisplayError> {
    // Wait for the negotiated resolution before creating the window. Replacing a
    // visible window with a new one (the previous behaviour) resets its position
    // to the primary monitor and makes the window jump between displays.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (width, height) = loop {
        {
            let shared = state.lock().unwrap();
            match &shared.session.state {
                VncConnectionState::Failed(error) => return Err(error.clone().into()),
                VncConnectionState::Disconnected => {
                    return Err("remote desktop disconnected".into());
                }
                VncConnectionState::Connected { width, height } => break (*width, *height),
                _ => {}
            }
        }
        if Instant::now() > deadline {
            return Err("timed out waiting for the remote desktop".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // A resizable window with aspect-preserving scaling lets the user move or
    // resize it onto monitors of any resolution; minifb scales the framebuffer.
    let options = WindowOptions {
        resize: true,
        scale_mode: ScaleMode::AspectRatioStretch,
        ..WindowOptions::default()
    };
    let endpoint_label = { state.lock().unwrap().session.endpoint.clone() };
    let mut window = Window::new(
        &viewer_title(&endpoint_label, width, height),
        width as usize,
        height as usize,
        options,
    )
    .map_err(|error| DisplayError::Failed(error.to_string()))?;
    window.set_target_fps(60);
    let mut dimensions = (width, height);
    let mut titled_dimensions = dimensions;
    let mut pressed = HashMap::new();
    let mut pointer = (0u8, 0u16, 0u16);
    let transmit = |message| {
        send.try_send(message)
            .map_err(|e| format!("input queue: {e}"))
    };
    let mut snapshot: Vec<u32> = Vec::new();
    let mut presented = u64::MAX;
    while window.is_open() {
        // Copy the framebuffer under the lock and present it after releasing it:
        // minifb blocks until the frame is on screen, and holding the mutex there
        // would stall the network reader.
        let mut redraw = None;
        {
            let shared = state.lock().unwrap();
            match &shared.session.state {
                VncConnectionState::Failed(error) => return Err(error.clone().into()),
                VncConnectionState::Disconnected => {
                    // The window existed and the session dropped: retryable.
                    return Err(DisplayError::Disconnected);
                }
                VncConnectionState::Connected { width, height } => {
                    // A server-side resolution change keeps the same window and
                    // is scaled by minifb instead of being recreated.
                    dimensions = (*width, *height);
                    if titled_dimensions != dimensions {
                        window.set_title(&viewer_title(
                            &endpoint_label,
                            dimensions.0,
                            dimensions.1,
                        ));
                        titled_dimensions = dimensions;
                    }
                    if shared.frame.generation != presented {
                        snapshot.clear();
                        snapshot.extend_from_slice(&shared.frame.pixels);
                        redraw = Some(shared.frame.generation);
                    }
                }
                _ => {}
            }
        }
        match redraw {
            Some(generation) => {
                window
                    .update_with_buffer(&snapshot, dimensions.0 as usize, dimensions.1 as usize)
                    .map_err(|error| DisplayError::Failed(error.to_string()))?;
                presented = generation;
            }
            None => window.update(),
        }
        if dimensions == (0, 0) {
            continue;
        }
        let keys = if window.is_active() {
            window.get_keys()
        } else {
            Vec::new()
        };
        let released: Vec<_> = pressed
            .keys()
            .copied()
            .filter(|key| !keys.contains(key))
            .collect();
        for key in released {
            transmit(key_event(pressed.remove(&key).unwrap(), false))?;
        }
        let shift = keys.contains(&Key::LeftShift) || keys.contains(&Key::RightShift);
        // Send modifier presses before ordinary keys, regardless of backend key order.
        let mut keys = keys;
        keys.sort_by_key(|key| {
            !matches!(
                key,
                Key::LeftShift
                    | Key::RightShift
                    | Key::LeftCtrl
                    | Key::RightCtrl
                    | Key::LeftAlt
                    | Key::RightAlt
                    | Key::LeftSuper
                    | Key::RightSuper
            )
        });
        for key in keys {
            if let std::collections::hash_map::Entry::Vacant(entry) = pressed.entry(key) {
                if let Some(symbol) = keysym(key, shift) {
                    transmit(key_event(symbol, true))?;
                    entry.insert(symbol);
                }
            }
        }
        if !window.is_active() {
            if pointer.0 != 0 {
                pointer.0 = 0;
                transmit(pointer_event(0, pointer.1, pointer.2))?;
            }
            continue;
        }
        if let Some((x, y)) = window.get_mouse_pos(MouseMode::Discard) {
            // The window may be resized or scaled to a different display; map
            // window pixels back to framebuffer pixels before sending them.
            let (window_width, window_height) = window.get_size();
            let scale_x = dimensions.0 as f32 / window_width.max(1) as f32;
            let scale_y = dimensions.1 as f32 / window_height.max(1) as f32;
            let x = ((x * scale_x) as u16).min(dimensions.0.saturating_sub(1));
            let y = ((y * scale_y) as u16).min(dimensions.1.saturating_sub(1));
            let mask = u8::from(window.get_mouse_down(MouseButton::Left))
                | (u8::from(window.get_mouse_down(MouseButton::Middle)) << 1)
                | (u8::from(window.get_mouse_down(MouseButton::Right)) << 2);
            if (mask, x, y) != pointer {
                transmit(pointer_event(mask, x, y))?;
                pointer = (mask, x, y);
            }
            if let Some((horizontal, vertical)) = window.get_scroll_wheel() {
                for (amount, positive, negative) in [(vertical, 8, 16), (horizontal, 32, 64)] {
                    let button = if amount > 0.0 { positive } else { negative };
                    for _ in 0..(amount.abs().ceil() as usize).min(10) {
                        transmit(pointer_event(mask | button, x, y))?;
                        transmit(pointer_event(mask, x, y))?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::deflate::compress_to_vec_zlib;

    #[tokio::test]
    async fn negotiates_and_decodes_fragmented_frame() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let fake = tokio::spawn(async move {
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut version = [0; 12];
            server.read_exact(&mut version).await.unwrap();
            assert_eq!(&version, b"RFB 003.008\n");
            server.write_all(&[1, 1]).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1);
            server.write_all(&[0; 4]).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1);
            server.write_all(&[0, 2, 0, 1]).await.unwrap();
            server.write_all(&[0; 16]).await.unwrap();
            server.write_all(&[0; 4]).await.unwrap();
            let mut setup = [0; 46];
            server.read_exact(&mut setup).await.unwrap();
            assert_eq!(
                &setup[..20],
                &[
                    0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0
                ]
            );
            assert_eq!(&setup[20..24], &[2, 0, 0, 3]);
            assert_eq!(&setup[24..28], &16i32.to_be_bytes());
            assert_eq!(&setup[28..32], &5i32.to_be_bytes());
            assert_eq!(&setup[32..36], &0i32.to_be_bytes());
            assert_eq!(&setup[36..], &update_request(2, 1, false));
            // Two pixels split into separate writes, independent of WebSocket boundaries.
            for byte in [
                0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 0x33, 0x22, 0x11, 0, 0x66, 0x55,
                0x44, 0,
            ] {
                server.write_all(&[byte]).await.unwrap();
            }
        });
        let frame = handshake(&mut client, None).await.unwrap();
        let state = Arc::new(Mutex::new(Shared {
            session: RemoteSession::new("ws://localhost/vnc").unwrap(),
            frame,
        }));
        let (send, _receive) = mpsc::channel(8);
        assert!(read_updates(client, state.clone(), send).await.is_err()); // peer closes
        assert_eq!(state.lock().unwrap().frame.pixels, [0x112233, 0x445566]);
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn inflates_zrle_updates_from_the_server() {
        let (mut client, mut server) = tokio::io::duplex(64);
        // One solid 2x1 ZRLE tile.
        let compressed = compress_to_vec_zlib(&[1, 0x56, 0x34, 0x12], 6);
        let fake = tokio::spawn(async move {
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut version = [0; 12];
            server.read_exact(&mut version).await.unwrap();
            server.write_all(&[1, 1]).await.unwrap();
            server.read_u8().await.unwrap();
            server.write_all(&[0; 4]).await.unwrap();
            server.read_u8().await.unwrap();
            server.write_all(&[0, 2, 0, 1]).await.unwrap();
            server.write_all(&[0; 16]).await.unwrap();
            server.write_all(&[0; 4]).await.unwrap();
            let mut setup = [0; 46];
            server.read_exact(&mut setup).await.unwrap();
            let mut update = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1];
            update.extend(16i32.to_be_bytes());
            update.extend((compressed.len() as u32).to_be_bytes());
            update.extend(&compressed);
            server.write_all(&update).await.unwrap();
        });
        let frame = handshake(&mut client, None).await.unwrap();
        let state = Arc::new(Mutex::new(Shared {
            session: RemoteSession::new("ws://localhost/vnc").unwrap(),
            frame,
        }));
        let (send, _receive) = mpsc::channel(8);
        assert!(read_updates(client, state.clone(), send).await.is_err()); // peer closes
        assert_eq!(state.lock().unwrap().frame.pixels, [0x123456, 0x123456]);
        fake.await.unwrap();
    }

    fn compressed_pixel(pixel: u32) -> [u8; 3] {
        [pixel as u8, (pixel >> 8) as u8, (pixel >> 16) as u8]
    }

    #[test]
    fn zrle_decodes_every_subencoding() {
        // Raw 4x2 tile.
        let mut raw = vec![0];
        for pixel in 1..=8 {
            raw.extend(compressed_pixel(pixel));
        }
        assert_eq!(decode_zrle(&raw, 4, 2).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);

        // Solid 3x2 tile.
        let mut solid = vec![1];
        solid.extend(compressed_pixel(0x123456));
        assert_eq!(decode_zrle(&solid, 3, 2).unwrap(), vec![0x123456; 6]);

        // Packed palette with three colours, two bits per pixel, rows byte aligned.
        let mut packed = vec![3];
        for pixel in [0xaa, 0xbb, 0xcc] {
            packed.extend(compressed_pixel(pixel));
        }
        packed.extend([0b00_01_10_00, 0b01_10_00_00]);
        assert_eq!(
            decode_zrle(&packed, 3, 2).unwrap(),
            [0xaa, 0xbb, 0xcc, 0xbb, 0xcc, 0xaa]
        );

        // Plain RLE: three pixels of one colour, then one of another.
        let mut plain = vec![128];
        plain.extend(compressed_pixel(0x11));
        plain.push(2);
        plain.extend(compressed_pixel(0x22));
        plain.push(0);
        assert_eq!(decode_zrle(&plain, 2, 2).unwrap(), [0x11, 0x11, 0x11, 0x22]);

        // Palette RLE: two runs of two pixels.
        let mut paletted = vec![130];
        paletted.extend(compressed_pixel(0x33));
        paletted.extend(compressed_pixel(0x44));
        paletted.extend([0, 1, 1, 1]);
        assert_eq!(
            decode_zrle(&paletted, 2, 2).unwrap(),
            [0x33, 0x33, 0x44, 0x44]
        );

        // A run length continues while the encoded byte is 255.
        let run = [255, 255, 4];
        let mut cursor = Cursor::new(&run);
        assert_eq!(zrle_run_length(&mut cursor).unwrap(), 1 + 255 + 255 + 4);

        // Truncated data must be rejected rather than panic.
        assert!(decode_zrle(&[0], 1, 1).is_err());
    }

    #[tokio::test]
    async fn hextile_decodes_raw_and_constructed_tiles() {
        // One raw 16x16 tile.
        let mut raw = vec![1u8];
        for pixel in 0..256u32 {
            raw.extend(pixel.to_le_bytes());
        }
        let mut data: &[u8] = &raw;
        let pixels = decode_hextile(&mut data, 16, 16).await.unwrap();
        assert_eq!(pixels, (0..256).collect::<Vec<u32>>());

        // Background plus a single coloured subrectangle covering the whole tile.
        let mut constructed = vec![2 | 4 | 8 | 16];
        constructed.extend(0x000001u32.to_le_bytes());
        constructed.extend(0x000002u32.to_le_bytes());
        constructed.push(1); // one subrectangle
        constructed.push(0); // at 0,0
        constructed.push(0xff); // 16x16
        constructed.extend(0x000003u32.to_le_bytes());
        let mut data: &[u8] = &constructed;
        let pixels = decode_hextile(&mut data, 16, 16).await.unwrap();
        assert_eq!(pixels, vec![3; 256]);

        // Background only: the tile is filled without subrectangles.
        let mut filled = vec![2];
        filled.extend(0x000004u32.to_le_bytes());
        let mut data: &[u8] = &filled;
        let pixels = decode_hextile(&mut data, 16, 16).await.unwrap();
        assert_eq!(pixels, vec![4; 256]);
    }

    #[test]
    fn zrle_zlib_stream_continues_across_rectangles() {
        let mut stream = ZlibStream::new();
        let payload: Vec<u8> = (0..4096u32)
            .flat_map(|value| [(value & 0xff) as u8, 0, 0])
            .collect();
        let compressed = compress_to_vec_zlib(&payload, 6);
        let (first, second) = compressed.split_at(compressed.len() / 2);
        let mut decoded = stream.inflate(first, 1 << 20).unwrap();
        decoded.extend(stream.inflate(second, 1 << 20).unwrap());
        assert_eq!(decoded, payload);
    }

    #[test]
    fn rejection_message_prompts_relogin() {
        let m = rejected_message(401);
        assert!(m.contains("401") && m.contains("log in"));
    }

    #[test]
    fn only_a_dropped_session_is_reconnected() {
        let dropped: std::result::Result<(), DisplayError> = Err(DisplayError::Disconnected);
        let refused: std::result::Result<(), DisplayError> =
            Err(DisplayError::Failed("connection refused".into()));
        assert!(should_reconnect(&dropped, 1));
        assert!(!should_reconnect(&dropped, 0));
        assert!(!should_reconnect(&refused, 1));
        assert!(!should_reconnect(&Ok(()), 1));
        // The message the user finally sees stays the same either way.
        assert_eq!(
            DisplayError::Disconnected.message(),
            "remote desktop disconnected"
        );
        assert_eq!(
            DisplayError::Failed("connection refused".into()).message(),
            "connection refused"
        );
    }

    #[test]
    fn viewer_title_shows_endpoint_and_size() {
        assert_eq!(
            viewer_title("vnc://127.0.0.1:5901", 1920, 1080),
            "Velink — vnc://127.0.0.1:5901 (1920×1080)"
        );
        assert_eq!(
            viewer_title("ws://h/vnc", 0, 0),
            "Velink — ws://h/vnc (0×0)"
        );
    }

    #[test]
    fn input_wire_format() {
        assert_eq!(key_event(0xffe3, true), [4, 1, 0, 0, 0, 0, 0xff, 0xe3]);
        assert_eq!(pointer_event(5, 300, 400), [5, 5, 1, 44, 1, 144]);
        assert_eq!(keysym(Key::A, true), Some(65));
    }

    #[test]
    fn des_encrypts_the_standard_vector() {
        let key = [0x13, 0x34, 0x57, 0x79, 0x9b, 0xbc, 0xdf, 0xf1];
        let block = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        assert_eq!(
            des::encrypt_block(&key, &block),
            [0x85, 0xe8, 0x13, 0x54, 0x0f, 0x0a, 0xb4, 0x05]
        );
    }

    #[test]
    fn vnc_password_key_mirrors_bits_and_truncates() {
        // "password" is the worked example: each byte is bit-reversed.
        assert_eq!(
            vnc_password_key(b"password"),
            [0x0e, 0x86, 0xce, 0xce, 0xee, 0xf6, 0x4e, 0x26]
        );
        assert_eq!(vnc_password_key(b"ab"), [0x86, 0x46, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            vnc_password_key(b"123456789"),
            vnc_password_key(b"12345678")
        );
    }

    /// Direct TCP handshake against a fake password-protected VNC server.
    #[tokio::test]
    async fn tcp_handshake_supports_vnc_password_auth() {
        use tokio::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let challenge = [7u8; 16];
        let expected = vnc_auth_response(b"secret", &challenge);
        let fake = tokio::spawn(async move {
            let (mut server, _) = listener.accept().await.unwrap();
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut version = [0; 12];
            server.read_exact(&mut version).await.unwrap();
            assert_eq!(&version, b"RFB 003.008\n");
            server.write_all(&[1, 2]).await.unwrap(); // VNC auth only
            assert_eq!(server.read_u8().await.unwrap(), 2);
            server.write_all(&challenge).await.unwrap();
            let mut response = [0u8; 16];
            server.read_exact(&mut response).await.unwrap();
            assert_eq!(response, expected);
            server.write_all(&0u32.to_be_bytes()).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1); // shared flag
            let mut init = vec![0u8; 24];
            init[0..2].copy_from_slice(&1280u16.to_be_bytes());
            init[2..4].copy_from_slice(&720u16.to_be_bytes());
            server.write_all(&init).await.unwrap();
            let mut setup = [0u8; 46];
            server.read_exact(&mut setup).await.unwrap();
            assert_eq!(
                &setup[..20],
                &[
                    0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0
                ]
            );
            assert_eq!(&setup[20..24], &[2, 0, 0, 3]);
            assert_eq!(&setup[24..28], &16i32.to_be_bytes()); // ZRLE
            assert_eq!(&setup[28..32], &5i32.to_be_bytes()); // Hextile
            assert_eq!(&setup[32..36], &0i32.to_be_bytes()); // Raw
            assert_eq!(&setup[36..], &update_request(1280, 720, false));
            // Close: the viewer must surface the disconnect.
        });
        let state = Arc::new(Mutex::new(Shared {
            session: RemoteSession::new("vnc://127.0.0.1:5900").unwrap(),
            frame: Frame::default(),
        }));
        let (send, _receive) = mpsc::channel(8);
        let (_input_send, input) = mpsc::channel(8);
        let stream = TcpStream::connect(address).await.unwrap();
        assert!(
            serve(state.clone(), input, send, stream, Some("secret".into()))
                .await
                .is_err()
        );
        let shared = state.lock().unwrap();
        assert!(matches!(
            shared.session.state,
            VncConnectionState::Connected {
                width: 1280,
                height: 720
            }
        ));
        fake.await.unwrap();
    }

    /// Without a password a VNC-auth-only server must fail with guidance.
    #[tokio::test]
    async fn tcp_handshake_without_password_explains_auth() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let fake = tokio::spawn(async move {
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut version = [0; 12];
            server.read_exact(&mut version).await.unwrap();
            server.write_all(&[1, 2]).await.unwrap();
        });
        let error = match handshake(&mut client, None).await {
            Err(error) => error,
            Ok(_) => panic!("handshake should fail without a VNC password"),
        };
        assert!(error.to_string().contains("VELINK_VNC_PASSWORD"));
        fake.abort();
    }

    /// End-to-end check against a real server, for example through
    /// `kubectl -n kigawa-net-velink port-forward svc/velink-remote 18080:8080`:
    ///
    /// ```sh
    /// VELINK_TEST_ENDPOINT=ws://127.0.0.1:18080/vnc \
    ///   cargo test -p velink-desktop -- --ignored live_zrle
    /// ```
    #[tokio::test]
    #[ignore = "needs a running velink-remote; set VELINK_TEST_ENDPOINT"]
    async fn live_zrle_updates_from_a_real_server() {
        let Ok(endpoint) = std::env::var("VELINK_TEST_ENDPOINT") else {
            return;
        };
        let state = Arc::new(Mutex::new(Shared {
            session: RemoteSession::new(&endpoint).unwrap(),
            frame: Frame::default(),
        }));
        let (mut stream, transport) = tokio::io::duplex(256 * 1024);
        let bridge_endpoint = endpoint.clone();
        let bridge = tokio::spawn(async move { bridge(&bridge_endpoint, None, transport).await });
        let frame = handshake(&mut stream, None).await.unwrap();
        assert!(frame.width > 0 && frame.height > 0);
        let (width, height) = (frame.width, frame.height);
        {
            let mut shared = state.lock().unwrap();
            shared.session.state = VncConnectionState::Connected { width, height };
            shared.frame = frame;
        }
        let (read, mut write) = tokio::io::split(stream);
        let (send, mut receive) = mpsc::channel::<Vec<u8>>(8);
        let writer = tokio::spawn(async move {
            while let Some(request) = receive.recv().await {
                if write.write_all(&request).await.is_err() {
                    break;
                }
            }
        });
        // Updates keep arriving; the decoder must survive several seconds of them.
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            read_updates(read, state.clone(), send),
        )
        .await;
        bridge.abort();
        writer.abort();
        assert!(result.is_err(), "read_updates stopped early: {result:?}");
        let shared = state.lock().unwrap();
        assert_eq!(shared.frame.width, width);
        assert_eq!(shared.frame.height, height);
        assert!(
            shared.frame.pixels.iter().any(|pixel| *pixel != 0),
            "no pixel was decoded"
        );
    }
}
