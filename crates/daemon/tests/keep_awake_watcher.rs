#![cfg(unix)]
//! The config watcher outlives a reload inside the keep-awake linger: on
//! its own thread, with no Tokio runtime, the reload tells the daemon's
//! sleep assertion that no agent works, and a later edit of the settings
//! is still noticed and applied. On macOS that thread is the FSEvents
//! callback, where the release spawned on the caller's runtime aborted the
//! daemon; on a watcher thread where a panic unwinds, it would end the
//! watcher instead (`keep_awake`, which says how the test observes an
//! abort, and why on Linux it is a control).
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use anyhow::{Result, ensure};
use river_pilot_core::link::serve::DATA_WINDOW;

mod common;
mod keep_awake;

use keep_awake::{Daemon, Machine};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "the daemon of the test beside it, in a process of its own"]
async fn daemon() -> Result<()> {
    keep_awake::serve().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_config_watcher_applies_a_later_edit_after_a_reload_inside_the_linger() -> Result<()> {
    // SAFETY: `daemon` runs only in a process of its own, so this is the
    // only test in this process and nothing has read the environment yet.
    let machine = unsafe { Machine::new()? };
    let mut daemon = Daemon::start(&machine)?;
    let mut link = keep_awake::after_a_turn(&machine, &mut daemon).await?;

    machine.edit("defaultEffort = \"low\"\n")?;
    if let Err(error) = link.applied_idle("low").await {
        anyhow::bail!(
            "the reload did not apply whole ({error:#}): {}",
            daemon.report()
        );
    }
    machine.edit("defaultEffort = \"medium\"\n")?;
    if let Err(error) = link.applied_idle("medium").await {
        anyhow::bail!(
            "the later edit was never applied ({error:#}): {}",
            daemon.report()
        );
    }
    // Keep editing with distinct valid settings until an edit is applied
    // strictly after more than `DATA_WINDOW` bytes have already arrived on
    // the data connection. Without crediting data lines back, the daemon's
    // flow-control window closes permanently before that edit can arrive.
    let mut font_size = 12u32;
    loop {
        let crossed_before_edit = link.data.bytes_read() > DATA_WINDOW;
        ensure!(
            font_size <= 32,
            "data connection did not cross DATA_WINDOW ({DATA_WINDOW}) after edits through fontSize 32 ({} bytes)",
            link.data.bytes_read()
        );
        let expected = f64::from(font_size);
        machine.edit(&format!(
            "defaultEffort = \"medium\"\n[editor]\nfontSize = {expected:.1}\n"
        ))?;
        if let Err(error) = link
            .applied_idle_matching(|config| config["editor"]["fontSize"].as_f64() == Some(expected))
            .await
        {
            anyhow::bail!(
                "edit (fontSize {expected:.1}) past the data window was never applied ({error:#}): {}",
                daemon.report()
            );
        }
        if crossed_before_edit {
            break;
        }
        font_size += 1;
    }
    ensure!(daemon.running(), "{}", daemon.report());
    Ok(())
}
