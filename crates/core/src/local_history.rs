//! Settings → Privacy's "Delete all local history" and "Full reset" ([`Scope`]).
//! "Delete all local history": this machine's threads,
//! their transcripts and search index, captured output, attachments, Daily,
//! memory, River Pilot's archive files and every copy of the store River Pilot set aside
//! go, at the daemon's next start.
//!
//! Its invariants, which every change here keeps:
//!
//! - **One owner.** Only the daemon that owns the data directory, its socket
//!   bound and the store's lock held, writes the record (the marker). A
//!   daemon refused beside a running one touches nothing of it.
//! - **One record.** At most one deletion is recorded at a time: asking while
//!   one is unfinished answers with its id, and Retry goes on with it.
//! - **Phases only move forward:** requested, moved, copied, then done (the
//!   marker gone, a receipt left). A failure is noted on the record without
//!   changing its phase.
//! - **The old store stays live until the swap.** The new store is built and
//!   checked beside it, with what is kept; nothing is deleted before the new
//!   store, already holding what is kept, takes its place.
//! - **The window only renders the record**, the one of the daemon it is
//!   bound to, whose data directory the record names; it infers nothing.
//! - **Only River Pilot's own paths.** A reset or rollback only ever changes paths
//!   whose canonical form lies under a River Pilot root, and never through a link:
//!   every removal, rename, directory made and copy goes through
//!   `crate::reset_fs`, and clippy refuses any other here.
//! - **Never through a link.** Each directory a deletion clears (the data
//!   directory, a full reset's settings directory) is resolved once, and a
//!   full reset refuses a settings directory that is `/`, the home
//!   directory or an ancestor of it, or that holds or lies in the data
//!   directory. Entries are removed by what they are themselves
//!   (`symlink_metadata`): a link goes as a link, never what it points at
//!   (`std::fs::remove_dir_all` does not follow links either). Every entry a
//!   full reset removes lies, by its canonical parent, in its resolved root.
//! - **Settings go last.** A full reset clears the settings directory only
//!   once all else is done, so a start that resumes it still reads where
//!   the archive folder is.
//!
//! Every removal goes through `crate::reset_fs::remove_owned`, which
//! holds the rules of "never through a link"; clippy denies any other here.
//!
//! `request` writes a marker in the data directory, answers, and then has
//! the daemon stop the way SIGTERM stops it, every session and tool process
//! ended, and exit with [`RESTART_STATUS`] for its supervisor to start it
//! again. A daemon nothing starts again (one run by hand) is started again by
//! the window, which waits for the deletion. The next start deletes in
//! phases the marker records, so a start that stops part way resumes exactly
//! where it was and never touches what was written after:
//!
//! 1. *Requested*, before the legacy store is adopted and before the store
//!    opens ([`prepare`]): what an earlier, stopped start set aside goes
//!    back; then the new store is built in `history-new/`, empty of history,
//!    with what is kept (`KEPT`) copied in from the live store and checked.
//!    The live store stays live if this fails, with nothing deleted. Then
//!    the database with its sidecars, the history trees and files, and the
//!    copies of the store River Pilot set aside are renamed into
//!    `history-deleted/<id>/`, all or none: one that cannot be moved puts
//!    the rest back, and the store opens as it was, to try again. A partly
//!    moved set is only ever finished or put back, and no new database opens
//!    beside the old one's sidecars. The legacy Mac store's copies of the
//!    same are removed too, under its own lock.
//! 2. *Moved*: the new store takes the old one's place, already holding
//!    what is kept, and opens. No store ever serves without it.
//! 3. *Copied*: the old data in `history-deleted/` is removed, and the archive
//!    folders' thread directories and Markdown exports of threads and
//!    documents this store no longer has. Each can be tried again at a later
//!    start without touching anything written since; the marker goes, with
//!    a receipt left, once all of it, the legacy store's included, is done.
//!
//! There is only ever one deletion. Whatever stops a start part way is
//! recorded in its marker (`error`), which [`status`] reports and every start
//! tries again; [`retry`] starts one at once.
//!
//! Kept: settings and providers (the config directory), sign-ins (their own
//! files in the data directory), this host's id
//! (`remote-control-host-id`), the phone pairings (`paired_phones`, and the
//! key phones pin), the store's own settings (`search_settings`, `welcome`)
//! and the records that keep a legacy store from being copied in again.
//!
//! Linked hosts: the new store starts a new change-log generation, so at
//! their next sync with this host they take a whole snapshot of it and drop
//! their copies of the threads it no longer has (`Store::replica_retain`);
//! their own threads stay with them and come back here the same way. That is
//! the one behaviour still waiting on the owner's word, and the window's
//! confirmation says it (`LINKED_HOSTS` in `DeleteHistoryDialog.tsx`).

#![deny(clippy::disallowed_methods)]

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use crate::reset_fs::{
    Owned, copy_owned, create_dir_owned, home, read_dir_owned, remove_owned, rename_owned,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::{app::Core, store::Store};

/// The request, in the data directory, until every deletion is done.
pub const MARKER: &str = "delete-local-history.json";

/// History-only deletion record written ONLY when hosted team sharing has
/// server-side state (`needs_server_clear()`), so pre-team-sharing rollback
/// binaries (`daeeaeb268d`) ignore it during `prepare`, reach `Store::open`,
/// and fail closed on `threads.sqlite` `user_version = 8`. Pure OSS daemons
/// keep writing [`MARKER`] unchanged.
pub const HOSTED_HISTORY_MARKER: &str = "local-history.delete-hosted.json";

/// A full reset's record, a file of its own: a daemon from before full
/// resets does not know it, and so never takes one for a deletion of
/// history. This daemon only ever records one of the two; a deletion of
/// history an older River Pilot records beside a full reset waits on it, and goes
/// with it.
pub const RESET_MARKER: &str = "full-reset.json";

/// The file `marker`'s record is kept in.
fn marker_file_for(marker: &Marker) -> &'static str {
    match marker.scope {
        Scope::History if marker.hosted_team => HOSTED_HISTORY_MARKER,
        Scope::History => MARKER,
        Scope::Everything => RESET_MARKER,
    }
}

/// What the last finished deletion was, so a window that lost the answer
/// can tell its request was carried out.
pub const RECEIPT: &str = "local-history-deleted.json";

/// Where the old data waits, under the request's id, until it is removed.
const ASIDE: &str = "history-deleted";

/// Where the new store is built, under the request's id, before it takes
/// the old one's place.
const STAGED: &str = "history-new";

/// This host's id, which the new store keeps.
const HOST_ID: &str = "remote-control-host-id";

/// The database and its sidecars.
const DATABASE: [&str; 3] = ["threads.sqlite", "threads.sqlite-wal", "threads.sqlite-shm"];

/// The trees in the data directory that hold history: captured tool output,
/// attachments, Daily, memory and its agent's working directory, the copies
/// of linked hosts' rows, the simulator tool's screenshots, and the boards
/// and exports older builds left. The
/// archive kept there is cleared like any archive folder, keeping what is
/// not River Pilot's (`remove_archives`).
pub const TREES: &[&str] = &[
    "captures",
    "attachments",
    "daily",
    "memory",
    "memory-agent",
    "peers",
    "simulator",
    "boards",
    "exports",
];

/// Files in the data directory that hold history: web search's daily counts
/// per thread, the merged-worktree cleanup's record of thread titles and
/// workspaces, the legacy edit journal older builds left for removed Notion
/// connector edits, and the record of which threads (and windows) the simulators
/// River Pilot booted are for: once it goes, River Pilot shuts none of them down on its
/// own.
pub const FILES: &[&str] = &[
    "web-search-usage.json",
    "merged-worktree-cleanup.json",
    "assistant-notion-edits.jsonl",
    crate::simulator::lifecycle::OWNED_FILE,
];

/// Entries in the data directory, by name, that are history: worktree
/// intents of threads (`worktree-<id>.json`), the copies of the store River Pilot
/// set aside when it restored a snapshot (`replaced-…`), copied in the Mac
/// app's store (`before-mac-move-…`), or was copying it (`.mac-copy`), a
/// snapshot restore's staging (`restoring-…`), and the temporary of any of
/// these files a write left part way.
fn history_entry(name: &str) -> bool {
    fn stem(file: &str) -> &str {
        file.rsplit_once('.').map_or(file, |(stem, _)| stem)
    }
    DATABASE.contains(&name)
        || name == crate::store::BOOT_STATE_FILE
        || TREES.contains(&name)
        || FILES.contains(&name)
        || (name.starts_with("worktree-") && name.ends_with(".json"))
        || name.starts_with("replaced-")
        || name.starts_with("before-mac-move-")
        || name.starts_with("restoring-")
        || name == ".mac-copy"
        || temporary_stem(name).is_some_and(|written| {
            written.starts_with("worktree-")
                || written == crate::store::BOOT_STATE_FILE
                || FILES.iter().any(|file| stem(file) == written)
        })
}

/// The stem of the file a temporary stands in for while it is written
/// (`records::atomic_write`, `private_file::write`): `<stem>.<uuid>.tmp` for
/// `<stem>.<extension>`.
fn temporary_stem(name: &str) -> Option<&str> {
    let (stem, id) = name.strip_suffix(".tmp")?.rsplit_once('.')?;
    uuid::Uuid::parse_str(id).ok().map(|_| stem)
}

/// What the legacy Mac store directory holds of history. Its identity,
/// sign-in and records (`moved-to-river-pilot-daemon.txt`, `store-retired.txt`),
/// and the window's own files, stay.
fn legacy_history_entry(name: &str) -> bool {
    DATABASE.contains(&name)
        || name == crate::store::BOOT_STATE_FILE
        || matches!(
            name,
            "archive" | "attachments" | "captures" | "daily" | "exports"
        )
        || (name.starts_with("worktree-") && name.ends_with(".json"))
}

/// The old database's tables that are kept: phone pairings and the store's
/// own settings. None of them is replicated (`log::LOCAL`).
const KEPT: &[&str] = &[
    "paired_phones",
    "phone_direct_revocations",
    "search_settings",
    "welcome",
];

/// Whether `name`, in the data directory, is what a full reset removes
/// besides history: one of [`RESET_FILES`], or the temporary a write of one
/// left part way (`<stem>.<uuid>.tmp`).
fn reset_entry(name: &str) -> bool {
    fn stem(file: &str) -> &str {
        file.rsplit_once('.').map_or(file, |(stem, _)| stem)
    }
    RESET_FILES.contains(&name)
        || temporary_stem(name)
            .is_some_and(|written| RESET_FILES.iter().any(|file| stem(file) == written))
}

/// What a full reset removes from the legacy Mac store's directory besides
/// history: its copy of the ChatGPT session (nothing to revoke) and of this
/// host's identity, and the temporaries of writes of them. Its sign-ins,
/// which this daemon cannot revoke, stay with the app that holds them, and
/// so do its records of the move, so it is never adopted again.
fn legacy_reset_entry(name: &str) -> bool {
    const LEGACY: &[&str] = &["chatgpt-session.json", "remote-control-host-id"];
    fn stem(file: &str) -> &str {
        file.rsplit_once('.').map_or(file, |(stem, _)| stem)
    }
    LEGACY.contains(&name)
        || temporary_stem(name)
            .is_some_and(|written| LEGACY.iter().any(|file| stem(file) == written))
}

/// The tables a deletion of `scope` keeps: none for a full reset.
fn kept(scope: Scope) -> &'static [&'static str] {
    match scope {
        Scope::History => KEPT,
        Scope::Everything => &[],
    }
}

/// What a full reset removes from the data directory besides history, once
/// the new store serves: the connection key and the phones' TLS key (every
/// phone pairs again), the phones' notice that the move turned relays on,
/// every sign-in, any legacy connector token or permission files older
/// builds left, web search's key, the telemetry exporter's place, the model
/// listing kept across
/// starts (`saved_listing`), the last fold of each foldable simulator
/// (`simulator::FOLD_FILE`), and per-device simulator agent consent
/// (`simulator::permissions::CONSENT_FILE`). The host's identity is replaced
/// with the new store, at the swap.
const RESET_FILES: &[&str] = &[
    crate::iroh_key::FILE,
    crate::iroh_key::HOST_FILE,
    "phone-tls-key.der",
    crate::phones::NOTICE_FILE,
    crate::phones::DUPLICATE_KEY_FILE,
    "chatgpt-session.json",
    "sign-ins",
    "assistant-google-token.json",
    "assistant-google-client.json",
    "assistant-slack-token.json",
    "assistant-notion-token.json",
    "assistant-notion-permission.json",
    "web-search-key",
    "telemetry-cursor.json",
    crate::saved_listing::FILE,
    crate::migrate::MOVED_ID,
    crate::simulator::FOLD_FILE,
    crate::simulator::permissions::CONSENT_FILE,
];

/// How long the daemon waits after answering before it stops, so the answer
/// reaches the window first.
pub const RESTART_DELAY: Duration = Duration::from_millis(750);

/// The status the daemon exits with to be started again: every supervisor
/// restarts a daemon that exits with a failure (launchd's `KeepAlive`
/// `SuccessfulExit = false`, systemd's `Restart=always`, the restart loop).
/// `EX_TEMPFAIL`. The daemon gets there through its ordinary stop, which
/// ends every command and tool it ran, never by exiting or starting again in
/// place.
pub const RESTART_STATUS: u8 = 75;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Phase {
    #[default]
    Requested,
    Moved,
    Copied,
}

/// What a deletion covers: this machine's history ("Delete all local
/// history"), or everything ("Full reset"): history, and with it settings,
/// providers, sign-ins (revoked first, `revoke_sign_ins`), legacy connector
/// files older builds left, Privacy choices, this host's identity and every
/// phone pairing, for a first run.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Scope {
    #[default]
    History,
    Everything,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Marker {
    /// The window's id for the request, which the receipt repeats.
    id: String,
    requested_at: String,
    #[serde(default)]
    phase: Phase,
    #[serde(default)]
    scope: Scope,
    /// The settings directory a full reset clears, the daemon's when it was
    /// asked (`config::directory`), as it resolved then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<PathBuf>,
    /// A full reset recorded before its sign-ins are revoked: until they
    /// are, no start deletes anything, and Retry revokes them and goes on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    revoking: bool,
    /// When true, this history deletion was recorded with hosted team-sharing
    /// server state present and lives in [`HOSTED_HISTORY_MARKER`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hosted_team: bool,
    /// Why the last start could not finish it. It is tried again at every
    /// start, and at once on `retry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// When it failed: each start that fails again says so anew.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_at: Option<String>,
}

/// Held across every read, change and write of the marker, so that two
/// requests at once record one deletion.
static MARKER_LOCK: parking_lot::Mutex<()> = parking_lot::const_mutex(());

/// Why this process could not finish a deletion it recorded, as the
/// message and when, by the deletion's id: the record says so even when the
/// marker could not be written. Each deletion's is its own: one's failure
/// never stands in for another's, nor does one's retry clear another's, as
/// when several data directories' deletions run in one process (the tests).
pub(crate) static FAILED: parking_lot::Mutex<BTreeMap<String, (String, String)>> =
    parking_lot::const_mutex(BTreeMap::new());

/// Asks for this machine's history to be deleted, under the window's `id`,
/// and answers with the id of the deletion that carries it out. There is
/// only ever one: while one is recorded and not done, a request starts no
/// other, and answers with its id, for the window to follow; `retry` goes on
/// with it. Otherwise the marker is written and, once the answer has had time
/// to reach the window, the daemon starts again, when [`prepare`] deletes.
pub(crate) fn request(core: &Core, id: &str) -> Result<String> {
    let (recorded, fresh) = record(&core.state.root, id, Scope::History, None)?;
    if fresh {
        restart(core);
    }
    Ok(recorded)
}

/// Held across a request's admission, revocation included: one at a time,
/// whatever its scope.
static ADMISSION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the window's "delete" (`delete_local_history`) and "Full reset"
/// (`full_reset`) ask: checks the request, then, one request at a time,
/// follows a deletion already recorded with no side effect, or records the
/// new one. A full reset is recorded before anything is revoked, so a reset
/// that revokes is always a reset recorded; its sign-ins are then revoked
/// ([`revoke_sign_ins`]) and the record says so, and only then does the
/// daemon start again to delete. One whose revocation did not finish
/// deletes nothing at any start until Retry revokes them ([`retry`]).
pub async fn admit(core: &Core, id: &str, scope: Scope) -> Result<String> {
    uuid::Uuid::parse_str(id).context("the request's id must be a UUID")?;
    let _admitting = ADMISSION.lock().await;
    let root = &core.state.root;
    if let Some(marker) = read_marker(root)? {
        return Ok(marker.id);
    }
    // River Pilot's settings directory, checked before anything is written there.
    // A full reset clears it, so it may not hold or lie in the data
    // directory, nor be every app's settings folder.
    let settings = if scope == Scope::Everything {
        let settings = settings_directory(root)?;
        Some(settings_root(&settings, root, home().as_deref())?)
    } else {
        None
    };
    // Tab suggestions were made from the history being deleted.
    core.state.previews.clear();
    // Fence new share uploads while history deletion/reset is checked, recorded, and revoked.
    let _share_fence = crate::artifact_shares::enter_clearing_fence(core);
    let _team_share_fence = crate::team_sharing::enter_clearing_fence(core);
    let has_shares = crate::artifact_shares::has_unrevoked_shares(core)?;
    if scope == Scope::History && !has_shares {
        return request(core, id);
    }
    let (recorded, fresh) = record_with_revoking(
        root,
        id,
        scope,
        settings.map(|owned| owned.path().to_owned()),
        scope == Scope::Everything || has_shares,
    )?;
    if fresh {
        if let Err(error) = crate::artifact_shares::revoke_all_shares(core).await {
            let _marker = MARKER_LOCK.lock();
            if let Ok(Some(mut marker)) = read_marker(root)
                && marker.id == recorded
            {
                marker.revoking = true;
                marker.error = Some(format!(
                    "Revoking shared artifacts did not finish: {error:#}"
                ));
                note_error_held(root, &marker);
            }
            return Err(error);
        }
        if scope == Scope::Everything {
            crate::team_sharing::clear_hosted_directory_for_reset(core).await;
            revoke_sign_ins(core).await;
        }
        revoked(root, &recorded)?;
        restart(core);
    }
    Ok(recorded)
}

/// Records that the full reset `id` revoked its sign-ins. A record that
/// cannot be written says why, for Retry.
pub(crate) fn revoked(root: &Path, id: &str) -> Result<()> {
    let _marker = MARKER_LOCK.lock();
    let mut marker = read_marker(root)?.context("No full reset is waiting")?;
    ensure!(marker.id == id, "Another deletion is waiting");
    marker.revoking = false;
    if let Err(error) = write_marker(root, &marker) {
        marker.revoking = true;
        marker.error = Some(format!(
            "Recording that every provider was signed out: {error:#}"
        ));
        note_error_held(root, &marker);
        return Err(error);
    }
    Ok(())
}

/// River Pilot's settings directory (`config::directory`), made if it is not there
/// yet, so that a full reset resolves it, and clears whatever is written to
/// it before the reset is done.
fn settings_directory(root: &Path) -> Result<PathBuf> {
    #[cfg(test)]
    let directory = TEST_SETTINGS
        .lock()
        .iter()
        .find(|(data, _)| data == root)
        .map(|(_, settings)| settings.clone())
        .context(
            "a test resets a settings folder of its own (`local_history::settings_for_test`), \
             never the process's, which other tests write meanwhile",
        )?;
    #[cfg(not(test))]
    let directory = {
        let _ = root;
        crate::config::directory()
    };
    crate::reset_fs::make_root(&directory)?;
    Ok(directory)
}

/// Tests: each data directory's own settings folder, as a reset finds it
/// (`settings_directory`). A reset holds the folder it writes for every
/// thread (`config::ResetScope`), and the process's own is written by
/// other tests meanwhile, so a test's reset never takes that one.
#[cfg(test)]
static TEST_SETTINGS: parking_lot::Mutex<Vec<(PathBuf, PathBuf)>> =
    parking_lot::Mutex::new(Vec::new());

/// Tests: `core`'s resets take `settings` as River Pilot's settings folder.
#[cfg(test)]
pub(crate) fn settings_for_test(core: &Core, settings: &Path) {
    TEST_SETTINGS
        .lock()
        .push((core.state.root.clone(), settings.to_path_buf()));
}

/// `settings`, River Pilot's settings directory, resolved once: refused as any
/// directory [`Owned::resolve`] refuses, and when it holds or lies in the
/// data directory `root`.
fn settings_root(settings: &Path, root: &Path, home: Option<&Path>) -> Result<Owned> {
    let resolved = Owned::resolve(settings, home)?;
    let data = fs_err::canonicalize(root)?;
    // The directory every app keeps its settings in is not River Pilot's own.
    let shared = home
        .map(|home| home.join(".config"))
        .into_iter()
        .chain(std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .filter_map(|path| fs_err::canonicalize(path).ok())
        .any(|shared| shared == resolved.path());
    ensure!(
        !shared && !data.starts_with(resolved.path()) && !resolved.path().starts_with(&data),
        "{} is not a settings directory a full reset may clear (it resolves to {})",
        settings.display(),
        resolved.path().display()
    );
    Ok(resolved)
}

/// Once a full reset is recorded: revokes every provider sign-in that can be
/// revoked, at its server, as its sign-out revokes it, and ends them in this
/// process. Nothing here removes a file: the reset removes every sign-in,
/// token and key at the next start, through `remove_owned`. The ChatGPT
/// session and web search's key have nothing to revoke. One that fails is
/// warned of.
#[deny(clippy::disallowed_methods)]
pub async fn revoke_sign_ins(core: &Core) {
    let state = &core.state;
    state.sign_ins.revoke_all_for_reset().await;
}

/// Goes on with the deletion recorded after it failed: a full reset whose
/// sign-ins were not all revoked revokes them first; then the daemon starts
/// again, when [`prepare`] goes on from where it stopped. A deletion that is
/// done but whose receipt cannot be read has its receipt written again.
pub async fn retry(core: &Core) -> Result<()> {
    let root = &core.state.root;
    let (revoking_sign_ins, revoking_shares) = {
        let _marker = MARKER_LOCK.lock();
        match read_marker(root)? {
            // Every full reset revokes again on Retry: revoking twice is no
            // harm, and a record that could not say so is no excuse.
            Some(marker) => {
                let sign_ins = marker.scope == Scope::Everything;
                let shares = marker.revoking || sign_ins;
                (sign_ins, shares)
            }
            None => {
                // Done, its marker gone, but its receipt unreadable: nothing
                // of the deletion is left to do, and a readable receipt takes
                // the place of the one that is not, under an id of its own,
                // for the window to clear for once.
                if read_receipt(root).is_err() {
                    warn!(
                        "the receipt of the last deletion of local history is unreadable; writing it again"
                    );
                    return write_receipt(root, &uuid::Uuid::new_v4().to_string(), Scope::History);
                }
                bail!("No deletion of local history is waiting");
            }
        }
    };
    let _share_fence = crate::artifact_shares::enter_clearing_fence(core);
    let _team_share_fence = crate::team_sharing::enter_clearing_fence(core);
    if (revoking_shares || crate::artifact_shares::has_unrevoked_shares(core)?)
        && let Err(error) = crate::artifact_shares::revoke_all_shares(core).await
    {
        let _marker = MARKER_LOCK.lock();
        if let Ok(Some(mut marker)) = read_marker(root) {
            marker.revoking = true;
            marker.error = Some(format!(
                "Revoking shared artifacts did not finish: {error:#}"
            ));
            note_error_held(root, &marker);
        }
        return Err(error);
    }
    if revoking_sign_ins {
        crate::team_sharing::clear_hosted_directory_for_reset(core).await;
        revoke_sign_ins(core).await;
    }
    {
        let _marker = MARKER_LOCK.lock();
        let mut marker = read_marker(root)?.context("No deletion of local history is waiting")?;
        marker.error = None;
        marker.failed_at = None;
        marker.revoking = false;
        write_marker(root, &marker)?;
        FAILED.lock().remove(&marker.id);
    }
    restart(core);
    Ok(())
}

fn restart(core: &Core) {
    info!("local history is deleted when the daemon starts again; restarting");
    let core = core.clone();
    core.runtime().clone().spawn(async move {
        tokio::time::sleep(RESTART_DELAY).await;
        core.state.restart.notify_one();
    });
}

/// Records the request `id`, as [`request`] says: the id of the deletion
/// that carries it out, and whether that is a new one.
pub(crate) fn record(
    root: &Path,
    id: &str,
    scope: Scope,
    settings: Option<PathBuf>,
) -> Result<(String, bool)> {
    record_with_revoking(root, id, scope, settings, scope == Scope::Everything)
}

fn record_with_revoking(
    root: &Path,
    id: &str,
    scope: Scope,
    settings: Option<PathBuf>,
    revoking: bool,
) -> Result<(String, bool)> {
    uuid::Uuid::parse_str(id).context("the request's id must be a UUID")?;
    let _marker = MARKER_LOCK.lock();
    if let Some(marker) = read_marker(root)? {
        return Ok((marker.id, false));
    }
    let hosted_team = scope == Scope::History && crate::team_sharing::needs_server_clear(root)?;
    if hosted_team {
        crate::team_sharing::stamp_active_shares_fence_at(root)?;
    }
    let mut marker = Marker {
        id: id.to_owned(),
        requested_at: chrono::Utc::now().to_rfc3339(),
        phase: Phase::Requested,
        scope,
        settings,
        revoking,
        hosted_team,
        error: None,
        failed_at: None,
    };
    if let Err(error) = write_marker(root, &marker) {
        // Its rename may have published it before the error (the folder's
        // sync failing): a request a window can see never stays without a
        // restart or a failure on its record, its phase as it is.
        if read_marker(root)
            .ok()
            .flatten()
            .is_some_and(|written| written.id == marker.id)
        {
            marker.error = Some(format!("Recording the request: {error:#}"));
            note_error_held(root, &marker);
        }
        return Err(error);
    }
    Ok((id.to_owned(), true))
}

/// The record of this machine's deletion of local history, the one source
/// the window goes by:
///
/// - `none`: none was asked for;
/// - `requested`: asked for, the store not replaced yet: the daemon is about
///   to start again, or is starting;
/// - `deleting`: the store was replaced and the rest is being removed;
/// - `failed`: a start could not finish it, with its `failure` (message, phase, when); the window
///   offers to try again, and every start tries again anyway;
/// - `done`: all of it went.
///
/// `root` is the data directory the record is of, the daemon's: the window
/// acts on a record only from the data directory of the daemon it is bound
/// to (`hub::history_state` in the desktop app).
///
/// `id` is the deletion's, and `serving` says whether the store a daemon
/// serves is the new one, as it is once the swap is done: a window clears
/// what it keeps then. It reads only the data directory, so it says the same whether
/// the daemon or the window reads it, but for a failure this process could
/// not write down.
pub fn status(root: &Path) -> Result<serde_json::Value> {
    if let Some(marker) = read_marker(root)? {
        // The new store serves once the swap is done: in the moved phase the
        // old data is aside and the new store not yet in its place.
        let serving = marker.phase == Phase::Copied;
        let phase = marker.phase;
        let (error, failed_at) = match &marker.error {
            Some(error) => (Some(error.clone()), marker.failed_at.clone()),
            None => FAILED
                .lock()
                .get(&marker.id)
                .map_or((None, None), |(error, at)| {
                    (Some(error.clone()), Some(at.clone()))
                }),
        };
        let state = match (&error, serving) {
            (Some(_), _) => "failed",
            (None, true) => "deleting",
            (None, false) => "requested",
        };
        // `failure`, never `error`: on the control socket a top-level
        // `error` means only that the command failed (`control::call`).
        let failure = error.map(
            |message| serde_json::json!({ "message": message, "phase": phase, "at": failed_at }),
        );
        return Ok(serde_json::json!({
            "state": state,
            "id": marker.id,
            "scope": marker.scope,
            "serving": serving,
            "failure": failure,
            "root": root,
        }));
    }
    Ok(match read_receipt(root) {
        Ok(Some(receipt)) => {
            serde_json::json!({"state": "done", "id": receipt.id, "scope": receipt.scope, "serving": true, "failure": null, "root": root})
        }
        Ok(None) => {
            serde_json::json!({"state": "none", "id": null, "serving": false, "failure": null, "root": root})
        }
        // Never done, nor none: failed, with Retry, which makes it readable
        // again (`retry`).
        Err(error) => serde_json::json!({
            "state": "failed",
            "id": null,
            "serving": false,
            "failure": {
                "message": format!("The deletion record is unreadable: {error:#}"),
                "phase": "done",
                "at": null,
            },
            "root": root,
        }),
    })
}

/// The receipt of the last deletion finished ([`RECEIPT`]).
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    id: String,
    deleted_at: String,
    #[serde(default)]
    scope: Scope,
}

/// The receipt of the last deletion finished, if any: only one that is not
/// there is none, and only one that decodes, its id a deletion's, is one.
fn read_receipt(root: &Path) -> Result<Option<Receipt>> {
    let text = match fs_err::read_to_string(root.join(RECEIPT)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let receipt: Receipt = serde_json::from_str(&text)?;
    uuid::Uuid::parse_str(&receipt.id).context("its id is not a deletion's")?;
    Ok(Some(receipt))
}

/// The id of the full reset the data directory at `root` records: the one
/// asked for and not yet done, else the last deletion finished if that was a
/// full reset. What keeps a record of its own beside the daemon's, as the
/// desktop app's usage analytics does, starts over once for each id, at
/// whichever launch first sees it. A record that cannot be read is an error,
/// not no reset.
pub fn last_full_reset(root: &Path) -> Result<Option<String>> {
    if let Some(marker) = read_marker(root)?
        && marker.scope == Scope::Everything
    {
        return Ok(Some(marker.id));
    }
    Ok(read_receipt(root)?
        .filter(|receipt| receipt.scope == Scope::Everything)
        .map(|receipt| receipt.id))
}

fn write_receipt(root: &Path, id: &str, scope: Scope) -> Result<()> {
    let receipt = Receipt {
        id: id.to_owned(),
        deleted_at: chrono::Utc::now().to_rfc3339(),
        scope,
    };
    write_durably(root, RECEIPT, &serde_json::to_string(&receipt)?)
}

/// Whether the store `conn` holds the record of the copy for request `id`
/// (`copy_kept`).
fn copy_recorded(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
        [format!("local-history-copied:{id}")],
        |row| row.get(0),
    )?)
}

/// Whether a hosted history deletion marker is still waiting to finish (and
/// is not superseded by a full reset), so `threads.sqlite` keeps its v8
/// rollback fence armed across recoverable errors or startup fence syncs.
pub(crate) fn hosted_history_delete_pending(root: &Path) -> bool {
    root.join(HOSTED_HISTORY_MARKER).exists() && !root.join(RESET_MARKER).exists()
}

/// Whether a deletion is waiting for the next start.
pub fn requested(root: &Path) -> bool {
    root.join(MARKER).exists()
        || root.join(HOSTED_HISTORY_MARKER).exists()
        || root.join(RESET_MARKER).exists()
}

/// Records `marker`'s error for the window: in this process, which the
/// record reads, and in the marker, for the next. A start that cannot write
/// it still goes on, and tries again at the next.
fn note_error(root: &Path, marker: &Marker) {
    let _marker = MARKER_LOCK.lock();
    note_error_held(root, marker);
}

/// [`note_error`] for a caller already holding `MARKER_LOCK`.
fn note_error_held(root: &Path, marker: &Marker) {
    let _ = note_error_written(root, marker);
}

/// Records `marker`'s error before a store serves with the deletion still to
/// finish. A full reset also records that it revokes again before it goes
/// on, so a sign-in made while that store serves is revoked, never just
/// removed, and fails, so nothing serves, when that cannot be written.
fn note_error_serving(root: &Path, marker: &mut Marker) -> Result<()> {
    if marker.scope != Scope::Everything {
        note_error(root, marker);
        return Ok(());
    }
    marker.revoking = true;
    let _marker = MARKER_LOCK.lock();
    note_error_written(root, marker)
        .context("recording that the full reset revokes again before it goes on")
}

/// [`note_error_held`], saying whether the marker could be written.
fn note_error_written(root: &Path, marker: &Marker) -> Result<()> {
    let mut marker = marker.clone();
    marker.failed_at = Some(chrono::Utc::now().to_rfc3339());
    if let (Some(error), Some(at)) = (&marker.error, &marker.failed_at) {
        FAILED
            .lock()
            .insert(marker.id.clone(), (error.clone(), at.clone()));
    }
    write_marker(root, &marker).inspect_err(|error| {
        warn!(
            error = format!("{error:#}"),
            "deleting local history: recording why it could not finish"
        );
    })
}

/// Records, against the deletion still to finish, why the daemon stopped on
/// an error (`error`) before it could, when the deletion noted nothing more
/// telling in this process: a start that fails for any reason, a malformed
/// config or a record it could not write, leaves the window a failure to
/// show, with Retry, never a deletion that seems to go on. The record's id
/// and phase stay as they are on disk: the next start goes on from there.
pub fn note_stopped(root: &Path, error: &anyhow::Error) {
    let marker = {
        let _marker = MARKER_LOCK.lock();
        read_marker(root)
    };
    let Ok(Some(mut marker)) = marker else {
        return;
    };
    if FAILED.lock().contains_key(&marker.id) {
        return;
    }
    marker.error = Some(format!(
        "River Pilot's background service stopped before it could finish: {error:#}"
    ));
    note_error(root, &marker);
}

///
/// A full reset's record wins over a deletion of history's beside it (one an
/// older River Pilot on the same store wrote meanwhile): it deletes all that one
/// would, and both records go once it is done.
fn read_marker(root: &Path) -> Result<Option<Marker>> {
    for (file, scope, hosted_team) in [
        (RESET_MARKER, Scope::Everything, false),
        (HOSTED_HISTORY_MARKER, Scope::History, true),
        (MARKER, Scope::History, false),
    ] {
        let text = match fs_err::read_to_string(root.join(file)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let mut marker: Marker =
            serde_json::from_str(&text).context("reading the request to delete local history")?;
        // Its id names the folders it works in: only ever a deletion's.
        uuid::Uuid::parse_str(&marker.id).context("the deletion's id is not a deletion's")?;
        marker.scope = scope;
        marker.hosted_team = hosted_team;
        return Ok(Some(marker));
    }
    Ok(None)
}

/// A deletion (by id) whose data directory cannot be synced once it is done.
#[cfg(test)]
pub(crate) static FAIL_FINAL_SYNC: parking_lot::Mutex<Option<String>> =
    parking_lot::const_mutex(None);

/// Deletions (by id) whose record's write fails once after the record is
/// in place, as its folder's sync failing would, in the phase named.
#[cfg(test)]
pub(crate) static FAIL_AFTER_WRITE: parking_lot::Mutex<Vec<(String, &'static str)>> =
    parking_lot::const_mutex(Vec::new());

/// Deletions (by id) whose record's write fails once, the record not
/// written, as a full disk would, when it moves to the phase named.
#[cfg(test)]
pub(crate) static FAIL_PHASE_WRITE: parking_lot::Mutex<Vec<(String, &'static str)>> =
    parking_lot::const_mutex(Vec::new());

fn write_marker(root: &Path, marker: &Marker) -> Result<()> {
    #[cfg(test)]
    {
        let mut failing = FAIL_PHASE_WRITE.lock();
        let phase = serde_json::to_value(marker.phase)?;
        if let Some(at) = failing
            .iter()
            .position(|(id, at)| *id == marker.id && phase == *at)
        {
            failing.remove(at);
            anyhow::bail!("writing the record: Input/output error (os error 5)");
        }
    }
    let written = write_durably(
        root,
        marker_file_for(marker),
        &serde_json::to_string(marker)?,
    );
    #[cfg(test)]
    if written.is_ok() {
        let mut failing = FAIL_AFTER_WRITE.lock();
        let phase = serde_json::to_value(marker.phase)?;
        if let Some(at) = failing
            .iter()
            .position(|(id, at)| *id == marker.id && phase == *at)
        {
            failing.remove(at);
            anyhow::bail!("syncing the record's folder: Input/output error (os error 5)");
        }
    }
    written
}

fn write_durably(root: &Path, name: &str, text: &str) -> Result<()> {
    let data = Owned::resolve(root, home().as_deref())?;
    let root = data.path();
    // Its own temporary, so that writers never share one, and a reader only
    // ever sees a whole file.
    let temporary = root.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    {
        use std::io::Write;
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    rename_owned(&data, &temporary, &root.join(name))?;
    sync_dir(root)
}

/// A deletion under way: the store is to be opened, then
/// [`Pending::finish`] called on it.
#[derive(Debug)]
pub struct Pending {
    root: PathBuf,
    archive: PathBuf,
    marker: Marker,
    /// Whether the legacy Mac store, if any, lost its history this start.
    legacy_done: bool,
}

/// At start, before the legacy store is adopted and before the store
/// opens: if a deletion was asked for and has not moved the old data yet,
/// moves it, all or none (see the module notes), and removes the legacy
/// Mac store's copies of history (`legacy`, that directory, if any).
/// `archive` is the archive folder. `None` when nothing was asked for, or
/// when the old data could not be moved this time and the store is to open
/// as it is. Fails only when the old data could neither be moved nor put
/// back, when no store may open.
pub fn prepare(root: &Path, archive: &Path, legacy: Option<&Path>) -> Result<Option<Pending>> {
    let Some(mut marker) = read_marker(root)? else {
        return Ok(None);
    };
    // A deletion waits while sign-ins or shared artifacts still need revoking:
    // Retry revokes them and goes on.
    if marker.revoking {
        if marker.error.is_none() {
            marker.error = Some(match marker.scope {
                Scope::Everything => {
                    "Signing out of every provider did not finish. Try again signs out and goes on."
                        .to_owned()
                }
                Scope::History => {
                    "Revoking shared artifacts did not finish. Try again revokes them and goes on."
                        .to_owned()
                }
            });
        }
        note_error(root, &marker);
        return Ok(None);
    }
    let data = Owned::resolve(root, home().as_deref())?;
    // Everything from here on the data directory as it resolves, a link to
    // it never taken for one of its own entries.
    let root = data.path();
    // Durably migrate any legacy `delete-local-history.json` on a store with
    // hosted team state to `local-history.delete-hosted.json` and stamp `v8` on
    // both live and already-staged DBs (covering `Requested` and `Moved`).
    if marker.scope == Scope::History
        && !marker.hosted_team
        && crate::team_sharing::needs_server_clear(root)?
    {
        crate::team_sharing::stamp_active_shares_fence_at(root)?;
        let staged_db = root.join(STAGED).join(&marker.id);
        if staged_db.join(DATABASE[0]).exists() {
            crate::team_sharing::checkpoint_active_shares_fence_at(&staged_db, true)?;
        }
        marker.hosted_team = true;
        write_marker(root, &marker)?;
        remove_owned(&data, &root.join(MARKER))?;
    }
    let staged = root.join(STAGED);
    let aside = root.join(ASIDE).join(&marker.id);
    if marker.phase == Phase::Requested {
        info!(root = %root.display(), "deleting local history");
        // Whatever an earlier start set aside goes back first, so the store
        // the new one is built from is whole.
        if let Err(error) = put_back(&data, root, &aside) {
            marker.error = Some(format!(
                "Putting back what an earlier start set aside: {error:#}"
            ));
            note_error(root, &marker);
            return Err(error.context(
                "deleting local history could not put back what an earlier start set aside",
            ));
        }
        // The new store, with what is kept in it and checked, is built
        // beside the live one, which stays live if this fails: nothing is
        // deleted, and a retry builds it again.
        if let Err(error) = build(
            &data,
            root,
            &staged.join(&marker.id),
            &marker.id,
            marker.scope,
            marker.hosted_team,
        ) {
            warn!(
                error = format!("{error:#}"),
                "deleting local history: building the new store; trying again at the next start"
            );
            let _ = remove_owned(&data, &staged);
            marker.error = Some(format!(
                "Building the new store with what is kept: {error:#}"
            ));
            note_error_serving(root, &mut marker)?;
            return Ok(None);
        }
        let keep_live_db = marker.scope == Scope::History && marker.hosted_team;
        if keep_live_db
            && root.join(DATABASE[0]).exists()
            && let Err(error) = crate::team_sharing::checkpoint_active_shares_fence_at(root, false)
        {
            warn!(
                error = format!("{error:#}"),
                "deleting local history: checkpointing database before move; trying again at the next start"
            );
            let _ = remove_owned(&data, &staged);
            marker.error = Some(format!(
                "Preparing the database before deleting history: {error:#}"
            ));
            note_error_serving(root, &mut marker)?;
            return Ok(None);
        }
        match move_aside(&data, root, &aside, keep_live_db) {
            Ok(()) => {
                marker.phase = Phase::Moved;
                marker.error = None;
                marker.failed_at = None;
                write_marker(root, &marker)?;
            }
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "deleting local history: setting the old data aside; trying again at the next start"
                );
                let _ = remove_owned(&data, &staged);
                if let Err(back) = put_back(&data, root, &aside) {
                    // The old data is partly set aside: no store opens
                    // beside it. The window reads this from the data
                    // directory itself while no daemon answers.
                    marker.error = Some(format!(
                        "Setting the old history aside ({error:#}), then putting it back: {back:#}"
                    ));
                    note_error(root, &marker);
                    return Err(back.context(
                        "deleting local history could neither set the old data aside nor put it back",
                    ));
                }
                marker.error = Some(format!("Setting the old history aside: {error:#}"));
                note_error_serving(root, &mut marker)?;
                return Ok(None);
            }
        }
    }
    if marker.phase == Phase::Moved {
        // The swap: the new store, already holding what is kept, takes the
        // old one's place.
        let built = staged.join(&marker.id).join(DATABASE[0]);
        // A store another River Pilot opened here meanwhile (an older one on the
        // same data directory) goes aside with the old data, its sidecars
        // with it and before it, as in `move_aside`: they never wait in the
        // data directory without it, and the new store never opens beside
        // them.
        let keep_live_db = marker.scope == Scope::History && marker.hosted_team;
        if fs_err::symlink_metadata(&built).is_ok() {
            for name in DATABASE.iter().rev() {
                if keep_live_db && *name == DATABASE[0] {
                    continue;
                }
                let found = root.join(name);
                if fs_err::symlink_metadata(&found).is_ok() {
                    create_dir_owned(&data, &aside)?;
                    rename_owned(&data, &found, &aside.join(format!("since-{name}")))?;
                }
            }
            if keep_live_db {
                let boot = root.join(crate::store::BOOT_STATE_FILE);
                if fs_err::symlink_metadata(&boot).is_ok() {
                    create_dir_owned(&data, &aside)?;
                    rename_owned(
                        &data,
                        &boot,
                        &aside.join(format!("since-{}", crate::store::BOOT_STATE_FILE)),
                    )?;
                }
            }
        }
        let swapped = match rename_owned(&data, &built, &root.join(DATABASE[0])) {
            Ok(()) => sync_dir(root),
            Err(_) if !built.exists() && root.join(DATABASE[0]).exists() => Ok(()),
            Err(error) => Err(error),
        };
        // A full reset's new identity takes the old one's place with it: the
        // new store has no thread naming the old one.
        let swapped = swapped.and_then(|()| {
            let minted = staged.join(&marker.id).join(HOST_ID);
            if marker.scope == Scope::Everything && minted.exists() {
                rename_owned(&data, &minted, &root.join(HOST_ID))?;
                sync_dir(root)?;
            }
            Ok(())
        });
        if let Err(error) = swapped {
            marker.error = Some(format!("Putting the new store in place: {error:#}"));
            note_error(root, &marker);
            return Err(
                error.context("deleting local history could not put the new store in place")
            );
        }
        marker.phase = Phase::Copied;
        write_marker(root, &marker)?;
        let _ = remove_owned(&data, &staged);
    }
    let scope = marker.scope;
    let legacy_done = match legacy
        .map(|legacy| remove_legacy(legacy, scope))
        .unwrap_or(Ok(()))
    {
        Ok(()) => true,
        Err(error) => {
            warn!(
                error = format!("{error:#}"),
                "deleting local history: the Mac app's old store; trying again at the next start"
            );
            false
        }
    };
    Ok(Some(Pending {
        root: root.to_owned(),
        archive: archive.to_owned(),
        marker,
        legacy_done,
    }))
}

/// Builds, in `staged`, the new store for the deletion `id`: empty of
/// history, with this host's id, and with what is kept copied in from the
/// live store in `root` ([`copy_kept`]) and checked against it. Its
/// database is left whole in one file, ready to take the old one's place.
fn build(
    data: &Owned,
    root: &Path,
    staged: &Path,
    id: &str,
    scope: Scope,
    hosted_team: bool,
) -> Result<()> {
    remove_owned(data, staged)?;
    create_dir_owned(data, staged)?;
    // A full reset keeps nothing: the new store mints an identity of its own.
    let host = root.join(HOST_ID);
    if scope == Scope::History && host.exists() {
        copy_owned(data, &host, &staged.join(HOST_ID))?;
    }
    let old = root.join(DATABASE[0]);
    let mut store = Store::open(staged)?;
    if scope == Scope::Everything {
        // The new identity is whole on disk before anything relies on it.
        let minted = staged.join(HOST_ID);
        ensure!(
            !fs_err::read_to_string(&minted)?.trim().is_empty(),
            "the new store has no host id"
        );
        #[cfg(unix)]
        fs_err::File::open(&minted)?.sync_all()?;
        #[cfg(windows)]
        fs_err::OpenOptions::new()
            .write(true)
            .open(&minted)?
            .sync_all()?;
    }
    copy_kept(&mut store.conn, &old, id, scope)?;
    if old.exists() {
        check_kept(&store.conn, &old, scope)?;
    }
    if scope == Scope::History && (hosted_team || crate::team_sharing::needs_server_clear(root)?) {
        crate::team_sharing::stamp_active_shares_fence(&store.conn)?;
    }
    store
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    drop(store);
    for sidecar in &DATABASE[1..] {
        if staged.join(sidecar).exists() {
            bail!("the new store left {sidecar} behind");
        }
    }
    sync_dir(staged)
}

/// Checks the new store `conn` holds every kept row of the store at `old`.
fn check_kept(conn: &Connection, old: &Path, scope: Scope) -> Result<()> {
    let old = Connection::open_with_flags(old, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for table in kept(scope).iter().filter(|table| **table != "welcome") {
        let exists = |conn: &Connection| -> Result<bool> {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )?)
        };
        if !exists(&old)? {
            continue;
        }
        let count = |conn: &Connection| -> Result<i64> {
            Ok(
                conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?,
            )
        };
        let (kept, was) = (count(conn)?, count(&old)?);
        if kept != was {
            bail!("the new store has {kept} of the {was} rows of {table}");
        }
    }
    Ok(())
}

/// Renames every history entry of `root` into `aside`. In the requested
/// phase every such entry is the old data, whichever side of an earlier,
/// stopped attempt it is on.
fn move_aside(data: &Owned, root: &Path, aside: &Path, keep_live_db: bool) -> Result<()> {
    create_dir_owned(data, aside)?;
    let mut names: Vec<String> = read_dir_owned(data, root)?
        .into_iter()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.retain(|name| history_entry(name));
    // The database last, so its sidecars never wait in the data directory
    // without it.
    names.sort_by_key(|name| name == DATABASE[0]);
    for name in names {
        if keep_live_db && (name == DATABASE[0] || name == crate::store::BOOT_STATE_FILE) {
            // Keep the live v8 `threads.sqlite` and `store-boot-state` in place
            // until `Phase::Moved` atomically swaps in the staged v8 replacement
            // (no multi-GiB DB copy into `aside/`, and no `put_back` collision if
            // an older build writes `store-boot-state` before failing closed on v8).
            continue;
        }
        rename_owned(data, &root.join(&name), &aside.join(&name))?;
    }
    sync_dir(aside)?;
    sync_dir(root)
}

/// Undoes `move_aside`: everything in `aside` goes back to `root`.
///
/// `aside` is read only when it is a directory itself in the data directory,
/// not a link to one: a rollback never brings in what lies elsewhere.
fn put_back(data: &Owned, root: &Path, aside: &Path) -> Result<()> {
    for entry in read_dir_owned(data, aside)? {
        let name = entry.file_name();
        let into = root.join(&name);
        if fs_err::symlink_metadata(&into).is_ok() {
            bail!("{} is in both places", into.display());
        }
        rename_owned(data, &aside.join(&name), &into)?;
    }
    remove_owned(data, aside)?;
    sync_dir(root)
}

/// Removes the legacy Mac store's history, holding its lock so that no
/// older River Pilot writes it meanwhile (one that holds it fails this, to be tried
/// again), and the trees set aside from it (`<legacy>-retired-…`).
fn remove_legacy(legacy: &Path, scope: Scope) -> Result<()> {
    if legacy.exists() {
        let _fence = crate::store::Exclusive::acquire(legacy, "river-pilot-daemon")?;
        let owned = Owned::resolve(legacy, home().as_deref())?;
        for entry in read_dir(owned.path())? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if legacy_history_entry(&name)
                || (scope == Scope::Everything && legacy_reset_entry(&name))
            {
                remove_owned(&owned, &entry.path())?;
            }
        }
    }
    let (Some(parent), Some(name)) = (legacy.parent(), legacy.file_name()) else {
        return Ok(());
    };
    if !parent.exists() {
        return Ok(());
    }
    let owned = Owned::resolve(parent, home().as_deref())?;
    let retired = format!("{}-retired-", name.to_string_lossy());
    for entry in read_dir(owned.path())? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&retired) {
            remove_owned(&owned, &entry.path())?;
        }
    }
    Ok(())
}

/// The entries of `dir`, none when it does not exist.
fn read_dir(dir: &Path) -> Result<Vec<std::io::Result<std::fs::DirEntry>>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => Ok(entries.collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", dir.display())),
    }
}

impl Pending {
    /// Copies what is kept from the old database into `store`, the new one;
    /// the store must not serve if this fails. Then removes the old data and
    /// the archive folders' entries of threads and documents `store` does not
    /// have; once all of that is done, the marker goes and a receipt stays.
    /// What fails after the copy is logged and tried again at the next start.
    ///
    /// Says whether a full reset finished this start: the daemon then starts
    /// again before it serves, on the settings a first run has.
    pub fn finish(mut self, store: &mut Store) -> Result<bool> {
        match self.clean_up(store) {
            Ok(()) => Ok(self.marker.scope == Scope::Everything),
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "deleting local history; trying again at the next start"
                );
                self.marker.error = Some(format!("Removing the old history: {error:#}"));
                // A full reset that serves before it is done revokes again
                // first when it goes on, and is not served unless the record
                // says so: whatever was signed in to meanwhile is revoked,
                // never just removed.
                note_error_serving(&self.root, &mut self.marker)?;
                Ok(false)
            }
        }
    }

    fn clean_up(&mut self, store: &Store) -> Result<()> {
        // Nothing here writes settings but a full reset's own replacement.
        let _resetting = crate::config::ResetScope::enter(self.marker.settings.as_deref());
        let data = Owned::resolve(&self.root, home().as_deref())?;
        remove_owned(&data, &self.root.join(ASIDE))?;
        let default = self.root.join("archive");
        remove_archives(&default, store)?;
        if self.archive != default {
            remove_archives(&self.archive, store)?;
        }
        if !self.legacy_done {
            bail!("the Mac app's old store still holds history");
        }
        crate::modules::on_clear_local_history(&self.root, self.marker.scope != Scope::Everything)?;
        crate::team_sharing::on_clear_local_history(
            &self.root,
            self.marker.scope != Scope::Everything,
        )?;
        if self.marker.scope == Scope::Everything {
            for entry in read_dir(data.path())? {
                let entry = entry?;
                if reset_entry(&entry.file_name().to_string_lossy()) {
                    remove_owned(&data, &entry.path())?;
                }
            }
            // Last: until here the settings say where the archive folder is,
            // for a start that resumes this.
            if let Some(settings) = &self.marker.settings {
                clear_settings(settings, &self.root, home().as_deref())?;
            }
        }
        write_receipt(&self.root, &self.marker.id, self.marker.scope)?;
        // All records go: a full reset's covers a deletion of history's
        // that an older River Pilot wrote beside it.
        remove_owned(&data, &self.root.join(MARKER))?;
        remove_owned(&data, &self.root.join(HOSTED_HISTORY_MARKER))?;
        remove_owned(&data, &self.root.join(RESET_MARKER))?;
        info!("local history deleted");
        // Done from here, and the record never goes back to an unfinished
        // phase: a folder that cannot be synced is only warned of. At worst
        // the marker comes back after a crash, and the next start finds
        // nothing left to remove.
        let synced = sync_dir(&self.root);
        #[cfg(test)]
        let synced = match FAIL_FINAL_SYNC.lock().take_if(|id| *id == self.marker.id) {
            Some(_) => Err(anyhow::anyhow!("Input/output error (os error 5)")),
            None => synced,
        };
        if let Err(error) = synced {
            warn!(
                error = format!("{error:#}"),
                "deleting local history: syncing the data directory once done"
            );
        }
        Ok(())
    }
}

/// Removes everything in `settings`, River Pilot's settings directory, keeping the
/// directory: refused for a directory that holds the data directory `root`,
/// or is the home directory.
fn clear_settings(settings: &Path, root: &Path, home: Option<&Path>) -> Result<()> {
    if !settings.exists() {
        return Ok(());
    }
    let resolved = settings_root(settings, root, home)?;
    // Resolved when it was asked for: one that resolves elsewhere now is not
    // the directory the reset was asked to clear.
    ensure!(
        resolved.path() == settings,
        "{} now resolves to {}; not clearing it",
        settings.display(),
        resolved.path().display()
    );
    // Before removing config.toml, clear every provider API key that could
    // belong to this profile from the system secret store (Keychain on macOS,
    // fallback key files elsewhere).
    let config_path = resolved.path().join("config.toml");
    #[cfg(not(test))]
    {
        let alias_dir = crate::config::directory();
        let alias_config = (alias_dir != resolved.path()
            && fs_err::canonicalize(&alias_dir).ok().as_deref() == Some(resolved.path()))
        .then(|| alias_dir.join("config.toml"));
        let secrets = crate::api_keys::SystemSecrets::for_config(&config_path);
        crate::api_keys::clear_for_config(&secrets, &config_path, alias_config.as_deref());
    }
    #[cfg(test)]
    {
        if let Some(secrets) = TEST_SECRETS.lock().get(resolved.path()).cloned() {
            crate::api_keys::clear_for_config(secrets.as_ref(), &config_path, None);
        }
    }
    for entry in read_dir_owned(&resolved, resolved.path())? {
        let name = entry.file_name();
        if settings_entry(&name.to_string_lossy()) {
            remove_owned(&resolved, &entry.path())?;
        }
    }
    // Gone for good before the receipt says the reset is done.
    sync_dir(resolved.path())
}

/// Whether `name`, in the settings directory, is what River Pilot writes there:
/// its settings files (`*.toml`), the locks a write of one takes
/// (`*.toml.lock`, as `river-pilot chat`'s short lines do), the marker of the
/// phones' move (`connections.moved`), the global instructions
/// (`AGENTS.md`), the themes, the fallback API-key directory (`api-keys`),
/// and the temporaries a write of one left part way. Anything else there,
/// and every dot-entry (a `.git`, say), is not River Pilot's and stays.
fn settings_entry(name: &str) -> bool {
    !name.starts_with('.')
        && (name.ends_with(".toml")
            || name.ends_with(".toml.lock")
            || name == crate::config::MOVED_MARKER
            || name == "AGENTS.md"
            || name == "themes"
            || name == "api-keys"
            || temporary_stem(name).is_some())
}

/// Removes, from the archive folder, the directories of threads `store` does
/// not have and the Markdown exports (`exports/<id>-r<revision>.md`) of
/// documents it does not have, finished or not, with an export's temporary
/// a write left part way; nothing else the folder holds.
fn remove_archives(archive: &Path, store: &Store) -> Result<()> {
    if !archive.exists() {
        return Ok(());
    }
    let owned = Owned::resolve(archive, home().as_deref())?;
    let entries = read_dir(owned.path())?;
    let ids = |sql: &str| -> Result<HashSet<String>> {
        let mut statement = store.conn.prepare(sql)?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    };
    let threads = ids("SELECT id FROM threads")?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if uuid::Uuid::parse_str(&name).is_ok()
            && !threads.contains(&name)
            && entry.file_type()?.is_dir()
        {
            remove_owned(&owned, &entry.path())?;
        }
    }
    let documents = ids("SELECT id FROM artifacts")?;
    let exports = owned.path().join("exports");
    // A link where the exports were goes as a link: what it points at is
    // never walked.
    if fs_err::symlink_metadata(&exports).is_ok_and(|metadata| metadata.is_symlink()) {
        remove_owned(&owned, &exports)?;
    } else {
        for entry in read_dir(&exports)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let document = name
                .strip_suffix(".md")
                .or_else(|| temporary_stem(&name))
                .and_then(|stem| stem.rsplit_once("-r"))
                .filter(|(id, revision)| {
                    uuid::Uuid::parse_str(id).is_ok()
                        && !revision.is_empty()
                        && revision.bytes().all(|byte| byte.is_ascii_digit())
                })
                .map(|(id, _)| id.to_owned());
            if document.is_some_and(|id| !documents.contains(&id)) {
                remove_owned(&owned, &entry.path())?;
            }
        }
    }
    Ok(())
}

/// Copies the rows of `KEPT` from the database at `old` into `conn`, the
/// columns both have, replacing what the new store started with, in one
/// transaction that also records the copy for the request `id`
/// (`maintenance`), so that it is done once: a later start finds the record
/// and copies nothing over what changed since. The welcome thread is gone
/// with the rest, so the welcome row names none and counts as shown. With
/// no old database (it held nothing), only that is written.
fn copy_kept(conn: &mut Connection, old: &Path, id: &str, scope: Scope) -> Result<()> {
    let task = format!("local-history-copied:{id}");
    if copy_recorded(conn, id)? {
        return Ok(());
    }
    let attached = old.exists();
    if attached {
        conn.execute("ATTACH DATABASE ?1 AS old", [old.to_string_lossy()])
            .context("opening the old database")?;
    }
    let copied = (|| -> Result<()> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if attached {
            for table in kept(scope) {
                let columns = common_columns(&tx, table)?;
                if columns.is_empty() {
                    continue;
                }
                let list = columns
                    .iter()
                    .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(",");
                tx.execute(&format!("DELETE FROM main.{table}"), [])?;
                tx.execute(
                    &format!("INSERT INTO main.{table}({list}) SELECT {list} FROM old.{table}"),
                    [],
                )
                .with_context(|| format!("copying {table}"))?;
            }
        }
        // After a full reset the welcome comes again, with the first run.
        if scope == Scope::History {
            tx.execute("UPDATE main.welcome SET thread_id=NULL, initialized=1", [])?;
        }
        tx.execute(
            "INSERT INTO main.maintenance(task, through, done) VALUES(?1, 0, 1)",
            [&task],
        )?;
        tx.commit()?;
        Ok(())
    })();
    if attached {
        conn.execute("DETACH DATABASE old", [])?;
    }
    copied
}

/// The columns `table` has in both `main` and `old`; none when `old` lacks it.
fn common_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let columns = |schema: &str| -> Result<Vec<String>> {
        let mut statement = conn.prepare(&format!("PRAGMA {schema}.table_info({table})"))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(names)
    };
    let old = columns("old")?;
    Ok(columns("main")?
        .into_iter()
        .filter(|column| old.contains(column))
        .collect())
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    fs_err::File::open(dir)?.sync_all()?;
    #[cfg(windows)]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
pub(crate) fn ask_reset(root: &Path, id: &str, settings: &Path) -> Result<()> {
    let settings = settings_root(settings, root, None)?;
    let (recorded, fresh) = record(
        root,
        id,
        Scope::Everything,
        Some(settings.path().to_owned()),
    )?;
    if fresh {
        revoked(root, &recorded)?;
    }
    Ok(())
}

/// Records a full reset whose sign-ins are still to be revoked.
#[cfg(test)]
pub(crate) fn ask_reset_revoking(root: &Path, id: &str, settings: &Path) -> Result<()> {
    let settings = settings_root(settings, root, None)?;
    record(
        root,
        id,
        Scope::Everything,
        Some(settings.path().to_owned()),
    )
    .map(|_| ())
}

/// Records a full reset of `settings` as it is, unchecked, as a record
/// written before the directory changed would be.
#[cfg(test)]
pub(crate) fn ask_reset_unchecked(root: &Path, id: &str, settings: &Path) -> Result<()> {
    let (recorded, fresh) = record(root, id, Scope::Everything, Some(settings.to_owned()))?;
    if fresh {
        revoked(root, &recorded)?;
    }
    Ok(())
}

#[cfg(test)]
static TEST_SECRETS: parking_lot::Mutex<
    BTreeMap<PathBuf, std::sync::Arc<dyn crate::api_keys::Secrets>>,
> = parking_lot::const_mutex(BTreeMap::new());

/// Unregisters the test secret store for a settings directory when dropped.
#[cfg(test)]
pub(crate) struct TestSecretsGuard(PathBuf);

#[cfg(test)]
impl Drop for TestSecretsGuard {
    fn drop(&mut self) {
        TEST_SECRETS.lock().remove(&self.0);
    }
}

/// Tests: a full reset of `settings` deletes provider API keys from `secrets`
/// rather than the host secret store (keeping tests isolated from the real
/// macOS Keychain).
#[cfg(test)]
pub(crate) fn secrets_for_test(
    settings: &Path,
    secrets: std::sync::Arc<dyn crate::api_keys::Secrets>,
) -> TestSecretsGuard {
    let key = fs_err::canonicalize(settings).unwrap_or_else(|_| settings.to_path_buf());
    TEST_SECRETS.lock().insert(key.clone(), secrets);
    TestSecretsGuard(key)
}

#[cfg(test)]
pub(crate) fn clear_settings_for_test(settings: &Path, root: &Path, home: &Path) -> Result<()> {
    let _resetting = crate::config::ResetScope::enter(Some(settings));
    clear_settings(settings, root, Some(home))
}

#[cfg(test)]
thread_local! {
    /// Fails, once, the write of a full reset's telemetry.toml on this
    /// thread, as a full disk would.
    pub(crate) static FAIL_USAGE_REPLACEMENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn ask(root: &Path, id: &str) -> Result<()> {
    let hosted_team = crate::team_sharing::needs_server_clear(root)?;
    if hosted_team {
        crate::team_sharing::stamp_active_shares_fence_at(root)?;
    }
    write_marker(
        root,
        &Marker {
            id: id.to_owned(),
            requested_at: String::new(),
            phase: Phase::Requested,
            scope: Scope::History,
            settings: None,
            revoking: false,
            hosted_team,
            error: None,
            failed_at: None,
        },
    )
}
