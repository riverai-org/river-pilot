//! Threads crossing to another linked host. The host that owns a thread
//! builds its manifest and sends it over its link to the target
//! (`Request::ImportThread`), which keeps it with `remote_control::take_in`
//! and owns what it made. Over a link the target dialed, which carries
//! every call on control, the owner sends only an offer, and the target
//! fetches the manifest over its own link's data connection
//! (`Request::HandoffOffer`).
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::Core,
    credentials::Operation,
    link,
    model::{Setup, SetupFailure, SetupState},
    peers::Peer,
    session::Request,
};

/// Forks thread `id`, through `item` when given, onto the linked host
/// `host`, and returns the new thread's row as this daemon holds it.
pub async fn fork_to_host(core: &Core, id: &str, item: Option<&str>, host: &str) -> Result<Value> {
    let peer = target(core, id, host)?;
    let mut manifest = crate::fork::manifest_for_host(
        core,
        id.to_owned(),
        item.map(str::to_owned),
        crate::remote_control::computer_name(),
    )
    .await?;
    manifest["workspaceOrigin"] = workspace_origin(&manifest).await;
    let root = core.state.root.clone();
    let manifest =
        tokio::task::spawn_blocking(move || pack(&root, &mut manifest).map(|()| manifest))
            .await
            .context("joining the thread's file packing")??;
    let answer = send(&peer, manifest).await?;
    hold(core, &answer["thread"])
}

/// The link to `host` that thread `id` can be handed over on.
fn target(core: &Core, id: &str, host: &str) -> Result<Arc<Peer>> {
    let in_memory_locked = crate::fork::ensure_no_trace_persisted(core, id)?;
    let (thread, thread_locked) = {
        let store = core.state.store.lock();
        let thread = store.thread(id)?;
        if store.has_external_team_requests(id)? {
            bail!(
                "{} has active external team requests and cannot be handed off",
                thread.title
            );
        }
        if let Some(warp_id) = thread.warp.as_deref()
            && store.warp_budget(warp_id)?.is_some()
        {
            bail!(
                "Token budgets apply to one computer at a time. Clear this warp's token budget before forking {} to another computer.",
                thread.title
            );
        }
        let locked = in_memory_locked || store.is_no_trace(id)?;
        (thread, locked)
    };
    if thread.host == host {
        bail!(
            "{} already runs on that host; use Fork thread to fork it there",
            thread.title
        );
    }
    let Some(peer) = core.state.peers.get(host) else {
        bail!(
            "{}{} is not linked to host {host}; add that host to hosts.toml on {}",
            link::LINK_ERROR,
            crate::remote_control::computer_name(),
            crate::remote_control::computer_name()
        );
    };
    if peer.is_shared() {
        bail!(
            "{} is a shared daemon; threads cannot be forked onto a shared host",
            peer.name
        );
    }
    match peer.capability(link::wire::THREAD_HANDOFF) {
        Some(true) => {}
        Some(false) => bail!(
            "Update River Pilot on {}: its daemon cannot take a thread from another host",
            peer.name
        ),
        None => bail!("{}Not connected to {}", link::LINK_ERROR, peer.name),
    }
    require_peer_supports_flags(&peer, &thread.flags)?;
    if thread_locked {
        require_peer_supports_no_trace(&peer)?;
    }
    Ok(peer)
}

pub(crate) fn manifest_has_no_trace_field(manifest: &Value) -> bool {
    manifest
        .get("details")
        .and_then(|d| d.get("thread"))
        .is_some_and(|t| t["noTrace"].as_bool() == Some(true))
}

pub(crate) fn manifest_is_explicitly_no_trace(manifest: &Value) -> bool {
    let Some(thread) = manifest.get("details").and_then(|d| d.get("thread")) else {
        return false;
    };
    thread["noTrace"].as_bool() == Some(true) || thread["privacyLocked"].as_bool() == Some(true)
}

fn require_peer_supports_no_trace(peer: &Peer) -> Result<()> {
    match peer.capability(link::wire::THREAD_NO_TRACE) {
        Some(true) => Ok(()),
        Some(false) => bail!(
            "Update River Pilot on {} before moving this thread there.",
            peer.name
        ),
        None => bail!("{}Not connected to {}", link::LINK_ERROR, peer.name),
    }
}

pub(crate) fn require_peer_supports_flags(
    peer: &Peer,
    flags: &std::collections::BTreeSet<String>,
) -> Result<()> {
    if flags.is_empty() {
        return Ok(());
    }
    if crate::team_sharing::is_local_only_flags(flags) {
        bail!("Local-only threads cannot be handed off to another host");
    }
    if peer.capability(link::wire::THREAD_FLAGS) != Some(true) {
        bail!(
            "Update River Pilot on {}: its daemon cannot enforce this thread's flags",
            peer.name
        );
    }
    for flag in flags {
        if peer.capability(&link::thread_flag_capability(flag)) != Some(true) {
            bail!(
                "Update River Pilot on {}: its daemon cannot enforce thread flag {flag:?}",
                peer.name
            );
        }
    }
    Ok(())
}

/// All non-empty `Thread.flags` carried by `manifest`.
pub(crate) fn manifest_flags(manifest: &Value) -> std::collections::BTreeSet<String> {
    let mut flags = std::collections::BTreeSet::new();
    for thread in [&manifest["details"]["thread"], &manifest["thread"]] {
        if let Some(array) = thread["flags"].as_array() {
            for entry in array {
                if let Some(flag) = entry.as_str().filter(|flag| !flag.is_empty()) {
                    flags.insert(flag.to_owned());
                }
            }
        }
    }
    flags
}

/// Whether `manifest` carries any non-empty `Thread.flags`.
pub(crate) fn manifest_has_flags(manifest: &Value) -> bool {
    !manifest_flags(manifest).is_empty()
}

/// Sends `manifest` to `peer` to keep; its answer names the outcome and
/// carries the thread it made or kept.
async fn send(peer: &Peer, manifest: Value) -> Result<Value> {
    crate::remote_control::fits(&manifest)?;
    let flags = manifest_flags(&manifest);
    require_peer_supports_flags(peer, &flags)?;
    let has_no_trace = manifest_is_explicitly_no_trace(&manifest);
    if has_no_trace {
        require_peer_supports_no_trace(peer)?;
    }
    let has_flags = !flags.is_empty();
    let request = if peer.session.data_lane() {
        Request::ImportThread {
            manifest,
            offer: None,
            has_flags,
            has_no_trace,
        }
    } else {
        let token = Uuid::new_v4().to_string();
        OFFERS.lock().insert(
            token.clone(),
            Offer {
                to: peer.host.clone(),
                has_flags,
                has_no_trace,
                manifest,
            },
        );
        Request::ImportThread {
            manifest: Value::Null,
            offer: Some(token),
            has_flags,
            has_no_trace,
        }
    };
    let offer = match &request {
        Request::ImportThread { offer, .. } => offer.clone(),
        _ => None,
    };
    let answer = peer.call_requiring_flags(request, flags).await;
    if let Some(token) = offer {
        OFFERS.lock().remove(&token);
    }
    answer.with_context(|| format!("{} did not take the thread", peer.name))
}

struct Offer {
    to: String,
    has_flags: bool,
    has_no_trace: bool,
    manifest: Value,
}

/// Manifests offered to the host that dialed this daemon, by token, with
/// that host's id and whether the manifest carries thread flags or an explicit
/// `no_trace` lock; each is taken once (`offered`).
static OFFERS: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, Offer>>> =
    std::sync::LazyLock::new(Default::default);

/// The manifest offered to `host` under `token`.
pub fn offered(
    host: &str,
    token: &str,
    caller_supports_flags: bool,
    caller_supported_flags: &std::collections::BTreeSet<String>,
    caller_supports_no_trace: bool,
) -> Result<Value> {
    let mut offers = OFFERS.lock();
    match offers.remove(token) {
        Some(Offer {
            to,
            has_flags,
            has_no_trace,
            manifest,
        }) if to == host => {
            if has_flags {
                let flags = manifest_flags(&manifest);
                if !caller_supports_flags
                    || !crate::link::peer_allows_flags(caller_supported_flags, &flags)
                {
                    bail!(
                        "Update River Pilot on {host}: its daemon cannot enforce this thread's flags"
                    );
                }
            }
            if (has_no_trace || manifest_is_explicitly_no_trace(&manifest))
                && !caller_supports_no_trace
            {
                bail!("Update River Pilot on {host} before moving this thread there.");
            }
            Ok(manifest)
        }
        Some(other) => {
            offers.insert(token.to_owned(), other);
            bail!("handoff offer {token} is for another host")
        }
        None => bail!("handoff offer {token} is gone; hand the thread over again"),
    }
}

/// The manifest `host` offered under `token`, fetched over this daemon's
/// own link to it, whose data connection carries it.
pub async fn fetch_offer(
    core: &Core,
    host: &str,
    token: String,
    has_flags: bool,
    has_no_trace: bool,
) -> Result<Value> {
    let Some(peer) = core.state.peers.get(host) else {
        bail!("{}{host} is not linked to this daemon", link::LINK_ERROR);
    };
    peer.call(Request::HandoffOffer {
        token,
        has_flags,
        has_no_trace,
    })
    .await
}

/// The origin URL and branch of the workspace in `manifest`, read from the
/// sender's checkout, so the target can find its own checkout of the same
/// repository (`landing`). The branch is the one checked out now, or the
/// recorded one when the worktree is gone. The URL is the origin's
/// `credentials::repository`: no credential it carries leaves this host.
/// Null when the workspace is in no repository with an origin on this host,
/// or its origin is not a form that can be sent without one.
async fn workspace_origin(manifest: &Value) -> Value {
    // One operation: its git commands share one reading in each checkout.
    let operation = Operation::new();
    let workspace = &manifest["details"]["workspaces"][0];
    if let Some(cwd) = workspace["cwd"].as_str()
        && Path::new(cwd).is_dir()
        && let Ok(url) = crate::git::run_inspect(
            &crate::machine::Machine,
            &operation,
            cwd,
            &["remote", "get-url", "origin"],
        )
        .await
    {
        let branch = crate::git::run_inspect(
            &crate::machine::Machine,
            &operation,
            cwd,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .await
        .ok();
        return crate::credentials::repository(&url)
            .map_or(Value::Null, |url| json!({"url": url, "branch": branch}));
    }
    if let Some(checkout) = workspace["repository"]
        .as_str()
        .and_then(crate::project::primary_checkout)
        && Path::new(&checkout).is_dir()
        && let Ok(url) = crate::git::run_inspect(
            &crate::machine::Machine,
            &operation,
            &checkout,
            &["remote", "get-url", "origin"],
        )
        .await
    {
        return crate::credentials::repository(&url).map_or(
            Value::Null,
            |url| json!({"url": url, "branch": workspace["branch"]}),
        );
    }
    Value::Null
}

/// Keeps a manifest `host` sent. The thread's folder is a path on the
/// sender, so the thread gets a fresh worktree of this host's checkout of
/// the same repository, or a failed setup saying what to do.
pub async fn import(core: &Core, host: &str, mut manifest: Value) -> Result<Value> {
    crate::remote_control::fits(&manifest)?;
    // A sender that does not sanitize the origin it sends (an older build)
    // has it sanitized here, before anything keeps or quotes it.
    let sent = manifest["workspaceOrigin"]["url"]
        .as_str()
        .map(str::to_owned);
    if let Some(url) = sent {
        match crate::credentials::repository(&url) {
            Some(url) => manifest["workspaceOrigin"]["url"] = json!(url),
            None => manifest["workspaceOrigin"] = Value::Null,
        }
    }
    let name = core
        .state
        .peers
        .get(host)
        .map_or_else(|| host.to_owned(), |peer| peer.name.clone());
    let _naming = crate::worktree_cleanup::NAMING.lock().await;
    let landing = landing(core, &manifest, &name).await;
    manifest["details"]["thread"]["setup"] = json!(Setup {
        state: SetupState::Failed,
        detail: landing.setup.detail.clone(),
        reason: landing.setup.reason,
    });
    let (outcome, thread) = {
        let core = core.clone();
        let host = host.to_owned();
        tokio::task::spawn_blocking(move || {
            let placed = unpack(&core.state.root, &mut manifest)?;
            crate::remote_control::take_in(&core, &manifest, &host, &name)
                .inspect_err(|_| discard(&placed))
        })
        .await
        .context("joining the thread import")??
    };
    let thread = match landing.intent {
        Some((intent, journal)) if outcome == crate::records::Import::Created => {
            crate::workflow::begin_setup(core, &thread.id, intent, &journal, landing.setup)
                .or_else(|error| {
                    let failed = Setup {
                        state: SetupState::Failed,
                        detail: format!("Starting the thread's worktree failed: {error:#}"),
                        reason: None,
                    };
                    core.state.store.lock().set_setup(&thread.id, Some(failed))
                })
                .with_context(|| {
                    format!("{} was imported, but its setup was not saved", thread.id)
                })?
        }
        _ => return Ok(json!({"outcome": outcome, "thread": thread})),
    };
    if let Err(error) = crate::warps::emit_threads(core, std::slice::from_ref(&thread)) {
        tracing::warn!(thread = %thread.id, error = %format!("{error:#}"), "an imported thread's worktree setup started but the UI was not told");
    }
    Ok(json!({"outcome": outcome, "thread": thread}))
}

/// Where an imported thread works here: its setup, and the setup intent
/// with its journal line when a worktree is to be made.
struct Landing {
    setup: Setup,
    intent: Option<(Value, String)>,
}

/// How long the target waits for origin to say whether the branch is
/// pushed, inside the sender's wait for the import.
const LS_REMOTE_LIMIT: Duration = Duration::from_secs(30);

#[cfg(test)]
pub(crate) async fn landing_for_test(core: &Core, manifest: &Value, sender: &str) -> Setup {
    landing(core, manifest, sender).await.setup
}

/// Finds this host's checkout of the repository `manifest`'s
/// `workspaceOrigin` names and plans a fresh worktree of it on the
/// sender's branch: fetched from origin when pushed there, otherwise a new
/// branch off the default branch.
async fn landing(core: &Core, manifest: &Value, sender: &str) -> Landing {
    // One operation: its git commands in the checkout share one reading.
    let operation = Operation::new();
    let here = crate::remote_control::computer_name();
    let failed = |detail: String, reason| Landing {
        setup: Setup {
            state: SetupState::Failed,
            detail,
            reason,
        },
        intent: None,
    };
    let origin = &manifest["workspaceOrigin"];
    let Some(url) = origin["url"].as_str() else {
        let cwd = manifest["details"]["thread"]["cwd"]
            .as_str()
            .unwrap_or_default();
        return failed(
            format!("Choose a workspace on {here} to continue; {cwd} is a folder on {sender}"),
            None,
        );
    };
    let root = match checkout_of(core, url).await {
        Ok(Some(root)) => root,
        Ok(None) => {
            return failed(
                format!(
                    "{here} has no checkout of {url} that River Pilot knows. Clone it on {here} and choose that folder as this thread's workspace, or choose another workspace"
                ),
                Some(SetupFailure::RepositoryMissing),
            );
        }
        Err(error) => return failed(format!("Finding a checkout of {url}: {error:#}"), None),
    };
    let title = manifest["details"]["thread"]["title"]
        .as_str()
        .unwrap_or_default();
    let sandbox_policy =
        crate::team_sharing::load_sandboxed_git_check(&core.state.root, &core.state.store).await;
    let risky_reason = crate::git::checkout_risky_git_config_reason(Path::new(&root), false).await;
    if let Err(w2_reason) = crate::git::kernel_no_exec_supported()
        && (risky_reason.is_some() || sandbox_policy.matches_async(None, &root, None).await)
    {
        return failed(risky_reason.unwrap_or(w2_reason), None);
    }
    let branch = origin["branch"].as_str();
    if let Some(branch) = branch
        && (branch.starts_with('-')
            || crate::git::run_inspect(
                &crate::machine::Machine,
                &operation,
                &root,
                &["check-ref-format", "--branch", branch],
            )
            .await
            .is_err())
    {
        return failed(
            format!("{sender} sent {branch:?}, which is not a branch name; choose a workspace"),
            None,
        );
    }
    let pushed = match branch {
        Some(branch) => {
            let refspec = format!("refs/heads/{branch}");
            let ls_args = ["ls-remote", "--heads", "origin", &refspec];
            let unsandboxed_guard = if risky_reason.is_some() {
                None
            } else {
                sandbox_policy
                    .enter_unsandboxed_async(None, &[&root], None)
                    .await
            };
            let res = if let Some(guard) = unsandboxed_guard {
                let out = crate::git::run_inspect_within(
                    &crate::machine::Machine,
                    &operation,
                    LS_REMOTE_LIMIT,
                    &root,
                    &ls_args,
                )
                .await;
                drop(guard);
                out
            } else {
                crate::git::run_sandboxed_with_transport(
                    &operation,
                    LS_REMOTE_LIMIT,
                    &root,
                    &ls_args,
                    true,
                )
                .await
            };
            Some(res)
        }
        None => None,
    };
    let settings = core.state.config.lock().worktrees.clone();
    let defaults = match crate::project::defaults(&root, branch.unwrap_or(title), &settings) {
        Ok(defaults) => defaults,
        Err(error) => return failed(format!("{error:#}"), None),
    };
    // Notes before intents: a failed retry turns a note into an intent.
    let removed: Vec<crate::model::RemovedWorktree> = match core.state.store.lock().threads() {
        Ok(threads) => threads
            .into_iter()
            .filter_map(|thread| thread.worktree_removed)
            .collect(),
        Err(error) => return failed(format!("{error:#}"), None),
    };
    let intents = match crate::worktree_cleanup::intents(&core.state) {
        Ok(intents) => intents,
        Err(error) => return failed(format!("{error:#}"), None),
    };
    let claimed = |field: &str| -> HashSet<String> {
        intents
            .iter()
            .filter_map(|intent| intent[field].as_str().map(str::to_owned))
            .collect()
    };
    let folders: HashSet<String> = claimed("destination")
        .union(&claimed("cwd"))
        .cloned()
        .chain(removed.iter().map(|removed| removed.path.clone()))
        .collect();
    let mut destination = defaults.destination.clone();
    for n in 2.. {
        if !folders.contains(&destination) && !Path::new(&destination).exists() {
            break;
        }
        destination = format!("{}-{n}", defaults.destination);
    }
    let listed = crate::git::run_inspect(
        &crate::machine::Machine,
        &operation,
        &root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .await;
    let taken: HashSet<String> = match listed {
        Ok(listed) => listed
            .lines()
            .map(str::to_owned)
            .chain(claimed("branch"))
            .chain(removed.iter().map(|removed| removed.branch.clone()))
            .collect(),
        Err(error) => return failed(format!("Listing the branches of {root}: {error:#}"), None),
    };
    let unused = |branch: &str| {
        if taken.contains(branch) {
            crate::worktree_cleanup::next_branch(branch, |name| taken.contains(name))
        } else {
            branch.to_owned()
        }
    };
    let Some((branch, pushed)) = branch.zip(pushed) else {
        let branch = unused(&defaults.branch);
        return Landing {
            setup: preparing(format!(
                "Creating worktree {branch} off the default branch: the thread on {sender} was on no branch"
            )),
            intent: Some(create_intent(&root, &destination, &branch)),
        };
    };
    let local = unused(branch);
    let renamed = if local == branch {
        String::new()
    } else {
        format!(" as {local}, since {root} already has a branch {branch}")
    };
    match pushed {
        Ok(heads) if !crate::workflow::lists_branch(&heads, branch) => Landing {
            setup: preparing(format!(
                "{branch} is not on origin, so it starts off the default branch{renamed} in {destination}"
            )),
            intent: Some(create_intent(&root, &destination, &local)),
        },
        pushed => {
            let intent = json!({
                "operation": "fork",
                "requestId": Uuid::new_v4().to_string(),
                "cwd": destination,
                "repository": root,
                "branch": local,
                "from": branch,
            });
            let journal =
                format!("Creating worktree {local} at {destination} from origin's {branch}");
            let setup = match pushed {
                Ok(_) => preparing(format!(
                    "Fetching {branch} from origin into {destination}{renamed}"
                )),
                Err(error) => Setup {
                    state: SetupState::Failed,
                    detail: format!(
                        "Could not ask origin whether {branch} is pushed: {error:#}. Retry fetches it into {destination}{renamed}"
                    ),
                    reason: None,
                },
            };
            Landing {
                setup,
                intent: Some((intent, journal)),
            }
        }
    }
}

fn preparing(detail: String) -> Setup {
    Setup {
        state: SetupState::Preparing,
        detail,
        reason: None,
    }
}

/// The setup intent for a new `branch` off the default branch of `root`.
fn create_intent(root: &str, destination: &str, branch: &str) -> (Value, String) {
    let intent = json!({
        "requestId": Uuid::new_v4().to_string(),
        "cwd": root,
        "destination": destination,
        "branch": branch,
    });
    (
        intent,
        format!("Creating worktree {branch} at {destination} off the default branch"),
    )
}

/// The main checkout here, among the repositories this host's threads
/// have worked in, whose origin is `url`.
async fn checkout_of(core: &Core, url: &str) -> Result<Option<String>> {
    for project in crate::project::known(core)? {
        if let Ok(theirs) = crate::git::run_inspect(
            &crate::machine::Machine,
            &Operation::new(),
            &project.root,
            &["remote", "get-url", "origin"],
        )
        .await
            && same_repository(&theirs, url)
        {
            return Ok(Some(project.root));
        }
    }
    Ok(None)
}

/// Whether two origin URLs name one repository: GitHub's in any form git
/// accepts, any other up to a trailing `/` or `.git`.
fn same_repository(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (
        crate::credentials::repository(a),
        crate::credentials::repository(b),
    ) else {
        return false;
    };
    let (a, b) = (a.as_str(), b.as_str());
    match (
        crate::github_files::repository(a),
        crate::github_files::repository(b),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => {
            let bare = |url: &str| {
                let url = url.trim_end_matches('/');
                url.strip_suffix(".git").unwrap_or(url).to_owned()
            };
            bare(a) == bare(b)
        }
    }
}

/// The data trees whose files a thread's items and model history name.
const TREES: [&str; 2] = ["attachments", "captures"];

/// The parts of a manifest whose text may name a file in `TREES`.
const CARRIED: [&str; 4] = ["/transcript", "/history", "/fullHistory", "/details/queued"];

/// Carries in the manifest's `files` (path to base64 bytes) every file in
/// this daemon's `TREES` under `root` that the transcript, model history or
/// queued messages name. A file that is gone is left out, as a preview here
/// would miss it. Refuses, before reading more, files past what this
/// machine can hold (`machine_memory::share`).
fn pack(root: &Path, manifest: &mut Value) -> Result<()> {
    let root = root.to_string_lossy().trim_end_matches('/').to_owned();
    let mut paths = BTreeSet::new();
    for pointer in CARRIED {
        if let Some(value) = manifest.pointer_mut(pointer) {
            each_string(value, &mut |text| paths.extend(named_paths(&root, text)));
        }
    }
    let mut files = serde_json::Map::new();
    let limit = crate::machine_memory::share();
    let mut size = 0;
    for path in paths {
        let Ok(metadata) = fs_err::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        size += usize::try_from(metadata.len())?.div_ceil(3) * 4;
        if size > limit {
            bail!(
                "The thread's attached files and captures pass what this computer can hold to carry a thread to another host ({})",
                crate::machine_memory::describe(limit)
            );
        }
        files.insert(path.clone(), json!(STANDARD.encode(fs_err::read(&path)?)));
    }
    manifest["files"] = Value::Object(files);
    Ok(())
}

/// The paths in `root`'s `TREES` that `text` names, each up to whitespace,
/// a quote or a bracket; none that climbs out with `..`.
fn named_paths(root: &str, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        let root_norm = root
            .trim_end_matches(['/', '\\'])
            .replace('\\', "/")
            .to_ascii_lowercase();
        // Both `\` -> `/` and ASCII lowercase preserve UTF-8 byte lengths 1-to-1,
        // so byte offsets in `hay` map directly back to `text` even when
        // separators are mixed (e.g. `C:/data\attachments\a.png`).
        let hay = text.replace('\\', "/").to_ascii_lowercase();
        let has_parent_dir = |p: &str| p.split(['/', '\\']).any(|part| part == "..");
        for tree in TREES {
            let prefix = format!("{root_norm}/{tree}/");
            if hay.starts_with(&prefix) && !text.contains('\n') && !has_parent_dir(text) {
                found.push(text.to_owned());
            }
            let mut pos = 0usize;
            while let Some(rel) = hay[pos..].find(&prefix) {
                let start = pos + rel;
                let after = start + prefix.len();
                let end = text[after..]
                    .find(|c: char| c.is_whitespace() || "\"'`()[]<>,".contains(c))
                    .map_or(text.len(), |offset| after + offset);
                let path = &text[start..end];
                if !has_parent_dir(path) {
                    found.push(path.to_owned());
                }
                pos = end;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let root = root.trim_end_matches('/');
        for tree in TREES {
            let prefix = format!("{root}/{tree}/");
            let has_parent_dir = |p: &str| p.split('/').any(|part| part == "..");
            if text.starts_with(&prefix) && !text.contains('\n') && !has_parent_dir(text) {
                found.push(text.to_owned());
            }
            let mut rest = text;
            while let Some(start) = rest.find(&prefix) {
                let tail = &rest[start..];
                let end = tail[prefix.len()..]
                    .find(|c: char| c.is_whitespace() || "\"'`()[]<>,".contains(c))
                    .map_or(tail.len(), |end| prefix.len() + end);
                let path = &tail[..end];
                if !has_parent_dir(path) {
                    found.push(path.to_owned());
                }
                rest = &tail[end..];
            }
        }
    }
    found
}

/// Writes the files a sender carried into this daemon's `attachments`
/// under `root`, each as `<uuid>.<extension>`, and points the transcript,
/// model history and queued messages that named them there. Returns what
/// it wrote; on an error it leaves nothing.
fn unpack(root: &Path, manifest: &mut Value) -> Result<Vec<PathBuf>> {
    let Some(files) = manifest.get_mut("files").map(Value::take) else {
        return Ok(Vec::new());
    };
    let files: HashMap<String, String> =
        serde_json::from_value(files).context("decoding the files a manifest carried")?;
    let directory = root.join("attachments");
    fs_err::create_dir_all(&directory)?;
    let mut decoded = Vec::new();
    for (path, encoded) in files {
        let bytes = STANDARD
            .decode(encoded)
            .with_context(|| format!("decoding carried file {path}"))?;
        let mut target = directory.join(Uuid::new_v4().to_string());
        if let Some(extension) = Path::new(&path).extension() {
            target.set_extension(extension);
        }
        decoded.push((path, target, bytes));
    }
    let mut placed = Vec::new();
    for (_, target, bytes) in &decoded {
        placed.push(target.clone());
        if let Err(error) = fs_err::write(target, bytes) {
            discard(&placed);
            return Err(error.into());
        }
    }
    decoded.sort_by_key(|(path, ..)| std::cmp::Reverse(path.len()));
    for pointer in CARRIED {
        if let Some(value) = manifest.pointer_mut(pointer) {
            each_string(value, &mut |text| {
                for (path, target, _) in &decoded {
                    if text.contains(path.as_str()) {
                        *text = text.replace(path.as_str(), &target.to_string_lossy());
                    }
                }
            });
        }
    }
    Ok(placed)
}

/// Removes files `unpack` wrote for an import that did not land.
fn discard(placed: &[PathBuf]) {
    for path in placed {
        if let Err(error) = fs_err::remove_file(path) {
            tracing::warn!(error = %format!("{error:#}"), "removing a file carried by an import that failed");
        }
    }
}

/// Calls `visit` with every string in `value`, however deep, decoding and
/// re-encoding embedded JSON strings (such as `FunctionCall.arguments`) at
/// their own encoding level so Windows backslashes written during handoff
/// are properly JSON-escaped instead of corrupting tool arguments.
fn each_string(value: &mut Value, visit: &mut dyn FnMut(&mut String)) {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(mut nested) = serde_json::from_str::<Value>(text)
            {
                let mut changed = false;
                each_string(&mut nested, &mut |inner| {
                    let before = inner.clone();
                    visit(inner);
                    if *inner != before {
                        changed = true;
                    }
                });
                if changed && let Ok(encoded) = serde_json::to_string(&nested) {
                    *text = encoded;
                }
                return;
            }
            visit(text);
        }
        Value::Array(items) => items.iter_mut().for_each(|item| each_string(item, visit)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| each_string(field, visit)),
        _ => {}
    }
}

/// The row of a thread another host made, as this daemon holds it: its
/// own when it is that host, else a replica written from `sent`.
pub(crate) fn hold(core: &Core, sent: &Value) -> Result<Value> {
    let id = sent["id"].as_str().context("the answer names no thread")?;
    let mut store = core.state.store.lock();
    match store.find_thread(id)? {
        Some(thread) => Ok(json!(thread)),
        None => store.replica_receive(sent, false),
    }
}

#[cfg(test)]
mod embedded_json_tests {
    use super::*;

    #[test]
    fn each_string_decodes_and_reencodes_embedded_tool_arguments_for_windows_paths() {
        let args = json!({
            "path": "/old/attachments/a.png",
            "command": "cat \"/old/attachments/a.png\""
        })
        .to_string();
        let mut manifest = json!({
            "type": "function_call",
            "arguments": args,
        });

        let mut discovered = Vec::new();
        each_string(&mut manifest, &mut |text| {
            discovered.extend(named_paths("/old", text));
        });
        assert!(
            discovered.iter().any(|p| p == "/old/attachments/a.png"),
            "must discover carried paths inside FunctionCall.arguments: {discovered:?}"
        );

        let win_target = r"C:\Users\bob\attachments\uuid.png";
        each_string(&mut manifest, &mut |text| {
            if text.contains("/old/attachments/a.png") {
                *text = text.replace("/old/attachments/a.png", win_target);
            }
        });

        let updated_raw = manifest["arguments"]
            .as_str()
            .expect("arguments remains a JSON string");
        let parsed: Value = serde_json::from_str(updated_raw)
            .expect("Windows backslashes in FunctionCall.arguments must stay valid JSON");
        assert_eq!(parsed["path"], win_target);
        assert_eq!(parsed["command"], format!("cat \"{win_target}\""));
    }
}
