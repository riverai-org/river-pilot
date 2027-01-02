use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use crate::{
    bundle::{self, Platform},
    decide::{Decision, Facts, Failure, decide},
    order::{self, Order},
    release, stale,
    state::{
        self, Behind, Build, BuildId, Channel, GoBack, Health, HealthLock, Locked, Paths, Pending,
        Staged, State, Target, Transaction, lock_start, note_start, now, read_health, write_atomic,
    },
};

const LOCK_WAIT: Duration = Duration::from_secs(120);

/// Progress of `stage`, one JSON object per stdout line.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Event {
    Checking,
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    Staging,
    Ready {
        build: Build,
        notes: Option<String>,
    },
    Current {
        build: Build,
    },
    /// The channel publishes `build`, older than the `installed` one: the
    /// check keeps the installed build (`State::behind`).
    Behind {
        build: Build,
        installed: Build,
    },
    Failed {
        error: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rate_limited: bool,
    },
}

#[derive(Debug)]
pub enum Outcome {
    /// Nothing to stage: the channel's build is installed, the same code,
    /// or older than the installed one.
    Current,
    Ready(Staged),
}

/// What `stage` may stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A check, heal's or the window's: stages the channel's build only
    /// when it is newer than the installed one, by the history of the
    /// commits they were built from (`order`). An older build is recorded
    /// as `State::behind` and left alone, so nothing ever goes back on
    /// its own.
    Update,
    /// The user confirmed going back to this build, which the channel
    /// publishes (`stage --back`, the update dialog's confirmation): when
    /// it is older than the installed one this records the confirmation
    /// (`State::go_back`), which is all that lets activation install an
    /// older build, and stages it for **Restart**.
    Back(BuildId),
    /// Stages the channel's build even when it is the installed one: an
    /// install by hand, or the repair of a damaged app. An older build is
    /// recorded as `behind` and staged no more than in `Update`.
    Reinstall,
}

/// Where `stage` learns what a channel publishes and fetches it: GitHub,
/// or a test's stand-in.
pub(crate) trait Source {
    fn pointer(&self, channel: Channel) -> Result<release::Pointer>;
    /// Reads the authoritative GitHub Releases channel pointer directly,
    /// bypassing the CDN, to cross-check `github_channel_build` on build changes.
    fn github_pointer(&self, channel: Channel) -> Result<release::Pointer> {
        self.pointer(channel)
    }
    /// GitHub's comparison status of commit `head` to commit `base`
    /// (`order::order`).
    fn compare(&self, base: &str, head: &str) -> Result<String>;
    /// The channel build's verified archive, reporting the download.
    fn fetch(
        &self,
        pointer: &release::Pointer,
        channel: Channel,
        downloads: &Path,
        report: &mut dyn FnMut(Event),
    ) -> Result<Fetched>;
}

/// A downloaded and verified build, as its manifest describes it.
pub(crate) struct Fetched {
    pub build: Build,
    pub build_timestamp: Option<u64>,
    pub notes: Option<String>,
    pub archive: Vec<u8>,
}

/// The channels' GitHub releases.
struct GitHub;

impl Source for GitHub {
    fn pointer(&self, channel: Channel) -> Result<release::Pointer> {
        release::pointer(channel)
    }

    fn github_pointer(&self, channel: Channel) -> Result<release::Pointer> {
        release::pointer_from_github(channel)
    }

    fn compare(&self, base: &str, head: &str) -> Result<String> {
        order::github(base, head)
    }

    fn fetch(
        &self,
        pointer: &release::Pointer,
        channel: Channel,
        downloads: &Path,
        report: &mut dyn FnMut(Event),
    ) -> Result<Fetched> {
        let manifest = release::manifest(pointer, channel, Target::App.platform())?;
        report(Event::Downloading {
            received: 0,
            total: None,
        });
        let archive = release::download(&manifest, downloads, &mut |received, total| {
            report(Event::Downloading { received, total });
        })?;
        Ok(Fetched {
            build: manifest.build,
            build_timestamp: manifest.build_timestamp,
            notes: manifest.notes,
            archive,
        })
    }
}

pub fn selected_channel(state: &State) -> Channel {
    state
        .channel
        .or_else(|| {
            installed_build(state, &state.app(), Channel::Release).map(|build| build.channel)
        })
        .unwrap_or_default()
}

/// The build at `app`, with its channel when the bundle or state records it.
pub fn installed_build(state: &State, app: &Path, fallback: Channel) -> Option<Build> {
    let id = bundle::installed(app)?;
    let channel = bundle::info_string(app, "RiverPilotVersion")
        .ok()
        .flatten()
        .and_then(|version| Build::from_version(&version).ok())
        .filter(|build| build.id == id)
        .map(|build| build.channel)
        .or_else(|| {
            state
                .installed
                .as_ref()
                .filter(|build| build.id == id)
                .map(|build| build.channel)
        })
        .unwrap_or(fallback);
    Some(Build { id, channel })
}

/// The installed build a staged one is judged against: what the bundle at
/// `app` records, or, when an app is there whose build cannot be read, the
/// build the state recorded installing there. `None` only when nothing is
/// at `app`. An app whose build is known neither way fails, so no build is
/// judged against a guess.
fn judged_installed(state: &State, app: &Path, channel: Channel) -> Result<Option<Build>> {
    if let Some(build) = installed_build(state, app, channel) {
        return Ok(Some(build));
    }
    if app.symlink_metadata().is_err() {
        return Ok(None);
    }
    state.installed.clone().map(Some).with_context(|| {
        format!(
            "The River Pilot at {} records no build, and none was recorded installing it, so River Pilot cannot tell whether an update is older; remove it and install River Pilot again",
            app.display()
        )
    })
}

/// Settles an activation in flight and returns what it decided, or `None`
/// when nothing is in flight.
pub fn settle(
    locked: &Locked,
    state: &mut State,
    paths: &Paths,
    platform: &dyn Platform,
) -> Result<Option<Decision>> {
    let app = state.app();
    // Another app now at the install path (put there by hand during an
    // update) is never rolled back over or swapped; the update waits, and
    // every caller refuses that path (`ensure_ours`).
    if let Some(other) = bundle::foreign(&app) {
        if state.transaction.is_some() {
            warn!(
                app = %app.display(),
                bundle = %other,
                "another app is at River Pilot's install path; the update in flight leaves it alone"
            );
            return Ok(Some(Decision::Wait));
        }
        return Ok(None);
    }
    if let Some(pm) = bundle::package_manager(&app) {
        if state.transaction.is_some() {
            warn!(
                app = %app.display(),
                package_manager = %pm,
                "River Pilot at this path is managed by the system package manager; the update in flight leaves it alone"
            );
            return Ok(Some(Decision::Wait));
        }
        return Ok(None);
    }
    // On non-Unix (Windows), reconcile any interrupted 3-rename swap using
    // only trusted `app`, `paths.staging(&app)`, and durable `state.transaction`
    // before inspecting the installed bundle or transaction decision.
    #[cfg(not(unix))]
    bundle::recover_interrupted_swap(
        &app,
        &paths.staging(&app),
        state.transaction.as_ref().map(|tx| &tx.from.id),
    )?;
    let Some(transaction) = state.transaction.clone() else {
        return Ok(None);
    };
    // Held to the end, through a rollback's swap and the saved state: a
    // launch marking itself healthy meanwhile waits, and then finds the
    // build it ran gone (`mark_healthy_if_current`).
    let _health = HealthLock::hold(paths)?;
    let health = read_health(paths)?;
    let running = health.as_ref().is_some_and(|health| {
        health.build == transaction.to.id && platform.alive(health.pid, &app)
    });
    let facts = Facts {
        target: bundle::installed(&app),
        health,
        running,
        migrating: migrating(paths, platform),
        now: now(),
    };
    let decision = decide(&transaction, &facts);
    match decision {
        Decision::Wait => return Ok(Some(decision)),
        Decision::Commit => {
            info!(build = %transaction.to, "River Pilot update committed");
            state.installed = Some(transaction.to.clone());
            state.staged = None;
            state.error = None;
        }
        Decision::Abandon => {
            info!(build = %transaction.to, "River Pilot update was never activated");
        }
        Decision::Missing => {
            error!(app = %app.display(), "River Pilot is missing from its install path");
            state.installed = None;
            state.error = Some(format!(
                "River Pilot was missing from {} during an update; reinstalling",
                app.display()
            ));
        }
        Decision::Rollback(failure) => {
            let pid = facts
                .health
                .as_ref()
                .filter(|_| running)
                .map(|health| health.pid);
            rollback(locked, state, platform, &transaction, failure, pid)?;
        }
    }
    state.transaction = None;
    locked.save(state)?;
    cleanup_stale_staging(paths, state, None);
    Ok(Some(decision))
}

/// Whether a daemon is copying the main app's older store right now: never
/// one a renamed copy waits for, whose store is its own.
fn migrating(paths: &Paths, platform: &dyn Platform) -> bool {
    !paths.is_instance() && platform.migrating(paths).is_some()
}

/// Settles an update of a renamed copy whose installer is gone (it was
/// stopped, or the Mac restarted meanwhile), as the copy starts as build
/// `own`: a build that loaded stays, and one that crashed at its last launch
/// is rolled back. A copy has no hourly heal to do this. Returns whether
/// `own` was rolled back and another build is in its place: this process
/// then runs over that build's files, and must give way to it.
pub fn recover(paths: &Paths, own: &BuildId) -> Result<bool> {
    recover_on(paths, &bundle::System, own)
}

pub(crate) fn recover_on(paths: &Paths, platform: &dyn Platform, own: &BuildId) -> Result<bool> {
    if !paths.state().is_file() {
        return Ok(false);
    }
    // Two starts take turns, so neither runs on with a build the other is
    // rolling back. An installer never takes this lock.
    let _turn = lock_start(paths)?;
    // Held: an installer supervises the update, and settles it itself.
    if let Some(locked) = Locked::acquire(paths, Duration::ZERO)? {
        let mut state = locked.load()?;
        if let Some(transaction) = state.transaction.clone() {
            match launch_of(paths, &transaction)? {
                Some(health) if health.healthy || !platform.alive(health.pid, &state.app()) => {
                    settle(&locked, &mut state, paths, platform)?;
                }
                // Its first start. Noted now, so that if it ends before it
                // records its launch, the next start still knows.
                None if transaction.to.id == *own => note_start(paths, own, std::process::id())?,
                _ => {}
            }
        }
    }
    let state = crate::state::read(paths)?;
    let installed = bundle::installed(&state.app());
    Ok(state.rejected.contains(own) && installed.is_some_and(|installed| installed != *own))
}

/// The last launch on record of the build `transaction` swapped in, since it
/// did.
fn launch_of(paths: &Paths, transaction: &Transaction) -> Result<Option<Health>> {
    Ok(read_health(paths)?.filter(|health| {
        health.build == transaction.to.id && health.launched_at >= transaction.swapped_at
    }))
}

/// Swaps the previous build back over a failed one and refuses to install
/// the failed build automatically again.
fn rollback(
    locked: &Locked,
    state: &mut State,
    platform: &dyn Platform,
    transaction: &Transaction,
    failure: Failure,
    running: Option<u32>,
) -> Result<()> {
    let paths = locked.paths();
    let app = state.app();
    if let Some(pid) = running.filter(|pid| platform.alive(*pid, &app)) {
        platform.kill(pid);
        let started = Instant::now();
        while platform.alive(pid, &app) && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    // Persist rejection of the failed build BEFORE attempting the rollback swap
    // so an interrupted non-Unix swap (for example a Rename 3 failure where `from`
    // is already back at `app`) never loses the rejection outcome on next `settle`.
    if !state.rejected.contains(&transaction.to.id) {
        state.rejected.push(transaction.to.id.clone());
        locked.save(state)?;
    }
    let staging = paths.find_staged(&app, &transaction.from.id);
    // Both sides of the swap must be this app's: a build ID alone does not
    // say whose bundle it is (`find_staged` checks `bundle::foreign`).
    let message = if let Some(staging) = staging
        && bundle::foreign(&app).is_none()
    {
        match platform.verify_signature(&staging) {
            Ok(()) => {
                if let Err(error) = bundle::swap(&staging, &app) {
                    // If `from` is already back at `app` (e.g. Rename 3 failed),
                    // record `installed = from` while leaving `transaction` active
                    // so the next `settle` recovers the backup into staging.
                    if bundle::installed(&app).as_ref() == Some(&transaction.from.id) {
                        state.installed = Some(transaction.from.clone());
                        state.staged = None;
                        state.error = Some(format!(
                            "River Pilot {} {}; restored {} (rollback cleanup pending recovery)",
                            transaction.to.id,
                            failure.describe(),
                            transaction.from.id
                        ));
                        let _ = locked.save(state);
                    }
                    return Err(error);
                }
                restart_daemon(paths, platform, &app);
                state.installed = Some(transaction.from.clone());
                format!(
                    "River Pilot {} {}; restored {}",
                    transaction.to.id,
                    failure.describe(),
                    transaction.from.id
                )
            }
            Err(error) => {
                error!(
                    error = format!("{error:#}"),
                    staging = %staging.display(),
                    build = %transaction.from.id,
                    "refusing to roll back to a staging bundle that failed signature verification"
                );
                format!(
                    "River Pilot {} {}, and {} at {} failed signature verification; the next published build installs automatically",
                    transaction.to.id,
                    failure.describe(),
                    transaction.from.id,
                    staging.display()
                )
            }
        }
    } else {
        format!(
            "River Pilot {} {}, and {} is no longer at {}; the next published build installs automatically",
            transaction.to.id,
            failure.describe(),
            transaction.from.id,
            paths.staging(&app).display()
        )
    };
    error!(%message, "River Pilot update rolled back");
    if !state.rejected.contains(&transaction.to.id) {
        state.rejected.push(transaction.to.id.clone());
    }
    state.transaction = None;
    state.staged = None;
    state.error = Some(message);
    Ok(())
}

/// Activates the staged build and proves its executable loads, rolling back
/// at once when it does not.
fn activate_checked(
    locked: &Locked,
    state: &mut State,
    platform: &dyn Platform,
    supervised: bool,
) -> Result<Option<Transaction>> {
    let Some(transaction) = activate(locked, state, platform, supervised)? else {
        return Ok(None);
    };
    if !bundle::installer(&state.app()).is_file() {
        warn!(build = %transaction.to, "this build predates health checks; keeping it unverified");
        state.transaction = None;
        state.installed = Some(transaction.to);
        state.staged = None;
        locked.save(state)?;
        cleanup_stale_staging(locked.paths(), state, None);
        return Ok(None);
    }
    if let Err(error) = platform.launch_check(&state.app()) {
        error!(error = format!("{error:#}"), build = %transaction.to, "the updated River Pilot does not load");
        rollback(
            locked,
            state,
            platform,
            &transaction,
            Failure::NeverLaunched,
            None,
        )?;
        locked.save(state)?;
        cleanup_stale_staging(locked.paths(), state, None);
        bail!("{}", state.error.clone().unwrap_or_default());
    }
    restart_daemon(locked.paths(), platform, &state.app());
    Ok(Some(transaction))
}

/// Undoes an activation of `to` that has no recorded launch: swaps the
/// previous build back over it and forgets the activation. Unlike
/// `rollback`, `to` is not held against (nothing recorded running it),
/// nothing is killed, and the daemon is neither restarted nor re-pointed
/// here; whatever build its agent last started keeps running until the
/// caller's own activation restarts it. Refuses unless `to` is at the app
/// path and `from` intact in a staging slot, so a revert can only
/// restore what the activation displaced.
fn revert(
    paths: &Paths,
    state: &mut State,
    platform: &dyn Platform,
    transaction: &Transaction,
    why: &str,
) -> Result<()> {
    let app = state.app();
    ensure_ours(&app)?;
    ensure!(
        bundle::installed(&app).as_ref() == Some(&transaction.to.id),
        "River Pilot {} is not at {}; nothing to revert",
        transaction.to.id,
        app.display()
    );
    let Some(staging) = paths.find_staged(&app, &transaction.from.id) else {
        ensure_ours(&paths.staging(&app))?;
        bail!(
            "River Pilot {} is no longer at {}; cannot revert to it",
            transaction.from.id,
            paths.staging(&app).display()
        );
    };
    ensure_ours(&staging)?;
    platform.verify_signature(&staging)?;
    bundle::swap(&staging, &app)?;
    state.installed = Some(transaction.from.clone());
    state.staged = None;
    info!(
        from = %transaction.to,
        to = %transaction.from,
        "River Pilot activation reverted: {why}; no launch of {} was recorded",
        transaction.to.id
    );
    Ok(())
}

/// Makes way for `newer` when the activation in flight was never used:
/// an unsupervised activation whose build has no recorded launch, no
/// window running from the app path, no copy of the older store under
/// way, and the previous build intact to return to. The activation is
/// reverted and forgotten, so the caller stages and activates `newer` from
/// the previous build, which stays the rollback target. Everything else —
/// a launched, supervised, running, copying, or unrecoverable activation,
/// or the same build again — is left for `settle` and the caller's own
/// "finishing another update" check. The checks run under the installer
/// lock right before the swap; the lock does not order app start-ups, so a
/// window starting in the same instant is outside what this can see.
pub(crate) fn supersede(
    locked: &Locked,
    state: &mut State,
    paths: &Paths,
    platform: &dyn Platform,
    newer: &BuildId,
) -> Result<bool> {
    let Some(transaction) = state.transaction.clone() else {
        return Ok(false);
    };
    if &transaction.to.id == newer || !superseding_candidate(paths, state, platform, &transaction)?
    {
        return Ok(false);
    }
    revert(
        paths,
        state,
        platform,
        &transaction,
        &format!("superseded by {newer}"),
    )?;
    state.transaction = None;
    locked.save(state)?;
    Ok(true)
}

/// Whether `transaction` is one `supersede` may undo: unsupervised, no
/// recorded launch of its build since the swap, no window running from the
/// app path, no copy of the older store under way, its build at the app
/// path, and the previous build intact in a staging slot.
fn superseding_candidate(
    paths: &Paths,
    state: &State,
    platform: &dyn Platform,
    transaction: &Transaction,
) -> Result<bool> {
    if transaction.supervised {
        return Ok(false);
    }
    let launched = read_health(paths)?.is_some_and(|health| {
        health.build == transaction.to.id && health.launched_at >= transaction.swapped_at
    });
    Ok(!launched
        && platform.running(&state.app())?.is_empty()
        && !migrating(paths, platform)
        && bundle::installed(&state.app()).as_ref() == Some(&transaction.to.id)
        && paths
            .find_staged(&state.app(), &transaction.from.id)
            .is_some())
}

/// Checks the channel and stages its build beside the app, ready to swap,
/// as `mode` allows.
pub fn stage(
    paths: &Paths,
    platform: &dyn Platform,
    channel: Option<Channel>,
    mode: Mode,
    report: &mut dyn FnMut(Event),
) -> Result<Outcome> {
    stage_from(paths, platform, &GitHub, channel, mode, report)
}

/// `stage`, from `source`. A check that succeeds ends a failure heal
/// recorded (`State::failed_check`).
pub(crate) fn stage_from(
    paths: &Paths,
    platform: &dyn Platform,
    source: &dyn Source,
    channel: Option<Channel>,
    mode: Mode,
    report: &mut dyn FnMut(Event),
) -> Result<Outcome> {
    let outcome = check_and_stage(paths, platform, source, channel, mode, report)?;
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    if state.failed_check.take().is_some() {
        locked.save(&state)?;
    }
    Ok(outcome)
}

fn installed_timestamp(app: &Path, expected: &BuildId) -> Option<u64> {
    (bundle::installed(app).as_ref() == Some(expected))
        .then(|| bundle::build_timestamp(app))
        .flatten()
}

fn in_flight_ref(
    paths: &Paths,
    app: &Path,
    transaction: Option<&Transaction>,
) -> Option<(BuildId, Option<u64>)> {
    let from = &transaction?.from.id;
    let ts = paths
        .find_staged(app, from)
        .and_then(|staged| bundle::build_timestamp(&staged));
    Some((from.clone(), ts))
}

fn check_and_stage(
    paths: &Paths,
    platform: &dyn Platform,
    source: &dyn Source,
    channel: Option<Channel>,
    mode: Mode,
    report: &mut dyn FnMut(Event),
) -> Result<Outcome> {
    let (channel, app, staged, installed, installed_ts, behind, go_back, in_flight) = {
        let locked = Locked::require(paths, LOCK_WAIT)?;
        let mut state = locked.load()?;
        settle(&locked, &mut state, paths, platform)?;
        if let Some(channel) = channel {
            select_channel(&mut state, channel);
            locked.save(&state)?;
        }
        let channel = selected_channel(&state);
        let app = state.app();
        ensure_ours(&app)?;
        let installed = judged_installed(&state, &app, channel)?;
        let installed_ts = installed
            .as_ref()
            .and_then(|build| installed_timestamp(&app, &build.id));
        let in_flight = in_flight_ref(paths, &app, state.transaction.as_ref());
        (
            channel,
            app,
            state.staged.clone(),
            installed,
            installed_ts,
            state.behind.clone(),
            state.go_back.clone(),
            in_flight,
        )
    };
    let basis = installed.as_ref().map(|installed| installed.id.clone());
    report(Event::Checking);
    let installed_for_check = if mode == Mode::Reinstall {
        None
    } else {
        installed.as_ref().map(|build| &build.id)
    };
    let pointer = crate::cdn_pointer::verify_against_github(
        source.pointer(channel)?,
        installed_for_check,
        || source.github_pointer(channel),
    )?;
    let published = Build {
        id: pointer.build.clone(),
        channel,
    };
    // A go-back is void once the channel publishes another build or
    // another build is installed, whatever the rest of the check finds.
    let mut seen = Seen {
        staged: staged.clone(),
        go_back: go_back.clone(),
    };
    let go_back = match go_back {
        Some(back) if back.build == published && Some(&back.from) == basis.as_ref() => Some(back),
        Some(back) => {
            revoke(paths, &app, channel, &back, &mut seen)?;
            None
        }
        None => None,
    };
    if let Mode::Back(build) = &mode {
        ensure!(
            *build == published.id,
            "The {} channel now publishes River Pilot {}, not {build}; check for updates again",
            channel.name(),
            published.id
        );
    }
    let order = match &installed {
        None => Order::Newer,
        Some(installed) if installed == &published => Order::Same,
        // Found older at an earlier check via /compare: GitHub is not asked again.
        // Only consult the cached verdict when timestamps/dates would otherwise
        // fall back to /compare; local ordering is free and immediately honors
        // a corrected pointer timestamp.
        Some(installed)
            if behind.as_ref().is_some_and(|behind| {
                behind.channel == published && &behind.installed == installed
            }) && !order::can_order_locally(
                order::BuildRef::new(&installed.id, installed_ts),
                order::BuildRef::new(&published.id, pointer.build_timestamp),
            ) =>
        {
            Order::Older
        }
        // A failed comparison fails the check: nothing is staged on a guess.
        Some(installed) => order::order(
            order::BuildRef::new(&installed.id, installed_ts),
            order::BuildRef::new(&published.id, pointer.build_timestamp),
            |base, head| source.compare(base, head),
        )?,
    };
    let confirmed = matches!(mode, Mode::Back(_)) || go_back.is_some();
    match order {
        Order::Same if mode != Mode::Reinstall => {
            info!(build = %published, "River Pilot is current");
            leave(
                paths,
                &app,
                channel,
                basis.as_ref(),
                &published,
                None,
                &seen,
            )?;
            report(Event::Current {
                build: published.clone(),
            });
            return Ok(Outcome::Current);
        }
        Order::Older if !confirmed => {
            let installed = installed.context("an older build has an installed one")?;
            info!(
                build = %published,
                installed = %installed,
                "the channel's River Pilot is older than the installed one; keeping it"
            );
            leave(
                paths,
                &app,
                channel,
                basis.as_ref(),
                &published,
                Some(Behind {
                    channel: published.clone(),
                    installed: installed.clone(),
                    checked: now(),
                }),
                &seen,
            )?;
            report(Event::Behind {
                build: published,
                installed,
            });
            return Ok(Outcome::Current);
        }
        Order::Older if matches!(mode, Mode::Back(_)) => {
            // The user's confirmation, the one record that lets activation
            // install an older build: exactly this build, on this channel,
            // over exactly the build installed now.
            let locked = Locked::require(paths, LOCK_WAIT)?;
            let mut state = locked.load()?;
            let from = basis
                .clone()
                .context("going back needs an installed build")?;
            ensure!(
                unchanged(&state, &app, channel, basis.as_ref()),
                "The installed River Pilot or its channel changed; check for updates again"
            );
            state.go_back = Some(GoBack {
                build: published.clone(),
                from,
            });
            locked.save(&state)?;
        }
        Order::Same | Order::Newer | Order::Older => {}
    }
    // What the staged build is checked against: the installed build it is
    // not older than, or nothing for a confirmed go-back (`Staged::over`).
    let over = if order == Order::Older {
        None
    } else {
        basis.clone()
    };
    if let Some(staged) = staged.filter(|staged| staged.build == published && staged.over == over)
        && let Some(cached_staging) = paths.find_staged(&app, &published.id)
        && pointer
            .build_timestamp
            .is_none_or(|ts| bundle::build_timestamp(&cached_staging) == Some(ts))
        && platform.verify_signature(&cached_staging).is_ok()
    {
        if let Err(error) = verify_updater(paths, platform, &cached_staging, &published.id) {
            let locked = Locked::require(paths, LOCK_WAIT)?;
            let mut state = locked.load()?;
            if state.transaction.is_none() {
                if fs_err::symlink_metadata(&cached_staging)
                    .is_ok_and(|meta| meta.file_type().is_dir())
                    && bundle::installed(&cached_staging).as_ref() == Some(&published.id)
                    && bundle::foreign(&cached_staging).is_none()
                {
                    let _ = fs_err::remove_dir_all(&cached_staging);
                }
                if state.staged.as_ref().is_some_and(|s| s.build == published) {
                    state.staged = None;
                    state.pending = None;
                }
                if state
                    .go_back
                    .as_ref()
                    .is_some_and(|back| back.build == published)
                {
                    state.go_back = None;
                }
                let _ = locked.save(&state);
            }
            return Err(error);
        }
        report(Event::Ready {
            build: staged.build.clone(),
            notes: staged.notes.clone(),
        });
        return Ok(Outcome::Ready(staged));
    }
    let rollback = rollback_judged(
        source,
        in_flight,
        basis.as_ref(),
        order::BuildRef::new(&published.id, pointer.build_timestamp),
        order,
    )?;
    let fetched = source.fetch(&pointer, channel, &paths.downloads(), report)?;
    report(Event::Staging);
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    settle(&locked, &mut state, paths, platform)?;
    // Before superseding or staging clears `staged`.
    let waiting = Pending::waiting(&state);
    ensure!(
        state.app() == app,
        "The River Pilot install path changed during the update"
    );
    ensure!(
        selected_channel(&state) == channel,
        "The update channel changed during the check; check for updates again"
    );
    // Nothing the check judged by changed while it downloaded.
    let now_installed = supersede_judged(
        &locked,
        &mut state,
        paths,
        platform,
        &fetched.build.id,
        basis.as_ref(),
        rollback.as_ref(),
    )?;
    ensure!(
        order != Order::Older
            || state.go_back.as_ref().is_some_and(|back| {
                back.build == published && Some(&back.from) == now_installed.as_ref()
            }),
        "Going back to River Pilot {published} was cancelled"
    );
    state.staged = None;
    locked.save(&state)?;
    let staging = paths.staging(&app);
    let staging_root = paths.staging_root();
    let private_root = staging
        .starts_with(&staging_root)
        .then_some(staging_root.as_path());
    bundle::extract(&fetched.archive, &staging, private_root)?;
    ensure!(
        bundle::build(&staging)? == fetched.build.id,
        "The River Pilot {} archive contains another build",
        fetched.build.id
    );
    let staged_ts = bundle::build_timestamp(&staging);
    if let Some(expected_ts) = fetched.build_timestamp.or(pointer.build_timestamp) {
        match staged_ts {
            Some(bundle_ts) if bundle_ts == expected_ts => {}
            Some(bundle_ts) => {
                let _ = fs_err::remove_dir_all(&staging);
                bail!(
                    "The River Pilot {} archive carries build timestamp {bundle_ts}, not {expected_ts}",
                    fetched.build.id
                );
            }
            None => {
                let _ = fs_err::remove_dir_all(&staging);
                bail!(
                    "The River Pilot {} archive carries no build timestamp, expected {expected_ts}",
                    fetched.build.id
                );
            }
        }
    }
    let now_installed_ts = now_installed
        .as_ref()
        .and_then(|id| installed_timestamp(&app, id));
    if order != Order::Older
        && let (Some(cur_ts), Some(bundle_ts)) = (now_installed_ts, staged_ts)
        && bundle_ts < cur_ts
    {
        let _ = fs_err::remove_dir_all(&staging);
        bail!(
            "The River Pilot {} archive is older than the installed build ({bundle_ts} < {cur_ts})",
            fetched.build.id
        );
    }
    ensure!(
        bundle::info_string(&staging, "CFBundleIdentifier")?.as_deref()
            == Some(bundle::bundle_id()),
        "The River Pilot {} archive has the wrong bundle identifier",
        fetched.build.id
    );
    platform.verify_signature(&staging)?;
    if let Err(error) = verify_updater(paths, platform, &staging, &fetched.build.id) {
        let _ = fs_err::remove_dir_all(&staging);
        if matches!(mode, Mode::Back(_))
            || state
                .go_back
                .as_ref()
                .is_some_and(|back| back.build == fetched.build)
        {
            state.go_back = None;
            let _ = locked.save(&state);
        }
        return Err(error);
    }
    let staged = Staged {
        build: fetched.build,
        notes: fetched.notes,
        directory: None,
        over: if order == Order::Older {
            None
        } else {
            now_installed
        },
    };
    state.pending = Pending::after_staging(
        state.pending.as_ref().filter(|_| waiting),
        bundle::installed(&app),
        now(),
    );
    if order != Order::Older {
        // A newer build staged ends the go-back.
        state.behind = None;
        state.go_back = None;
    }
    state.staged = Some(staged.clone());
    state.error = None;
    locked.save(&state)?;
    cleanup_stale_staging(paths, &state, Some(&staging));
    info!(build = %staged.build, back = order == Order::Older, "River Pilot update staged");
    report(Event::Ready {
        build: staged.build.clone(),
        notes: staged.notes.clone(),
    });
    Ok(Outcome::Ready(staged))
}

/// Records what a check that stages nothing found over the installed
/// build `basis`: `behind`, or nothing for a current channel. A staged
/// build or wait is forgotten, unless an update is in flight, or the user
/// confirmed going back to `published`, which the channel still
/// publishes; a go-back to anything else lapses. Records nothing when
/// the installed build changed since the check read it.
fn leave(
    paths: &Paths,
    app: &Path,
    channel: Channel,
    basis: Option<&BuildId>,
    published: &Build,
    behind: Option<Behind>,
    seen: &Seen,
) -> Result<()> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    if !unchanged(&state, app, channel, basis) {
        return Ok(());
    }
    let mut changed = state.behind != behind;
    // A stage or confirmation made since the check read the state is newer
    // than what it found, and stays.
    let fresh = state.staged == seen.staged && state.go_back == seen.go_back;
    let current = |back: &GoBack| &back.build == published && Some(&back.from) == basis;
    if fresh && state.go_back.as_ref().is_some_and(|back| !current(back)) {
        forget_go_back(&mut state);
        changed = true;
    }
    let confirmed = state.go_back.as_ref().is_some_and(current)
        && state
            .staged
            .as_ref()
            .is_some_and(|staged| &staged.build == published);
    if fresh
        && state.transaction.is_none()
        && !confirmed
        && (state.staged.is_some() || state.pending.is_some())
    {
        state.staged = None;
        state.pending = None;
        changed = true;
    }
    if changed {
        state.behind = behind;
        locked.save(&state)?;
    }
    cleanup_stale_staging(paths, &state, None);
    Ok(())
}

/// Selects `channel`, forgetting a go-back confirmed on another one. The
/// gate (`ensure_eligible`) refuses such a go-back anyway.
pub(crate) fn select_channel(state: &mut State, channel: Channel) {
    if selected_channel(state) != channel {
        forget_go_back(state);
    }
    state.channel = Some(channel);
}

/// Whether the app at `app`, its selected channel and its installed build
/// are still the ones a check read, so what it found still applies.
fn unchanged(state: &State, app: &Path, channel: Channel, basis: Option<&BuildId>) -> bool {
    state.app() == app
        && selected_channel(state) == channel
        && judged_installed(state, app, channel)
            .is_ok_and(|installed| installed.map(|installed| installed.id).as_ref() == basis)
}

/// What a check read of the staged build and the go-back, so it changes
/// neither once something else has (`leave`).
struct Seen {
    staged: Option<Staged>,
    go_back: Option<GoBack>,
}

/// Forgets the go-back `back`, which a check found void, if the state
/// still holds it for the channel the check read, and updates `seen` to
/// match. The gate refuses it anyway once it no longer matches the state;
/// this keeps a stale one from lingering.
fn revoke(
    paths: &Paths,
    app: &Path,
    channel: Channel,
    back: &GoBack,
    seen: &mut Seen,
) -> Result<()> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    if state.app() == app
        && selected_channel(&state) == channel
        && state.go_back.as_ref() == Some(back)
        && state.staged == seen.staged
    {
        info!(build = %back.build, "the go-back the user confirmed no longer applies");
        forget_go_back(&mut state);
        locked.save(&state)?;
        seen.staged = state.staged.clone();
        seen.go_back = None;
    }
    Ok(())
}

/// The build an update in flight would give way to (`supersede`), when the
/// check found the channel's build not older than it too; `None` leaves
/// the update in flight alone. A rollback is not a go-back: it restores
/// exactly the recorded previous build, and a build staged after it is
/// judged against that build, never assumed newer.
fn rollback_judged(
    source: &dyn Source,
    in_flight: Option<(BuildId, Option<u64>)>,
    basis: Option<&BuildId>,
    published: order::BuildRef<'_>,
    order: Order,
) -> Result<Option<BuildId>> {
    let Some((from, from_ts)) = in_flight else {
        return Ok(None);
    };
    if order == Order::Older || Some(&from) == basis {
        return Ok(None);
    }
    let behind_it = order::order(
        order::BuildRef::new(&from, from_ts),
        published,
        |base, head| source.compare(base, head),
    )? == Order::Older;
    Ok((!behind_it).then_some(from))
}

/// Gives way to the update in flight only when it is the one whose
/// previous build the check judged (`rollback_judged`), then returns the
/// installed build, which must be the one the check judged against
/// (`basis`), or that previous build once restored.
fn supersede_judged(
    locked: &Locked,
    state: &mut State,
    paths: &Paths,
    platform: &dyn Platform,
    newer: &BuildId,
    basis: Option<&BuildId>,
    rollback: Option<&BuildId>,
) -> Result<Option<BuildId>> {
    let reverted = match &state.transaction {
        Some(transaction) if Some(&transaction.from.id) == rollback => {
            supersede(locked, state, paths, platform, newer)?
        }
        _ => false,
    };
    ensure!(
        state.transaction.is_none(),
        "River Pilot is finishing another update; check again after it restarts"
    );
    let app = state.app();
    let installed =
        judged_installed(state, &app, selected_channel(state))?.map(|installed| installed.id);
    let expected = if reverted { rollback } else { basis };
    ensure!(
        installed.as_ref() == expected,
        "The installed River Pilot changed during the check; check for updates again"
    );
    Ok(installed)
}

/// Forgets the user's go-back (`State::go_back`) and the build it staged,
/// unless that build is being installed.
pub(crate) fn forget_go_back(state: &mut State) {
    let Some(back) = state.go_back.take() else {
        return;
    };
    if state.transaction.is_none()
        && state
            .staged
            .as_ref()
            .is_some_and(|staged| staged.build == back.build)
    {
        state.staged = None;
        state.pending = None;
    }
}

/// Cancels the go-back the user confirmed: the window's **Stay on** in the
/// update dialog.
pub fn cancel_go_back(paths: &Paths) -> Result<()> {
    let locked = Locked::require(paths, Duration::from_secs(2))
        .context("Wait for the current update operation before cancelling the go-back")?;
    let mut state = locked.load()?;
    forget_go_back(&mut state);
    locked.save(&state)?;
    info!("going back to an older River Pilot was cancelled");
    Ok(())
}

/// Refuses to install `staged` unless it is known not to be older than the
/// installed build: a check found it newer than, or the same code as,
/// exactly that build (`Staged::over`), or the user confirmed going back
/// to exactly it (`State::go_back`). Every path that installs a staged
/// build (heal, **Restart** through `apply`, `install`) passes here. An
/// installed bundle that cannot be read is replaced, as a repair.
fn ensure_eligible(state: &State, staged: &Staged) -> Result<()> {
    let Some(installed) = judged_installed(state, &state.app(), staged.build.channel)? else {
        return Ok(());
    };
    let installed = installed.id;
    // The confirmation counts only while all it was given for still holds:
    // this build, the channel selected now, and the build installed now.
    // However the state changed since, a confirmation that no longer
    // matches it installs nothing.
    let confirmed = state.go_back.as_ref().is_some_and(|back| {
        back.build == staged.build
            && back.build.channel == selected_channel(state)
            && back.from == installed
    });
    ensure!(
        staged.over.as_ref() == Some(&installed) || confirmed,
        "River Pilot {} was not found newer than the installed {installed}, and going back to it was not confirmed; check for updates again",
        staged.build.id
    );
    Ok(())
}

/// Swaps the staged build into place. Returns the transaction to settle, or
/// `None` when the staged bundle is the same build and needs no proof.
pub fn activate(
    locked: &Locked,
    state: &mut State,
    platform: &dyn Platform,
    supervised: bool,
) -> Result<Option<Transaction>> {
    ensure!(
        state.transaction.is_none(),
        "River Pilot is already finishing an update"
    );
    let staged = state
        .staged
        .clone()
        .context("No River Pilot update is staged; check for updates again")?;
    let paths = locked.paths();
    let app = state.app();
    ensure_ours(&app)?;
    let Some(staging) = paths.find_staged(&app, &staged.build.id) else {
        ensure_ours(&paths.staging(&app))?;
        bail!("The staged River Pilot update changed; check for updates again");
    };
    ensure_ours(&staging)?;
    ensure!(
        bundle::build(&staging)? == staged.build.id,
        "The staged River Pilot update changed; check for updates again"
    );
    ensure_eligible(state, &staged)?;
    platform.verify_signature(&staging)?;
    verify_updater(paths, platform, &staging, &staged.build.id)?;
    // A go-back is done once its build is in place; a rollback restores
    // the newer build.
    if state
        .go_back
        .as_ref()
        .is_some_and(|back| back.build == staged.build)
    {
        state.go_back = None;
    }
    let Some(from) = installed_build(state, &app, staged.build.channel) else {
        if app.symlink_metadata().is_ok() {
            bundle::swap(&staging, &app)?;
            warn!(build = %staged.build, "replaced an unreadable River Pilot bundle");
        } else {
            bundle::place(&staging, &app)?;
            if let Some(dir) = staging.parent() {
                let _ = fs_err::remove_dir(dir);
            }
        }
        info!(build = %staged.build, "River Pilot installed");
        state.installed = Some(staged.build);
        state.staged = None;
        locked.save(state)?;
        cleanup_stale_staging(paths, state, None);
        return Ok(None);
    };
    if from.id == staged.build.id {
        bundle::swap(&staging, &app)?;
        info!(build = %staged.build, "River Pilot reinstalled");
        state.installed = Some(staged.build);
        state.staged = None;
        locked.save(state)?;
        cleanup_stale_staging(paths, state, None);
        return Ok(None);
    }
    let transaction = Transaction {
        from,
        to: staged.build,
        supervised,
        swapped_at: now(),
    };
    state.transaction = Some(transaction.clone());
    locked.save(state)?;
    if let Err(error) = bundle::swap(&staging, &app) {
        // Clear the transaction ONLY if the swap left the original app intact
        // with no unresolved swap backup/journal. If rename 2 succeeded and
        // rename 3 failed (or restore failed), keep the transaction persisted
        // so the next `settle` recovers the swap and rollback slot cleanly.
        let app_intact = !bundle::has_pending_swap_recovery(&app)
            && bundle::installed(&app).as_ref() == Some(&transaction.from.id);
        if app_intact {
            state.transaction = None;
            // The old build opens again: its window says why it is not the new one.
            if cfg!(windows) {
                state.error = Some(format!(
                    "River Pilot {} was not installed: {error:#}",
                    transaction.to.id
                ));
            }
            locked.save(state)?;
        }
        return Err(error);
    }
    info!(from = %transaction.from, to = %transaction.to, "River Pilot update activated");
    Ok(Some(transaction))
}

/// Restarts into the staged build: waits for the app to quit, swaps, relaunches,
/// and keeps the new build only once it loads its update controls.
pub fn apply(
    paths: &Paths,
    platform: &dyn Platform,
    pid: u32,
    build: &BuildId,
    ready: &mut dyn FnMut(),
) -> Result<Decision> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    settle(&locked, &mut state, paths, platform)?;
    ensure_ours(&state.app())?;
    let staged = state
        .staged
        .clone()
        .context("No River Pilot update is staged; check for updates again")?;
    ensure!(
        &staged.build.id == build,
        "The staged update is {}, not {build}; review it before restarting",
        staged.build.id
    );
    let staging = paths
        .find_staged(&state.app(), build)
        .context("The staged River Pilot update changed; check for updates again")?;
    // Before the window quits for it.
    ensure_eligible(&state, &staged)?;
    platform.verify_signature(&staging)?;
    verify_updater(paths, platform, &staging, &staged.build.id)?;
    ready();
    let app = state.app();
    wait_for_exit(platform, pid, &app);
    // Again after the wait: another app may have been put at the install
    // path and opened while this one quit, and its window is not this
    // app's to stop.
    ensure_ours(&app)?;
    #[cfg(windows)]
    {
        // Gracefully stop the local daemon and supervisor running from `app` before
        // swapping the directory; otherwise Windows refuses renaming `app` with
        // ERROR_ACCESS_DENIED while any image inside it is executing.
        let exe = bundle::executable(&app);
        if exe.is_file() {
            #[expect(
                clippy::disallowed_methods,
                reason = "run to completion: stops the app's local daemon before swapping the Windows bundle"
            )]
            let mut stop_cmd = std::process::Command::new(&exe);
            stop_cmd
                .args(["daemon", "stop"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let _ = crate::process::output(stop_cmd, Duration::from_secs(25));
        }
    }
    for other in platform.running(&app)? {
        ensure_ours(&app)?;
        warn!(
            pid = other,
            "stopping another running River Pilot before restarting"
        );
        platform.kill(other);
        wait_for_exit(platform, other, &app);
    }
    let Some(_) = activate_checked(&locked, &mut state, platform, true)? else {
        launch_ours(platform, &app)?;
        return Ok(Decision::Commit);
    };
    // The swap is done; another app put at the path since (while the new
    // build's launch was checked, say) is still never launched.
    ensure_ours(&app)?;
    if let Err(error) = platform.launch(&app) {
        error!(
            error = format!("{error:#}"),
            "launching the updated River Pilot"
        );
    }
    loop {
        std::thread::sleep(Duration::from_millis(250));
        match settle(&locked, &mut state, paths, platform)? {
            Some(Decision::Wait) => {
                // Another app now at the install path (dragged over River Pilot
                // while the update waited for it to start): `settle` waits
                // on it for good, so the supervisor stops here and lets go
                // of the installer's lock, launching and swapping nothing.
                if let Some(other) = bundle::foreign(&app) {
                    bail!(
                        "{} is now another app ({other}); the update stops and leaves it",
                        app.display()
                    );
                }
            }
            Some(decision @ Decision::Rollback(_)) => {
                launch_ours(platform, &app)?;
                return Ok(decision);
            }
            Some(decision @ (Decision::Commit | Decision::Abandon)) => return Ok(decision),
            Some(Decision::Missing) | None => {
                anyhow::bail!(
                    "River Pilot disappeared from {} during the update",
                    app.display()
                )
            }
        }
    }
}

fn wait_for_exit(platform: &dyn Platform, pid: u32, app: &Path) {
    let started = Instant::now();
    while platform.alive(pid, app) {
        if started.elapsed() >= Duration::from_secs(30) {
            warn!(pid, "River Pilot did not quit within 30s; stopping it");
            platform.kill(pid);
            let killed = Instant::now();
            while platform.alive(pid, app) && killed.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(100));
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The background repair loop: settle interrupted updates, reinstall a
/// missing or damaged app, and install new builds while River Pilot is closed.
pub fn heal(paths: &Paths, platform: &dyn Platform) -> Result<()> {
    heal_from(paths, platform, &GitHub)
}

/// `heal`, checking the channel at `source`.
pub(crate) fn heal_from(paths: &Paths, platform: &dyn Platform, source: &dyn Source) -> Result<()> {
    let app = {
        let Some(locked) = Locked::acquire(paths, Duration::ZERO)? else {
            info!("another installer operation is running");
            return Ok(());
        };
        let mut state = locked.load()?;
        if state.disabled {
            info!("River Pilot updates are disabled");
            return Ok(());
        }
        settle(&locked, &mut state, paths, platform)?;
        if let Some(transaction) = &state.transaction {
            // An unsupervised activation with no recorded window launch
            // may give way to a newer published build: `stage` supersedes
            // it once the replacement archive is downloaded and its
            // signature checked, so a missing or unverifiable release
            // leaves the activation untouched. (Extraction or bundle
            // validation can still fail after the revert, which leaves the
            // previous build installed.) Everything else waits for the
            // launch that proves it.
            if !superseding_candidate(paths, &state, platform, transaction)? {
                info!("waiting for the updated River Pilot to launch");
                return Ok(());
            }
        }
        state.app()
    };
    // Another app at the install path (another River Pilot dragged over this
    // one, under its own identifier) is not a damaged copy of this one.
    if let Some(other) = bundle::foreign(&app) {
        info!(
            app = %app.display(),
            bundle = %other,
            "another app is at River Pilot's install path; heal leaves it alone"
        );
        return Ok(());
    }
    if let Some(pm) = bundle::package_manager(&app) {
        info!(
            app = %app.display(),
            package_manager = %pm,
            "River Pilot at this path is managed by the system package manager; heal leaves it alone"
        );
        return Ok(());
    }
    let running = !platform.running(&app)?.is_empty();
    let damaged = !running
        && match bundle::installed(&app) {
            None => true,
            Some(_) => platform
                .verify_signature(&app)
                .inspect_err(|error| {
                    error!(
                        error = format!("{error:#}"),
                        "installed River Pilot is damaged"
                    )
                })
                .is_err(),
        };
    // A check never stages an older build than the installed one on its
    // own, and a damaged app is repaired only with a build that is not
    // older. A failed check is recorded for the window to show.
    let mode = if damaged {
        Mode::Reinstall
    } else {
        Mode::Update
    };
    let staged = match stage_from(paths, platform, source, None, mode, &mut |_| {}) {
        Ok(Outcome::Ready(staged)) => staged,
        Ok(Outcome::Current) => return Ok(()),
        Err(error) => {
            if error.downcast_ref::<release::AccessError>()
                == Some(&release::AccessError::RateLimited)
            {
                debug!(
                    error = format!("{error:#}"),
                    "GitHub rate limit reached during background heal; skipping quietly until next pass"
                );
                return Ok(());
            }
            if let Some(locked) = Locked::acquire(paths, LOCK_WAIT)? {
                let mut state = locked.load()?;
                state.failed_check = Some(format!("{error:#}"));
                locked.save(&state)?;
            }
            return Err(error);
        }
    };
    if running {
        info!(build = %staged.build, "River Pilot is running; the update waits for a restart");
        return Ok(());
    }
    let Some(locked) = Locked::acquire(paths, Duration::ZERO)? else {
        return Ok(());
    };
    let mut state = locked.load()?;
    if state.rejected.contains(&staged.build.id) && !damaged {
        info!(build = %staged.build, "skipping a build that was rolled back");
        return Ok(());
    }
    // The user confirmed going back to it for **Restart**, not for heal.
    if state
        .go_back
        .as_ref()
        .is_some_and(|back| back.build == staged.build)
    {
        info!(build = %staged.build, "a go-back the user confirmed waits for Restart");
        return Ok(());
    }
    if state.staged.as_ref() != Some(&staged) || !platform.running(&app)?.is_empty() {
        return Ok(());
    }
    activate_checked(&locked, &mut state, platform, false)?;
    Ok(())
}

/// First-run setup inside a healthy app: record where and what River Pilot is,
/// make sure the daemon's agent runs this app, and, unless updates are
/// disabled (`disable`, which Settings → Privacy's automatic-update switch
/// sets), that the self-healing agent exists.
pub fn adopt(
    paths: &Paths,
    platform: &dyn Platform,
    app: &Path,
    channel: Option<Channel>,
    version: &str,
    disable: bool,
) -> Result<()> {
    let source = std::env::current_exe().context("Locating this installer")?;
    adopt_from(paths, platform, app, channel, version, &source, disable)
}

/// `adopt`, by the installer at `source`. `disable` turns updates off
/// first, as `disable` would, after any state from the folder River Pilot apps
/// shared has moved here, so a new agent never runs a check.
fn adopt_from(
    paths: &Paths,
    platform: &dyn Platform,
    app: &Path,
    channel: Option<Channel>,
    version: &str,
    source: &Path,
    disable: bool,
) -> Result<()> {
    ensure_not_package_managed(app)?;
    if paths.is_instance() {
        return adopt_instance(paths, platform, app, channel, version);
    }
    // Waited for as long as any other installer step: adoption runs in the
    // background, and this app's state must not start before the user's
    // choices in the replaced one have carried over (`hand_over`).
    match retire_replaced(paths, platform, app, REPLACED_ADOPT_WAIT) {
        Retired::Done => {}
        Retired::Deferred => bail!(
            "the installer of the app this one replaced is busy; River Pilot adopts this app at its next launch"
        ),
        Retired::Failed => bail!(
            "the installer of the app this one replaced could not be retired (see the log); River Pilot adopts this app at its next launch"
        ),
    }
    let paths = &adopt_shared_state(paths, platform)?;
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    settle(&locked, &mut state, paths, platform)?;
    // An update in flight whose path another app now holds can never
    // settle there (`settle` waits on it), and this River Pilot runs from a
    // bundle of its own elsewhere: that update is retired, leaving every
    // bundle as it is, so this copy's path is recorded and updated.
    if state.transaction.is_some()
        && let Some(other) = bundle::foreign(&state.app())
        && bundle::foreign(app).is_none()
        && app != state.app()
    {
        warn!(
            app = %state.app().display(),
            bundle = %other,
            running = %app.display(),
            "another app holds the path of the update in flight; retiring that update"
        );
        state.transaction = None;
        // Its staged build and any pending download sit beside the other
        // app's path, not this copy's; the next check stages anew.
        state.staged = None;
        state.pending = None;
    }
    if state.transaction.is_none() {
        // Wherever the bundle is, and whatever it is called: heal and
        // updates keep it there, under that name.
        state.app = Some(app.to_owned());
    }
    record_running(&mut state, app, channel, version);
    // A pin set by hand stays a pin; otherwise the setting disables it, and
    // may enable it again. The agent's installer, which `disable` by hand
    // runs, becomes this one first (`mark_setting`).
    if disable && !state.disabled {
        mark_setting(paths, source, &mut state)?;
    }
    locked.save(&state)?;
    cleanup_stale_staging(paths, &state, None);
    // The agent's installer is put in place even with updates disabled, so
    // turning them back on has one to schedule.
    if !paths.installer().is_file() {
        promote(paths, source)?;
    }
    // Scheduled under the same lock as the flag, so a concurrent `disable`
    // or `enable` never leaves the agent disagreeing with it.
    if state.disabled {
        platform.remove_installer_agent(paths)?;
    } else {
        platform.ensure_installer_agent(paths)?;
    }
    drop(locked);
    // The daemon runs whatever the update setting: an app that moved while
    // updates were off still gets its daemon.
    let app = state.app();
    if let Some(other) = bundle::foreign(&app) {
        // An update in flight still names a path another app now holds:
        // the daemon's agent stays where it was.
        warn!(
            app = %app.display(),
            bundle = %other,
            "another app is at River Pilot's install path; the daemon's agent is left as it is"
        );
        return Ok(());
    }
    platform.ensure_daemon_agent(paths, &app)
}

/// `adopt` for a renamed copy (`Paths::instance`): records it and settles
/// its update. The launch agents, the shared state and what a replaced app
/// left are the main app's, and stay as they are.
fn adopt_instance(
    paths: &Paths,
    platform: &dyn Platform,
    app: &Path,
    channel: Option<Channel>,
    version: &str,
) -> Result<()> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    settle(&locked, &mut state, paths, platform)?;
    record_running(&mut state, app, channel, version);
    locked.save(&state)?;
    cleanup_stale_staging(paths, &state, None);
    Ok(())
}

/// Records the channel, where the state names none, and the build of
/// `version` running from `app`, when it is the one there.
fn record_running(state: &mut State, app: &Path, channel: Option<Channel>, version: &str) {
    if state.channel.is_none() {
        state.channel = channel;
    }
    if let Ok(build) = Build::from_version(version)
        && bundle::installed(app).as_ref() == Some(&build.id)
    {
        state.installed = Some(build);
    }
}

/// Takes the install path over from the app this one replaced there, when
/// it replaced one: an older River Pilot under another bundle identifier that the
/// user replaced with this app in Finder. That app's launch agents stay
/// loaded under its own labels. One keeps `<app>/Contents/MacOS/river-pilot
/// daemon run` alive, now this app's daemon a second time, racing this
/// app's own agent for the socket and the store. Its hourly installer,
/// whose state still names this path (`state::shared_state_is_replaced`),
/// takes this bundle for a damaged copy of its own app, since it is not
/// signed as that app, and reinstalls that app over it.
///
/// So, under that state's lock, while it still names this app's path: the
/// user's choices in it carry over to this app's own state, once
/// (`hand_over`); every agent under another label that runs that
/// installer's heal is booted out and its file deleted (`stale::sweep`);
/// and that installer's updates are disabled by hand in its state, which is
/// marked as handed over (`disable_replaced`), so a heal run by hand stops
/// before it looks at this path. Held throughout, the lock keeps that app
/// from moving its state to another path in between: an older app kept at
/// another path, a renamed copy taking turns with this one, keeps its
/// installer. Its state is never moved into this app's
/// (`adopt_shared_state`): its builds are not this app's. A lock held past
/// `wait` leaves all of that for later (`Retired::Deferred`). Then every
/// agent under another label that runs this app's daemon goes the same
/// way, attributed by its path alone.
///
/// Only a Mac has these, and nothing is removed while a daemon is copying
/// the older store, as `daemon_agent::ensure` refuses to replace one. Every
/// failure is logged and left for the next launch (`Retired::Failed`): it
/// never stops the window's start, and adoption, which must not start this
/// app's state before the hand-over, goes no further.
pub fn retire_replaced(
    paths: &Paths,
    platform: &dyn Platform,
    app: &Path,
    wait: Duration,
) -> Retired {
    if !cfg!(target_os = "macos") {
        return Retired::Done;
    }
    if let Some(progress) = platform.migrating(paths) {
        info!(%progress, "a daemon is copying the older store; what a replaced app left waits until after it");
        return Retired::Done;
    }
    let agents = paths.home.join("Library/LaunchAgents");
    let shared = Paths::new(paths.home.clone());
    let retired = retire_replaced_installer(paths, &shared, &agents, platform, wait)
        .unwrap_or_else(|error| {
            warn!(
                error = format!("{error:#}"),
                state = %shared.state().display(),
                "could not retire the installer of the app this one replaced; trying again at the next launch"
            );
            Retired::Failed
        });
    stale::sweep(&agents, &stale::ours(vec![stale::daemon(app)]), platform);
    retired
}

/// What `retire_replaced` came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retired {
    /// Nothing of a replaced app's installer is left to do.
    Done,
    /// Its state's lock stayed held: its installer is left, and its
    /// user's choices have not carried over yet.
    Deferred,
    /// Retiring it failed (logged), maybe before its user's choices carried
    /// over: it is tried again at the next launch.
    Failed,
}

/// The replaced app's installer, under its state's lock (`retire_replaced`).
/// Nothing is locked, read or written when no such installer or state is
/// there.
fn retire_replaced_installer(
    paths: &Paths,
    shared: &Paths,
    agents: &Path,
    platform: &dyn Platform,
    wait: Duration,
) -> Result<Retired> {
    if !shared.state().exists() && !shared.installer().is_file() {
        return Ok(Retired::Done);
    }
    if !state::shared_state_is_replaced(shared) {
        return Ok(Retired::Done);
    }
    let Some(locked) = Locked::acquire(shared, wait)? else {
        info!(
            "the installer of the app this one replaced is busy; it is retired at the next launch"
        );
        return Ok(Retired::Deferred);
    };
    if !state::shared_state_is_replaced(shared) {
        return Ok(Retired::Done);
    }
    // Read directly: `Locked::load` refuses the shared folder once this
    // app keeps its own state.
    let replaced = state::read(shared)?;
    if !replaced.extra.contains_key(REPLACED_BY) {
        hand_over(&Paths::app(paths.home.clone()), &replaced)?;
    }
    stale::sweep(
        agents,
        &stale::ours(vec![stale::replaced_heal(&paths.home)]),
        platform,
    );
    disable_replaced(&locked, replaced)?;
    Ok(Retired::Done)
}

/// The mark `disable_replaced` leaves in the replaced app's state, naming
/// this app: the user's choices there have carried over (`hand_over`), and
/// its `disabled` may since be this app's pin rather than the user's.
const REPLACED_BY: &str = "replacedBy";

/// How long the window's start waits for the replaced app's installer lock
/// (`retire_replaced_here`).
const REPLACED_LOCK_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(10)
};

/// How long adoption waits for it: as long as any installer step, since
/// adoption must not go on before the hand-over.
const REPLACED_ADOPT_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    LOCK_WAIT
};

/// Carries the choices the user made in the `replaced` state over to this
/// app's own state in `own`, starting it if it has none: the update
/// channel, where this app's names none; updates turned off by hand or by
/// the setting, a pin by hand outranking the setting's; and the builds
/// rolled back. Never its builds, staged update, wait or activation, which
/// are another app's. The caller runs it once per replaced state, before
/// marking it (`REPLACED_BY`), so its `disabled` here is still the user's,
/// and a state this app started meanwhile, with the replaced one's lock
/// held elsewhere, still gets them. A River Pilot of this app from before each
/// app kept its own state, replaced by a newer one in Finder, counts as
/// replaced too, and so its choices carry over.
fn hand_over(own: &Paths, replaced: &State) -> Result<()> {
    let locked = Locked::require(own, LOCK_WAIT)?;
    let mut state = state::read(own)?;
    if state.channel.is_none() {
        state.channel = replaced.channel;
    }
    if replaced.disabled && (!state.disabled || !replaced.disabled_by_setting) {
        state.disabled = true;
        state.disabled_by_setting = replaced.disabled_by_setting;
    }
    for build in &replaced.rejected {
        if !state.rejected.contains(build) {
            state.rejected.push(build.clone());
        }
    }
    locked.save(&state)?;
    info!(
        state = %own.state().display(),
        channel = ?state.channel,
        disabled = state.disabled,
        "carried the choices in the state of the app this one replaced over to this app's"
    );
    Ok(())
}

/// Disables the replaced app's updates by hand in its state (`replaced`,
/// read under `locked`) and marks it handed over (`REPLACED_BY`).
fn disable_replaced(locked: &Locked, mut replaced: State) -> Result<()> {
    if replaced.disabled
        && !replaced.disabled_by_setting
        && replaced.extra.contains_key(REPLACED_BY)
    {
        return Ok(());
    }
    replaced.disabled = true;
    replaced.disabled_by_setting = false;
    replaced
        .extra
        .insert(REPLACED_BY.to_owned(), bundle::bundle_id().into());
    locked.save(&replaced)?;
    info!(
        state = %locked.paths().state().display(),
        "turned off the updates of the app this one replaced at its install path, so its installer never reinstalls it here"
    );
    Ok(())
}

/// `retire_replaced` on this machine for the app at `app`, as its window
/// starts: before it starts or reaches its daemon, so a daemon the replaced
/// app's agent keeps alive is gone first. A replaced installer whose lock
/// stays held is left for adoption, which waits longer.
pub fn retire_replaced_here(app: &Path) -> Result<()> {
    retire_replaced(
        &Paths::from_env()?,
        &bundle::System,
        app,
        REPLACED_LOCK_WAIT,
    );
    Ok(())
}

/// After a failed restart the app has already quit: bring it back, unless
/// the install path now holds another app (`bundle::foreign`), which is
/// not this River Pilot's to launch.
pub fn relaunch(paths: &Paths, platform: &dyn Platform) {
    let app = crate::state::read(paths)
        .map(|state| state.app())
        .unwrap_or_default();
    if let Some(other) = bundle::foreign(&app) {
        warn!(
            app = %app.display(),
            bundle = %other,
            "another app is at River Pilot's install path; it is not relaunched"
        );
        return;
    }
    match platform.running(&app) {
        Ok(running) if running.is_empty() => {
            if let Err(error) = launch_ours(platform, &app) {
                error!(error = format!("{error:#}"), "relaunching River Pilot");
            }
        }
        Ok(_) => {}
        Err(error) => error!(
            error = format!("{error:#}"),
            "checking for a running River Pilot"
        ),
    }
}

/// Launches the app at `app`, checked at the moment of launch to be this
/// app's (`ensure_ours`): another app put there meanwhile is never opened.
fn launch_ours(platform: &dyn Platform, app: &Path) -> Result<()> {
    ensure_ours(app)?;
    platform.launch(app)
}

/// Removes stale staging directories for `state.app()` that are no longer
/// needed — in particular the legacy visible `<app>.update` sibling written by
/// older installers, and (when `active` was just staged) any alternative
/// non-active staging slot left over from a previous volume/mount layout.
///
/// Never removes anything while a rollback transaction is in flight, when
/// another app occupies `state.app()`, or when `state.staged` still resides
/// in that directory; and never deletes a directory unless every entry inside
/// is verified to be our own app bundle (plus optional macOS metadata files)
/// or empty.
fn cleanup_stale_staging(paths: &Paths, state: &State, active: Option<&Path>) {
    if state.transaction.is_some() {
        return;
    }
    let app = state.app();
    if bundle::foreign(&app).is_some() {
        return;
    }
    let keep_bundle = active.map(Path::to_path_buf).or_else(|| {
        state
            .staged
            .as_ref()
            .and_then(|staged| paths.find_staged(&app, &staged.build.id))
    });
    let keep_dir = keep_bundle
        .as_deref()
        .and_then(Path::parent)
        .map(state::canonicalize_parent_and_name);

    let mut targets = vec![state::legacy_staging(&app)];
    if active.is_some() {
        targets.push(paths.primary_staging(&app));
        targets.push(state::hidden_sibling_staging(&app));
    }
    let mut seen = Vec::new();
    for bundle_path in targets {
        let Some(dir) = bundle_path.parent() else {
            continue;
        };
        let canonical = state::canonicalize_parent_and_name(dir);
        if keep_dir.as_ref() == Some(&canonical) || seen.contains(&canonical) {
            continue;
        }
        seen.push(canonical);
        remove_safe_staging_dir(dir, state::staging_bundle_name());
    }
}

/// Removes `dir` only if it is a real directory (never a symlink) containing
/// exclusively this app's verified bundle (`CFBundleIdentifier == BUNDLE_ID`)
/// and/or macOS metadata files (`.DS_Store`, `._*`), or nothing at all.
fn remove_safe_staging_dir(dir: &Path, bundle_name: &str) {
    let meta = match fs_err::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(
                path = %dir.display(),
                error = %error,
                "could not inspect stale update staging directory; leaving it in place"
            );
            return;
        }
    };
    if !meta.file_type().is_dir() {
        warn!(
            path = %dir.display(),
            "stale update staging path is not a real directory; leaving it in place"
        );
        return;
    }
    let entries = match fs_err::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            warn!(
                path = %dir.display(),
                error = %error,
                "could not read stale update staging directory; leaving it in place"
            );
            return;
        }
    };
    let mut entry_count = 0usize;
    for entry in entries {
        let Ok(entry) = entry else {
            warn!(
                path = %dir.display(),
                "could not read entry in stale update staging directory; leaving it in place"
            );
            return;
        };
        let Ok(file_type) = entry.file_type() else {
            warn!(
                path = %entry.path().display(),
                "could not inspect entry in stale update staging directory; leaving it in place"
            );
            return;
        };
        entry_count += 1;
        let name = entry.file_name();
        if name == bundle_name {
            if !file_type.is_dir()
                || bundle::identifier(&entry.path()).as_deref() != Some(bundle::bundle_id())
            {
                warn!(
                    path = %dir.display(),
                    "stale update staging directory does not hold this River Pilot bundle; leaving it in place"
                );
                return;
            }
        } else if file_type.is_file()
            && (name == ".DS_Store" || name.as_encoded_bytes().starts_with(b"._"))
        {
            continue;
        } else {
            warn!(
                path = %dir.display(),
                entry = %name.to_string_lossy(),
                "stale update staging directory contains an unexpected entry; leaving it in place"
            );
            return;
        }
    }
    let result = if entry_count == 0 {
        fs_err::remove_dir(dir)
    } else {
        fs_err::remove_dir_all(dir)
    };
    match result {
        Ok(()) => info!(path = %dir.display(), "removed stale update staging directory"),
        Err(error) => warn!(
            path = %dir.display(),
            error = %error,
            "could not remove stale update staging directory; will retry later"
        ),
    }
}

/// Refuses an install path owned by the system package manager (`deb`/`rpm`):
/// in-place swaps would fail on root-owned directories and corrupt package
/// manager file tracking.
fn ensure_not_package_managed(app: &Path) -> Result<()> {
    if let Some(pm) = bundle::package_manager(app) {
        bail!(
            "{} at {} is managed by the system package manager ({pm}); upgrade it using your system package manager",
            crate::flavor::current().product_name,
            app.display()
        );
    }
    Ok(())
}

/// Refuses an install path that holds another app (`bundle::foreign`) or a
/// system package-managed install (`bundle::package_manager`): River Pilot
/// never installs over, swaps or repairs a bundle that is not its own.
fn ensure_ours(app: &Path) -> Result<()> {
    if let Some(other) = bundle::foreign(app) {
        bail!(
            "{} is another app ({other}), not this River Pilot; River Pilot never installs over it",
            app.display()
        );
    }
    ensure_not_package_managed(app)
}

/// Moves this app's installer state out of the folder every River Pilot app on
/// a Mac shared before each kept its own (`Paths::new`, now the Linux
/// daemon's alone) into its own (`Paths::app`), when `paths` is that
/// shared folder and its state is this app's (`state::shared_state_is_ours`).
/// Waits for an update in flight there to settle first, and unloads the
/// installer agent first, whose installer from before this one would not
/// notice the move and could write a new state there (`ensure_installer_agent`
/// loads it again with this app's own paths). Returns the paths to go on
/// with: this app's own once its state is there. Another app's state is
/// left exactly as it is, unlocked and unwritten.
pub fn adopt_shared_state(paths: &Paths, platform: &dyn Platform) -> Result<Paths> {
    let own = Paths::app(paths.home.clone());
    let shared = Paths::new(paths.home.clone());
    if !cfg!(target_os = "macos") || paths.root != shared.root || own.root == shared.root {
        return Ok(paths.clone());
    }
    if own.state().exists() || !state::shared_state_is_ours(&shared) {
        return Ok(own);
    }
    let shared_lock = Locked::require(&shared, LOCK_WAIT)?;
    let _own = Locked::require(&own, LOCK_WAIT)?;
    if own.state().exists() || !state::shared_state_is_ours(&shared) {
        return Ok(own);
    }
    if shared_lock.load()?.transaction.is_some() {
        // This app's update is still settling there; the next launch moves
        // the state.
        return Ok(shared);
    }
    // With the shared lock held, an older installer the agent runs is at
    // most between two locked steps, where stopping it loses nothing.
    platform.remove_installer_agent(&shared)?;
    for (from, to) in [
        (shared.state(), own.state()),
        (shared.health(), own.health()),
    ] {
        if from.exists() {
            fs_err::rename(&from, &to)?;
        }
    }
    if fs_err::symlink_metadata(shared.staging_root()).is_ok_and(|meta| meta.file_type().is_dir())
        && fs_err::symlink_metadata(own.staging_root()).is_err()
    {
        fs_err::rename(shared.staging_root(), own.staging_root())?;
    }
    info!(
        from = %shared.root.display(),
        to = %own.root.display(),
        "moved this app's installer state out of the folder River Pilot apps shared"
    );
    Ok(own)
}

/// Points the daemon agent at `app` and restarts the daemon into it; its
/// threads resume on their own. A renamed copy has no agent: its window
/// stopped its daemon as it quit, and starts the new build's.
fn restart_daemon(paths: &Paths, platform: &dyn Platform, app: &Path) {
    if paths.is_instance() {
        return;
    }
    if let Err(error) = ensure_ours(app).and_then(|()| platform.start_daemon_agent(paths, app)) {
        error!(
            error = format!("{error:#}"),
            "restarting the River Pilot daemon into the updated build"
        );
    }
}

/// Refuses a staged build that could not update itself from here on: over
/// this machine's transport and, for a renamed copy, as one.
fn verify_updater(
    paths: &Paths,
    platform: &dyn Platform,
    staged: &Path,
    build: &BuildId,
) -> Result<()> {
    if paths.is_instance() {
        platform.verify_instance_updates(staged, build)?;
    }
    platform.verify_updater_transport(staged, build)
}

/// Whether `staged`'s bundled installer says it supports `feature`.
fn bundled_installer_supports(staged: &Path, feature: &str) -> bool {
    let helper = bundle::installer(staged);
    if !helper.is_file() {
        return false;
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: probes the verified staged bundle's installer for a feature"
    )]
    let mut command = std::process::Command::new(&helper);
    command.args(["supports", feature]);
    crate::process::output(command, Duration::from_secs(15)).is_ok()
}

/// Verifies that `staged` updates renamed copies (`supports instance-home`).
pub(crate) fn verify_bundled_instance_updates(staged: &Path, build: &BuildId) -> Result<()> {
    ensure!(
        bundled_installer_supports(staged, "instance-home"),
        "River Pilot {build} cannot update a renamed copy, so this copy keeps its current build"
    );
    Ok(())
}

/// Verifies that `staged`'s bundled `river-pilot-installer` supports direct
/// HTTPS (`supports direct-https`), falling back to `gh_authenticated()` only
/// when staging or activating a legacy pre-change bundle.
pub(crate) fn verify_bundled_updater_transport(
    staged: &Path,
    build: &BuildId,
    gh_authenticated: impl FnOnce() -> bool,
) -> Result<()> {
    if bundled_installer_supports(staged, "direct-https") || gh_authenticated() {
        return Ok(());
    }
    bail!(
        "River Pilot {build}'s updater requires an authenticated GitHub CLI (gh) for future updates; install GitHub CLI and run `gh auth login`, or stay on a newer build"
    )
}

/// Copies this installer to the agent's path once it has proven it can read
/// the channel, so the agent only ever runs an installer known to work here.
/// A renamed copy has no agent to run one.
pub fn promote(paths: &Paths, source: &Path) -> Result<()> {
    if paths.is_instance() {
        return Ok(());
    }
    let destination = paths.installer();
    if bundle::bundle_of(source).is_err() || source == destination {
        return Ok(());
    }
    if !source.is_file() {
        warn!(source = %source.display(), "this River Pilot build has no bundled installer");
        return Ok(());
    }
    let bytes = fs_err::read(source)?;
    if fs_err::read(&destination).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    write_atomic(&destination, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs_err::set_permissions(&destination, std::fs::Permissions::from_mode(0o755))?;
    }
    info!(installer = %destination.display(), "installed the River Pilot self-healing installer");
    Ok(())
}

/// Installs a bundle the bootstrap already downloaded, or the channel's
/// current build, then sets up self-healing.
pub fn install(
    paths: &Paths,
    platform: &dyn Platform,
    channel: Channel,
    bundle_path: Option<&Path>,
) -> Result<Build> {
    install_from(paths, platform, &GitHub, channel, bundle_path)
}

/// `install`, ordering builds and reading the channel at `source`. Like
/// every install it never puts an older build than the installed one in
/// place: the update dialog's go-back is the only way back.
pub(crate) fn install_from(
    paths: &Paths,
    platform: &dyn Platform,
    source: &dyn Source,
    channel: Channel,
    bundle_path: Option<&Path>,
) -> Result<Build> {
    let paths = &adopt_shared_state(paths, platform)?;
    {
        let locked = Locked::require(paths, LOCK_WAIT)?;
        let mut state = locked.load()?;
        settle(&locked, &mut state, paths, platform)?;
        ensure_ours(&state.app())?;
        select_channel(&mut state, channel);
        state.disabled = false;
        locked.save(&state)?;
    }
    if let Some(bundle_path) = bundle_path {
        let meta = fs_err::symlink_metadata(bundle_path)
            .with_context(|| format!("Inspecting {}", bundle_path.display()))?;
        ensure!(
            !meta.file_type().is_symlink() && meta.file_type().is_dir(),
            "{} is not a real app bundle directory",
            bundle_path.display()
        );
        platform.verify_signature(bundle_path)?;
        let id = bundle::build(bundle_path)?;
        let bundle_ts = bundle::build_timestamp(bundle_path);
        let (basis, basis_ts, in_flight) = {
            let state = crate::state::read(paths)?;
            let app = state.app();
            let basis = judged_installed(&state, &app, channel)?.map(|installed| installed.id);
            let basis_ts = basis.as_ref().and_then(|id| installed_timestamp(&app, id));
            let in_flight = in_flight_ref(paths, &app, state.transaction.as_ref());
            (basis, basis_ts, in_flight)
        };
        let candidate = order::BuildRef::new(&id, bundle_ts);
        let order = match &basis {
            Some(installed) => order::order(
                order::BuildRef::new(installed, basis_ts),
                candidate,
                |base, head| source.compare(base, head),
            )?,
            None => Order::Newer,
        };
        if let Some(installed) = &basis {
            ensure!(
                order != Order::Older,
                "River Pilot {installed} is installed, newer than {id}; to go back, use Check for updates"
            );
        }
        let rollback = rollback_judged(source, in_flight, basis.as_ref(), candidate, order)?;
        let locked = Locked::require(paths, LOCK_WAIT)?;
        let mut state = locked.load()?;
        let over = supersede_judged(
            &locked,
            &mut state,
            paths,
            platform,
            &id,
            basis.as_ref(),
            rollback.as_ref(),
        )?;
        state.staged = None;
        locked.save(&state)?;
        let app = state.app();
        let staging = paths.staging(&app);
        let staging_root = paths.staging_root();
        let private_root = staging
            .starts_with(&staging_root)
            .then_some(staging_root.as_path());
        bundle::prepare_staging_dir(&staging, private_root)?;
        fs_err::rename(bundle_path, &staging)?;
        let verified = (|| -> Result<()> {
            let meta = fs_err::symlink_metadata(&staging)
                .with_context(|| format!("Inspecting {}", staging.display()))?;
            ensure!(
                !meta.file_type().is_symlink() && meta.file_type().is_dir(),
                "{} is not a real app bundle directory",
                staging.display()
            );
            platform.verify_signature(&staging)?;
            ensure!(
                bundle::build(&staging)? == id,
                "The staged River Pilot update changed; check for updates again"
            );
            ensure!(
                bundle::build_timestamp(&staging) == bundle_ts,
                "The staged River Pilot update changed; check for updates again"
            );
            ensure!(
                bundle::info_string(&staging, "CFBundleIdentifier")?.as_deref()
                    == Some(bundle::bundle_id()),
                "The staged River Pilot update has the wrong bundle identifier"
            );
            verify_updater(paths, platform, &staging, &id)?;
            Ok(())
        })();
        if let Err(error) = verified {
            match fs_err::symlink_metadata(&staging) {
                Ok(meta) if meta.file_type().is_dir() => {
                    let _ = fs_err::remove_dir_all(&staging);
                }
                Ok(_) => {
                    let _ = fs_err::remove_file(&staging);
                }
                Err(_) => {}
            }
            return Err(error);
        }
        state.staged = Some(Staged {
            build: Build { id, channel },
            notes: None,
            directory: None,
            over,
        });
        // A newer build staged ends the go-back.
        state.go_back = None;
        locked.save(&state)?;
        cleanup_stale_staging(paths, &state, Some(&staging));
    } else {
        let outcome = stage_from(
            paths,
            platform,
            source,
            Some(channel),
            Mode::Reinstall,
            &mut |event| {
                if let Event::Downloading { received, .. } = event {
                    eprint!("\rDownloading River Pilot… {:.1} MB", received as f64 / 1e6);
                }
            },
        )?;
        eprintln!();
        if let Outcome::Current = outcome {
            let state = crate::state::read(paths)?;
            if let Some(behind) = state.behind {
                bail!(
                    "River Pilot {} is installed, newer than the {} channel's {}; to go back, use Check for updates",
                    behind.installed,
                    channel.name(),
                    behind.channel.id
                );
            }
        }
    }
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let mut state = locked.load()?;
    let staged = state.staged.clone().context("Staging River Pilot failed")?;
    let app = state.app();
    // Again after the download: another app may have been put at the
    // install path meanwhile, and no agent may point at it.
    ensure_ours(&app)?;
    let staging = paths
        .find_staged(&app, &staged.build.id)
        .unwrap_or_else(|| paths.staging(&app));
    platform.verify_signature(&staging)?;
    verify_updater(paths, platform, &staging, &staged.build.id)?;
    promote(paths, &bundle::installer(&staging))?;
    platform.ensure_installer_agent(paths)?;
    platform.ensure_daemon_agent(paths, &app)?;
    ensure!(
        platform.running(&app)?.is_empty(),
        "Quit River Pilot to finish installing {}; the staged build installs automatically once River Pilot is closed",
        staged.build
    );
    if let Some(transaction) = activate_checked(&locked, &mut state, platform, false)? {
        state.transaction = None;
        state.installed = Some(transaction.to);
        state.staged = None;
        locked.save(&state)?;
        cleanup_stale_staging(paths, &state, None);
    }
    drop(locked);
    // Again with the build in place: a Linux menu entry takes its icon
    // from the installed bundle.
    platform.ensure_installer_agent(paths)?;
    Ok(staged.build)
}

/// Disables updates as the automatic-update setting's, under the caller's
/// lock. The agent's installer, the one a `disable` or `enable` by hand
/// runs, is made this installer first: one from before the mark would
/// keep it through such a `disable`, and the setting would later take that
/// pin for its own. (`promote` leaves it when this installer is not a
/// bundle's, as the Linux daemon's own is.)
fn mark_setting(paths: &Paths, source: &Path, state: &mut State) -> Result<()> {
    promote(paths, source)?;
    state.disabled = true;
    state.disabled_by_setting = true;
    Ok(())
}

/// Disables or enables updates for `target` by hand: a pin, which the
/// automatic-update setting leaves as it is until `enable`.
pub fn set_disabled(
    paths: &Paths,
    platform: &dyn Platform,
    target: Target,
    disabled: bool,
) -> Result<()> {
    let source = std::env::current_exe().context("Locating this installer")?;
    set_disabled_from(paths, platform, target, disabled, false, &source)
}

/// Follows Settings → Privacy's automatic-update switch: the whole decision
/// in one step under the installer's lock. A pin set by hand stays;
/// otherwise updates are enabled or disabled (marked as the setting's,
/// `State::disabled_by_setting`) and the agent or timer added or removed to
/// agree, before the lock is released. The daemon and the window only call
/// this, so a `disable` or `enable` by hand, which take the same lock, can
/// never interleave with it. It never waits for the lock: while another
/// operation holds it (an upgrade holds it while it restarts the daemon
/// that runs this), it does nothing and says so, and the daemon and the
/// window ask again at their next pass, a minute on.
pub fn follow(
    paths: &Paths,
    platform: &dyn Platform,
    target: Target,
    automatic: bool,
) -> Result<()> {
    let source = std::env::current_exe().context("Locating this installer")?;
    set_disabled_from(paths, platform, target, !automatic, true, &source)
}

/// `set_disabled`, by the installer at `source`.
fn set_disabled_from(
    paths: &Paths,
    platform: &dyn Platform,
    target: Target,
    disabled: bool,
    by_setting: bool,
    source: &Path,
) -> Result<()> {
    // The lock is held until the agent or timer agrees with the flag, so
    // two of these at once (the window's and the daemon's) never leave an
    // enabled installer unscheduled. Following the setting takes it only
    // when it is free: the caller is asked again shortly, while one waiting
    // for it would hold up the daemon's stop that an upgrade waits for
    // under that lock.
    let locked = if by_setting {
        match Locked::acquire(paths, Duration::ZERO)? {
            Some(locked) => locked,
            None => {
                warn!(
                    lock = %paths.root.join("lock").display(),
                    "another installer operation holds the lock; the setting is followed at the next pass"
                );
                return Ok(());
            }
        }
    } else {
        Locked::require(paths, LOCK_WAIT)?
    };
    let mut state = locked.load()?;
    if by_setting && state.disabled && !state.disabled_by_setting {
        // Pinned by hand, perhaps since the caller last looked: the
        // setting leaves it.
        return Ok(());
    }
    if by_setting && disabled && !state.disabled {
        mark_setting(paths, source, &mut state)?;
    } else {
        state.disabled = disabled;
        state.disabled_by_setting = disabled && by_setting;
    }
    locked.save(&state)?;
    let _locked = locked;
    match (target, disabled) {
        (Target::App, true) => platform.remove_installer_agent(paths),
        // Enabled, the agent needs an installer to run: this one, if there
        // is none yet.
        (Target::App, false) => {
            if !paths.installer().is_file() {
                promote(paths, source)?;
            }
            platform.ensure_installer_agent(paths)
        }
        (Target::Daemon, true) => crate::systemd::remove(paths),
        (Target::Daemon, false) => crate::systemd::ensure(paths, &crate::daemon::installer()?),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path};

    use super::*;

    /// Records the agents adoption asks for; touches nothing else.
    #[derive(Default)]
    struct Agents(RefCell<Vec<&'static str>>);

    /// No launch agent of another app is ever there to read.
    impl crate::stale::Manager for Agents {
        fn plist(&self, file: &Path) -> Result<serde_json::Value> {
            bail!("{}: no launch agents here", file.display())
        }
        fn unload(&self, _: &str, _: &Path, _: &crate::stale::Command) -> Result<()> {
            unreachable!()
        }
    }

    impl Platform for Agents {
        fn verify_signature(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn running(&self, _: &Path) -> Result<Vec<u32>> {
            Ok(Vec::new())
        }
        fn launch(&self, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn launch_check(&self, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn alive(&self, _: u32, _: &Path) -> bool {
            false
        }
        fn kill(&self, _: u32) {
            unreachable!()
        }
        fn ensure_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
            self.0.borrow_mut().push("daemon");
            Ok(())
        }
        fn start_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn migrating(&self, _: &Paths) -> Option<String> {
            None
        }
        fn ensure_installer_agent(&self, _: &Paths) -> Result<()> {
            self.0.borrow_mut().push("installer");
            Ok(())
        }
        fn remove_installer_agent(&self, _: &Paths) -> Result<()> {
            self.0.borrow_mut().push("removed installer");
            Ok(())
        }
    }

    /// An installer bundled in an app, laid out as `bundle_of` expects.
    fn bundled_installer(root: &Path) -> std::path::PathBuf {
        let executable = if cfg!(target_os = "macos") {
            root.join("River Pilot.app/Contents/MacOS/river-pilot-installer")
        } else {
            root.join("River Pilot/river-pilot-installer")
        };
        let directory = executable.parent().unwrap();
        fs_err::create_dir_all(directory).unwrap();
        if !cfg!(target_os = "macos") {
            fs_err::write(directory.join(crate::bundle::LINUX_INFO), "").unwrap();
        }
        fs_err::write(&executable, b"installer").unwrap();
        executable
    }

    /// With updates disabled, as the automatic-update switch leaves them,
    /// adoption still points the daemon's agent at the app and puts the
    /// agent's installer in place, and schedules no self-healing agent,
    /// which would check for updates. Enabling them later schedules it.
    #[test]
    fn adoption_with_updates_disabled_keeps_the_daemon_and_schedules_no_checks() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let app = root.path().join("River Pilot.app");
        let source = bundled_installer(root.path());
        let agents = Agents::default();
        set_disabled_from(&paths, &agents, Target::App, true, true, &source).unwrap();
        adopt_from(
            &paths,
            &agents,
            &app,
            None,
            "0.0.0+261002-bbbbbbbb",
            &source,
            false,
        )
        .unwrap();
        assert_eq!(
            *agents.0.borrow(),
            ["removed installer", "removed installer", "daemon"]
        );
        assert!(crate::state::read(&paths).unwrap().disabled);
        assert!(
            paths.installer().is_file(),
            "the agent's installer is in place"
        );
        set_disabled_from(&paths, &agents, Target::App, false, false, &source).unwrap();
        assert_eq!(agents.0.borrow().last(), Some(&"installer"));
    }

    /// Adoption asked to turn updates off does so before it sets up any
    /// agent: the self-healing agent is unloaded, never loaded, though
    /// updates were on, and the daemon's agent is still set up.
    #[test]
    fn adoption_can_turn_updates_off_before_any_agent_runs() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let app = root.path().join("River Pilot.app");
        let source = bundled_installer(root.path());
        let agents = Agents::default();
        adopt_from(
            &paths,
            &agents,
            &app,
            None,
            "0.0.0+261002-bbbbbbbb",
            &source,
            true,
        )
        .unwrap();
        assert_eq!(*agents.0.borrow(), ["removed installer", "daemon"]);
        let state = crate::state::read(&paths).unwrap();
        assert!(state.disabled && state.disabled_by_setting);
        assert!(paths.installer().is_file());
    }

    /// Following the setting while another operation holds the lock, as an
    /// upgrade does while it restarts the daemon that asks, does nothing
    /// and succeeds, rather than waiting for the lock: that restart waits
    /// for the daemon's stop, which waits for this. One that waited would
    /// fail here: with an error once its wait for the lock gave up, or by
    /// taking as long as that wait. Once the lock is free, the next pass
    /// follows the setting.
    #[test]
    fn following_the_setting_never_waits_for_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        set_disabled_from(
            &paths,
            &Agents::default(),
            Target::App,
            false,
            false,
            &source,
        )
        .unwrap();
        let held = Locked::require(&paths, Duration::ZERO).unwrap();
        let agents = Agents::default();
        let started = Instant::now();
        set_disabled_from(&paths, &agents, Target::App, true, true, &source)
            .expect("following the setting waited for the lock another operation holds");
        assert!(
            started.elapsed() < LOCK_WAIT,
            "following the setting waited for the lock as long as any other operation does"
        );
        assert!(agents.0.borrow().is_empty(), "it touched no agent");
        assert!(
            !crate::state::read(&paths).unwrap().disabled,
            "it changed nothing under the lock it did not take"
        );
        drop(held);
        let agents = Agents::default();
        set_disabled_from(&paths, &agents, Target::App, true, true, &source).unwrap();
        let state = crate::state::read(&paths).unwrap();
        assert!(state.disabled && state.disabled_by_setting);
        assert_eq!(*agents.0.borrow(), ["removed installer"]);
    }

    /// A pin set by hand (`disable`) stays a pin through adoption that asks
    /// for updates off: it is not marked as the setting's, which would let
    /// the setting enable it.
    #[test]
    fn adoption_keeps_a_pin_set_by_hand() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let app = root.path().join("River Pilot.app");
        let source = bundled_installer(root.path());
        let agents = Agents::default();
        set_disabled_from(&paths, &agents, Target::App, true, false, &source).unwrap();
        adopt_from(
            &paths,
            &agents,
            &app,
            None,
            "0.0.0+261002-bbbbbbbb",
            &source,
            true,
        )
        .unwrap();
        let state = crate::state::read(&paths).unwrap();
        assert!(state.disabled && !state.disabled_by_setting);
        // Following the setting off leaves it a pin, not the setting's.
        set_disabled_from(&paths, &agents, Target::App, true, true, &source).unwrap();
        assert!(!crate::state::read(&paths).unwrap().disabled_by_setting);
        set_disabled_from(&paths, &agents, Target::App, false, false, &source).unwrap();
        assert!(!crate::state::read(&paths).unwrap().disabled);
    }

    /// Before the setting marks a disable as its own, the agent's installer,
    /// which a `disable` by hand runs, becomes this build's: one from before
    /// the mark would keep it through that `disable`, and the setting would
    /// later undo the pin.
    #[test]
    fn the_setting_makes_the_agents_installer_its_own_before_marking() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        let agents = Agents::default();
        let old = || {
            fs_err::create_dir_all(paths.installer().parent().unwrap()).unwrap();
            fs_err::write(paths.installer(), b"older installer").unwrap();
        };
        old();
        set_disabled_from(&paths, &agents, Target::App, true, true, &source).unwrap();
        assert_eq!(fs_err::read(paths.installer()).unwrap(), b"installer");
        assert!(crate::state::read(&paths).unwrap().disabled_by_setting);

        set_disabled_from(&paths, &agents, Target::App, false, true, &source).unwrap();
        old();
        adopt_from(
            &paths,
            &agents,
            &root.path().join("River Pilot.app"),
            None,
            "0.0.0+261002-bbbbbbbb",
            &source,
            true,
        )
        .unwrap();
        assert_eq!(fs_err::read(paths.installer()).unwrap(), b"installer");
        assert!(crate::state::read(&paths).unwrap().disabled_by_setting);
    }

    /// Agents recorded across threads, with a gate that holds the first
    /// removal until the test opens it.
    struct Gated {
        log: std::sync::Arc<Log>,
        gate: Option<(
            std::sync::mpsc::Sender<()>,
            std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        )>,
    }

    /// What the agents were asked to do, in order, across threads.
    #[derive(Default)]
    struct Log(std::sync::Mutex<Vec<&'static str>>);

    /// No launch agent of another app is ever there to read.
    impl crate::stale::Manager for Gated {
        fn plist(&self, file: &Path) -> Result<serde_json::Value> {
            bail!("{}: no launch agents here", file.display())
        }
        fn unload(&self, _: &str, _: &Path, _: &crate::stale::Command) -> Result<()> {
            unreachable!()
        }
    }

    impl Platform for Gated {
        fn verify_signature(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn running(&self, _: &Path) -> Result<Vec<u32>> {
            Ok(Vec::new())
        }
        fn launch(&self, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn launch_check(&self, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn alive(&self, _: u32, _: &Path) -> bool {
            false
        }
        fn kill(&self, _: u32) {
            unreachable!()
        }
        fn ensure_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
            Ok(())
        }
        fn start_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
            unreachable!()
        }
        fn migrating(&self, _: &Paths) -> Option<String> {
            None
        }
        fn ensure_installer_agent(&self, _: &Paths) -> Result<()> {
            self.log.0.lock().unwrap().push("installer");
            Ok(())
        }
        fn remove_installer_agent(&self, _: &Paths) -> Result<()> {
            if let Some((entered, open)) = &self.gate {
                entered.send(()).unwrap();
                open.lock().unwrap().recv().unwrap();
            }
            self.log.0.lock().unwrap().push("removed installer");
            Ok(())
        }
    }

    /// A `disable` and an `enable` at once (the window's and the daemon's)
    /// are serialized whole: the enable waits until the disable has removed
    /// the agent, then schedules it, so the agent agrees with the flag.
    #[test]
    fn a_disable_and_an_enable_at_once_leave_the_agent_agreeing_with_the_flag() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        let log = std::sync::Arc::new(Log::default());
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (open, open_rx) = std::sync::mpsc::channel();
        let disabling = Gated {
            log: log.clone(),
            gate: Some((entered_tx, std::sync::Mutex::new(open_rx))),
        };
        let (first_paths, first_source) = (paths.clone(), source.clone());
        let disable = std::thread::spawn(move || {
            set_disabled_from(
                &first_paths,
                &disabling,
                Target::App,
                true,
                true,
                &first_source,
            )
        });
        entered.recv().unwrap();
        let enabling = Gated {
            log: log.clone(),
            gate: None,
        };
        let (second_paths, second_source) = (paths.clone(), source.clone());
        let enable = std::thread::spawn(move || {
            set_disabled_from(
                &second_paths,
                &enabling,
                Target::App,
                false,
                false,
                &second_source,
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            log.0.lock().unwrap().is_empty(),
            "the enable waits for the lock"
        );
        open.send(()).unwrap();
        disable.join().unwrap().unwrap();
        enable.join().unwrap().unwrap();
        assert_eq!(*log.0.lock().unwrap(), ["removed installer", "installer"]);
        assert!(!crate::state::read(&paths).unwrap().disabled);
    }

    /// Hourly background heal skips quietly on GitHub rate limits without
    /// persisting `failed_check` or failing the scheduled job.
    #[test]
    fn heal_skips_quietly_on_rate_limit_without_recording_failed_check() {
        struct RateLimitedSource;
        impl Source for RateLimitedSource {
            fn pointer(&self, _channel: Channel) -> Result<release::Pointer> {
                Err(anyhow::Error::new(release::AccessError::RateLimited))
            }
            fn compare(&self, _base: &str, _head: &str) -> Result<String> {
                unreachable!()
            }
            fn fetch(
                &self,
                _pointer: &release::Pointer,
                _channel: Channel,
                _downloads: &Path,
                _report: &mut dyn FnMut(Event),
            ) -> Result<Fetched> {
                unreachable!()
            }
        }

        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_path_buf());
        let app = root.path().join("River Pilot.app");
        fs_err::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs_err::write(app.join("Contents/MacOS/river-pilot"), b"app").unwrap();
        let state = State {
            app: Some(app.clone()),
            installed: Some(Build {
                id: BuildId::parse("261002-bbbbbbbb").unwrap(),
                channel: Channel::Main,
            }),
            channel: Some(Channel::Main),
            ..State::default()
        };
        crate::state::write_json(&paths.state(), &state).unwrap();

        let platform = Agents::default();
        heal_from(&paths, &platform, &RateLimitedSource).unwrap();
        let saved = crate::state::read(&paths).unwrap();
        assert_eq!(saved.failed_check, None);
        assert_eq!(saved.error, None);
    }

    #[cfg(unix)]
    #[test]
    fn desktop_go_back_refuses_legacy_bundle_without_authenticated_gh() {
        use std::os::unix::fs::PermissionsExt;

        struct LegacyBundleSource {
            archive: Vec<u8>,
        }
        impl Source for LegacyBundleSource {
            fn pointer(&self, _channel: Channel) -> Result<release::Pointer> {
                Ok(release::Pointer {
                    build: BuildId::parse("261001-aaaaaaaa").unwrap(),
                    build_timestamp: None,
                    manifest: "repos/riverai-org/river-pilot/releases/assets/1".to_owned(),
                    from_cdn: false,
                    github_channel_build: None,
                })
            }
            fn compare(&self, _base: &str, _head: &str) -> Result<String> {
                Ok("behind".to_owned())
            }
            fn fetch(
                &self,
                pointer: &release::Pointer,
                channel: Channel,
                _downloads: &Path,
                _report: &mut dyn FnMut(Event),
            ) -> Result<Fetched> {
                Ok(Fetched {
                    build: Build {
                        id: pointer.build.clone(),
                        channel,
                    },
                    build_timestamp: pointer.build_timestamp,
                    notes: None,
                    archive: self.archive.clone(),
                })
            }
        }

        struct TransportCheckedPlatform {
            gh_authenticated: bool,
        }
        impl crate::stale::Manager for TransportCheckedPlatform {
            fn plist(&self, file: &Path) -> Result<serde_json::Value> {
                bail!("{}: no launch agents here", file.display())
            }
            fn unload(&self, _: &str, _: &Path, _: &crate::stale::Command) -> Result<()> {
                unreachable!()
            }
        }
        impl Platform for TransportCheckedPlatform {
            fn verify_signature(&self, _: &Path) -> Result<()> {
                Ok(())
            }
            fn verify_updater_transport(&self, bundle: &Path, build: &BuildId) -> Result<()> {
                verify_bundled_updater_transport(bundle, build, || self.gh_authenticated)
            }
            fn running(&self, _: &Path) -> Result<Vec<u32>> {
                Ok(Vec::new())
            }
            fn launch(&self, _: &Path) -> Result<()> {
                unreachable!()
            }
            fn launch_check(&self, _: &Path) -> Result<()> {
                unreachable!()
            }
            fn alive(&self, _: u32, _: &Path) -> bool {
                false
            }
            fn kill(&self, _: u32) {}
            fn ensure_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
                Ok(())
            }
            fn start_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
                Ok(())
            }
            fn migrating(&self, _: &Paths) -> Option<String> {
                None
            }
            fn ensure_installer_agent(&self, _: &Paths) -> Result<()> {
                Ok(())
            }
            fn remove_installer_agent(&self, _: &Paths) -> Result<()> {
                Ok(())
            }
        }

        fn build_bundle_archive(installer_script: &str) -> Vec<u8> {
            let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let bundle_dir = if cfg!(target_os = "macos") {
                "River Pilot.app"
            } else {
                "River Pilot"
            };
            let meta_path = if cfg!(target_os = "macos") {
                format!("{bundle_dir}/Contents/Info.plist")
            } else {
                format!("{bundle_dir}/bundle.json")
            };
            let meta_bytes = if cfg!(target_os = "macos") {
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{}</string><key>RiverPilotBuildID</key><string>261001-aaaaaaaa</string></dict></plist>",
                    bundle::bundle_id()
                )
            } else {
                format!(
                    r#"{{"CFBundleIdentifier":"{}","RiverPilotBuildID":"261001-aaaaaaaa"}}"#,
                    bundle::bundle_id()
                )
            };
            let exe_rel = if cfg!(target_os = "macos") {
                format!(
                    "{bundle_dir}/Contents/MacOS/{}",
                    crate::flavor::current().executable_name
                )
            } else {
                format!("{bundle_dir}/{}", crate::flavor::current().executable_name)
            };
            let installer_rel = if cfg!(target_os = "macos") {
                format!(
                    "{bundle_dir}/Contents/MacOS/{}",
                    crate::flavor::current().installer_name
                )
            } else {
                format!("{bundle_dir}/{}", crate::flavor::current().installer_name)
            };
            for (path, bytes, mode) in [
                (meta_path, meta_bytes.into_bytes(), 0o644u32),
                (exe_rel, b"#!/bin/sh\n".to_vec(), 0o755u32),
                (
                    installer_rel,
                    installer_script.as_bytes().to_vec(),
                    0o755u32,
                ),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(mode);
                header.set_cksum();
                tar.append_data(&mut header, path, bytes.as_slice())
                    .unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap()
        }

        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_path_buf());
        let app = root.path().join("River Pilot.app");
        fs_err::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs_err::write(app.join("Contents/MacOS/river-pilot"), b"app").unwrap();
        let state = State {
            app: Some(app),
            installed: Some(Build {
                id: BuildId::parse("261002-bbbbbbbb").unwrap(),
                channel: Channel::Release,
            }),
            channel: Some(Channel::Release),
            ..State::default()
        };
        crate::state::write_json(&paths.state(), &state).unwrap();

        let legacy_source = LegacyBundleSource {
            archive: build_bundle_archive("#!/bin/sh\nif [ \"$1\" = supports ]; then exit 1; fi\n"),
        };
        let back_id = BuildId::parse("261001-aaaaaaaa").unwrap();

        // Without authenticated `gh`, Go Back to a legacy bundle is refused
        // and leaves nothing staged and no dangling go_back confirmation.
        let err = stage_from(
            &paths,
            &TransportCheckedPlatform {
                gh_authenticated: false,
            },
            &legacy_source,
            Some(Channel::Release),
            Mode::Back(back_id.clone()),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("gh auth login"), "{err:#}");
        let saved = crate::state::read(&paths).unwrap();
        assert_eq!(saved.staged, None);
        assert_eq!(saved.go_back, None);

        // With authenticated `gh`, Go Back succeeds; and a direct-HTTPS bundle
        // succeeds even without `gh`.
        stage_from(
            &paths,
            &TransportCheckedPlatform {
                gh_authenticated: true,
            },
            &legacy_source,
            Some(Channel::Release),
            Mode::Back(back_id.clone()),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            crate::state::read(&paths)
                .unwrap()
                .staged
                .map(|s| s.build.id),
            Some(back_id.clone())
        );
        let https_bundle = root.path().join("https-bundle");
        let https_installer = bundle::installer(&https_bundle);
        fs_err::create_dir_all(https_installer.parent().unwrap()).unwrap();
        fs_err::write(
            &https_installer,
            "#!/bin/sh\n[ \"$1\" = supports ] && [ \"$2\" = direct-https ]\n",
        )
        .unwrap();
        fs_err::set_permissions(&https_installer, std::fs::Permissions::from_mode(0o755)).unwrap();
        verify_bundled_updater_transport(&https_bundle, &back_id, || {
            panic!("direct-https bundle must not probe gh")
        })
        .unwrap();

        // It does not say it updates renamed copies, so a copy refuses it.
        let error = verify_bundled_instance_updates(&https_bundle, &back_id).unwrap_err();
        assert!(format!("{error:#}").contains("renamed copy"), "{error:#}");
        fs_err::write(
            &https_installer,
            "#!/bin/sh\n[ \"$1\" = supports ] && [ \"$2\" = instance-home ]\n",
        )
        .unwrap();
        verify_bundled_instance_updates(&https_bundle, &back_id).unwrap();
    }

    /// The setting never undoes a pin set by hand, even one set after it
    /// last looked: its `enable` and `disable` check under the lock.
    #[test]
    fn the_setting_leaves_a_pin_set_by_hand_under_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        let agents = Agents::default();
        set_disabled_from(&paths, &agents, Target::App, true, false, &source).unwrap();
        let before = agents.0.borrow().len();
        set_disabled_from(&paths, &agents, Target::App, false, true, &source).unwrap();
        set_disabled_from(&paths, &agents, Target::App, true, true, &source).unwrap();
        assert_eq!(agents.0.borrow().len(), before, "no agent was touched");
        let state = crate::state::read(&paths).unwrap();
        assert!(state.disabled && !state.disabled_by_setting);
        // An `enable` by hand still lifts it.
        set_disabled_from(&paths, &agents, Target::App, false, false, &source).unwrap();
        assert!(!crate::state::read(&paths).unwrap().disabled);
    }

    /// Enabling updates on a machine that never had the agent's installer
    /// puts it in place before scheduling the agent.
    #[test]
    fn enabling_updates_puts_the_agents_installer_in_place() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        set_disabled_from(
            &paths,
            &Agents::default(),
            Target::App,
            false,
            false,
            &source,
        )
        .unwrap();
        assert_eq!(fs_err::read(paths.installer()).unwrap(), b"installer");
    }

    #[test]
    fn package_managed_bundle_is_refused_by_adopt_and_ensure_ours_and_left_alone_by_heal() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let source = bundled_installer(root.path());
        let app = root.path().join("river-pilot");
        if cfg!(target_os = "macos") {
            fs_err::create_dir_all(app.join("Contents")).unwrap();
            fs_err::write(
                app.join("Contents/Info.plist"),
                "<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>ai.river.pilot</string>\n\t<key>RiverPilotBuildID</key>\n\t<string>261205-deadbeef</string>\n\t<key>RiverPilotPackageManager</key>\n\t<string>deb</string>\n</dict>",
            )
            .unwrap();
        } else {
            fs_err::create_dir_all(&app).unwrap();
            fs_err::write(
                app.join(bundle::LINUX_INFO),
                r#"{"CFBundleIdentifier":"ai.river.pilot","RiverPilotBuildID":"261205-deadbeef","RiverPilotPackageManager":"deb"}"#,
            )
            .unwrap();
        }

        let err = ensure_ours(&app).unwrap_err();
        assert!(
            format!("{err:#}").contains("system package manager (deb)"),
            "{err:#}"
        );

        let agents = Agents::default();
        let adopt_err = adopt_from(
            &paths,
            &agents,
            &app,
            Some(Channel::Release),
            "0.0.0+261205-deadbeef",
            &source,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{adopt_err:#}").contains("system package manager (deb)"),
            "{adopt_err:#}"
        );
        assert!(
            agents.0.borrow().is_empty(),
            "adopt must not touch service managers for package-managed installs"
        );
        assert!(
            !paths.state().exists(),
            "adopt must not write state for package-managed installs"
        );

        // If an older installer state still points at this path, heal leaves it
        // alone without erroring or contacting any release source.
        struct PanicSource;
        impl Source for PanicSource {
            fn pointer(&self, _: Channel) -> Result<release::Pointer> {
                panic!("heal must not contact GitHub for a package-managed bundle")
            }
            fn compare(&self, _: &str, _: &str) -> Result<String> {
                panic!("heal must not compare commits for a package-managed bundle")
            }
            fn fetch(
                &self,
                _: &release::Pointer,
                _: Channel,
                _: &Path,
                _: &mut dyn FnMut(Event),
            ) -> Result<Fetched> {
                panic!("heal must not download archives for a package-managed bundle")
            }
        }
        crate::state::write_json(
            &paths.state(),
            &State {
                app: Some(app.clone()),
                ..State::default()
            },
        )
        .unwrap();
        heal_from(&paths, &agents, &PanicSource).unwrap();

        // Even with an overdue in-flight transaction and a staged rollback bundle,
        // settle() and heal_from() must leave a package-managed bundle and its
        // marker untouched instead of rolling back over it.
        let old_id = BuildId::parse("261204-11111111").unwrap();
        let new_id = BuildId::parse("261205-deadbeef").unwrap();
        let staging = paths.staging(&app);
        if cfg!(target_os = "macos") {
            fs_err::create_dir_all(staging.join("Contents")).unwrap();
            fs_err::write(
                staging.join("Contents/Info.plist"),
                "<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>ai.river.pilot</string>\n\t<key>RiverPilotBuildID</key>\n\t<string>261204-11111111</string>\n</dict>",
            )
            .unwrap();
        } else {
            fs_err::create_dir_all(&staging).unwrap();
            fs_err::write(
                staging.join(bundle::LINUX_INFO),
                r#"{"CFBundleIdentifier":"ai.river.pilot","RiverPilotBuildID":"261204-11111111"}"#,
            )
            .unwrap();
        }
        crate::state::write_json(
            &paths.state(),
            &State {
                app: Some(app.clone()),
                transaction: Some(Transaction {
                    from: Build {
                        id: old_id,
                        channel: Channel::Release,
                    },
                    to: Build {
                        id: new_id.clone(),
                        channel: Channel::Release,
                    },
                    swapped_at: 1,
                    supervised: true,
                }),
                ..State::default()
            },
        )
        .unwrap();
        heal_from(&paths, &agents, &PanicSource).unwrap();
        assert_eq!(bundle::installed(&app).as_ref(), Some(&new_id));
        assert_eq!(bundle::package_manager(&app).as_deref(), Some("deb"));
    }
}
