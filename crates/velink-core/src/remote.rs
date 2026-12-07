//! Runtime-independent configuration and connection state for a remote desktop.

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VncConnectionState {
    Disconnected,
    Connecting,
    Connected { width: u16, height: u16 },
    Failed(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteSession {
    pub endpoint: String,
    pub state: VncConnectionState,
}

impl RemoteSession {
    /// Whether the endpoint uses TLS (and therefore requires authentication).
    pub fn is_secure(&self) -> bool {
        self.endpoint.starts_with("wss://")
    }

    /// Whether the endpoint is a direct TCP VNC server (`vnc://host[:port]`).
    pub fn is_direct_tcp(&self) -> bool {
        self.endpoint.starts_with("vnc://")
    }

    /// Resolve `vnc://host[:port]` to the `host:port` string `TcpStream::connect`
    /// accepts. The port defaults to 5900.
    pub fn vnc_socket(&self) -> Result<String, String> {
        let authority = self
            .endpoint
            .strip_prefix("vnc://")
            .ok_or_else(|| "not a direct TCP endpoint".to_string())?;
        let (host, port) = parse_vnc_authority(authority)?;
        if host.contains(':') {
            Ok(format!("[{host}]:{port}"))
        } else {
            Ok(format!("{host}:{port}"))
        }
    }

    pub fn new(endpoint: impl Into<String>) -> Result<Self, String> {
        let endpoint = endpoint.into();
        if let Some(authority) = endpoint.strip_prefix("vnc://") {
            parse_vnc_authority(authority)?;
            return Ok(Self {
                endpoint,
                state: VncConnectionState::Disconnected,
            });
        }
        let scheme_ok = endpoint.starts_with("ws://") || endpoint.starts_with("wss://");
        // `/vnc` speaks raw RFB, `/vdsp` speaks the display protocol and
        // carries RFB inside it; both end in the same viewer.
        let path_ok = endpoint.ends_with("/vnc") || endpoint.ends_with("/vdsp");
        if !scheme_ok || !path_ok {
            return Err(
                "remote endpoint must be ws://host:port/vnc (or /vdsp), wss://host/vnc or vnc://host[:port]"
                    .into(),
            );
        }
        Ok(Self {
            endpoint,
            state: VncConnectionState::Disconnected,
        })
    }
}

/// Split `vnc://` authority into host and port (default 5900).
fn parse_vnc_authority(authority: &str) -> Result<(String, u16), String> {
    if authority.is_empty() || authority.contains(['/', '?', '#']) {
        return Err(
            "remote endpoint must be ws://host:port/vnc, wss://host/vnc or vnc://host[:port]"
                .into(),
        );
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .ok_or_else(|| "invalid IPv6 address in vnc:// endpoint".to_string())?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port
                .parse::<u16>()
                .map_err(|_| format!("invalid port in vnc:// endpoint: {port:?}"))?,
            None if rest.is_empty() => 5900,
            None => return Err("invalid vnc:// endpoint".into()),
        };
        (host.to_string(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.contains(':') {
            return Err("IPv6 addresses in vnc:// endpoints need [brackets]".into());
        }
        let port = port
            .parse::<u16>()
            .map_err(|_| format!("invalid port in vnc:// endpoint: {port:?}"))?;
        (host.to_string(), port)
    } else {
        (authority.to_string(), 5900)
    };
    if host.is_empty() {
        return Err("vnc:// endpoint needs a host".into());
    }
    if port == 0 {
        return Err("vnc:// endpoint needs a nonzero port".into());
    }
    Ok((host, port))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KubernetesConfig {
    pub namespace: String,
    pub pod_name: Option<String>,
    pub listen_address: std::net::SocketAddr,
    pub display: u16,
    pub width: u16,
    pub height: u16,
    pub vnc_port: u16,
    pub desktop_command: String,
}

impl Default for KubernetesConfig {
    fn default() -> Self {
        Self {
            namespace: "default".into(),
            pod_name: None,
            listen_address: "0.0.0.0:8080".parse().unwrap(),
            display: 99,
            width: 1280,
            height: 720,
            vnc_port: 5900,
            desktop_command: "startxfce4".into(),
        }
    }
}

impl KubernetesConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0
            || self.height == 0
            || u64::from(self.width) * u64::from(self.height) > 16_777_216
        {
            return Err("resolution must be nonzero and at most 16 megapixels".into());
        }
        if self.vnc_port == 0 || self.listen_address.port() == 0 {
            return Err("ports must be nonzero".into());
        }
        if self.desktop_command.trim().is_empty() {
            return Err("desktop command must not be empty".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_rejects_invalid_resolution_and_ports() {
        assert!(KubernetesConfig::default().validate().is_ok());
        for (width, height) in [(0, 720), (1280, 0), (65535, 65535)] {
            let config = KubernetesConfig {
                width,
                height,
                ..Default::default()
            };
            assert!(config.validate().is_err());
        }
        assert!(
            KubernetesConfig {
                vnc_port: 0,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn session_starts_disconnected_and_requires_websocket_endpoint() {
        assert_eq!(
            RemoteSession::new("ws://localhost:8080/vnc").unwrap().state,
            VncConnectionState::Disconnected
        );
        let secure = RemoteSession::new("wss://velink.kigawa.net/vnc").unwrap();
        assert!(secure.is_secure());
        assert!(
            !RemoteSession::new("ws://localhost/vnc")
                .unwrap()
                .is_secure()
        );
        for endpoint in [
            "http://localhost/vnc",
            "https://localhost/vnc",
            "ws://localhost/",
            "wss://localhost/",
        ] {
            assert!(RemoteSession::new(endpoint).is_err());
        }
    }

    #[test]
    fn direct_tcp_endpoints_resolve_with_default_vnc_port() {
        let plain = RemoteSession::new("vnc://192.168.1.2").unwrap();
        assert!(plain.is_direct_tcp());
        assert!(!plain.is_secure());
        assert_eq!(plain.vnc_socket().unwrap(), "192.168.1.2:5900");
        let custom = RemoteSession::new("vnc://example:5901").unwrap();
        assert_eq!(custom.vnc_socket().unwrap(), "example:5901");
        let ipv6 = RemoteSession::new("vnc://[::1]").unwrap();
        assert_eq!(ipv6.vnc_socket().unwrap(), "[::1]:5900");
        let ipv6_port = RemoteSession::new("vnc://[::1]:5901").unwrap();
        assert_eq!(ipv6_port.vnc_socket().unwrap(), "[::1]:5901");
        assert!(
            RemoteSession::new("ws://localhost:8080/vnc")
                .unwrap()
                .vnc_socket()
                .is_err()
        );
        for endpoint in [
            "vnc://",
            "vnc:///",
            "vnc://:5900",
            "vnc:///5900",
            "vnc://host/",
            "vnc://host:0",
            "vnc://host:notaport",
            "vnc://host:99999",
            "vnc://host:5900/path",
            "vnc://[::1",
            "vnc://[::1]extra",
            "vnc://::1",
        ] {
            assert!(RemoteSession::new(endpoint).is_err(), "{endpoint}");
        }
    }
}
