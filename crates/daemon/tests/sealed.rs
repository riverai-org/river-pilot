#![cfg(unix)]
//! `common::seal`, the first thing a daemon test does to its own process: a
//! profile or data directory the shell running the tests names (`RIVER_PILOT_HOME`
//! outranks every directory a test sets) never reaches the daemon it starts.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

mod common;

use anyhow::Result;
use river_pilot_daemon::Dirs;

#[test]
fn a_profile_the_shell_names_never_reaches_a_sealed_test() -> Result<()> {
    let home = tempfile::tempdir()?;
    let profile = tempfile::tempdir()?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet.
    unsafe {
        // What the shell running the tests may hold.
        std::env::set_var("RIVER_PILOT_HOME", profile.path());
        std::env::set_var("RIVER_PILOT_DATA_DIR", profile.path().join("data"));
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", home.path().join("config"));
        std::env::set_var("XDG_DATA_HOME", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    // A profile set again after the seal is refused by the guard.
    // SAFETY: as above.
    unsafe { std::env::set_var("RIVER_PILOT_HOME", profile.path()) };
    let leaked = Dirs::from_env()?;
    assert!(
        leaked.root.starts_with(profile.path()),
        "the profile outranks the test's own directories: {}",
        leaked.root.display()
    );
    let refused = std::panic::catch_unwind(|| common::assert_isolated(&dirs, home.path()));
    assert!(refused.is_err(), "the guard let a daemon onto the profile");
    // SAFETY: as above.
    unsafe { std::env::remove_var("RIVER_PILOT_HOME") };
    assert!(
        fs_err::read_dir(profile.path())?.next().is_none(),
        "something was written to the profile"
    );
    Ok(())
}
