//! Client first, never daemon first: a daemon build must not replace a
//! running daemon while the clients that link to it speak an older link
//! level than the build needs. `river-pilot daemon install` reads the
//! published desktop's level directly over HTTPS from GitHub Releases
//! (falling back to `GITHUB_TOKEN` or `gh` only when reading a private
//! repository) (`check`); Settings → Hosts, which installs the asking
//! desktop's own build, decides without contacting GitHub (`this_desktop`).

use anyhow::{Context, Result, bail};
use river_pilot_core::link::wire::LINK_LEVEL;
use river_pilot_installer::AccessError;
use serde::Deserialize;

/// The link level this binary speaks as a client and needs as a daemon.
pub const LOCAL_LEVEL: u32 = LINK_LEVEL;

/// Default release channel whose published desktop must keep up, derived from
/// the active distribution flavor (`river-pilot/main` for OSS).
pub fn default_channel() -> String {
    river_pilot_installer::flavor::current().main_pointer_tag()
}

/// Refuses unless the desktop published on `channel` speaks this build's
/// `LINK_LEVEL`. `force` passes anyway, loudly.
pub fn ensure(channel: &str, force: bool) -> Result<()> {
    check(LINK_LEVEL, published_level(channel), channel, force)
}

/// The decision, apart from GitHub: `published` is the level the channel's
/// manifest records, or why it could not be read.
pub fn check(required: u32, published: Result<u32>, channel: &str, force: bool) -> Result<()> {
    let refusal = match published {
        Ok(level) if level >= required => return Ok(()),
        Ok(level) => format!(
            "this river-pilot-daemon needs a desktop at link level {required}, and the desktop published on {channel} speaks level {level}; publish/update the client first. Pass --force-protocol to replace it anyway"
        ),
        Err(error) => {
            let unread = format!(
                "could not read the link level of the desktop published on {channel}, which this river-pilot-daemon needs to be at least {required}"
            );
            let anyway = format!(
                "or, if every machine that links to this host already runs River Pilot at link level {required} or newer, pass --force-protocol"
            );
            match error.downcast_ref::<AccessError>() {
                Some(AccessError::RateLimited) => format!(
                    "{unread}: GitHub API rate limit exceeded. Wait and retry (or set GITHUB_TOKEN), {anyway}"
                ),
                Some(AccessError::UnauthorizedOrNotFound {
                    status, repository, ..
                }) => format!(
                    "{unread}: GitHub returned HTTP {status} for {repository}. If the repository is private, set GITHUB_TOKEN or run `gh auth login`, {anyway}"
                ),
                None => format!("{unread} ({error:#}), {anyway}"),
            }
        }
    };
    if force {
        tracing::warn!(%refusal, "--force-protocol: replacing the daemon anyway");
        eprintln!("WARNING --force-protocol: {refusal}");
        return Ok(());
    }
    bail!("{refusal}.")
}

/// Settings → Hosts' decision (`install::Guard::ThisDesktop`), without
/// contacting GitHub: a build at link level `required`, which the desktop
/// installing it speaks, may replace `host`'s daemon (at level `current`,
/// `None` when it has none) when nobody who links to the host today is cut
/// off. That holds on a host with no daemon, where the build raises its level
/// by nothing, and for a `published` desktop, whose level the published
/// desktops speak.
pub fn this_desktop(
    host: &str,
    required: u32,
    current: Option<u32>,
    published: bool,
) -> Result<()> {
    match current {
        Some(current) if required > current && !published => bail!(
            "this development build of River Pilot raises {host}'s link level from {current} to {required}, and machines running the published River Pilot would be cut off. Install it from a terminal with `river-pilot daemon install {host}`, which checks the published app"
        ),
        _ => Ok(()),
    }
}

/// The `link_level` a release manifest records.
pub fn manifest_level(manifest: &[u8]) -> Result<u32> {
    #[derive(Deserialize)]
    struct Manifest {
        build_id: String,
        link_level: Option<u32>,
    }
    let manifest: Manifest =
        serde_json::from_slice(manifest).context("parsing the release manifest")?;
    manifest.link_level.with_context(|| {
        format!(
            "the manifest for {} records no link_level; it predates the guard",
            manifest.build_id
        )
    })
}

/// The link level of the desktop published on `channel`.
pub fn published_level(channel: &str) -> Result<u32> {
    let manifest = river_pilot_installer::published_manifest(channel)?;
    manifest_level(&manifest)
}
