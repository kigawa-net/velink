//! Velink environment model: manifests, lockfile, digests, verification and
//! snapshots.
//!
//! The model is deliberately UI-independent. The CLI, the shell and a future
//! reconciliation engine all read the same types.

pub mod audit;
pub mod digest;
pub mod environment;
pub mod manifest;
pub mod pin;
pub mod register;
pub mod secrets;
pub mod signature;

pub use audit::log as audit_log;

pub use digest::{digest_dir, digest_file, empty_digest, sha256_hex, validate_digest};
pub use environment::{
    AppPlan, ApplyPlan, Difference, DifferenceKind, Environment, LevelState, LockedApplication,
    LockedEnv, LockedGui, LockedRemote, LockedRuntime, Lockfile, MountPlan, ReproducibilityLevel,
    ResolvedApp, RuntimePlacement, SnapshotInfo,
};
pub use manifest::{
    API_VERSION, ApplicationManifest, ApplicationSpec, DisplaySpec, EnvValueFrom, EnvVar, GuiSpec,
    ImageSignature, ImageSpec, LayoutSpec, LayoutTab, Metadata, PermissionsSpec, PlatformSpec,
    RecoverySpec, RemoteSpec, ResourcesSpec, RuntimeSpec, SessionSpec, StorageSpec, VolumeSpec,
    WorkspaceManifest, WorkspaceSpec, is_secret_name,
};
pub use register::{NewAppKind, NewApplication, register_application};
pub use pin::PinReport;
pub use secrets::{SecretError, SecretStore};
