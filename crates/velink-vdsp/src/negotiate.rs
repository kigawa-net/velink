//! Handshake: what the two ends agree on before any video flows.

use serde::{Deserialize, Serialize};

use crate::frame::{Codec, ControlBody, MIN_PROTOCOL_VERSION};

/// What a client announces when it opens a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub version: u16,
    /// In order of preference; the first one both ends speak wins.
    pub codecs: Vec<Codec>,
    pub max_width: u16,
    pub max_height: u16,
    pub features: Vec<String>,
}

impl ClientHello {
    pub fn new(codecs: Vec<Codec>, max_width: u16, max_height: u16) -> Self {
        Self {
            version: crate::frame::PROTOCOL_VERSION,
            codecs,
            max_width,
            max_height,
            features: Vec::new(),
        }
    }

    pub fn to_body(self) -> ControlBody {
        ControlBody::Hello {
            version: self.version,
            codecs: self.codecs,
            max_width: self.max_width,
            max_height: self.max_height,
            features: self.features,
        }
    }

    pub fn from_body(body: &ControlBody) -> Option<Self> {
        match body {
            ControlBody::Hello {
                version,
                codecs,
                max_width,
                max_height,
                features,
            } => Some(Self {
                version: *version,
                codecs: codecs.clone(),
                max_width: *max_width,
                max_height: *max_height,
                features: features.clone(),
            }),
            _ => None,
        }
    }
}

/// What an agent can provide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCaps {
    pub version: u16,
    /// In order of preference too; only used to decide when both agree.
    pub codecs: Vec<Codec>,
    pub max_width: u16,
    pub max_height: u16,
    /// Generation of the runtime behind this agent. The client adopts it from
    /// `Welcome`, so a client that reconnects to a rebuilt runtime learns the
    /// change instead of assuming the old one is still there.
    pub runtime_generation: u64,
}

/// The result both ends must use from then on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    pub version: u16,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
}

impl Agreement {
    pub fn to_welcome(self, surfaces: u32) -> ControlBody {
        ControlBody::Welcome {
            version: self.version,
            codec: self.codec,
            width: self.width,
            height: self.height,
            surfaces,
        }
    }

    pub fn from_body(body: &ControlBody) -> Option<Self> {
        match body {
            ControlBody::Welcome {
                version,
                codec,
                width,
                height,
                ..
            } => Some(Self {
                version: *version,
                codec: *codec,
                width: *width,
                height: *height,
            }),
            _ => None,
        }
    }
}

/// Why a handshake could not be settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NegotiationError {
    /// Neither side can speak a version this build accepts.
    IncompatibleVersion { client: u16, agent: u16 },
    /// No codec appears in both preference lists.
    NoCommonCodec,
    /// One side caps the display at zero.
    NoCommonResolution,
}

impl std::fmt::Display for NegotiationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompatibleVersion { client, agent } => {
                write!(
                    f,
                    "no common protocol version (client {client}, agent {agent})"
                )
            }
            Self::NoCommonCodec => write!(f, "no codec both ends speak"),
            Self::NoCommonResolution => write!(f, "no resolution both ends allow"),
        }
    }
}

impl std::error::Error for NegotiationError {}

/// Settle version, codec and geometry.
///
/// The client's preference order decides the codec: an agent that can do
/// both should encode what the client decodes best, not what the agent
/// prefers. Geometry is the smaller of the two maxima, so neither end has to
/// resize a buffer the other will not fill.
pub fn negotiate(hello: &ClientHello, caps: &AgentCaps) -> Result<Agreement, NegotiationError> {
    let version = hello.version.min(caps.version);
    if version < MIN_PROTOCOL_VERSION {
        return Err(NegotiationError::IncompatibleVersion {
            client: hello.version,
            agent: caps.version,
        });
    }
    let codec = hello
        .codecs
        .iter()
        .copied()
        .find(|codec| caps.codecs.contains(codec))
        .ok_or(NegotiationError::NoCommonCodec)?;
    let width = hello.max_width.min(caps.max_width);
    let height = hello.max_height.min(caps.max_height);
    if width == 0 || height == 0 {
        return Err(NegotiationError::NoCommonResolution);
    }
    Ok(Agreement {
        version,
        codec,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(codecs: Vec<Codec>) -> ClientHello {
        ClientHello::new(codecs, 1920, 1080)
    }

    fn caps(codecs: Vec<Codec>) -> AgentCaps {
        AgentCaps {
            version: crate::frame::PROTOCOL_VERSION,
            codecs,
            max_width: 2560,
            max_height: 1440,
            runtime_generation: 6,
        }
    }

    #[test]
    fn the_clients_preference_wins_when_both_speak_it() {
        // The agent would rather use H.264, but the client listed VP8 first.
        let agreed = negotiate(
            &hello(vec![Codec::Vp8, Codec::H264]),
            &caps(vec![Codec::H264, Codec::Vp8]),
        )
        .unwrap();
        assert_eq!(agreed.codec, Codec::Vp8);
        assert_eq!(agreed.version, crate::frame::PROTOCOL_VERSION);
    }

    #[test]
    fn a_codec_only_the_agent_has_is_skipped() {
        let agreed = negotiate(
            &hello(vec![Codec::Rfb, Codec::H264]),
            &caps(vec![Codec::H264]),
        )
        .unwrap();
        assert_eq!(agreed.codec, Codec::H264);
    }

    #[test]
    fn no_common_codec_is_an_error_not_a_fallback() {
        assert_eq!(
            negotiate(&hello(vec![Codec::Vp8]), &caps(vec![Codec::H264])),
            Err(NegotiationError::NoCommonCodec)
        );
        assert_eq!(
            negotiate(&hello(vec![]), &caps(vec![Codec::H264])),
            Err(NegotiationError::NoCommonCodec)
        );
    }

    #[test]
    fn geometry_is_the_smaller_of_the_two_maxima() {
        let agreed = negotiate(&hello(vec![Codec::H264]), &caps(vec![Codec::H264])).unwrap();
        assert_eq!((agreed.width, agreed.height), (1920, 1080));

        let narrow = ClientHello::new(vec![Codec::H264], 800, 600);
        let agreed = negotiate(&narrow, &caps(vec![Codec::H264])).unwrap();
        assert_eq!((agreed.width, agreed.height), (800, 600));
    }

    #[test]
    fn a_zero_sized_display_cannot_be_negotiated() {
        let zero = ClientHello::new(vec![Codec::H264], 0, 600);
        assert_eq!(
            negotiate(&zero, &caps(vec![Codec::H264])),
            Err(NegotiationError::NoCommonResolution)
        );
    }

    #[test]
    fn a_version_below_the_minimum_is_refused() {
        let old = ClientHello {
            version: 0,
            ..hello(vec![Codec::H264])
        };
        assert_eq!(
            negotiate(&old, &caps(vec![Codec::H264])),
            Err(NegotiationError::IncompatibleVersion {
                client: 0,
                agent: crate::frame::PROTOCOL_VERSION
            })
        );
    }

    #[test]
    fn the_handshake_bodies_round_trip() {
        let hello = hello(vec![Codec::Vp8, Codec::H264]);
        let body = hello.clone().to_body();
        assert_eq!(ClientHello::from_body(&body), Some(hello));

        let agreed = negotiate(
            &ClientHello::new(vec![Codec::Vp8], 800, 600),
            &caps(vec![Codec::Vp8]),
        )
        .unwrap();
        let welcome = agreed.clone().to_welcome(2);
        assert_eq!(Agreement::from_body(&welcome), Some(agreed));
        assert_eq!(ClientHello::from_body(&welcome), None);
    }
}
