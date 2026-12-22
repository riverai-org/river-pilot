#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
mod agent;
mod bundle;
mod cdn_pointer;
mod cdn_publish;
mod cli;
mod daemon;
pub mod daemon_agent;
mod daemon_release;
mod decide;
#[cfg(test)]
mod fixture;
pub mod flavor;
mod install;
#[cfg(all(test, target_os = "macos"))]
mod install_tests;
pub mod ipc;
#[cfg(unix)]
mod launcher;
#[cfg(unix)]
mod linux_app;
pub mod notices;
mod order;
mod process;
mod release;
#[cfg(test)]
mod stage_tests;
mod stale;
mod state;
mod systemd;

#[cfg(not(target_os = "windows"))]
pub use bundle::executable_by_ps;
pub use bundle::{
    PACKAGE_MANAGER_KEY, build as bundle_build, build_timestamp as bundle_build_timestamp,
    bundle_of, info_string, package_manager,
};
pub use cli::{main, main_with};
pub use decide::{Decision, Facts, decide};
pub use flavor::{DaemonMirror, InstallerFlavor, MirrorRelease, RemoteDaemonFallback};
pub use install::{Event, cancel_go_back, recover, retire_replaced_here};
#[cfg(unix)]
pub use launcher::{foreign as foreign_launcher, path as launcher_path};
pub use release::{AccessError, REPOSITORY, published_manifest, repository, verify};
pub use river_pilot_process::tool_scope_sweep::{
    DROPIN_NAME as TOOL_SCOPE_SWEEP_DROPIN, PREVIOUS_SWEEPS as TOOL_SCOPE_PREVIOUS_SWEEPS,
    SWEEP as TOOL_SCOPE_SWEEP,
};
pub use state::{
    Behind, Build, BuildId, Channel, GoBack, Health, Paths, Pending, Staged, State, Target,
    Transaction, forget_launch, hidden_sibling_staging, is_in_bundle_or_staging, legacy_staging,
    mark_healthy, mark_healthy_if_current, read as read_state, record_launch, set_channel,
    staging_slots_for_app, touch_launch,
};
pub use systemd::{
    DaemonUnit, daemon_unit as systemd_daemon_unit, start_daemon as start_systemd_daemon,
};
