//! Loading, locking, verifying and snapshotting a workspace.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::digest::{digest_dir, digest_file, validate_digest};
use crate::manifest::{
    ApplicationManifest, ManifestError, WorkspaceManifest, load_application, load_workspace,
    resolve_ref,
};
use crate::pin::{PinReport, insert_image_digest};

pub const LOCK_VERSION: u32 = 1;
pub const RUNTIME_API: &str = "1";
const LOCK_FILE: &str = "velink.lock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedEnv {
    pub name: String,
    /// Where the value comes from at run time: `literal`,
    /// `env:<VAR>` or `file:<workspace-relative path>`. Never a value.
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedGui {
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

/// Declared exkes placement. Like `gui` this is a declaration of intent, not
/// a value: the endpoint, workspace name and template are all non-secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedRemote {
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedApplication {
    pub manifest_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_digest: Option<String>,
    /// Environment declarations without values. The lockfile must never
    /// contain secrets (EC-12); values are resolved at `velink run` time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<LockedEnv>,
    /// Declared host GUI program. Unlike containers this names a program
    /// on the machine that runs it, so it is a declaration of intent
    /// rather than a reproducible artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gui: Option<LockedGui>,
    /// Declared exkes placement (endpoint / workspace / template / TTL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<LockedRemote>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedRuntime {
    pub platform: String,
    pub runtime_api: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lockfile {
    pub version: u32,
    #[serde(default)]
    pub applications: BTreeMap<String, LockedApplication>,
    pub runtime: LockedRuntime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimePlacement {
    LocalNative,
    LocalContainer,
    Remote,
}

impl RuntimePlacement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalNative => "local-native",
            Self::LocalContainer => "local-container",
            Self::Remote => "remote",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountPlan {
    pub host: PathBuf,
    pub container: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedApp {
    pub name: String,
    pub runtime: RuntimePlacement,
    /// `repository@sha256:...` when a digest is pinned.
    pub image: Option<String>,
    pub command: Vec<String>,
    pub browser: Option<String>,
    pub url: String,
    /// Declared host GUI program for `local-native` applications without
    /// a browser. Run through the compositor, not executed directly.
    pub gui: Option<crate::manifest::GuiSpec>,
    /// Declared exkes placement for `remote` applications.
    pub remote: Option<crate::manifest::RemoteSpec>,
    /// Declared display protocol/mode (`spec.display`). `mode: vnc` with
    /// `url: vnc://...` marks a containerized desktop app streamed over VNC.
    pub display: crate::manifest::DisplaySpec,
    pub mounts: Vec<MountPlan>,
    pub read_only_root: bool,
    pub network: String,
    /// Clipboard policy from `spec.permissions.clipboard`.
    pub clipboard: String,
    /// Device access from `spec.permissions`. Launching requires `deny`;
    /// anything else is rejected by `LaunchSpec::from_resolved` (NA-16).
    pub microphone: String,
    pub camera: String,
    pub host_filesystem: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPlan {
    pub application: String,
    pub runtime: RuntimePlacement,
    pub mounts: Vec<MountPlan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyPlan {
    pub root: PathBuf,
    pub applications: Vec<AppPlan>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DifferenceKind {
    Changed,
    MissingInLock,
    MissingInWorkspace,
    UnpinnedImage,
    InvalidDigest,
    /// A secret-looking variable carries an inline value. Move it to
    /// `valueFrom.env` or `valueFrom.file` (EC-12).
    SecretValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub application: String,
    pub field: &'static str,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub kind: DifferenceKind,
}

/// Result of one reproducibility level check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LevelState {
    /// Every check for this level passed.
    Pass,
    /// At least one check failed.
    Fail,
    /// The check needs an environment this command cannot provide.
    Unverified,
    /// The level is outside the supported scope.
    Unsupported,
}

impl LevelState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Unverified => "UNVERIFIED",
            Self::Unsupported => "UNSUPPORTED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReproducibilityLevel {
    pub level: u8,
    pub name: &'static str,
    pub state: LevelState,
    /// Human-readable reasons; one line per failed or unchecked item.
    pub details: Vec<String>,
}

impl ReproducibilityLevel {
    fn new(
        level: u8,
        name: &'static str,
        details: Vec<String>,
        state_if_clean: LevelState,
    ) -> Self {
        let state = if details.is_empty() {
            state_if_clean
        } else {
            LevelState::Fail
        };
        Self {
            level,
            name,
            state,
            details,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub name: String,
    pub path: PathBuf,
    pub created: u64,
}

#[derive(Debug)]
pub enum EnvError {
    Io(io::Error),
    Manifest(ManifestError),
    Invalid(String),
    NotFound(String),
}

impl std::fmt::Display for EnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Manifest(error) => write!(f, "{error}"),
            Self::Invalid(message) => write!(f, "{message}"),
            Self::NotFound(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for EnvError {}

impl From<io::Error> for EnvError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<crate::secrets::SecretError> for EnvError {
    fn from(error: crate::secrets::SecretError) -> Self {
        Self::Invalid(error.to_string())
    }
}

impl From<ManifestError> for EnvError {
    fn from(error: ManifestError) -> Self {
        Self::Manifest(error)
    }
}

struct LoadedApplication {
    path: PathBuf,
    manifest: ApplicationManifest,
}

pub struct Environment {
    root: PathBuf,
    workspace: WorkspaceManifest,
    applications: BTreeMap<String, LoadedApplication>,
}

impl Environment {
    pub fn load(root: &Path) -> Result<Self, EnvError> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let workspace_path = root.join("workspace.yaml");
        let workspace = load_workspace(&workspace_path)?;
        validate_placement("workspace", &workspace.spec.runtime.placement)?;
        let mut applications = BTreeMap::new();
        for reference in &workspace.spec.applications {
            let path = resolve_ref(&root, &reference.reference);
            let manifest = load_application(&path, None)?;
            let name = manifest.metadata.name.clone();
            if applications.contains_key(&name) {
                return Err(EnvError::Invalid(format!(
                    "duplicate application {name} in workspace"
                )));
            }
            applications.insert(name, LoadedApplication { path, manifest });
        }
        Ok(Self {
            root,
            workspace,
            applications,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn workspace(&self) -> &WorkspaceManifest {
        &self.workspace
    }

    pub fn application(&self, name: &str) -> Option<&ApplicationManifest> {
        self.applications.get(name).map(|entry| &entry.manifest)
    }

    pub fn application_names(&self) -> impl Iterator<Item = &str> {
        self.applications.keys().map(String::as_str)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.root.join(LOCK_FILE)
    }

    pub fn computed_lock(&self) -> Result<Lockfile, EnvError> {
        let mut applications = BTreeMap::new();
        let mut platform = None;
        for (name, loaded) in &self.applications {
            let manifest_digest = digest_file(&loaded.path)?;
            let image_digest = loaded
                .manifest
                .spec
                .image
                .as_ref()
                .and_then(|image| image.digest.clone());
            let config_digest = digest_dir(&self.root.join("configurations").join(name))?;
            let data_digest = digest_dir(&self.root.join("data").join(name))?;
            let env = loaded
                .manifest
                .spec
                .env
                .iter()
                .map(|var| LockedEnv {
                    name: var.name.clone(),
                    source: env_source(var),
                })
                .collect();
            applications.insert(
                name.clone(),
                LockedApplication {
                    manifest_digest,
                    image_digest,
                    config_digest,
                    data_digest,
                    env,
                    gui: loaded.manifest.spec.gui.as_ref().map(|gui| LockedGui {
                        program: gui.program.clone(),
                        args: gui.args.clone(),
                    }),
                    remote: loaded
                        .manifest
                        .spec
                        .runtime
                        .remote
                        .as_ref()
                        .map(locked_remote),
                },
            );
            platform.get_or_insert_with(|| {
                format!(
                    "{}/{}",
                    loaded.manifest.spec.platform.os, loaded.manifest.spec.platform.architecture
                )
            });
        }
        Ok(Lockfile {
            version: LOCK_VERSION,
            applications,
            runtime: LockedRuntime {
                platform: platform.unwrap_or_else(|| "linux/amd64".to_owned()),
                runtime_api: RUNTIME_API.to_owned(),
            },
        })
    }

    /// Write `spec.image.digest` into every local-container manifest whose
    /// image is not pinned yet, resolving each repository through `resolve`
    /// (`repository -> sha256:<64 hex>`). Returns which applications were
    /// pinned and which stayed unpinned, with the reason.
    ///
    /// A failing resolver is reported per application instead of aborting:
    /// locking must keep working offline and without a container CLI. The
    /// manifests change on disk, so callers reload the environment to see
    /// the new digests.
    pub fn pin_missing_images<F>(&self, resolve: F) -> Result<PinReport, EnvError>
    where
        F: Fn(&str) -> Result<String, String>,
    {
        let mut report = PinReport::default();
        let mut updates: Vec<(PathBuf, String)> = Vec::new();
        for (name, loaded) in &self.applications {
            if self.placement_for(name, loaded)? != RuntimePlacement::LocalContainer {
                continue;
            }
            let Some(image) = loaded.manifest.spec.image.as_ref() else {
                continue;
            };
            if image.repository.contains('@') || image.digest.is_some() {
                continue;
            }
            let digest = match resolve(&image.repository) {
                Ok(digest) => digest,
                Err(reason) => {
                    report.failed.push((name.clone(), reason));
                    continue;
                }
            };
            if !validate_digest(&digest) {
                report.failed.push((
                    name.clone(),
                    format!("resolver returned an invalid digest {digest:?}"),
                ));
                continue;
            }
            let text = fs::read_to_string(&loaded.path)?;
            match insert_image_digest(&text, &digest) {
                Ok(updated) => {
                    updates.push((loaded.path.clone(), updated));
                    report.pinned.push(name.clone());
                }
                Err(reason) => report.failed.push((name.clone(), reason)),
            }
        }

        // Read every original first so a write failure can be rolled back,
        // then confirm the workspace still loads; roll back on failure too.
        let mut previous = Vec::with_capacity(updates.len());
        for (path, _) in &updates {
            previous.push((path.clone(), fs::read_to_string(path)?));
        }
        for (path, updated) in &updates {
            fs::write(path, updated)?;
        }
        if let Err(error) = Environment::load(&self.root) {
            for (path, text) in previous {
                let _ = fs::write(path, text);
            }
            return Err(error);
        }
        Ok(report)
    }

    pub fn read_lock(&self) -> Result<Lockfile, EnvError> {
        let path = self.lock_path();
        let text = fs::read_to_string(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                EnvError::NotFound(format!(
                    "{} is missing; run `velink lock` first",
                    path.display()
                ))
            } else {
                EnvError::Io(error)
            }
        })?;
        let lock: Lockfile = serde_yaml::from_str(&text)
            .map_err(|error| EnvError::Invalid(format!("could not parse lockfile: {error}")))?;
        if lock.version != LOCK_VERSION {
            return Err(EnvError::Invalid(format!(
                "unsupported lockfile version {}",
                lock.version
            )));
        }
        Ok(lock)
    }

    pub fn write_lock(&self, lock: &Lockfile) -> Result<PathBuf, EnvError> {
        let path = self.lock_path();
        if path.exists() {
            let history = self.root.join(".velink").join("locks");
            fs::create_dir_all(&history)?;
            let stamp = now_millis();
            let previous = history.join(format!("{stamp}.yaml"));
            fs::copy(&path, previous)?;
        }
        let text = serde_yaml::to_string(lock)
            .map_err(|error| EnvError::Invalid(format!("could not encode lockfile: {error}")))?;
        fs::write(&path, text)?;
        Ok(path)
    }

    /// Differences between the committed lockfile and the current manifests.
    pub fn verify(&self, lock: &Lockfile, verify_data: bool) -> Result<Vec<Difference>, EnvError> {
        let current = self.computed_lock()?;
        let mut differences = Vec::new();

        for (name, actual) in &current.applications {
            let Some(expected) = lock.applications.get(name) else {
                differences.push(Difference {
                    application: name.clone(),
                    field: "application",
                    expected: None,
                    actual: Some("present in workspace".to_owned()),
                    kind: DifferenceKind::MissingInLock,
                });
                continue;
            };
            compare(
                &mut differences,
                name,
                "manifestDigest",
                Some(&expected.manifest_digest),
                Some(&actual.manifest_digest),
            );
            compare(
                &mut differences,
                name,
                "imageDigest",
                expected.image_digest.as_deref(),
                actual.image_digest.as_deref(),
            );
            compare(
                &mut differences,
                name,
                "configDigest",
                expected.config_digest.as_deref(),
                actual.config_digest.as_deref(),
            );
            if verify_data {
                compare(
                    &mut differences,
                    name,
                    "dataDigest",
                    expected.data_digest.as_deref(),
                    actual.data_digest.as_deref(),
                );
            }
        }
        for name in lock.applications.keys() {
            if !current.applications.contains_key(name) {
                differences.push(Difference {
                    application: name.clone(),
                    field: "application",
                    expected: Some("present in workspace".to_owned()),
                    actual: None,
                    kind: DifferenceKind::MissingInWorkspace,
                });
            }
        }

        for (name, loaded) in &self.applications {
            if let Some(image) = &loaded.manifest.spec.image {
                match &image.digest {
                    Some(digest) if !validate_digest(digest) => differences.push(Difference {
                        application: name.clone(),
                        field: "imageDigest",
                        expected: Some("sha256:<64 hex>".to_owned()),
                        actual: Some(digest.clone()),
                        kind: DifferenceKind::InvalidDigest,
                    }),
                    Some(_) => {}
                    None => differences.push(Difference {
                        application: name.clone(),
                        field: "imageDigest",
                        expected: Some("sha256:<64 hex>".to_owned()),
                        actual: None,
                        kind: DifferenceKind::UnpinnedImage,
                    }),
                }
            }
            // Environment declarations (names and sources, never values).
            let current_env: Vec<LockedEnv> = loaded
                .manifest
                .spec
                .env
                .iter()
                .map(|var| LockedEnv {
                    name: var.name.clone(),
                    source: env_source(var),
                })
                .collect();
            if let Some(expected) = lock
                .applications
                .get(name)
                .map(|locked| locked.env.clone())
                .filter(|locked| !locked.is_empty() || !current_env.is_empty())
            {
                let render = |env: &[LockedEnv]| {
                    env.iter()
                        .map(|entry| format!("{}={}", entry.name, entry.source))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                if expected != current_env {
                    differences.push(Difference {
                        application: name.clone(),
                        field: "env",
                        expected: Some(render(&expected)),
                        actual: Some(render(&current_env)),
                        kind: DifferenceKind::Changed,
                    });
                }
            }
            // Inline values for secret-looking names fail verification.
            // Secrets must arrive via valueFrom at run time (EC-12).
            for var in &loaded.manifest.spec.env {
                if var.value.is_some() && crate::manifest::is_secret_name(&var.name) {
                    differences.push(Difference {
                        application: name.clone(),
                        field: "env",
                        expected: Some(format!("{}.valueFrom", var.name)),
                        actual: Some(format!("{}.value inline", var.name)),
                        kind: DifferenceKind::SecretValue,
                    });
                }
            }
            // Declared host GUI program. Like env sources this is a
            // declaration, not a value, so drift is a Changed diff.
            let current_gui = loaded.manifest.spec.gui.as_ref().map(|gui| LockedGui {
                program: gui.program.clone(),
                args: gui.args.clone(),
            });
            let expected_gui = lock
                .applications
                .get(name)
                .and_then(|locked| locked.gui.clone());
            if expected_gui != current_gui {
                let render = |gui: &Option<LockedGui>| match gui {
                    Some(gui) => format!("{} {}", gui.program, gui.args.join(" "))
                        .trim_end()
                        .to_owned(),
                    None => "<none>".to_owned(),
                };
                differences.push(Difference {
                    application: name.clone(),
                    field: "gui",
                    expected: Some(render(&expected_gui)),
                    actual: Some(render(&current_gui)),
                    kind: DifferenceKind::Changed,
                });
            }
            // Declared exkes placement. Also a declaration: a changed
            // endpoint/template is drift the operator must see.
            let current_remote = loaded
                .manifest
                .spec
                .runtime
                .remote
                .as_ref()
                .map(locked_remote);
            let expected_remote = lock
                .applications
                .get(name)
                .and_then(|locked| locked.remote.clone());
            if expected_remote != current_remote {
                let render = |remote: &Option<LockedRemote>| match remote {
                    Some(remote) => {
                        let workspace = remote
                            .workspace
                            .as_deref()
                            .map(|value| format!(" workspace={value}"))
                            .unwrap_or_default();
                        format!(
                            "{} template={}{workspace}",
                            remote.endpoint, remote.template
                        )
                    }
                    None => "<none>".to_owned(),
                };
                differences.push(Difference {
                    application: name.clone(),
                    field: "remote",
                    expected: Some(render(&expected_remote)),
                    actual: Some(render(&current_remote)),
                    kind: DifferenceKind::Changed,
                });
            }
        }

        differences.sort_by(|left, right| {
            (&left.application, left.field).cmp(&(&right.application, right.field))
        });
        Ok(differences)
    }

    /// Reproducibility Level 1–5 results for the current workspace.
    ///
    /// Levels are reported independently: a failure at Level 1 does not hide
    /// whether the Level 2 checks themselves pass. Level 4 (whole workspace)
    /// needs a rebuild on another compatible node, so it is always
    /// `UNVERIFIED` here unless a lower level is known to fail.
    pub fn reproducibility(
        &self,
        lock: &Lockfile,
        verify_data: bool,
    ) -> Result<Vec<ReproducibilityLevel>, EnvError> {
        let differences = self.verify(lock, verify_data)?;

        // Level 1: immutable application image and manifest identity.
        let mut level1 = Vec::new();
        for difference in &differences {
            let image_related = difference.field == "imageDigest";
            let manifest_related = difference.field == "manifestDigest"
                || matches!(
                    difference.kind,
                    DifferenceKind::MissingInLock | DifferenceKind::MissingInWorkspace
                );
            if image_related || manifest_related {
                level1.push(describe_difference(difference));
            }
        }
        for (name, loaded) in &self.applications {
            if self.placement_for(name, loaded)? == RuntimePlacement::LocalContainer
                && loaded.manifest.spec.image.is_none()
            {
                level1.push(format!("{name}: local-container requires an image"));
            }
        }

        // Level 2: configuration digest and container permissions/runtime.
        // Environment declarations and inline secrets are configuration:
        // a leaked or drifted secret fails this level (EC-12, RP-04).
        let mut level2: Vec<String> = differences
            .iter()
            .filter(|difference| {
                difference.field == "configDigest"
                    || difference.field == "env"
                    || matches!(difference.kind, DifferenceKind::SecretValue)
            })
            .map(describe_difference)
            .collect();
        for (name, loaded) in &self.applications {
            if self.placement_for(name, loaded)? != RuntimePlacement::LocalContainer {
                continue;
            }
            let spec = &loaded.manifest.spec;
            if !spec.runtime.read_only_root_filesystem {
                level2.push(format!(
                    "{name}: root filesystem is writable (set runtime.readOnlyRootFilesystem)"
                ));
            }
            // Containerized desktop apps publish their VNC port on loopback
            // and need outbound network, so their policy is `bridge`;
            // everything else stays `restricted`. `host` (LAN-reachable)
            // fails for both.
            let required_network = if spec.display.mode == "vnc" {
                "bridge"
            } else {
                "restricted"
            };
            if spec.permissions.network != required_network {
                level2.push(format!(
                    "{name}: network is not {required_network} ({})",
                    spec.permissions.network
                ));
            }
            for (field, value) in [
                ("host filesystem", spec.permissions.host_filesystem.as_str()),
                ("microphone", spec.permissions.microphone.as_str()),
                ("camera", spec.permissions.camera.as_str()),
            ] {
                if value != "deny" {
                    level2.push(format!("{name}: {field} access is not denied ({value})"));
                }
            }
        }

        // Level 3: persistent user data. Comparing data is opt-in because
        // ordinary application use changes it.
        let level3 = if verify_data {
            differences
                .iter()
                .filter(|difference| difference.field == "dataDigest")
                .map(describe_difference)
                .collect()
        } else {
            Vec::new()
        };

        let mut levels = vec![
            ReproducibilityLevel::new(1, "application/dependencies", level1, LevelState::Pass),
            ReproducibilityLevel::new(2, "config/permissions/runtime", level2, LevelState::Pass),
            if verify_data {
                ReproducibilityLevel::new(3, "user data", level3, LevelState::Pass)
            } else {
                ReproducibilityLevel {
                    level: 3,
                    name: "user data",
                    state: LevelState::Unverified,
                    details: vec!["data was not compared (pass --data)".to_owned()],
                }
            },
        ];

        // Level 4: the whole workspace. A local pass is necessary but not
        // sufficient; the requirement calls for a rebuild on another node.
        let lower_failed = levels.iter().any(|level| level.state == LevelState::Fail);
        let lower_unverified = levels
            .iter()
            .any(|level| level.state == LevelState::Unverified);
        let level4 = if lower_failed {
            ReproducibilityLevel {
                level: 4,
                name: "workspace",
                state: LevelState::Fail,
                details: vec!["lower levels have failures".to_owned()],
            }
        } else if lower_unverified {
            ReproducibilityLevel {
                level: 4,
                name: "workspace",
                state: LevelState::Unverified,
                details: vec!["lower levels are not fully checked".to_owned()],
            }
        } else {
            ReproducibilityLevel {
                level: 4,
                name: "workspace",
                state: LevelState::Unverified,
                details: vec![
                    "local checks pass; rebuild from the same lockfile on another compatible node to verify"
                        .to_owned(),
                ],
            }
        };
        levels.push(level4);
        levels.push(ReproducibilityLevel {
            level: 5,
            name: "process/memory",
            state: LevelState::Unsupported,
            details: vec!["process state migration is out of scope (Level 5)".to_owned()],
        });

        Ok(levels)
    }

    /// Planned mounts without touching the filesystem.
    pub fn plan(&self) -> Result<ApplyPlan, EnvError> {
        let mut applications = Vec::new();
        for (name, loaded) in &self.applications {
            let mut mounts = Vec::new();
            for storage in &loaded.manifest.spec.storage {
                let host = storage_host(&self.root, name, storage)?;
                mounts.push(MountPlan {
                    host,
                    container: storage.mount_path.clone(),
                });
            }
            let runtime = self.placement_for(name, loaded)?;
            applications.push(AppPlan {
                application: name.clone(),
                runtime,
                mounts,
            });
        }
        Ok(ApplyPlan {
            root: self.root.clone(),
            applications,
        })
    }

    /// Create the configuration, data and cache directories for every storage
    /// entry and return the planned mounts.
    pub fn apply(&self) -> Result<ApplyPlan, EnvError> {
        let plan = self.plan()?;
        for application in &plan.applications {
            if application.mounts.is_empty() {
                fs::create_dir_all(self.root.join("data").join(&application.application))?;
                fs::create_dir_all(
                    self.root
                        .join("configurations")
                        .join(&application.application),
                )?;
            }
            for mount in &application.mounts {
                fs::create_dir_all(&mount.host)?;
            }
        }
        Ok(plan)
    }

    pub fn resolve(&self, name: &str) -> Result<ResolvedApp, EnvError> {
        let loaded = self
            .applications
            .get(name)
            .ok_or_else(|| EnvError::NotFound(format!("unknown application {name}")))?;
        let runtime = self.placement_for(name, loaded)?;
        let spec = &loaded.manifest.spec;
        let image = spec.image.as_ref().and_then(|image| {
            if image.repository.contains('@') {
                Some(image.repository.clone())
            } else {
                image
                    .digest
                    .as_ref()
                    .map(|digest| format!("{}@{digest}", image.repository))
            }
        });
        let mounts = spec
            .storage
            .iter()
            .map(|storage| {
                Ok(MountPlan {
                    host: storage_host(&self.root, name, storage)?,
                    container: storage.mount_path.clone(),
                })
            })
            .collect::<Result<Vec<_>, EnvError>>()?;
        Ok(ResolvedApp {
            name: name.to_owned(),
            runtime,
            image,
            command: spec.command.clone(),
            browser: spec.browser.clone(),
            url: spec.url.clone().unwrap_or_else(|| "about:blank".to_owned()),
            gui: spec.gui.clone(),
            remote: spec.runtime.remote.clone(),
            display: spec.display.clone(),
            mounts,
            read_only_root: spec.runtime.read_only_root_filesystem,
            network: spec.permissions.network.clone(),
            clipboard: spec.permissions.clipboard.clone(),
            microphone: spec.permissions.microphone.clone(),
            camera: spec.permissions.camera.clone(),
            host_filesystem: spec.permissions.host_filesystem.clone(),
        })
    }

    /// Environment declarations as `(name, source)` without resolving
    /// values. Used by dry runs and status output; secrets never appear
    /// because sources (`literal`, `env:VAR`, `file:path`) carry no values.
    pub fn env_declarations(&self, name: &str) -> Result<Vec<(String, String)>, EnvError> {
        let loaded = self
            .applications
            .get(name)
            .ok_or_else(|| EnvError::NotFound(format!("unknown application {name}")))?;
        Ok(loaded
            .manifest
            .spec
            .env
            .iter()
            .map(|var| (var.name.clone(), env_source(var)))
            .collect())
    }

    /// Environment values for `velink run`, resolved on this machine.
    ///
    /// Inline `value`s are taken as-is. `valueFrom.env` reads a host
    /// environment variable and `valueFrom.file` reads a workspace-relative
    /// file. Values never come from the manifest text beyond literals, and
    /// never from the lockfile (EC-12).
    pub fn resolve_env(&self, name: &str) -> Result<Vec<(String, String)>, EnvError> {
        self.resolve_env_with(name, &|key| std::env::var(key).ok())
    }

    /// [`resolve_env`](Self::resolve_env) with an injected host lookup, so
    /// tests do not depend on (or mutate) process-global environment.
    pub fn resolve_env_with(
        &self,
        name: &str,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Vec<(String, String)>, EnvError> {
        let loaded = self
            .applications
            .get(name)
            .ok_or_else(|| EnvError::NotFound(format!("unknown application {name}")))?;
        let mut resolved = Vec::new();
        for var in &loaded.manifest.spec.env {
            if let Some(value) = &var.value {
                resolved.push((var.name.clone(), value.clone()));
            } else if let Some(from) = &var.value_from {
                if let Some(key) = &from.env {
                    match lookup(key) {
                        Some(value) => resolved.push((var.name.clone(), value)),
                        None => {
                            return Err(EnvError::Invalid(format!(
                                "{name}: env.{} needs host variable {key} \
                                 (export {key}=... before `velink run`)",
                                var.name
                            )));
                        }
                    }
                } else if let Some(secret) = &from.secret {
                    let store = crate::secrets::SecretStore::load(&self.root)?;
                    match store.get(secret) {
                        Some(value) => resolved.push((var.name.clone(), value.to_owned())),
                        None => {
                            return Err(EnvError::Invalid(format!(
                                "{name}: env.{} needs secret {secret:?} \
                                 (set it with `velink secret set {secret}`)",
                                var.name
                            )));
                        }
                    }
                } else if let Some(file) = &from.file {
                    let path =
                        crate::signature::resolve_key(&self.root, file).ok_or_else(|| {
                            EnvError::Invalid(format!(
                                "{name}: env.{} file {file:?} must be a file inside the workspace",
                                var.name
                            ))
                        })?;
                    let content = fs::read_to_string(&path)?;
                    resolved.push((
                        var.name.clone(),
                        content.trim_end_matches(['\r', '\n']).to_owned(),
                    ));
                }
            }
        }
        Ok(resolved)
    }

    /// Collect every declared image signature requirement.
    ///
    /// Only pinned images with at least one `signatures` entry qualify.
    /// Unpinned images are already reported by [`Environment::verify`];
    /// signature checking never runs on something the digest cannot name.
    pub fn signature_requirements(
        &self,
    ) -> Result<Vec<crate::signature::SignatureRequirement>, EnvError> {
        let mut requirements = Vec::new();
        for (name, loaded) in &self.applications {
            let Some(image) = &loaded.manifest.spec.image else {
                continue;
            };
            if image.signatures.is_empty() {
                continue;
            }
            let resolved = self.resolve(name)?;
            let Some(pinned) = resolved.image else {
                return Err(EnvError::Invalid(format!(
                    "{name}: signatures require a pinned image digest"
                )));
            };
            for signature in &image.signatures {
                let Some(key) = crate::signature::resolve_key(&self.root, &signature.key) else {
                    return Err(EnvError::Invalid(format!(
                        "{name}: signature key {:?} must be a file inside the workspace",
                        signature.key
                    )));
                };
                requirements.push(crate::signature::SignatureRequirement {
                    application: name.clone(),
                    image: pinned.clone(),
                    key,
                });
            }
        }
        Ok(requirements)
    }

    /// Run Cosign for every declared signature. The Cosign binary must exist;
    /// a missing binary is an error, never a silent pass.
    pub fn verify_signatures(
        &self,
        binary: &str,
    ) -> Result<Vec<crate::signature::SignatureOutcome>, EnvError> {
        if !crate::signature::cli_available_for(binary) {
            return Err(EnvError::NotFound(format!(
                "{binary} is not installed; set VELINK_COSIGN_BIN or install Cosign"
            )));
        }
        let mut outcomes = Vec::new();
        for requirement in self.signature_requirements()? {
            let detail =
                match crate::signature::verify_one(binary, &requirement.key, &requirement.image) {
                    Ok(()) => {
                        outcomes.push(crate::signature::SignatureOutcome {
                            application: requirement.application,
                            verified: true,
                            detail: String::new(),
                        });
                        continue;
                    }
                    Err(crate::signature::SignatureError::Unverified { detail, .. }) => detail,
                    Err(error) => return Err(EnvError::Invalid(error.to_string())),
                };
            outcomes.push(crate::signature::SignatureOutcome {
                application: requirement.application,
                verified: false,
                detail,
            });
        }
        Ok(outcomes)
    }

    pub fn create_snapshot(&self, name: &str) -> Result<SnapshotInfo, EnvError> {
        validate_snapshot_name(name)?;
        let path = self.root.join("snapshots").join(name);
        if path.exists() {
            return Err(EnvError::Invalid(format!("snapshot {name} already exists")));
        }
        fs::create_dir_all(&path)?;
        copy_if_present(&self.root.join("data"), &path.join("data"))?;
        copy_if_present(
            &self.root.join("configurations"),
            &path.join("configurations"),
        )?;
        let created = now_millis();
        let metadata = format!("version: 1\nname: {name}\ncreated: {created}\n");
        fs::write(path.join("snapshot.yaml"), metadata)?;
        Ok(SnapshotInfo {
            name: name.to_owned(),
            path,
            created,
        })
    }

    pub fn restore_snapshot(&self, name: &str) -> Result<SnapshotInfo, EnvError> {
        validate_snapshot_name(name)?;
        let path = self.root.join("snapshots").join(name);
        if !path.is_dir() {
            return Err(EnvError::NotFound(format!(
                "snapshot {name} does not exist"
            )));
        }
        replace_dir(&path.join("data"), &self.root.join("data"))?;
        replace_dir(
            &path.join("configurations"),
            &self.root.join("configurations"),
        )?;
        Ok(SnapshotInfo {
            name: name.to_owned(),
            path,
            created: now_millis(),
        })
    }

    pub fn list_snapshots(&self) -> Result<Vec<SnapshotInfo>, EnvError> {
        let directory = self.root.join("snapshots");
        if !directory.exists() {
            return Ok(Vec::new());
        }
        let mut snapshots = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let created = fs::read_to_string(entry.path().join("snapshot.yaml"))
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("created: "))
                        .and_then(|value| value.parse().ok())
                })
                .unwrap_or(0);
            snapshots.push(SnapshotInfo {
                name,
                path: entry.path(),
                created,
            });
        }
        snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.created));
        Ok(snapshots)
    }

    /// Restore a previous lockfile from `.velink/locks`.
    pub fn rollback_lock(&self, to: Option<&str>) -> Result<PathBuf, EnvError> {
        let history = self.root.join(".velink").join("locks");
        let mut entries: Vec<PathBuf> = fs::read_dir(&history)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    EnvError::NotFound("no lock history; run `velink lock` first".to_owned())
                } else {
                    EnvError::Io(error)
                }
            })?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .collect();
        entries.sort();
        let chosen = match to {
            Some(name) => entries
                .iter()
                .find(|path| {
                    path.file_stem()
                        .is_some_and(|stem| stem.to_string_lossy() == name)
                })
                .cloned()
                .ok_or_else(|| EnvError::NotFound(format!("no lock history entry {name}")))?,
            None => entries
                .pop()
                .ok_or_else(|| EnvError::NotFound("no lock history".to_owned()))?,
        };
        fs::copy(&chosen, self.lock_path())?;
        Ok(chosen)
    }
    /// Effective placement for one application.
    ///
    /// Hybrid workspaces mix `local-container` and `remote` applications:
    /// an explicit application placement always wins, `auto` falls back to
    /// the workspace default, and two `auto`s infer from the declaration
    /// (`browser`/`gui` run locally, `image` runs in a container).
    fn placement_for(
        &self,
        name: &str,
        loaded: &LoadedApplication,
    ) -> Result<RuntimePlacement, EnvError> {
        let spec = &loaded.manifest.spec;
        if spec.runtime.placement.as_str() != "auto" {
            return parse_placement(name, &spec.runtime.placement);
        }
        let workspace_placement = self.workspace.spec.runtime.placement.as_str();
        if workspace_placement != "auto" {
            return parse_placement(name, &self.workspace.spec.runtime.placement);
        }
        if spec.browser.is_some() || spec.gui.is_some() {
            return Ok(RuntimePlacement::LocalNative);
        }
        if spec.image.is_some() {
            return Ok(RuntimePlacement::LocalContainer);
        }
        Err(EnvError::Invalid(format!(
            "{name}: runtime placement is auto but neither browser, gui nor image is set"
        )))
    }
}

fn parse_placement(name: &str, placement: &str) -> Result<RuntimePlacement, EnvError> {
    match placement {
        "local-native" => Ok(RuntimePlacement::LocalNative),
        "local-container" => Ok(RuntimePlacement::LocalContainer),
        "remote" => Ok(RuntimePlacement::Remote),
        other => Err(EnvError::Invalid(format!(
            "{name}: unknown runtime placement {other}"
        ))),
    }
}

fn validate_placement(name: &str, placement: &str) -> Result<(), EnvError> {
    // The workspace may declare `auto` as its default; applications then
    // infer their placement from the workspace value or their declaration.
    if placement == "auto" {
        return Ok(());
    }
    parse_placement(name, placement).map(|_| ())
}

fn storage_host(
    root: &Path,
    application: &str,
    storage: &crate::manifest::StorageSpec,
) -> Result<PathBuf, EnvError> {
    let path = match storage.storage_type.as_str() {
        "persistent" => root.join("data").join(application).join(&storage.name),
        "versioned" => root
            .join("configurations")
            .join(application)
            .join(&storage.name),
        "ephemeral" => root
            .join(".velink")
            .join("cache")
            .join(application)
            .join(&storage.name),
        other => {
            return Err(EnvError::Invalid(format!(
                "{application}: unknown storage type {other}"
            )));
        }
    };
    Ok(path)
}

/// One-line description used by the reproducibility report.
fn describe_difference(difference: &Difference) -> String {
    match difference.kind {
        DifferenceKind::MissingInLock => {
            format!("{} is not in velink.lock", difference.application)
        }
        DifferenceKind::MissingInWorkspace => {
            format!("{} is not in workspace.yaml", difference.application)
        }
        DifferenceKind::UnpinnedImage => {
            format!("{}: image digest is not pinned", difference.application)
        }
        DifferenceKind::InvalidDigest => format!(
            "{}: invalid image digest {}",
            difference.application,
            difference.actual.as_deref().unwrap_or("<none>")
        ),
        DifferenceKind::Changed => format!(
            "{}.{} differs from velink.lock",
            difference.application, difference.field
        ),
        DifferenceKind::SecretValue => format!(
            "{}.{} carries a secret inline; use valueFrom.env or valueFrom.file",
            difference.application, difference.field
        ),
    }
}

/// Lockfile view of a declared exkes placement.
fn locked_remote(remote: &crate::manifest::RemoteSpec) -> LockedRemote {
    LockedRemote {
        endpoint: remote.endpoint.clone(),
        workspace: remote.workspace.clone(),
        template: remote.template.clone(),
        ttl_seconds: remote.ttl_seconds,
    }
}

/// Lockfile source label for an env declaration. Values never appear here.
fn env_source(var: &crate::manifest::EnvVar) -> String {
    if var.value.is_some() {
        return "literal".to_owned();
    }
    match var.value_from.as_ref() {
        Some(from) if from.env.is_some() => {
            format!("env:{}", from.env.as_deref().unwrap_or_default())
        }
        Some(from) if from.secret.is_some() => {
            format!("secret:{}", from.secret.as_deref().unwrap_or_default())
        }
        Some(from) => format!("file:{}", from.file.as_deref().unwrap_or_default()),
        None => "literal".to_owned(),
    }
}

fn compare(
    differences: &mut Vec<Difference>,
    application: &str,
    field: &'static str,
    expected: Option<&str>,
    actual: Option<&str>,
) {
    if expected != actual {
        differences.push(Difference {
            application: application.to_owned(),
            field,
            expected: expected.map(str::to_owned),
            actual: actual.map(str::to_owned),
            kind: DifferenceKind::Changed,
        });
    }
}

fn validate_snapshot_name(name: &str) -> Result<(), EnvError> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(EnvError::Invalid(format!("invalid snapshot name {name:?}")));
    }
    Ok(())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn copy_if_present(source: &Path, target: &Path) -> io::Result<()> {
    if source.exists() {
        copy_dir(source, target)?;
    }
    Ok(())
}

fn copy_dir(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in WalkDir::new(source).follow_links(false) {
        let entry = entry.map_err(io::Error::other)?;
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(io::Error::other)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let destination = target.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&destination)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &destination)?;
        }
    }
    Ok(())
}

fn replace_dir(source: &Path, target: &Path) -> io::Result<()> {
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    if source.exists() {
        copy_dir(source, target)?;
    } else {
        fs::create_dir_all(target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sample(root: &Path) -> PathBuf {
        fs::create_dir_all(root.join("applications")).unwrap();
        fs::write(
            root.join("workspace.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: development
spec:
  applications:
    - ref: applications/browser.yaml
    - ref: applications/editor.yaml
"#,
        )
        .unwrap();
        fs::write(
            root.join("applications/browser.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: browser
spec:
  runtime:
    placement: local-native
  browser: firefox
  url: https://example.com
"#,
        )
        .unwrap();
        fs::write(
            root.join("applications/editor.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: editor
spec:
  image:
    repository: docker.io/library/alpine
    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  command: ["/bin/sh"]
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
    - name: config
      mountPath: /config
      type: versioned
    - name: cache
      mountPath: /cache
      type: ephemeral
"#,
        )
        .unwrap();
        root.join("workspace.yaml")
    }

    #[test]
    fn loads_and_locks_a_workspace() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(environment.application_names().count(), 2);
        let lock = environment.computed_lock().unwrap();
        assert_eq!(lock.version, LOCK_VERSION);
        assert_eq!(lock.applications.len(), 2);
        assert!(lock.applications["browser"].image_digest.is_none());
        assert_eq!(
            lock.applications["editor"].image_digest.as_deref(),
            Some("sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    #[test]
    fn pin_missing_images_updates_manifests_and_reports_failures() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_sample(root);
        // An unpinned desktop app next to the pinned sample.
        fs::write(
            root.join("applications/discord.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: discord
spec:
  image:
    repository: harbor.kigawa.net/library/velink-discord:latest
  display:
    mode: vnc
  url: vnc://127.0.0.1:5900
"#,
        )
        .unwrap();
        let workspace = root.join("workspace.yaml");
        let text = fs::read_to_string(&workspace).unwrap();
        fs::write(
            &workspace,
            text.replace(
                "    - ref: applications/editor.yaml\n",
                "    - ref: applications/editor.yaml\n    - ref: applications/discord.yaml\n",
            ),
        )
        .unwrap();

        let digest = format!("sha256:{}", "c".repeat(64));
        let environment = Environment::load(root).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        // A failing resolver must not abort: the lock can still proceed.
        let report = environment
            .pin_missing_images(|repository| {
                seen.borrow_mut().push(repository.to_owned());
                Err("no container CLI".to_owned())
            })
            .unwrap();
        assert_eq!(report.pinned, Vec::<String>::new());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "discord");
        assert!(report.failed[0].1.contains("no container CLI"));
        assert_eq!(
            seen.borrow().as_slice(),
            ["harbor.kigawa.net/library/velink-discord:latest"]
        );
        let lock = environment.computed_lock().unwrap();
        assert!(lock.applications["discord"].image_digest.is_none());

        // An invalid digest is reported, not written.
        let report = environment
            .pin_missing_images(|_| Ok("not-a-digest".to_owned()))
            .unwrap();
        assert!(report.failed[0].1.contains("invalid digest"));

        // The real thing: the manifest gains the digest and the lock
        // records it.
        let report = environment
            .pin_missing_images(|_| Ok(digest.clone()))
            .unwrap();
        assert_eq!(report.pinned, vec!["discord".to_owned()]);
        assert!(report.failed.is_empty());
        let text = fs::read_to_string(root.join("applications/discord.yaml")).unwrap();
        assert!(text.contains(&format!("digest: {digest}")));
        let environment = Environment::load(root).unwrap();
        let lock = environment.computed_lock().unwrap();
        assert_eq!(lock.applications["discord"].image_digest.as_deref(), Some(digest.as_str()));
    }

    #[test]
    fn apply_creates_storage_directories_and_mounts() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let plan = environment.apply().unwrap();
        let editor = plan
            .applications
            .iter()
            .find(|app| app.application == "editor")
            .unwrap();
        assert_eq!(editor.mounts.len(), 3);
        for mount in &editor.mounts {
            assert!(mount.host.is_dir(), "{}", mount.host.display());
        }
        assert!(
            editor
                .mounts
                .iter()
                .any(|mount| mount.container == "/cache")
        );
    }

    #[test]
    fn verify_reports_changed_files_and_unpinned_images() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();
        assert!(environment.verify(&lock, false).unwrap().is_empty());

        let browser = directory.path().join("applications/browser.yaml");
        let text = fs::read_to_string(&browser).unwrap();
        fs::write(
            &browser,
            text.replace("https://example.com", "https://changed.example"),
        )
        .unwrap();
        let differences = environment.verify(&lock, false).unwrap();
        assert!(differences.iter().any(|difference| {
            difference.application == "browser"
                && difference.field == "manifestDigest"
                && difference.kind == DifferenceKind::Changed
        }));
    }

    #[test]
    fn snapshots_round_trip_data() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        fs::create_dir_all(directory.path().join("data/editor")).unwrap();
        fs::write(directory.path().join("data/editor/note.txt"), "before").unwrap();
        environment.create_snapshot("first").unwrap();
        fs::write(directory.path().join("data/editor/note.txt"), "after").unwrap();
        environment.restore_snapshot("first").unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join("data/editor/note.txt")).unwrap(),
            "before"
        );
        assert_eq!(environment.list_snapshots().unwrap().len(), 1);
    }

    #[test]
    fn reproducibility_reports_each_level_independently() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();

        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels.len(), 5);
        // The sample editor does not set a read-only root filesystem.
        assert_eq!(levels[0].state, LevelState::Pass);
        assert_eq!(levels[1].state, LevelState::Fail);
        assert!(
            levels[1]
                .details
                .iter()
                .any(|detail| detail.contains("root filesystem is writable")),
            "{:?}",
            levels[1].details
        );
        assert_eq!(levels[2].state, LevelState::Unverified);
        assert_eq!(levels[3].state, LevelState::Fail);
        assert_eq!(levels[4].state, LevelState::Unsupported);
    }

    #[test]
    fn reproducibility_level2_passes_with_a_hardened_container() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "  command: [\"/bin/sh\"]",
                "  runtime:\n    placement: local-container\n    readOnlyRootFilesystem: true\n  command: [\"/bin/sh\"]",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Pass, "{:?}", levels[1]);
    }

    #[test]
    fn level2_requires_bridge_for_desktop_apps_and_restricted_for_the_rest() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        // Hardened desktop app (VNC): `bridge` is the required policy.
        fs::write(
            &editor,
            text.replace(
                "  command: [\"/bin/sh\"]",
                "  runtime:\n    placement: local-container\n    readOnlyRootFilesystem: true\n  display:\n    mode: vnc\n  permissions:\n    network: bridge\n  command: [\"/bin/sh\"]",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Pass, "{:?}", levels[1]);

        // The same desktop app on `host` fails: VNC must stay loopback-only.
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(&editor, text.replace("network: bridge", "network: host")).unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Fail, "{:?}", levels[1]);
        assert!(
            levels[1]
                .details
                .iter()
                .any(|detail| detail.contains("network is not bridge")),
            "{:?}",
            levels[1].details
        );

        // Without a VNC display the policy goes back to `restricted`.
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace("network: host", "network: bridge")
                .replace("  display:\n    mode: vnc\n", ""),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Fail, "{:?}", levels[1]);
        assert!(
            levels[1]
                .details
                .iter()
                .any(|detail| detail.contains("network is not restricted")),
            "{:?}",
            levels[1].details
        );
    }

    #[test]
    fn example_discord_workspace_loads_pinned_and_hardened() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/discord");
        let environment = Environment::load(&root).unwrap();
        let resolved = environment.resolve("discord").unwrap();
        assert_eq!(resolved.display.mode, "vnc");
        assert_eq!(resolved.network, "bridge");
        let image = resolved.image.expect("example image must be pinned");
        assert!(
            image.contains("@sha256:"),
            "example must ship a pinned digest: {image}"
        );
        assert!(resolved.read_only_root);
        assert!(
            resolved
                .mounts
                .iter()
                .any(|mount| mount.container == "/home/velink")
        );
        // Locking the example must work without a container CLI.
        let lock = environment.computed_lock().unwrap();
        assert_eq!(
            lock.applications["discord"].image_digest.as_deref(),
            image.split_once('@').map(|(_, digest)| digest)
        );
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Pass, "{:?}", levels[1]);
    }

    #[test]
    fn reproducibility_level3_checks_data_only_when_requested() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        fs::create_dir_all(directory.path().join("data/editor")).unwrap();
        fs::write(directory.path().join("data/editor/note.txt"), "before").unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();

        let unchecked = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(unchecked[2].state, LevelState::Unverified);

        fs::write(directory.path().join("data/editor/note.txt"), "after").unwrap();
        let checked = environment.reproducibility(&lock, true).unwrap();
        assert_eq!(checked[2].state, LevelState::Fail);
        assert!(
            checked[2]
                .details
                .iter()
                .any(|detail| detail.contains("dataDigest")),
            "{:?}",
            checked[2].details
        );
    }

    #[test]
    fn reproducibility_level1_fails_for_an_unpinned_image() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let editor = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&editor).unwrap();
        fs::write(
            &editor,
            text.replace(
                "    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n",
                "",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[0].state, LevelState::Fail);
        assert!(
            levels[0]
                .details
                .iter()
                .any(|detail| detail.contains("not pinned")),
            "{:?}",
            levels[0].details
        );
    }

    #[test]
    fn unknown_application_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        assert!(matches!(
            environment.resolve("missing"),
            Err(EnvError::NotFound(_))
        ));
    }

    #[test]
    fn lock_history_can_be_rolled_back() {
        let directory = tempfile::tempdir().unwrap();
        write_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();
        let mut changed = lock.clone();
        changed.runtime.runtime_api = "2".to_owned();
        environment.write_lock(&changed).unwrap();
        environment.rollback_lock(None).unwrap();
        assert_eq!(
            environment.read_lock().unwrap().runtime.runtime_api,
            RUNTIME_API
        );
    }

    fn write_env_sample(root: &Path) {
        fs::create_dir_all(root.join("applications")).unwrap();
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::write(
            root.join("workspace.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: development
spec:
  applications:
    - ref: applications/app.yaml
"#,
        )
        .unwrap();
        fs::write(root.join("secrets/db.txt"), "s3cr3t\n").unwrap();
        fs::write(
            root.join("applications/app.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: app
spec:
  runtime:
    placement: local-container
  image:
    repository: docker.io/library/alpine
    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  command: ["/bin/sh"]
  env:
    - name: LOG_LEVEL
      value: debug
    - name: API_TOKEN
      valueFrom:
        env: TEST_VELINK_API_TOKEN
    - name: DB_PASSWORD
      valueFrom:
        file: secrets/db.txt
"#,
        )
        .unwrap();
    }

    #[test]
    fn secret_values_resolve_from_the_store() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let app = directory.path().join("applications/app.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace(
                "    - name: DB_PASSWORD\n      valueFrom:\n        file: secrets/db.txt\n",
                "    - name: DB_PASSWORD\n      valueFrom:\n        secret: DB_PASSWORD\n",
            ),
        )
        .unwrap();
        let mut store = crate::secrets::SecretStore::default();
        store
            .set(directory.path(), "DB_PASSWORD", "s3cr3t")
            .unwrap();

        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        assert_eq!(lock.applications["app"].env[2].source, "secret:DB_PASSWORD");
        // The lockfile records the name, never the value.
        environment.write_lock(&lock).unwrap();
        let written = fs::read_to_string(environment.lock_path()).unwrap();
        assert!(!written.contains("s3cr3t"), "{written}");
        assert!(environment.verify(&lock, false).unwrap().is_empty());

        let lookup = |key: &str| (key == "TEST_VELINK_API_TOKEN").then(|| "tok-123".to_owned());
        let resolved = environment.resolve_env_with("app", &lookup).unwrap();
        assert_eq!(
            resolved,
            [
                ("LOG_LEVEL".to_owned(), "debug".to_owned()),
                ("API_TOKEN".to_owned(), "tok-123".to_owned()),
                ("DB_PASSWORD".to_owned(), "s3cr3t".to_owned()),
            ]
        );
    }

    #[test]
    fn missing_secret_names_the_command_to_set_it() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let app = directory.path().join("applications/app.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace(
                "    - name: DB_PASSWORD\n      valueFrom:\n        file: secrets/db.txt\n",
                "    - name: DB_PASSWORD\n      valueFrom:\n        secret: DB_PASSWORD\n",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lookup = |key: &str| (key == "TEST_VELINK_API_TOKEN").then(|| "tok".to_owned());
        let error = environment.resolve_env_with("app", &lookup).unwrap_err();
        assert!(
            error.to_string().contains("velink secret set DB_PASSWORD"),
            "{error}"
        );
    }

    #[test]
    fn value_from_needs_exactly_one_source() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let app = directory.path().join("applications/app.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace(
                "    - name: DB_PASSWORD\n      valueFrom:\n        file: secrets/db.txt\n",
                "    - name: DB_PASSWORD\n      valueFrom:\n        file: secrets/db.txt\n        secret: DB_PASSWORD\n",
            ),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
    }

    #[test]
    fn env_declarations_lock_without_values() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        // Names and sources are locked; values never are.
        assert_eq!(
            lock.applications["app"]
                .env
                .iter()
                .map(|entry| (entry.name.as_str(), entry.source.as_str()))
                .collect::<Vec<_>>(),
            [
                ("LOG_LEVEL", "literal"),
                ("API_TOKEN", "env:TEST_VELINK_API_TOKEN"),
                ("DB_PASSWORD", "file:secrets/db.txt"),
            ]
        );
        environment.write_lock(&lock).unwrap();
        let text = fs::read_to_string(environment.lock_path()).unwrap();
        assert!(!text.contains("s3cr3t"), "{text}");
        // valueFrom declarations verify clean without any host setup.
        assert!(environment.verify(&lock, false).unwrap().is_empty());
        // Resolution reads the host and files at run time.
        let lookup = |key: &str| (key == "TEST_VELINK_API_TOKEN").then(|| "tok-123".to_owned());
        assert_eq!(
            environment.resolve_env_with("app", &lookup).unwrap(),
            [
                ("LOG_LEVEL".to_owned(), "debug".to_owned()),
                ("API_TOKEN".to_owned(), "tok-123".to_owned()),
                ("DB_PASSWORD".to_owned(), "s3cr3t".to_owned()),
            ]
        );
        // A missing host variable fails precisely instead of launching
        // without the secret.
        let empty = |_: &str| None;
        assert!(matches!(
            environment.resolve_env_with("app", &empty),
            Err(EnvError::Invalid(_))
        ));
    }

    #[test]
    fn verify_flags_inline_secrets() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let app = directory.path().join("applications/app.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace(
                "    - name: DB_PASSWORD\n      valueFrom:\n        file: secrets/db.txt\n",
                "    - name: DB_PASSWORD\n      value: hunter2\n",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        let differences = environment.verify(&lock, false).unwrap();
        assert!(
            differences
                .iter()
                .any(|difference| difference.kind == DifferenceKind::SecretValue),
            "{differences:?}"
        );
        // Inline secrets fail the configuration level.
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[1].state, LevelState::Fail);
    }

    #[test]
    fn env_drift_against_the_lock_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();

        let app = directory.path().join("applications/app.yaml");
        let text = fs::read_to_string(&app).unwrap();
        // Values are never locked, so changing one is not declaration
        // drift. Pointing at a different host variable is.
        fs::write(
            &app,
            text.replace(
                "env: TEST_VELINK_API_TOKEN",
                "env: TEST_VELINK_API_TOKEN_V2",
            ),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let differences = environment.verify(&lock, false).unwrap();
        assert!(
            differences.iter().any(|difference| {
                difference.kind == DifferenceKind::Changed
                    && difference.application == "app"
                    && difference.field == "env"
                    && difference
                        .actual
                        .as_deref()
                        .unwrap_or_default()
                        .contains("API_TOKEN=env:TEST_VELINK_API_TOKEN_V2")
            }),
            "{differences:?}"
        );
    }

    #[test]
    fn manifest_rejects_bad_env_declarations() {
        let directory = tempfile::tempdir().unwrap();
        write_env_sample(directory.path());
        let app = directory.path().join("applications/app.yaml");
        let valid = fs::read_to_string(&app).unwrap();

        // Both value and valueFrom.
        fs::write(
            &app,
            valid.replace(
                "    - name: LOG_LEVEL\n      value: debug\n",
                "    - name: LOG_LEVEL\n      value: debug\n      valueFrom:\n        env: X\n",
            ),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // Neither value nor valueFrom.
        fs::write(
            &app,
            valid.replace(
                "    - name: LOG_LEVEL\n      value: debug\n",
                "    - name: LOG_LEVEL\n",
            ),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // File escapes the workspace.
        fs::write(
            &app,
            valid.replace("file: secrets/db.txt", "file: ../outside.txt"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // Duplicate and invalid names.
        fs::write(
            &app,
            valid.replace("    - name: LOG_LEVEL\n", "    - name: API_TOKEN\n"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
        fs::write(
            &app,
            valid.replace("    - name: LOG_LEVEL\n", "    - name: 9LIVES\n"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
    }

    #[test]
    fn secret_name_matching_covers_common_markers() {
        assert!(crate::manifest::is_secret_name("DB_PASSWORD"));
        assert!(crate::manifest::is_secret_name("apiToken"));
        assert!(crate::manifest::is_secret_name("AWS_SECRET_ACCESS_KEY"));
        assert!(!crate::manifest::is_secret_name("LOG_LEVEL"));
        assert!(!crate::manifest::is_secret_name("PORT"));
    }

    fn write_gui_sample(root: &Path) {
        fs::create_dir_all(root.join("applications")).unwrap();
        fs::write(
            root.join("workspace.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: development
spec:
  applications:
    - ref: applications/term.yaml
"#,
        )
        .unwrap();
        fs::write(
            root.join("applications/term.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: term
spec:
  runtime:
    placement: local-native
  gui:
    program: weston-terminal
    args: ["--font-size=12"]
  env:
    - name: LOG_LEVEL
      value: debug
"#,
        )
        .unwrap();
    }

    #[test]
    fn gui_declarations_lock_verify_and_resolve() {
        let directory = tempfile::tempdir().unwrap();
        write_gui_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let resolved = environment.resolve("term").unwrap();
        let gui = resolved.gui.expect("gui declaration resolves");
        assert_eq!(gui.program, "weston-terminal");
        assert_eq!(gui.args, vec!["--font-size=12".to_owned()]);

        let lock = environment.computed_lock().unwrap();
        let locked = &lock.applications["term"];
        assert_eq!(locked.env.len(), 1);
        let gui = locked.gui.as_ref().expect("gui declaration locks");
        assert_eq!(gui.program, "weston-terminal");
        assert!(environment.verify(&lock, false).unwrap().is_empty());

        // Changing the program is declaration drift, reported as gui.
        let app = directory.path().join("applications/term.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(&app, text.replace("weston-terminal", "xterm")).unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let differences = environment.verify(&lock, false).unwrap();
        assert!(
            differences.iter().any(|difference| {
                difference.kind == DifferenceKind::Changed
                    && difference.application == "term"
                    && difference.field == "gui"
            }),
            "{differences:?}"
        );
    }

    #[test]
    fn manifest_rejects_bad_gui_declarations() {
        let directory = tempfile::tempdir().unwrap();
        write_gui_sample(directory.path());
        let app = directory.path().join("applications/term.yaml");
        let valid = fs::read_to_string(&app).unwrap();

        // Empty program.
        fs::write(
            &app,
            valid.replace("program: weston-terminal", "program: ''"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // Browser and gui are mutually exclusive.
        fs::write(
            &app,
            valid.replace(
                "  gui:\n    program: weston-terminal",
                "  browser: firefox\n  gui:\n    program: weston-terminal",
            ),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
    }

    fn write_hybrid_sample(root: &Path) {
        fs::create_dir_all(root.join("applications")).unwrap();
        fs::write(
            root.join("workspace.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: hybrid
spec:
  applications:
    - ref: applications/editor.yaml
    - ref: applications/remote-job.yaml
  runtime:
    placement: auto
"#,
        )
        .unwrap();
        fs::write(
            root.join("applications/editor.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: editor
spec:
  runtime:
    placement: local-container
    readOnlyRootFilesystem: true
  image:
    repository: docker.io/library/alpine
    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  command: ["/bin/sh"]
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
"#,
        )
        .unwrap();
        fs::write(
            root.join("applications/remote-job.yaml"),
            r#"
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: remote-job
spec:
  runtime:
    placement: remote
    remote:
      endpoint: https://exkes.test
      template: tpl
  image:
    repository: docker.io/library/alpine
    digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  command: ["/bin/sh"]
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
"#,
        )
        .unwrap();
    }

    #[test]
    fn hybrid_workspace_resolves_mixed_placements() {
        let directory = tempfile::tempdir().unwrap();
        write_hybrid_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(
            environment.resolve("editor").unwrap().runtime,
            RuntimePlacement::LocalContainer
        );
        assert_eq!(
            environment.resolve("remote-job").unwrap().runtime,
            RuntimePlacement::Remote
        );
        // Workspace-wide plans cover both sides of the mix.
        let plan = environment.plan().unwrap();
        assert_eq!(plan.applications.len(), 2);
        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();
        assert!(environment.verify(&lock, false).unwrap().is_empty());
        // Remote execution state is not a local hardening failure.
        let levels = environment.reproducibility(&lock, false).unwrap();
        assert_eq!(levels[0].state, LevelState::Pass);
        assert_eq!(levels[1].state, LevelState::Pass);
    }

    #[test]
    fn auto_placement_falls_back_to_the_workspace_default() {
        let directory = tempfile::tempdir().unwrap();
        write_hybrid_sample(directory.path());
        // The editor declares its own placement; flip it to auto and let
        // the workspace default (auto -> image inference) decide.
        let app = directory.path().join("applications/editor.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace("placement: local-container", "placement: auto"),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(
            environment.resolve("editor").unwrap().runtime,
            RuntimePlacement::LocalContainer
        );

        // A workspace default of remote applies to auto applications.
        let workspace = directory.path().join("workspace.yaml");
        let text = fs::read_to_string(&workspace).unwrap();
        fs::write(
            &workspace,
            text.replace("placement: auto", "placement: remote"),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(
            environment.resolve("editor").unwrap().runtime,
            RuntimePlacement::Remote
        );
        // Explicit application placements still win over the default.
        assert_eq!(
            environment.resolve("remote-job").unwrap().runtime,
            RuntimePlacement::Remote
        );

        // The same precedence holds the other way: a local-container
        // default does not pull an explicit remote application local.
        let text = fs::read_to_string(&workspace).unwrap();
        fs::write(
            &workspace,
            text.replace("placement: remote", "placement: local-container"),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(
            environment.resolve("editor").unwrap().runtime,
            RuntimePlacement::LocalContainer
        );
        assert_eq!(
            environment.resolve("remote-job").unwrap().runtime,
            RuntimePlacement::Remote
        );
    }

    #[test]
    fn auto_placement_infers_gui_as_local_native() {
        let directory = tempfile::tempdir().unwrap();
        write_gui_sample(directory.path());
        let app = directory.path().join("applications/term.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(
            &app,
            text.replace("placement: local-native", "placement: auto"),
        )
        .unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        assert_eq!(
            environment.resolve("term").unwrap().runtime,
            RuntimePlacement::LocalNative
        );
    }

    #[test]
    fn invalid_workspace_placement_is_rejected_at_load() {
        let directory = tempfile::tempdir().unwrap();
        write_hybrid_sample(directory.path());
        let workspace = directory.path().join("workspace.yaml");
        let text = fs::read_to_string(&workspace).unwrap();
        fs::write(
            &workspace,
            text.replace("placement: auto", "placement: moon"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
    }

    #[test]
    fn remote_placement_locks_and_detects_drift() {
        let directory = tempfile::tempdir().unwrap();
        write_hybrid_sample(directory.path());
        let environment = Environment::load(directory.path()).unwrap();
        let resolved = environment.resolve("remote-job").unwrap();
        let remote = resolved.remote.expect("remote declaration");
        assert_eq!(remote.endpoint, "https://exkes.test");
        assert_eq!(remote.template, "tpl");

        let lock = environment.computed_lock().unwrap();
        environment.write_lock(&lock).unwrap();
        let locked = lock.applications["remote-job"]
            .remote
            .as_ref()
            .expect("locked remote");
        assert_eq!(locked.endpoint, "https://exkes.test");
        assert_eq!(locked.template, "tpl");
        assert!(environment.verify(&lock, false).unwrap().is_empty());

        // Changing the template is declaration drift, not silent.
        let app = directory.path().join("applications/remote-job.yaml");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(&app, text.replace("template: tpl", "template: tpl-v2")).unwrap();
        let environment = Environment::load(directory.path()).unwrap();
        let differences = environment.verify(&lock, false).unwrap();
        assert!(
            differences.iter().any(|difference| {
                difference.application == "remote-job"
                    && difference.field == "remote"
                    && difference.kind == DifferenceKind::Changed
            }),
            "{differences:?}"
        );
    }

    #[test]
    fn invalid_remote_declarations_are_rejected_at_load() {
        let directory = tempfile::tempdir().unwrap();
        write_hybrid_sample(directory.path());
        let app = directory.path().join("applications/remote-job.yaml");
        let valid = fs::read_to_string(&app).unwrap();

        // Remote placement without any runtime.remote block.
        fs::write(
            &app,
            valid.replace(
                "    remote:\n      endpoint: https://exkes.test\n      template: tpl\n",
                "",
            ),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // A non-URL endpoint.
        fs::write(
            &app,
            valid.replace("endpoint: https://exkes.test", "endpoint: exkes.test"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());

        // A zero TTL would expire immediately.
        fs::write(
            &app,
            valid.replace("template: tpl", "template: tpl\n      ttlSeconds: 0"),
        )
        .unwrap();
        assert!(Environment::load(directory.path()).is_err());
    }
}
