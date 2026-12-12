use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::LazyLock,
};

use anyhow::{Context, Result, bail};
use river_pilot_relay_protocol::{HostInfo, PROTOCOL};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{error, warn};

use crate::{
    action::{Action, Actor},
    app::Core,
    peers::Peer,
    queue::Delivery,
    session::Request,
    store::{Store, rows},
};

/// Starts the phones' feed (`crate::phone_feed`) and the listener for
/// phones that connect directly (`crate::phones`) on a runtime of their
/// own, on the `river-pilot-phones` thread, so a core worker that blocks never
/// stops them pinging phones or sending phones their events. Calls they
/// answer still run on the core's runtime. Call once, after `State` is
/// managed.
pub fn start(core: &Core) {
    #[cfg(test)]
    PHONES_STARTED
        .lock()
        .push(std::sync::Arc::as_ptr(&core.state) as usize);
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            error!(
                error = format!("{error:#}"),
                "starting the phones' runtime; phones cannot connect"
            );
            return;
        }
    };
    let core = core.clone();
    let run_feed = core.state.phone_feed.claim_runner();
    if let Err(error) = std::thread::Builder::new()
        .name("river-pilot-phones".into())
        .spawn(move || {
            runtime.block_on(async move {
                if run_feed {
                    tokio::spawn(core.state.phone_feed.clone().run_claimed(core.clone()));
                }
                crate::phones::supervise(core).await;
            });
        })
    {
        error!(
            error = format!("{error:#}"),
            "starting the phones' thread; phones cannot connect"
        );
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptArgs {
    pub(crate) thread_id: String,
    pub(crate) before: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct ActArgs {
    pub(crate) action: Action,
}

#[derive(Deserialize)]
pub(crate) struct CommandArgs {
    pub(crate) command: crate::receipts::Command,
    pub(crate) action: Action,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnswerArgs {
    pub(crate) thread_id: String,
    pub(crate) id: String,
    pub(crate) answers: Option<Value>,
    pub(crate) answer: Option<crate::questions::Answer>,
}

/// A thread the phone starts. It names the new thread's ID, the first
/// message's request ID and text, and at most a warp to start it in; the
/// phone never names a folder, worktree or model.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NewThreadArgs {
    pub(crate) id: String,
    pub(crate) request: String,
    pub(crate) prompt: String,
    #[serde(default)]
    pub(crate) warp: Option<String>,
}

/// Creates the thread a phone starts, untitled so its first message names
/// it. In a warp it joins that warp and works in the folder of the warp's
/// most recently used thread on this host whose folder is still there (not
/// a worktree cleanup removed); otherwise it works in the default working
/// folder. A repeat returns the thread the first call made; the same ID with
/// a different warp is refused rather than answered as if it were a repeat.
///
/// With `first_message`, `args`' first message is queued as the thread is
/// created, in the same hold of the store's lock: from the moment the
/// thread exists it holds that message, so a Stop or Stop All that reaches
/// it holds the message too (`create_thread`).
pub(crate) async fn create_for_phone(
    core: &Core,
    args: &NewThreadArgs,
    first_message: bool,
) -> Result<Value> {
    anyhow::ensure!(
        !args.prompt.trim().is_empty(),
        "A new thread needs a first message"
    );
    if let Some(existing) = core.state.store.lock().find_thread(&args.id)? {
        anyhow::ensure!(
            existing.warp == args.warp,
            "Thread {} was started in another warp; start a new thread instead of reusing its ID",
            args.id
        );
    }
    let mut input = json!({"title": "New thread", "untitled": true, "humanCreated": true});
    if let Some(warp) = &args.warp {
        input["warp"] = json!(warp);
        // Each candidate's folder, newest first, read under the lock; whether
        // the folder is still there is checked after it is released.
        let candidates: Vec<(String, String)> = {
            let store = core.state.store.lock();
            let mut threads: Vec<_> = store
                .threads()?
                .into_iter()
                .filter(|thread| {
                    thread.warp.as_deref() == Some(warp.as_str())
                        && thread.remote.is_none()
                        && thread.worktree_removed.is_none()
                        && store.owns(thread)
                })
                .collect();
            threads.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
            threads
                .into_iter()
                .filter_map(|thread| {
                    let workspace =
                        crate::workflow::quick_workspace(&store, &thread.id, Some(warp)).ok()?;
                    Some((thread.id, workspace.cwd))
                })
                .collect()
        };
        if let Some((thread, _)) = candidates
            .into_iter()
            .find(|(_, cwd)| std::path::Path::new(cwd).is_dir())
        {
            input["projectOf"] = json!(thread);
        }
    }
    if first_message {
        input["firstMessage"] = json!({"prompt": args.prompt, "request": args.request});
    }
    crate::workflow::execute(core, &args.id, "create", input, false).await
}

/// Whether the phone's first message (`args.request`) already reached the
/// thread, as a transcript item or a queued message. The same request with
/// other text is refused, so a conflicting retry is never acknowledged as
/// if it had been delivered.
pub(crate) fn first_message_sent(
    store: &crate::store::Store,
    args: &NewThreadArgs,
) -> Result<bool> {
    let recorded = match store.item(&args.id, &args.request)? {
        Some(item) => item["text"].as_str().map(str::to_owned),
        None => store
            .queued_message(&args.id, &args.request)
            .ok()
            .map(|message| message.prompt),
    };
    if let Some(text) = recorded {
        anyhow::ensure!(
            text.trim() == args.prompt.trim(),
            "Thread {} was started with a different first message; start a new thread instead of reusing its IDs",
            args.id
        );
        return Ok(true);
    }
    Ok(store
        .find_thread(&args.id)?
        .is_some_and(|row| row.request_id.as_deref() == Some(args.request.as_str())))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DismissArgs {
    pub(crate) thread_id: String,
    pub(crate) id: String,
}

#[derive(Deserialize)]
struct ImageArgs {
    path: String,
    cwd: String,
}

/// A file a phone attaches to its next message, as base64.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentArgs {
    name: String,
    media_type: String,
    bytes_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportArgs {
    pub manifest: Value,
    pub from: Sender,
}

/// The fields of a thread's row a phone is sent: every property
/// `RiverPilotThread` decodes across revisions of the iOS app's
/// `ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift` and the Android
/// app's `android/kit/src/main/kotlin/ai/river/pilot/kit/Model.kt`, plus
/// additive fields staged for phone clients to decode. Fields are only
/// added here.
pub(crate) const PHONE_THREAD_FIELDS: [&str; 21] = [
    "id",
    "title",
    "cwd",
    "model",
    "effort",
    "window",
    "contextWindow",
    "placement",
    "position",
    "lastUsedAt",
    "status",
    "unread",
    "warp",
    "parent",
    "compacting",
    "runningTools",
    "waitingOnTools",
    "retry",
    "delegate",
    "setup",
    "persistent",
];

/// Cuts a thread's row to `PHONE_THREAD_FIELDS`.
fn phone_thread(thread: &mut Value) {
    if let Some(fields) = thread.as_object_mut() {
        fields.retain(|field, _| PHONE_THREAD_FIELDS.contains(&field.as_str()));
    }
}

/// An interface event's payload as the phones are sent it:
/// `client_view::event`, and in a `river-pilot-event` the thread's row cut to
/// `PHONE_THREAD_FIELDS` plus readable text fallbacks for picture-only
/// question answers (`phone_item_answer_fallback`). The app replaces its row
/// with the event's.
pub(crate) fn for_phone(name: &str, payload: &Value) -> Value {
    let mut payload = crate::client_view::event(payload);
    if name == "river-pilot-event" {
        if let Some(thread) = payload.get_mut("thread") {
            phone_thread(thread);
        }
        if let Some(item) = payload.get_mut("item") {
            phone_item_answer_fallback(item);
        }
        for queued in payload
            .get_mut("queued")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            phone_item_answer_fallback(queued);
        }
    }
    payload
}

/// Compatibility fallback for independently deployed Android and iOS clients
/// that predate `questions::Answer::attachments` and render only `selected`
/// and `text`, leaving picture-only answers resolved but blank. Fills
/// `answer.text` on the phone wire only when an answer is not skipped, has
/// no choices or text, and carries pictures; SQLite, desktop, and model
/// prompts remain unchanged. Remove once every supported mobile client
/// decodes and renders `Answer::attachments` natively.
fn phone_item_answer_fallback(value: &mut Value) {
    if let Some(questions) = value
        .pointer_mut("/request/questions")
        .and_then(Value::as_array_mut)
    {
        phone_questions_answer_fallback(questions);
    }
    if let Some(questions) = value
        .pointer_mut("/message/questions")
        .and_then(Value::as_array_mut)
    {
        phone_questions_answer_fallback(questions);
    }
}

fn phone_questions_answer_fallback(questions: &mut [Value]) {
    for question in questions {
        let Some(answer) = question.get_mut("answer").and_then(Value::as_object_mut) else {
            continue;
        };
        if answer.get("skipped").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let has_selected = answer
            .get("selected")
            .and_then(Value::as_array)
            .is_some_and(|selected| !selected.is_empty());
        let has_text = answer
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        if has_selected || has_text {
            continue;
        }
        let Some(attachments) = answer
            .get("attachments")
            .and_then(Value::as_array)
            .filter(|attachments| !attachments.is_empty())
        else {
            continue;
        };
        let names: Vec<&str> = attachments
            .iter()
            .filter_map(|attachment| attachment["name"].as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let fallback = match (attachments.len(), names.as_slice()) {
            (1, [name]) => format!("Attached image: {name}"),
            (1, _) => "Attached image".to_owned(),
            (count, []) => format!("{count} attached images"),
            (_, listed) => format!("Attached images: {}", listed.join(", ")),
        };
        answer.insert("text".to_owned(), Value::String(fallback));
    }
}

/// Applies `phone_item_answer_fallback` to `turns` entries inside a `turns`
/// or `sync` reply. Each `sync::Entry::row` holds a `RawValue`; only turn
/// rows whose JSON text mentions `"attachments"` are re-parsed, leaving the
/// common path untouched.
fn phone_sync_answer_fallback(reply: &mut Value) {
    for entry in reply
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if entry["tbl"] != crate::turn_rows::TABLE {
            continue;
        }
        let Some(row) = entry.get_mut("row").filter(|row| !row.is_null()) else {
            continue;
        };
        let encoded = row.to_string();
        if !encoded.contains("\"attachments\"") {
            continue;
        }
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&encoded) {
            for item in parsed
                .pointer_mut("/body/entries")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                phone_item_answer_fallback(item);
            }
            *row = parsed;
        }
    }
}

/// The `snapshot` call's arguments. A client that sends none, as every
/// released one does, is sent every owned thread.
#[derive(Deserialize, Default)]
pub(crate) struct SnapshotArgs {
    /// `false` sends each `title_only` retired thread as its title alone, in
    /// `retiredTitles`, and the reply carries `"retired": false`. Such a
    /// reply leaves out `activity`, which no phone decodes, and limits
    /// `repoUrls` to the threads it lists.
    retired: Option<bool>,
}

/// Owned thread metadata, each row cut to `PHONE_THREAD_FIELDS`, plus this
/// display host's lightweight sidebar order.
pub fn snapshot(store: &Store) -> Result<Value> {
    phone_snapshot(store, SnapshotArgs::default())
}

/// A retired thread a phone that asked for `retired: false` is sent as its
/// title alone: one that is read and has no open item, no queued message
/// and no setup in progress.
pub(crate) fn title_only(thread: &Value, id: &str, open: &HashSet<&str>) -> bool {
    thread["placement"] == "retired"
        && thread["unread"] != true
        && thread["setup"].is_null()
        && !open.contains(id)
}

pub(crate) fn phone_snapshot(store: &Store, args: SnapshotArgs) -> Result<Value> {
    if args.retired == Some(false) {
        return phone_snapshot_live_only(store);
    }
    phone_snapshot_via_startup(store, args)
}

/// Resolves display names for `sidebarThreads` (`host_id -> display name`):
/// remembered peers plus this daemon's own computer name.
pub(crate) fn sidebar_host_names(store: &Store) -> Result<HashMap<String, String>> {
    Ok(with_own_host_name(
        &store.host,
        store.remembered_peer_names()?,
    ))
}

fn with_own_host_name(
    own_host: &str,
    mut names: HashMap<String, String>,
) -> HashMap<String, String> {
    let own = computer_name();
    let trimmed = own.trim();
    if !trimmed.is_empty() && trimmed != own_host {
        names.insert(own_host.to_owned(), trimmed.to_owned());
    }
    names
}

fn phone_capabilities() -> Value {
    json!({"questionBatches": true, "questionDismiss": true, "models": true, "sidebarOrder": true, "dashboard": true, "sync": true, "turns": true, "items": true, "syncHead": true, "commands": true, "warpEdits": true, "placementEdits": true, "newThreads": true, "modelSettings": true, "needs": true, "attachments": true, "steers": true, "documents": true})
}

/// Capabilities advertised for a linked personal peer reached through this
/// hub's phone proxy fallback. Derived from the peer's advertised link
/// capabilities where relevant, with `steers`, `models`/`modelSettings`,
/// `sidebarOrder`, `sync`/`turns`/`items`, `dashboard`, `documents`, and
/// `newThreads` disabled on the proxy route.
fn proxied_phone_capabilities(peer: &Peer) -> Value {
    json!({
        "questionBatches": true,
        "questionDismiss": peer.runs(crate::link::DISMISS_QUESTION),
        "models": false,
        "sidebarOrder": false,
        "dashboard": false,
        "sync": false,
        "turns": false,
        "items": false,
        "syncHead": false,
        "commands": true,
        "warpEdits": true,
        "placementEdits": peer.runs(crate::link::COMMAND_SET_PLACEMENT),
        "newThreads": false,
        "modelSettings": false,
        "needs": true,
        "attachments": peer.runs(crate::link::ANSWER_ATTACHMENTS),
        "steers": false,
        "documents": false,
    })
}

/// Hosts this daemon advertises to a paired phone: itself plus every connected
/// **personal** linked peer (`peer.session.connected() && !peer.is_shared()`).
/// A shared daemon never proxies peers, and a shared peer is never advertised
/// or proxied.
pub(crate) fn advertised_hosts(core: &Core, own: &HostInfo) -> Vec<HostInfo> {
    let mut hosts = vec![own.clone()];
    if core.state.peers.is_shared() {
        return hosts;
    }
    let mut peers: Vec<HostInfo> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| peer.host != own.id && peer.session.connected() && !peer.is_shared())
        .map(|peer| HostInfo {
            id: peer.host.clone(),
            name: peer.name.clone(),
            protocol: PROTOCOL,
            version: core.state.version.clone(),
        })
        .collect();
    peers.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    hosts.extend(peers);
    hosts
}

/// Whether `host` is a connected personal linked peer that this hub proxies
/// for paired phones.
pub(crate) fn is_proxied_personal_peer(core: &Core, host: &str) -> bool {
    !core.state.peers.is_shared()
        && host != core.state.host
        && core
            .state
            .peers
            .get(host)
            .is_some_and(|peer| peer.session.connected() && !peer.is_shared())
}

/// Whether a thread-scoped row (`items`, `queued`, `outstandingRequests`, etc.)
/// belongs to a thread matching `is_owned`. Shared between
/// `phone_snapshot_from_peer` and live `phone_feed::forward_for_host` filtering.
pub(crate) fn row_owned_by(row: &Value, is_owned: impl Fn(&str) -> bool) -> bool {
    row["threadId"].as_str().is_some_and(is_owned)
}

/// Whether a warp JSON object represents a personal warp (`sharedHost` absent/null).
pub(crate) fn is_personal_warp(warp: &Value) -> bool {
    warp["sharedHost"].is_null()
}

/// Filters nested thread-scoped arrays (`outstandingRequests`, `items`,
/// `queued`) inside a forwarded `river-pilot-event` payload so rows belonging
/// to other hosts (such as replicated shared-host requests emitted by
/// `queue.rs`) never leak through a personal peer's proxied feed.
pub(crate) fn filter_proxied_event(
    name: &str,
    payload: &Value,
    is_owned: impl Fn(&str) -> bool,
) -> Value {
    let mut filtered = payload.clone();
    if name == "river-pilot-event" {
        if let Some(requests) = filtered
            .get_mut("outstandingRequests")
            .and_then(Value::as_array_mut)
        {
            requests.retain(|req| row_owned_by(req, &is_owned));
        }
        if filtered["kind"] != "compaction"
            && let Some(items) = filtered.get_mut("items").and_then(Value::as_array_mut)
        {
            items.retain(|item| row_owned_by(item, &is_owned));
        }
        if let Some(queued) = filtered.get_mut("queued").and_then(Value::as_array_mut) {
            queued.retain(|entry| row_owned_by(entry, &is_owned));
        }
    }
    filtered
}

/// Shapes a privacy-filtered `Request::Snapshot` reply from a linked personal
/// peer into the wire shape a phone expects using an explicit field allowlist,
/// keeping only threads owned by `peer_host` (never transitive third-host
/// threads) and omitting `sidebarThreads` so phones read live-updated `threads`.
pub(crate) fn phone_snapshot_from_peer(
    mut snapshot: Value,
    peer_host: &str,
    capabilities: Value,
    args: SnapshotArgs,
) -> Value {
    crate::client_view::snapshot(&mut snapshot);
    let open: HashSet<String> = ["items", "queued"]
        .into_iter()
        .flat_map(|key| snapshot[key].as_array().into_iter().flatten())
        .filter_map(|row| row["threadId"].as_str().map(str::to_owned))
        .collect();
    let open_refs: HashSet<&str> = open.iter().map(String::as_str).collect();
    let live_only = args.retired == Some(false);
    let mut owned = HashSet::new();
    let mut retired_titles = serde_json::Map::new();
    for thread in snapshot["threads"].as_array().into_iter().flatten() {
        let Some(id) = thread["id"]
            .as_str()
            .filter(|_| thread["host"] == peer_host)
        else {
            continue;
        };
        if live_only && title_only(thread, id, &open_refs) {
            retired_titles.insert(id.to_owned(), thread["title"].clone());
        } else {
            owned.insert(id.to_owned());
        }
    }
    let mut threads: Vec<Value> = snapshot["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["id"].as_str().is_some_and(|id| owned.contains(id)))
        .cloned()
        .collect();
    for thread in &mut threads {
        phone_thread(thread);
    }
    let filter_items = |key: &str| -> Vec<Value> {
        let mut rows: Vec<Value> = snapshot[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row_owned_by(row, |id| owned.contains(id)))
            .cloned()
            .collect();
        for entry in &mut rows {
            phone_item_answer_fallback(entry);
        }
        rows
    };
    let items = filter_items("items");
    let queued = filter_items("queued");
    let filter_map = |key: &str| -> serde_json::Map<String, Value> {
        snapshot
            .get(key)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(id, _)| owned.contains(id.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let repo_urls = filter_map("repoUrls");
    let alerts = filter_map("alerts");
    let inbox_pending = filter_map("inboxPending");
    let outstanding_requests: Vec<Value> = snapshot
        .get("outstandingRequests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|req| row_owned_by(req, |id| owned.contains(id)))
        .cloned()
        .collect();
    let warps: Vec<Value> = snapshot
        .get("warps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|warp| is_personal_warp(warp))
        .cloned()
        .collect();

    let mut out = serde_json::Map::new();
    out.insert("threads".into(), Value::Array(threads));
    out.insert("items".into(), Value::Array(items));
    out.insert("queued".into(), Value::Array(queued));
    out.insert("alerts".into(), Value::Object(alerts));
    out.insert("inboxPending".into(), Value::Object(inbox_pending));
    out.insert(
        "outstandingRequests".into(),
        Value::Array(outstanding_requests),
    );
    out.insert("repoUrls".into(), Value::Object(repo_urls));
    out.insert("warps".into(), Value::Array(warps));
    if live_only {
        out.insert("retired".into(), json!(false));
        out.insert("retiredTitles".into(), Value::Object(retired_titles));
    }
    out.insert("capabilities".into(), capabilities);
    Value::Object(out)
}

/// Fast, dedicated read-only snapshot for phones asking for `retired: false`:
/// avoids running `closable_ids` and avoids deserializing retired read idle
/// threads' JSON bodies while matching `phone_snapshot_via_startup` identically.
fn phone_snapshot_live_only(store: &Store) -> Result<Value> {
    let data = store.phone_live_snapshot()?;
    let host_names = with_own_host_name(&store.host, data.peer_names);
    let open: HashSet<&str> = data
        .items
        .iter()
        .chain(data.queued.iter())
        .filter_map(|row| row["threadId"].as_str())
        .collect();
    let mut sidebar_threads = Vec::new();
    let mut owned = HashSet::new();
    let mut owned_threads = Vec::new();
    let mut retired_titles = data.retired_titles;
    let mut repo_urls = HashMap::new();
    for thread in &data.live_threads {
        let mut value = serde_json::to_value(thread)?;
        if let Some(row) = sidebar_thread(&value, &host_names) {
            sidebar_threads.push(row);
        }
        if thread.host != store.host {
            continue;
        }
        if title_only(&value, &thread.id, &open) {
            retired_titles.insert(thread.id.clone(), value["title"].clone());
            continue;
        }
        owned.insert(thread.id.clone());
        let repo_key = json!([thread.remote.as_deref(), &thread.cwd]).to_string();
        if let Some(url) = data.known_repo_urls.get(&repo_key) {
            repo_urls.insert(thread.id.clone(), url.clone());
        }
        phone_thread(&mut value);
        owned_threads.push(value);
    }
    let mut items = data.items;
    items.retain(|row| {
        row["threadId"]
            .as_str()
            .is_some_and(|id| owned.contains(id))
    });
    for entry in &mut items {
        phone_item_answer_fallback(entry);
    }
    let mut queued = data.queued;
    queued.retain(|row| {
        row["threadId"]
            .as_str()
            .is_some_and(|id| owned.contains(id))
    });
    for entry in &mut queued {
        phone_item_answer_fallback(entry);
    }
    Ok(json!({
        "threads": owned_threads,
        "items": items,
        "queued": queued,
        "alerts": data.alerts,
        "inboxPending": data.inbox_pending,
        "outstandingRequests": data.outstanding_requests,
        "sidebarThreads": sidebar_threads,
        "repoUrls": repo_urls,
        "warps": data.warps,
        "retired": false,
        "retiredTitles": Value::Object(retired_titles),
        "capabilities": phone_capabilities(),
    }))
}

/// Legacy phone snapshot path backed by `store.startup_snapshot()`, kept for
/// phones that omit `retired: false` and for equivalence testing.
pub(crate) fn phone_snapshot_via_startup(store: &Store, args: SnapshotArgs) -> Result<Value> {
    let mut snapshot = store.startup_snapshot()?;
    crate::client_view::snapshot(&mut snapshot);
    let host_names = sidebar_host_names(store)?;
    snapshot["sidebarThreads"] = json!(
        snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|thread| sidebar_thread(thread, &host_names))
            .collect::<Vec<_>>()
    );
    let open: HashSet<&str> = ["items", "queued"]
        .into_iter()
        .flat_map(|key| snapshot[key].as_array().into_iter().flatten())
        .filter_map(|row| row["threadId"].as_str())
        .collect();
    let live_only = args.retired == Some(false);
    let mut owned = HashSet::new();
    let mut retired_titles = serde_json::Map::new();
    for thread in snapshot["threads"].as_array().into_iter().flatten() {
        let Some(id) = thread["id"]
            .as_str()
            .filter(|_| thread["host"] == store.host)
        else {
            continue;
        };
        if live_only && title_only(thread, id, &open) {
            retired_titles.insert(id.to_owned(), thread["title"].clone());
        } else {
            owned.insert(id.to_owned());
        }
    }
    for key in ["threads", "items", "queued"] {
        if let Some(rows) = snapshot[key].as_array_mut() {
            rows.retain(|row| {
                let thread = if key == "threads" {
                    &row["id"]
                } else {
                    &row["threadId"]
                };
                thread.as_str().is_some_and(|id| owned.contains(id))
            });
        }
    }
    for thread in snapshot["threads"].as_array_mut().into_iter().flatten() {
        phone_thread(thread);
    }
    for key in ["items", "queued"] {
        for entry in snapshot
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            phone_item_answer_fallback(entry);
        }
    }
    let mut repo_urls = phone_repo_urls(store)?;
    if live_only {
        repo_urls.retain(|id, _| owned.contains(id));
        if let Some(map) = snapshot.as_object_mut() {
            map.remove("activity");
        }
    } else {
        snapshot["activity"] = json!(store.edit_activity(None)?);
    }
    snapshot["repoUrls"] = json!(repo_urls);
    snapshot["warps"] = json!(store.warps()?);
    if live_only {
        snapshot["retired"] = json!(false);
        snapshot["retiredTitles"] = Value::Object(retired_titles);
    }
    snapshot["capabilities"] = phone_capabilities();
    Ok(snapshot)
}

/// The GitHub repository of each live thread this host owns, the threads a
/// phone's snapshot lists: a phone links `#N` in a thread's replies to it,
/// as the desktop does.
pub(crate) fn phone_repo_urls(store: &Store) -> Result<std::collections::HashMap<String, String>> {
    let owned: std::collections::HashSet<String> = store
        .threads()?
        .into_iter()
        .filter(|thread| thread.host == store.host && !thread.deleted)
        .map(|thread| thread.id)
        .collect();
    let mut urls = store.repo_urls()?;
    urls.retain(|id, _| owned.contains(id));
    Ok(urls)
}

/// The model catalog a phone offers, with the defaults an unset thread
/// uses and, on each model, the reasoning efforts and context windows the
/// desktop's picker offers for it. The rest of the desktop configuration
/// stays on the desktop.
pub async fn models(core: &Core) -> Result<Value> {
    let config = core.state.config.lock().clone();
    let list = crate::app::models(&config, &core.state.catalog, false).await?;
    Ok(phone_models(&config, list))
}

/// `list`, the desktop's model list, as a phone is sent it: each model
/// keeps the reasoning efforts its provider's dialect gives it
/// (`app::models`) and gains the context windows the desktop's picker
/// offers for it.
pub(crate) fn phone_models(config: &crate::config::Config, mut list: Value) -> Value {
    for model in list["models"].as_array_mut().into_iter().flatten() {
        let Some(id) = model["id"].as_str().map(str::to_owned) else {
            continue;
        };
        model["contextWindows"] = json!(config.model_info(&id).context_windows);
    }
    list["defaultModel"] = json!(config.default_model);
    list["defaultEffort"] = json!(config.default_effort);
    list
}

/// The host a manifest came from, named in the fork title.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Sender {
    pub id: String,
    pub name: String,
}

/// Routes a phone RPC to this daemon when `host == own`, or proxies an
/// explicitly allowlisted subset of calls over the existing host link to a
/// connected **personal** peer (`!peer.session.is_shared()`). Every proxied
/// call runs on the peer as `Actor::Peer`, keeping the central privacy filter
/// in front of every read and action, and enforces `Actor::RemoteControl`
/// action authorization on the hub before forwarding.
pub(crate) async fn answer_for_host(
    core: &Core,
    own: &str,
    host: &str,
    call: &str,
    args: Value,
) -> Result<Value> {
    if host == own {
        return answer(core, call, args).await;
    }
    if core.state.peers.is_shared() {
        bail!("This River Pilot is {own}; it does not serve host {host}");
    }
    let Some(peer) = core.state.peers.get(host) else {
        bail!("This River Pilot is {own}; it does not serve host {host}");
    };
    if peer.is_shared() {
        bail!("This River Pilot does not proxy phone calls to shared host {host}");
    }
    if !peer.session.connected() {
        bail!("Linked host {host} is not connected");
    }
    answer_peer(core, &peer, call, args).await
}

/// Authorizes a proxied phone action as `Actor::RemoteControl`, rejects any
/// thread locally known to belong to another host, rejects warp-targeted
/// actions (`UpdateWarp`, `MoveWarp`) unless the hub's own store confirms the
/// warp is a personal warp (`sharedHost == null`) so `H -> P -> S` cannot
/// bypass shared-host exclusion, and unconditionally downgrades
/// `Delivery::Steer` to `Delivery::Queue` because the remote peer executes
/// proxied calls as `Actor::Peer` (where `action::run` does not apply the
/// `Actor::RemoteControl` Stop-pause guard atomically).
fn prepare_proxied_action(core: &Core, peer: &Peer, action: &mut Action) -> Result<()> {
    crate::action::authorize(&Actor::RemoteControl, action)?;
    if let Some(thread_id) = action.thread_id() {
        let reader = core.state.reader.lock();
        if let Some(thread) = reader.find_thread(thread_id)?
            && thread.host != peer.host
        {
            bail!("Thread {thread_id} does not belong to host {}", peer.host);
        }
    }
    match action {
        Action::SetPlacement { .. } if !peer.runs(crate::link::COMMAND_SET_PLACEMENT) => {
            bail!(
                "Linked host {} does not support phone placement edits",
                peer.host
            );
        }
        Action::UpdateWarp { warp, .. } | Action::MoveWarp { warp, .. } => {
            let reader = core.state.reader.lock();
            match reader.warp(warp) {
                Ok(found) if found.shared_host.is_none() => {}
                _ => bail!("Warp {warp} is not a personal warp on host {}", peer.host),
            }
            if let Action::MoveWarp {
                before: Some(before_id),
                ..
            } = action
                && let Some(thread) = reader.find_thread(before_id)?
                && thread.host != peer.host
            {
                bail!("Thread {before_id} does not belong to host {}", peer.host);
            }
        }
        Action::Send { delivery, .. } if *delivery == crate::queue::Delivery::Steer => {
            *delivery = crate::queue::Delivery::Queue;
        }
        _ => {}
    }
    Ok(())
}

fn filter_proxied_action_reply(peer_host: &str, action: &Action, mut reply: Value) -> Value {
    match action {
        Action::MoveWarp { .. } => {
            if let Some(rows) = reply.as_array_mut() {
                rows.retain(|row| row["host"].as_str() == Some(peer_host));
                for row in rows {
                    phone_thread(row);
                }
            }
        }
        Action::SetPlacement { .. }
            if reply.is_object() && reply[crate::receipts::REPEATED] != true =>
        {
            phone_thread(&mut reply);
        }
        _ => {}
    }
    reply
}

async fn answer_peer(core: &Core, peer: &Peer, call: &str, args: Value) -> Result<Value> {
    match call {
        "snapshot" => {
            let args = serde_json::from_value::<Option<SnapshotArgs>>(args)?.unwrap_or_default();
            let snapshot = peer.call(Request::Snapshot).await?;
            Ok(phone_snapshot_from_peer(
                snapshot,
                &peer.host,
                proxied_phone_capabilities(peer),
                args,
            ))
        }
        "transcript_page" => {
            let TranscriptArgs { thread_id, before } = serde_json::from_value(args)?;
            let mut page = peer
                .call(Request::TranscriptPage {
                    thread_id,
                    before,
                    allow_stale: false,
                })
                .await?;
            for key in ["items", "related"] {
                for item in page
                    .get_mut(key)
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    phone_item_answer_fallback(item);
                }
            }
            Ok(page)
        }
        "act" => {
            let ActArgs { mut action } = serde_json::from_value(args)?;
            prepare_proxied_action(core, peer, &mut action)?;
            // Older peers that advertise `COMMAND_SET_PLACEMENT` can still
            // forward bare `Request::Act` transitively, whereas
            // `Request::Command` refuses non-owning hosts on every build.
            let request = Request::Act {
                action: action.clone(),
            };
            let request = if matches!(action, Action::SetPlacement { .. }) {
                request.once(Some(crate::receipts::Command {
                    id: uuid::Uuid::new_v4().to_string(),
                    at: chrono::Utc::now().timestamp_millis(),
                }))
            } else {
                request
            };
            let reply = peer.call(request).await?;
            Ok(filter_proxied_action_reply(&peer.host, &action, reply))
        }
        "command" => {
            let CommandArgs {
                command,
                mut action,
            } = serde_json::from_value(args)?;
            prepare_proxied_action(core, peer, &mut action)?;
            command.fresh()?;
            let reply = peer
                .call(
                    Request::Act {
                        action: action.clone(),
                    }
                    .once(Some(command)),
                )
                .await?;
            Ok(filter_proxied_action_reply(&peer.host, &action, reply))
        }
        "answer_question" => {
            let AnswerArgs {
                thread_id,
                id,
                answers,
                answer,
            } = serde_json::from_value(args)?;
            let single_answer_client = answer.is_some();
            let answers = match (answers, answer) {
                (Some(answers), None) => answers,
                (None, Some(answer)) => json!({id.clone(): answer}),
                _ => bail!("Supply either answer for one question or answers for a question batch"),
            };
            let result = peer
                .call(Request::Workflow {
                    thread_id,
                    operation: "answer_question".to_owned(),
                    input: Some(json!({"id": id, "answers": answers})),
                })
                .await;
            if single_answer_client {
                result.context("Could not submit a single answer. For a question batch, reload or update the mobile client, or answer on the desktop")
            } else {
                result
            }
        }
        "dismiss_question" => {
            let DismissArgs { thread_id, id } = serde_json::from_value(args)?;
            peer.call(Request::Workflow {
                thread_id,
                operation: "dismiss_question".to_owned(),
                input: Some(json!({"id": id})),
            })
            .await
        }
        "needs" => {
            let raw = peer.needs_human.lock().clone();
            let needs: Vec<crate::needs_human::NeedsHuman> = raw
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| {
                    item.get("ownerHost")
                        .and_then(Value::as_str)
                        .is_none_or(|host| host == peer.host)
                        && item
                            .get("host")
                            .and_then(Value::as_str)
                            .is_none_or(|host| host == peer.host)
                })
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect();
            Ok(crate::mobile_needs::format_rows(&needs))
        }
        "read_image" => {
            let ImageArgs { path, cwd } = serde_json::from_value(args)?;
            peer.call(Request::ReadImage {
                path,
                cwd,
                host: None,
                known: None,
            })
            .await
        }
        "save_attachment" => {
            let AttachmentArgs {
                name,
                media_type,
                bytes_base64,
            } = serde_json::from_value(args)?;
            peer.call(Request::SaveAttachment {
                name,
                media_type,
                host: None,
                bytes: Vec::new(),
                bytes_base64: Some(bytes_base64),
            })
            .await
        }
        other => bail!(
            "Proxied phone call `{other}` is not supported for linked host {}",
            peer.host
        ),
    }
}

pub async fn answer(core: &Core, call: &str, args: Value) -> Result<Value> {
    match call {
        "snapshot" => {
            let args = serde_json::from_value::<Option<SnapshotArgs>>(args)?.unwrap_or_default();
            let core = core.clone();
            tokio::task::spawn_blocking(move || phone_snapshot(&core.state.reader.lock(), args))
                .await
                .context("joining the remote snapshot")?
        }
        "dashboard" => {
            let args = serde_json::from_value::<Option<crate::mobile_dashboard::Args>>(args)?
                .unwrap_or_default();
            let core = core.clone();
            tokio::task::spawn_blocking(move || {
                crate::mobile_dashboard::read(&core.state.reader.lock(), args)
            })
            .await
            .context("joining the mobile dashboard")?
        }
        "transcript_page" => {
            let TranscriptArgs { thread_id, before } = serde_json::from_value(args)?;
            let mut page = crate::session::transcript_page(core, thread_id, before).await?;
            for key in ["items", "related"] {
                for item in page
                    .get_mut(key)
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    phone_item_answer_fallback(item);
                }
            }
            Ok(page)
        }
        "directory" => crate::sync::answer(core, call, args).await,
        "sync" | "turns" => {
            let mut reply = crate::sync::answer(core, call, args).await?;
            phone_sync_answer_fallback(&mut reply);
            Ok(reply)
        }
        "items" => {
            let args = serde_json::from_value(args)?;
            let core = core.clone();
            let mut reply = tokio::task::spawn_blocking(move || {
                crate::item_pages::headers(&core.state.reader.lock().conn, args)
            })
            .await
            .context("joining an items page")??;
            for item in reply
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                phone_item_answer_fallback(item);
            }
            Ok(reply)
        }
        "body" => {
            let args = serde_json::from_value(args)?;
            let core = core.clone();
            tokio::task::spawn_blocking(move || {
                crate::item_pages::body(&core.state.reader.lock().conn, args)
            })
            .await
            .context("joining a body chunk")?
        }
        "act" => {
            let ActArgs { action } = serde_json::from_value(args)?;
            crate::session::handle_in(core, Actor::RemoteControl, Request::Act { action }, None)
                .await
        }
        "command" => {
            let CommandArgs { command, action } = serde_json::from_value(args)?;
            let request = Request::Act { action }.once(Some(command));
            crate::session::handle_in(core, Actor::RemoteControl, request, None).await
        }
        "models" => models(core).await,
        "answer_question" => {
            let AnswerArgs {
                thread_id,
                id,
                answers,
                answer,
            } = serde_json::from_value(args)?;
            let single_answer_client = answer.is_some();
            let answers = match (answers, answer) {
                (Some(answers), None) => answers,
                (None, Some(answer)) => json!({id.clone(): answer}),
                _ => bail!("Supply either answer for one question or answers for a question batch"),
            };
            let result = crate::session::handle_in(
                core,
                Actor::RemoteControl,
                Request::Workflow {
                    thread_id,
                    operation: "answer_question".to_owned(),
                    input: Some(json!({"id": id, "answers": answers})),
                },
                None,
            )
            .await;
            if single_answer_client {
                result.context("Could not submit a single answer. For a question batch, reload or update the mobile client, or answer on the desktop")
            } else {
                result
            }
        }
        "create_thread" => {
            let args: NewThreadArgs = serde_json::from_value(args)?;
            // The thread and its first message are one action. Its Stop and
            // Kill counts are read before the thread exists, and the message
            // is queued as the thread is created (`create_for_phone`), so
            // a Stop or Stop All that reaches the thread at any point after it
            // appears finds the message there and holds it: it pauses the
            // queue, which this delivery never lifts.
            let pressed = core.state.agent.epochs(&args.id);
            let thread = create_for_phone(core, &args, true).await?;
            #[cfg(test)]
            crate::action::action_pause::at(&args.id, "phone_created").await;
            let waiting = {
                let store = core.state.store.lock();
                // A retry after the first message went sends nothing more;
                // the same request with other text is refused.
                if first_message_sent(&store, &args)? {
                    store
                        .queued_message(&args.id, &args.request)
                        .is_ok_and(|message| message.state == crate::queue::QueueState::Queued)
                } else {
                    false
                }
            };
            crate::queue::emit(core, &args.id)?;
            if waiting {
                // Delivered as the queue delivers what a thread holds: never
                // past a paused queue, so neither this call nor a retry of it
                // (with counts read later) undoes a Stop since the thread
                // appeared.
                crate::queue::advance(core, &args.id, None, Delivery::Queue, pressed);
            } else if !first_message_sent(&core.state.store.lock(), &args)? {
                // A thread an earlier River Pilot created without its first
                // message: the phone's retry sends it now, as a Send.
                let action = serde_json::from_value(json!({
                    "action": "send", "id": args.id, "request": args.request, "prompt": args.prompt,
                    "delivery": Delivery::Steer,
                }))?;
                crate::session::handle_in(
                    core,
                    Actor::RemoteControl,
                    Request::Act { action },
                    None,
                )
                .await?;
            }
            Ok(thread)
        }
        "dismiss_question" => {
            let DismissArgs { thread_id, id } = serde_json::from_value(args)?;
            crate::workflow::execute(
                core,
                &thread_id,
                "dismiss_question",
                json!({"id": id}),
                false,
            )
            .await
        }
        "read_image" => {
            let ImageArgs { path, cwd } = serde_json::from_value(args)?;
            let image = crate::files::read_image(path, cwd).await?;
            Ok(serde_json::to_value(image)?)
        }
        "needs" => {
            let core = core.clone();
            tokio::task::spawn_blocking(move || {
                crate::mobile_needs::read(&core.state.reader.lock())
            })
            .await
            .context("joining the mobile needs")?
        }
        "plans" => {
            let core = core.clone();
            tokio::task::spawn_blocking(move || {
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                reader.plan_summaries()
            })
            .await
            .context("joining the phone plans list")?
        }
        "plan" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .context("Missing plan id")?
                .to_owned();
            let core = core.clone();
            tokio::task::spawn_blocking(move || {
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                reader.plan(&id)
            })
            .await
            .context("joining the phone plan read")?
        }
        "read_brief" => crate::briefs::read_for(core, None, args).await,
        "save_attachment" => {
            let AttachmentArgs {
                name,
                media_type,
                bytes_base64,
            } = serde_json::from_value(args)?;
            let request = Request::SaveAttachment {
                name,
                media_type,
                host: None,
                bytes: Vec::new(),
                bytes_base64: Some(bytes_base64),
            };
            crate::session::handle_in(core, Actor::RemoteControl, request, None).await
        }
        "thread_export" | "thread_import" | "thread_import_status" => bail!(
            "This River Pilot no longer takes thread moves over the relay; update the River Pilot that sent this one. Threads now live on the host that runs them and are reached through hosts.toml"
        ),
        other => bail!("Unknown remote control call: {other}"),
    }
}

/// An import that could not run now and may succeed on a retry; the sender
/// keeps its reservation.
#[derive(Debug)]
pub struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("busy")
    }
}

impl std::error::Error for Busy {}

/// The `thread_import` answer: the import's own answer, `busy` when it may
/// succeed on a retry, or `refused` when this copy certainly did not take
/// the manifest.
pub fn import_answer(imported: Result<Value>) -> Value {
    match imported {
        Ok(answer) => answer,
        Err(error) if error.downcast_ref::<Busy>().is_some() => {
            json!({"outcome": "busy", "error": format!("{error:#}")})
        }
        Err(error) => json!({"outcome": "refused", "error": format!("{error:#}")}),
    }
}

/// Whether `manifest` is small enough to move between hosts: anything this
/// machine can hold (`machine_memory::share`).
pub fn fits(manifest: &Value) -> Result<()> {
    fits_within(manifest, crate::machine_memory::share())
}

pub(crate) fn fits_within(manifest: &Value, limit: usize) -> Result<()> {
    let size = serde_json::to_vec(manifest)?.len();
    if size > limit {
        bail!(
            "Thread manifest is {}, more than this computer can hold to move a thread between hosts ({})",
            crate::machine_memory::describe(size),
            crate::machine_memory::describe(limit)
        );
    }
    Ok(())
}

/// Takes a manifest in and tells the UI what changed.
pub async fn import_thread(core: &Core, import: ImportArgs) -> Result<Value> {
    let core = core.clone();
    let (outcome, thread) = tokio::task::spawn_blocking(move || {
        take_in(&core, &import.manifest, &import.from.id, &import.from.name)
    })
    .await
    .context("joining the thread import")??;
    Ok(json!({"outcome": outcome, "threadId": thread.id, "title": thread.title}))
}

/// Imports a manifest into the store and emits the thread it produced.
pub fn take_in(
    core: &Core,
    manifest: &Value,
    from_host: &str,
    from_name: &str,
) -> Result<(crate::records::Import, crate::model::Thread)> {
    let state = &core.state;
    if let Some(thread) = state.store.lock().holding(manifest)? {
        return Ok((crate::records::Import::Unchanged, thread));
    }
    let id = manifest["details"]["thread"]["id"]
        .as_str()
        .context("Archived thread id missing")?;
    let Some(_delivery) = state.agent.try_lock_delivery(id) else {
        return Err(anyhow::Error::new(Busy).context(format!(
            "A message is being delivered to thread {id} here; retry the import"
        )));
    };
    let (outcome, thread) = state
        .store
        .lock()
        .import_thread(manifest, from_host, from_name)?;
    if outcome == crate::records::Import::Replaced {
        state.agent.drop_session(&thread.id);
    }
    if let Err(error) = announce_import(core, outcome, &thread) {
        warn!(thread = %thread.id, error = %format!("{error:#}"), "an imported thread committed but the UI was not told");
    }
    Ok((outcome, thread))
}

/// Tells the UI about a committed import. A failure here leaves the import
/// in place, so it never changes the answer the sender acts on.
fn announce_import(
    core: &Core,
    outcome: crate::records::Import,
    thread: &crate::model::Thread,
) -> Result<()> {
    let items = core.state.store.lock().transcript_page(&thread.id, None)?["items"].take();
    if outcome == crate::records::Import::Replaced {
        core.emit(
            "river-pilot-event",
            json!({"kind":"threadDeleted","threadId":thread.id}),
        )?;
    }
    core.emit(
        "river-pilot-event",
        json!({"kind":"thread","threadId":thread.id,"thread":thread,"items":items}),
    )?;
    crate::queue::emit(core, &thread.id)?;
    crate::warps::emit_warps(core)
}

pub(crate) fn sidebar_thread(
    thread: &Value,
    host_names: &HashMap<String, String>,
) -> Option<Value> {
    if thread["deleted"] == true
        || !matches!(thread["placement"].as_str(), Some("active" | "backlog"))
    {
        return None;
    }
    let mut row = serde_json::Map::new();
    for field in [
        "id",
        "host",
        "title",
        "placement",
        "position",
        "warp",
        "parent",
        "status",
        "unread",
        "compacting",
    ] {
        if let Some(value) = thread.get(field) {
            row.insert(field.into(), value.clone());
        }
    }
    let host = thread.get("host").and_then(Value::as_str);
    let resolved_name = thread
        .get("hostName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && host != Some(*name))
        .or_else(|| {
            let host = host?;
            host_names
                .get(host)
                .map(String::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != host)
        });
    if let Some(name) = resolved_name {
        row.insert("hostName".into(), Value::String(name.to_owned()));
    }
    Some(Value::Object(row))
}

/// The sidebar changes not yet sent to the phones, one per thread: a newer
/// change to a thread replaces, or merges into, the one before, so what
/// waits is never more than a row per thread, however many threads or
/// changes there are.
pub(crate) struct SidebarChanges {
    visible: HashSet<String>,
    pending: BTreeMap<String, Value>,
    host_names: HashMap<String, String>,
}

impl SidebarChanges {
    #[cfg(test)]
    pub(crate) fn new(ids: impl Iterator<Item = String>) -> Self {
        Self::with_host_names(ids, HashMap::new())
    }

    pub(crate) fn with_host_names(
        ids: impl Iterator<Item = String>,
        host_names: HashMap<String, String>,
    ) -> Self {
        let mut tracker = Self {
            visible: ids.collect(),
            pending: BTreeMap::new(),
            host_names: HashMap::new(),
        };
        tracker.merge_host_names(host_names);
        tracker
    }

    pub(crate) fn merge_host_names(&mut self, names: HashMap<String, String>) {
        for (host, name) in names {
            self.set_host_name(&host, &name);
        }
    }

    pub(crate) fn set_host_name(&mut self, host: &str, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && trimmed != host {
            self.host_names.insert(host.to_owned(), trimmed.to_owned());
        }
    }

    pub(crate) fn push(&mut self, payload: &Value, watching: bool) {
        if payload["kind"] == "thread" && payload["thread"]["deleted"] == true {
            return self.push(&crate::client_view::event(payload), watching);
        }
        let Some(id) = payload["threadId"].as_str() else {
            return;
        };
        let update = match payload["kind"].as_str() {
            Some("thread") => match sidebar_thread(&payload["thread"], &self.host_names) {
                Some(thread) => {
                    self.visible.insert(id.to_owned());
                    json!({"id": id, "thread": thread})
                }
                None if self.visible.remove(id) => json!({"id": id, "removed": true}),
                None => return,
            },
            Some("threadDeleted") => {
                let was_visible = self.visible.remove(id);
                let deleted = payload["deleted"] == true;
                if !was_visible && !deleted {
                    return;
                }
                json!({"id": id, "removed": true, "deleted": deleted})
            }
            Some("status" | "compacting") if self.visible.contains(id) => {
                let mut update = self.pending.remove(id).unwrap_or_else(|| json!({"id": id}));
                let target = if update["thread"].is_object() {
                    &mut update["thread"]
                } else {
                    &mut update
                };
                if let Some(status) = payload.get("status") {
                    target["status"] = status.clone();
                    if !matches!(status.as_str(), Some("running" | "waiting" | "delegating")) {
                        target["compacting"] = json!(false);
                    }
                }
                if let Some(compacting) = payload.get("compacting") {
                    target["compacting"] = compacting.clone();
                }
                update
            }
            _ => return,
        };
        if !watching {
            self.pending.clear();
            return;
        }
        self.pending.insert(id.to_owned(), update);
    }

    pub(crate) fn take(&mut self) -> Option<Value> {
        if self.pending.is_empty() {
            return None;
        }
        let updates: Vec<_> = std::mem::take(&mut self.pending).into_values().collect();
        Some(json!({"kind": "sidebar", "threadId": "", "sidebar": updates}))
    }
}

/// The machine's name: the macOS Computer Name, else the hostname up to its
/// first dot, marked as a dev build's (`labelled`). A test run shows its
/// fixture name instead (`test_name`).
pub fn computer_name() -> String {
    COMPUTER_NAME.clone()
}

/// The variable that names this machine in a test run, so a screenshot shows
/// a fixture name rather than the name of the machine that took it.
pub(crate) const TEST_HOST_NAME: &str = "RIVER_PILOT_TEST_HOST_NAME";

/// The name a test run gives this machine: `name`, read from
/// `TEST_HOST_NAME`, only under `RIVER_PILOT_TEST_MODE=1` (`test`) and only when it
/// names one. It changes the name shown, not `host_name`, which tells this
/// machine from another and must agree with builds that never read it.
pub(crate) fn test_name(test: bool, name: Option<String>) -> Option<String> {
    name.filter(|name| test && !name.trim().is_empty())
}

/// `name` as a build calls itself: a dev build's daemon can run beside the
/// installed one on the same machine and link to it, and must not show up
/// there under the same name.
#[cfg(test)]
pub(crate) fn labelled(name: String, dev: bool) -> String {
    labelled_instance(name, dev, None)
}

/// `labelled`, also distinguishing a renamed side-by-side instance by its
/// display name when one is active.
pub(crate) fn labelled_instance(name: String, dev: bool, instance: Option<&str>) -> String {
    match (instance.filter(|value| !value.is_empty()), dev) {
        (Some(instance), true) => format!("{name} ({instance}, dev build)"),
        (Some(instance), false) => format!("{name} ({instance})"),
        (None, true) => format!("{name} (dev build)"),
        (None, false) => name,
    }
}

pub(crate) fn short_hostname(name: &str) -> &str {
    name.split_once('.').map_or(name, |(short, _)| short)
}

static COMPUTER_NAME: LazyLock<String> = LazyLock::new(|| {
    let name = test_name(
        crate::agent::test_mode(),
        std::env::var(TEST_HOST_NAME).ok(),
    )
    .unwrap_or_else(|| HOST_NAME.clone());
    labelled_instance(
        name,
        crate::config::dev_build(),
        crate::instance::current_name().as_deref(),
    )
});

static HOST_NAME: LazyLock<String> = LazyLock::new(machine_name);

/// Reads this machine's names (`host_name`, `computer_name`) now, which
/// the first time asks `hostname`: the core does as it opens, before
/// anything locks the store, under which no program starts.
pub fn resolve_names() {
    LazyLock::force(&HOST_NAME);
    LazyLock::force(&COMPUTER_NAME);
}

/// This machine's own name, as every build on it says it, dev or not: what
/// tells a program run here from one run on another machine.
pub fn host_name() -> String {
    HOST_NAME.clone()
}

fn machine_name() -> String {
    river_pilot_harness::environment::may_spawn();
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: scutil and hostname, which start nothing"
    )]
    let command = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|name| !name.is_empty())
    };
    command("scutil", &["--get", "ComputerName"])
        .or_else(|| {
            command("hostname", &[])
                .or_else(|| std::env::var("HOSTNAME").ok())
                .map(|name| short_hostname(&name).to_owned())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| "River Pilot".to_owned())
}

impl Store {
    /// The thread's newest pending approval item, if any.
    pub fn pending_approval(&self, thread_id: &str) -> Result<Option<crate::model::Item>> {
        rows(
            &self.conn,
            "SELECT body FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending' ORDER BY seq DESC LIMIT 1",
            [thread_id],
        )?
        .pop()
        .map(serde_json::from_value)
        .transpose()
        .context("Reading pending approval")
    }

    /// The text of the thread's most recent item of one of `kinds`.
    pub fn latest_text(&self, thread_id: &str, kinds: &[&str]) -> Result<Option<String>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        // Hold one read snapshot across both the completion/materialized check
        // and any multi-kind fallback queries on read-only connections, without
        // nesting a transaction when a caller already holds one.
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        const INDEXED_KINDS: &[&str] = &["assistant", "question", "approval", "error"];
        if kinds.iter().all(|kind| INDEXED_KINDS.contains(kind))
            && self.thread_latest_items_global_done()?
        {
            let mut slots = [kinds[0]; 4];
            let mut unique = 0_usize;
            for &kind in kinds {
                if !slots[..unique].contains(&kind) {
                    slots[unique] = kind;
                    unique += 1;
                }
            }
            let first = slots[0];
            for slot in &mut slots[unique..] {
                *slot = first;
            }
            let mut query = self.conn.prepare_cached(
                "SELECT t.seq, i.rowid, t.dirty, i.id, json_quote(json_extract(i.body,'$.text'))
                 FROM thread_latest_items AS t
                 LEFT JOIN items AS i
                     ON i.thread_id=t.thread_id
                    AND i.id=t.item_id
                    AND i.seq=t.seq
                    AND json_valid(i.body)
                    AND json_extract(i.body,'$.kind')=t.kind
                 WHERE t.thread_id=?1 AND t.kind IN (?2,?3,?4,?5)",
            )?;
            let mut rows_iter = query.query(rusqlite::params![
                thread_id, slots[0], slots[1], slots[2], slots[3]
            ])?;
            let mut best: Option<(i64, i64, Option<String>)> = None;
            let mut fallback = false;
            while let Some(row) = rows_iter.next()? {
                let seq: i64 = row.get(0)?;
                let item_rowid: Option<i64> = row.get(1)?;
                let dirty: i64 = row.get(2)?;
                let found_id: Option<String> = row.get(3)?;
                let quoted: Option<String> = row.get(4)?;
                let Some(item_rowid) = item_rowid.filter(|_| dirty == 0 && found_id.is_some())
                else {
                    fallback = true;
                    break;
                };
                if best.as_ref().is_none_or(|(best_seq, best_rowid, _)| {
                    (seq, item_rowid) > (*best_seq, *best_rowid)
                }) {
                    best = Some((seq, item_rowid, quoted));
                }
            }
            drop(rows_iter);
            if !fallback {
                return Ok(match best {
                    Some((_, _, Some(quoted))) => serde_json::from_str::<Value>(&quoted)?
                        .as_str()
                        .map(str::to_owned),
                    _ => None,
                });
            }
        }
        self.latest_text_from_items(thread_id, kinds)
    }

    /// Reads the latest item text directly from `items` (used before
    /// `thread_latest_items_backfill` completes, when a row is dirty, or for
    /// non-materialized item kinds). Uses pre-existing `items_thread_kind_seq`
    /// when present on databases upgraded from builds that built it; otherwise
    /// falls back to `items_thread_seq`.
    pub(crate) fn latest_text_from_items(
        &self,
        thread_id: &str,
        kinds: &[&str],
    ) -> Result<Option<String>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        const INDEXED_KINDS: &[&str] = &["assistant", "question", "approval", "error"];
        let has_legacy_index = kinds.iter().all(|kind| INDEXED_KINDS.contains(kind))
            && self
                .conn
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='items_thread_kind_seq')",
                )?
                .query_row([], |row| row.get::<_, bool>(0))?;
        if has_legacy_index {
            let mut best: Option<(i64, i64, String)> = None;
            let mut query = self.conn.prepare_cached(
                "SELECT seq, rowid, json_quote(json_extract(body,'$.text'))
                 FROM items INDEXED BY items_thread_kind_seq
                 WHERE thread_id=?1
                   AND json_extract(body,'$.kind')=?2
                   AND json_extract(body,'$.kind') IN ('assistant','question','approval','error')
                 ORDER BY seq DESC LIMIT 1",
            )?;
            for kind in kinds {
                if let Some((seq, item_rowid, quoted)) = rusqlite::OptionalExtension::optional(
                    query.query_row(rusqlite::params![thread_id, kind], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    }),
                )? && best.as_ref().is_none_or(|(best_seq, best_rowid, _)| {
                    (seq, item_rowid) > (*best_seq, *best_rowid)
                }) {
                    best = Some((seq, item_rowid, quoted));
                }
            }
            return Ok(match best {
                Some((_, _, quoted)) => serde_json::from_str::<Value>(&quoted)?
                    .as_str()
                    .map(str::to_owned),
                None => None,
            });
        }
        let kinds = serde_json::to_string(kinds)?;
        Ok(rows(
            &self.conn,
            "SELECT json_quote(json_extract(body,'$.text')) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND json_extract(body,'$.kind') IN (SELECT value FROM json_each(?2)) ORDER BY seq DESC LIMIT 1",
            rusqlite::params![thread_id, kinds],
        )?
        .into_iter()
        .next()
        .and_then(|text| text.as_str().map(str::to_owned)))
    }
}

/// The cores whose phones were started, for a test of a start that must not.
#[cfg(test)]
pub(crate) static PHONES_STARTED: parking_lot::Mutex<Vec<usize>> =
    parking_lot::Mutex::new(Vec::new());
