//! The VDSP wire format: control, video, input and feedback.
//!
//! Control, input and feedback are JSON text frames so they stay inspectable
//! and evolvable. Video is a binary frame with a fixed 52-byte header: a
//! decoder can locate the payload without parsing, and the epochs travel with
//! every frame so a late or replayed frame is rejected before it is decoded.

use serde::{Deserialize, Serialize};

use crate::epoch::{ControlStamp, InputStamp, VideoStamp};

/// Protocol version written into every handshake and video header.
pub const PROTOCOL_VERSION: u16 = 1;
/// Oldest version this build still speaks.
pub const MIN_PROTOCOL_VERSION: u16 = 1;

/// Video payload formats. Order in a `Hello` is the sender's preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    /// Uncompressed RGB; local or trusted links only.
    Raw,
    H264,
    Vp8,
    /// A relayed RFB session, used while the agent has no encoder yet.
    Rfb,
}

impl Codec {
    pub fn id(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::H264 => 1,
            Self::Vp8 => 2,
            Self::Rfb => 3,
        }
    }

    pub fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Raw),
            1 => Some(Self::H264),
            2 => Some(Self::Vp8),
            3 => Some(Self::Rfb),
            _ => None,
        }
    }
}

/// Per-frame video flags.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoFlags(pub u8);

impl VideoFlags {
    pub const KEYFRAME: u8 = 1 << 0;
    /// Frames before this one were not delivered; a decoder must reset.
    pub const DISCONTINUITY: u8 = 1 << 1;

    pub fn keyframe(self) -> bool {
        self.0 & Self::KEYFRAME != 0
    }

    pub fn discontinuity(self) -> bool {
        self.0 & Self::DISCONTINUITY != 0
    }

    pub fn with_keyframe(mut self) -> Self {
        self.0 |= Self::KEYFRAME;
        self
    }

    pub fn with_discontinuity(mut self) -> Self {
        self.0 |= Self::DISCONTINUITY;
        self
    }
}

/// Why a frame could not be decoded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FrameError {
    TooShort { len: usize },
    BadMagic,
    UnsupportedVersion(u8),
    UnknownCodec(u8),
    Truncated { expected: usize, got: usize },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort { len } => {
                write!(
                    f,
                    "video frame is {len} bytes, header needs {VIDEO_HEADER_LEN}"
                )
            }
            Self::BadMagic => write!(f, "video frame does not start with VDSP"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported video header version {version}")
            }
            Self::UnknownCodec(id) => write!(f, "unknown codec id {id}"),
            Self::Truncated { expected, got } => {
                write!(f, "video payload is {got} bytes, header says {expected}")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// Fixed header length of a video frame.
///
/// ```text
///  0..4   magic "VDSP"
///  4      header version
///  5      flags (keyframe, discontinuity)
///  6      codec id
///  7      reserved
///  8..16  runtime generation
/// 16..24  display epoch
/// 24..32  stream epoch
/// 32..36  surface
/// 36..40  frame id
/// 40..44  payload length
/// 44..52  timestamp (µs, monotonic per stream)
/// ```
pub const VIDEO_HEADER_LEN: usize = 52;
const MAGIC: [u8; 4] = *b"VDSP";

/// One video frame: header plus codec payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoFrame {
    pub stamp: VideoStamp,
    pub surface: u32,
    pub frame_id: u32,
    pub timestamp_us: u64,
    pub codec: Codec,
    pub flags: VideoFlags,
    pub payload: Vec<u8>,
}

impl VideoFrame {
    pub fn keyframe(
        stamp: VideoStamp,
        surface: u32,
        frame_id: u32,
        timestamp_us: u64,
        codec: Codec,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            stamp,
            surface,
            frame_id,
            timestamp_us,
            codec,
            flags: VideoFlags::default().with_keyframe().with_discontinuity(),
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VIDEO_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION as u8);
        out.push(self.flags.0);
        out.push(self.codec.id());
        out.push(0);
        out.extend_from_slice(&self.stamp.runtime_generation.to_be_bytes());
        out.extend_from_slice(&self.stamp.display_epoch.to_be_bytes());
        out.extend_from_slice(&self.stamp.stream_epoch.to_be_bytes());
        out.extend_from_slice(&self.surface.to_be_bytes());
        out.extend_from_slice(&self.frame_id.to_be_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.timestamp_us.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() < VIDEO_HEADER_LEN {
            return Err(FrameError::TooShort { len: bytes.len() });
        }
        if bytes[0..4] != MAGIC {
            return Err(FrameError::BadMagic);
        }
        if bytes[4] != PROTOCOL_VERSION as u8 {
            return Err(FrameError::UnsupportedVersion(bytes[4]));
        }
        let flags = VideoFlags(bytes[5]);
        let codec = Codec::from_id(bytes[6]).ok_or(FrameError::UnknownCodec(bytes[6]))?;
        let u64_at =
            |at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().expect("checked length"));
        let u32_at =
            |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("checked length"));
        let stamp = VideoStamp {
            runtime_generation: u64_at(8),
            display_epoch: u64_at(16),
            stream_epoch: u64_at(24),
        };
        let surface = u32_at(32);
        let frame_id = u32_at(36);
        let payload_len = u32_at(40) as usize;
        let timestamp_us = u64_at(44);
        let payload = &bytes[VIDEO_HEADER_LEN..];
        if payload.len() != payload_len {
            return Err(FrameError::Truncated {
                expected: payload_len,
                got: payload.len(),
            });
        }
        Ok(Self {
            stamp,
            surface,
            frame_id,
            timestamp_us,
            codec,
            flags,
            payload: payload.to_vec(),
        })
    }
}

/// Control channel body. Versioned by `PROTOCOL_VERSION` in the handshake.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlBody {
    /// Client → agent: what the client speaks and can display.
    Hello {
        version: u16,
        codecs: Vec<Codec>,
        max_width: u16,
        max_height: u16,
        features: Vec<String>,
    },
    /// Agent → client: the agreed codec and geometry. The runtime
    /// generation is in the frame's stamp, as it is on every control frame.
    Welcome {
        version: u16,
        codec: Codec,
        width: u16,
        height: u16,
        surfaces: u32,
    },
    SurfaceCreated {
        surface: u32,
        width: u16,
        height: u16,
        title: String,
        parent: Option<u32>,
        display_epoch: u64,
    },
    SurfaceResized {
        surface: u32,
        width: u16,
        height: u16,
        display_epoch: u64,
    },
    SurfaceClosed {
        surface: u32,
        display_epoch: u64,
    },
    /// A surface starts producing video under `stream_epoch`.
    StreamReady {
        surface: u32,
        codec: Codec,
        stream_epoch: u64,
    },
    StreamPaused {
        surface: u32,
        stream_epoch: u64,
    },
    StreamResumed {
        surface: u32,
        stream_epoch: u64,
    },
    /// Ask the agent to send a keyframe; decoding resumes at `after_frame`.
    KeyframeRequested {
        surface: u32,
        after_frame: u32,
    },
    Bye {
        code: u16,
        reason: String,
    },
}

/// A control frame: the connection it belongs to plus its body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlMessage {
    #[serde(flatten)]
    pub stamp: ControlStamp,
    #[serde(flatten)]
    pub body: ControlBody,
}

impl ControlMessage {
    pub fn new(stamp: ControlStamp, body: ControlBody) -> Self {
        Self { stamp, body }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The display epoch this frame announces, if it announces one.
    ///
    /// Surface changes carry it so the client learns about a rebuilt display
    /// without a separate epoch channel; a newer value is adopted, an older
    /// one is ignored.
    pub fn announced_display_epoch(&self) -> Option<u64> {
        match self.body {
            ControlBody::SurfaceCreated { display_epoch, .. }
            | ControlBody::SurfaceResized { display_epoch, .. }
            | ControlBody::SurfaceClosed { display_epoch, .. } => Some(display_epoch),
            _ => None,
        }
    }

    /// The stream epoch this frame announces, if it announces one.
    pub fn announced_stream_epoch(&self) -> Option<u64> {
        match self.body {
            ControlBody::StreamReady { stream_epoch, .. }
            | ControlBody::StreamPaused { stream_epoch, .. }
            | ControlBody::StreamResumed { stream_epoch, .. } => Some(stream_epoch),
            _ => None,
        }
    }
}

/// Modifier bits carried by [`InputBody`]'s `modifiers` field.
pub mod modifiers {
    pub const SHIFT: u8 = 1 << 0;
    pub const CONTROL: u8 = 1 << 1;
    pub const ALT: u8 = 1 << 2;
    pub const META: u8 = 1 << 3;
}

/// Input channel body: pointer, keyboard and focus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputBody {
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerDown {
        x: f32,
        y: f32,
        button: u8,
    },
    PointerUp {
        x: f32,
        y: f32,
        button: u8,
    },
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    KeyDown {
        key: String,
        code: String,
        modifiers: u8,
        text: Option<String>,
    },
    KeyUp {
        key: String,
        code: String,
        modifiers: u8,
    },
    /// Focus handover. The sender must advance `focus_epoch` first.
    Focus {
        focused: bool,
    },
}

/// An input frame: the connection and focus it is valid for, plus its body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputMessage {
    #[serde(flatten)]
    pub stamp: InputStamp,
    #[serde(flatten)]
    pub body: InputBody,
}

impl InputMessage {
    pub fn new(stamp: InputStamp, body: InputBody) -> Self {
        Self { stamp, body }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

/// Feedback channel body: what the receiver did with the video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeedbackBody {
    FrameAcked {
        surface: u32,
        frame_id: u32,
    },
    Stats {
        surface: u32,
        fps: f32,
        bitrate_bps: u64,
        dropped: u32,
    },
    /// The client could not decode; the agent must restart from a keyframe.
    DecodeFailed {
        surface: u32,
        reason: String,
    },
}

/// A feedback frame on the same connection as its control frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedbackMessage {
    #[serde(flatten)]
    pub stamp: ControlStamp,
    #[serde(flatten)]
    pub body: FeedbackBody,
}

impl FeedbackMessage {
    pub fn new(stamp: ControlStamp, body: FeedbackBody) -> Self {
        Self { stamp, body }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp() -> VideoStamp {
        VideoStamp {
            runtime_generation: 4,
            display_epoch: 2,
            stream_epoch: 9,
        }
    }

    #[test]
    fn a_video_frame_round_trips_with_its_header() {
        let frame =
            VideoFrame::keyframe(stamp(), 12, 340, 1_700_000, Codec::H264, vec![1, 2, 3, 4]);
        let decoded = VideoFrame::decode(&frame.encode()).unwrap();
        assert_eq!(decoded, frame);
        assert!(decoded.flags.keyframe());
        assert!(decoded.flags.discontinuity());
        assert_eq!(decoded.stamp.stream_epoch, 9);
    }

    #[test]
    fn a_video_header_is_independent_of_the_payload_length() {
        for len in [0usize, 1, 17, 4096] {
            let frame = VideoFrame {
                stamp: stamp(),
                surface: 1,
                frame_id: 2,
                timestamp_us: 3,
                codec: Codec::Raw,
                flags: VideoFlags::default(),
                payload: vec![7; len],
            };
            let encoded = frame.encode();
            assert_eq!(encoded.len(), VIDEO_HEADER_LEN + len);
            assert_eq!(VideoFrame::decode(&encoded).unwrap().payload.len(), len);
        }
    }

    #[test]
    fn a_broken_video_frame_is_rejected() {
        assert_eq!(
            VideoFrame::decode(&[0u8; 10]),
            Err(FrameError::TooShort { len: 10 })
        );
        let mut bad_magic = VideoFrame::keyframe(stamp(), 1, 1, 1, Codec::Raw, vec![9]).encode();
        bad_magic[0] = b'X';
        assert_eq!(VideoFrame::decode(&bad_magic), Err(FrameError::BadMagic));
        let mut bad_version = VideoFrame::keyframe(stamp(), 1, 1, 1, Codec::Raw, vec![9]).encode();
        bad_version[4] = 99;
        assert_eq!(
            VideoFrame::decode(&bad_version),
            Err(FrameError::UnsupportedVersion(99))
        );
        let mut bad_codec = VideoFrame::keyframe(stamp(), 1, 1, 1, Codec::Raw, vec![9]).encode();
        bad_codec[6] = 42;
        assert_eq!(
            VideoFrame::decode(&bad_codec),
            Err(FrameError::UnknownCodec(42))
        );
        // The header declares its payload length, so a frame cut short by a
        // relay or a bad read is rejected instead of decoded as garbage.
        let mut truncated = VideoFrame::keyframe(stamp(), 1, 1, 1, Codec::Raw, vec![9; 8]).encode();
        truncated.truncate(VIDEO_HEADER_LEN + 4);
        assert_eq!(
            VideoFrame::decode(&truncated),
            Err(FrameError::Truncated {
                expected: 8,
                got: 4
            })
        );
    }

    #[test]
    fn control_frames_carry_their_connection() {
        let message = ControlMessage::new(
            ControlStamp {
                runtime_generation: 4,
                connection_epoch: 11,
            },
            ControlBody::SurfaceCreated {
                surface: 3,
                width: 800,
                height: 600,
                title: "editor".to_owned(),
                parent: None,
                display_epoch: 2,
            },
        );
        let json = message.to_json().unwrap();
        assert!(json.contains("\"type\":\"surface_created\""));
        assert!(json.contains("\"connection_epoch\":11"));
        assert_eq!(ControlMessage::from_json(&json).unwrap(), message);
        assert_eq!(message.announced_display_epoch(), Some(2));
        assert_eq!(message.announced_stream_epoch(), None);
    }

    #[test]
    fn stream_frames_announce_their_stream_epoch() {
        let message = ControlMessage::new(
            ControlStamp {
                runtime_generation: 1,
                connection_epoch: 1,
            },
            ControlBody::StreamReady {
                surface: 3,
                codec: Codec::Rfb,
                stream_epoch: 5,
            },
        );
        let decoded = ControlMessage::from_json(&message.to_json().unwrap()).unwrap();
        assert_eq!(decoded.announced_stream_epoch(), Some(5));
        assert_eq!(decoded.announced_display_epoch(), None);
    }

    #[test]
    fn input_frames_carry_connection_and_focus() {
        let message = InputMessage::new(
            InputStamp {
                runtime_generation: 4,
                connection_epoch: 11,
                focus_epoch: 6,
            },
            InputBody::KeyDown {
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: 0,
                text: Some("a".to_owned()),
            },
        );
        let json = message.to_json().unwrap();
        assert!(json.contains("\"type\":\"key_down\""));
        let decoded = InputMessage::from_json(&json).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(decoded.stamp.focus_epoch, 6);
    }

    #[test]
    fn feedback_frames_round_trip() {
        let message = FeedbackMessage::new(
            ControlStamp {
                runtime_generation: 4,
                connection_epoch: 11,
            },
            FeedbackBody::DecodeFailed {
                surface: 3,
                reason: "unsupported parameter sets".to_owned(),
            },
        );
        let decoded = FeedbackMessage::from_json(&message.to_json().unwrap()).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn codec_ids_are_stable_and_reversible() {
        for codec in [Codec::Raw, Codec::H264, Codec::Vp8, Codec::Rfb] {
            assert_eq!(Codec::from_id(codec.id()), Some(codec));
        }
        assert_eq!(Codec::from_id(42), None);
    }
}
