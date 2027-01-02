//! The link's wire: newline-delimited JSON, one `Line` per line, on two
//! connections of distinct types. `Line<ControlMsg>` travels only on the
//! control connection and `Line<DataMsg>` only on the data connection, so a
//! data message cannot be written where a call's reply waits.
//!
//! Every enum is externally tagged, so a `Box<RawValue>` payload is read
//! straight from the line without an intermediate `Value`.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    log::{Batch, Seq},
    session::{PlatformFrame, Request},
};

/// The wire version this build speaks.
pub const PROTOCOL: u32 = 1;

/// The oldest wire version a daemon from this build still serves. A
/// published client and daemon update independently, so once there is a
/// version before `PROTOCOL` this serves it: bump `PROTOCOL` only together
/// with code that still speaks the version before it.
pub const OLDEST_PROTOCOL: u32 = 1;
const _: () = assert!(
    OLDEST_PROTOCOL <= PROTOCOL && (PROTOCOL == 1 || OLDEST_PROTOCOL < PROTOCOL),
    "a daemon must still serve PROTOCOL - 1"
);

/// The oldest client a daemon from this build serves. A daemon may replace
/// a running one only once the published desktop speaks at least this level
/// (`river-pilot-daemon swap-check`); the release manifest records it as
/// `link_level`. Bump it whenever a daemon stops serving older clients.
///
/// 2: the client declares the `hosts` capability.
pub const LINK_LEVEL: u32 = 2;

/// One line on either connection.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Line<M> {
    /// The first line each way: the client says which role the connection
    /// plays, and the daemon echoes it with what it is.
    Hello(Hello),
    /// The daemon's answer to a hello it cannot serve, before it closes.
    Refused {
        reason: String,
    },
    Ping {
        seq: u64,
    },
    Pong {
        seq: u64,
    },
    Msg(M),
}

/// What travels on the control connection: small calls the user waits on,
/// their replies, and the window's focus. Never an event.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMsg {
    Call {
        id: CallId,
        request: Request,
        /// Sent again after the connection it first went out on dropped:
        /// the daemon runs it only if it can answer it from its reply cache
        /// or `Request::replay_safe` says a second run is harmless.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replay: bool,
    },
    Reply {
        id: CallId,
        outcome: Outcome,
    },
    /// The window's focus, and the thread it shows. The daemon marks a
    /// thread read only while it is both its selection and the thread the
    /// focused window shows.
    Focus {
        focused: bool,
        #[serde(default)]
        thread: Option<String>,
    },
}

/// What travels on the data connection: the daemon's events, streaming
/// items as appended text, platform frames, and calls whose replies are
/// large. It may lag; nothing on control waits for it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataMsg {
    Event {
        name: String,
        payload: Box<RawValue>,
    },
    /// A streaming item's text past byte `from` of the copy the client
    /// last received for `(thread, item)`.
    Delta {
        thread: String,
        item: String,
        from: u64,
        append: String,
        /// For a copy that ends the stream: the item's whole payload with an
        /// empty `item.text`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        done: Option<Box<RawValue>>,
        /// The item's `rev` for an intermediate append; older daemons omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<u64>,
        /// The frame's `emitSeq` for an intermediate append; older daemons omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emit_seq: Option<u64>,
    },
    Platform(PlatformFrame),
    /// The client missed frames and must take a fresh snapshot.
    Resync,
    /// App → daemon, in tail mode: stream the log's rows after `after`.
    Tail {
        after: Seq,
        /// The store generation `after` counts in (`log::Batch::generation`).
        #[serde(default)]
        generation: String,
    },
    /// The log's next rows after the app's cursor.
    Batch(Batch),
    /// A running item's newest copy: `whole`, or `append` past byte `from`
    /// of the text this connection last carried for it.
    Live {
        thread: String,
        item: String,
        from: u64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        append: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        whole: Option<Box<RawValue>>,
        /// The item's `rev` for an `append`; a daemon from before revisions sends none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<u64>,
    },
    /// The app's cursor names another store generation, or is past this
    /// log's head: it bootstraps again and sends a new `Tail`.
    Rebase,
    /// Client → daemon: this many more bytes of data lines were handled.
    Credit {
        bytes: u32,
    },
    Call {
        id: CallId,
        request: Request,
    },
    Reply {
        id: CallId,
        outcome: Outcome,
    },
}

/// How the daemon settled a call.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Box<RawValue>),
    Refused(String),
}

/// A daemon capability: a repeated `answer_question` with the same answers
/// changes nothing, so a client may hand over an unconfirmed answer again.
pub const ANSWER_RETRIES: &str = "answer_retries";

/// A daemon capability: it runs `kill_thread_and_tools`.
pub const KILL_THREAD_AND_TOOLS: &str = "kill_thread_and_tools";

/// A daemon capability: it runs `kill_request`, a kill that runs once per
/// id, so a client may send it again until it hears an answer.
pub const KILL_REQUEST: &str = "kill_request";

/// A daemon capability: it answers agent `read_thread` (`agentRead`), owned
/// `state` (`local`), and owned `activity` (`local`) fan-out reads so a hub's
/// local agents see live remote state without waiting on replication catch-up.
pub const PEER_AGENT_READS: &str = "peer_agent_reads";

/// A client or peer capability: its streaming `delta::Decoder` applies optional
/// `rev` and `emitSeq` fields on `DataMsg::Delta`, allowing the daemon's
/// `delta::Encoder` to delta-encode running chunks whose `item.rev` advances.
/// Without this capability, the encoder keeps `item.rev` in the base comparison
/// so older `LINK_LEVEL = 2` clients receive full frames whenever `rev` rises.
pub const DELTA_REV: &str = "delta_rev";

/// A client or peer capability: its streaming `delta::Decoder` records bases
/// for running `"tool"` items in addition to `"assistant"` and `"reasoning"`,
/// allowing the daemon's `delta::Encoder` to delta-encode streaming `"tool"`
/// frames. Without this capability, `"tool"` frames travel whole so older
/// `LINK_LEVEL = 2` clients never receive deltas for an unrecorded base.
pub const DELTA_TOOL: &str = "delta_tool";

/// Client capability indicating the attached window forces a contiguous
/// `'rebuild'` refresh when handling `river-pilot-transcript-stale`.
pub const TRANSCRIPT_STALE_REBUILD: &str = "transcript_stale_rebuild";

/// Client capability indicating the attached window clears older cached pages
/// and discards earlier in-flight reads on `river-pilot-transcript-stale`
/// (required to receive surgical inherited-history invalidations instead of
/// falling back to a full `Rebase`).
pub const TRANSCRIPT_STALE_RESET: &str = "transcript_stale_reset";

/// Client capability indicating the attached window tracks copying-fork state
/// independently (pausing transcript reads while copying and rebuilding from
/// `setup` clearing on completion), so its tail may omit bulk-copied fork items.
pub const FORK_COPY_FILTER: &str = "fork_copy_filter";

/// A daemon capability: it answers `snapshot_since`, the thread rows a hub
/// lacks after a cursor, so a link-up need not send every thread.
pub const SNAPSHOT_SINCE: &str = "snapshot_since";

/// A daemon capability: it answers `pull`, which carries the phone calls
/// `directory`, `sync` and `turns` over the link, so a hub can hold a
/// peer's rows in a cache of its own (`crate::peer_rows`).
pub const PULL: &str = "pull";

/// A daemon capability: over a link a hub dialed, the hub keeps its copies
/// of the owner's threads current from the owner's change log
/// (`crate::sync::replica`, pulled on the data connection) instead of
/// `snapshot`, `snapshot_since` and every thread's broadcast events. When
/// the dialing hub says it too, the owner sends it the runtime events of
/// the thread its window shows alone, besides the few that are not rows,
/// and a `crate::peers::PEER_HEAD` notice whenever its log moves. A link
/// where either end lacks it keeps the broadcast and the snapshots.
pub const PEER_TAIL: &str = "peer_tail";

/// A daemon capability: for a thread it owns, a `turns` pull with `full`
/// carries every shown entry whole (`sync::TurnsArgs::full`), and
/// `transcript_page` with `from` reads the items of one span of rows and
/// with `item` the seq of one item. A window that sees it shows such a
/// thread from its rows, loading a span's items when it opens.
pub const TRANSCRIPT_ROWS: &str = "transcript_rows";

/// A daemon capability: `sync::replica` accepts `checkNeeds`, `needDigests`,
/// and `reposDigest`, and `SnapshotSince` accepts `needDigests` and
/// `reposDigest`, so reconnects can skip resending unchanged needs (and their
/// embedded PR payloads) and repository URLs, and brief `Data` reconnects can
/// stay incremental (`full: false, checkNeeds: true`).
pub const SYNC_DIGESTS: &str = "sync_digests";

/// A daemon capability: it runs `delete_thread`, deleting a retired thread
/// for good.
pub const DELETE_THREAD: &str = "delete_thread";

/// A daemon capability: `close_thread` with `ifUntitled` closes only a
/// thread still under its placeholder title, checked as it closes, and
/// answers `{"kept": true}` for any other. Its windows offer back the
/// unsaved editor text of a thread another client deleted, so an owner
/// closes this way only while every linked host says it runs it.
pub const CLOSE_IF_UNTITLED: &str = "close_if_untitled";

/// A daemon capability: `search_threads` with `owned` searches only the
/// threads it owns, keeps at most `limit` hits a group, and gives each
/// group the `rank` of its best hit.
pub const SEARCH_OWNED: &str = "search_owned";

/// A daemon capability: `approve` takes `for_thread`, which allows the
/// request's rule for the rest of its thread, and it runs `revoke_grant`.
/// A daemon from before would drop the field and allow once.
pub const APPROVE_FOR_THREAD: &str = "approve_for_thread";

/// A daemon capability: it runs `report_error`.
pub const REPORT_ERROR: &str = "report_error";

/// A daemon capability: `move_thread` and `move_warp` reorder its own
/// sidebar, a replica included, instead of going to a thread's owner.
pub const SIDEBAR_ORDER: &str = "sidebar_order";

/// A daemon capability: `Action::MoveThread { raise_only: true }` executes a
/// position-only sidebar reorder without changing `.warp` (advertised on both
/// personal and shared daemons; absent on pre-team-sharing peers).
pub const SIDEBAR_RAISE_ONLY: &str = "sidebar_raise_only";

/// A personal peer accepts `anchor: "root"` on a phone's `move_warp`.
pub const ROOT_WARP_MOVES: &str = "root_warp_moves";

/// A daemon capability: it runs the `dismiss_question` workflow, so a
/// window may offer to close a question batch without answering it.
pub const DISMISS_QUESTION: &str = "dismiss_question";

/// A daemon capability: it runs the `memory` action (`crate::memory`).
pub const MEMORY: &str = "memory";

/// A daemon capability: its `memory` action confirms a proposed directive
/// (`promote`). A window offers Confirm only to a daemon that says so,
/// since one from before would drop the unknown operation unanswered.
pub const MEMORY_CONFIRM: &str = "memory_confirm";

/// A daemon capability: `pr_index` accepts `maxBytes` and `cursor` for
/// byte-bounded keyset pagination with lean PR rows, keeping every wire
/// reply under the link budget.
pub const PR_INDEX_PAGED: &str = "pr_index_paged";

/// A daemon capability: it runs the `pr_preview` workflow, so a window may
/// show a PR's status and preview on a chat link to it.
pub const PR_PREVIEW: &str = "pr_preview";

/// A daemon capability: `resume` continues a thread an outage failed
/// (`failedOn`) once however often it is asked, a turn its peer events alone
/// began included, so a window may offer Retry on it.
pub const RESUME_OUTAGE: &str = "resume_outage";

/// Can generate a tool-less preview on the thread's owning host.
pub const SUGGEST_NEXT_MESSAGE: &str = "suggest_next_message";

/// Can inspect next-message preview generation state and eligibility on the owning host.
pub const NEXT_MESSAGE_DEBUG: &str = "next_message_debug";

/// Can toggle automatic background next-message prefetch on the daemon.
pub const NEXT_MESSAGE_PREFETCH: &str = "next_message_prefetch";

/// A daemon capability: it runs the `thread_diff` workflow, so a window may
/// show a thread's Changes tab.
pub const THREAD_DIFF: &str = "thread_diff";

/// A daemon capability: it runs `set_parent`, which puts a thread under
/// another; an older one would not know the action.
pub const SET_PARENT: &str = "set_parent";

/// A daemon capability: it runs the `thread_prs` workflow, so a window may
/// show a thread's owned and recently mentioned pull requests in its PRs tab.
pub const THREAD_PRS: &str = "thread_prs";

/// A daemon capability: it runs the `thread_answers` and `set_answer_acks`
/// workflows, so a window may show a thread's Answers tab and persist synced
/// per-answer ack state.
pub const THREAD_ANSWERS: &str = "thread_answers";

/// A daemon capability: it runs the `resolved_decisions` workflow, returning a
/// thread's resolved decision cards enriched with their recorded user answers.
pub const RESOLVED_DECISIONS: &str = "resolved_decisions";

/// A daemon capability: it runs the `github_repositories` workflow, so a
/// window may resolve a chat's `name #N` to a repository GitHub lists for an
/// owner the thread already knows.
pub const GITHUB_REPOSITORIES: &str = "github_repositories";

/// A daemon capability: it runs the `github_commits` workflow, so a window
/// may link a SHA in a chat to the commit it names in the thread's repository.
pub const GITHUB_COMMITS: &str = "github_commits";

/// A daemon capability: its file requests take `~` and `~/…` as its own
/// home, so a window may look such a path up there. A daemon without it
/// reads `~` as a folder in the request's `cwd`, and a window does not ask
/// it about such a path.
pub const HOME_PATHS: &str = "home_paths";

/// A daemon capability: it answers `path_hash`, the SHA-256 of a file read
/// at the call, so a window can tell whether two hosts hold the same copy,
/// and `cancel_path_hash`, which stops one the window no longer needs. It
/// came after `HOME_PATHS`, so a daemon with it reads `~` as its home too.
/// A window does not ask a daemon without it, and takes the copies to
/// differ.
pub const PATH_HASH: &str = "path_hash";

/// A daemon capability: it answers `file_remote_url`, resolving the remote
/// forge page (such as GitHub) for a path lazily on demand instead of running
/// git during `classify_path`. Came after `HOME_PATHS`, so it expands `~` too.
pub const FILE_REMOTE_URL: &str = "file_remote_url";

/// A daemon capability: it answers `resolve_workspace_basenames`, resolving
/// only a requested batch of bare filenames against a workspace instead of
/// transferring the full `list_workspace_files` listing.
pub const RESOLVE_WORKSPACE_BASENAMES: &str = "resolve_workspace_basenames";

/// A daemon capability: it serves `Request::ReadAttachmentPreview`, returning a
/// bounded text snippet, rendered first-page PDF thumbnail, or binary size for
/// a saved attachment or confined workspace file. Came after `HOME_PATHS`.
pub const ATTACHMENT_PREVIEW: &str = "attachment_preview";

/// A daemon capability: its `Request::ReadAttachmentPreview` confinement also
/// excludes `.git` metadata paths (both raw and symlink-resolved), making it
/// safe for a hub to proxy phone `read_attachment_preview` calls to this peer.
pub const PHONE_ATTACHMENT_PREVIEW: &str = "phone_attachment_preview";

/// A personal peer serves `ReadAttachmentSlice` for files in its verified
/// attachment store, never for paths in a thread workspace.
pub const ATTACHMENT_SLICE: &str = "attachment_slice";

/// A daemon capability: its `create` workflow accepts `firstMessage.attachments`
/// and `firstMessage.advance: true`, sampling stop/kill epochs before creating
/// the thread, queueing the initial message in the creation lock hold, and
/// advancing it with `Delivery::Queue` so an intervening Stop or Stop All
/// holds the message.
pub const CREATE_FIRST_MESSAGE_ADVANCE: &str = "create_first_message_advance";

/// A daemon capability: its `create` workflow honors `warpProject: true`,
/// starting a thread that names a warp and no folder in the project of the
/// warp's most recently used thread it owns. A hub asks it of the host that
/// owns the warp's threads, whose folders the hub cannot see.
pub const CREATE_WARP_PROJECT: &str = "create_warp_project";

/// A daemon capability: its `create` workflow, retried for a thread whose
/// creation was cut short, records the settings and the worktree setup still
/// missing before it returns the thread or delivers anything to it. A hub
/// asks no other host to start a thread in a new worktree: a retry there
/// could run a message in the checkout the worktree was to spare.
pub const CREATE_FINISHES_SETUP: &str = "create_finishes_setup";

/// A daemon capability: it serves `Request::ReadMediaSlice`, returning bounded
/// magic-byte-verified MP4/MOV/WebM slices (`<= 2 MiB` per slice, `<= 20 MiB`
/// total) for streaming video playback across local, peer, and phone sessions.
pub const MEDIA_SLICE: &str = "media_slice";

/// A daemon capability: it serves `Request::ReadPdfSlice`, returning bounded
/// magic-byte-verified PDF slices (`<= 2 MiB` per slice, `<= 64 MiB` total)
/// for in-app PDF viewing across local and linked peer hosts. Came after
/// `HOME_PATHS`.
pub const PDF_SLICE: &str = "pdf_slice";

/// A daemon capability: its `models` workflow takes `refresh: true` and
/// lists every provider again instead of answering from its cache.
pub const REFRESH_MODELS: &str = "refresh_models";

/// A daemon capability: it answers `provider_offer`, whether a preset's
/// launch offer shows now, as its service says. A window shows a launch
/// offer only from a daemon with it: an older daemon's presets name no
/// service to ask, so its offers would show whatever the service says.
pub const PROVIDER_OFFER: &str = "provider_offer";

/// A daemon capability: it answers `provider_referral`, a signed-in
/// account's invite as its service gives it, and `provider_referral_claim`,
/// entering a friend's code. A window shows an invite only from a daemon
/// with it: an older daemon's presets name no service to ask.
pub const PROVIDER_REFERRAL: &str = "provider_referral";

/// A daemon capability: it answers `model_availability`, whether a
/// provider serves a model and the model new threads take instead, so the
/// composer may mark a thread's model no provider serves.
pub const MODEL_AVAILABILITY: &str = "model_availability";

/// A daemon capability: its `models`, `model_route` and `model_availability`
/// take `host`, a linked host's id, and ask that host, so a window offers,
/// routes and checks a thread's models on the host that runs the thread
/// rather than its own.
pub const HOST_MODELS: &str = "host_models";

/// `create` and `import` take `pinnedProvider`: keep the exact reference
/// or refuse it if this host lacks that provider.
pub const PINNED_PROVIDER: &str = "pinned_provider";

/// A daemon capability: it answers `check_provider`, the models a provider
/// not yet saved lists with the key typed for it, so Settings checks a
/// provider before adding it.
pub const CHECK_PROVIDER: &str = "check_provider";

/// `provider_limits` accepts an explicit opt-in to account-scoped ChatGPT usage.
pub const CHATGPT_USAGE: &str = "chatgpt_usage";

/// The desktop can list and explicitly redeem a saved ChatGPT reset.
pub const CHATGPT_RESETS: &str = "chatgpt_resets";

/// A daemon capability: its `memory` action reads the journal (the Memory
/// tab's timeline) and it runs the memory agent (`crate::memory_agent`).
pub const MEMORY_AGENT: &str = "memory_agent";

/// A daemon capability: it runs `complete_need`, the user marking a
/// declared action done.
pub const COMPLETE_NEED: &str = "complete_need";

/// A daemon capability: its `memory` action reads use (`usage`: how
/// memories reached model calls, and the memory agent's last dream).
pub const MEMORY_USAGE: &str = "memory_usage";

/// A daemon capability: it stores what the user lets the memory agent do
/// on its own (`memoryAgent`), and its `memory` action takes such a
/// change back (`revert`).
pub const MEMORY_AUTONOMY: &str = "memory_autonomy";

/// A daemon capability: its dreams analyze the conversations since the
/// last, and learn new memories from them while `memory.inference` is on.
pub const MEMORY_LEARNING: &str = "memory_learning";

/// A daemon capability: a move's answer and rows name `Thread::hub_rev`, so
/// a window holds a move until a row this new arrives.
pub const HUB_REV: &str = "hub_rev";

/// A daemon capability: it stores and enforces local per-warp token budgets
/// (`CreateWarp.budget_limit` and `UpdateWarp.budget`).
pub const WARP_TOKEN_BUDGETS: &str = "warp_token_budgets";

/// A daemon capability: it runs a command (`crate::receipts`) wrapping
/// `set_title` on a thread it owns.
pub const COMMAND_SET_TITLE: &str = "command_set_title";

/// A daemon capability: it runs a command (`crate::receipts`) wrapping
/// `set_placement` on a thread it owns.
pub const COMMAND_SET_PLACEMENT: &str = "command_set_placement";

/// The owner keeps moves reversible and accepts `place_with_undo` and
/// `undo_placement`. A hub forwards their receipts to that owner.
pub const PLACEMENT_UNDO: &str = "placement_undo";

/// The owner honors explicit `delivery: "queue_after_turn"` on phone `send`
/// requests (queuing behind a running turn instead of steering it).
pub const PHONE_QUEUE_AFTER_TURN: &str = "phone_queue_after_turn";

/// A daemon capability: it answers `process_memory`, its own memory and its
/// machine's now (`crate::process::Memory`).
pub const PROCESS_MEMORY: &str = "process_memory";

/// A daemon capability: it rereads a replica fork's transcript once the
/// fork's history copy completes, so the owner sends it no `RESYNC` for that.
pub const FORK_COMPLETION: &str = "fork_completion";

/// A link capability: this endpoint emits and consumes `river-pilot-*` event
/// names natively. Peers lacking this capability on a flavor that configures a
/// `RemoteDaemonFallback` have their wire event names translated between
/// `fallback.event_prefix` and `"river-pilot-"`.
pub const RIVER_PILOT_EVENTS: &str = "river_pilot_events";

/// A daemon capability: accepts Windows drive-rooted (`C:\…`), UNC (`\\server\share`),
/// and verbatim (`\\?\…`) paths in workspace/thread calls without misclassifying
/// them as obsolete `host:path` SSH remotes.
pub const WINDOWS_PATHS: &str = "windows_paths";

/// A daemon capability: it takes `import_thread` from a peer and runs
/// `fork_to_host` on its own threads.
pub const THREAD_HANDOFF: &str = "thread_handoff";

/// A daemon capability: it persists, validates, and enforces extension-owned
/// `Thread.flags` on `set_flag`, `create`, `import`, remote `warp spawn`, and
/// `fork_to_host`.
pub const THREAD_FLAGS: &str = "thread_flags";

/// A daemon capability: it preserves and enforces a thread's `no_trace` lock
/// across `fork_to_host` transfers.
pub const THREAD_NO_TRACE: &str = "thread_no_trace";

/// Capability prefix naming one extension-owned thread flag this daemon
/// recognizes and can enforce (for example `"thread_flag:private"`). Only
/// honored when paired with `THREAD_FLAGS`.
pub const THREAD_FLAG_CAPABILITY_PREFIX: &str = "thread_flag:";

/// Capability token advertising support for thread flag `flag`.
pub fn thread_flag_capability(flag: &str) -> String {
    format!("{THREAD_FLAG_CAPABILITY_PREFIX}{flag}")
}

/// Thread flags a peer can enforce, decoded from its `Hello.capabilities`.
/// Returns an empty set whenever `THREAD_FLAGS` is absent.
pub fn supported_flags(capabilities: &[String]) -> std::collections::BTreeSet<String> {
    if !capabilities.iter().any(|cap| cap == THREAD_FLAGS) {
        return std::collections::BTreeSet::new();
    }
    capabilities
        .iter()
        .filter_map(|cap| cap.strip_prefix(THREAD_FLAG_CAPABILITY_PREFIX))
        .filter(|flag| !flag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a peer supporting `supported` can safely receive a thread carrying `flags`.
pub fn peer_allows_flags(
    supported: &std::collections::BTreeSet<String>,
    flags: &std::collections::BTreeSet<String>,
) -> bool {
    !crate::team_sharing::is_local_only_flags(flags)
        && flags.iter().all(|flag| supported.contains(flag))
}

/// A daemon capability: it runs `host_run` and `host_run_stop`, a command
/// whose input and output stay in memory, for its own user and for the
/// hosts linked to it directly (`river-pilot-daemon cli exec`, `host_exec`).
pub const HOST_RUN: &str = "host_run";

/// A capability a client names in its hello: it parks a call answered as
/// one that may have run (`link::REPLAY_UNKNOWN`) until something changes,
/// rather than sending it again at once. Only such a client is told that a
/// call that failed inside the daemon may have run (`serve::may_have_run`);
/// any other is told it failed, which it takes as a refusal. A window from
/// before parking sends such a call again at once, as a new call, and a
/// handler that fails every time would run again and again.
pub const PARKS_MAY_HAVE_RUN: &str = "parks_may_have_run";

/// A capability a daemon that dials a peer names in its hello: it answers
/// calls that peer sends on the data connection (`serve::Calls`). Calls
/// whose replies can be large then travel there, as this end's own do, so
/// they never hold up the small ones on control.
pub const DATA_CALLS: &str = "data_calls";

/// A data connection's capability: the client names it in its hello over a
/// transport that does not compress (`Transport::offers_data_zstd`), and the
/// daemon echoes it in its own to accept. Once both have, everything after
/// each end's hello is one zstd stream each way (`conn::ZstdReader`,
/// `conn::ZstdWriter`). A client that names it writes nothing after its
/// hello until it reads the daemon's, so neither end guesses where the
/// stream starts.
pub const DATA_ZSTD: &str = "data_zstd";

/// A daemon capability: a linked host signs it in to a sign-in of its own
/// by token exchange, and out again (`Request::LinkedSignIn`,
/// `crate::linked_sign_in`). A daemon without it is never sent one: it
/// would drop the call unanswered.
pub const LINKED_SIGN_IN: &str = "linked_sign_in";

/// A daemon capability: `Action::Send` accepts optional `page` metadata
/// (`message::PageReply`) for replies sent from an interactive HTML preview,
/// validates bounds, and frames the reply to the model as untrusted page
/// output. A window falls back to quoting into the composer for older hosts.
pub const PAGE_REPLY: &str = "page_reply";

/// A daemon capability: supports opt-in Code Mode and `Action::SetCodeMode`.
pub const CODE_MODE: &str = "code_mode";

/// A daemon capability: every document read, preview, and watch emission
/// verifies canonical file paths without following ancestor or leaf symlink
/// swaps (`files::open_canonical_regular`), so clients may safely scope HTML
/// preview view state by `Document.path`.
pub const CANONICAL_DOCUMENT_PATHS: &str = "canonical_document_paths";

/// A daemon capability: `create_brief`, `update_brief`, and `update_note` split
/// self-contained HTML briefs into `html` plus a readable Markdown fallback in
/// `text`, so clients may safely submit HTML brief edits without overwriting
/// older readers' Markdown fallback.
pub const RICH_HTML_BRIEFS: &str = "rich_html_briefs";

/// A daemon capability: it says where each message a window sent stands.
/// A message the user takes off a thread's queue is named in the `queue`
/// event's `canceled` (and its `requests` row's outcome is `canceled`),
/// and `request_outcomes` answers, for a thread's message ids, whether
/// each is still queued, accepted (its transcript item exists), canceled,
/// or gone. A window keeps a message it delivered on screen until one of
/// these says it is settled, instead of reading it from a queue row that
/// went missing.
pub const REQUEST_OUTCOMES: &str = "request_outcomes";

/// A daemon capability: it tells each window's data connection whether its
/// agents work as the connection opens, so the window's keep-awake state
/// starts current rather than at the next change.
pub const KEEP_AWAKE_STATE: &str = "keep_awake_state";

/// A daemon capability: it runs `peer_answer`, a linked host's thread
/// answering a question of a thread this daemon owns (`answer_question`).
pub const PEER_ANSWER: &str = "peer_answer";

/// A daemon capability: the user's answer to a question may carry pictures
/// (`questions::Answer::attachments`), which reach the thread's agent with
/// the answer. A daemon without it records the answer and drops them, so a
/// window offers them only for a thread whose owner lists this.
pub const ANSWER_ATTACHMENTS: &str = "answer_attachments";
/// A daemon capability: the user's answer to a form may carry a note for
/// the whole form (`answer_question`'s `note`), which reaches the thread's
/// agent with the answers. A daemon without it ignores the field, so a
/// noted answer is handed to one with the note folded into the answers'
/// text instead (`questions::fold_note`).
pub const ANSWER_NOTE: &str = "answer_note";
/// A dialing daemon capability: it recognizes `Hello.shared` and keeps
/// shared-host links one-way (no upward frames, no inbound calls, no openers).
pub const ONE_WAY_SHARED_HOST: &str = "one_way_shared_host";

/// A daemon capability: a directly linked personal peer can request a
/// short-lived, device-key-bound `v=2` phone pairing offer
/// (`Request::PhonePairOffer`). Withheld from shared-daemon links.
pub const PHONE_PAIR_OFFER: &str = "phone_pair_offer";

/// A daemon capability: `Request::PhonePairOffer` also re-issues a key-bound
/// `v=2` offer when the requesting phone's exact device key is already paired
/// (preserving the existing row and live sessions). Withheld from
/// shared-daemon links.
pub const PHONE_PAIR_REISSUE: &str = "phone_pair_reissue";

/// A daemon capability: a directly linked personal peer may run the
/// peer-callable artifact-sharing workflows (`share_providers`, `share_list`,
/// `share_create` for new shares only, and `share_revoke`) for visible owned
/// threads on this daemon. Withheld from shared-daemon links;
/// `share_set_live_sync`, `share_byo`, `share_forget_removed_provider`, and
/// `share_artifact` remain local-only on the owning computer.
pub const PEER_ARTIFACT_SHARES: &str = "peer_artifact_shares";

/// A daemon capability: a peer that may share an artifact here
/// (`PEER_ARTIFACT_SHARES`) may also ask what the link would leave out
/// (`share_preview`) and update a link in place (`share_update`). Withheld from shared-daemon links.
pub const PEER_SHARE_PREVIEW: &str = "peer_share_preview";

/// A daemon capability: supports public (`anyone_with_link`) artifact sharing
/// lifecycle (`submitted_pending`, `share_refresh`, byte-bound confirmation).
/// Withheld from shared-daemon links.
pub const PUBLIC_ARTIFACT_SHARES: &str = "public_artifact_shares";

/// A daemon capability: supports core team sharing (`crate::team_sharing`).
/// Withheld from `shared-daemon.toml` links and clients; older peers without
/// it are unaffected.
pub const TEAM_SHARING: &str = "team_sharing";

/// A daemon capability: enforces human-only approval for team-sharing widening
/// and cross-host `OnBehalf` warp-move refusal. Withheld from
/// `shared-daemon.toml` links and clients.
pub const TEAM_SHARING_HUMAN_APPROVAL: &str = "team_sharing_human_approval";

/// A daemon capability: serves the `Actor::User` team-sharing management RPCs.
/// Withheld from `shared-daemon.toml` links and clients.
pub const TEAM_SHARING_MANAGEMENT: &str = "team_sharing_management";

/// A daemon capability: serves the `Actor::User` OSS team peer/pairing/metrics RPCs.
/// Withheld from `shared-daemon.toml` links and clients (`TEAM_SHARING` stays
/// unadvertised until activation).
pub const TEAM_SHARING_PEERS: &str = "team_sharing_peers";

/// Capabilities that require a mutual `Actor::Peer` session and are withheld
/// from one-way shared-daemon client links.
pub const PEER_ONLY_CAPABILITIES: [&str; 15] = [
    ATTACHMENT_SLICE,
    HOST_RUN,
    ROOT_WARP_MOVES,
    THREAD_HANDOFF,
    PEER_ANSWER,
    PEER_AGENT_READS,
    PHONE_PAIR_OFFER,
    PHONE_PAIR_REISSUE,
    PEER_ARTIFACT_SHARES,
    PEER_SHARE_PREVIEW,
    PUBLIC_ARTIFACT_SHARES,
    TEAM_SHARING,
    TEAM_SHARING_HUMAN_APPROVAL,
    TEAM_SHARING_MANAGEMENT,
    TEAM_SHARING_PEERS,
];

/// A client capability: this window was launched in isolated shared-client
/// mode (`RIVER_PILOT_CLIENT_ONLY=1`), so a shared daemon may still route browser
/// `open_url` sign-in callbacks to it while suppressing them for older or
/// non-isolated desktop attachments.
pub const SHARED_CLIENT: &str = "shared_client";

/// Why a shared daemon (`shared-daemon.toml`) refuses a trusted host link
/// to it: `name` is the shared daemon's. A link refused this way, by either
/// end, is told apart from a version refusal on the Hosts page by the words
/// "shared daemon" in it (`HostsSettings.tsx`), which nothing on the wire
/// says otherwise yet; `the_shared_refusals_name_a_shared_daemon` holds them.
pub fn shared_daemon_refusal(name: &str) -> String {
    format!("{name} is a shared daemon and does not accept trusted host links")
}

/// Why a shared daemon, `shared`, refuses a personal daemon, `peer`, that
/// dials it as a trusted host and cannot link one way
/// (`ONE_WAY_SHARED_HOST`): an update there lets it.
pub fn shared_daemon_update_refusal(shared: &str, peer: &str) -> String {
    format!(
        "{shared} is a shared daemon; update River Pilot on {peer} to connect as a one-way shared host"
    )
}

/// What a shared daemon from before one-way links says as it refuses a
/// daemon that dials it as a trusted host, after its own name: such a
/// daemon takes the dialing one as its client, which it then links as
/// (`link::client`, `is_legacy_remote_shared_refusal`).
pub const LEGACY_SHARED_DAEMON_REFUSAL: &str = " is a shared daemon; open it from Settings → Hosts → Shared daemon instead of adding a trusted host link";

/// Why a daemon refuses a link from a peer whose hello says it is shared:
/// `name` is the peer's. Told apart as `shared_daemon_refusal` is.
pub fn shared_peer_refusal(name: &str) -> String {
    format!("{name} is a shared daemon and cannot be linked as a trusted host")
}

/// This process, named afresh each start. A daemon says it in its hello, so
/// the far end knows a restart happened: a reply cache, or anything the
/// daemon counted in memory, is gone.
pub static INSTANCE: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| uuid::Uuid::new_v4().to_string());

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Hello {
    pub role: Role,
    pub client: ClientId,
    pub protocol: u32,
    /// The daemon's host id; empty from an app, set by a peer daemon.
    #[serde(default)]
    pub host: String,
    /// What to call the sender in the interface: a daemon's computer name.
    #[serde(default)]
    pub name: String,
    /// The daemon's build; empty from a client.
    #[serde(default)]
    pub version: String,
    /// The daemon process, fresh each start: a reply cache from another
    /// instance cannot answer a repeated call. Empty from a client.
    #[serde(default)]
    pub instance: String,
    /// What this end understands beyond the oldest wire format.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The `LINK_LEVEL` the sender speaks; 0 from a build before this field.
    #[serde(default)]
    pub link_level: u32,
    /// Whether this daemon serves a shared team account (`shared-daemon.toml`);
    /// false from a build before this field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// The sender's OS (`std::env::consts::OS`, e.g. `"macos"` or `"linux"`);
    /// absent from older builds or clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// The sender's home directory (`$HOME`); absent from older builds or clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The relays this daemon uses, for a peer that dials it; absent from older
    /// builds, and while it uses none or its Iroh endpoint does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh: Option<Box<IrohRoute>>,
}

/// The relays a daemon can be reached through now.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct IrohRoute {
    pub endpoint: String,
    pub relays: Vec<String>,
}

impl Hello {
    /// The link level the sender speaks: a build before `link_level` that
    /// declares `hosts` speaks level 2.
    pub fn level(&self) -> u32 {
        let hosts = self
            .capabilities
            .iter()
            .any(|c| c == crate::session::HOSTS_CAPABILITY);
        match self.link_level {
            0 if hosts => 2,
            0 => 1,
            level => level,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Control,
    Data,
}

/// Which connection a request travels on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Control,
    Data,
}

/// One client instance; with a `CallId`, names a call uniquely, so a call
/// redelivered after a reconnect is answered once.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct ClientId(pub String);

impl ClientId {
    pub fn fresh() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallId(pub u64);

/// `line` as one wire line, without its newline.
pub fn encode<M: Serialize>(line: &Line<M>) -> String {
    serde_json::to_string(line).expect("a link line serializes")
}
