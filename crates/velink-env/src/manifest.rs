//! Manifest schemas for `Application` and `Workspace`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const API_VERSION: &str = "velink.io/v1alpha1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeSpec {
    /// `auto`, `local-native`, `local-container`, or `remote`.
    #[serde(default = "default_placement")]
    pub placement: String,
    #[serde(default)]
    pub read_only_root_filesystem: bool,
    /// exkes placement for `remote` applications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteSpec>,
}

impl Default for RuntimeSpec {
    fn default() -> Self {
        Self {
            placement: default_placement(),
            read_only_root_filesystem: false,
            remote: None,
        }
    }
}

/// Where and how an application runs on exkes.
///
/// Velink only records desired state here; the exkes control plane owns the
/// runtime rows, Pods and their lifecycle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSpec {
    /// exkes API base URL, for example `https://exkes.kigawa.net`.
    pub endpoint: String,
    /// exkes Workspace name. Defaults to this Velink workspace's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// exkes runtime template id (`runtime_templates.id`).
    pub template: String,
    /// Runtime TTL in seconds, when the template default is not wanted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
}

fn default_placement() -> String {
    "auto".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSpec {
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// Required Cosign signatures. Paths are relative to the workspace root
    /// and must stay inside it. Empty means "no signature required".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signatures: Vec<ImageSignature>,
}

/// One required signature: `cosign verify --key <key> <image>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSignature {
    /// Public key file, relative to the workspace root.
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSpec {
    #[serde(default = "default_os")]
    pub os: String,
    #[serde(default = "default_arch")]
    pub architecture: String,
}

impl Default for PlatformSpec {
    fn default() -> Self {
        Self {
            os: default_os(),
            architecture: default_arch(),
        }
    }
}

fn default_os() -> String {
    "linux".to_owned()
}

fn default_arch() -> String {
    "amd64".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcesSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySpec {
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default = "default_display_mode")]
    pub mode: String,
}

/// Not `derive(Default)`: that would yield empty strings instead of the
/// documented defaults (`wayland` / `window`), so `resolved.display.mode`
/// would silently disagree with a manifest that omits `display`.
impl Default for DisplaySpec {
    fn default() -> Self {
        Self {
            protocol: default_protocol(),
            mode: default_display_mode(),
        }
    }
}

fn default_protocol() -> String {
    "wayland".to_owned()
}

fn default_display_mode() -> String {
    "window".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageSpec {
    pub name: String,
    pub mount_path: String,
    #[serde(rename = "type", default = "default_storage_type")]
    pub storage_type: String,
}

fn default_storage_type() -> String {
    "persistent".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsSpec {
    #[serde(default = "default_network")]
    pub network: String,
    #[serde(default = "default_clipboard")]
    pub clipboard: String,
    // Field-level defaults must match `Default`: a partial `permissions:`
    // block would otherwise deserialize to empty strings and fail
    // `velink verify` with "access is not denied ()".
    #[serde(default = "default_deny")]
    pub microphone: String,
    #[serde(default = "default_deny")]
    pub camera: String,
    #[serde(default = "default_deny")]
    pub host_filesystem: String,
}

impl Default for PermissionsSpec {
    fn default() -> Self {
        Self {
            network: default_network(),
            clipboard: default_clipboard(),
            microphone: "deny".to_owned(),
            camera: "deny".to_owned(),
            host_filesystem: "deny".to_owned(),
        }
    }
}

fn default_network() -> String {
    "restricted".to_owned()
}

fn default_clipboard() -> String {
    "ask".to_owned()
}

fn default_deny() -> String {
    "deny".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSpec {
    #[serde(default)]
    pub persistent: bool,
    #[serde(default)]
    pub detach_on_close: bool,
}

impl Default for SessionSpec {
    fn default() -> Self {
        Self {
            persistent: true,
            detach_on_close: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySpec {
    #[serde(default = "default_recovery")]
    pub strategy: String,
}

impl Default for RecoverySpec {
    fn default() -> Self {
        Self {
            strategy: default_recovery(),
        }
    }
}

fn default_recovery() -> String {
    "recreate".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvValueFrom {
    /// Name of a host environment variable read at `velink run` time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Workspace-relative file whose content becomes the value.
    /// Read at `velink run` time; never stored in the manifest or lockfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Name of a secret in the workspace secret store (`.velink/secrets.json`,
    /// written by `velink secret set`). Only the name reaches the lockfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvVar {
    pub name: String,
    /// Inline value for non-secret configuration only. Secret-looking
    /// names must use `value_from` so the value never lands in Git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_from: Option<EnvValueFrom>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSpec {
    /// Trusted host program started on the compositor's virtual display.
    /// Unlike containers this is not an isolation boundary; the program
    /// runs with the user's privileges.
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationSpec {
    #[serde(default)]
    pub runtime: RuntimeSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Browser used by the `local-native` runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// Trusted host GUI program used by the `local-native` runtime when
    /// `browser` is not set. Launched on the running compositor through
    /// `velink run` (or ad hoc through `velink launch`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gui: Option<GuiSpec>,
    /// Initial URL for a browser-backed application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub platform: PlatformSpec,
    #[serde(default)]
    pub resources: ResourcesSpec,
    #[serde(default)]
    pub display: DisplaySpec,
    #[serde(default)]
    pub storage: Vec<StorageSpec>,
    #[serde(default)]
    pub permissions: PermissionsSpec,
    #[serde(default)]
    pub session: SessionSpec,
    #[serde(default)]
    pub recovery: RecoverySpec,
    /// Environment variables injected at `velink run` time.
    /// Values are resolved on the machine that runs the application;
    /// the lockfile records only names and sources, never values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvVar>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationManifest {
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    #[serde(default)]
    pub spec: ApplicationSpec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRef {
    #[serde(rename = "ref")]
    pub reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSpec {
    pub name: String,
    #[serde(default)]
    pub persistent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutTab {
    pub application: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutSpec {
    #[serde(default)]
    pub tabs: Vec<LayoutTab>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSpec {
    #[serde(default)]
    pub applications: Vec<AppRef>,
    #[serde(default)]
    pub runtime: RuntimeSpec,
    #[serde(default)]
    pub network: BTreeMap<String, String>,
    #[serde(default)]
    pub volumes: Vec<VolumeSpec>,
    #[serde(default)]
    pub layout: LayoutSpec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceManifest {
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    #[serde(default)]
    pub spec: WorkspaceSpec,
}

#[derive(Debug)]
pub enum ManifestError {
    Io(std::io::Error),
    Parse(String),
    Invalid(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Parse(message) => write!(f, "could not parse manifest: {message}"),
            Self::Invalid(message) => write!(f, "invalid manifest: {message}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Names that look like they carry secrets. Inline `value`s for these are
/// rejected by `verify`: use `valueFrom.env` or `valueFrom.file` so the
/// value never lands in Git, the manifest, or the lockfile.
pub fn is_secret_name(name: &str) -> bool {
    const MARKERS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "private_key",
        "privatekey",
        "credential",
        "access_key",
        "accesskey",
    ];
    let lower = name.to_ascii_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|char| char.is_ascii_alphanumeric() || char == '_')
}

/// Structural checks for `spec.env` that do not need the workspace root.
fn validate_env(path: &Path, spec: &ApplicationSpec) -> Result<(), ManifestError> {
    let mut seen = std::collections::BTreeSet::new();
    for var in &spec.env {
        let where_ = format!("{}: env.{}", path.display(), var.name);
        if !valid_env_name(&var.name) {
            return Err(ManifestError::Invalid(format!(
                "{where_}: invalid environment variable name"
            )));
        }
        if !seen.insert(var.name.clone()) {
            return Err(ManifestError::Invalid(format!(
                "{where_}: duplicate environment variable"
            )));
        }
        match (&var.value, &var.value_from) {
            (Some(_), Some(_)) | (None, None) => {
                return Err(ManifestError::Invalid(format!(
                    "{where_}: set exactly one of value or valueFrom"
                )));
            }
            (Some(_), None) => {}
            (None, Some(from)) => {
                let sources = [
                    from.env.is_some(),
                    from.file.is_some(),
                    from.secret.is_some(),
                ]
                .iter()
                .filter(|present| **present)
                .count();
                if sources != 1 {
                    return Err(ManifestError::Invalid(format!(
                        "{where_}: valueFrom needs exactly one of env, file or secret"
                    )));
                }
                match (&from.env, &from.file, &from.secret) {
                    (Some(name), None, None) if name.is_empty() => {
                        return Err(ManifestError::Invalid(format!(
                            "{where_}: valueFrom.env must not be empty"
                        )));
                    }
                    (None, None, Some(name)) if name.trim().is_empty() => {
                        return Err(ManifestError::Invalid(format!(
                            "{where_}: valueFrom.secret must not be empty"
                        )));
                    }
                    (None, Some(file), None) => {
                        let relative = Path::new(file);
                        if file.is_empty()
                            || relative.is_absolute()
                            || relative.components().any(|component| {
                                matches!(
                                    component,
                                    std::path::Component::ParentDir
                                        | std::path::Component::Prefix(_)
                                )
                            })
                        {
                            return Err(ManifestError::Invalid(format!(
                                "{where_}: valueFrom.file must stay inside the workspace"
                            )));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Structural checks for `runtime.remote`.
///
/// A manifest that declares `placement: remote` must say where and under
/// which template it runs; otherwise the only possible outcome is a late,
/// less actionable failure in `velink deploy`.
fn validate_remote(path: &Path, spec: &ApplicationSpec) -> Result<(), ManifestError> {
    let Some(remote) = &spec.runtime.remote else {
        if spec.runtime.placement == "remote" {
            return Err(ManifestError::Invalid(format!(
                "{}: runtime.placement is remote but runtime.remote is not set",
                path.display()
            )));
        }
        return Ok(());
    };
    let endpoint = remote.endpoint.trim();
    let valid_scheme = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'));
    if !valid_scheme {
        return Err(ManifestError::Invalid(format!(
            "{}: runtime.remote.endpoint must be an http(s) base URL",
            path.display()
        )));
    }
    if remote.template.trim().is_empty() {
        return Err(ManifestError::Invalid(format!(
            "{}: runtime.remote.template must not be empty",
            path.display()
        )));
    }
    if let Some(workspace) = &remote.workspace {
        if workspace.trim().is_empty() {
            return Err(ManifestError::Invalid(format!(
                "{}: runtime.remote.workspace must not be empty",
                path.display()
            )));
        }
    }
    if remote.ttl_seconds == Some(0) {
        return Err(ManifestError::Invalid(format!(
            "{}: runtime.remote.ttlSeconds must be positive",
            path.display()
        )));
    }
    Ok(())
}

pub fn load_application(
    path: &Path,
    expected_name: Option<&str>,
) -> Result<ApplicationManifest, ManifestError> {
    let text = fs::read_to_string(path).map_err(ManifestError::Io)?;
    let manifest: ApplicationManifest =
        serde_yaml::from_str(&text).map_err(|error| ManifestError::Parse(error.to_string()))?;
    if manifest.api_version != API_VERSION {
        return Err(ManifestError::Invalid(format!(
            "{}: unsupported apiVersion {}",
            path.display(),
            manifest.api_version
        )));
    }
    if manifest.kind != "Application" {
        return Err(ManifestError::Invalid(format!(
            "{}: expected kind Application, got {}",
            path.display(),
            manifest.kind
        )));
    }
    if manifest.metadata.name.trim().is_empty() {
        return Err(ManifestError::Invalid(format!(
            "{}: metadata.name is empty",
            path.display()
        )));
    }
    if let Some(expected) = expected_name {
        if manifest.metadata.name != expected {
            return Err(ManifestError::Invalid(format!(
                "{}: metadata.name is {}, expected {}",
                path.display(),
                manifest.metadata.name,
                expected
            )));
        }
    }
    validate_env(path, &manifest.spec)?;
    validate_remote(path, &manifest.spec)?;
    if let Some(gui) = &manifest.spec.gui {
        if gui.program.trim().is_empty() {
            return Err(ManifestError::Invalid(format!(
                "{}: spec.gui.program must not be empty",
                path.display()
            )));
        }
        if manifest.spec.browser.is_some() {
            return Err(ManifestError::Invalid(format!(
                "{}: set exactly one of spec.browser or spec.gui",
                path.display()
            )));
        }
    }
    Ok(manifest)
}

pub fn load_workspace(path: &Path) -> Result<WorkspaceManifest, ManifestError> {
    let text = fs::read_to_string(path).map_err(ManifestError::Io)?;
    let manifest: WorkspaceManifest =
        serde_yaml::from_str(&text).map_err(|error| ManifestError::Parse(error.to_string()))?;
    if manifest.api_version != API_VERSION {
        return Err(ManifestError::Invalid(format!(
            "{}: unsupported apiVersion {}",
            path.display(),
            manifest.api_version
        )));
    }
    if manifest.kind != "Workspace" {
        return Err(ManifestError::Invalid(format!(
            "{}: expected kind Workspace, got {}",
            path.display(),
            manifest.kind
        )));
    }
    if manifest.metadata.name.trim().is_empty() {
        return Err(ManifestError::Invalid(format!(
            "{}: metadata.name is empty",
            path.display()
        )));
    }
    Ok(manifest)
}

/// Resolve an application reference relative to the workspace file.
pub fn resolve_ref(root: &Path, reference: &str) -> PathBuf {
    let path = Path::new(reference);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}
