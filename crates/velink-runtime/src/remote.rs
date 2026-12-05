//! exkes remote runtime adapter.
//!
//! Velink writes desired state to the exkes control plane; exkes owns the
//! runtime rows, Pods and their lifecycle. The API is small and documented in
//! the exkes repository (`/v1/workspaces`, `/v1/workspaces/{id}/runtimes`),
//! so this module keeps the HTTP surface explicit instead of hiding it behind
//! a general client.
//!
//! Transport is injectable: production uses `curl` (the same approach as the
//! Kubernetes lease helper in `velink-remote`, and it keeps the dependency
//! surface small), while tests use a canned [`Transport`].

use std::collections::BTreeMap;

use serde::Deserialize;

/// Connection settings for one exkes API.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteConfig {
    /// API base URL without a trailing slash, e.g. `https://exkes.kigawa.net`.
    pub endpoint: String,
    /// Optional bearer token. The current exkes API is unauthenticated, but
    /// sending the header when configured is forward-compatible.
    pub token: Option<String>,
}

impl RemoteConfig {
    pub fn new(endpoint: impl Into<String>) -> Self {
        let endpoint = endpoint.into();
        Self {
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            token: std::env::var("VELINK_EXKES_TOKEN")
                .ok()
                .filter(|value| !value.is_empty()),
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.endpoint, path)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub path: String,
    pub body: Option<String>,
    /// Sent as `Idempotency-Key`; exkes replays a request with the same key.
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// How the client talks HTTP. Implemented by [`CurlTransport`]; tests replace
/// it with canned responses so they never touch the network.
pub trait Transport: Clone {
    fn send(&self, config: &RemoteConfig, request: &HttpRequest) -> Result<HttpResponse, String>;
}

/// `curl`-backed transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurlTransport {
    pub binary: String,
}

impl CurlTransport {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(std::env::var("VELINK_CURL_BIN").unwrap_or_else(|_| "curl".to_owned()))
    }

    /// Argument list for one request. Exposed for tests and diagnostics.
    pub fn arguments(&self, config: &RemoteConfig, request: &HttpRequest) -> Vec<String> {
        let mut args = vec![
            "--silent".to_owned(),
            "--show-error".to_owned(),
            "--max-time".to_owned(),
            "30".to_owned(),
            "--request".to_owned(),
            request.method.to_owned(),
            "--write-out".to_owned(),
            "\\n%{http_code}".to_owned(),
        ];
        if let Some(token) = &config.token {
            args.push("--header".to_owned());
            args.push(format!("Authorization: Bearer {token}"));
        }
        if let Some(key) = &request.idempotency_key {
            args.push("--header".to_owned());
            args.push(format!("Idempotency-Key: {key}"));
        }
        if request.body.is_some() {
            args.push("--header".to_owned());
            args.push("Content-Type: application/json".to_owned());
            // `--data-binary @-` reads the body from stdin, so it never lands
            // in the process list or shell history.
            args.push("--data-binary".to_owned());
            args.push("@-".to_owned());
        }
        args.push(config.url(&request.path));
        args
    }
}

impl Transport for CurlTransport {
    fn send(&self, config: &RemoteConfig, request: &HttpRequest) -> Result<HttpResponse, String> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let args = self.arguments(config, request);
        let mut command = Command::new(&self.binary);
        command
            .args(&args)
            .stdin(if request.body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not run {}: {error}", self.binary))?;
        if let Some(body) = &request.body {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(body.as_bytes())
                .map_err(|error| format!("could not send request body: {error}"))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| format!("{} did not complete: {error}", self.binary))?;
        if !output.status.success() {
            return Err(format!(
                "{} failed: {}",
                self.binary,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        // `--write-out` appends the status code on its own last line.
        let text = String::from_utf8_lossy(&output.stdout);
        let (body, status) = text
            .rsplit_once('\n')
            .ok_or_else(|| "curl output did not contain a status code".to_owned())?;
        let status = status
            .trim()
            .parse::<u16>()
            .map_err(|_| format!("unexpected status code {status:?}"))?;
        Ok(HttpResponse {
            status,
            body: body.to_owned(),
        })
    }
}

#[derive(Debug)]
pub enum RemoteError {
    /// The request could not be made (curl missing, network failure).
    Transport(String),
    /// exkes answered with a non-2xx status.
    Api { status: u16, message: String },
    /// exkes answered 2xx with a body this client could not read.
    Parse(String),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "exkes request failed: {message}"),
            Self::Api { status, message } => {
                write!(f, "exkes answered {status}: {message}")
            }
            Self::Parse(message) => write!(f, "could not read the exkes response: {message}"),
        }
    }
}

impl RemoteError {
    /// A Workspace that exkes has not finished placing yet. exkes wants the
    /// controller to observe READY + VERIFIED before a runtime may attach, so
    /// the actionable advice is "retry shortly", not "fix the manifest".
    pub fn is_workspace_not_ready(&self) -> bool {
        matches!(
            self,
            Self::Api { status: 409, message }
                if message.contains("placement is not verified")
        )
    }

    /// A state transition that exkes refused because the controller (or a
    /// previous call) is moving the same row. Retrying after a short wait is
    /// safe: the endpoints are idempotent in the target state.
    pub fn is_transition_conflict(&self) -> bool {
        matches!(
            self,
            Self::Api { status: 409, message }
                if message.contains("being modified concurrently")
        )
    }
}

impl std::error::Error for RemoteError {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub status: String,
    /// Placement verified by the controller: runtimes may attach.
    #[serde(default)]
    pub placement_state: Option<String>,
}

impl Workspace {
    /// A workspace that is being deleted or failed must not be reused.
    pub fn reusable(&self) -> bool {
        !matches!(self.status.as_str(), "DELETING" | "DELETED" | "ERROR")
    }

    /// True when exkes reports the workspace as READY and its PVC placement
    /// as VERIFIED. exkes also requires a placement generation, which the
    /// API does not expose; a 409 from runtime creation remains the final
    /// authority, so this is only the "worth trying now" gate.
    pub fn ready(&self) -> bool {
        self.status == "READY"
            && self
                .placement_state
                .as_deref()
                .is_none_or(|state| state == "VERIFIED")
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct WorkspaceList {
    pub items: Vec<Workspace>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub template_id: String,
    #[serde(default)]
    pub pod_name: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// `POST /v1/runtimes/{id}/terminal-sessions` response.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionResponse {
    pub id: String,
    pub runtime_id: String,
    pub token: String,
    /// Absolute expiry; the gateway enforces it.
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct RuntimeList {
    pub items: Vec<Runtime>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

/// Desired state for one runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeRequest {
    pub template_id: String,
    pub ttl_seconds: Option<u64>,
    pub labels: BTreeMap<String, String>,
}

/// Minimal exkes client over an injectable transport.
pub struct ExkesClient<T: Transport> {
    config: RemoteConfig,
    transport: T,
}

impl<T: Transport> ExkesClient<T> {
    pub fn new(config: RemoteConfig, transport: T) -> Self {
        Self { config, transport }
    }

    pub fn config(&self) -> &RemoteConfig {
        &self.config
    }

    fn send(
        &self,
        method: &'static str,
        path: String,
        body: Option<String>,
        idempotency_key: Option<String>,
    ) -> Result<String, RemoteError> {
        let response = self
            .transport
            .send(
                &self.config,
                &HttpRequest {
                    method,
                    path,
                    body,
                    idempotency_key,
                },
            )
            .map_err(RemoteError::Transport)?;
        if !(200..300).contains(&response.status) {
            let message = serde_json::from_str::<ApiError>(&response.body)
                .map(|error| format!("{} ({})", error.message, error.code))
                .unwrap_or_else(|_| response.body.trim().to_owned());
            return Err(RemoteError::Api {
                status: response.status,
                message,
            });
        }
        Ok(response.body)
    }

    /// Workspaces with exactly this name. DELETED rows are not returned by
    /// the API, but a DELETING row can be, so callers filter on `reusable`.
    pub fn find_workspaces(&self, name: &str) -> Result<Vec<Workspace>, RemoteError> {
        let path = format!("/v1/workspaces?name={}", percent_encode(name));
        let body = self.send("GET", path, None, None)?;
        serde_json::from_str::<WorkspaceList>(&body)
            .map(|list| list.items)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    pub fn create_workspace(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
    ) -> Result<Workspace, RemoteError> {
        let body = serde_json::json!({ "name": name, "labels": labels }).to_string();
        let response = self.send(
            "POST",
            "/v1/workspaces".to_owned(),
            Some(body),
            Some(format!("velink-workspace-{name}")),
        )?;
        serde_json::from_str::<Workspace>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    /// Reuse a live workspace with this name, or create it.
    pub fn ensure_workspace(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
    ) -> Result<Workspace, RemoteError> {
        let existing = self.find_workspaces(name)?;
        if let Some(workspace) = existing.into_iter().find(Workspace::reusable) {
            return Ok(workspace);
        }
        self.create_workspace(name, labels)
    }

    pub fn list_runtimes(&self, workspace_id: &str) -> Result<Vec<Runtime>, RemoteError> {
        let path = format!(
            "/v1/workspaces/{}/runtimes?limit=200",
            percent_encode(workspace_id)
        );
        let body = self.send("GET", path, None, None)?;
        serde_json::from_str::<RuntimeList>(&body)
            .map(|list| list.items)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    pub fn create_runtime(
        &self,
        workspace_id: &str,
        request: &RuntimeRequest,
        idempotency_key: Option<String>,
    ) -> Result<Runtime, RemoteError> {
        let body = serde_json::json!({
            "templateId": request.template_id,
            "ttlSeconds": request.ttl_seconds,
            "labels": request.labels,
        })
        .to_string();
        let path = format!("/v1/workspaces/{}/runtimes", percent_encode(workspace_id));
        let response = self.send("POST", path, Some(body), idempotency_key)?;
        serde_json::from_str::<Runtime>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    pub fn start_runtime(
        &self,
        workspace_id: &str,
        runtime_id: &str,
    ) -> Result<Runtime, RemoteError> {
        let path = format!(
            "/v1/workspaces/{}/runtimes/{}/start",
            percent_encode(workspace_id),
            percent_encode(runtime_id)
        );
        let response = self.send("POST", path, None, None)?;
        serde_json::from_str::<Runtime>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    /// Request a stop. exkes confirms asynchronously; poll `get_runtime`.
    pub fn stop_runtime(
        &self,
        workspace_id: &str,
        runtime_id: &str,
    ) -> Result<Runtime, RemoteError> {
        let path = format!(
            "/v1/workspaces/{}/runtimes/{}/stop",
            percent_encode(workspace_id),
            percent_encode(runtime_id)
        );
        let response = self.send("POST", path, None, None)?;
        serde_json::from_str::<Runtime>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    pub fn delete_runtime(
        &self,
        workspace_id: &str,
        runtime_id: &str,
    ) -> Result<Runtime, RemoteError> {
        let path = format!(
            "/v1/workspaces/{}/runtimes/{}",
            percent_encode(workspace_id),
            percent_encode(runtime_id)
        );
        let response = self.send("DELETE", path, None, None)?;
        serde_json::from_str::<Runtime>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    pub fn get_runtime(
        &self,
        workspace_id: &str,
        runtime_id: &str,
    ) -> Result<Runtime, RemoteError> {
        let path = format!(
            "/v1/workspaces/{}/runtimes/{}",
            percent_encode(workspace_id),
            percent_encode(runtime_id)
        );
        let response = self.send("GET", path, None, None)?;
        serde_json::from_str::<Runtime>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }

    /// Issue a single-use terminal session token. This is the only credential
    /// the gateway accepts, and only as the first WebSocket frame.
    pub fn create_terminal_session(
        &self,
        runtime_id: &str,
    ) -> Result<TerminalSessionResponse, RemoteError> {
        let path = format!(
            "/v1/runtimes/{}/terminal-sessions",
            percent_encode(runtime_id)
        );
        let response = self.send("POST", path, None, None)?;
        serde_json::from_str::<TerminalSessionResponse>(&response)
            .map_err(|error| RemoteError::Parse(error.to_string()))
    }
}

/// The terminal gateway WebSocket endpoint for an exkes API base URL.
///
/// The gateway is a separate service from the API. Operators can point it
/// elsewhere with `VELINK_EXKES_GATEWAY` (for example a port-forward); the
/// default assumes it shares the API's host at `/v1/terminal`, which is what
/// a single ingress route would expose.
pub fn terminal_gateway_url(endpoint: &str) -> String {
    if let Ok(url) = std::env::var("VELINK_EXKES_GATEWAY") {
        let trimmed = url.trim_end_matches('/');
        if !trimmed.is_empty() {
            // Accept http(s) for convenience; WebSocket needs ws(s).
            let base = if let Some(rest) = trimmed.strip_prefix("https://") {
                format!("wss://{rest}")
            } else if let Some(rest) = trimmed.strip_prefix("http://") {
                format!("ws://{rest}")
            } else {
                trimmed.to_owned()
            };
            return if base.ends_with("/v1/terminal") {
                base
            } else {
                format!("{base}/v1/terminal")
            };
        }
    }
    let trimmed = endpoint.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}/v1/terminal")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}/v1/terminal")
    } else {
        format!("{trimmed}/v1/terminal")
    }
}

/// Percent-encode a path segment or query value. Only unreserved characters
/// pass through, which is enough for exkes names and ids.
pub fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    /// Records requests and returns canned responses in order.
    #[derive(Clone)]
    struct Stub {
        responses: Rc<RefCell<Vec<HttpResponse>>>,
        seen: Rc<RefCell<Vec<HttpRequest>>>,
    }

    impl Stub {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: Rc::new(RefCell::new(responses)),
                seen: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn seen(&self) -> Vec<HttpRequest> {
            self.seen.borrow().clone()
        }
    }

    impl Transport for Stub {
        fn send(
            &self,
            _config: &RemoteConfig,
            request: &HttpRequest,
        ) -> Result<HttpResponse, String> {
            self.seen.borrow_mut().push(request.clone());
            let mut responses = self.responses.borrow_mut();
            if responses.is_empty() {
                return Err("no canned response".to_owned());
            }
            Ok(responses.remove(0))
        }
    }

    fn client(responses: Vec<HttpResponse>) -> ExkesClient<Stub> {
        ExkesClient::new(
            RemoteConfig {
                endpoint: "https://exkes.test".to_owned(),
                token: None,
            },
            Stub::new(responses),
        )
    }

    fn workspace_body(id: &str, name: &str, status: &str) -> String {
        format!(r#"{{"id":"{id}","name":"{name}","status":"{status}"}}"#)
    }

    fn runtime_body(id: &str, status: &str) -> String {
        format!(
            r#"{{"id":"{id}","workspaceId":"ws-1","templateId":"tpl","status":"{status}","labels":{{"velink.application":"editor"}}}}"#
        )
    }

    #[test]
    fn ensure_workspace_reuses_a_live_workspace() {
        let client = client(vec![HttpResponse {
            status: 200,
            body: format!(
                r#"{{"items":[{}],"total":1,"limit":50,"offset":0}}"#,
                workspace_body("ws-1", "dev", "READY")
            ),
        }]);
        let workspace = client
            .ensure_workspace("dev", &BTreeMap::new())
            .expect("reuse");
        assert_eq!(workspace.id, "ws-1");
        let seen = client.transport.seen();
        assert_eq!(seen.len(), 1, "no create request expected: {seen:?}");
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].path, "/v1/workspaces?name=dev");
    }

    #[test]
    fn ensure_workspace_creates_when_missing_or_deleting() {
        let client = client(vec![
            HttpResponse {
                status: 200,
                body: format!(
                    r#"{{"items":[{}],"total":1,"limit":50,"offset":0}}"#,
                    workspace_body("ws-old", "dev", "DELETING")
                ),
            },
            HttpResponse {
                status: 202,
                body: workspace_body("ws-new", "dev", "CREATING"),
            },
        ]);
        let workspace = client
            .ensure_workspace("dev", &BTreeMap::new())
            .expect("create");
        assert_eq!(workspace.id, "ws-new");
        let seen = client.transport.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].method, "POST");
        assert_eq!(seen[1].path, "/v1/workspaces");
        assert_eq!(
            seen[1].idempotency_key.as_deref(),
            Some("velink-workspace-dev")
        );
        let body = seen[1].body.as_deref().expect("body");
        assert!(body.contains(r#""name":"dev""#), "{body}");
    }

    #[test]
    fn create_runtime_posts_the_template_and_labels() {
        let client = client(vec![HttpResponse {
            status: 202,
            body: runtime_body("rt-1", "CREATING"),
        }]);
        let mut labels = BTreeMap::new();
        labels.insert("velink.application".to_owned(), "editor".to_owned());
        let runtime = client
            .create_runtime(
                "ws-1",
                &RuntimeRequest {
                    template_id: "tpl".to_owned(),
                    ttl_seconds: Some(3600),
                    labels: labels.clone(),
                },
                Some("key-1".to_owned()),
            )
            .expect("create");
        assert_eq!(runtime.id, "rt-1");
        let seen = client.transport.seen();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/v1/workspaces/ws-1/runtimes");
        assert_eq!(seen[0].idempotency_key.as_deref(), Some("key-1"));
        let body = seen[0].body.as_deref().expect("body");
        assert!(body.contains(r#""templateId":"tpl""#), "{body}");
        assert!(body.contains(r#""ttlSeconds":3600"#), "{body}");
        assert!(body.contains(r#""velink.application":"editor""#), "{body}");
    }

    #[test]
    fn api_errors_keep_the_common_error_shape() {
        let client = client(vec![HttpResponse {
            status: 409,
            body: r#"{"code":"CONFLICT","message":"workspace name already in use"}"#.to_owned(),
        }]);
        let error = client
            .create_workspace("dev", &BTreeMap::new())
            .expect_err("conflict");
        match error {
            RemoteError::Api { status, message } => {
                assert_eq!(status, 409);
                assert!(message.contains("already in use"), "{message}");
                assert!(message.contains("CONFLICT"), "{message}");
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn only_placement_conflicts_count_as_workspace_not_ready() {
        let not_ready = RemoteError::Api {
            status: 409,
            message: "workspace placement is not verified (CONFLICT)".to_owned(),
        };
        assert!(not_ready.is_workspace_not_ready());
        assert!(!not_ready.is_transition_conflict());
        let other_conflict = RemoteError::Api {
            status: 409,
            message: "workspace name already in use (CONFLICT)".to_owned(),
        };
        assert!(!other_conflict.is_workspace_not_ready());
        let wrong_status = RemoteError::Api {
            status: 500,
            message: "workspace placement is not verified".to_owned(),
        };
        assert!(!wrong_status.is_workspace_not_ready());

        let transition = RemoteError::Api {
            status: 409,
            message: "runtime is being modified concurrently: rt-1 (CONFLICT)".to_owned(),
        };
        assert!(transition.is_transition_conflict());
        assert!(!transition.is_workspace_not_ready());
    }

    #[test]
    fn paths_are_percent_encoded() {
        assert_eq!(percent_encode("dev"), "dev");
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
        let client = client(vec![]);
        let config = client.config();
        assert_eq!(
            config.url("/v1/workspaces"),
            "https://exkes.test/v1/workspaces"
        );
    }

    #[test]
    fn terminal_gateway_url_maps_the_scheme() {
        // The env override is process-global; keep this test scoped to the
        // default mapping.
        assert!(std::env::var_os("VELINK_EXKES_GATEWAY").is_none());
        assert_eq!(
            terminal_gateway_url("https://exkes.kigawa.net"),
            "wss://exkes.kigawa.net/v1/terminal"
        );
        assert_eq!(
            terminal_gateway_url("https://exkes.kigawa.net/"),
            "wss://exkes.kigawa.net/v1/terminal"
        );
        assert_eq!(
            terminal_gateway_url("http://127.0.0.1:18080"),
            "ws://127.0.0.1:18080/v1/terminal"
        );
    }

    #[test]
    fn terminal_session_is_issued_per_runtime() {
        let client = client(vec![HttpResponse {
            status: 201,
            body: r#"{"id":"s1","runtimeId":"rt-1","status":"ISSUED","token":"tok-123","issuedAt":"2026-12-06T00:00:00Z","expiresAt":"2026-12-06T00:05:00Z"}"#
                .to_owned(),
        }]);
        let issued = client.create_terminal_session("rt-1").expect("issue");
        assert_eq!(issued.token, "tok-123");
        assert_eq!(issued.runtime_id, "rt-1");
        let seen = client.transport.seen();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/v1/runtimes/rt-1/terminal-sessions");
        assert!(seen[0].body.is_none());
    }

    #[test]
    fn curl_arguments_carry_auth_body_and_idempotency() {
        let transport = CurlTransport::new("curl");
        let config = RemoteConfig::new("https://exkes.test/").with_token("tok");
        let request = HttpRequest {
            method: "POST",
            path: "/v1/workspaces".to_owned(),
            body: Some("{}".to_owned()),
            idempotency_key: Some("k1".to_owned()),
        };
        let args = transport.arguments(&config, &request);
        assert!(
            args.contains(&"Authorization: Bearer tok".to_owned()),
            "{args:?}"
        );
        assert!(args.contains(&"Idempotency-Key: k1".to_owned()), "{args:?}");
        assert!(args.contains(&"@-".to_owned()), "{args:?}");
        assert_eq!(args.last().unwrap(), "https://exkes.test/v1/workspaces");
        // A GET has no body and therefore no content-type header.
        let get = HttpRequest {
            method: "GET",
            path: "/v1/workspaces?name=dev".to_owned(),
            body: None,
            idempotency_key: None,
        };
        let args = transport.arguments(&config, &get);
        assert!(!args.contains(&"@-".to_owned()), "{args:?}");
        assert!(!args.contains(&"Content-Type: application/json".to_owned()));
    }
}
