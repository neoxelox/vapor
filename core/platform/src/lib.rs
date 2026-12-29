//! Platform abstractions for the Vapor runtime.
//!
//! Each module under this crate owns one trait that the engine
//! (`core/daemon`, `core/lifecycle`, `core/cli`) consumes instead of
//! reaching for OS APIs directly. Per-OS native implementations live in
//! sibling modules (e.g., `fs_watch::macos`); cross-OS in-memory fakes
//! live alongside (`fs_watch::fake`).
//!
//! Selection is compile-time via `#[cfg(target_os = "...")]` so there is
//! zero runtime dispatch cost. Per the design rules in
//! `docs/architecture/platform-abstractions.md`, every trait must:
//!
//! 1. Have an in-memory fake usable on any host.
//! 2. Have a native implementation on every shipping OS (macOS today).
//! 3. Stay byte-for-byte semantically identical across native impls
//!    (parity tests guarantee this once they land).
//!
//! Every trait below has a macOS and a Linux native implementation;
//! the Windows ones are honest stubs (`Unsupported`, neutral defaults)
//! until that platform becomes a shipping surface.
// Allow tightly-scoped `unsafe` for OS FFI calls (e.g. `libc::getuid()`).
// Each `unsafe` block must explain why it is sound. Engine code in
// `core/daemon`, `core/shared`, etc. continues to `forbid(unsafe_code)`.
#![deny(unsafe_code)]

pub mod allocator;
pub mod app_install;
pub mod app_messages;
pub mod device;
pub mod fs_caps;
pub mod fs_ops;
pub mod fs_watch;
pub mod idle;
pub mod keep_awake;
pub mod metrics;
pub mod mounts;
pub mod open_files;
pub mod process;
pub mod proxy;
pub mod read_only_copy;
pub mod secrets;
pub mod service;
pub mod time;
pub mod trash;
pub mod volume_space;

pub use app_install::{AppInstall, AppInstallError, InMemoryAppInstall, NativeAppInstall};
pub use app_messages::{AppMessages, InMemoryAppMessages, NativeAppMessages, Topic};
pub use fs_caps::{
    CaseSensitivity, FilesystemCapabilities, InMemoryFilesystemCapabilities,
    NativeFilesystemCapabilities,
};
pub use fs_watch::{
    FsWatcher, FsWatcherError, InMemoryFsWatcher, NativeFsWatcher, WatchEvent, WatchEventKind,
};
pub use idle::{
    AlwaysIdleNotifier, IdleNotifier, ManualIdleNotifier, NativeIdleNotifier, SharedUserActivity,
    UserActivity, UserActivitySetting,
};
pub use keep_awake::{AwakeHold, InMemoryKeepAwake, KeepAwake, NativeKeepAwake};
pub use metrics::{
    InMemoryPlatformMetricsSampler, NativePlatformMetricsSampler, PlatformMetricsSampler,
    StaticPlatformMetricsSampler, ThrottleInputs,
};
pub use mounts::{InMemoryMountTable, MountTable, NameRule, NativeMountTable};
pub use open_files::{Hold, InMemoryOpenFiles, NativeOpenFiles, OpenFiles};
pub use process::{NativeProcessSupervisor, NoopProcessSupervisor, ProcessSupervisor};
pub use proxy::{
    FixedProxySettings, HttpsProxy, NativeProxySettings, ProxyScript, ProxySettings, ScriptAnswer,
    ScriptRoute, ScriptSource, SystemProxy,
};
pub use secrets::{
    CommandSecretStore, InMemorySecretStore, NativeSecretStore, ScopedSecretStore, SecretAccess,
    SecretStore, SecretStoreError, open_store, open_store_behind,
};
pub use service::{
    InMemoryServiceInstaller, NativeServiceInstaller, ServiceDescriptor, ServiceInstallError,
    ServiceInstaller, ServiceStatus,
};
#[cfg(target_os = "linux")]
pub use service::{enable_linger, linger_enabled};
pub use trash::{InMemoryTrashBin, NativeTrashBin, TrashBin};
pub use volume_space::{InMemoryVolumeSpace, NativeVolumeSpace, VolumeSpace, VolumeSpaceReading};
