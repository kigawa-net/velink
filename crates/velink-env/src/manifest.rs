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
}

impl Default for RuntimeSpec {
    fn default() -> Self {
        Self {
            placement: default_placement(),
            read_only_root_filesystem: false,
        }
    }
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySpec {
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default = "default_display_mode")]
    pub mode: String,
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
    #[serde(default)]
    pub microphone: String,
    #[serde(default)]
    pub camera: String,
    #[serde(default)]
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
