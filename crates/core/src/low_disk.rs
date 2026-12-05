//! Watches free space on the filesystem holding the store. Under its low
//! mark the daemon logs a warning on every check and shows the user one
//! Needs-you card, withdrawn once space recovers. Under its floor, bulk
//! writes refuse themselves (`river_pilot_harness::disk::ensure_room`).

use std::time::Duration;

use anyhow::{Context, Result};
use river_pilot_harness::disk::{Level, Space, gib, mount_point};
use tracing::{info, warn};

use crate::app::Core;

/// How often the daemon reads the store's free space.
pub const EVERY: Duration = Duration::from_secs(60);

/// The Needs-you card's title, which also identifies it to withdraw.
pub const NOTICE: &str = "Disk almost full";

pub fn start(core: &Core) {
    let watcher = core.clone();
    core.runtime().spawn(async move {
        let mut level = Level::Plenty;
        loop {
            let root = watcher.state.root.clone();
            let space = tokio::task::spawn_blocking(move || Space::of(&root))
                .await
                .context("joining the free-space check")
                .and_then(|space| space);
            level = check(&watcher, space, level);
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// Acts on one reading of the store's free space, given the level of the
/// last reading, and returns the level to pass next time.
pub(crate) fn check(core: &Core, space: Result<Space>, was: Level) -> Level {
    let root = &core.state.root;
    let space = match space {
        Ok(space) => space,
        Err(error) => {
            warn!(error = format!("{error:#}"), mount = %mount_point(root).display(), "reading the store's free space");
            return was;
        }
    };
    let level = space.level();
    let mount = mount_point(root);
    if level != Level::Plenty {
        warn!(
            free_gib = space.free / (1 << 30),
            low_gib = space.low_bytes() / (1 << 30),
            floor_gib = space.floor_bytes() / (1 << 30),
            mount = %mount.display(),
            ?level,
            "the store's filesystem is low on space"
        );
    }
    if level == was {
        return level;
    }
    crate::errors::withdraw(core, NOTICE);
    let (free, mount) = (gib(space.free), mount.display());
    let floor = gib(space.floor_bytes());
    let saving = match level {
        Level::Plenty => {
            info!(%free, %mount, "the store's filesystem has space again");
            return level;
        }
        Level::Low => format!("free. Under {floor} River Pilot stops saving"),
        Level::Floor => {
            format!("free, under River Pilot's floor of {floor}. River Pilot no longer saves")
        }
    };
    crate::errors::needs_you(
        core,
        NOTICE,
        &format!(
            "{mount}, which holds River Pilot's threads, has {free} {saving} full tool output, command output, attachments and thread archives, and a full disk stops every thread on this host. Free space on {mount}."
        ),
    );
    level
}
