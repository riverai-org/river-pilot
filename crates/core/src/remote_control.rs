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
    #[serde(default, alias = "allow_stale")]
    pub(crate) allow_stale: bool,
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
        if let Some(thread) = crate::workflow::warp_project(core, warp)? {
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
    first_message_sent_with(store, &args.id, &args.request, &args.prompt, &[])
}

fn normalize_attachments(
    attachments: &[crate::model::Attachment],
) -> Vec<crate::model::Attachment> {
    attachments
        .iter()
        .map(|att| crate::model::Attachment {
            path: crate::snapshot::current_attachment_path(&att.path),
            ..att.clone()
        })
        .collect()
}

fn item_attachments(item: &Value) -> Result<Vec<crate::model::Attachment>> {
    match item.get("attachments").filter(|val| !val.is_null()) {
        Some(val) => serde_json::from_value(val.clone())
            .context("Invalid recorded first-message attachments"),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn first_message_sent_with(
    store: &crate::store::Store,
    id: &str,
    request: &str,
    prompt: &str,
    attachments: &[crate::model::Attachment],
) -> Result<bool> {
    let normalized = normalize_attachments(attachments);
    if let Some(item) = store.item(id, request)? {
        let text = item["text"].as_str().unwrap_or_default();
        let recorded_attachments = normalize_attachments(&item_attachments(&item)?);
        anyhow::ensure!(
            text.trim() == prompt.trim() && recorded_attachments == normalized,
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        return Ok(true);
    }
    if let Ok(message) = store.queued_message(id, request) {
        let recorded_attachments = normalize_attachments(&message.attachments);
        anyhow::ensure!(
            message.prompt.trim() == prompt.trim() && recorded_attachments == normalized,
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        return Ok(true);
    }
    Ok(store
        .find_thread(id)?
        .is_some_and(|row| row.request_id.as_deref() == Some(request)))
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

#[derive(Deserialize)]
struct AttachmentPreviewArgs {
    path: String,
    cwd: String,
    #[serde(default)]
    known: Option<String>,
}

#[derive(Deserialize)]
struct SliceArgs {
    path: String,
    cwd: String,
    offset: u64,
    length: usize,
}

fn attachment_slice_request(args: Value) -> Result<Request> {
    let SliceArgs {
        path,
        cwd,
        offset,
        length,
    } = serde_json::from_value(args)?;
    crate::legacy::reject_remote_cwd(&cwd)?;
    anyhow::ensure!(
        !crate::session::has_git_metadata_component(std::path::Path::new(&path))
            && !crate::session::has_git_metadata_component(std::path::Path::new(&cwd)),
        "Attachment read refuses Git metadata paths"
    );
    // Never resolve relative paths against a phone-supplied workspace.
    Ok(Request::ReadAttachmentSlice {
        path,
        offset,
        length,
    })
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
struct PrCheckLogArgs {
    #[serde(default, alias = "thread_id")]
    thread_id: String,
    #[serde(default)]
    url: Option<String>,
    check: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListDirArgs {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateThreadWithOptionsArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    request: Option<String>,
    #[serde(default)]
    prompt: String,
    #[serde(default, alias = "warpId")]
    warp: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, alias = "newWorktree")]
    create_worktree: bool,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default, alias = "window")]
    context_window: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    attachments: Vec<crate::model::Attachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateWorktreePhoneArgs {
    #[serde(alias = "thread_id")]
    thread_id: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    destination: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildPlanPhoneArgs {
    id: String,
    revision: u64,
    #[serde(default, alias = "thread_id")]
    thread_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergePrPhoneArgs {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default, alias = "thread_id")]
    thread_id: Option<String>,
}

pub(crate) const LIST_DIR_LIMIT: usize = 200;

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
pub(crate) const PHONE_THREAD_FIELDS: [&str; 25] = [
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
    "role",
    "delegation",
    "sidebarPending",
    "indicator",
];

// Match sidebarFocus.ts without sending drafts or the contents of reminders to phones.
fn sidebar_pending(thread: &Value) -> bool {
    thread["draft"].as_str().is_some_and(|s| !s.is_empty())
        || thread["queuePaused"] == true
        || ["sleep", "nudge", "persistent", "waitingFor"]
            .iter()
            .any(|key| !thread[*key].is_null())
}

/// Shared by owner events and compact replicas. Send the state, never draft,
/// reminder, task, publication or delivery contents. Keep ordinary rows small.
fn phone_indicator(thread: &Value) -> Option<Value> {
    let mut fields = serde_json::Map::new();
    let sleep = &thread["sleep"];
    let persistent = &thread["persistent"];
    let open_task = thread["nudge"]["task"]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    let waiting = (thread["status"] == "idle" && !open_task)
        .then(|| thread["waitingFor"].as_object())
        .flatten();
    for (key, show) in [
        ("pending", sleep["pending"] == true),
        ("tick", sleep["tick"] == true),
        ("persistent", persistent.is_object()),
        ("cooldown", persistent["retryAfter"].is_string()),
        ("queuePaused", thread["queuePaused"] == true),
        (
            "hasDraft",
            thread["draft"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
        ),
        // COMPAT(phones before `waitingFor`): they draw its ring from this
        // field. Remove once no supported phone app lacks `waitingFor`.
        ("openTask", open_task || waiting.is_some()),
        ("published", thread["publication"].is_object()),
        (
            "privateThread",
            thread["flags"]
                .as_array()
                .is_some_and(|flags| flags.iter().any(|f| f == "private")),
        ),
    ] {
        if show {
            fields.insert(key.into(), Value::Bool(true));
        }
    }
    // An absent indicator on older hosts means unknown, not awaiting review.
    if thread["parent"].is_string() {
        fields.insert(
            "conversation".into(),
            Value::Bool(thread["published"].is_object()),
        );
    }
    if thread["delegation"] == "result_ready" {
        fields.insert(
            "acknowledged".into(),
            Value::Bool(thread["acknowledged"].is_string()),
        );
    }
    for (key, value) in [
        ("sleepUntil", &sleep["until"]),
        ("reminderAt", &thread["reminder"]["until"]),
        ("hold", &thread["hold"]),
    ] {
        if let Some(text) = value.as_str().filter(|s| !s.is_empty()) {
            fields.insert(key.into(), Value::String(text.chars().take(160).collect()));
        }
    }
    if let Some(waiting) = waiting {
        let mut waiting = waiting.clone();
        if let Some(text) = waiting.get("text").and_then(Value::as_str) {
            let text = text.chars().take(160).collect();
            waiting.insert("text".into(), Value::String(text));
        }
        fields.insert("waitingFor".into(), Value::Object(waiting));
    }
    (!fields.is_empty()).then_some(Value::Object(fields))
}

/// Cuts a thread's row to `PHONE_THREAD_FIELDS`.
fn phone_thread(thread: &mut Value) {
    let pending = sidebar_pending(thread);
    let indicator = phone_indicator(thread);
    if let Some(fields) = thread.as_object_mut() {
        fields.retain(|field, value| {
            PHONE_THREAD_FIELDS.contains(&field.as_str())
                && (field != "delegation" || !value.is_null())
        });
        if let Some(indicator) = indicator {
            fields.insert("indicator".into(), indicator);
        }
        if pending {
            fields.insert("sidebarPending".into(), Value::Bool(true));
        }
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
/// title alone: one that is read and has no open item, queued message,
/// setup in progress or title badges. Match the fast query in `phone_live_snapshot`.
pub(crate) fn title_only(thread: &Value, id: &str, open: &HashSet<&str>) -> bool {
    thread["placement"] == "retired"
        && thread["unread"] != true
        && thread["setup"].is_null()
        && thread["delegate"] != true
        && thread["publication"].is_null()
        && thread["flags"].as_array().is_none_or(Vec::is_empty)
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
    json!({"questionBatches": true, "questionDismiss": true, "models": true, "sidebarOrder": true, "dashboard": true, "githubCliStatus": true, "sync": true, "turns": true, "items": true, "syncHead": true, "commands": true, "warpEdits": true, "rootWarpMoves": true, "placementEdits": true, "placementUndo": true, "newThreads": true, "modelSettings": true, "needs": true, "attachments": true, "attachmentPreviews": true, "mediaSlices": true, "steers": true, "queueAfterTurn": true, "documents": true, "buildPlan": true, "mergePr": true, "awayHosts": true})
}

/// These capabilities depend on the serving daemon, not on the stored snapshot.
fn advertise_local_capabilities(core: &Core, reply: &mut Value) {
    let personal = !is_shared_hub(core);
    reply["capabilities"]["attachmentSlices"] = json!(personal);
    if personal && crate::provider_limits::phone::supported() {
        reply["capabilities"]["accountLimits"] = json!(true);
    }
}

pub(crate) fn is_shared_hub(core: &Core) -> bool {
    core.state.peers.is_shared() || core.state.config.lock().shared_daemon.enabled
}

/// Capabilities advertised for a linked personal peer reached through this
/// hub's phone proxy. Derived from the peer's advertised link capabilities
/// where relevant.
fn proxied_phone_capabilities(core: &Core, peer: &Peer, snapshot: &Value) -> Value {
    let direct_pair = !is_shared_hub(core)
        && !peer.is_shared()
        && snapshot
            .pointer("/config/sharedDaemon/enabled")
            .and_then(Value::as_bool)
            != Some(true)
        && peer.runs(crate::link::PHONE_PAIR_OFFER)
        && snapshot
            .pointer("/config/connections/phones")
            .and_then(Value::as_bool)
            != Some(false)
        && snapshot
            .pointer("/config/phonesMoving")
            .is_none_or(Value::is_null);
    let direct_pair_recoverable = direct_pair && peer.runs(crate::link::PHONE_PAIR_REISSUE);
    let supports_pull = peer.runs(crate::link::PULL);
    json!({
        "questionBatches": true,
        "questionDismiss": peer.runs(crate::link::DISMISS_QUESTION),
        "directPair": direct_pair,
        "directPairRecoverable": direct_pair_recoverable,
        "models": true,
        "sidebarOrder": false,
        "dashboard": true,
        "sync": supports_pull,
        "turns": supports_pull,
        "items": true,
        "syncHead": false,
        "commands": true,
        "warpEdits": true,
        "rootWarpMoves": peer.runs(crate::link::ROOT_WARP_MOVES),
        "placementEdits": peer.runs(crate::link::COMMAND_SET_PLACEMENT),
        "placementUndo": peer.runs(crate::link::PLACEMENT_UNDO),
        "newThreads": true,
        "modelSettings": true,
        "needs": true,
        "attachments": peer.runs(crate::link::ANSWER_ATTACHMENTS),
        "attachmentPreviews": peer.runs(crate::link::ATTACHMENT_PREVIEW) && peer.runs(crate::link::PHONE_ATTACHMENT_PREVIEW),
        "attachmentSlices": peer.runs(crate::link::ATTACHMENT_SLICE),
        "mediaSlices": peer.runs(crate::link::MEDIA_SLICE),
        "steers": peer.runs(crate::link::RIVER_PILOT_EVENTS),
        "queueAfterTurn": peer.runs(crate::link::PHONE_QUEUE_AFTER_TURN),
        "documents": true,
        "buildPlan": true,
        "mergePr": true,
    })
}

fn offline_phone_capabilities() -> Value {
    json!({
        "questionBatches": false,
        "questionDismiss": false,
        "directPair": false,
        "directPairRecoverable": false,
        "models": false,
        "sidebarOrder": false,
        "dashboard": true,
        "sync": true,
        "turns": false,
        "items": true,
        "syncHead": false,
        "commands": false,
        "warpEdits": false,
        "rootWarpMoves": false,
        "placementEdits": false,
        "newThreads": false,
        "modelSettings": false,
        "needs": true,
        "attachments": false,
        "attachmentPreviews": false,
        "attachmentSlices": false,
        "mediaSlices": false,
        "steers": false,
        "queueAfterTurn": false,
        "documents": true,
        "buildPlan": false,
        "mergePr": false,
    })
}

/// A River Pilot host advertised to a paired phone: extends [`HostInfo`]
/// (`id`, `name`, `protocol`, `version`) backwards-compatibly with live 3-state
/// sync status (`online`, `synced`) and `directPair`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdvertisedHost {
    pub id: String,
    pub name: String,
    pub protocol: u32,
    pub version: String,
    pub online: bool,
    pub synced: bool,
    pub direct_pair: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_since: Option<String>,
}

/// Match the desktop's `useOwnerSilence`. Losing the phone's own connection
/// says nothing about the link between this host and its peer.
pub(crate) fn owner_silence(link: &Value) -> Option<String> {
    match link["state"].as_str()? {
        "connected" => &link["quietSince"],
        "reconnecting" => &link["since"],
        _ => return None,
    }
    .as_str()
    .map(str::to_owned)
}

#[derive(Serialize)]
pub(crate) struct HostsFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub hosts: &'a [AdvertisedHost],
}

pub(crate) fn hosts_frame(hosts: &[AdvertisedHost]) -> HostsFrame<'_> {
    HostsFrame {
        kind: "hosts",
        hosts,
    }
}

/// The call a phone makes of this host, on each connection once it is
/// welcomed, to be sent the linked hosts that are away too. Its `hosts` frames
/// name them from then on, the first ahead of the call's answer. A phone
/// released before the call takes every advertised host to be one it reaches
/// now, and picks the first route that names a host: it is sent only the
/// hosts connected now, so a route through a hub that lost a host never
/// hides one through a hub that still reaches it.
pub(crate) const AWAY_HOSTS: &str = "away_hosts";

/// Hosts this daemon advertises to a paired phone: itself (`online: true`,
/// `synced: true`) plus every **personal** linked peer (`!peer.is_shared()`) in
/// `core.state.peers` that is connected, whether synced or still syncing,
/// and, for a phone that asked for them (`away`, [`AWAY_HOSTS`]), the offline
/// ones too. A shared daemon never proxies peers, and a shared peer is never
/// advertised or proxied.
pub(crate) fn advertised_hosts(core: &Core, own: &HostInfo, away: bool) -> Vec<AdvertisedHost> {
    let mut hosts = vec![AdvertisedHost {
        id: own.id.clone(),
        name: own.name.clone(),
        protocol: own.protocol,
        version: own.version.clone(),
        online: true,
        synced: true,
        direct_pair: false,
        silent_since: None,
    }];
    if is_shared_hub(core) {
        return hosts;
    }
    let mut peers: Vec<AdvertisedHost> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| {
            peer.host != own.id && !peer.is_shared() && (away || peer.session.connected())
        })
        .map(|peer| {
            let online = peer.session.connected();
            let synced = online && peer.synced();
            let direct_pair = online && peer.runs(crate::link::PHONE_PAIR_OFFER);
            AdvertisedHost {
                id: peer.host.clone(),
                name: peer.name.clone(),
                protocol: PROTOCOL,
                version: core.state.version.clone(),
                online,
                synced,
                direct_pair,
                silent_since: owner_silence(&peer.session.state()),
            }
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
    let list = crate::app::picker_models(&config, &core.state.catalog, false).await?;
    Ok(phone_models(&config, list))
}

/// `list`, the desktop's model list, as a phone is sent it: each model
/// keeps the reasoning efforts its provider's dialect gives it
/// (`app::picker_models`) and gains the context windows the desktop's picker
/// offers for it.
pub(crate) fn phone_models(config: &crate::config::Config, mut list: Value) -> Value {
    for model in list["models"].as_array_mut().into_iter().flatten() {
        let Some(id) = model["id"].as_str().map(str::to_owned) else {
            continue;
        };
        // Existing phones can carry any listed window over as an explicit
        // tier when switching models. A catalog-only default isn't a valid
        // set_model override, so offer no tiers and let the host select it.
        model["contextWindows"] = if model["defaultContextWindow"].is_null() {
            json!(config.model_info(&id).context_windows)
        } else {
            json!([])
        };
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

/// Routes a phone RPC to this daemon when `host == own`, proxies calls over
/// the existing host link to a connected **personal** peer (`!peer.is_shared()`),
/// or serves read-only replica queries from this hub's local store and
/// [`crate::tail_cache::PeerTailCache`] when a personal peer is offline. Every
/// online proxied call runs on the peer as `Actor::Peer`, keeping the central
/// privacy filter in front of every read and action, and enforces
/// `Actor::RemoteControl` action authorization on the hub before forwarding.
pub(crate) async fn answer_for_host(
    core: &Core,
    own: &str,
    host: &str,
    device: &str,
    call: &str,
    args: Value,
) -> Result<Value> {
    if host == own {
        return answer(core, call, args).await;
    }
    if is_shared_hub(core) {
        bail!("This River Pilot is {own}; it does not serve host {host}");
    }
    let Some(peer) = core.state.peers.get(host) else {
        bail!("This River Pilot is {own}; it does not serve host {host}");
    };
    let is_remembered_shared = || {
        core.state
            .reader
            .lock()
            .remembered_shared(host)
            .unwrap_or(false)
    };
    if peer.is_shared() || crate::peers::is_shared_host(core, host) || is_remembered_shared() {
        bail!("This River Pilot does not proxy phone calls to shared host {host}");
    }
    if !peer.session.connected() {
        return answer_offline_peer(core, &peer, call, args).await;
    }
    answer_peer(core, &peer, device, call, args).await
}

/// Authorizes a proxied phone action as `Actor::RemoteControl`, rejects any
/// thread locally known to belong to another host, rejects warp-targeted
/// actions (`UpdateWarp`, `MoveWarp`) unless the hub's own store confirms the
/// warp is a personal warp (`sharedHost == null`) so `H -> P -> S` cannot
/// bypass shared-host exclusion, and downgrades `Delivery::Steer` to
/// `Delivery::Queue` for legacy peers without `RIVER_PILOT_EVENTS` (whose
/// older queue logic auto-skipped unanswered pending questions on Steer).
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
        Action::PlaceWithUndo { .. } | Action::UndoPlacement { .. }
            if !peer.runs(crate::link::PLACEMENT_UNDO) =>
        {
            bail!("Linked host {} cannot undo thread moves", peer.host);
        }
        Action::Send {
            delivery: crate::queue::Delivery::QueueAfterTurn,
            ..
        } if !peer.runs(crate::link::PHONE_QUEUE_AFTER_TURN) => {
            bail!(
                "Linked host {} cannot queue messages after the current turn",
                peer.host
            );
        }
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
        Action::Send { delivery, .. }
            if !peer.runs(crate::link::RIVER_PILOT_EVENTS)
                && *delivery == crate::queue::Delivery::Steer =>
        {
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
        | Action::PlaceWithUndo { .. }
        | Action::UndoPlacement { .. }
            if reply.is_object()
                && reply[crate::receipts::REPEATED] != true
                && reply != json!({"placementRefused": true}) =>
        {
            phone_thread(&mut reply);
        }
        _ => {}
    }
    reply
}

fn apply_phone_transcript_fallback(page: &mut Value) {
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
}

fn ensure_not_foreign_thread(core: &Core, peer_host: &str, thread_id: &str) -> Result<()> {
    if thread_id.is_empty() {
        return Ok(());
    }
    let reader = core.state.reader.lock();
    if let Some(thread) = reader.find_thread(thread_id)?
        && thread.host != peer_host
    {
        bail!("Thread {thread_id} does not belong to host {peer_host}");
    }
    Ok(())
}

fn is_known_foreign_thread(core: &Core, peer_host: &str, thread_id: &str) -> bool {
    if thread_id.is_empty() {
        return false;
    }
    if let Some(owner) = core.state.replicas.lock().get(thread_id) {
        return owner != peer_host;
    }
    core.state
        .reader
        .lock()
        .find_thread(thread_id)
        .ok()
        .flatten()
        .is_some_and(|t| t.host != peer_host)
}

pub(crate) fn has_forbidden_dot_component(path: &std::path::Path) -> bool {
    if crate::session::has_git_metadata_component(path) {
        return true;
    }
    let mut remainder = path;
    let mut temp_roots = vec![std::env::temp_dir()];
    if let Ok(canon_tmp) = fs_err::canonicalize(std::env::temp_dir()) {
        let stripped = river_pilot_installer::ipc::strip_windows_verbatim(canon_tmp);
        if !temp_roots.contains(&stripped) {
            temp_roots.push(stripped);
        }
    }
    for tmp in &temp_roots {
        if let Ok(rel) = path.strip_prefix(tmp) {
            let mut comps = rel.components();
            if let Some(std::path::Component::Normal(first)) = comps.next()
                && first.to_str().is_some_and(|name| name.starts_with(".tmp"))
            {
                remainder = comps.as_path();
                break;
            }
        }
    }
    for comp in remainder.components() {
        if let std::path::Component::Normal(os) = comp
            && os.to_string_lossy().starts_with('.')
        {
            return true;
        }
    }
    false
}

/// The folder `list_dir` lists when it is given no path: the configured
/// `default_workspace` where that is a folder it may list, else `$HOME`.
pub(crate) fn list_dir_default(core: &Core) -> Result<String> {
    let default_ws = core.state.config.lock().default_workspace.trim().to_owned();
    let expanded_ws = (!default_ws.is_empty()).then(|| crate::machine::expand_home(&default_ws));
    match expanded_ws.filter(|ws| {
        let p = std::path::Path::new(ws);
        p.is_dir() && !has_forbidden_dot_component(p)
    }) {
        Some(ws) => Ok(ws),
        None => crate::machine::home_dir()
            .filter(|h| !h.trim().is_empty())
            .context("No default workspace or HOME directory is configured on this host"),
    }
}

/// Lists non-hidden subdirectories of `path` (defaulting to the daemon's
/// configured `default_workspace` or `$HOME`), refusing `.git` and dot-prefixed
/// directories, sorted by name and capped at [`LIST_DIR_LIMIT`] (200) entries.
pub(crate) async fn list_dir_local(core: &Core, args: Value) -> Result<Value> {
    let parsed = serde_json::from_value::<Option<ListDirArgs>>(args)?.unwrap_or_default();
    let explicit = parsed
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_raw = if let Some(raw) = explicit {
        crate::legacy::reject_remote_cwd(raw)?;
        let expanded = crate::machine::expand_home(raw);
        let raw_path = std::path::Path::new(&expanded);
        if has_forbidden_dot_component(raw_path) {
            bail!("Refusing hidden or Git metadata directory: {raw}");
        }
        expanded
    } else {
        list_dir_default(core)?
    };
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let target_path = std::path::Path::new(&target_raw);
        if has_forbidden_dot_component(target_path) {
            bail!("Refusing hidden or Git metadata directory: {target_raw}");
        }
        let canonical = river_pilot_installer::ipc::strip_windows_verbatim(
            fs_err::canonicalize(target_path)
                .with_context(|| format!("Opening directory {target_raw}"))?,
        );
        anyhow::ensure!(
            canonical.is_dir(),
            "Not a directory: {}",
            canonical.display()
        );
        if has_forbidden_dot_component(&canonical) {
            bail!(
                "Refusing hidden or Git metadata directory: {}",
                canonical.display()
            );
        }
        let mut subdirs: Vec<(String, std::path::PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&canonical)
            .with_context(|| format!("Reading directory {}", canonical.display()))?
        {
            let Ok(entry) = entry else {
                continue;
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name.is_empty() || name.starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let entry_path = canonical.join(name);
            if ft.is_dir() {
                subdirs.push((name.to_owned(), entry_path));
            } else if ft.is_symlink()
                && let Ok(meta) = std::fs::metadata(&entry_path)
                && meta.is_dir()
                && let Ok(resolved) = fs_err::canonicalize(&entry_path)
            {
                let resolved = river_pilot_installer::ipc::strip_windows_verbatim(resolved);
                if !has_forbidden_dot_component(&resolved) {
                    subdirs.push((name.to_owned(), entry_path));
                }
            }
        }
        subdirs.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        subdirs.truncate(LIST_DIR_LIMIT);
        let entries: Vec<Value> = subdirs
            .into_iter()
            .map(|(name, dir_path)| {
                let is_git_repo = dir_path.join(".git").exists();
                json!({
                    "name": name,
                    "path": dir_path.to_string_lossy(),
                    "isGitRepo": is_git_repo,
                })
            })
            .collect();
        Ok(json!({
            "path": canonical.to_string_lossy(),
            "entries": entries,
        }))
    })
    .await
    .context("joining list_dir")?
}

fn build_create_thread_input(core: &Core, opts: &CreateThreadWithOptionsArgs) -> Result<Value> {
    let title = opts
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let mut input = json!({
        "title": title.unwrap_or("New thread"),
        "untitled": title.is_none(),
        "humanCreated": true,
    });
    if let Some(warp) = opts
        .warp
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        if let Ok(found) = core.state.reader.lock().warp(warp)
            && found.shared_host.is_some()
        {
            bail!("Warp {warp} is not a personal warp");
        }
        input["warp"] = json!(warp);
        // The host that creates the thread chooses the folder, from the
        // warp's threads it owns: a hub cannot see a linked host's folders.
        if opts.cwd.as_deref().map(str::trim).is_none_or(str::is_empty) {
            input["warpProject"] = json!(true);
        }
    }
    if let Some(cwd) = opts.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        crate::legacy::reject_remote_cwd(cwd)?;
        input["cwd"] = json!(cwd);
    }
    if opts.create_worktree {
        input["newWorktree"] = json!(true);
    }
    if let Some(branch) = opts
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        input["branch"] = json!(branch);
    }
    if let Some(model) = opts
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        input["model"] = json!(model);
    }
    if let Some(effort) = opts
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        input["effort"] = json!(effort);
    }
    if let Some(window) = opts.context_window {
        input["contextWindow"] = json!(window);
    }
    Ok(input)
}

async fn create_thread_with_options_local(
    core: &Core,
    opts: CreateThreadWithOptionsArgs,
) -> Result<Value> {
    let id = opts
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let request_id = opts
        .request
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let normalized_warp = opts
        .warp
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty());
    if let Some(existing) = core.state.store.lock().find_thread(&id)? {
        anyhow::ensure!(
            existing.warp.as_deref() == normalized_warp,
            "Thread {id} was started in another warp; start a new thread instead of reusing its ID"
        );
    }
    let has_initial_message = !opts.prompt.trim().is_empty() || !opts.attachments.is_empty();
    let mut input = build_create_thread_input(core, &opts)?;
    if has_initial_message {
        input["firstMessage"] = json!({
            "prompt": opts.prompt,
            "request": request_id,
            "attachments": opts.attachments,
            "advance": true,
        });
    }
    let _ = crate::workflow::execute(core, &id, "create", input, false).await?;
    let mut thread = {
        let store = core.state.store.lock();
        let updated = store.thread(&id)?;
        serde_json::to_value(store.view(&updated)?)?
    };
    phone_thread(&mut thread);
    Ok(thread)
}

fn legacy_peer_thread_holds_queue(snapshot: &Value, id: &str) -> bool {
    let Some(thread) = snapshot["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"].as_str() == Some(id))
    else {
        return false;
    };
    thread["queuePaused"] == true
        || thread.get("setup").is_some_and(|s| !s.is_null())
        || thread["activeTurn"] == true
        || matches!(
            thread["status"].as_str(),
            Some("running" | "waiting" | "delegating")
        )
}

async fn verify_legacy_peer_first_message_after_edit_err(
    peer: &Peer,
    id: &str,
    request_id: &str,
    prompt: &str,
    edit_err: anyhow::Error,
) -> Result<()> {
    let Ok(snapshot) = peer.call(Request::Snapshot).await else {
        return Err(edit_err);
    };
    if let Some(raw_queued) = snapshot["queued"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|msg| msg["threadId"].as_str() == Some(id) && msg["id"].as_str() == Some(request_id))
    {
        let Ok(msg) = serde_json::from_value::<crate::queue::QueuedMessage>(raw_queued.clone())
        else {
            return Err(edit_err);
        };
        let recorded_attachments = normalize_attachments(&msg.attachments);
        anyhow::ensure!(
            msg.prompt.trim() == prompt.trim() && recorded_attachments.is_empty(),
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        // Legacy `"create"` already enqueues the finalized prompt in `QueueState::Queued`
        // without calling `queue::advance`, so a queued entry proves completion only once
        // delivery has claimed it (`Sending`) or the thread itself holds the queue.
        if msg.state == crate::queue::QueueState::Sending
            || (msg.state == crate::queue::QueueState::Queued
                && legacy_peer_thread_holds_queue(&snapshot, id))
        {
            return Ok(());
        }
    }
    let Ok(items_page) = peer
        .call(Request::ItemsSince {
            thread_id: id.to_owned(),
            after_seq: i64::MAX,
            refresh: vec![request_id.to_owned()],
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        })
        .await
    else {
        return Err(edit_err);
    };
    if let Some(item) = items_page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"].as_str() == Some(request_id))
    {
        let Ok(attachments) = item_attachments(item) else {
            return Err(edit_err);
        };
        let text = item["text"].as_str().unwrap_or_default();
        let recorded_attachments = normalize_attachments(&attachments);
        anyhow::ensure!(
            text.trim() == prompt.trim() && recorded_attachments.is_empty(),
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        return Ok(());
    }
    Err(edit_err)
}

async fn advance_legacy_peer_retry(
    peer: &Peer,
    id: &str,
    request_id: &str,
    prompt: &str,
) -> Result<()> {
    let snapshot = peer.call(Request::Snapshot).await?;
    if let Some(raw_queued) = snapshot["queued"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|msg| msg["threadId"].as_str() == Some(id) && msg["id"].as_str() == Some(request_id))
    {
        let msg: crate::queue::QueuedMessage =
            serde_json::from_value(raw_queued.clone()).context("decoding peer queued message")?;
        let recorded_attachments = normalize_attachments(&msg.attachments);
        anyhow::ensure!(
            msg.prompt.trim() == prompt.trim() && recorded_attachments.is_empty(),
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        if msg.state == crate::queue::QueueState::Queued {
            let edit_action = Action::EditQueued {
                id: id.to_owned(),
                request: request_id.to_owned(),
                prompt: None,
                attachments: None,
                editing: false,
            };
            if let Err(edit_err) = peer
                .call(Request::Act {
                    action: edit_action,
                })
                .await
            {
                verify_legacy_peer_first_message_after_edit_err(
                    peer, id, request_id, prompt, edit_err,
                )
                .await?;
            }
        }
        return Ok(());
    }
    let items_page = peer
        .call(Request::ItemsSince {
            thread_id: id.to_owned(),
            after_seq: i64::MAX,
            refresh: vec![request_id.to_owned()],
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        })
        .await?;
    if let Some(item) = items_page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"].as_str() == Some(request_id))
    {
        let text = item["text"].as_str().unwrap_or_default();
        let recorded_attachments = normalize_attachments(&item_attachments(item)?);
        anyhow::ensure!(
            text.trim() == prompt.trim() && recorded_attachments.is_empty(),
            "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
        );
        return Ok(());
    }
    bail!(
        "Thread {id} was started with a different first message; start a new thread instead of reusing its IDs"
    )
}

async fn create_thread_with_options_peer(
    core: &Core,
    peer: &Peer,
    opts: CreateThreadWithOptionsArgs,
) -> Result<Value> {
    let id = opts
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let request_id = opts
        .request
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let normalized_warp = opts
        .warp
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty());
    ensure_not_foreign_thread(core, &peer.host, &id)?;
    if !peer.runs(crate::link::CREATE_FIRST_MESSAGE_ADVANCE) && !opts.attachments.is_empty() {
        bail!(
            "Linked host {} must be updated before starting a new thread with attachments from a phone",
            peer.name
        );
    }
    if opts.create_worktree && !peer.runs(crate::link::CREATE_FINISHES_SETUP) {
        bail!(
            "Linked host {} must be updated before starting a new thread in a new worktree from a phone",
            peer.name
        );
    }
    let has_initial_message = !opts.prompt.trim().is_empty() || !opts.attachments.is_empty();
    let mut input = build_create_thread_input(core, &opts)?;
    if input["warpProject"] == true && !peer.runs(crate::link::CREATE_WARP_PROJECT) {
        bail!(
            "Linked host {} must be updated before starting a new thread in a warp from a phone",
            peer.name
        );
    }
    if has_initial_message && peer.runs(crate::link::CREATE_FIRST_MESSAGE_ADVANCE) {
        input["firstMessage"] = json!({
            "prompt": opts.prompt,
            "request": request_id,
            "attachments": opts.attachments,
            "advance": true,
        });
        let mut thread = peer
            .call(Request::Workflow {
                thread_id: id,
                operation: "create".to_owned(),
                input: Some(input),
            })
            .await?;
        phone_thread(&mut thread);
        return Ok(thread);
    }
    if has_initial_message {
        input["firstMessage"] = json!({
            "prompt": opts.prompt,
            "request": request_id,
        });
    }
    let mut thread = peer
        .call(Request::Workflow {
            thread_id: id.clone(),
            operation: "create".to_owned(),
            input: Some(input),
        })
        .await?;
    let is_new_thread = thread[crate::peers::NEW_THREAD] == true;
    if !is_new_thread {
        anyhow::ensure!(
            thread["warp"].as_str() == normalized_warp,
            "Thread {id} was started in another warp; start a new thread instead of reusing its ID"
        );
    }
    if has_initial_message {
        #[cfg(test)]
        crate::action::action_pause::at(&id, "phone_created").await;
        if is_new_thread {
            let edit_action = Action::EditQueued {
                id: id.clone(),
                request: request_id.clone(),
                prompt: None,
                attachments: None,
                editing: false,
            };
            if let Err(edit_err) = peer
                .call(Request::Act {
                    action: edit_action,
                })
                .await
            {
                verify_legacy_peer_first_message_after_edit_err(
                    peer,
                    &id,
                    &request_id,
                    &opts.prompt,
                    edit_err,
                )
                .await?;
            }
        } else {
            advance_legacy_peer_retry(peer, &id, &request_id, &opts.prompt).await?;
        }
        if let Ok(details) = peer
            .call(Request::Workflow {
                thread_id: id,
                operation: "details".to_owned(),
                input: Some(json!({"milestones": "newest"})),
            })
            .await
            && details["thread"].is_object()
        {
            thread = details["thread"].clone();
        }
    }
    phone_thread(&mut thread);
    Ok(thread)
}

fn filter_peer_plan_summaries(mut index: Value, peer_host: &str) -> Value {
    let mut owned_tids = HashSet::new();
    if let Some(threads) = index.get_mut("threads").and_then(Value::as_array_mut) {
        threads.retain(|t| {
            let keep = t["deleted"] != true && t["host"].as_str() == Some(peer_host);
            if keep && let Some(id) = t["id"].as_str().filter(|s| !s.is_empty()) {
                owned_tids.insert(id.to_owned());
            }
            keep
        });
    }
    if let Some(plans) = index.get_mut("plans").and_then(Value::as_array_mut) {
        plans.retain(|p| {
            p["threadId"]
                .as_str()
                .is_some_and(|tid| owned_tids.contains(tid))
                && p.get("host")
                    .and_then(Value::as_str)
                    .is_none_or(|h| h == peer_host)
        });
        for plan in plans.iter_mut() {
            if plan.get("host").is_none() {
                plan["host"] = json!(peer_host);
            }
        }
    }
    if let Some(warps) = index.get_mut("warps").and_then(Value::as_array_mut) {
        warps.retain(is_personal_warp);
    }
    index
}

fn filter_online_peer_plan_summaries(core: &Core, index: Value, peer_host: &str) -> Value {
    let mut filtered = filter_peer_plan_summaries(index, peer_host);
    if let Some(threads) = filtered.get_mut("threads").and_then(Value::as_array_mut) {
        threads.retain(|t| {
            t["id"]
                .as_str()
                .is_some_and(|tid| !is_known_foreign_thread(core, peer_host, tid))
        });
    }
    if let Some(plans) = filtered.get_mut("plans").and_then(Value::as_array_mut) {
        plans.retain(|p| {
            p["threadId"]
                .as_str()
                .is_some_and(|tid| !is_known_foreign_thread(core, peer_host, tid))
        });
    }
    filtered
}

fn peer_owned_artifact_thread_ids(
    core: &Core,
    summaries: &Value,
    peer_host: &str,
) -> HashSet<String> {
    summaries["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["deleted"] != true && t["host"].as_str() == Some(peer_host))
        .filter_map(|t| t["id"].as_str().filter(|s| !s.is_empty()))
        .filter(|tid| !is_known_foreign_thread(core, peer_host, tid))
        .map(str::to_owned)
        .collect()
}

fn peer_owned_thread_ids_from_snapshot(
    core: &Core,
    snapshot: &Value,
    peer_host: &str,
) -> HashSet<String> {
    snapshot["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["deleted"] != true && t["host"].as_str() == Some(peer_host))
        .filter_map(|t| t["id"].as_str().filter(|s| !s.is_empty()))
        .filter(|tid| !is_known_foreign_thread(core, peer_host, tid))
        .map(str::to_owned)
        .collect()
}

fn strip_brief_scheme(raw: &str) -> &str {
    let trimmed = raw.trim();
    match trimmed.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("brief:") => trimmed[6..].trim(),
        _ => trimmed,
    }
}

async fn read_brief_from_peer(core: &Core, peer: &Peer, args: Value) -> Result<Value> {
    let requested_id = args
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let Some(raw) = requested_id else {
        let raw_index = peer
            .call(Request::Workflow {
                thread_id: String::new(),
                operation: "plans".to_owned(),
                input: Some(json!({"local": true, "summaries": true})),
            })
            .await?;
        let filtered = filter_online_peer_plan_summaries(core, raw_index, &peer.host);
        let briefs: Vec<Value> = filtered["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|artifact| artifact["kind"] == "brief")
            .cloned()
            .collect();
        return Ok(json!({"briefs": briefs, "unreachable": []}));
    };
    let id = strip_brief_scheme(&raw);
    if id.is_empty() {
        bail!("No brief {raw}");
    }
    let (mut brief, owned_tids) = if crate::records::is_id_prefix(id) && id.len() < 36 {
        let raw_index = peer
            .call(Request::Workflow {
                thread_id: String::new(),
                operation: "plans".to_owned(),
                input: Some(json!({"local": true, "summaries": true})),
            })
            .await?;
        let owned = peer_owned_artifact_thread_ids(core, &raw_index, &peer.host);
        let filtered = filter_online_peer_plan_summaries(core, raw_index, &peer.host);
        let needle = id.to_ascii_lowercase();
        let matches: Vec<&str> = filtered["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|artifact| artifact["kind"] == "brief")
            .filter_map(|artifact| artifact["id"].as_str())
            .filter(|cand| cand.to_ascii_lowercase().starts_with(&needle))
            .collect();
        let full_id = match matches.as_slice() {
            [] => bail!("No brief {id}"),
            [single] => (*single).to_owned(),
            _ => bail!("Brief prefix {id} is ambiguous"),
        };
        let fetched = peer
            .call(Request::Workflow {
                thread_id: String::new(),
                operation: "plan".to_owned(),
                input: Some(json!({"id": full_id, "local": true})),
            })
            .await?;
        (fetched, owned)
    } else {
        let full_id = if crate::records::is_id_prefix(id) {
            id.to_ascii_lowercase()
        } else {
            id.to_owned()
        };
        let (fetched, summaries) = tokio::try_join!(
            peer.call(Request::Workflow {
                thread_id: String::new(),
                operation: "plan".to_owned(),
                input: Some(json!({"id": full_id, "local": true})),
            }),
            peer.call(Request::Workflow {
                thread_id: String::new(),
                operation: "plans".to_owned(),
                input: Some(json!({"local": true, "summaries": true})),
            }),
        )?;
        let owned = peer_owned_artifact_thread_ids(core, &summaries, &peer.host);
        (fetched, owned)
    };
    if brief.is_null()
        || brief["kind"] != "brief"
        || !brief["threadId"]
            .as_str()
            .is_some_and(|tid| owned_tids.contains(tid))
        || brief
            .get("host")
            .and_then(Value::as_str)
            .is_some_and(|h| h != peer.host)
    {
        bail!("No brief {id}");
    }
    if brief.get("host").is_none() {
        brief["host"] = json!(peer.host);
    }
    Ok(brief)
}

async fn build_plan_local(core: &Core, args: BuildPlanPhoneArgs) -> Result<Value> {
    let plan_id = args.id.trim().to_owned();
    anyhow::ensure!(!plan_id.is_empty(), "Missing plan id");
    let explicit_tid = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let thread_id = {
        let reader = core.state.reader.lock();
        let plan = reader.plan(&plan_id)?;
        let tid = match explicit_tid {
            Some(tid) => {
                if !plan.is_null()
                    && let Some(owner) = plan["threadId"].as_str()
                    && owner != tid
                {
                    bail!("Plan not found in this thread");
                }
                tid
            }
            None => {
                if plan.is_null() {
                    bail!("Plan {plan_id} not found");
                }
                plan["threadId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .context("Plan is missing its owning thread")?
                    .to_owned()
            }
        };
        let thread = reader.thread(&tid)?;
        anyhow::ensure!(
            reader.owns(&thread),
            "Thread {tid} does not belong to host {}",
            core.state.host
        );
        tid
    };
    crate::workflow::execute(
        core,
        &thread_id,
        "build_plan",
        json!({"id": plan_id, "revision": args.revision}),
        false,
    )
    .await?;
    let build_request = core
        .state
        .reader
        .lock()
        .plan(&plan_id)
        .ok()
        .and_then(|p| p.get("buildRequest").cloned())
        .unwrap_or(Value::Null);
    Ok(json!({
        "id": plan_id,
        "threadId": thread_id,
        "builtRevision": args.revision,
        "buildRequest": build_request,
    }))
}

async fn build_plan_peer(core: &Core, peer: &Peer, args: BuildPlanPhoneArgs) -> Result<Value> {
    let plan_id = args.id.trim().to_owned();
    anyhow::ensure!(!plan_id.is_empty(), "Missing plan id");
    let explicit_tid = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let thread_id = match explicit_tid {
        Some(tid) => {
            ensure_not_foreign_thread(core, &peer.host, &tid)?;
            tid
        }
        None => {
            let summaries = peer
                .call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "plans".to_owned(),
                    input: Some(json!({"local": true, "summaries": true})),
                })
                .await?;
            let filtered = filter_online_peer_plan_summaries(core, summaries, &peer.host);
            let found = filtered["plans"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["id"].as_str() == Some(plan_id.as_str()) && p["kind"] != "brief")
                .context(format!("Plan {plan_id} not found"))?;
            found["threadId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("Plan is missing its owning thread")?
                .to_owned()
        }
    };
    peer.call(Request::Workflow {
        thread_id: thread_id.clone(),
        operation: "build_plan".to_owned(),
        input: Some(json!({"id": plan_id, "revision": args.revision})),
    })
    .await?;
    let build_request = peer
        .call(Request::Workflow {
            thread_id: String::new(),
            operation: "plan".to_owned(),
            input: Some(json!({"id": plan_id, "local": true})),
        })
        .await
        .ok()
        .and_then(|p| p.get("buildRequest").cloned())
        .unwrap_or(Value::Null);
    Ok(json!({
        "id": plan_id,
        "threadId": thread_id,
        "builtRevision": args.revision,
        "buildRequest": build_request,
    }))
}

fn normalize_merge_method(raw: Option<&str>) -> Result<&'static str> {
    match raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("squash")
    {
        "squash" => Ok("squash"),
        "rebase" => Ok("rebase"),
        "merge" => Ok("merge"),
        other => bail!("method must be squash, rebase, or merge, got {other:?}"),
    }
}

async fn merge_pr_local(core: &Core, args: MergePrPhoneArgs) -> Result<Value> {
    use rusqlite::OptionalExtension;

    let method = normalize_merge_method(args.method.as_deref())?;
    let url = args
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref u) = url {
        crate::pr::parse_url(u)?;
    }
    let explicit_tid = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let thread_id = {
        let reader = core.state.reader.lock();
        let tid = match explicit_tid {
            Some(tid) => tid,
            None => {
                let Some(ref u) = url else {
                    bail!("Missing threadId or pull request URL");
                };
                reader
                    .conn
                    .query_row(
                        "SELECT thread_id FROM prs
                         WHERE lower(id)=lower(?1)
                           AND thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1)
                         ORDER BY id=?1 DESC LIMIT 1",
                        [u],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .with_context(|| {
                        format!(
                            "No thread on host {} owns pull request {u}; pass threadId",
                            core.state.host
                        )
                    })?
            }
        };
        let thread = reader.thread(&tid)?;
        anyhow::ensure!(
            reader.owns(&thread),
            "Thread {tid} does not belong to host {}",
            core.state.host
        );
        tid
    };
    let mut input = json!({"method": method});
    if let Some(u) = url {
        input["url"] = json!(u);
    }
    crate::workflow::execute(core, &thread_id, "merge_pr", input, false).await
}

async fn merge_pr_peer(core: &Core, peer: &Peer, args: MergePrPhoneArgs) -> Result<Value> {
    let method = normalize_merge_method(args.method.as_deref())?;
    let url = args
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref u) = url {
        crate::pr::parse_url(u)?;
    }
    let explicit_tid = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let thread_id = match explicit_tid {
        Some(tid) => {
            ensure_not_foreign_thread(core, &peer.host, &tid)?;
            let snapshot = peer.call(Request::Snapshot).await?;
            let owned = peer_owned_thread_ids_from_snapshot(core, &snapshot, &peer.host);
            anyhow::ensure!(
                owned.contains(&tid),
                "Thread {tid} does not belong to host {}",
                peer.host
            );
            tid
        }
        None => {
            let Some(ref u) = url else {
                bail!("Missing threadId or pull request URL");
            };
            let (snapshot, pr_index) = tokio::try_join!(
                peer.call(Request::Snapshot),
                peer.call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "pr_index".to_owned(),
                    input: Some(json!({"openOnly": false})),
                }),
            )?;
            let owned = peer_owned_thread_ids_from_snapshot(core, &snapshot, &peer.host);
            let needle = u.to_ascii_lowercase();
            pr_index["prs"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|pr| {
                    let cand_url = pr["url"].as_str().or_else(|| pr["id"].as_str())?;
                    if cand_url.to_ascii_lowercase() != needle {
                        return None;
                    }
                    let tid = pr["threadId"].as_str()?;
                    owned.contains(tid).then(|| tid.to_owned())
                })
                .with_context(|| {
                    format!(
                        "No thread on host {} owns pull request {u}; pass threadId",
                        peer.host
                    )
                })?
        }
    };
    let mut input = json!({"method": method});
    if let Some(u) = url {
        input["url"] = json!(u);
    }
    peer.call(Request::Workflow {
        thread_id,
        operation: "merge_pr".to_owned(),
        input: Some(input),
    })
    .await
}

fn format_items_headers_from_slice(
    thread_id: &str,
    items_slice: &[Value],
    from: i64,
    through: i64,
    limit_bytes: Option<usize>,
) -> Value {
    let limit = crate::sync::bytes(limit_bytes);
    let mut out = Vec::new();
    let mut held = 0usize;
    let mut next = None;
    for raw in items_slice {
        let Some(seq) = raw["seq"].as_i64() else {
            continue;
        };
        if seq < from {
            continue;
        }
        if seq > through {
            break;
        }
        if held >= limit {
            next = Some(seq);
            break;
        }
        let mut item = raw.clone();
        if let Some(output_str) = item
            .pointer("/tool/output")
            .and_then(Value::as_str)
            .map(str::len)
        {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("text");
            }
            if let Some(tool) = item.get_mut("tool").and_then(Value::as_object_mut) {
                tool.remove("output");
                tool.insert("outputBytes".to_owned(), json!(output_str));
            }
        }
        let mut header = crate::turns::entry(item, seq);
        phone_item_answer_fallback(&mut header);
        held += header.to_string().len();
        out.push(header);
    }
    json!({"threadId": thread_id, "items": out, "next": next})
}

fn format_body_chunk_from_item(args: &crate::item_pages::BodyArgs, item: &Value) -> Result<Value> {
    use sha2::{Digest, Sha256};

    let whole = match args.part {
        crate::item_pages::Part::Text => item["text"].as_str().unwrap_or_default(),
        crate::item_pages::Part::Output => item
            .pointer("/tool/output")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    };
    anyhow::ensure!(
        whole.is_char_boundary(args.offset),
        "Offset {} is not the start of a character in the {} bytes of item {}",
        args.offset,
        whole.len(),
        args.item_id
    );
    let mut end = whole
        .len()
        .min(args.offset + crate::sync::bytes(args.limit_bytes));
    while !whole.is_char_boundary(end) {
        end -= 1;
    }
    Ok(json!({
        "threadId": args.thread_id,
        "itemId": args.item_id,
        "bytes": whole.len(),
        "hash": hex::encode(Sha256::digest(whole.as_bytes())),
        "offset": args.offset,
        "text": &whole[args.offset..end],
        "next": (end < whole.len()).then_some(end),
    }))
}

async fn answer_offline_peer(core: &Core, peer: &Peer, call: &str, args: Value) -> Result<Value> {
    match call {
        "transcript_page" => {
            let TranscriptArgs {
                thread_id, before, ..
            } = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &thread_id)?;
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            let peer_name = peer.name.clone();
            let since = peer.session.state()["since"].as_str().map(str::to_owned);
            let mut page = tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let thread = reader
                    .find_thread(&thread_id)?
                    .filter(|t| !t.deleted && t.host == peer_host)
                    .with_context(|| {
                        format!(
                            "Linked host {peer_name} is offline and thread {thread_id} is not cached locally"
                        )
                    })?;
                let mut page = reader.transcript_page(&thread.id, before)?;
                let mut marker = json!({
                    "host": peer_name,
                    "state": "offline",
                });
                if let Some(since) = since {
                    marker["since"] = json!(since);
                }
                page["stale"] = marker;
                Ok(page)
            })
            .await
            .context("joining offline peer transcript page")??;
            apply_phone_transcript_fallback(&mut page);
            Ok(page)
        }
        "snapshot" => {
            let snap_args =
                serde_json::from_value::<Option<SnapshotArgs>>(args)?.unwrap_or_default();
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            let cached_repos = peer.repo_urls.lock().clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let mut snapshot = reader.startup_snapshot()?;
                let mut repo_urls = reader.repo_urls().unwrap_or_default();
                if let Some(map) = cached_repos.as_object() {
                    for (tid, url) in map {
                        if let Some(u) = url.as_str() {
                            repo_urls.insert(tid.clone(), u.to_owned());
                        }
                    }
                }
                snapshot["repoUrls"] = json!(repo_urls);
                snapshot["warps"] = json!(reader.warps()?);
                Ok(phone_snapshot_from_peer(
                    snapshot,
                    &peer_host,
                    offline_phone_capabilities(),
                    snap_args,
                ))
            })
            .await
            .context("joining offline peer snapshot")?
        }
        "sync" if args["replica"] == true => offline_peer_replica_sync(core, peer, args).await,
        "needs" => Ok(crate::mobile_needs::read_peer(peer)),
        "dashboard" => {
            let dash_args = serde_json::from_value::<Option<crate::mobile_dashboard::Args>>(args)?
                .unwrap_or_default();
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            tokio::task::spawn_blocking(move || {
                crate::mobile_dashboard::read_for_host(
                    &core_cl.state.reader.lock(),
                    Some(&peer_host),
                    dash_args,
                )
            })
            .await
            .context("joining offline peer dashboard")?
        }
        "plans" => {
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                Ok(filter_peer_plan_summaries(
                    reader.plan_summaries()?,
                    &peer_host,
                ))
            })
            .await
            .context("joining offline peer plans")?
        }
        "plan" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .context("Missing plan id")?
                .to_owned();
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let mut plan = reader.plan(&id)?;
                if !plan.is_null() {
                    let owned = plan["threadId"]
                        .as_str()
                        .and_then(|tid| reader.find_thread(tid).ok().flatten())
                        .is_some_and(|t| !t.deleted && t.host == peer_host);
                    if !owned {
                        return Ok(Value::Null);
                    }
                    if plan.get("host").is_none() {
                        plan["host"] = json!(peer_host);
                    }
                }
                Ok(plan)
            })
            .await
            .context("joining offline peer plan")?
        }
        "read_brief" => {
            let requested_id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            let peer_name = peer.name.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let Some(raw) = requested_id else {
                    let filtered = filter_peer_plan_summaries(reader.plan_summaries()?, &peer_host);
                    let briefs: Vec<Value> = filtered["plans"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|artifact| artifact["kind"] == "brief")
                        .cloned()
                        .collect();
                    return Ok(json!({
                        "briefs": briefs,
                        "unreachable": [{"name": peer_name, "error": "offline"}],
                    }));
                };
                let id = strip_brief_scheme(&raw);
                if id.is_empty() {
                    bail!("No brief {raw}");
                }
                let mut matches: Vec<Value> = reader
                    .plans_matching(id)?
                    .into_iter()
                    .filter(|item| {
                        item["kind"] == "brief"
                            && item["threadId"]
                                .as_str()
                                .and_then(|tid| reader.find_thread(tid).ok().flatten())
                                .is_some_and(|t| !t.deleted && t.host == peer_host)
                    })
                    .collect();
                match matches.len() {
                    0 => bail!(
                        "Linked host {peer_name} is offline and brief {id} is not cached locally"
                    ),
                    1 => {
                        let mut brief = matches.remove(0);
                        if brief.get("host").is_none() {
                            brief["host"] = json!(peer_host);
                        }
                        Ok(brief)
                    }
                    _ => bail!("Brief prefix {id} is ambiguous"),
                }
            })
            .await
            .context("joining offline peer read_brief")?
        }
        "items" => {
            let item_args: crate::item_pages::ItemsArgs = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &item_args.thread_id)?;
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            let peer_name = peer.name.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let found = reader
                    .find_thread(&item_args.thread_id)?
                    .filter(|t| !t.deleted && t.host == peer_host)
                    .with_context(|| {
                        format!(
                            "Linked host {peer_name} is offline and thread {} is not cached locally",
                            item_args.thread_id
                        )
                    })?;
                // Read as this host's own items are: tool output is left
                // out before a row leaves the database, and nothing is read
                // past the page.
                let mut page = crate::item_pages::stored_headers(
                    &reader.conn,
                    crate::item_pages::ItemsArgs {
                        thread_id: found.id,
                        ..item_args
                    },
                )?;
                for item in page
                    .get_mut("items")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    phone_item_answer_fallback(item);
                }
                Ok(page)
            })
            .await
            .context("joining offline peer items")?
        }
        "body" => {
            let body_args: crate::item_pages::BodyArgs = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &body_args.thread_id)?;
            let core_cl = core.clone();
            let peer_host = peer.host.clone();
            let peer_name = peer.name.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let reader = core_cl.state.reader.lock();
                let found = reader
                    .find_thread(&body_args.thread_id)?
                    .filter(|t| !t.deleted && t.host == peer_host)
                    .with_context(|| {
                        format!(
                            "Linked host {peer_name} is offline and thread {} is not cached locally",
                            body_args.thread_id
                        )
                    })?;
                let item = reader
                    .item(&found.id, &body_args.item_id)?
                    .with_context(|| {
                        format!(
                            "Linked host {peer_name} is offline and item {} is not cached locally",
                            body_args.item_id
                        )
                    })?;
                format_body_chunk_from_item(&body_args, &item)
            })
            .await
            .context("joining offline peer body")?
        }
        _ => bail!(
            "Linked host {} ({}) is offline (not connected)",
            peer.name,
            peer.host
        ),
    }
}

async fn offline_peer_replica_sync(core: &Core, peer: &Peer, args: Value) -> Result<Value> {
    let parsed: crate::sync::ReplicaArgs = serde_json::from_value(args)?;
    let core_cl = core.clone();
    let peer_host = peer.host.clone();
    let cached_needs = peer.needs_human.lock().clone();
    let cached_repos = peer.repo_urls.lock().clone();
    let emitted = core
        .state
        .emit_seq
        .load(std::sync::atomic::Ordering::Acquire);
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let reader = core_cl.state.reader.lock();
        let tx = reader.conn.unchecked_transaction()?;
        let head = crate::log::head(&tx)?;
        let hub_gen = crate::log::generation(&tx)?;
        let offline_gen = format!("offline:{hub_gen}:{peer_host}");
        let max_bytes = if parsed.boot.is_some() {
            256 * 1024
        } else {
            60 * 1024
        };
        let limit = parsed.limit_bytes.unwrap_or(16 * 1024).clamp(1024, max_bytes);

        let build_thread_entry = |tid: &str, view: Option<&crate::model::Thread>, refreshed: bool| -> Result<Value> {
            let mut row = json!({});
            match view {
                Some(view) => {
                    row["flags"] = json!(view.flags);
                    row["thread"] = json!(view);
                    let db_max_seq: Option<i64> = tx
                        .query_row(
                            "SELECT max(seq) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1",
                            [tid],
                            |r| r.get(0),
                        )
                        .ok()
                        .flatten();
                    if let Some(seq) = db_max_seq {
                        row["items"] = json!(true);
                        row["maxItemSeq"] = json!(seq);
                    }
                    let mut open: Vec<Value> = rows(
                        &tx,
                        "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_replica_refresh
                            WHERE thread_id=?1 AND (json_extract(body,'$.state') IN ('running','pending')
                                OR (json_extract(body,'$.kind') IN ('system','question','approval') AND json_extract(body,'$.state')!='resolved'))
                            ORDER BY seq",
                        [tid],
                    )?
                    .into_iter()
                    .filter(crate::sync::open_item)
                    .collect();
                    for item in &mut open {
                        phone_item_answer_fallback(item);
                    }
                    row["openItems"] = json!(open);
                }
                None => row["gone"] = json!(true),
            }
            if refreshed {
                row["refreshed"] = json!(true);
            }
            Ok(json!({"tbl": "thread", "key": tid, "thread": tid, "row": row}))
        };

        if let Some(boot) = &parsed.boot {
            let through = match parsed.through {
                None => head,
                Some(t) if parsed.generation == offline_gen => crate::log::Seq(t),
                Some(_) => return Ok(json!({"rebase": true})),
            };
            let ids: Vec<String> = tx
                .prepare_cached(
                    "SELECT id FROM threads
                     WHERE json_extract(body,'$.host')=?1
                       AND coalesce(json_extract(body,'$.deleted'),0)=0
                       AND id>?2
                     ORDER BY id LIMIT 256",
                )?
                .query_map(rusqlite::params![peer_host, boot], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut found_threads = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(t) = reader.find_thread(id)?.filter(|t| !t.deleted && t.host == peer_host) {
                    found_threads.push(t);
                }
            }
            let views: HashMap<String, crate::model::Thread> = reader
                .views(&found_threads)?
                .into_iter()
                .map(|t| (t.id.clone(), t))
                .collect();
            let mut entries = Vec::new();
            let mut used = 256usize;
            let mut last_id: Option<String> = None;
            let mut next: Option<String> = None;
            for id in &ids {
                let thread_ent = build_thread_entry(id, views.get(id), false)?;
                let mut thread_batch = vec![thread_ent];
                let queued = reader.queued(Some(id))?;
                if !queued.is_empty() {
                    let flags = views.get(id).map(|v| &v.flags);
                    thread_batch.push(json!({
                        "tbl": "queue",
                        "key": id,
                        "thread": id,
                        "row": {"flags": flags},
                    }));
                    for msg in queued {
                        let mut msg_val = serde_json::to_value(msg)?;
                        phone_item_answer_fallback(&mut msg_val);
                        let key = msg_val["id"].clone();
                        thread_batch.push(json!({
                            "tbl": "queued",
                            "key": key,
                            "thread": id,
                            "row": msg_val,
                        }));
                    }
                }
                let pending = reader.inbox_pending(id)?;
                if pending > 0 {
                    thread_batch.push(json!({
                        "tbl": "inbox",
                        "key": id,
                        "thread": id,
                        "row": pending,
                    }));
                }
                let batch_bytes: usize = thread_batch
                    .iter()
                    .map(|e| crate::peers::json_bytes(e) + 1)
                    .sum();
                if last_id.is_some() && used + batch_bytes > limit {
                    next = last_id.clone();
                    break;
                }
                used += batch_bytes;
                last_id = Some(id.clone());
                entries.extend(thread_batch);
            }
            if next.is_none() && ids.len() == 256 {
                next = ids.last().cloned();
            }
            let is_last = next.is_none();
            if is_last {
                for req in reader.outstanding_requests()? {
                    let owned_req = req["threadId"]
                        .as_str()
                        .and_then(|tid| reader.find_thread(tid).ok().flatten())
                        .is_some_and(|t| t.host == peer_host);
                    if owned_req {
                        let key = req["id"].as_str().unwrap_or_default().to_owned();
                        let callee = req["threadId"].clone();
                        entries.push(json!({
                            "tbl": "request",
                            "key": key,
                            "thread": callee,
                            "row": req,
                        }));
                    }
                }
                for warp in reader.warps()? {
                    if warp.shared_host.is_none() {
                        entries.push(json!({"tbl": "warp", "key": warp.id, "row": warp}));
                    }
                }
                for dissolved in reader.dissolved_warps()? {
                    entries.push(json!({"tbl": "dissolved", "key": dissolved, "row": true}));
                }
                for (idx, need) in cached_needs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| {
                        item.get("ownerHost")
                            .and_then(Value::as_str)
                            .is_none_or(|h| h == peer_host)
                            && item
                                .get("host")
                                .and_then(Value::as_str)
                                .is_none_or(|h| h == peer_host)
                    })
                    .enumerate()
                {
                    let mut row = need.clone();
                    if row.get("ownerHost").is_none() {
                        row["ownerHost"] = json!(peer_host);
                    }
                    let thread = row["threadId"].clone();
                    entries.push(json!({
                        "tbl": "need",
                        "key": idx.to_string(),
                        "thread": thread,
                        "row": row,
                    }));
                }
                let mut repo_map = reader.repo_urls().unwrap_or_default();
                if let Some(obj) = cached_repos.as_object() {
                    for (tid, url) in obj {
                        if let Some(u) = url.as_str() {
                            repo_map.insert(tid.clone(), u.to_owned());
                        }
                    }
                }
                for (tid, url) in repo_map {
                    if reader
                        .find_thread(&tid)?
                        .is_some_and(|t| !t.deleted && t.host == peer_host)
                    {
                        entries.push(json!({
                            "tbl": "repo",
                            "key": tid,
                            "thread": tid,
                            "row": url,
                        }));
                    }
                }
            }
            return Ok(json!({
                "entries": entries,
                "generation": offline_gen,
                "through": through,
                "next": next,
                "requests": is_last,
                "warps": is_last,
                "needs": is_last,
                "emptyUnnamed": true,
                "boot": true,
                "emitSeq": emitted,
            }));
        }

        let Some(after) = parsed.after else {
            bail!("a replica read names a cursor (after) or a boot page (boot)");
        };
        if parsed.generation != offline_gen || after > head.0 {
            return Ok(json!({"rebase": true}));
        }
        let mut entries = Vec::new();
        if !parsed.refresh.is_empty() {
            let mut found = Vec::new();
            for tid in &parsed.refresh {
                if let Some(t) = reader.find_thread(tid)?.filter(|t| !t.deleted && t.host == peer_host) {
                    found.push(t);
                }
            }
            let views: HashMap<String, crate::model::Thread> = reader
                .views(&found)?
                .into_iter()
                .map(|t| (t.id.clone(), t))
                .collect();
            for tid in &parsed.refresh {
                entries.push(build_thread_entry(tid, views.get(tid), true)?);
            }
        }
        Ok(json!({
            "entries": entries,
            "generation": offline_gen,
            "through": head,
            "more": false,
            "requests": false,
            "warps": false,
            "needs": false,
            "queuedAll": false,
            "inboxAll": false,
            "emitSeq": emitted,
        }))
    })
    .await
    .context("joining offline peer replica sync")?
}

async fn answer_peer(
    core: &Core,
    peer: &Peer,
    device: &str,
    call: &str,
    args: Value,
) -> Result<Value> {
    match call {
        "snapshot" => {
            let args = serde_json::from_value::<Option<SnapshotArgs>>(args)?.unwrap_or_default();
            let snapshot = peer.call(Request::Snapshot).await?;
            let capabilities = proxied_phone_capabilities(core, peer, &snapshot);
            Ok(phone_snapshot_from_peer(
                snapshot,
                &peer.host,
                capabilities,
                args,
            ))
        }
        "direct_pair" => {
            anyhow::ensure!(
                !is_shared_hub(core) && !peer.is_shared(),
                "Direct phone pairing is not available for shared hosts"
            );
            anyhow::ensure!(
                peer.runs(crate::link::PHONE_PAIR_OFFER),
                "Linked host {} does not support direct phone pairing yet; update River Pilot there",
                peer.name
            );
            let core_cl = core.clone();
            let dev = device.to_owned();
            let phone =
                tokio::task::spawn_blocking(move || core_cl.state.store.lock().paired_phone(&dev))
                    .await
                    .context("checking paired phone")??
                    .context("This phone is not paired with this River Pilot, or was removed")?;
            let key = crate::phone_pairing::ValidatedP256Key::decode(&phone.public_key)
                .map_err(|r| anyhow::anyhow!("Paired phone public key is invalid: {r}"))?;
            anyhow::ensure!(
                key.device_id() == device,
                "Paired phone key does not match authenticated device"
            );
            let reply = peer
                .call(Request::PhonePairOffer {
                    public_key: phone.public_key,
                })
                .await?;
            let offer: crate::phones::DevicePairOffer =
                serde_json::from_value(reply).context("reading direct pairing offer")?;
            anyhow::ensure!(
                offer
                    .link
                    .starts_with(river_pilot_relay_protocol::direct::LINK_PREFIX)
                    && offer.host == peer.host,
                "Linked host {} returned an invalid direct pairing offer",
                peer.name
            );
            let name = if offer.name.is_empty() {
                peer.name.clone()
            } else {
                offer.name
            };
            Ok(
                json!({ "link": offer.link, "host": peer.host, "name": name, "expiresAt": offer.expires_at }),
            )
        }
        "transcript_page" => {
            let TranscriptArgs {
                thread_id,
                before,
                allow_stale,
            } = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &thread_id)?;
            let mut page = match peer
                .call(Request::TranscriptPage {
                    thread_id: thread_id.clone(),
                    before,
                    allow_stale,
                    lean: false,
                })
                .await
            {
                Ok(reply) => reply,
                Err(err) if allow_stale && format!("{err:#}").contains(crate::link::LINK_ERROR) => {
                    let core_cl = core.clone();
                    let peer_host = peer.host.clone();
                    let peer_name = peer.name.clone();
                    tokio::task::spawn_blocking(move || -> Result<Value> {
                        let reader = core_cl.state.reader.lock();
                        let _snapshot = reader
                            .conn
                            .is_autocommit()
                            .then(|| reader.conn.unchecked_transaction())
                            .transpose()?;
                        let thread = reader
                            .find_thread(&thread_id)?
                            .filter(|t| !t.deleted && t.host == peer_host)
                            .with_context(|| format!("{err}"))?;
                        let mut fallback = reader.transcript_page(&thread.id, before)?;
                        fallback["stale"] = json!({
                            "host": peer_name,
                            "state": "fetching",
                        });
                        Ok(fallback)
                    })
                    .await
                    .context("joining allow_stale peer transcript fallback")??
                }
                Err(err) => return Err(err),
            };
            apply_phone_transcript_fallback(&mut page);
            Ok(page)
        }
        "directory" => {
            peer.call(Request::Pull {
                call: call.to_owned(),
                args,
                bulk: false,
            })
            .await
        }
        "sync" | "turns" => {
            let is_replica = call == "sync" && args["replica"].as_bool() == Some(true);
            let mut reply = peer
                .call(Request::Pull {
                    call: call.to_owned(),
                    args,
                    bulk: false,
                })
                .await?;
            phone_sync_answer_fallback(&mut reply);
            if is_replica
                && reply["more"].as_bool() != Some(true)
                && reply["next"].is_null()
                && reply["bootTailPartial"].as_bool() != Some(true)
            {
                reply["capabilities"] = proxied_phone_capabilities(core, peer, &Value::Null);
            }
            Ok(reply)
        }
        "dashboard" => {
            let dash_args = serde_json::from_value::<Option<crate::mobile_dashboard::Args>>(args)?
                .unwrap_or_default();
            let open = crate::mobile_dashboard::normalize_open(dash_args.open)?;
            let open_len = open.len();
            let (snapshot, pr_index, status_activity) = tokio::try_join!(
                peer.call(Request::Snapshot),
                peer.call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "pr_index".to_owned(),
                    input: Some(json!({"openOnly": true})),
                }),
                peer.call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "status_activity".to_owned(),
                    input: Some(json!({
                        "local": true,
                        "limit": crate::mobile_dashboard::ROW_LIMIT,
                        "open": open,
                    })),
                }),
            )?;
            let owned_tids = peer_owned_thread_ids_from_snapshot(core, &snapshot, &peer.host);
            crate::mobile_dashboard::format_peer_dashboard(
                &peer.host,
                &pr_index,
                &status_activity,
                open_len,
                |tid| owned_tids.contains(tid),
            )
        }
        "plans" => {
            let reply = peer
                .call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "plans".to_owned(),
                    input: Some(json!({"local": true, "summaries": true})),
                })
                .await?;
            Ok(filter_online_peer_plan_summaries(core, reply, &peer.host))
        }
        "plan" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .context("Missing plan id")?
                .to_owned();
            let (mut plan, summaries) = tokio::try_join!(
                peer.call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "plan".to_owned(),
                    input: Some(json!({"id": id, "local": true})),
                }),
                peer.call(Request::Workflow {
                    thread_id: String::new(),
                    operation: "plans".to_owned(),
                    input: Some(json!({"local": true, "summaries": true})),
                }),
            )?;
            if !plan.is_null() {
                let owned_tids = peer_owned_artifact_thread_ids(core, &summaries, &peer.host);
                let owned = plan["threadId"]
                    .as_str()
                    .is_some_and(|tid| owned_tids.contains(tid))
                    && plan
                        .get("host")
                        .and_then(Value::as_str)
                        .is_none_or(|h| h == peer.host);
                if !owned {
                    return Ok(Value::Null);
                }
                if plan.get("host").is_none() {
                    plan["host"] = json!(peer.host);
                }
            }
            Ok(plan)
        }
        "read_brief" => read_brief_from_peer(core, peer, args).await,
        "build_plan" => {
            let build_args: BuildPlanPhoneArgs = serde_json::from_value(args)?;
            build_plan_peer(core, peer, build_args).await
        }
        "merge_pr" => {
            let merge_args: MergePrPhoneArgs = serde_json::from_value(args)?;
            merge_pr_peer(core, peer, merge_args).await
        }
        "models" => {
            let list = peer
                .call(Request::Backend {
                    method: "models".to_owned(),
                    params: json!({}),
                })
                .await?;
            if list.get("defaultModel").is_some() {
                Ok(list)
            } else {
                Ok(phone_models(&crate::config::Config::default(), list))
            }
        }
        "items" => {
            let item_args: crate::item_pages::ItemsArgs = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &item_args.thread_id)?;
            let page = peer
                .call(Request::ItemsSince {
                    thread_id: item_args.thread_id.clone(),
                    after_seq: item_args.from.saturating_sub(1),
                    refresh: Vec::new(),
                    gone_after: None,
                    confirm: Vec::new(),
                    limit_bytes: Some(256 * 1024),
                    changed: false,
                })
                .await?;
            if page["missing"] == true {
                bail!("This host lists no thread {}", item_args.thread_id);
            }
            let slice = page["items"].as_array().map_or(&[][..], Vec::as_slice);
            let mut formatted = format_items_headers_from_slice(
                &item_args.thread_id,
                slice,
                item_args.from,
                item_args.through,
                item_args.limit_bytes,
            );
            if formatted["next"].is_null()
                && page["more"] == true
                && let Some(last_seq) = slice.last().and_then(|item| item["seq"].as_i64())
                && last_seq < item_args.through
            {
                formatted["next"] = json!(last_seq.saturating_add(1));
            }
            Ok(formatted)
        }
        "body" => {
            let body_args: crate::item_pages::BodyArgs = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &body_args.thread_id)?;
            let reply = peer
                .call(Request::ItemsSince {
                    thread_id: body_args.thread_id.clone(),
                    after_seq: i64::MAX,
                    refresh: vec![body_args.item_id.clone()],
                    gone_after: None,
                    confirm: Vec::new(),
                    limit_bytes: None,
                    changed: false,
                })
                .await?;
            if reply["missing"] == true {
                bail!("This host lists no thread {}", body_args.thread_id);
            }
            let item = reply["items"]
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|i| i["id"].as_str() == Some(body_args.item_id.as_str()))
                })
                .with_context(|| {
                    format!(
                        "Thread {} has no item {}",
                        body_args.thread_id, body_args.item_id
                    )
                })?;
            format_body_chunk_from_item(&body_args, item)
        }
        "pr_check_log" => {
            let PrCheckLogArgs {
                thread_id,
                url,
                check,
            } = serde_json::from_value(args)?;
            anyhow::ensure!(!thread_id.trim().is_empty(), "Missing threadId");
            ensure_not_foreign_thread(core, &peer.host, &thread_id)?;
            let mut input = json!({"check": check});
            if let Some(url) = url.filter(|u| !u.trim().is_empty()) {
                input["url"] = json!(url);
            }
            peer.call(Request::Workflow {
                thread_id,
                operation: "pr_check_log".to_owned(),
                input: Some(input),
            })
            .await
        }
        "list_dir" => {
            peer.call(Request::Backend {
                method: "list_dir".to_owned(),
                params: args,
            })
            .await
        }
        "create_thread" => {
            let args: NewThreadArgs = serde_json::from_value(args)?;
            anyhow::ensure!(
                !args.prompt.trim().is_empty(),
                "A new thread needs a first message"
            );
            create_thread_with_options_peer(
                core,
                peer,
                CreateThreadWithOptionsArgs {
                    id: Some(args.id),
                    request: Some(args.request),
                    prompt: args.prompt,
                    warp: args.warp,
                    cwd: None,
                    create_worktree: false,
                    branch: None,
                    model: None,
                    effort: None,
                    context_window: None,
                    title: None,
                    attachments: Vec::new(),
                },
            )
            .await
        }
        "create_thread_with_options" => {
            let opts: CreateThreadWithOptionsArgs = serde_json::from_value(args)?;
            create_thread_with_options_peer(core, peer, opts).await
        }
        "create_worktree" => {
            let CreateWorktreePhoneArgs {
                thread_id,
                branch,
                destination,
            } = serde_json::from_value(args)?;
            ensure_not_foreign_thread(core, &peer.host, &thread_id)?;
            let mut input = json!({});
            if let Some(branch) = branch.filter(|b| !b.trim().is_empty()) {
                input["branch"] = json!(branch);
            }
            if let Some(dest) = destination.filter(|d| !d.trim().is_empty()) {
                crate::legacy::reject_remote_cwd(&dest)?;
                input["destination"] = json!(dest);
            }
            let mut reply = peer
                .call(Request::Workflow {
                    thread_id,
                    operation: "create_worktree".to_owned(),
                    input: Some(input),
                })
                .await?;
            phone_thread(&mut reply);
            Ok(reply)
        }
        "act" => {
            let ActArgs { mut action } = serde_json::from_value(args)?;
            prepare_proxied_action(core, peer, &mut action)?;
            // Bare `act` carries no command receipt, so match `#31617` by
            // steering phone sends for peers that preserve unanswered questions
            // on Steer (`RIVER_PILOT_EVENTS`). Legacy peers without it stay on
            // `Queue` (already downgraded in `prepare_proxied_action`).
            if peer.runs(crate::link::RIVER_PILOT_EVENTS) {
                crate::action::steer_from_phone(&Actor::RemoteControl, &mut action);
            }
            // Older peers that advertise `COMMAND_SET_PLACEMENT` can still
            // forward bare `Request::Act` transitively, whereas
            // `Request::Command` refuses non-owning hosts on every build.
            let request = Request::Act {
                action: action.clone(),
            };
            // Reversible moves carry a gesture token. The owner derives the
            // same receipt id from it whether the phone calls here or directly.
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
            // For River Pilot peers (`RIVER_PILOT_EVENTS`), preserve the phone's
            // `delivery` on `command` so receipts owned by an older pre-#31617
            // exact-digest peer keep their digest across route changes and
            // retries (legacy peers without `RIVER_PILOT_EVENTS` were downgraded
            // to `Queue` in `prepare_proxied_action` above).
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
        "needs" => Ok(crate::mobile_needs::read_peer(peer)),
        "read_image" => {
            let ImageArgs { path, cwd } = serde_json::from_value(args)?;
            anyhow::ensure!(
                !crate::session::has_git_metadata_component(std::path::Path::new(&path))
                    && !crate::session::has_git_metadata_component(std::path::Path::new(&cwd)),
                "Image read refuses Git metadata path: {path}"
            );
            peer.call(Request::ReadImage {
                path,
                cwd,
                host: None,
                known: None,
            })
            .await
        }
        "read_attachment_preview" => {
            anyhow::ensure!(
                peer.runs(crate::link::ATTACHMENT_PREVIEW)
                    && peer.runs(crate::link::PHONE_ATTACHMENT_PREVIEW),
                "Linked host {} does not support phone attachment previews yet; update River Pilot there",
                peer.name
            );
            let AttachmentPreviewArgs { path, cwd, known } = serde_json::from_value(args)?;
            anyhow::ensure!(
                !crate::session::has_git_metadata_component(std::path::Path::new(&path))
                    && !crate::session::has_git_metadata_component(std::path::Path::new(&cwd)),
                "Attachment preview refuses Git metadata path: {path}"
            );
            peer.call(Request::ReadAttachmentPreview {
                path,
                cwd,
                host: None,
                known,
            })
            .await
        }
        "read_attachment_slice" => {
            anyhow::ensure!(
                peer.runs(crate::link::ATTACHMENT_SLICE),
                "Linked host {} does not support attachment downloads yet; update River Pilot there",
                peer.name
            );
            peer.call(attachment_slice_request(args)?).await
        }
        "read_media_slice" => {
            anyhow::ensure!(
                peer.runs(crate::link::MEDIA_SLICE),
                "Linked host {} does not support video streaming slices yet; update River Pilot there",
                peer.name
            );
            let SliceArgs {
                path,
                cwd,
                offset,
                length,
            } = serde_json::from_value(args)?;
            anyhow::ensure!(
                !crate::session::has_git_metadata_component(std::path::Path::new(&path))
                    && !crate::session::has_git_metadata_component(std::path::Path::new(&cwd)),
                "Media read refuses Git metadata path: {path}"
            );
            peer.call(Request::ReadMediaSlice {
                path,
                cwd,
                offset,
                length,
                host: None,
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
            let host = core.clone();
            let mut snapshot = tokio::task::spawn_blocking(move || {
                phone_snapshot(&host.state.reader.lock(), args)
            })
            .await
            .context("joining the remote snapshot")??;
            advertise_local_capabilities(core, &mut snapshot);
            Ok(snapshot)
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
            let TranscriptArgs {
                thread_id,
                before,
                allow_stale,
            } = serde_json::from_value(args)?;
            let mut page =
                crate::session::transcript_page_with_stale(core, thread_id, before, allow_stale)
                    .await?;
            apply_phone_transcript_fallback(&mut page);
            Ok(page)
        }
        "directory" => crate::sync::answer(core, call, args).await,
        "sync" | "turns" => {
            let is_replica = call == "sync" && args["replica"].as_bool() == Some(true);
            let mut reply = crate::sync::answer(core, call, args).await?;
            phone_sync_answer_fallback(&mut reply);
            if is_replica
                && reply["more"].as_bool() != Some(true)
                && reply["next"].is_null()
                && reply["bootTailPartial"].as_bool() != Some(true)
            {
                reply["capabilities"] = phone_capabilities();
                advertise_local_capabilities(core, &mut reply);
            }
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
        "act" | "command" => {
            let (command, action) = if call == "command" {
                let CommandArgs { command, action } = serde_json::from_value(args)?;
                (Some(command), action)
            } else {
                (None, serde_json::from_value::<ActArgs>(args)?.action)
            };
            let reversible = matches!(
                action,
                Action::PlaceWithUndo { .. } | Action::UndoPlacement { .. }
            );
            let request = Request::Act { action }.once(command);
            let mut reply =
                crate::session::handle_in(core, Actor::RemoteControl, request, None).await?;
            if reversible
                && reply[crate::receipts::REPEATED] != true
                && reply != json!({"placementRefused": true})
            {
                phone_thread(&mut reply);
            }
            Ok(reply)
        }
        "github_cli_status" => {
            if is_shared_hub(core)
                || !(args.is_null() || args.as_object().is_some_and(|args| args.is_empty()))
            {
                bail!("GitHub status requires a direct personal connection and no arguments");
            }
            crate::github_cli::read(core).await
        }
        "models" => models(core).await,
        "account_limits" if !is_shared_hub(core) => {
            Ok(crate::provider_limits::phone::read(core, crate::provider::presets()).await)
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
            crate::session::handle_in(
                core,
                Actor::RemoteControl,
                Request::ReadImage {
                    path,
                    cwd,
                    host: None,
                    known: None,
                },
                None,
            )
            .await
        }
        "read_attachment_preview" => {
            let AttachmentPreviewArgs { path, cwd, known } = serde_json::from_value(args)?;
            crate::session::handle_in(
                core,
                Actor::RemoteControl,
                Request::ReadAttachmentPreview {
                    path,
                    cwd,
                    host: None,
                    known,
                },
                None,
            )
            .await
        }
        "read_attachment_slice" => {
            crate::session::handle_in(
                core,
                Actor::RemoteControl,
                attachment_slice_request(args)?,
                None,
            )
            .await
        }
        "read_media_slice" => {
            let SliceArgs {
                path,
                cwd,
                offset,
                length,
            } = serde_json::from_value(args)?;
            crate::session::handle_in(
                core,
                Actor::RemoteControl,
                Request::ReadMediaSlice {
                    path,
                    cwd,
                    offset,
                    length,
                    host: None,
                },
                None,
            )
            .await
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
        "build_plan" => {
            let build_args: BuildPlanPhoneArgs = serde_json::from_value(args)?;
            build_plan_local(core, build_args).await
        }
        "merge_pr" => {
            let merge_args: MergePrPhoneArgs = serde_json::from_value(args)?;
            merge_pr_local(core, merge_args).await
        }
        "pr_check_log" => {
            let PrCheckLogArgs {
                thread_id,
                url,
                check,
            } = serde_json::from_value(args)?;
            anyhow::ensure!(!thread_id.trim().is_empty(), "Missing threadId");
            {
                let reader = core.state.reader.lock();
                let thread = reader.thread(&thread_id)?;
                anyhow::ensure!(
                    reader.owns(&thread),
                    "Thread {thread_id} does not belong to host {}",
                    core.state.host
                );
            }
            let mut input = json!({"check": check});
            if let Some(url) = url.filter(|u| !u.trim().is_empty()) {
                input["url"] = json!(url);
            }
            crate::workflow::execute(core, &thread_id, "pr_check_log", input, false).await
        }
        "list_dir" => {
            // A phone is not this computer's user: a shared daemon lists it
            // no folders, as it lists none to a linked host.
            if core.state.config.lock().shared_daemon.enabled {
                bail!("Directory listing is not available on a shared daemon");
            }
            list_dir_local(core, args).await
        }
        "create_thread_with_options" => {
            let opts: CreateThreadWithOptionsArgs = serde_json::from_value(args)?;
            create_thread_with_options_local(core, opts).await
        }
        "create_worktree" => {
            let CreateWorktreePhoneArgs {
                thread_id,
                branch,
                destination,
            } = serde_json::from_value(args)?;
            let mut input = json!({});
            if let Some(branch) = branch.filter(|b| !b.trim().is_empty()) {
                input["branch"] = json!(branch);
            }
            if let Some(dest) = destination.filter(|d| !d.trim().is_empty()) {
                crate::legacy::reject_remote_cwd(&dest)?;
                input["destination"] = json!(dest);
            }
            crate::workflow::execute(core, &thread_id, "create_worktree", input, false).await
        }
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
    let (outcome, thread) = {
        let g = crate::team_sharing::rpcs::lock_share_mutations();
        let a = crate::team_sharing::WarpWriteAuth::unshared_only();
        let mut st = state.store.lock();
        st.import_thread_authorized(manifest, from_host, from_name, (&a, &g))?
    };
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
    for field in ["role", "delegation", "lastUsedAt"] {
        if let Some(value) = thread.get(field).filter(|value| !value.is_null()) {
            row.insert(field.into(), value.clone());
        }
    }
    if thread["delegate"] == true {
        row.insert("delegate".into(), Value::Bool(true));
    }
    if let Some(indicator) = phone_indicator(thread) {
        row.insert("indicator".into(), indicator);
    }
    if sidebar_pending(thread) {
        row.insert("sidebarPending".into(), Value::Bool(true));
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

pub(crate) fn run_name_command(program: &str, args: &[&str]) -> Option<String> {
    river_pilot_harness::environment::may_spawn();
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: scutil and hostname, which start nothing"
    )]
    let output = {
        let mut command = std::process::Command::new(program);
        #[cfg(windows)]
        river_pilot_harness::environment::own_group(&mut command);
        command.args(args).output().ok()
    };
    output
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
}

fn machine_name() -> String {
    run_name_command("scutil", &["--get", "ComputerName"])
        .or_else(|| {
            run_name_command("hostname", &[])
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
