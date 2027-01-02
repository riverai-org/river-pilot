#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;
use tracing::{debug, error, warn};

use crate::{
    action::{Action, Actor, dispatch},
    app::Core,
    files, model,
};

/// Everything a River Pilot client asks its core, whether the core is in the same
/// process or behind a daemon. Each variant is one request the desktop UI
/// makes; `handle` answers it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "request",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    Snapshot,
    /// The rows an app holds, as one batch through the log's head; the
    /// app then tails the log from there (`link::tail`).
    Rows,
    /// What an app derives from rows with logic that lives here:
    /// `outstandingRequests` and the `closable` thread ids.
    Views,
    /// A desktop composer asks for a preview; only the owner reads the exchange.
    SuggestNextMessage {
        thread_id: String,
        reply_seq: i64,
    },
    /// Dev-only inspector snapshot of next-message preview generation state on the owning host.
    NextMessageDebug {
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        refresh: bool,
    },
    /// Syncs whether the user opted into Tab completion so background prefetch respects opt-out.
    SetNextMessagePrefetch {
        enabled: bool,
        #[serde(default)]
        seq: u64,
    },
    TranscriptPage {
        thread_id: String,
        before: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_stale: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lean: bool,
    },
    /// Part of a thread this daemon owns, for a window that shows it from
    /// its `turns` rows (`link::TRANSCRIPT_ROWS`): with `from`, every item
    /// from that seq through `through` (to the newest without one), the
    /// work a span of rows stands for; with `item`, that item alone, with
    /// its seq.
    TranscriptRange {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lean: bool,
    },
    /// A replica catching up on one thread: every item appended after
    /// `after_seq`, plus the current body of each item in `refresh`, which
    /// the replica holds unfinished and the owner may have changed in place.
    ItemsSince {
        thread_id: String,
        after_seq: i64,
        #[serde(default)]
        refresh: Vec<String>,
        /// The owner's log cursor the replica's items were last caught up
        /// at: the answer then names the items deleted since, not every id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gone_after: Option<(String, i64)>,
        /// Items the replica holds that no catch-up wrote: `gone` also
        /// names those of them this host does not have.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        confirm: Vec<String>,
        /// One page of a whole fetch: the items after `after_seq` in seq
        /// order, up to this many bytes of them and at least one, with
        /// `more` when others follow (`Store::items_page`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_bytes: Option<usize>,
        /// With `gone_after`: also every item changed after that cursor, so
        /// pages read at different points end as the thread at one. The
        /// answer says `changed`, or `{"rebase": true}` when the log cannot.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        changed: bool,
    },
    /// A hub catching up after a link came back: the rows of this host's
    /// own threads that changed after log seq `after` of store
    /// `generation`, and the rest of what `Snapshot` carries for a replica,
    /// whole. `refresh` names threads whose rows the hub wants whatever
    /// their age. `{"rebase": true}` when the cursor is void or too far
    /// behind; the hub then takes a `Snapshot` (`Store::threads_since`).
    SnapshotSince {
        generation: String,
        after: i64,
        #[serde(default)]
        refresh: Vec<String>,
        /// Canonical per-need digests currently held by the hub (`sync::need_digest`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        need_digests: Option<std::collections::BTreeMap<String, String>>,
        /// Canonical digest of this host's `repo_urls` currently held by the hub.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repos_digest: Option<String>,
    },
    /// The relay call `call` (`directory`, `sync` or `turns`) with its
    /// `args`, over the link. A `turns` page of a peer's thread is answered
    /// from this daemon's cache of that peer (`crate::peer_rows`). `bulk`
    /// marks a hub's background fill, which travels on the data
    /// connection; a reader's `turns` page travels on control.
    Pull {
        call: String,
        args: Value,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bulk: bool,
    },
    Act {
        action: Action,
    },
    Workflow {
        thread_id: String,
        operation: String,
        #[serde(default)]
        input: Option<Value>,
    },
    /// `run`, an action a phone may send on one thread, once per
    /// `command`, which its client made and sends again, unchanged, until
    /// it hears an answer. The host that owns the thread runs it and keeps
    /// the receipt (`crate::receipts`).
    Command {
        command: crate::receipts::Command,
        run: Box<Request>,
    },
    Backend {
        method: String,
        params: Value,
    },
    ListWorkspaceFiles {
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The `etag` of the listing the caller holds. Present, the reply is
        /// `{etag, paths}`, or `{etag, unchanged: true}` when it still holds;
        /// absent, the reply is the bare list.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known: Option<String>,
    },
    /// Resolves only the requested bare basenames against `cwd` using the same
    /// root-priority / unique / ambiguous-null semantics as the desktop
    /// basename index, without transferring the full workspace listing.
    /// Needs `link::RESOLVE_WORKSPACE_BASENAMES`.
    ResolveWorkspaceBasenames {
        cwd: String,
        names: Vec<String>,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    ClassifyPath {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// The remote forge page (e.g. GitHub) for a path, resolved lazily on demand
    /// (`files::file_remote_url_on`). Needs `link::FILE_REMOTE_URL`.
    FileRemoteUrl {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// The SHA-256 of a file as it is at the call (`files::path_hash_on`).
    /// Needs `link::PATH_HASH`.
    PathHash {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// A name the window gives this hash, to cancel it by.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
    },
    /// Stops the `PathHash` named `call`, if it is still being read
    /// (`files::cancel_path_hash`). Needs `link::PATH_HASH`.
    CancelPathHash {
        call: String,
        /// The host the hash was asked of; absent for this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    PreviewDocument {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    ReadDocument {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    ReadImage {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The `etag` of the image the caller holds: when it still holds, the
        /// reply is `{path, etag, unchanged: true}` without the image.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known: Option<String>,
    },
    /// Bounded preview of an attached or confined file (`files::read_attachment_preview`).
    /// Needs `link::ATTACHMENT_PREVIEW`.
    ReadAttachmentPreview {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The `etag` of the preview the caller holds: when it still holds, the
        /// reply is `{path, etag, unchanged: true}` without the payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known: Option<String>,
    },
    /// Original bytes of a saved attachment. The phone selects the owner
    /// before this call; neither a workspace nor a further hop is allowed.
    ReadAttachmentSlice {
        path: String,
        offset: u64,
        length: usize,
    },
    /// Bounded byte-range slice of a magic-byte-verified MP4/MOV/WebM video (`files::read_media_slice`).
    /// Needs `link::MEDIA_SLICE`.
    ReadMediaSlice {
        path: String,
        cwd: String,
        offset: u64,
        length: usize,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// Bounded byte-range slice of a magic-byte-verified PDF document (`files::read_pdf_slice`).
    /// Needs `link::PDF_SLICE`.
    ReadPdfSlice {
        path: String,
        cwd: String,
        offset: u64,
        length: usize,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    WriteDocument {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        content: String,
        hash: String,
    },
    RenameDocument {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        name: String,
    },
    WatchDocument {
        path: String,
        cwd: String,
        /// The host whose files `cwd` names; absent for this daemon's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        token: String,
    },
    UnwatchDocument {
        token: String,
    },
    SaveAttachment {
        name: String,
        media_type: String,
        /// The host whose thread the attachment is for; the file is saved
        /// there. Absent: this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// Raw bytes, as a JSON array; a quarter the size over a thin link
        /// when sent as `bytes_base64` instead.
        #[serde(default)]
        bytes: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_base64: Option<String>,
    },
    /// Checks that `path` is a saved attachment and returns it canonical,
    /// as `{"path": ...}`.
    OpenAttachment {
        path: String,
    },
    /// An event for a thread this daemon owns, shipped from the host of the
    /// thread that produced it (`peers::deliver_outbox`). `id` is the
    /// outbox row; the body names the operation.
    PeerEvent {
        id: String,
        body: Value,
    },
    /// A `warp` tool call from `caller`, a thread on another host, acting
    /// on a thread this daemon owns.
    Warp {
        caller: String,
        input: Value,
    },
    /// An `answer_question` tool call from `caller`, a thread the sending
    /// daemon runs, answering question batch `id` of `thread_id`, a thread
    /// this daemon owns. Needs `link::PEER_ANSWER`.
    PeerAnswer {
        caller: String,
        thread_id: String,
        id: String,
        answers: std::collections::BTreeMap<String, crate::questions::Answer>,
    },
    /// A thread's manifest from the peer that owns it, to keep here
    /// (`crate::handoff`). Needs `link::wire::THREAD_HANDOFF`, or
    /// `link::wire::THREAD_FLAGS` when `has_flags` is true.
    ImportThread {
        #[serde(default)]
        manifest: Value,
        /// Instead of `manifest`: the token of a manifest the sender offers,
        /// which this daemon fetches over its own link (`HandoffOffer`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_flags: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_no_trace: bool,
    },
    /// The manifest this daemon offered the caller under `token`.
    HandoffOffer {
        token: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_flags: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_no_trace: bool,
    },
    /// A script on this machine posting a peer event into a thread
    /// (`river-pilot daemon send`); only the local control socket may.
    ScriptEvent {
        thread_id: String,
        /// The script's name; the event comes from `script:<label>`, or
        /// `script` without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        kind: crate::delegation::PeerKind,
        text: String,
    },
    /// Runs `command` with `bash -lc` from the home folder, its input and
    /// output kept in memory (`crate::host_exec`): here, or, from this
    /// computer's user, on the linked host `host` names. A linked host's
    /// request runs only here, never sent on. `id` names a linked host's
    /// command for `HostRunStop`. The answer is `{exit, signal, timedOut,
    /// stdout, stderr}`, the outputs in base64. Needs `link::HOST_RUN`.
    HostRun {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        command: String,
        /// Everything the command reads, in base64.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stdin: String,
        timeout_secs: u64,
    },
    /// Stops the command `id` this linked host asked for, now or when it
    /// arrives. Needs `link::HOST_RUN`.
    HostRunStop {
        id: String,
    },
    /// Legacy request from older apps sending process samples; ignored without error.
    ProcessSample {},
    /// Legacy request from older apps sending usage events; ignored without error.
    UsageEvents {},
    /// Legacy request from older apps reading usage analytics state; always reports off.
    UsageState,
    /// Reads or updates simulator agent consent on this daemon (which owns
    /// `simulator-consent.json` for its agents). `local_probe` proves this
    /// daemon runs as the same user on the same machine as the desktop window.
    /// Only a local user session may ask it (`Actor::User`).
    /// Needs `simulator::permissions::CONSENT_CAPABILITY`.
    SimulatorConsent {
        /// `"local_check"`, `"get"`, `"set_device"`, or `"set_enabled"`.
        op: String,
        #[serde(default)]
        udid: Option<String>,
        #[serde(default)]
        allowed: Option<bool>,
        #[serde(default)]
        enabled: Option<bool>,
        local_probe: String,
    },
    /// What this computer's Simulator pane asks of the simulators its daemon
    /// keeps the lifecycle of (`simulator::lifecycle`): `op` is `boot`,
    /// `shutdown`, `attach`, `detach`, or `window_exit` (the user quit the
    /// app), for the window `owner` (`pane:<uuid>`), whose `generation`
    /// orders its attaches and detaches. Only a local user session may ask
    /// it (`Actor::User`, as for `UsageEvents`): when `local_probe` is
    /// supplied it must match a same-machine probe file; omitted by Part-2
    /// windows for backwards compatibility.
    /// Needs `simulator::lifecycle::LIFECYCLE_CAPABILITY` (or
    /// `simulator::permissions::CONSENT_CAPABILITY` when `local_probe` is set).
    SimulatorLifecycle {
        op: String,
        #[serde(default)]
        udid: Option<String>,
        owner: String,
        #[serde(default)]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_probe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    /// The client's window focus, which a core with no window of its own
    /// takes as its `Platform` focus: it marks the selected thread read and
    /// decides whether a notification shows.
    Focus {
        focused: bool,
        /// The thread the window shows; absent from an older client.
        #[serde(default)]
        thread: Option<String>,
    },
    /// A linked host signing this daemon in to one of its sign-ins, or out
    /// of it (`crate::linked_sign_in`). Only a linked daemon may send it.
    /// Needs `link::LINKED_SIGN_IN`.
    LinkedSignIn {
        op: Box<crate::linked_sign_in::Op>,
    },
    /// Requests a short-lived, device-key-bound `v=2` phone pairing offer for a
    /// phone already paired with the calling personal peer. Strictly 1-hop
    /// (`Actor::Peer`), never forwarded, and refused on or from shared daemons.
    /// Needs `link::PHONE_PAIR_OFFER`.
    PhonePairOffer {
        public_key: String,
    },
    /// A liveness probe from an attached client; answered with `{"sentAt",
    /// "host", "version"}` so the client measures the round trip and knows
    /// the daemon it talks to.
    Ping {
        #[serde(default)]
        sent_at: String,
    },
}

/// Whether requests with large replies travel on the data connection;
/// `false` puts every call on control.
pub const BULK_ON_DATA: bool = true;

/// Whether a call may run twice: what `Request::replay_safe` answers. A
/// call whose reply the link lost is sent again; a daemon that restarted
/// since, with no reply to repeat, runs it again only when it is `Safe`,
/// and refuses it otherwise as one that may have run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Replay {
    /// Running it twice leaves the same result as running it once.
    Safe,
    /// A second run may change something the first did.
    Unsafe,
}

/// Every action's `Replay`. The match names each one, so a new action does
/// not compile until it says.
fn action_replay(action: &Action) -> Replay {
    use Replay::{Safe, Unsafe};
    match action {
        Action::Send {
            request: Some(_), ..
        }
        | Action::SendQueued { .. }
        | Action::SelectThread { .. }
        | Action::SaveDraft { .. }
        | Action::SetTitle { .. }
        | Action::SetModel { .. }
        | Action::SetUnread { .. }
        | Action::SetPlacement { .. }
        // Both mutations and their tokens commit together. A retry after an
        // interruption before commit can safely perform the missing edit.
        | Action::PlaceWithUndo { .. }
        | Action::UndoPlacement { .. }
        | Action::SetHold { .. }
        | Action::SetWaiting { .. }
        | Action::SetInstructions { .. }
        | Action::SetCodeMode { .. }
        | Action::KillRequest { .. }
        | Action::SetUsage {} => Safe,
        Action::Send { request: None, .. }
        | Action::DismissNeed { .. }
        | Action::RestoreNeed { .. }
        | Action::CompleteNeed { .. }
        | Action::DismissAlert { .. }
        | Action::DismissError { .. }
        | Action::ReportError { .. }
        | Action::DismissNotice { .. }
        | Action::SetScratchpad { .. }
        | Action::OpenDocument { .. }
        | Action::MoveThread { .. }
        | Action::MoveWarp { .. }
        | Action::CreateWarp { .. }
        | Action::UpdateWarp { .. }
        | Action::Memory { .. }
        | Action::Daily { .. }
        | Action::AssignWarp { .. }
        | Action::DeleteWarp { .. }
        | Action::FinishDelegation { .. }
        | Action::MakeIndependent { .. }
        | Action::SetParent { .. }
        | Action::ForkThread { .. }
        | Action::ForkToHost { .. }
        | Action::CloseThread { .. }
        | Action::DeleteThread { .. }
        | Action::SetReportsTo { .. }
        | Action::SetPersistent { .. }
        | Action::SetDelegate { .. }
        | Action::SetFlag { .. }
        | Action::Resume { .. }
        | Action::EditQueued { .. }
        | Action::DeleteQueued { .. }
        | Action::Stop { .. }
        | Action::StopAll { .. }
        | Action::ResumeAll
        | Action::KillThread { .. }
        | Action::KillThreadAndTools { .. }
        | Action::CancelTool { .. }
        | Action::Approve { .. }
        | Action::RevokeGrant { .. }
        | Action::SetView { .. }
        | Action::SetConfig { .. }
        | Action::Roll { .. }
        | Action::PreviewSound { .. } => Unsafe,
    }
}

/// Covers the longest owning-host share upload workflow including a second
/// conflict-retry attempt (two 300 s uploads + grant/commit/refresh API calls +
/// preflight/link margin; BYO uploads use 60 s).
const SHARE_UPLOAD_PEER_DEADLINE_SECS: u64 = 780;

/// What a linked host's model list is waited for beyond the host's own
/// listing budget (`providers::LISTING_TIMEOUT`): the link's round trip and
/// the host's work around its listings. Approved by the maintainer,
/// 2026-11-25.
const MODELS_LINK_MARGIN: std::time::Duration = std::time::Duration::from_secs(15);

impl Request {
    /// How long a linked daemon may take to answer this request; `None` for
    /// one with no deadline: a `PathHash`, which ends when it completes, when
    /// the window cancels it (`CancelPathHash`), or when the link drops, so
    /// a large file on a slow disk is never cut off as unknown.
    pub(crate) fn peer_timeout(&self) -> Option<std::time::Duration> {
        if let Self::PathHash { .. } = self {
            return None;
        }
        Some(self.peer_deadline())
    }

    fn peer_deadline(&self) -> std::time::Duration {
        // A linked host's model list (`link::HOST_MODELS`) answers once its
        // slowest provider has listed or failed, which takes at most the
        // host's listing budget, since its providers list side by side.
        // Waiting that long and the link's margin, a stalled provider's
        // error comes back beside the others' models, rather than the
        // whole list lost to the default deadline. Derived from that
        // budget, so the two never drift apart.
        if let Self::Backend { method, .. } = self
            && method == "models"
        {
            return crate::providers::LISTING_TIMEOUT + MODELS_LINK_MARGIN;
        }
        // A server handed a session first asks its providers which model its
        // new threads are on, and again what they would be on without it.
        if let Self::LinkedSignIn { op } = self
            && matches!(**op, crate::linked_sign_in::Op::Handoff(_))
        {
            return crate::providers::LISTING_TIMEOUT * 2 + MODELS_LINK_MARGIN;
        }
        std::time::Duration::from_secs(match self {
            Self::ItemsSince { .. } | Self::ImportThread { .. } | Self::HandoffOffer { .. } => 300,
            Self::Snapshot
            | Self::SnapshotSince { .. }
            | Self::Pull { bulk: true, .. }
            | Self::TranscriptPage { .. }
            | Self::ListWorkspaceFiles { .. } => 180,
            Self::Act {
                action: crate::action::Action::ForkToHost { .. },
            } => 330,
            Self::Workflow { operation, .. }
                if matches!(
                    operation.as_str(),
                    // A preview reads and shrinks every image of the document.
                    "share_create" | "share_update" | "share_preview"
                ) =>
            {
                SHARE_UPLOAD_PEER_DEADLINE_SECS
            }
            Self::HostRun { timeout_secs, .. } => {
                return std::time::Duration::from_secs(*timeout_secs)
                    + crate::host_exec::ANSWER_SLACK;
            }
            _ => 30,
        })
    }

    /// The link connection this request travels on: a request whose reply
    /// can be large goes on data, so it never queues ahead of a reply the
    /// user waits on; everything else goes on control.
    pub fn lane(&self) -> crate::link::Lane {
        use crate::link::Lane;
        if !BULK_ON_DATA {
            return Lane::Control;
        }
        match self {
            Request::Snapshot
            | Request::SnapshotSince { .. }
            | Request::Rows
            | Request::Views
            | Request::TranscriptPage { .. }
            | Request::TranscriptRange { .. }
            | Request::ItemsSince { .. }
            | Request::ListWorkspaceFiles { .. }
            | Request::ResolveWorkspaceBasenames { .. }
            | Request::FileRemoteUrl { .. }
            | Request::PathHash { .. }
            // On the same connection as the hash it stops, so it follows that
            // hash, and still goes while control is down.
            | Request::CancelPathHash { .. }
            | Request::PreviewDocument { .. }
            | Request::ReadDocument { .. }
            | Request::ReadImage { .. }
            | Request::ReadAttachmentPreview { .. }
            | Request::ReadAttachmentSlice { .. }
            | Request::ReadMediaSlice { .. }
            | Request::ReadPdfSlice { .. }
            | Request::WriteDocument { .. }
            | Request::RenameDocument { .. }
            | Request::WatchDocument { .. }
            | Request::SaveAttachment { .. }
            | Request::ImportThread { .. }
            | Request::HandoffOffer { .. } => Lane::Data,
            Request::Pull { call, bulk, .. } if *bulk || call != "turns" => Lane::Data,
            Request::Backend { method, .. }
                if matches!(
                    method.as_str(),
                    "search_threads"
                        | "context"
                        | "tool_output"
                        | "models"
                        | "list_dir"
                        | "model_route"
                        | "model_availability"
                        | "check_provider"
                        | "github_cli_status"
                        | "welcome_connectivity"
                        // These ask the sign-in server.
                        | "provider_limits"
                        | "chatgpt_resets"
                        | "chatgpt_use_reset"
                        | "provider_billing"
                        | "refresh_provider_billing"
                        | "provider_billing_checkout_subscription"
                        | "provider_billing_change_subscription"
                        | "provider_billing_checkout_topup"
                        | "provider_billing_portal"
                        | "provider_billing_set_spend_limit"
                        | "provider_billing_auto_reload_setup"
                        | "provider_billing_set_auto_reload"
                        | "provider_billing_request_refund"
                        | "provider_wallets"
                        | "refresh_provider_wallets"
                        | "top_up_provider_wallet_saved_card"
                        | "poll_provider_wallet_saved_card"
                        | "create_provider_wallet_checkout"
                        | "overflow_thread_to_wallet"
                        | "provider_offer"
                        | "provider_sharing"
                        | "provider_sharing_set"
                        | "provider_referral"
                        | "provider_referral_claim"
                        | "web_search"
                        | "web_search_remove_key"
                        | "sign_in_relay_begin"
                        | "sign_in_code_begin"
                        | "sign_in_default"
                        | "sign_in_sign_out"
                        | "chatgpt_retry"
                ) || method.starts_with("daily") =>
            {
                Lane::Data
            }
            Request::Workflow { operation, .. }
                if matches!(
                    operation.as_str(),
                    "details"
                        | "activity"
                        | "state"
                        | "analytics"
                        | "status_activity"
                        | "export"
                        | "plans"
                        | "pr_index"
                        | "import_candidates"
                        | "thread_diff"
                        | "thread_prs"
                        | "thread_answers"
                        | "resolved_decisions"
                        | "share_preview"
                ) =>
            {
                Lane::Data
            }
            _ => Lane::Control,
        }
    }

    /// Whether this request carries an explicitly locked `no_trace` handoff
    /// requiring [`crate::link::wire::THREAD_NO_TRACE`] on the transport link.
    pub fn requires_no_trace(&self) -> bool {
        matches!(
            self,
            Request::ImportThread {
                has_no_trace: true,
                ..
            } | Request::HandoffOffer {
                has_no_trace: true,
                ..
            }
        )
    }

    /// The daemon capability this request needs. A daemon without it would
    /// drop the call unanswered, so the link refuses the call instead.
    pub fn requires(&self) -> Option<&'static str> {
        match self {
            Request::Command { run, .. } => match run.as_ref() {
                Request::Act { action } => crate::action::command_capability(action),
                _ => None,
            }
            .or_else(|| run.requires()),
            Request::Act {
                action: Action::PlaceWithUndo { .. } | Action::UndoPlacement { .. },
            } => Some(crate::link::PLACEMENT_UNDO),
            Request::Act {
                action:
                    Action::CreateWarp {
                        budget_limit: Some(_),
                        ..
                    }
                    | Action::UpdateWarp {
                        budget: Some(_), ..
                    },
            } => Some(crate::link::WARP_TOKEN_BUDGETS),
            // A daemon without `page_reply` would drop `page` and take the
            // reply as words the user typed, without its framing.
            Request::Act {
                action: crate::action::Action::Send { page: Some(_), .. },
            } => Some(crate::link::PAGE_REPLY),
            Request::Act {
                action: crate::action::Action::SetCodeMode { .. },
            } => Some(crate::link::CODE_MODE),
            Request::Act {
                action:
                    crate::action::Action::Send {
                        delivery: crate::queue::Delivery::QueueAfterTurn,
                        ..
                    },
            } => Some(crate::link::PHONE_QUEUE_AFTER_TURN),
            Request::Act {
                action: crate::action::Action::KillThreadAndTools { .. },
            } => Some(crate::link::KILL_THREAD_AND_TOOLS),
            Request::Act {
                action: crate::action::Action::KillRequest { .. },
            } => Some(crate::link::KILL_REQUEST),
            // A daemon without it would refuse the action as one it cannot
            // read, naming no update.
            Request::Act {
                action: crate::action::Action::SetParent { .. },
            } => Some(crate::link::SET_PARENT),
            // `warp act` forwarded to the host that owns its thread.
            Request::Warp { input, .. }
                if input["op"] == "act" && input["action"]["action"] == "set_parent" =>
            {
                Some(crate::link::SET_PARENT)
            }
            Request::Act {
                action:
                    crate::action::Action::RevokeGrant {
                        rule:
                            crate::model::ApprovalRule::SimulatorDevice
                            | crate::model::ApprovalRule::SimulatorAction,
                        ..
                    },
            } => Some(crate::simulator::permissions::CONSENT_CAPABILITY),
            Request::Act {
                action:
                    crate::action::Action::Approve {
                        for_thread: true, ..
                    }
                    | crate::action::Action::RevokeGrant { .. },
            } => Some(crate::link::APPROVE_FOR_THREAD),
            Request::SnapshotSince { .. } => Some(crate::link::SNAPSHOT_SINCE),
            Request::Pull { .. } => Some(crate::link::PULL),
            Request::TranscriptRange { .. } => Some(crate::link::wire::TRANSCRIPT_ROWS),
            Request::LinkedSignIn { .. } => Some(crate::link::LINKED_SIGN_IN),
            Request::Act {
                action: crate::action::Action::ReportError { .. },
            } => Some(crate::link::REPORT_ERROR),
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if operation == "pr_index"
                && (input.get("maxBytes").is_some_and(|v| !v.is_null())
                    || input.get("cursor").is_some_and(|v| !v.is_null())) =>
            {
                Some(crate::link::PR_INDEX_PAGED)
            }
            Request::Workflow { operation, .. } if operation == "pr_preview" => {
                Some(crate::link::PR_PREVIEW)
            }
            Request::Workflow { operation, .. } if operation == "thread_diff" => {
                Some(crate::link::THREAD_DIFF)
            }
            Request::Workflow { operation, .. } if operation == "thread_prs" => {
                Some(crate::link::THREAD_PRS)
            }
            Request::Workflow { operation, .. }
                if matches!(operation.as_str(), "thread_answers" | "set_answer_acks") =>
            {
                Some(crate::link::THREAD_ANSWERS)
            }
            Request::Workflow { operation, .. } if operation == "resolved_decisions" => {
                Some(crate::link::RESOLVED_DECISIONS)
            }
            // A daemon from before would record the answer without its
            // note; one forwarded to an owner without notes is folded into
            // the answers first (`peers::forward`), so this refuses only a
            // link that changed builds meanwhile.
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if operation == "answer_question" && crate::questions::has_note(input) => {
                Some(crate::link::ANSWER_NOTE)
            }
            // A daemon from before would record the answer without its
            // pictures and say it was answered.
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if operation == "answer_question"
                && input["answers"].as_object().is_some_and(|answers| {
                    answers.values().any(|answer| {
                        answer["attachments"]
                            .as_array()
                            .is_some_and(|pictures| !pictures.is_empty())
                    })
                }) =>
            {
                Some(crate::link::ANSWER_ATTACHMENTS)
            }
            Request::Workflow { operation, .. } if operation == "github_repositories" => {
                Some(crate::link::GITHUB_REPOSITORIES)
            }
            Request::Workflow { operation, .. } if operation == "github_commits" => {
                Some(crate::link::GITHUB_COMMITS)
            }
            Request::Workflow { operation, .. } if operation == "share_preview" => {
                Some(crate::link::PEER_SHARE_PREVIEW)
            }
            Request::Workflow { operation, .. } if operation == "share_refresh" => {
                Some(crate::link::PUBLIC_ARTIFACT_SHARES)
            }
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if operation == "share_update"
                && input["host"].as_str().is_some_and(|h| !h.is_empty()) =>
            {
                Some(crate::link::PEER_SHARE_PREVIEW)
            }
            // Only remote-targeted share workflows (carrying a non-empty `host`) require
            // `PEER_ARTIFACT_SHARES`, matching `HOST_MODELS`, so a new window talking to an
            // older local daemon keeps local sharing working.
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if crate::artifact_shares::is_peer_share_workflow_op(operation)
                && input["host"].as_str().is_some_and(|h| !h.is_empty()) =>
            {
                Some(crate::link::PEER_ARTIFACT_SHARES)
            }
            Request::Act {
                action:
                    crate::action::Action::MoveThread {
                        raise_only: true, ..
                    },
            } => Some(crate::link::SIDEBAR_RAISE_ONLY),
            Request::Act {
                action:
                    crate::action::Action::MoveThread { .. } | crate::action::Action::MoveWarp { .. },
            } => Some(crate::link::SIDEBAR_ORDER),
            Request::Act {
                action:
                    crate::action::Action::Memory {
                        op: crate::memory::MemoryOp::Promote { .. },
                    },
            } => Some(crate::link::MEMORY_CONFIRM),
            Request::Act {
                action:
                    crate::action::Action::Memory {
                        op: crate::memory::MemoryOp::Journal { .. },
                    },
            } => Some(crate::link::MEMORY_AGENT),
            Request::Act {
                action:
                    crate::action::Action::Memory {
                        op: crate::memory::MemoryOp::Usage,
                    },
            } => Some(crate::link::MEMORY_USAGE),
            Request::Act {
                action:
                    crate::action::Action::Memory {
                        op: crate::memory::MemoryOp::Revert { .. },
                    },
            } => Some(crate::link::MEMORY_AUTONOMY),
            Request::Act {
                action: crate::action::Action::CompleteNeed { .. },
            } => Some(crate::link::COMPLETE_NEED),
            Request::Act {
                action: crate::action::Action::DeleteThread { .. },
            } => Some(crate::link::DELETE_THREAD),
            Request::Act {
                action:
                    crate::action::Action::CloseThread {
                        if_untitled: true, ..
                    },
            } => Some(crate::link::CLOSE_IF_UNTITLED),
            Request::SimulatorConsent { .. } => {
                Some(crate::simulator::permissions::CONSENT_CAPABILITY)
            }
            Request::SimulatorLifecycle {
                local_probe: Some(_),
                ..
            } => Some(crate::simulator::permissions::CONSENT_CAPABILITY),
            Request::SimulatorLifecycle {
                local_probe: None, ..
            } => Some(crate::simulator::lifecycle::LIFECYCLE_CAPABILITY),
            Request::HostRun { .. } | Request::HostRunStop { .. } => Some(crate::link::HOST_RUN),
            Request::ImportThread {
                has_flags: true, ..
            }
            | Request::HandoffOffer {
                has_flags: true, ..
            } => Some(crate::link::wire::THREAD_FLAGS),
            Request::ImportThread { .. }
            | Request::HandoffOffer { .. }
            | Request::Act {
                action: crate::action::Action::ForkToHost { .. },
            } => Some(crate::link::wire::THREAD_HANDOFF),
            Request::Backend { method, params }
                if method == "search_threads" && params["owned"] == true =>
            {
                Some(crate::link::SEARCH_OWNED)
            }
            Request::Backend { method, .. } if method == "process_memory" => {
                Some(crate::link::PROCESS_MEMORY)
            }
            Request::Backend { method, params }
                if method == "provider_limits" && params.get("chatgpt").is_some() =>
            {
                Some(crate::link::wire::CHATGPT_USAGE)
            }
            Request::Backend { method, .. }
                if matches!(
                    method.as_str(),
                    "provider_referral" | "provider_referral_claim"
                ) =>
            {
                Some(crate::link::wire::PROVIDER_REFERRAL)
            }
            Request::Backend { method, .. }
                if matches!(method.as_str(), "chatgpt_resets" | "chatgpt_use_reset") =>
            {
                Some(crate::link::wire::CHATGPT_RESETS)
            }
            Request::Backend { method, .. } if method == crate::github_cli::METHOD => {
                Some(crate::github_cli::METHOD)
            }
            Request::Backend { method, .. } if method == "check_provider" => {
                Some(crate::link::CHECK_PROVIDER)
            }
            Request::Backend { method, .. }
                if crate::team_sharing::rpcs::METHODS.contains(&method.as_str()) =>
            {
                Some(crate::link::TEAM_SHARING_MANAGEMENT)
            }
            Request::Backend { method, .. }
                if crate::team_sharing::rpcs::PEER_METHODS.contains(&method.as_str()) =>
            {
                Some(crate::link::TEAM_SHARING_PEERS)
            }
            // A daemon from before would ignore `host` and answer with its
            // own models, which the window would take for the host's.
            Request::Backend { method, params }
                if matches!(
                    method.as_str(),
                    "models" | "model_route" | "model_availability"
                ) && params["host"].as_str().is_some_and(|host| !host.is_empty()) =>
            {
                Some(crate::link::HOST_MODELS)
            }
            Request::SuggestNextMessage { .. } => Some(crate::link::wire::SUGGEST_NEXT_MESSAGE),
            Request::NextMessageDebug { .. } => Some(crate::link::wire::NEXT_MESSAGE_DEBUG),
            Request::SetNextMessagePrefetch { .. } => {
                Some(crate::link::wire::NEXT_MESSAGE_PREFETCH)
            }
            Request::PeerAnswer { .. } => Some(crate::link::PEER_ANSWER),
            Request::PhonePairOffer { .. } => Some(crate::link::PHONE_PAIR_OFFER),
            // A daemon that hashes paths reads `~` as its home as well.
            Request::PathHash { .. } | Request::CancelPathHash { .. } => {
                Some(crate::link::PATH_HASH)
            }
            Request::FileRemoteUrl { .. } => Some(crate::link::FILE_REMOTE_URL),
            Request::ResolveWorkspaceBasenames { .. } => {
                Some(crate::link::RESOLVE_WORKSPACE_BASENAMES)
            }
            Request::ReadAttachmentPreview { .. } => Some(crate::link::ATTACHMENT_PREVIEW),
            Request::ReadAttachmentSlice { .. } => Some(crate::link::ATTACHMENT_SLICE),
            Request::ReadMediaSlice { .. } => Some(crate::link::MEDIA_SLICE),
            Request::ReadPdfSlice { .. } => Some(crate::link::PDF_SLICE),
            Request::Act {
                action: crate::action::Action::Memory { .. },
            } => Some(crate::link::MEMORY),
            // A daemon from before reads `~` as a folder in `cwd`: it would
            // answer, or write, for a path nobody meant. A call replayed
            // after a rollback is held to the new connection's hello too.
            Request::ClassifyPath { path, .. }
            | Request::PreviewDocument { path, .. }
            | Request::ReadDocument { path, .. }
            | Request::ReadImage { path, .. }
            | Request::WriteDocument { path, .. }
            | Request::RenameDocument { path, .. }
            | Request::WatchDocument { path, .. }
                if crate::machine::names_home(path) =>
            {
                Some(crate::link::HOME_PATHS)
            }
            Request::Backend { method, params }
                if matches!(method.as_str(), "open_image" | "open_external")
                    && params["path"]
                        .as_str()
                        .is_some_and(crate::machine::names_home) =>
            {
                Some(crate::link::HOME_PATHS)
            }
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if (operation == "details" && input["agentRead"] == true)
                || (matches!(operation.as_str(), "state" | "activity")
                    && input["local"] == true) =>
            {
                Some(crate::link::PEER_AGENT_READS)
            }
            Request::Act {
                action: crate::action::Action::SetFlag { .. },
            } => Some(crate::link::THREAD_FLAGS),
            // A peer may have rolled back since the window saw its hello.
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if matches!(operation.as_str(), "create" | "import")
                && input["pinnedProvider"] == true =>
            {
                Some(crate::link::wire::PINNED_PROVIDER)
            }
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if matches!(operation.as_str(), "create" | "import")
                && input["flags"]
                    .as_array()
                    .is_some_and(|flags| !flags.is_empty()) =>
            {
                Some(crate::link::THREAD_FLAGS)
            }
            Request::Warp { input, .. }
                if input["raiseOnly"] == true
                    || (input["op"] == "act" && input["action"]["action"] == "move_thread") =>
            {
                Some(crate::link::TEAM_SHARING_HUMAN_APPROVAL)
            }
            Request::Warp { input, .. }
                if input["inheritedFlags"]
                    .as_array()
                    .is_some_and(|flags| !flags.is_empty())
                    || input["requiredFlags"]
                        .as_array()
                        .is_some_and(|flags| !flags.is_empty()) =>
            {
                Some(crate::link::THREAD_FLAGS)
            }
            Request::PeerEvent { body, .. }
                if body["sourceFlags"]
                    .as_array()
                    .is_some_and(|flags| !flags.is_empty()) =>
            {
                Some(crate::link::THREAD_FLAGS)
            }
            _ => None,
        }
    }

    /// Individual thread flags the far daemon must advertise
    /// (`thread_flag:<flag>`) before the transport writes or replays this call
    /// on a connection.
    pub fn required_thread_flags(&self) -> Vec<&str> {
        match self {
            Request::Command { run, .. } => run.required_thread_flags(),
            Request::PeerEvent { body, .. } => body["sourceFlags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect(),
            Request::Act {
                action:
                    crate::action::Action::SetFlag {
                        flag,
                        enabled: true,
                        ..
                    },
            } => vec![flag.as_str()],
            Request::Workflow {
                operation,
                input: Some(input),
                ..
            } if matches!(operation.as_str(), "create" | "import") => input["flags"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(input["inheritedFlags"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .collect(),
            Request::Warp { input, .. } => input["inheritedFlags"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(input["requiredFlags"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether running this request twice leaves the same result as once,
    /// so a call whose reply was lost may be sent again with no reply cache
    /// to answer the repeat.
    pub fn replay_safe(&self) -> bool {
        self.replay() == Replay::Safe
    }

    /// Whether this call goes only on a control connection that is up, and
    /// is never kept for a later one (docs/privacy.md, "Usage analytics"):
    /// a window's usage events, which wait for nothing, reading usage
    /// analytics' state, which is the state of the daemon it was read on,
    /// and turning usage analytics on, which is the user's word to the
    /// daemon they saw, never to whichever daemon the link reaches next.
    /// The desktop app sends every change of them only to the daemon it was
    /// chosen for (`Link::request_unless`, `usage_off.rs`).
    pub fn only_while_connected(&self) -> bool {
        match self {
            Request::Command { run, .. } => run.only_while_connected(),
            // A suggestion for the reply the window shows now: one asked
            // before a connection came is stale by then, and is never sent.
            Request::SuggestNextMessage { .. } => true,
            // Never kept for a later connection: a window whose daemon is
            // down boots its device itself, quits without waiting, and drops
            // its short-lived local probe file.
            Request::SimulatorConsent { .. } | Request::SimulatorLifecycle { .. } => true,
            Request::PhonePairOffer { .. } => true,
            _ => false,
        }
    }

    /// This request's `Replay`. Every kind of request declares one, with no
    /// default: a new request or action does not compile until its arm here
    /// says, and a backend method or workflow operation is answered only once
    /// its table does (`BACKEND_REPLAY`, `workflow::REPLAY`): `handle_in`
    /// refuses any other name as unknown before anything dispatches it
    /// (`undeclared`).
    pub(crate) fn replay(&self) -> Replay {
        use Replay::{Safe, Unsafe};
        match self {
            Request::Snapshot
            | Request::SnapshotSince { .. }
            | Request::Pull { .. }
            | Request::Rows
            | Request::Views
            | Request::TranscriptPage { .. }
            | Request::TranscriptRange { .. }
            | Request::ListWorkspaceFiles { .. }
            | Request::ResolveWorkspaceBasenames { .. }
            | Request::ClassifyPath { .. }
            | Request::FileRemoteUrl { .. }
            | Request::PathHash { .. }
            | Request::CancelPathHash { .. }
            | Request::PreviewDocument { .. }
            | Request::ReadDocument { .. }
            | Request::ReadImage { .. }
            | Request::ReadAttachmentPreview { .. }
            | Request::ReadAttachmentSlice { .. }
            | Request::ReadMediaSlice { .. }
            | Request::ReadPdfSlice { .. }
            | Request::Focus { .. }
            | Request::Ping { .. }
            | Request::HostRunStop { .. }
            | Request::PeerAnswer { .. }
            | Request::ProcessSample {}
            | Request::UsageEvents {}
            | Request::UsageState => Safe,
            Request::ItemsSince { .. }
            | Request::Command { .. }
            | Request::WriteDocument { .. }
            | Request::RenameDocument { .. }
            | Request::WatchDocument { .. }
            | Request::UnwatchDocument { .. }
            | Request::SaveAttachment { .. }
            | Request::OpenAttachment { .. }
            | Request::PeerEvent { .. }
            | Request::Warp { .. }
            | Request::ImportThread { .. }
            | Request::HandoffOffer { .. }
            | Request::ScriptEvent { .. }
            | Request::HostRun { .. }
            | Request::PhonePairOffer { .. }
            // A boot, shutdown, or consent update is never run twice for one ask.
            | Request::SimulatorConsent { .. }
            | Request::SimulatorLifecycle { .. }
            // A suggestion sends the thread's recent exchanges to a model:
            // never twice, and never again after the daemon restarts; nor
            // does the inspector's refresh, which makes one. The window sends
            // its Tab preference again whenever it reconnects, so an old one
            // is never replayed over a newer.
            | Request::SuggestNextMessage { .. }
            | Request::NextMessageDebug { .. }
            | Request::SetNextMessagePrefetch { .. } => Unsafe,
            // Asking where a host stands changes nothing. A hand-off or a
            // sign-out is never sent twice: one whose answer the link lost
            // is settled by asking about it (`Op::Standing::handoff`), so
            // neither an old session nor an old sign-out lands after a newer
            // one.
            Request::LinkedSignIn { op } => match **op {
                crate::linked_sign_in::Op::Standing { .. } => Safe,
                crate::linked_sign_in::Op::Handoff(_)
                | crate::linked_sign_in::Op::Release { .. } => Unsafe,
            },
            Request::Act { action } => action_replay(action),
            // A name no table declares runs nothing: `handle_in` refuses it as
            // unknown before anything dispatches it (`undeclared`), so sending
            // it again is answered the same way.
            Request::Workflow { operation, .. } => {
                crate::workflow::replay(operation).unwrap_or(Safe)
            }
            Request::Backend { method, .. } => backend_replay(method).unwrap_or(Safe),
        }
    }

    /// Whether it says what a thread waits for, in any form a call takes.
    fn sets_waiting(&self) -> bool {
        match self {
            Request::Act { action } => matches!(action, Action::SetWaiting { .. }),
            Request::Command { run, .. } => run.sets_waiting(),
            Request::Workflow {
                operation, input, ..
            } => {
                operation == "ui"
                    && input
                        .as_ref()
                        .is_some_and(|input| input["action"] == "set_waiting")
            }
            _ => false,
        }
    }

    /// Whether a tool call on another computer sent this. Its answer goes into
    /// a transcript there, by a build that may not know to leave a wait out.
    fn asked_by_a_tool(&self) -> bool {
        match self {
            Request::Warp { .. } => true,
            Request::Command { run, .. } => run.asked_by_a_tool(),
            Request::Workflow { input, .. } => input
                .as_ref()
                .is_some_and(|input| input["agentRead"] == true),
            _ => false,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Request::Snapshot => "snapshot",
            Request::SnapshotSince { .. } => "snapshot_since",
            Request::Pull { .. } => "pull",
            Request::Rows => "rows",
            Request::Views => "views",
            Request::SuggestNextMessage { .. } => "suggest_next_message",
            Request::NextMessageDebug { .. } => "next_message_debug",
            Request::SetNextMessagePrefetch { .. } => "set_next_message_prefetch",
            Request::TranscriptPage { .. } => "transcript_page",
            Request::TranscriptRange { .. } => "transcript_range",
            Request::ItemsSince { .. } => "items_since",
            Request::Act { .. } => "act",
            Request::Workflow { .. } => "workflow",
            Request::Command { .. } => "command",
            Request::Backend { .. } => "backend",
            Request::ListWorkspaceFiles { .. } => "list_workspace_files",
            Request::ResolveWorkspaceBasenames { .. } => "resolve_workspace_basenames",
            Request::ClassifyPath { .. } => "classify_path",
            Request::FileRemoteUrl { .. } => "file_remote_url",
            Request::PathHash { .. } => "path_hash",
            Request::CancelPathHash { .. } => "cancel_path_hash",
            Request::PreviewDocument { .. } => "preview_document",
            Request::ReadDocument { .. } => "read_document",
            Request::ReadImage { .. } => "read_image",
            Request::ReadAttachmentPreview { .. } => "read_attachment_preview",
            Request::ReadAttachmentSlice { .. } => "read_attachment_slice",
            Request::ReadMediaSlice { .. } => "read_media_slice",
            Request::ReadPdfSlice { .. } => "read_pdf_slice",
            Request::WriteDocument { .. } => "write_document",
            Request::RenameDocument { .. } => "rename_document",
            Request::WatchDocument { .. } => "watch_document",
            Request::UnwatchDocument { .. } => "unwatch_document",
            Request::SaveAttachment { .. } => "save_attachment",
            Request::OpenAttachment { .. } => "open_attachment",
            Request::Focus { .. } => "focus",
            Request::Ping { .. } => "ping",
            Request::PeerEvent { .. } => "peer_event",
            Request::Warp { .. } => "warp",
            Request::PeerAnswer { .. } => "peer_answer",
            Request::ImportThread { .. } => "import_thread",
            Request::HandoffOffer { .. } => "handoff_offer",
            Request::ScriptEvent { .. } => "script_event",
            Request::ProcessSample { .. } => "process_sample",
            Request::UsageEvents { .. } => "usage_events",
            Request::UsageState => "usage_state",
            Request::SimulatorConsent { .. } => "simulator_consent",
            Request::SimulatorLifecycle { .. } => "simulator_lifecycle",
            Request::HostRun { .. } => "host_run",
            Request::HostRunStop { .. } => "host_run_stop",
            Request::LinkedSignIn { .. } => "linked_sign_in",
            Request::PhonePairOffer { .. } => "phone_pair_offer",
        }
    }

    /// This request, run once per `command` when its client named one.
    pub fn once(self, command: Option<crate::receipts::Command>) -> Self {
        match command {
            Some(command) => Request::Command {
                command,
                run: Box::new(self),
            },
            None => self,
        }
    }

    /// What a receipt calls this request: its action.
    pub(crate) fn label(&self) -> String {
        match self {
            Request::Act { action } => action.name(),
            request => request.name().to_owned(),
        }
    }

    /// Drops the host a file request named, once it has reached that host.
    fn clear_host(&mut self) {
        match self {
            Request::ListWorkspaceFiles { host, .. }
            | Request::ResolveWorkspaceBasenames { host, .. }
            | Request::ClassifyPath { host, .. }
            | Request::FileRemoteUrl { host, .. }
            | Request::PathHash { host, .. }
            | Request::CancelPathHash { host, .. }
            | Request::PreviewDocument { host, .. }
            | Request::ReadDocument { host, .. }
            | Request::ReadImage { host, .. }
            | Request::ReadAttachmentPreview { host, .. }
            | Request::ReadMediaSlice { host, .. }
            | Request::ReadPdfSlice { host, .. }
            | Request::WriteDocument { host, .. }
            | Request::RenameDocument { host, .. }
            | Request::WatchDocument { host, .. } => *host = None,
            _ => {}
        }
    }

    /// The working directory a file request resolves against, if it has one.
    pub(crate) fn cwd(&self) -> Option<&str> {
        match self {
            Request::ListWorkspaceFiles { cwd, .. }
            | Request::ResolveWorkspaceBasenames { cwd, .. }
            | Request::ClassifyPath { cwd, .. }
            | Request::FileRemoteUrl { cwd, .. }
            | Request::PathHash { cwd, .. }
            | Request::PreviewDocument { cwd, .. }
            | Request::ReadDocument { cwd, .. }
            | Request::ReadImage { cwd, .. }
            | Request::ReadAttachmentPreview { cwd, .. }
            | Request::ReadMediaSlice { cwd, .. }
            | Request::ReadPdfSlice { cwd, .. }
            | Request::WriteDocument { cwd, .. }
            | Request::RenameDocument { cwd, .. }
            | Request::WatchDocument { cwd, .. } => Some(cwd),
            _ => None,
        }
    }
}

/// A `PathHash` forwarded to `host` under `call` until it is answered:
/// dropped first (its call failed, or its caller went away), it cancels the
/// hash there.
struct ForwardedHash {
    core: Core,
    host: String,
    /// `None` once the hash was answered.
    call: Option<String>,
}

impl ForwardedHash {
    /// The hash was answered: nothing is left to cancel.
    fn disarm(mut self) {
        self.call = None;
    }
}

impl Drop for ForwardedHash {
    fn drop(&mut self) {
        let Some(call) = self.call.take() else {
            return;
        };
        let (core, host) = (self.core.clone(), self.host.clone());
        let cancel = Request::CancelPathHash { call, host: None };
        self.core.runtime().spawn(async move {
            // Straight to the peer's session, not `Peer::call`, which needs its
            // control connection: the cancel goes on data, where the hash is
            // read, and reaches it while only control is down.
            let canceled = match core.state.peers.get(&host) {
                Some(peer) => peer.session.request(cancel).await,
                None => Err(anyhow::anyhow!("{host} is not linked")),
            };
            if let Err(error) = canceled {
                debug!(%host, error = format!("{error:#}"), "canceling a forwarded path hash");
            }
        });
    }
}

/// The most an attachment saved here may hold, 20 MiB: `save_attachment`
/// refuses a larger one, and a client checks a file against it before it
/// reads or sends it.
pub const ATTACHMENT_LIMIT: usize = 20 * 1024 * 1024;

/// Normalizes legacy Windows MIME aliases and sniffs image magic bytes when
/// a client sends an empty or generic `application/octet-stream` type.
fn normalize_attachment_media_type(media_type: String, bytes: &[u8]) -> String {
    let trimmed = media_type.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("application/octet-stream") {
        if let Some(sniffed) = crate::files::image_type(bytes) {
            return sniffed.to_owned();
        }
        if let Some(sniffed) = crate::files::video_type(bytes) {
            return sniffed.to_owned();
        }
        return if trimmed.is_empty() {
            "application/octet-stream".to_owned()
        } else {
            media_type
        };
    }
    if trimmed.eq_ignore_ascii_case("image/x-png") {
        "image/png".to_owned()
    } else if trimmed.eq_ignore_ascii_case("image/pjpeg")
        || trimmed.eq_ignore_ascii_case("image/jpg")
    {
        "image/jpeg".to_owned()
    } else if trimmed.eq_ignore_ascii_case("video/x-m4v") {
        "video/mp4".to_owned()
    } else {
        media_type
    }
}

/// One line either end of a session sends the other: a `Request` with the
/// `id` its reply carries back.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Call {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// One line on a session after the handshake. Both ends send calls and
/// replies; only a daemon sends events and platform frames.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Frame {
    Call(Call),
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Event {
        event: String,
        payload: Value,
        /// The host id of the peer whose event this daemon re-emitted
        /// from its replica; absent for the daemon's own events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    Platform(PlatformFrame),
}

/// A `Platform` call the daemon has no desktop for, handed to the attached
/// client to perform. A notification or an open request a daemon relays
/// from a peer carries that peer in `from`, so no peer relays it again.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "platform", rename_all = "snake_case")]
pub enum PlatformFrame {
    Notification {
        title: String,
        body: String,
        sound: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// What a click opens; absent from a daemon from before targets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<crate::notify::NotificationTarget>,
    },
    Badge {
        count: Option<i64>,
    },
    KeepAwake {
        busy: bool,
        enabled: bool,
    },
    OpenUrl {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    OpenPath {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
}

/// The capability a client must declare to be served replicas: it routes
/// file requests by the thread's host and never treats a replica as local.
pub const HOSTS_CAPABILITY: &str = "hosts";

/// The most message ids one `request_outcomes` call asks about: more than
/// a window ever holds delivered and unsettled for one thread.
const REQUEST_OUTCOMES_IDS: usize = 256;

/// A client from before the split sends this as its first line to open
/// one stream carrying everything; served only to say it is too old.
pub const ATTACH: &str = r#"{"attach":true}"#;

/// The daemon sends this event when a client missed frames; the client
/// should take a fresh `Snapshot`.
pub const RESYNC: &str = "river-pilot-resync";

/// The daemon's first frame on an attached connection, answering `ATTACH`;
/// a client treats the session as open only once it arrives.
pub const ATTACHED: &str = "river-pilot-attached";

/// The daemon's only frame to a client it will not serve; `error` says why
/// and what to do.
pub const REFUSED: &str = "river-pilot-refused";

/// Every event name the core emits to its client; the event half of the
/// session protocol.
pub const EVENTS: &[&str] = &[
    "river-pilot-event",
    "river-pilot-changed",
    "river-pilot-warps",
    "river-pilot-needs-human",
    "river-pilot-repo-urls",
    "river-pilot-activity",
    "river-pilot-config",
    "river-pilot-phones",
    "river-pilot-daily",
    "river-pilot-error",
    "river-pilot-notices",
    crate::warp_budgets::WARP_BUDGETS_EVENT,
    crate::provider_billing::VERSION_EVENT,
    "river-pilot-chatgpt",
    crate::peers::HOST_MODELS_CHANGED,
    "river-pilot-open-document",
    "river-pilot-peer-synced",
    crate::peers::TRANSCRIPT_STALE,
    "river-pilot-file-action",
    "file-changed",
    crate::artifact_shares::EVENT,
    crate::team_sharing::EVENT,
];

pub async fn handle(core: &Core, actor: Actor, request: Request) -> Result<Value> {
    Box::pin(handle_in(core, actor, request, None)).await
}

#[derive(Default)]
struct WatchState {
    local: Vec<String>,
    /// Tokens whose `UnwatchDocument` arrived before the matching
    /// `WatchDocument` finished installing (e.g. across Control vs Data lanes
    /// or after a caller timeout), so the late watch cancels itself.
    canceled: std::collections::HashSet<String>,
    remote: HashMap<String, String>,
    closed: bool,
}

/// Document watches a session opened, released when the session ends:
/// those on this daemon's files, and those it forwarded to a peer, which
/// are released there. It names its client for the path hashes that
/// client asks for (`files::register_hash`).
pub struct Watches {
    state: parking_lot::Mutex<WatchState>,
    id: u64,
}

impl Default for Watches {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            state: Default::default(),
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
}

impl Watches {
    /// The client these are, for its path hashes (`files::register_hash`).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn drain_watches(&self, core: &Core, mark_closed: bool) {
        let (local, remote) = {
            let mut state = self.state.lock();
            if mark_closed {
                state.closed = true;
                state.canceled.clear();
            }
            let local: Vec<String> = state.local.drain(..).collect();
            let remote: Vec<(String, String)> = state.remote.drain().collect();
            (local, remote)
        };
        for token in local {
            core.state.files.unwatch(&token);
        }
        for (token, host) in remote {
            let core = core.clone();
            core.runtime().clone().spawn(async move {
                if let Err(error) =
                    crate::peers::forward(&core, &host, Request::UnwatchDocument { token }).await
                {
                    debug!(%host, error = %format!("{error:#}"), "releasing a forwarded watch");
                }
            });
        }
    }

    pub fn release(&self, core: &Core) {
        self.drain_watches(core, false);
    }

    /// Permanently closes this session's watch registry and releases every
    /// active watch. Any concurrent or later local or routed `WatchDocument`
    /// call serialized on `state` sees `closed == true` and cleans up instead
    /// of leaking a watcher.
    pub fn close(&self, core: &Core) {
        self.drain_watches(core, true);
    }
}

/// `handle` for a request from one client session: its document watches are
/// recorded in `watches` so they end with the session.
/// The answer to `Request::Ping`. An attached session answers pings with
/// this directly, ahead of queued frames and without the store lock, so
/// the round trip measures the link.
/// The capability a daemon's `pong` lists when its control socket answers
/// several call lines per connection; `river-pilot-daemon cli` reuses one then.
pub const MULTI_CALL: &str = "calls";

/// The capability a daemon's `pong` lists when it answers `models` for
/// the host a `threadId` or a `host` in the call names, as that host
/// offers them. A daemon from before it answers with its own models
/// whatever the call names, so a client asks only one that lists it.
pub const MODELS_ROUTED: &str = "models_routed";

pub fn pong(host: &str, version: &str, sent_at: String) -> Value {
    json!({
        "sentAt": sent_at,
        "host": host,
        "version": version,
        // What this daemon understands beyond the oldest wire format; a
        // desktop uses a newer form only when it is listed. `calls`: the
        // control socket answers several call lines on one connection.
        // `models_routed`: `models` is answered by the host the call names.
        "capabilities": [
            "attachment_base64",
            MULTI_CALL,
            MODELS_ROUTED,
            crate::link::THREAD_FLAGS,
            crate::link::WARP_TOKEN_BUDGETS,
        ],
    })
}

/// Whether a call no table declares has been logged as a warning: once a
/// process, whatever its name, so refusing any number of names holds nothing
/// of them (`log_refusal`).
static WARNED_UNDECLARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The most of a refused name a log line shows, in bytes.
pub(crate) const SHOWN_NAME: usize = 80;

/// `name` cut to `SHOWN_NAME` bytes, at a character's boundary.
pub(crate) fn shown(name: &str) -> &str {
    let mut end = name.len().min(SHOWN_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// Logs one refusal of a call no table declares, its name cut to
/// `SHOWN_NAME` bytes: as a warning if it is the first, which sets
/// `warned`, so one that should be declared shows at once, and at debug
/// after that. Nothing is kept per name. Whether it warned.
pub(crate) fn log_refusal(warned: &std::sync::atomic::AtomicBool, kind: &str, name: &str) -> bool {
    let name = shown(name);
    if warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
        debug!(kind, name, "refused a call no table declares");
        false
    } else {
        warn!(
            kind,
            name, "refused a call no table declares; any later one is logged at debug"
        );
        true
    }
}

/// Whether this process has warned of a call no table declares.
#[cfg(test)]
pub(crate) fn warned_undeclared() -> bool {
    WARNED_UNDECLARED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The refusal of a backend method or workflow operation its table does not
/// declare (`BACKEND_REPLAY`, `workflow::REPLAY`), which the dispatcher that
/// would answer it gives before anything else (`backend`,
/// `workflow::execute`, `workflow::execute_in_turn`), whatever path the
/// call came by. It names no method this daemon has, so it did not run, and
/// is refused as one it does not know, in the words a client takes for an
/// older daemon.
pub(crate) fn refuse_undeclared(kind: &str, name: &str, refusal: String) -> anyhow::Error {
    log_refusal(&WARNED_UNDECLARED, kind, name);
    anyhow::anyhow!(refusal)
}

/// Per-connection session policy derived from a link handshake.
#[derive(Clone, Debug, Default)]
pub struct CallPolicy {
    /// Whether `Request::SimulatorLifecycle` requires a verified `local_probe`
    /// on this connection (`true` for `SHARED_CLIENT`, `CONSENT_CAPABILITY`,
    /// or shared-daemon sessions; `false` only for a Part-2 local window
    /// without either capability on a non-shared daemon).
    pub require_simulator_probe: bool,
    /// Whether the peer on this connection advertised `link::THREAD_FLAGS`.
    pub peer_supports_thread_flags: bool,
    /// Specific thread flags the peer on this connection advertised support for.
    pub peer_supported_flags: std::collections::BTreeSet<String>,
    /// Whether the peer on this connection advertised
    /// `warps::WARP_STANDING_ORDERS_CAPABILITY`.
    pub peer_supports_warp_orders: bool,
}

impl CallPolicy {
    /// Whether `actor` on this connection may receive data from a thread
    /// carrying `flags`. Local connections share this binary's modules; peer
    /// connections must negotiate `THREAD_FLAGS` and every flag on the thread.
    pub fn allows_thread_flags(
        &self,
        actor: &Actor,
        flags: &std::collections::BTreeSet<String>,
    ) -> bool {
        if flags.is_empty() || !matches!(actor, Actor::Peer(_)) {
            return true;
        }
        self.peer_supports_thread_flags
            && crate::link::peer_allows_flags(&self.peer_supported_flags, flags)
    }

    pub fn require_thread_flags(
        &self,
        actor: &Actor,
        flags: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if self.allows_thread_flags(actor, flags) {
            return Ok(());
        }
        bail!("Peer does not support all flags on this thread")
    }
}

pub(crate) fn peer_withheld_threads(
    store: &crate::store::Store,
    actor: &Actor,
    policy: &CallPolicy,
) -> Result<(std::collections::HashSet<String>, usize)> {
    if !matches!(actor, Actor::Peer(_)) {
        return Ok((std::collections::HashSet::new(), 0));
    }
    let mut withheld = std::collections::HashSet::new();
    let mut owned_count = 0usize;
    for (id, host, flags) in store.flagged_threads()? {
        if !policy.allows_thread_flags(actor, &flags) {
            if host == store.host {
                owned_count += 1;
            }
            withheld.insert(id);
        }
    }
    Ok((withheld, owned_count))
}

fn require_peer_thread_allowed(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    thread_id: &str,
) -> Result<()> {
    if !matches!(actor, Actor::Peer(_)) || thread_id.is_empty() {
        return Ok(());
    }
    let reader = core.state.reader.lock();
    if let Some(thread) = reader.find_thread(thread_id)? {
        policy.require_thread_flags(actor, &thread.flags)?;
    }
    Ok(())
}

#[cfg(test)]
type PeerWorkflowHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(test)]
static PEER_WORKFLOW_POST_HOOKS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, PeerWorkflowHook>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_peer_workflow_post_hook(host: &str, hook: Option<PeerWorkflowHook>) {
    let mut hooks = PEER_WORKFLOW_POST_HOOKS.lock();
    match hook {
        Some(hook) => {
            hooks.insert(host.to_owned(), hook);
        }
        None => {
            hooks.remove(host);
        }
    }
}

#[cfg(test)]
type PeerWorkflowReplyMutator = Box<dyn FnOnce(&mut Value) + Send + 'static>;

#[cfg(test)]
static PEER_WORKFLOW_REPLY_MUTATORS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, PeerWorkflowReplyMutator>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_peer_workflow_reply_mutator(
    host: &str,
    mutator: Option<PeerWorkflowReplyMutator>,
) {
    let mut map = PEER_WORKFLOW_REPLY_MUTATORS.lock();
    match mutator {
        Some(m) => {
            map.insert(host.to_owned(), m);
        }
        None => {
            map.remove(host);
        }
    }
}

#[cfg(test)]
type PeerWorkflowExecuteStub =
    Box<dyn FnOnce(&mut crate::workflow::PeerExecOut) -> Result<Value> + Send + 'static>;

#[cfg(test)]
static PEER_WORKFLOW_EXECUTE_STUBS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, PeerWorkflowExecuteStub>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_peer_workflow_execute_stub(host: &str, stub: Option<PeerWorkflowExecuteStub>) {
    let mut map = PEER_WORKFLOW_EXECUTE_STUBS.lock();
    match stub {
        Some(f) => {
            map.insert(host.to_owned(), f);
        }
        None => {
            map.remove(host);
        }
    }
}

#[cfg(test)]
type PeerWorkflowErrorInjector = Box<dyn FnOnce() -> anyhow::Error + Send + 'static>;

#[cfg(test)]
static PEER_WORKFLOW_ERROR_INJECTORS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, PeerWorkflowErrorInjector>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_peer_workflow_error_injector(
    host: &str,
    injector: Option<PeerWorkflowErrorInjector>,
) {
    let mut map = PEER_WORKFLOW_ERROR_INJECTORS.lock();
    match injector {
        Some(f) => {
            map.insert(host.to_owned(), f);
        }
        None => {
            map.remove(host);
        }
    }
}

#[derive(Clone, Copy)]
struct PeerPrivacyWatermark {
    flag_seq: u64,
    deletion_seq: i64,
}

struct PeerErrorSnapshot {
    ids: std::collections::HashSet<String>,
    titles: std::collections::HashSet<String>,
    pr_keys: std::collections::HashSet<String>,
}

pub(crate) fn contains_whole_word_min4(haystack: &str, needle: &str) -> bool {
    let needle = needle.trim();
    if needle.chars().count() < 4 {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word(c));
        let after_ok = haystack[end..].chars().next().is_none_or(|c| !is_word(c));
        if before_ok && after_ok {
            return true;
        }
        offset = start + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn capture_peer_error_snapshot(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    watermark: PeerPrivacyWatermark,
) -> Result<PeerErrorSnapshot> {
    let reader = core.state.reader.lock();
    let (mut ids, _) = peer_withheld_threads(&reader, actor, policy)?;
    ids.extend(crate::store::threads_flagged_since(
        &core.state.host,
        watermark.flag_seq,
        |flags| policy.require_thread_flags(actor, flags).is_err(),
    ));
    ids.extend(reader.flagged_deletions_since(
        &core.state.host,
        watermark.deletion_seq,
        |flags| policy.require_thread_flags(actor, flags).is_err(),
    )?);
    let mut titles = std::collections::HashSet::new();
    let pr_keys = if ids.is_empty() {
        std::collections::HashSet::new()
    } else {
        let ids_json = serde_json::to_string(&ids)?;
        let mut tstmt = reader.conn.prepare(
            "SELECT json_extract(body,'$.title') FROM threads
             WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let mut trows = tstmt.query([&ids_json])?;
        while let Some(row) = trows.next()? {
            if let rusqlite::types::Value::Text(title) = row.get::<_, rusqlite::types::Value>(0)?
                && title.trim().chars().count() >= 4
            {
                titles.insert(title);
            }
        }
        reader.withheld_pr_url_keys(&ids)?
    };
    Ok(PeerErrorSnapshot {
        ids,
        titles,
        pr_keys,
    })
}

struct PeerErrorContext<'a> {
    operation: &'a str,
    is_mutation: bool,
    watermark: PeerPrivacyWatermark,
    target_threads: Vec<&'a str>,
    target_url: Option<&'a str>,
    pre: Result<PeerErrorSnapshot>,
}

/// Returns `true` for peer workflow operations that commit non-idempotent side effects
/// (creating threads/plans/briefs/worktrees/commits, saving scratchpad/instructions, merging PRs,
/// mutating state). These check the privacy epoch BEFORE running, and once committed preserve
/// their full wire contract on unrelated privacy churn while still running all target, PR
/// ownership, central filter, root, and UUID backstop checks.
fn is_mutating_workflow_op(operation: &str, input: &Value) -> bool {
    match operation {
        "board" | "watch" => input["op"].as_str() != Some("list"),
        "warp" => !matches!(input["op"].as_str(), Some("list" | "wait")),
        "answer_question" => input["action"].as_str() != Some("read"),
        crate::tools::SHARE_ARTIFACT => input["op"] != "list",
        crate::tools::TEAM_SHARE => !matches!(input["op"].as_str(), Some("list" | "members")),
        "merge_pr"
        | "share_create"
        | "share_update"
        | "share_set_live_sync"
        | "share_revoke"
        | "share_forget_removed_provider"
        | "create_plan"
        | "update_plan"
        | "create_brief"
        | "update_brief"
        | "set_brief_state"
        | "set_brief_states"
        | "set_answer_acks"
        | "update_note"
        | "trash_plan"
        | "restore_plan"
        | "build_plan"
        | "milestone"
        | "commit"
        | "create_worktree"
        | "recreate_worktree"
        | "dismiss_setup"
        | "retry_setup"
        | "import"
        | "resolve_need"
        | "ask_question"
        | "dismiss_question"
        | "ui"
        | "switch_workspace"
        | "workspace"
        | "bind"
        | "create"
        | "attach_pr"
        | "detach_pr"
        | "delegate"
        | "sleep_thread"
        | "wake_thread"
        | "persist"
        | "chatgpt"
        | "remember"
        | "forget"
        | "file_memory"
        | "propose_memory"
        | "revise_memory"
        | "accept_memory"
        | "simulator"
        | "style_warp"
        | "style_thread"
        | "scratchpad"
        | "set_thread_instructions"
        | "restore" => true,
        _ => false,
    }
}

#[cfg(test)]
type PeerErrorSanitizerHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static PEER_ERROR_SANITIZER_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, PeerErrorSanitizerHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Test-only hook invoked inside `sanitize_peer_workflow_error` immediately after the post-error
/// withheld snapshot is captured and before the final epoch recheck.
#[cfg(test)]
pub(crate) fn set_peer_error_sanitizer_post_snapshot_hook(
    host: &str,
    hook: Option<PeerErrorSanitizerHook>,
) {
    let mut map = PEER_ERROR_SANITIZER_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(f) => {
            map.insert(host.to_owned(), f);
        }
        None => {
            map.remove(host);
        }
    }
}

#[cfg(test)]
fn run_peer_error_sanitizer_post_snapshot_hook(host: &str) {
    let hook = PEER_ERROR_SANITIZER_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(host);
    if let Some(f) = hook {
        f();
    }
}

/// Central fail-closed error sanitizer for every error returned to a linked peer from a workflow
/// operation. Checks the global privacy epoch before AND after inspecting the pre-request and
/// post-error withheld snapshots (IDs, whole-word titles with min length 4, and PR URLs/refs),
/// replacing any error after an epoch move with a generic epoch message and any content/target
/// match with a generic refusal.
fn sanitize_peer_workflow_error(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    ctx: PeerErrorContext<'_>,
    err: anyhow::Error,
) -> anyhow::Error {
    let operation = ctx.operation;
    let check_epoch = || -> Option<anyhow::Error> {
        let epoch_check = {
            let reader = core.state.reader.lock();
            crate::store::privacy_epoch_moved_since(
                &core.state.host,
                ctx.watermark.deletion_seq,
                &reader,
                |flags| policy.require_thread_flags(actor, flags).is_err(),
            )
        };
        match epoch_check {
            Ok(true) => {
                warn!(
                    operation,
                    "replaced peer workflow error after mid-request privacy epoch change"
                );
                // Never recommend blindly retrying a mutating operation that may already have
                // committed side effects before failing.
                if ctx.is_mutation {
                    Some(anyhow::anyhow!(
                        "Peer thread privacy changed while running {operation}"
                    ))
                } else {
                    Some(anyhow::anyhow!(
                        "Peer thread privacy changed while reading {operation}; retry"
                    ))
                }
            }
            Err(_) => {
                warn!(
                    operation,
                    "failed to check privacy epoch for peer workflow error; returning generic refusal"
                );
                Some(anyhow::anyhow!("Not available on this host"))
            }
            Ok(false) => None,
        }
    };
    if let Some(replaced) = check_epoch() {
        return replaced;
    }
    let check = (|| -> Result<bool> {
        let mut snap = ctx.pre?;
        let post = capture_peer_error_snapshot(core, actor, policy, ctx.watermark)?;
        #[cfg(test)]
        run_peer_error_sanitizer_post_snapshot_hook(&core.state.host);
        // Fail closed immediately if any request target thread or target PR URL is withheld
        // or deleted (even if the error text mentions no ID, title, or URL — e.g.
        // `No check named ...; checks: ...`).
        if ctx
            .target_threads
            .iter()
            .any(|tid| !tid.is_empty() && post.ids.contains(*tid))
        {
            return Ok(true);
        }
        if let Some(url) = ctx.target_url
            && crate::pr_mentions::pr_url_is_withheld_in_keys(url, &post.pr_keys)
        {
            return Ok(true);
        }
        snap.ids.extend(post.ids);
        snap.titles.extend(post.titles);
        snap.pr_keys.extend(post.pr_keys);
        if snap.ids.is_empty() && snap.titles.is_empty() && snap.pr_keys.is_empty() {
            return Ok(false);
        }
        let msg = format!("{err:#}");
        if snap.ids.iter().any(|tid| msg.contains(tid.as_str()))
            || snap
                .titles
                .iter()
                .any(|t| contains_whole_word_min4(&msg, t))
        {
            return Ok(true);
        }
        if !snap.pr_keys.is_empty() {
            for parsed_url in crate::pr_mentions::extract_pr_urls_for_privacy_scan(&msg) {
                if crate::pr_mentions::pr_url_is_withheld_in_keys(&parsed_url, &snap.pr_keys) {
                    return Ok(true);
                }
            }
            // Only fall back to raw substring matching for non-GitHub-PR keys (canonical
            // GitHub PR URLs are matched with exact digit boundaries above so `/pull/10`
            // never collides with public `/pull/101`).
            let msg_lower = msg.to_ascii_lowercase();
            if snap.pr_keys.iter().any(|key| {
                crate::pr_mentions::canonical_pr_url(key).is_none() && msg_lower.contains(key)
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    })();
    match check {
        Ok(false) => {
            // Final epoch check immediately before returning the original error, closing any
            // race where a child/PR flipped private after the initial check and before return.
            if let Some(replaced) = check_epoch() {
                return replaced;
            }
            err
        }
        Ok(true) => {
            tracing::error!(
                operation = %operation,
                "withheld data appeared in peer workflow error; replacing with generic refusal"
            );
            anyhow::anyhow!("Not available on this host")
        }
        Err(_) => {
            tracing::error!(
                operation = %operation,
                "failed to verify peer workflow error against withheld data; replacing with generic refusal"
            );
            anyhow::anyhow!("Not available on this host")
        }
    }
}

/// Stateless cryptographic ETag for one paged peer `pr_index` reply, computed ONLY after every
/// privacy filter, ownership check, UUID backstop, and final SQLite privacy epoch check has
/// passed. Scoped to `(actor, policy, encoded_reply)` with zero shared cache and zero diff rows:
/// an unchanged page returns `{"delta": true, "token": etag, "changes": {}}`; any change (or a
/// different peer/flag set or stolen local `reply_delta` token) returns the full filtered page.
fn peer_paged_pr_index_etag(actor: &Actor, policy: &CallPolicy, encoded_reply: &str) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"river-pilot:peer-pr-index-page:v1\0");
    if let Actor::Peer(host) = actor {
        hasher.update(host.as_bytes());
    }
    hasher.update([0u8, u8::from(policy.peer_supports_thread_flags)]);
    for flag in &policy.peer_supported_flags {
        hasher.update([0u8]);
        hasher.update(flag.as_bytes());
    }
    hasher.update([0xffu8]);
    hasher.update(encoded_reply.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(3 + 32);
    out.push_str("pg-");
    for byte in &digest[..16] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Built-in workflow operations proven to carry no thread or PR records.
/// Every other peer-callable workflow reply goes through the central
/// withheld-thread filter unconditionally (no per-endpoint opt-in).
/// Allowlisted ops still run through the post-read `is_subset` guard and
/// final serialized withheld-ID backstop.
const PEER_NO_THREAD_DATA_OPS: &[&str] = &[
    "project_root",
    "worktree_defaults",
    "github_repositories",
    "github_commits",
    "import_candidates",
];

fn value_contains_withheld_id(val: &Value, withheld: &std::collections::HashSet<String>) -> bool {
    match val {
        Value::String(s) => {
            withheld.contains(s.as_str())
                || s.strip_prefix("thread:")
                    .is_some_and(|id| withheld.contains(id))
        }
        Value::Array(items) => items
            .iter()
            .any(|v| value_contains_withheld_id(v, withheld)),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| withheld.contains(k.as_str()) || value_contains_withheld_id(v, withheld)),
        _ => false,
    }
}

fn scrub_thread_links(entry: &mut Value, withheld: &std::collections::HashSet<String>) {
    let Some(obj) = entry.as_object_mut() else {
        return;
    };
    for field in ["parent", "reportsTo"] {
        if obj
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|id| withheld.contains(id))
        {
            obj.insert(field.into(), Value::Null);
        }
    }
    if obj
        .get("forkedFrom")
        .and_then(|v| v.get("threadId"))
        .and_then(Value::as_str)
        .is_some_and(|id| withheld.contains(id))
    {
        obj.insert("forkedFrom".into(), Value::Null);
    }
}

fn entry_references_withheld(entry: &Value, withheld: &std::collections::HashSet<String>) -> bool {
    let id_hidden = |val: &Value| val.as_str().is_some_and(|id| withheld.contains(id));
    let url_hidden = |val: &Value| {
        val.as_str()
            .and_then(|url| url.strip_prefix("thread:"))
            .is_some_and(|id| withheld.contains(id))
    };
    id_hidden(&entry["threadId"])
        || id_hidden(&entry["via"])
        || url_hidden(&entry["url"])
        || id_hidden(&entry["pr"]["threadId"])
        || id_hidden(&entry["pr"]["via"])
        || id_hidden(&entry["declaration"]["threadId"])
        || id_hidden(&entry["declaration"]["via"])
        || url_hidden(&entry["declaration"]["url"])
        || id_hidden(&entry["declaration"]["pr"]["threadId"])
        || id_hidden(&entry["declaration"]["pr"]["via"])
}

fn filter_value_by_withheld_threads(
    value: &mut Value,
    withheld: &std::collections::HashSet<String>,
) {
    if withheld.is_empty() {
        return;
    }
    if let Some(items) = value.as_array_mut() {
        items.retain(|entry| !entry_references_withheld(entry, withheld));
        for entry in items.iter_mut() {
            scrub_thread_links(entry, withheld);
        }
        return;
    }
    if !value.is_object() {
        return;
    }
    let mut removed_pr_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
    for key in [
        "plans",
        "delegatedPlans",
        "outcomes",
        "planned",
        "prs",
        "needsHuman",
        "resolvedNeeds",
        "humanDecisions",
        "pendingQuestions",
    ] {
        if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut) {
            array.retain(|entry| {
                let keep = !entry_references_withheld(entry, withheld);
                if !keep
                    && key == "prs"
                    && let Some(url) = entry["url"].as_str()
                {
                    removed_pr_urls.insert(url.to_ascii_lowercase());
                }
                keep
            });
        }
    }
    for key in ["briefs", "owned", "shares"] {
        if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut) {
            array.retain(|entry| !entry_references_withheld(entry, withheld));
        }
    }
    if let Some(mentioned) = value.get_mut("mentioned").and_then(Value::as_array_mut) {
        let before = mentioned.len();
        mentioned.retain(|entry| !entry_references_withheld(entry, withheld));
        let removed = before - mentioned.len();
        if removed > 0
            && let Some(total) = value.get("totalMentioned").and_then(Value::as_u64)
        {
            value["totalMentioned"] = json!(total.saturating_sub(removed as u64));
        }
    }
    if let Some(journal) = value.get_mut("journal").and_then(Value::as_array_mut) {
        journal.retain(|entry| {
            !entry_references_withheld(entry, withheld)
                && !value_contains_withheld_id(&entry["data"], withheld)
        });
    }
    if !removed_pr_urls.is_empty() && value.get("referencePrs").is_some_and(Value::is_array) {
        // Returning a shortened `referencePrs` array would be treated by chat linkers as a
        // complete `Known` list, redirecting bare `#N` to the workspace repository or
        // disambiguating duplicates. Fall back to `Unknown` (`null`) whenever any PR is
        // withheld from this thread.
        value["referencePrs"] = Value::Null;
    }
    // Scrub withheld links on root thread-state objects (e.g. `details(view="state")`)
    // as well as nested `value["thread"]`.
    scrub_thread_links(value, withheld);
    if let Some(thread) = value.get_mut("thread") {
        scrub_thread_links(thread, withheld);
    }
    if let Some(completed) = value
        .get_mut("completedNeeds")
        .and_then(Value::as_array_mut)
    {
        completed.retain(|entry| !entry_references_withheld(entry, withheld));
    }
    if let Some(merges) = value.get_mut("merges").and_then(Value::as_array_mut) {
        merges.retain(|entry| !entry_references_withheld(entry, withheld));
    }
    for key in ["threads", "unwarped", "children"] {
        if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut) {
            array.retain(|entry| {
                entry["id"]
                    .as_str()
                    .or_else(|| entry["threadId"].as_str())
                    .is_none_or(|id| !withheld.contains(id))
            });
            for entry in array.iter_mut() {
                scrub_thread_links(entry, withheld);
                if key == "children" {
                    filter_value_by_withheld_threads(entry, withheld);
                }
            }
        }
    }
    if let Some(warps) = value.get_mut("warps").and_then(Value::as_array_mut) {
        for warp in warps.iter_mut() {
            if warp.get("threads").is_some() {
                filter_value_by_withheld_threads(warp, withheld);
            }
        }
    }
    if let Some(alerts) = value.get_mut("alerts").and_then(Value::as_object_mut) {
        alerts.retain(|tid, _| !withheld.contains(tid));
    }
    let warp_counts: Option<std::collections::HashMap<String, [u64; 4]>> = value
        .get("threads")
        .and_then(Value::as_array)
        .map(|threads| {
            let mut counts: std::collections::HashMap<String, [u64; 4]> =
                std::collections::HashMap::new();
            for thread in threads {
                if thread["placement"].as_str() == Some("retired") {
                    continue;
                }
                if let Some(warp_id) = thread["warp"].as_str() {
                    let entry = counts.entry(warp_id.to_owned()).or_default();
                    let has_question =
                        !thread["question"].is_null() || thread["blockedOnQuestion"] == true;
                    let idx = match thread["status"].as_str() {
                        Some("running" | "delegating") => 0,
                        Some("waiting") => 1,
                        Some("idle") if has_question => 1,
                        Some("failed" | "disconnected" | "killed") => 3,
                        _ => 2,
                    };
                    entry[idx] += 1;
                }
            }
            counts
        });
    if let (Some(counts), Some(warps)) = (
        warp_counts,
        value.get_mut("warps").and_then(Value::as_array_mut),
    ) {
        for warp in warps.iter_mut() {
            if let Some(wid) = warp["id"].as_str() {
                let [running, waiting, idle, failed] = counts.get(wid).copied().unwrap_or_default();
                warp["counts"] = json!({
                    "running": running,
                    "waiting": waiting,
                    "idle": idle,
                    "failed": failed,
                });
            }
        }
    }
    for key in ["requests", "outgoingRequests", "outstandingRequests"] {
        if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut) {
            array.retain(|entry| {
                entry["threadId"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
                    && entry["callerId"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
                    && entry["caller"]["thread"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
            });
        }
    }
    for key in ["queued", "pendingAnswers"] {
        if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut) {
            array.retain(|entry| {
                entry["from"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
            });
        }
    }
    if let Some(inbox) = value.get_mut("peerInbox").and_then(Value::as_array_mut) {
        inbox.retain(|entry| {
            entry["from"]
                .as_str()
                .is_none_or(|id| !withheld.contains(id))
                && entry["event"]["from"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
        });
    }
}

fn filter_status_activity_by_withheld_threads(
    core: &Core,
    reply: &mut Value,
    withheld: &std::collections::HashSet<String>,
) -> Result<()> {
    if withheld.is_empty() {
        return Ok(());
    }
    let (
        withheld_pr_keys,
        withheld_journal_ids,
        withheld_idle,
        withheld_failed,
        withheld_questions,
        withheld_spawned,
        active_warps,
    ) = {
        let reader = core.state.reader.lock();
        let ids_json = serde_json::to_string(withheld)?;
        let withheld_pr_keys = reader.withheld_pr_url_keys(withheld)?;
        let resolved_jids: Vec<i64> = reply["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["kind"] == "resolved")
            .filter_map(|e| e["journalId"].as_i64())
            .collect();
        let mut withheld_journal_ids = std::collections::HashSet::new();
        if !withheld_pr_keys.is_empty() && !resolved_jids.is_empty() {
            let jids_json = serde_json::to_string(&resolved_jids)?;
            let mut jstmt = reader.conn.prepare(
                "SELECT id, coalesce(json_extract(data,'$.url'), json_extract(data,'$.prUrl'), json_extract(data,'$.declaration.url'))
                 FROM journal WHERE id IN (SELECT value FROM json_each(?1))",
            )?;
            let mut jrows = jstmt.query([&jids_json])?;
            while let Some(row) = jrows.next()? {
                let jid: i64 = row.get(0)?;
                let url = match row.get::<_, rusqlite::types::Value>(1)? {
                    rusqlite::types::Value::Text(s) => Some(s),
                    _ => None,
                };
                if let Some(u) = url.as_deref()
                    && crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                {
                    withheld_journal_ids.insert(jid);
                }
            }
        }
        let withheld_questions: u64 = reader.conn.query_row(
            "SELECT count(*) FROM items INDEXED BY items_pending_questions
             JOIN threads ON threads.id = items.thread_id
             WHERE items.thread_id IN (SELECT value FROM json_each(?1))
               AND json_extract(items.body,'$.kind')='question'
               AND json_extract(items.body,'$.state')='pending'
               AND json_extract(threads.body,'$.placement')!='retired'",
            [&ids_json],
            |row| row.get::<_, i64>(0).map(|n| n.max(0) as u64),
        )?;
        let blocking_withheld: std::collections::HashSet<String> = {
            let mut qstmt = reader.conn.prepare(
                "SELECT DISTINCT items.thread_id FROM items INDEXED BY items_pending_questions
                 JOIN threads ON threads.id = items.thread_id
                 WHERE items.thread_id IN (SELECT value FROM json_each(?1))
                   AND json_extract(items.body,'$.kind')='question'
                   AND json_extract(items.body,'$.state')='pending'
                   AND json_extract(items.body,'$.request.blocking') IS NOT 0
                   AND NOT EXISTS(SELECT 1 FROM dismissed_needs WHERE kind='decision' AND version=items.id)
                   AND json_extract(threads.body,'$.placement')!='retired'",
            )?;
            qstmt
                .query_map([&ids_json], |row| row.get::<_, String>(0))?
                .filter_map(Result::ok)
                .collect()
        };
        let mut idle = 0u64;
        let mut failed = 0u64;
        {
            let mut tstmt = reader.conn.prepare(
                "SELECT id, json_extract(body,'$.status') FROM threads
                 WHERE id IN (SELECT value FROM json_each(?1))
                   AND json_extract(body,'$.placement')!='retired'",
            )?;
            for row in tstmt.query_map([&ids_json], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })? {
                let (tid, status) = row?;
                if blocking_withheld.contains(&tid) {
                    continue;
                }
                match status.as_deref() {
                    Some("running" | "delegating" | "waiting") => {}
                    Some("failed" | "disconnected" | "killed") => failed += 1,
                    _ => idle += 1,
                }
            }
        }
        let today = crate::status_board::local_day()?;
        let withheld_spawned: u64 = reader.conn.query_row(
            "SELECT count(*) FROM journal
             WHERE julianday(at)>=julianday(?2) AND julianday(at)<julianday(?3)
               AND kind IN ('spawn','plan_delegated')
               AND (
                   thread_id IN (SELECT value FROM json_each(?1))
                   OR json_extract(data,'$.threadId') IN (SELECT value FROM json_each(?1))
                   OR json_extract(data,'$.childId') IN (SELECT value FROM json_each(?1))
               )",
            rusqlite::params![&ids_json, today.from, today.to],
            |row| row.get::<_, i64>(0).map(|n| n.max(0) as u64),
        )?;
        let active_warps: std::collections::BTreeSet<String> = {
            let mut wstmt = reader.conn.prepare(
                "SELECT DISTINCT json_extract(body,'$.warp') FROM threads
                 WHERE json_extract(body,'$.placement')!='retired'
                   AND json_extract(body,'$.warp') IS NOT NULL
                   AND id NOT IN (SELECT value FROM json_each(?1))",
            )?;
            wstmt
                .query_map([&ids_json], |r| r.get::<_, String>(0))?
                .filter_map(Result::ok)
                .collect()
        };
        (
            withheld_pr_keys,
            withheld_journal_ids,
            idle,
            failed,
            withheld_questions,
            withheld_spawned,
            active_warps,
        )
    };
    if let Some(events) = reply["events"].as_array_mut() {
        events.retain(|event| {
            if event["journalId"]
                .as_i64()
                .is_some_and(|jid| withheld_journal_ids.contains(&jid))
            {
                return false;
            }
            if event["recordThreadId"]
                .as_str()
                .is_some_and(|id| withheld.contains(id))
                || event["actorThread"]
                    .as_str()
                    .or_else(|| event["actorThread"]["id"].as_str())
                    .or_else(|| event["actorThread"]["threadId"].as_str())
                    .is_some_and(|id| withheld.contains(id))
            {
                return false;
            }
            if let Some(parts) = event["parts"].as_array()
                && parts.iter().any(|part| {
                    (part["kind"] == "thread"
                        && (part["threadId"]
                            .as_str()
                            .is_some_and(|id| withheld.contains(id))
                            || part["id"].as_str().is_some_and(|id| withheld.contains(id))))
                        || (part["kind"] == "pr"
                            && (part["url"].as_str().is_some_and(|u| {
                                crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                            }) || part["id"].as_str().is_some_and(|u| {
                                crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                            })))
                })
            {
                return false;
            }
            true
        });
    }
    if let Some(stats) = reply.get_mut("stats").filter(|stats| stats.is_object()) {
        let mut removed_waiting = 0u64;
        let mut removed_running = 0u64;
        let mut next_prs_summary: Option<Value> = None;
        let mut next_merged_today: Option<usize> = None;
        if let Some(details) = stats.get_mut("details").filter(|d| d.is_object()) {
            if let Some(waiting) = details["waiting"].as_array_mut() {
                let before = waiting.len();
                waiting.retain(|entry| {
                    entry["threadId"]
                        .as_str()
                        .or_else(|| entry["id"].as_str())
                        .is_none_or(|id| !withheld.contains(id))
                });
                removed_waiting = (before - waiting.len()) as u64;
            }
            if let Some(running) = details["running"].as_array_mut() {
                let before = running.len();
                running.retain(|entry| {
                    entry["threadId"]
                        .as_str()
                        .or_else(|| entry["id"].as_str())
                        .is_none_or(|id| !withheld.contains(id))
                });
                removed_running = (before - running.len()) as u64;
            }
            if let Some(prs) = details["prs"].as_array_mut() {
                prs.retain(|pr| {
                    pr["threadId"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
                        && pr["owner"]["id"]
                            .as_str()
                            .is_none_or(|id| !withheld.contains(id))
                        && pr["via"].as_str().is_none_or(|id| !withheld.contains(id))
                });
            }
            if !withheld_pr_keys.is_empty() {
                if let Some(merged_today) = details["mergedToday"].as_array_mut() {
                    merged_today.retain(|entry| {
                        entry.as_str().is_none_or(|url| {
                            !crate::pr_mentions::pr_url_is_withheld_in_keys(url, &withheld_pr_keys)
                        })
                    });
                }
                if let Some(settled) = details["settled"].as_array_mut() {
                    settled.retain(|entry| {
                        entry[0].as_str().is_none_or(|url| {
                            !crate::pr_mentions::pr_url_is_withheld_in_keys(url, &withheld_pr_keys)
                        })
                    });
                }
            }
            if let Some(prs) = details["prs"].as_array() {
                let count = |key: &str| prs.iter().filter(|pr| pr[key] == true).count();
                next_prs_summary = Some(json!({
                    "open": prs.len(),
                    "green": count("green"),
                    "awaitingApproval": count("awaitingApproval"),
                    "rateLimited": count("rateLimited"),
                }));
            }
            if let Some(warps_arr) = details["warps"].as_array_mut() {
                warps_arr.retain(|w| w.as_str().is_none_or(|id| active_warps.contains(id)));
            }
            if let Some(merged_today) = details["mergedToday"].as_array() {
                next_merged_today = Some(merged_today.len());
            }
        }
        if removed_waiting > 0
            && let Some(count) = stats["threads"]["waiting"].as_u64()
        {
            stats["threads"]["waiting"] = json!(count.saturating_sub(removed_waiting));
        }
        if removed_running > 0
            && let Some(count) = stats["threads"]["running"].as_u64()
        {
            stats["threads"]["running"] = json!(count.saturating_sub(removed_running));
        }
        if withheld_idle > 0
            && let Some(count) = stats["threads"]["idle"].as_u64()
        {
            stats["threads"]["idle"] = json!(count.saturating_sub(withheld_idle));
        }
        if withheld_failed > 0
            && let Some(count) = stats["threads"]["failed"].as_u64()
        {
            stats["threads"]["failed"] = json!(count.saturating_sub(withheld_failed));
        }
        if withheld_questions > 0
            && let Some(count) = stats["questionsPending"].as_u64()
        {
            stats["questionsPending"] = json!(count.saturating_sub(withheld_questions));
        }
        if withheld_spawned > 0
            && let Some(count) = stats["workersSpawnedToday"].as_u64()
        {
            stats["workersSpawnedToday"] = json!(count.saturating_sub(withheld_spawned));
        }
        if stats.get("warpsActive").is_some() {
            stats["warpsActive"] = json!(active_warps.len());
        }
        if let Some(summary) = next_prs_summary {
            stats["prs"] = summary;
        }
        if let Some(merged) = next_merged_today {
            stats["prsMergedToday"] = json!(merged);
        }
    }
    Ok(())
}

#[cfg(test)]
type PreReadHook = Box<dyn FnOnce() -> futures_util::future::BoxFuture<'static, ()> + Send>;

#[cfg(test)]
type PreReadHookKey = (String, Option<String>);

#[cfg(test)]
static TEST_PRE_READ_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<PreReadHookKey, PreReadHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_pre_read_hook(
    host: &str,
    thread_id: Option<&str>,
    hook: PreReadHook,
) -> crate::test_hooks::ScopedHookGuard<PreReadHookKey, PreReadHook> {
    TEST_PRE_READ_HOOKS.set((host.to_owned(), thread_id.map(str::to_owned)), hook)
}

#[cfg(test)]
async fn run_test_pre_read_hook(host: &str, thread_id: Option<&str>) {
    TEST_PRE_READ_HOOKS
        .run_async_with(|| (host.to_owned(), thread_id.map(str::to_owned)))
        .await;
}

#[cfg(test)]
type MidTxHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static TEST_MID_TX_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<(String, String), MidTxHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_mid_tx_hook(
    host: &str,
    thread_id: &str,
    hook: MidTxHook,
) -> crate::test_hooks::ScopedHookGuard<(String, String), MidTxHook> {
    TEST_MID_TX_HOOKS.set((host.to_owned(), thread_id.to_owned()), hook)
}

#[cfg(test)]
fn run_test_mid_tx_hook(host: &str, thread_id: &str) {
    TEST_MID_TX_HOOKS.run_with(|| (host.to_owned(), thread_id.to_owned()));
}

async fn pull_for_session(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    call: &str,
    mut args: Value,
) -> Result<Value> {
    if !matches!(actor, Actor::Peer(_)) {
        return crate::peer_rows::answer(core, call, args).await;
    }
    let flag_seq_before = crate::store::current_flag_enable_seq();
    let requested_turns_tid = (call == "turns")
        .then(|| args["threadId"].as_str().map(str::to_owned))
        .flatten();
    let (withheld_before, owned_turn_filter) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let (withheld, _) = peer_withheld_threads(&reader, actor, policy)?;
        if call == "turns"
            && let Some(ref thread_id) = requested_turns_tid
        {
            let Some(thread) = reader.find_thread(thread_id)? else {
                bail!("Peer turns reads are only served by the owning host for {thread_id}");
            };
            ensure!(
                reader.owns(&thread),
                "Peer turns reads are only served by the owning host for {thread_id}"
            );
            if withheld.contains(thread_id) {
                bail!("Peer does not support all flags on thread {thread_id}");
            }
        }
        let owned_filter: Option<std::collections::HashSet<String>> =
            (call == "turns" && args["threadIds"].is_array()).then(|| {
                reader
                    .threads()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|t| reader.owns(t) && !withheld.contains(&t.id))
                    .map(|t| t.id)
                    .collect()
            });
        (withheld, owned_filter)
    };
    if let Some(ref allowed_owned) = owned_turn_filter
        && let Some(thread_ids) = args["threadIds"].as_array_mut()
    {
        thread_ids.retain(|id| id.as_str().is_some_and(|tid| allowed_owned.contains(tid)));
    }
    if !withheld_before.is_empty()
        && call == "sync"
        && let Some(want) = args["want"].as_array_mut()
    {
        want.retain(|id| id.as_str().is_none_or(|id| !withheld_before.contains(id)));
    }
    #[cfg(test)]
    run_test_pre_read_hook(&core.state.host, None).await;
    // Serve only this host's own `directory`, `sync`, and `turns` rows to peers;
    // never relay or serve cached `peer_turns` for a third-party host.
    let mut reply =
        crate::sync::answer_for_peer(core, call, args.clone(), Some(withheld_before.clone()))
            .await?;
    let (mut withheld, _) = {
        let reader = core.state.reader.lock();
        peer_withheld_threads(&reader, actor, policy)?
    };
    withheld.extend(withheld_before.iter().cloned());
    withheld.extend(crate::store::threads_flagged_since(
        &core.state.host,
        flag_seq_before,
        |flags| policy.require_thread_flags(actor, flags).is_err(),
    ));
    // If a thread became newly withheld while `sync::replica` ran with digest
    // elision, re-run without digests so the peer gets a full redactable set
    // and never retains a newly-withheld need or repo URL. Refresh `withheld`
    // again after the retry so any thread flagged during the second read is
    // also redacted before returning.
    if withheld.len() > withheld_before.len()
        && call == "sync"
        && (reply["needsDelta"] == true || reply["reposUnchanged"] == true)
    {
        if let Some(obj) = args.as_object_mut() {
            obj.remove("needDigests");
            obj.remove("reposDigest");
        }
        #[cfg(test)]
        run_test_pre_read_hook(&core.state.host, Some("digest_retry")).await;
        reply = crate::sync::answer_for_peer(core, call, args, Some(withheld.clone())).await?;
        let (retry_withheld, _) = {
            let reader = core.state.reader.lock();
            peer_withheld_threads(&reader, actor, policy)?
        };
        withheld.extend(retry_withheld);
        withheld.extend(crate::store::threads_flagged_since(
            &core.state.host,
            flag_seq_before,
            |flags| policy.require_thread_flags(actor, flags).is_err(),
        ));
    }
    if let Some(ref thread_id) = requested_turns_tid
        && withheld.contains(thread_id)
    {
        bail!("Peer does not support all flags on thread {thread_id}");
    }
    if let Some(rest) = reply["rest"].as_array_mut()
        && !withheld.is_empty()
    {
        rest.retain(|id| id.as_str().is_none_or(|id| !withheld.contains(id)));
    }
    if let Some(entries) = reply["entries"].as_array_mut() {
        let entry_thread_id = |entry: &Value| -> Option<String> {
            if let Some(thread) = entry["thread"].as_str() {
                return Some(thread.to_owned());
            }
            if entry["tbl"].as_str() == Some(crate::projector::TABLE) {
                return entry["key"].as_str().map(str::to_owned);
            }
            entry["key"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|parsed| parsed[0].as_str().map(str::to_owned))
        };
        let entry_row_unsupported = |entry: &Value| -> bool {
            let Some(flags_arr) = entry["row"]["body"]["flags"]
                .as_array()
                .or_else(|| entry["row"]["flags"].as_array())
            else {
                return false;
            };
            let flags: std::collections::BTreeSet<String> = flags_arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            !flags.is_empty() && policy.require_thread_flags(actor, &flags).is_err()
        };
        if matches!(actor, Actor::Peer(_)) && !policy.peer_supports_warp_orders {
            entries.retain(|entry| {
                !(entry["tbl"].as_str() == Some("warp")
                    && entry["row"]["standingOrders"]
                        .as_str()
                        .is_some_and(|orders| !orders.trim().is_empty()))
            });
        }
        let should_withhold = |entry: &Value| -> bool {
            entry_row_unsupported(entry)
                || (!withheld.is_empty()
                    && entry_thread_id(entry).is_some_and(|id| withheld.contains(&id)))
        };
        if call == "sync" {
            for entry in entries.iter_mut() {
                if should_withhold(entry) {
                    entry["row"] = Value::Null;
                }
            }
        } else {
            entries.retain(|entry| !should_withhold(entry));
        }
    }
    Ok(reply)
}

/// Non-admin UI and model preference keys a remote `SHARED_CLIENT` window may
/// update via `Action::SetConfig`. Every other config key (including
/// `sharedDaemon`, `phones`, `connections`, `hostAccess`, `providers`,
/// `signIns`, `worktreeCleanup`,
/// `worktrees`, `webSearch`, `webSearchMode`, `telemetry`, `defaultWorkspace`,
/// `archiveDirectory`, `policy`, `updates`, `updateChannel`, `harness`,
/// `keepAwake`, `memory`, `memoryAgent`, `daily`, `search`) is refused.
const SHARED_CLIENT_CONFIG_KEYS: &[&str] = &[
    "keys",
    "keybindings",
    "defaultModel",
    "defaultEffort",
    "models",
    "review",
    "reviewEffort",
    "nextMessage",
    "notifications",
    "layout",
    "editor",
    "chat",
    "chatDirection",
    "chatTables",
    "titleBar",
    "sidebar",
    "sidebarTabs",
    "backgroundReplies",
    "webLinks",
    "prLinks",
    "statusBar",
    "composer",
    "sendAfterTurn",
    "warpStyling",
    "nudge",
    "pigeonPost",
];

fn is_extension_workflow(operation: &str) -> bool {
    crate::workflow::builtin_replay(operation).is_none()
        && crate::modules::has_workflow_tool(operation)
}

/// Whether a control-socket call line should be aborted when the client closes
/// its connection before reading the reply. True for `host_run` and opted-in
/// extension workflow tools (which may wait on local user approvals), and false
/// for ordinary mutations so fire-and-forget writes before EOF still complete.
pub fn cancel_on_disconnect(line: &str) -> bool {
    let Ok(call) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    match call["request"].as_str() {
        Some("host_run") => true,
        Some("workflow") => call["operation"]
            .as_str()
            .is_some_and(is_extension_workflow),
        _ => false,
    }
}

/// Refuses host-administration and peer-only RPCs on remote shared-daemon
/// client connections (one-way personal daemons dialing a shared daemon or
/// isolated `SHARED_CLIENT` windows).
fn enforce_shared_client_policy(request: &Request, shared_client: bool) -> Result<()> {
    if !shared_client {
        return Ok(());
    }
    match request {
        Request::HostRun { .. } | Request::HostRunStop { .. } => {
            bail!(
                "{} is a shared daemon; run commands on it directly with `ssh` instead of `river-pilot exec`",
                crate::remote_control::computer_name()
            );
        }
        Request::LinkedSignIn { .. }
        | Request::PeerEvent { .. }
        | Request::Warp { .. }
        | Request::PeerAnswer { .. }
        | Request::PhonePairOffer { .. }
        | Request::ImportThread { .. }
        | Request::HandoffOffer { .. }
        | Request::UsageEvents { .. }
        | Request::ScriptEvent { .. } => {
            bail!(
                "{} is not available on a shared-daemon client connection",
                request.name()
            );
        }
        Request::Act {
            action: Action::SetUsage { .. },
        } => {
            bail!("A shared-daemon client may not change usage analytics settings");
        }
        Request::Act {
            action: Action::SetConfig { patch },
        } => {
            let Some(object) = patch.as_object() else {
                bail!("A shared-daemon client config patch must be a JSON object");
            };
            for key in object.keys() {
                if !SHARED_CLIENT_CONFIG_KEYS.contains(&key.as_str()) {
                    bail!(
                        "A shared-daemon client may not change host administration setting {key:?}"
                    );
                }
            }
        }
        Request::Workflow { operation, .. } if is_extension_workflow(operation) => {
            bail!("{operation} is not available on a shared-daemon client connection");
        }
        Request::Workflow {
            operation,
            input: Some(input),
            ..
        } if (operation == "details" && input["agentRead"] == true)
            || (matches!(operation.as_str(), "state" | "activity") && input["local"] == true) =>
        {
            bail!("{operation} peer read is not available on a shared-daemon client connection");
        }
        Request::Backend { method, .. } => {
            declared_backend(method)?;
            let refused = matches!(
                method.as_str(),
                "full_reset"
                    | "delete_local_history"
                    | "delete_local_history_status"
                    | "delete_local_history_retry"
                    | "add_host"
                    | "remove_host"
                    | "reconnect_host"
                    | "set_default_host"
                    | "host_check"
                    | "host_install"
                    | "host_install_cancel"
                    | "ssh_hosts"
                    | "phones"
                    | "open_external"
                    | "open_image"
                    | "open_project"
                    | "list_dir"
                    | "worktree_cleanup_run"
                    | "github_cli_status"
                    | "check_provider"
                    | "web_search_set_key"
                    | "web_search_remove_key"
                    | "provider_sharing_set"
                    | "provider_referral"
                    | "provider_referral_claim"
                    | "chatgpt_resets"
                    | "chatgpt_use_reset"
                    | "provider_billing"
                    | "refresh_provider_billing"
                    | "provider_billing_checkout_subscription"
                    | "provider_billing_change_subscription"
                    | "provider_billing_checkout_topup"
                    | "provider_billing_portal"
                    | "provider_billing_set_spend_limit"
                    | "provider_billing_auto_reload_setup"
                    | "provider_billing_set_auto_reload"
                    | "provider_billing_request_refund"
                    | "provider_wallets"
                    | "refresh_provider_wallets"
                    | "top_up_provider_wallet_saved_card"
                    | "poll_provider_wallet_saved_card"
                    | "create_provider_wallet_checkout"
                    | "overflow_thread_to_wallet"
                    | "ensure_wallet_preset"
                    | "ensure_sign_in"
            ) || crate::iroh_hosts::METHODS.contains(&method.as_str())
                || crate::team_sharing::rpcs::is_rpc_method(method.as_str())
                || method.starts_with("phone_")
                || method.starts_with("linked_sign_in");
            if refused {
                bail!("A shared-daemon client may not call host administration method {method}");
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn handle_in(
    core: &Core,
    actor: Actor,
    request: Request,
    watches: Option<&Watches>,
) -> Result<Value> {
    Box::pin(handle_in_with_policy(
        core,
        actor,
        request,
        watches,
        CallPolicy::default(),
    ))
    .await
}

/// Not `async`: calls nest across linked computers, and a frame that only
/// passed the call on would be on the stack at every level.
pub fn handle_in_with_policy<'a>(
    core: &'a Core,
    actor: Actor,
    request: Request,
    watches: Option<&'a Watches>,
    policy: CallPolicy,
) -> impl Future<Output = Result<Value>> + Send + 'a {
    Box::pin(handle_in_with_session_policy(
        core, actor, request, watches, policy, false,
    ))
}

/// Answers one call. Every reply to a linked computer leaves through here,
/// so what it may not know is cut here (`waiting::for_peer`).
pub(crate) async fn handle_in_with_session_policy(
    core: &Core,
    actor: Actor,
    request: Request,
    watches: Option<&Watches>,
    policy: CallPolicy,
    shared_client: bool,
) -> Result<Value> {
    handle_in_with_peer_no_trace(core, actor, request, watches, policy, shared_client, false).await
}

pub(crate) async fn handle_in_with_peer_no_trace(
    core: &Core,
    actor: Actor,
    request: Request,
    watches: Option<&Watches>,
    policy: CallPolicy,
    shared_client: bool,
    peer_supports_no_trace: bool,
) -> Result<Value> {
    let peer = matches!(actor, Actor::Peer(_)).then(|| (actor.clone(), policy.clone()));
    anyhow::ensure!(
        peer.is_none() || !request.sets_waiting(),
        "set_waiting is not for a linked computer: only a thread says what it waits for"
    );
    let to_a_tool = request.asked_by_a_tool();
    let mut reply = answer_in_session(
        core,
        actor,
        request,
        watches,
        policy,
        shared_client,
        peer_supports_no_trace,
    )
    .await?;
    if let Some((actor, policy)) = peer {
        if to_a_tool {
            crate::waiting::leave_out(&mut reply);
        }
        let may_see = |flags: &_| policy.allows_thread_flags(&actor, flags);
        crate::waiting::for_peer(&core.state.host, may_see, &mut reply);
    }
    Ok(reply)
}

#[cfg(test)]
thread_local! {
    /// What every call on this thread is answered instead of being run.
    pub(crate) static ANSWER: std::cell::RefCell<Option<Value>> =
        const { std::cell::RefCell::new(None) };
}

/// `run_in_session`, boxed in a frame of its own: calls nest across linked
/// computers, and a frame that is being polled must not hold a copy of this
/// large future, or a deep chain of them overflows the stack.
#[inline(never)]
fn answer_in_session<'a>(
    core: &'a Core,
    actor: Actor,
    request: Request,
    watches: Option<&'a Watches>,
    policy: CallPolicy,
    shared_client: bool,
    peer_supports_no_trace: bool,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>> {
    Box::pin(run_in_session(
        core,
        actor,
        request,
        watches,
        policy,
        shared_client,
        peer_supports_no_trace,
    ))
}

async fn run_in_session(
    core: &Core,
    actor: Actor,
    request: Request,
    watches: Option<&Watches>,
    policy: CallPolicy,
    shared_client: bool,
    peer_supports_no_trace: bool,
) -> Result<Value> {
    #[cfg(test)]
    if let Some(answer) = ANSWER.with(|answer| answer.borrow().clone()) {
        return Ok(answer);
    }
    let (command, request) = match request {
        Request::Command { command, run } => {
            let Request::Act { action } = run.as_ref() else {
                anyhow::bail!("a command names an action, not {}", run.name());
            };
            anyhow::ensure!(
                crate::action::commandable(action),
                "a command names an action a phone may send, or a rename or placement; {} is not one",
                action.name()
            );
            anyhow::ensure!(
                action.thread_id().is_some(),
                "a command names an action on one thread; {} is not one",
                action.name()
            );
            command.fresh()?;
            (Some(command), *run)
        }
        // Bare actions can retry on a different link after a lost reply. The
        // inverse is gone after Undo, so use the owner's receipt for both
        // directions. Never renew the gesture time on arrival: a repeat must
        // stop being eligible before its receipt can be pruned.
        Request::Act {
            action:
                Action::PlaceWithUndo { ref token, at, .. }
                | Action::UndoPlacement { ref token, at, .. },
        } => {
            let command = crate::receipts::Command {
                id: format!("{}:{token}", request.label()),
                at: at.context("a reversible placement requires a command or its original time")?,
            };
            command.fresh()?;
            (Some(command), request)
        }
        request => (None, request),
    };
    enforce_shared_client_policy(&request, shared_client)?;
    // A thread this computer's window creates or imports is the user's, on
    // whichever host makes it, so it is marked before a linked host's is
    // routed.
    let request = match request {
        Request::Workflow {
            thread_id,
            operation,
            input,
        } if matches!(operation.as_str(), "create" | "import") && actor == Actor::User => {
            let mut input = input.unwrap_or_else(|| json!({}));
            input["humanCreated"] = json!(true);
            Request::Workflow {
                thread_id,
                operation,
                input: Some(input),
            }
        }
        request => request,
    };
    if let Some(cwd) = request.cwd() {
        crate::legacy::reject_remote_cwd(cwd)?;
    }
    // A cancel is answered here, whatever host its hash went to: it cancels
    // the hash this daemon is reading, or forwarded, for this client; a
    // forwarded one's guard (`ForwardedHash`) then cancels it on its host,
    // behind the hash on the same connection.
    if let Request::CancelPathHash { call, .. } = &request {
        let client = watches.map(|watches| watches.id);
        return Ok(json!({"canceled": files::cancel_path_hash(client, call)}));
    }
    if let Request::UnwatchDocument { token } = &request
        && let Some(host) = watches.and_then(|watches| watches.state.lock().remote.remove(token))
    {
        return Box::pin(crate::peers::forward(core, &host, request)).await;
    }
    if matches!(
        request,
        Request::SuggestNextMessage { .. }
            | Request::NextMessageDebug { .. }
            | Request::SetNextMessagePrefetch { .. }
    ) && !matches!(actor, Actor::User | Actor::Peer(_))
    {
        return Ok(Value::Null);
    }
    // The Debug inspector's data, in a development daemon only: a release
    // daemon answers it as a call it does not know, before anything reads
    // or routes it, whoever asks (`next_message::debug_served`).
    if matches!(request, Request::NextMessageDebug { .. }) && !crate::next_message::debug_served() {
        bail!("Unknown request: {}", request.name());
    }
    if let Some((host, mut request)) = routed_to(core, request.clone())? {
        if let Request::Workflow {
            operation,
            input: Some(input),
            ..
        } = &request
            && matches!(operation.as_str(), "create" | "import")
            && let Some(warp_ref) = input["warp"].as_str().filter(|w| !w.is_empty())
            && crate::warp_budgets::has_active_budgets(core)
        {
            let store = core.state.store.lock();
            if store
                .resolve_warp(warp_ref)
                .ok()
                .is_some_and(|w| store.warp_budget(&w.id).ok().flatten().is_some())
            {
                bail!(
                    "Token budgets apply to one computer at a time. This warp has a token budget on this computer, so threads cannot be created on another computer in it."
                );
            }
        }
        forwardable(&request)?;
        if let Request::Act { action } = &mut request {
            crate::action::steer_from_phone(&actor, action);
        }
        // Prevent transitive peer-to-third-host forwarding and stop non-user
        // actors (or shared-daemon clients) from bypassing backend/document
        // authorization by targeting a linked peer. Phones (`RemoteControl`)
        // may forward only permitted thread actions and `answer_question`,
        // and never to a shared host.
        let may_forward = !shared_client
            && !(matches!(actor, Actor::RemoteControl)
                && crate::peers::is_shared_host(core, &host))
            && match (&actor, &request) {
                (Actor::User, _) | (Actor::RemoteControl, Request::Act { .. }) => true,
                (Actor::RemoteControl, Request::Workflow { operation, .. })
                    if operation == "answer_question" =>
                {
                    true
                }
                _ => false,
            };
        if !may_forward {
            bail!(
                "{} may not forward {} to another linked host ({host})",
                actor.describe(),
                request.name()
            );
        }
        if let Request::Act {
            action:
                Action::AssignWarp {
                    warp: Some(target_warp),
                    ..
                }
                | Action::MoveThread {
                    warp: Some(target_warp),
                    ..
                },
        } = &request
        {
            let (has_orders, has_budget) = {
                let store = core.state.store.lock();
                let resolved = store.resolve_warp(target_warp).ok();
                let orders = resolved
                    .as_ref()
                    .is_some_and(|w| !w.standing_orders_str().is_empty());
                let budget = resolved
                    .as_ref()
                    .is_some_and(|w| store.warp_budget(&w.id).ok().flatten().is_some());
                (orders, budget)
            };
            anyhow::ensure!(
                !has_budget,
                "{} Threads from another computer cannot join a warp with a local token budget.",
                crate::warp_budgets::ERR_ONE_COMPUTER
            );
            if has_orders {
                crate::warps::require_warp_orders_support(core, [host.as_str()])?;
            }
        }
        if let Request::Act { action } = &request
            && !crate::action::permitted(&actor, action)
        {
            bail!(
                "{} may not {} a thread on {host}",
                actor.describe(),
                action.name()
            );
        }
        if let (Request::WatchDocument { token, .. }, Some(watches)) = (&request, watches) {
            {
                let mut state = watches.state.lock();
                if state.closed {
                    bail!("Session closed");
                }
                if state.canceled.remove(token) {
                    bail!("Watch canceled");
                }
            }
            let token = token.clone();
            debug!(request = request.name(), %host, "forwarding to the thread's host");
            if let Some(command) = command {
                anyhow::bail!(
                    "command {}: {} names a thread on {host}; a command runs on the host that owns its thread",
                    command.id,
                    request.label()
                );
            }
            struct PendingRemoteWatch {
                core: Core,
                host: String,
                token: String,
                settled: bool,
            }
            impl Drop for PendingRemoteWatch {
                fn drop(&mut self) {
                    if self.settled {
                        return;
                    }
                    // The caller canceled or disconnected before forwarding
                    // finished; release the remote watch directly regardless
                    // of whether `watches.release()` or `close()` already ran.
                    let core = self.core.clone();
                    let host = self.host.clone();
                    let token = self.token.clone();
                    core.runtime().clone().spawn(async move {
                        if let Err(error) =
                            crate::peers::forward(&core, &host, Request::UnwatchDocument { token })
                                .await
                        {
                            debug!(
                                %host,
                                error = %format!("{error:#}"),
                                "releasing an aborted forwarded watch"
                            );
                        }
                    });
                }
            }
            let mut pending = PendingRemoteWatch {
                core: core.clone(),
                host: host.clone(),
                token: token.clone(),
                settled: false,
            };
            let result = crate::peers::forward(core, &host, request).await;
            pending.settled = true;
            let (closed, canceled) = {
                let mut state = watches.state.lock();
                let canceled = state.canceled.remove(&token);
                if state.closed || canceled {
                    (state.closed, canceled)
                } else {
                    state.remote.insert(token.clone(), host.clone());
                    (false, false)
                }
            };
            if closed || canceled {
                let _ =
                    crate::peers::forward(core, &host, Request::UnwatchDocument { token }).await;
                if result.is_ok() {
                    bail!(if closed {
                        "Session closed"
                    } else {
                        "Watch canceled"
                    });
                }
            }
            return result;
        }
        debug!(request = request.name(), %host, "forwarding to the thread's host");
        if let Some(command) = command {
            // Only a desktop may route these commands through its hub. The
            // owner records the receipt; a linked daemon cannot forward it
            // again. A phone addresses its owner through `answer_for_host`.
            if actor == Actor::User && request.requires() == Some(crate::link::PLACEMENT_UNDO) {
                return Box::pin(crate::peers::forward(
                    core,
                    &host,
                    request.once(Some(command)),
                ))
                .await;
            }
            anyhow::bail!(
                "command {}: {} names a thread on {host}; a command runs on the host that owns its thread",
                command.id,
                request.label()
            );
        }
        // A hash the peer may still be reading when its forwarded call
        // fails (a dropped link) or its caller goes away (this future is
        // dropped) is canceled there, so it does not read on for a caller
        // that has given up on it.
        let Request::PathHash {
            call: Some(call), ..
        } = &request
        else {
            return Box::pin(crate::peers::forward(core, &host, request)).await;
        };
        // A forwarded hash is canceled here as one read here is
        // (`files::cancel_path_hash`): its wait ends, and its guard cancels it
        // on its host.
        let registered = files::start_hash(watches.map(|watches| watches.id), Some(call.clone()));
        let forwarded = ForwardedHash {
            core: core.clone(),
            host: host.clone(),
            call: Some(call.clone()),
        };
        let answer = tokio::select! {
            answer = Box::pin(crate::peers::forward(core, &host, request)) => answer,
            () = registered.stopped() => return Ok(json!({"hash": null})),
        };
        if answer.is_ok() {
            forwarded.disarm();
        }
        return answer;
    }
    if let Some(command) = command {
        // A receipt answers whoever names its command, so the actor is
        // held to what it may do before one is read.
        if let Request::Act { action } = &request {
            crate::action::authorize(&actor, action)?;
        }
        let flag_seq_before = crate::store::current_flag_enable_seq();
        let (thread, tracked_ids) = match &request {
            Request::Act { action } => (
                action.thread_id().map(str::to_owned),
                precheck_peer_act(core, &actor, &policy, action)?,
            ),
            _ => (None, Vec::new()),
        };
        let named = crate::receipts::Named::of(&request)?;
        // A reversible move commits its receipt in the same transaction
        // as the edit. Policy and ownership are checked above, before the
        // receipt is taken, and the reply is filtered below for peers.
        let run = async {
            match request {
                Request::Act {
                    action: action @ (Action::PlaceWithUndo { .. } | Action::UndoPlacement { .. }),
                } => {
                    Box::pin(crate::action::dispatch_with_receipt(
                        core,
                        actor.clone(),
                        action,
                        Some(&command.id),
                    ))
                    .await
                }
                request => {
                    Box::pin(handle_in_with_session_policy(
                        core,
                        actor.clone(),
                        request,
                        watches,
                        policy.clone(),
                        shared_client,
                    ))
                    .await
                }
            }
        };
        let mut answer = crate::receipts::run(core, &actor, &command.id, named, run).await?;
        if matches!(actor, Actor::Peer(_)) {
            sanitize_peer_thread_reply(
                core,
                &actor,
                &policy,
                flag_seq_before,
                &tracked_ids,
                answer[crate::receipts::REPEATED] != true,
                &mut answer,
            )?;
        }
        // A repeat carries no row, so it names the thread's revision now,
        // which includes what the command wrote.
        return match thread {
            Some(id) if answer[crate::receipts::REPEATED] == true => {
                require_peer_thread_allowed(core, &actor, &policy, &id)?;
                let rev = core
                    .state
                    .store
                    .lock()
                    .find_thread(&id)?
                    .map_or(0, |row| row.rev);
                Ok(json!({crate::receipts::REPEATED: true, "id": id, "rev": rev}))
            }
            _ => Ok(answer),
        };
    }
    match request {
        Request::Snapshot => snapshot(core, &actor, &policy).await,
        Request::SuggestNextMessage {
            thread_id,
            reply_seq,
        } => {
            require_peer_thread_allowed(core, &actor, &policy, &thread_id)?;
            Ok(json!(
                Box::pin(crate::next_message::suggest(core, &thread_id, reply_seq)).await
            ))
        }
        Request::NextMessageDebug { thread_id, refresh } => {
            if let Some(thread_id) = thread_id.as_deref() {
                require_peer_thread_allowed(core, &actor, &policy, thread_id)?;
            }
            Ok(Box::pin(crate::next_message::debug_info(
                core,
                thread_id.as_deref(),
                refresh,
            ))
            .await)
        }
        Request::SetNextMessagePrefetch { enabled, seq } => {
            match &actor {
                Actor::User => crate::next_message::broadcast_prefetch(core, enabled).await,
                Actor::Peer(peer_host) => {
                    core.state
                        .previews
                        .set_peer_prefetch(peer_host, enabled, seq);
                }
                _ => {}
            }
            Ok(json!({ "enabled": enabled }))
        }
        Request::SnapshotSince {
            generation,
            after,
            refresh,
            need_digests,
            repos_digest,
        } => {
            snapshot_since(
                core,
                &actor,
                &policy,
                generation,
                after,
                refresh,
                need_digests,
                repos_digest,
            )
            .await
        }
        Request::Pull { call, args, .. } => {
            pull_for_session(core, &actor, &policy, &call, args).await
        }
        Request::Rows => {
            if matches!(actor, Actor::Peer(_)) {
                bail!("rows is only for local app clients");
            }
            crate::link::tail::rows(core).await
        }
        Request::Views => {
            if matches!(actor, Actor::Peer(_)) {
                bail!("views is only for local app clients");
            }
            crate::link::tail::views_for(core, !shared_client).await
        }
        Request::TranscriptPage {
            thread_id,
            before,
            allow_stale,
            lean,
        } => {
            require_peer_thread_allowed(core, &actor, &policy, &thread_id)?;
            transcript_page_for_session(core, &actor, &policy, thread_id, before, allow_stale, lean)
                .await
        }
        Request::TranscriptRange {
            thread_id,
            from,
            through,
            item,
            lean,
        } => {
            require_peer_thread_allowed(core, &actor, &policy, &thread_id)?;
            let core = core.clone();
            let actor = actor.clone();
            let policy = policy.clone();
            tokio::task::spawn_blocking(move || {
                let store = core.state.reader.lock();
                let _snapshot = store
                    .conn
                    .is_autocommit()
                    .then(|| store.conn.unchecked_transaction())
                    .transpose()?;
                let thread = store.thread(&thread_id)?;
                ensure!(
                    store.owns(&thread),
                    "transcript_range reads only threads this host owns; {thread_id} is {}'s",
                    thread.host
                );
                // In the snapshot the items are read in, as `transcript_page`
                // checks: a thread made private meanwhile is refused.
                if matches!(actor, Actor::Peer(_)) {
                    policy.require_thread_flags(&actor, &thread.flags)?;
                }
                match (from, item) {
                    (Some(from), None) => {
                        store.transcript_range_with_options(&thread_id, from, through, lean)
                    }
                    (None, Some(item)) => {
                        store.transcript_item_with_options(&thread_id, &item, lean)
                    }
                    _ => bail!("transcript_range names from or item, one of them"),
                }
            })
            .await
            .context("joining a transcript range read")?
        }
        Request::ItemsSince {
            thread_id,
            after_seq,
            refresh,
            gone_after,
            confirm,
            limit_bytes,
            changed,
        } => {
            let core = core.clone();
            let actor = actor.clone();
            let policy = policy.clone();
            tokio::task::spawn_blocking(move || {
                let emit_seq = core
                    .state
                    .emit_seq
                    .load(std::sync::atomic::Ordering::Acquire);
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let Some(thread) = reader.find_thread(&thread_id)? else {
                    return Ok(json!({
                        "threadId": thread_id,
                        "missing": true,
                        "items": [],
                        "emitSeq": emit_seq,
                    }));
                };
                if matches!(actor, Actor::Peer(_)) {
                    ensure!(
                        reader.owns(&thread),
                        "Peer item catch-up is only served by the owning host for {thread_id}"
                    );
                }
                policy.require_thread_flags(&actor, &thread.flags)?;
                #[cfg(test)]
                run_test_mid_tx_hook(&core.state.host, &thread_id);
                let mut answer = if let Some(limit) = limit_bytes {
                    reader.items_page(&thread_id, after_seq, limit.clamp(1, ITEMS_PAGE_MAX))?
                } else {
                    reader.items_since(
                        &thread_id,
                        after_seq,
                        &refresh,
                        gone_after.as_ref(),
                        &confirm,
                        changed,
                    )?
                };
                answer["emitSeq"] = json!(emit_seq);
                Ok(answer)
            })
            .await
            .context("Joining the items catch-up")?
        }
        Request::Act { action } => {
            if shared_client
                && let Action::Approve {
                    allow: true,
                    ref request,
                    ..
                } = action
                && core.state.agent.is_human_only_approval(request)
            {
                bail!("Only the local user can approve publishing a public link");
            }
            let flag_seq_before = crate::store::current_flag_enable_seq();
            let tracked_ids = precheck_peer_act(core, &actor, &policy, &action)?;
            let mut reply = Box::pin(dispatch(core, actor.clone(), action)).await?;
            if matches!(actor, Actor::Peer(_)) {
                sanitize_peer_thread_reply(
                    core,
                    &actor,
                    &policy,
                    flag_seq_before,
                    &tracked_ids,
                    true,
                    &mut reply,
                )?;
            }
            Ok(reply)
        }
        Request::Command { .. } => anyhow::bail!("a command names an action, not a command"),
        Request::Workflow {
            thread_id,
            operation,
            input,
        } => {
            if crate::workflow::builtin_replay(&operation).is_none()
                && let Some(plugin) = crate::modules::workflow_tool(&operation)
            {
                if actor != Actor::User || shared_client {
                    bail!(
                        "{} may not invoke extension workflow {operation}",
                        actor.describe()
                    );
                }
                let input = input.unwrap_or_else(|| json!({}));
                ensure!(
                    input.is_object(),
                    "The {operation} workflow input must be a JSON object"
                );
                crate::legacy::reject_remote_input(
                    &input,
                    &format!("The {operation} workflow request"),
                )?;
                if let Some(host_val) = input.get("host").filter(|v| !v.is_null()) {
                    let Some(host) = host_val.as_str() else {
                        bail!("The {operation} workflow input field `host` must be a string");
                    };
                    if !host.is_empty() && host != core.state.host {
                        bail!(
                            "Extension workflow {operation} runs only on the local daemon, not {host}"
                        );
                    }
                }
                if !thread_id.is_empty()
                    && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, &thread_id)
                {
                    bail!(
                        "Extension workflow {operation} runs only on local threads, not thread {thread_id} on {host}"
                    );
                }
                return crate::agent::with_external_workflow(plugin.execute_workflow(
                    crate::modules::ToolContext {
                        core,
                        thread_id: &thread_id,
                        input_id: None,
                    },
                    input,
                ))
                .await;
            }
            let mut input = input.unwrap_or_else(|| json!({}));
            let peer_agent_read = (operation == "details" && input["agentRead"] == true)
                || (matches!(operation.as_str(), "state" | "activity") && input["local"] == true);
            if peer_agent_read && (shared_client || !matches!(actor, Actor::Peer(_))) {
                bail!("peer agent reads require a trusted linked peer connection");
            }
            let peer_paged_pr_index = matches!(actor, Actor::Peer(_))
                && operation == "pr_index"
                && (input.get("maxBytes").is_some_and(|v| !v.is_null())
                    || input.get("cursor").is_some_and(|v| !v.is_null()));
            let peer_paged_since = peer_paged_pr_index
                .then(|| input["since"].as_str().map(str::to_owned))
                .flatten();
            if matches!(actor, Actor::Peer(_)) {
                if operation == "read_brief" {
                    bail!("Peers query local plans directly rather than relaying read_brief");
                }
                if let Some(obj) = input.as_object_mut() {
                    // `reply_delta` keeps process-wide bases and sends diffs under
                    // `changes`, which bypass `filter_value_by_withheld_threads`.
                    // Strip `since` from peer workflows so every peer reply is full
                    // and passes through withheld-thread filtering intact.
                    obj.remove("since");
                    if matches!(
                        operation.as_str(),
                        "details"
                            | "read_thread"
                            | "plan"
                            | "plans"
                            | "state"
                            | "activity"
                            | "set_brief_states"
                            | "set_answer_acks"
                    ) {
                        obj.insert("local".into(), json!(true));
                    }
                }
            }
            if matches!(operation.as_str(), "set_brief_states" | "set_answer_acks")
                && (shared_client || !matches!(actor, Actor::User))
                && let Some(obj) = input.as_object_mut()
            {
                obj.insert("local".into(), json!(true));
            }
            let flag_seq_before = crate::store::current_flag_enable_seq();
            if crate::artifact_shares::is_share_workflow_op(&operation) {
                crate::artifact_shares::authorize_workflow_session(
                    core,
                    &actor,
                    &operation,
                    shared_client,
                )?;
            }
            if operation == crate::tools::TEAM_SHARE && (actor != Actor::User || shared_client) {
                bail!("Only the local user may invoke team_share");
            }
            if !matches!(actor, Actor::Peer(_)) {
                return Box::pin(crate::workflow::execute_for_session(
                    core,
                    &thread_id,
                    &operation,
                    input,
                    false,
                    shared_client,
                ))
                .await;
            }
            let deletion_seq_before = core.state.reader.lock().max_flagged_deletion_seq()?;
            let watermark = PeerPrivacyWatermark {
                flag_seq: flag_seq_before,
                deletion_seq: deletion_seq_before,
            };
            let pre_error_snapshot = capture_peer_error_snapshot(core, &actor, &policy, watermark);
            let input_id = input["id"].as_str().map(str::to_owned);
            let input_thread = input["thread"].as_str().map(str::to_owned);
            let input_thread_id = input["threadId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let trimmed_thread_id = thread_id.trim();
            let input_url = input["url"].as_str().map(str::to_owned);
            let is_mutation = is_mutating_workflow_op(&operation, &input);
            let mut batch_threads: Vec<String> = Vec::new();
            let peer_result: Result<Value> = async {
                #[cfg(test)]
                if let Some(injector) = PEER_WORKFLOW_ERROR_INJECTORS
                    .lock()
                    .remove(&core.state.host)
                {
                    return Err(injector());
                }
                require_peer_thread_allowed(core, &actor, &policy, trimmed_thread_id)?;
                if let Some(ref tid) = input_thread {
                    require_peer_thread_allowed(core, &actor, &policy, tid)?;
                }
                if let Some(ref tid) = input_thread_id {
                    require_peer_thread_allowed(core, &actor, &policy, tid)?;
                }
                if matches!(
                    operation.as_str(),
                    "pr_preview"
                        | "pr_status"
                        | "watch_pr"
                        | "pr_check_log"
                        | "merge_pr"
                        | "attach_pr"
                        | "detach_pr"
                ) && let Some(ref url) = input_url
                {
                    let reader = core.state.reader.lock();
                    let (pre_withheld, _) = peer_withheld_threads(&reader, &actor, &policy)?;
                    if reader.pr_url_is_withheld(url, &pre_withheld)? {
                        bail!("Peer does not support all flags on this pull request");
                    }
                }
                if let Some(ref id_arg) = input_id {
                    if matches!(
                        operation.as_str(),
                        "plan" | "read_brief" | "set_brief_state"
                    ) {
                        let reader = core.state.reader.lock();
                        if let Ok(plan) = reader.plan(id_arg)
                            && let Some(owner_tid) = plan["threadId"].as_str()
                            && let Some(owner_thread) = reader.find_thread(owner_tid)?
                        {
                            policy.require_thread_flags(&actor, &owner_thread.flags)?;
                        }
                    } else if matches!(
                        operation.as_str(),
                        "share_revoke" | "share_update" | "share_refresh"
                    ) {
                        let reader = core.state.reader.lock();
                        if let Ok(Some(share)) =
                            crate::artifact_shares::get_share(&reader, id_arg.trim())
                            && let Some(owner_tid) =
                                share.thread_id.as_deref().filter(|s| !s.is_empty())
                        {
                            batch_threads.push(owner_tid.to_owned());
                            if let Some(owner_thread) = reader.find_thread(owner_tid)? {
                                policy.require_thread_flags(&actor, &owner_thread.flags)?;
                            }
                        }
                    } else {
                        require_peer_thread_allowed(core, &actor, &policy, id_arg)?;
                    }
                }
                if matches!(operation.as_str(), "share_preview" | "share_create")
                    && matches!(input["targetKind"].as_str(), Some("brief" | "plan"))
                    && let Some(tref) = input["targetRef"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    let reader = core.state.reader.lock();
                    if let Ok(plan) = reader.plan(tref)
                        && let Some(owner_tid) =
                            plan["threadId"].as_str().filter(|s| !s.is_empty())
                    {
                        batch_threads.push(owner_tid.to_owned());
                        if let Some(owner_thread) = reader.find_thread(owner_tid)? {
                            policy.require_thread_flags(&actor, &owner_thread.flags)?;
                        }
                    }
                }
                if operation == "set_brief_states"
                    && let Some(updates) = input["updates"].as_array()
                {
                    let reader = core.state.reader.lock();
                    for entry in updates {
                        if let Some(tid) = entry["threadId"].as_str().filter(|s| !s.is_empty()) {
                            if let Some(owner_thread) = reader.find_thread(tid)? {
                                policy.require_thread_flags(&actor, &owner_thread.flags)?;
                            }
                            batch_threads.push(tid.to_owned());
                        }
                        if let Some(brief_id) = entry["id"].as_str().filter(|s| !s.is_empty())
                            && let Ok(plan) = reader.plan(brief_id)
                            && let Some(owner_tid) = plan["threadId"].as_str()
                        {
                            if let Some(owner_thread) = reader.find_thread(owner_tid)? {
                                policy.require_thread_flags(&actor, &owner_thread.flags)?;
                            }
                            batch_threads.push(owner_tid.to_owned());
                        }
                    }
                }
                let allowlist_pre_withheld =
                    if PEER_NO_THREAD_DATA_OPS.contains(&operation.as_str()) {
                        let reader = core.state.reader.lock();
                        Some(peer_withheld_threads(&reader, &actor, &policy)?.0)
                    } else {
                        None
                    };
                // For mutating operations (including `merge_pr`), check the global privacy epoch
                // BEFORE committing side effects so a stale call fails cleanly before mutating.
                if is_mutation {
                    let reader = core.state.reader.lock();
                    if crate::store::privacy_epoch_moved_since(
                        &core.state.host,
                        watermark.deletion_seq,
                        &reader,
                        |flags| policy.require_thread_flags(&actor, flags).is_err(),
                    )? {
                        bail!("Peer thread privacy changed before executing {operation}; retry");
                    }
                }
                let mut peer_out = crate::workflow::PeerExecOut {
                    watermark_deletion_seq: watermark.deletion_seq,
                    ..Default::default()
                };
                let exec_res = {
                    #[cfg(test)]
                    let stub = PEER_WORKFLOW_EXECUTE_STUBS
                        .lock()
                        .remove(&core.state.host);
                    #[cfg(not(test))]
                    let stub: Option<fn(&mut crate::workflow::PeerExecOut) -> Result<Value>> = None;
                    if let Some(f) = stub {
                        f(&mut peer_out)
                    } else {
                        Box::pin(crate::workflow::execute_for_peer(
                            core,
                            &thread_id,
                            &operation,
                            input,
                            &actor,
                            &policy,
                            &mut peer_out,
                        ))
                        .await
                    }
                };
                let mut reply = match exec_res {
                    Ok(reply) => reply,
                    Err(_) if operation == "merge_pr" && peer_out.committed_mutation.is_some() => {
                        return Ok(peer_out.committed_mutation.unwrap_or(Value::Null));
                    }
                    Err(err) => return Err(err),
                };
                let snapshot_withheld = peer_out.snapshot_withheld.or(allowlist_pre_withheld);
                let resolved_pr_url = peer_out.resolved_pr_url;
                #[cfg(test)]
                if let Some(mutator) = PEER_WORKFLOW_REPLY_MUTATORS.lock().remove(&core.state.host)
                {
                    mutator(&mut reply);
                }
                #[cfg(test)]
                if let Some(hook) = PEER_WORKFLOW_POST_HOOKS.lock().remove(&core.state.host) {
                    hook();
                }
                let merge_outcome = (operation == "merge_pr").then(|| reply["outcome"].clone());
                let checked: Result<Value> = (|| -> Result<Value> {
                    if reply["delta"] == true {
                        bail!("Peer workflow replies do not support reply deltas");
                    }
                    if matches!(operation.as_str(), "details" | "plans" | "pr_index")
                        && let Some(obj) = reply.as_object_mut()
                    {
                        obj.remove("token");
                    }
                    let flags_unsupported = |val: &Value| -> bool {
                        let Some(arr) = val.as_array() else {
                            return false;
                        };
                        let flags: std::collections::BTreeSet<String> = arr
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect();
                        !flags.is_empty() && policy.require_thread_flags(&actor, &flags).is_err()
                    };
                    if flags_unsupported(&reply["thread"]["flags"])
                        || flags_unsupported(&reply["threadFlags"])
                        || flags_unsupported(&reply["flags"])
                    {
                        bail!("Peer does not support all flags on target thread");
                    }
                    let (mut withheld, epoch_changed) = {
                        let reader = core.state.reader.lock();
                        let (w, _) = peer_withheld_threads(&reader, &actor, &policy)?;
                        let changed = reader.flagged_deletions_since(
                            &core.state.host,
                            watermark.deletion_seq,
                            |flags| policy.require_thread_flags(&actor, flags).is_err(),
                        )?;
                        (w, changed)
                    };
                    // Global privacy epoch guard: for read operations, any unsupported-flag
                    // create/flag/unflag/delete/PR-ownership change fails closed with a retryable
                    // error. Committed mutations do NOT fail or strip their wire contract on
                    // unrelated churn; instead fold `epoch_changed` into `withheld` so target,
                    // PR ownership, central filter, root, and UUID backstop checks guard every
                    // returned field.
                    if !epoch_changed.is_empty() {
                        if !is_mutation || matches!(operation.as_str(), "merge_pr" | "attach_pr") {
                            bail!("Peer thread privacy changed while reading {operation}; retry");
                        }
                        withheld.extend(epoch_changed);
                    }
                    if let Some(ref snap) = snapshot_withheld {
                        if !is_mutation && !withheld.is_subset(snap) {
                            bail!("Peer thread privacy changed while reading {operation}; retry");
                        }
                        withheld.extend(snap.iter().cloned());
                    }
                    if !withheld.is_empty() && !PEER_NO_THREAD_DATA_OPS.contains(&operation.as_str())
                    {
                        if !trimmed_thread_id.is_empty() && withheld.contains(trimmed_thread_id) {
                            bail!("Peer does not support all flags on target thread");
                        }
                        if let Some(ref tid) = input_thread
                            && withheld.contains(tid)
                        {
                            bail!("Peer does not support all flags on target thread");
                        }
                        if let Some(ref tid) = input_thread_id
                            && withheld.contains(tid)
                        {
                            bail!("Peer does not support all flags on target thread");
                        }
                        if let Some(ref id_arg) = input_id {
                            if withheld.contains(id_arg) {
                                bail!("Peer does not support all flags on target thread");
                            }
                            if operation == "plan"
                                && let Ok(plan) = core.state.reader.lock().plan(id_arg)
                                && let Some(owner_tid) = plan["threadId"].as_str()
                                && withheld.contains(owner_tid)
                            {
                                bail!("Peer does not support all flags on target thread");
                            }
                        }
                        // Post-read PR URL ownership check across PR operations. Only fall back
                        // to `has_withheld_pr_context` when neither `input_url` nor
                        // `resolved_pr_url` is known, so a visible parent with an unrelated
                        // private `via` child can still query its own visible PR implicitly.
                        if matches!(
                            operation.as_str(),
                            "pr_preview"
                                | "pr_status"
                                | "watch_pr"
                                | "pr_check_log"
                                | "merge_pr"
                                | "attach_pr"
                                | "detach_pr"
                        ) {
                            let reader = core.state.reader.lock();
                            let mut pr_keys = reader.withheld_pr_url_keys(&withheld)?;
                            if let Ok(ref pre) = pre_error_snapshot {
                                pr_keys.extend(pre.pr_keys.iter().cloned());
                            }
                            let url_withheld = [
                                input_url.as_deref(),
                                resolved_pr_url.as_deref(),
                                reply["pr"]["url"].as_str(),
                                reply["url"].as_str(),
                            ]
                            .into_iter()
                            .flatten()
                            .any(|candidate_url| {
                                crate::pr_mentions::pr_url_is_withheld_in_keys(
                                    candidate_url,
                                    &pr_keys,
                                )
                            });
                            if url_withheld
                                || (input_url.is_none()
                                    && resolved_pr_url.is_none()
                                    && !thread_id.is_empty()
                                    && reader.has_withheld_pr_context(&thread_id, &withheld)?)
                            {
                                bail!("Peer does not support all flags on this pull request");
                            }
                        }
                        for tid in &batch_threads {
                            if withheld.contains(tid) {
                                bail!("Peer does not support all flags on target thread");
                            }
                        }
                        if let Some(updated) = reply.get("updated").and_then(Value::as_array) {
                            for entry in updated {
                                if let Some(tid) = entry["threadId"].as_str()
                                    && withheld.contains(tid)
                                {
                                    bail!("Peer does not support all flags on target thread");
                                }
                            }
                        }
                        // Central root check for every peer reply (no per-endpoint opt-in).
                        for candidate in [
                            reply["thread"]["id"].as_str(),
                            reply["threadId"].as_str(),
                            reply["thread"].as_str(),
                            reply["id"].as_str(),
                            reply["pr"]["threadId"].as_str(),
                            reply["pr"]["via"].as_str(),
                            reply["share"]["threadId"].as_str(),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            if withheld.contains(candidate) {
                                bail!("Peer does not support all flags on target thread");
                            }
                        }
                        // Central withheld-thread filter for every peer reply: strips private
                        // threads, PRs, journal entries, nested Needs-you PRs, and scrubs
                        // `parent`/`reportsTo`/`forkedFrom` on root and nested thread objects.
                        filter_value_by_withheld_threads(&mut reply, &withheld);
                        // Here too, before the backstop below refuses a reply
                        // that names a withheld thread.
                        crate::waiting::for_peer(
                            &core.state.host,
                            |flags| policy.allows_thread_flags(&actor, flags),
                            &mut reply,
                        );
                        // Defense-in-depth for `pr_index`: filter any PR row whose URL/ID is
                        // owned by a withheld thread, refuse if `nextCursor` points to a withheld
                        // PR URL, and ensure `filtered: true` is set so peers never treat a
                        // withheld index as complete for bare `#N` linking.
                        if operation == "pr_index" {
                            let reader = core.state.reader.lock();
                            let mut pr_keys = reader.withheld_pr_url_keys(&withheld)?;
                            if let Ok(ref pre) = pre_error_snapshot {
                                pr_keys.extend(pre.pr_keys.iter().cloned());
                            }
                            if !pr_keys.is_empty() {
                                if let Some(next_cursor) = reply["nextCursor"].as_str()
                                    && crate::pr_mentions::pr_url_is_withheld_in_keys(
                                        next_cursor,
                                        &pr_keys,
                                    )
                                {
                                    bail!("Peer does not support all flags on this pull request");
                                }
                                if let Some(prs) = reply.get_mut("prs").and_then(Value::as_array_mut)
                                {
                                    prs.retain(|entry| {
                                        entry["url"].as_str().is_none_or(|u| {
                                            !crate::pr_mentions::pr_url_is_withheld_in_keys(
                                                u, &pr_keys,
                                            )
                                        }) && entry["id"].as_str().is_none_or(|u| {
                                            !crate::pr_mentions::pr_url_is_withheld_in_keys(
                                                u, &pr_keys,
                                            )
                                        })
                                    });
                                }
                            }
                            if let Some(obj) = reply.as_object_mut() {
                                obj.insert("filtered".into(), Value::Bool(true));
                            }
                        }
                        // Fail-closed guard: any workflow reply carrying `referencePrs` that did
                        // not evaluate `has_withheld_pr_context` inside its own SQLite snapshot
                        // degrades to `Unknown` (`null`).
                        if snapshot_withheld.is_none()
                            && reply.get("referencePrs").is_some_and(Value::is_array)
                        {
                            reply["referencePrs"] = Value::Null;
                        }
                        if matches!(operation.as_str(), "state" | "status_activity")
                            || reply
                                .get("stats")
                                .and_then(|stats| stats.get("details"))
                                .is_some()
                        {
                            filter_status_activity_by_withheld_threads(core, &mut reply, &withheld)?;
                        }
                    }
                    // Catch-all fail-closed backstop: scan the final serialized peer reply for any
                    // withheld thread UUID string. Logs only the operation name (never content).
                    let encoded_reply = if !withheld.is_empty() || peer_paged_pr_index {
                        Some(serde_json::to_string(&reply)?)
                    } else {
                        None
                    };
                    if !withheld.is_empty()
                        && let Some(ref encoded) = encoded_reply
                        && withheld.iter().any(|tid| encoded.contains(tid.as_str()))
                    {
                        tracing::error!(
                            operation = %operation,
                            "withheld thread ID survived peer workflow privacy filter; refusing reply"
                        );
                        bail!("Peer workflow reply for {operation} contained withheld thread data");
                    }
                    // Final privacy epoch check right before returning `Ok(reply)`, after the last
                    // DB read and scan: for read operations, refuse on any epoch change; for
                    // completed mutations, refuse only if the mutation's own target thread or any
                    // returned UUID became withheld/deleted during filtering.
                    {
                        let reader = core.state.reader.lock();
                        let final_changed = reader.flagged_deletions_since(
                            &core.state.host,
                            watermark.deletion_seq,
                            |flags| policy.require_thread_flags(&actor, flags).is_err(),
                        )?;
                        if !final_changed.is_empty() {
                            if !is_mutation
                                || matches!(operation.as_str(), "merge_pr" | "attach_pr")
                            {
                                bail!(
                                    "Peer thread privacy changed while reading {operation}; retry"
                                );
                            }
                            if (!trimmed_thread_id.is_empty()
                                && final_changed.contains(trimmed_thread_id))
                                || input_thread
                                    .as_deref()
                                    .is_some_and(|tid| final_changed.contains(tid))
                                || input_thread_id
                                    .as_deref()
                                    .is_some_and(|tid| final_changed.contains(tid))
                                || input_id
                                    .as_deref()
                                    .is_some_and(|tid| final_changed.contains(tid))
                                || batch_threads.iter().any(|tid| final_changed.contains(tid))
                            {
                                bail!("Peer does not support all flags on target thread");
                            }
                            let encoded = serde_json::to_string(&reply)?;
                            if final_changed
                                .iter()
                                .any(|tid| encoded.contains(tid.as_str()))
                            {
                                bail!(
                                    "Peer workflow reply for {operation} contained withheld thread data"
                                );
                            }
                        }
                    }
                    // Stateless post-filter unchanged-page ETag for paged peer `pr_index`: runs
                    // strictly AFTER every privacy filter, UUID backstop, and final SQLite epoch
                    // check. Never shares cache state and never sends row diffs (`changes` is
                    // always empty `{}` on a match; any change returns the full filtered page).
                    if peer_paged_pr_index
                        && let Some(ref encoded) = encoded_reply
                    {
                        let etag = peer_paged_pr_index_etag(&actor, &policy, encoded);
                        if peer_paged_since.as_deref() == Some(etag.as_str()) {
                            return Ok(json!({
                                "delta": true,
                                "token": etag,
                                "changes": {},
                            }));
                        }
                        if let Some(obj) = reply.as_object_mut() {
                            obj.insert("token".into(), Value::String(etag));
                        }
                    }
                    Ok(reply)
                })();
                match checked {
                    Ok(val) => Ok(val),
                    // Once GitHub's merge call has returned, any later privacy check failure or
                    // DB error turns into `{"outcome": ...}` only; never fail a completed merge.
                    Err(_) if operation == "merge_pr" => {
                        Ok(json!({ "outcome": merge_outcome.unwrap_or(Value::Null) }))
                    }
                    Err(err) => Err(err),
                }
            }
            .await;
            peer_result.map_err(|err| {
                let mut target_threads: Vec<&str> = vec![
                    trimmed_thread_id,
                    input_thread.as_deref().unwrap_or(""),
                    input_thread_id.as_deref().unwrap_or(""),
                    input_id.as_deref().unwrap_or(""),
                ];
                target_threads.extend(batch_threads.iter().map(String::as_str));
                sanitize_peer_workflow_error(
                    core,
                    &actor,
                    &policy,
                    PeerErrorContext {
                        operation: &operation,
                        is_mutation,
                        watermark,
                        target_threads,
                        target_url: input_url.as_deref(),
                        pre: pre_error_snapshot,
                    },
                    err,
                )
            })
        }
        Request::LinkedSignIn { op } => {
            let Actor::Peer(host) = &actor else {
                bail!("Only a linked daemon signs this one in");
            };
            crate::linked_sign_in::answer(core, host, *op).await
        }
        Request::PhonePairOffer { public_key } => {
            let Actor::Peer(from) = actor else {
                bail!("phone_pair_offer is only for a directly linked personal peer");
            };
            crate::phones::pair_for_peer(core, &from, &public_key).await
        }
        Request::Backend { method, params } => {
            let flag_seq_before = crate::store::current_flag_enable_seq();
            let target_tid = params["threadId"].as_str().map(str::to_owned);
            if matches!(actor, Actor::Peer(_))
                && let Some(ref thread_id) = target_tid
            {
                require_peer_thread_allowed(core, &actor, &policy, thread_id)?;
            }
            let mut reply =
                backend_for_session(core, &actor, &policy, shared_client, &method, params).await?;
            if matches!(actor, Actor::Peer(_)) {
                let (mut withheld, _) = {
                    let reader = core.state.reader.lock();
                    peer_withheld_threads(&reader, &actor, &policy)?
                };
                withheld.extend(crate::store::threads_flagged_since(
                    &core.state.host,
                    flag_seq_before,
                    |flags| policy.require_thread_flags(&actor, flags).is_err(),
                ));
                if !withheld.is_empty() {
                    if let Some(ref tid) = target_tid
                        && withheld.contains(tid)
                    {
                        bail!("Peer does not support all flags on thread {tid}");
                    }
                    if method == "search_threads"
                        && let Some(groups) = reply["groups"].as_array_mut()
                    {
                        let before = groups.len();
                        groups.retain(|group| {
                            group["threadId"]
                                .as_str()
                                .is_none_or(|id| !withheld.contains(id))
                        });
                        if groups.len() != before {
                            let total_hits: u64 = groups
                                .iter()
                                .filter_map(|group| group["count"].as_u64())
                                .sum();
                            reply["totalThreads"] = json!(groups.len());
                            reply["totalHits"] = json!(total_hits);
                        }
                    } else if matches!(method.as_str(), "waiting" | "request_status") {
                        if reply["question"]["threadId"]
                            .as_str()
                            .is_some_and(|id| withheld.contains(id))
                        {
                            reply["question"] = Value::Null;
                        }
                        if reply["approval"]["threadId"]
                            .as_str()
                            .is_some_and(|id| withheld.contains(id))
                        {
                            reply["approval"] = Value::Null;
                        }
                        if let Some(threads) = reply["threads"].as_array_mut() {
                            threads.retain(|entry| {
                                entry.as_str().is_none_or(|id| !withheld.contains(id))
                            });
                        }
                        if let Some(requests) = reply["requests"].as_array_mut() {
                            requests.retain(|req| {
                                req["thread"]
                                    .as_str()
                                    .is_none_or(|id| !withheld.contains(id))
                            });
                        }
                    }
                }
            }
            Ok(reply)
        }
        Request::ListWorkspaceFiles { cwd, known, .. } => {
            let cwd = match confine_peer_workspace_dir(core, &actor, shared_client, &cwd).await? {
                Some(resolved) => resolved.to_string_lossy().into_owned(),
                None => cwd,
            };
            let listing = files::list_workspace_files_cached(cwd).await?;
            let Some(known) = known else {
                return Ok(json!(listing.paths()));
            };
            if known == listing.etag {
                return Ok(json!({"etag": listing.etag, "unchanged": true}));
            }
            Ok(json!({"etag": listing.etag, "paths": listing.paths()}))
        }
        Request::ResolveWorkspaceBasenames { cwd, names, .. } => {
            let cwd = match confine_peer_workspace_dir(core, &actor, shared_client, &cwd).await? {
                Some(resolved) => resolved.to_string_lossy().into_owned(),
                None => cwd,
            };
            Ok(serde_json::to_value(
                files::resolve_workspace_basenames(cwd, names).await?,
            )?)
        }
        Request::ClassifyPath { path, cwd, .. } => {
            let path =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => resolved.to_string_lossy().into_owned(),
                    None => path,
                };
            Ok(serde_json::to_value(
                files::classify_path_on(path, cwd).await?,
            )?)
        }
        Request::FileRemoteUrl { path, cwd, .. } => {
            let path =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => resolved.to_string_lossy().into_owned(),
                    None => path,
                };
            Ok(serde_json::to_value(
                files::file_remote_url_on(path, cwd).await?,
            )?)
        }
        Request::PathHash {
            path, cwd, call, ..
        } => {
            let path =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => resolved.to_string_lossy().into_owned(),
                    None => path,
                };
            let hashing = files::start_hash(watches.map(|watches| watches.id), call);
            Ok(json!({"hash": files::path_hash_on(path, cwd, hashing).await?}))
        }
        Request::CancelPathHash { call, .. } => Ok(json!({
            "canceled": files::cancel_path_hash(watches.map(|watches| watches.id), &call)
        })),
        Request::PreviewDocument { path, cwd, .. } => {
            let preview =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => core.state.files.preview_resolved(&resolved)?,
                    None => core.state.files.preview(&path, &cwd)?,
                };
            Ok(serde_json::to_value(preview)?)
        }
        Request::ReadDocument { path, cwd, .. } => {
            let doc =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => core.state.files.read_resolved(&resolved)?,
                    None => core.state.files.read(&path, &cwd)?,
                };
            Ok(serde_json::to_value(doc)?)
        }
        Request::ReadImage {
            path, cwd, known, ..
        } => {
            if !matches!(actor, Actor::User | Actor::Peer(_) | Actor::RemoteControl) {
                bail!(
                    "{} may not access workspace documents on this host",
                    actor.describe()
                );
            }
            let direct =
                match confine_peer_image_path(core, &actor, shared_client, &path, &cwd).await {
                    Ok(Some(ConfinedImageTarget::Anchored {
                        root_dir,
                        relative,
                        resolved,
                    })) => files::read_image_anchored(root_dir, relative, resolved).await,
                    Ok(Some(ConfinedImageTarget::Workspace(resolved))) => {
                        files::read_image_resolved(resolved).await
                    }
                    Ok(None) => files::read_image(path.clone(), cwd.clone()).await,
                    Err(error) => Err(error),
                };
            let image = match direct {
                Ok(image) => image,
                Err(original_err) if !shared_client => {
                    match crate::markdown_images::read_captured_image(
                        core, &actor, &policy, &path, &cwd,
                    )
                    .await
                    {
                        Ok(Some(captured)) => captured,
                        _ => return Err(original_err),
                    }
                }
                Err(original_err) => return Err(original_err),
            };
            let etag = etag_of(image.url.as_bytes());
            if known.as_deref() == Some(etag.as_str()) {
                return Ok(json!({"path": image.path, "etag": etag, "unchanged": true}));
            }
            Ok(json!({"path": image.path, "url": image.url, "etag": etag}))
        }
        Request::ReadAttachmentPreview {
            path, cwd, known, ..
        } => {
            let effective_path = crate::snapshot::current_attachment_path(&path);
            let preview = match confine_peer_attachment_preview_path(
                core,
                &actor,
                shared_client,
                &effective_path,
                &cwd,
            )
            .await?
            {
                Some(ConfinedImageTarget::Anchored {
                    root_dir,
                    relative,
                    resolved,
                }) => files::read_attachment_preview_anchored(root_dir, relative, resolved).await?,
                Some(ConfinedImageTarget::Workspace(resolved)) => {
                    files::read_attachment_preview_resolved(resolved).await?
                }
                None => files::read_attachment_preview(path, cwd).await?,
            };
            let serialized = serde_json::to_vec(&preview)?;
            let etag = etag_of(&serialized);
            if known.as_deref() == Some(etag.as_str()) {
                return Ok(json!({"path": preview.path(), "etag": etag, "unchanged": true}));
            }
            let mut value = serde_json::to_value(preview)?;
            if let Some(map) = value.as_object_mut() {
                map.insert("etag".to_owned(), Value::String(etag));
            }
            Ok(value)
        }
        Request::ReadAttachmentSlice {
            path,
            offset,
            length,
        } => {
            ensure!(
                !shared_client
                    && matches!(actor, Actor::RemoteControl | Actor::Peer(_))
                    && !crate::remote_control::is_shared_hub(core),
                "Only a paired phone or personal peer may read attachment slices"
            );
            let root = core.state.root.clone();
            let slice = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                tokio::task::spawn_blocking(move || {
                    read_saved_attachment_slice(&root, &path, offset, length)
                }),
            )
            .await
            .context("Reading the attachment exceeded 10 seconds")?
            .context("Joining the attachment slice read")??;
            Ok(serde_json::to_value(slice)?)
        }
        Request::ReadMediaSlice {
            path,
            cwd,
            offset,
            length,
            ..
        } => {
            let effective_path = crate::snapshot::current_attachment_path(&path);
            let requested_target = join_document_path(&effective_path, &cwd);
            ensure!(
                !has_git_metadata_component(&requested_target),
                "Media read refuses Git metadata path: {}",
                requested_target.display()
            );
            let target_for_canon = requested_target.clone();
            let resolved_git = tokio::task::spawn_blocking(move || {
                resolve_for_confinement(&target_for_canon)
                    .ok()
                    .filter(|resolved| has_git_metadata_component(resolved))
            })
            .await?;
            if let Some(git_path) = resolved_git {
                bail!(
                    "Media read refuses Git metadata path: {}",
                    git_path.display()
                );
            }
            let direct =
                match confine_peer_media_path(core, &actor, shared_client, &effective_path, &cwd)
                    .await
                {
                    Ok(Some(ConfinedImageTarget::Anchored {
                        root_dir,
                        relative,
                        resolved,
                    })) => {
                        files::read_media_slice_anchored(
                            root_dir, relative, resolved, offset, length,
                        )
                        .await
                    }
                    Ok(Some(ConfinedImageTarget::Workspace(resolved))) => {
                        files::read_media_slice_resolved(resolved, offset, length).await
                    }
                    Ok(None) => {
                        files::read_media_slice(path.clone(), cwd.clone(), offset, length).await
                    }
                    Err(error) => Err(error),
                };
            let slice = match direct {
                Ok(slice) => slice,
                Err(original_err) if !shared_client => {
                    match crate::markdown_images::read_captured_media_slice(
                        core, &actor, &policy, &path, &cwd, offset, length,
                    )
                    .await
                    {
                        Ok(Some(captured)) => captured,
                        _ => return Err(original_err),
                    }
                }
                Err(original_err) => return Err(original_err),
            };
            Ok(serde_json::to_value(slice)?)
        }
        Request::ReadPdfSlice {
            path,
            cwd,
            offset,
            length,
            ..
        } => {
            let effective_path = crate::snapshot::current_attachment_path(&path);
            let requested_target = join_document_path(&effective_path, &cwd);
            ensure!(
                !has_git_metadata_component(&requested_target),
                "PDF read refuses Git metadata path: {}",
                requested_target.display()
            );
            let target_for_canon = requested_target.clone();
            let resolved_git = tokio::task::spawn_blocking(move || {
                resolve_for_confinement(&target_for_canon)
                    .ok()
                    .filter(|resolved| has_git_metadata_component(resolved))
            })
            .await?;
            if let Some(git_path) = resolved_git {
                bail!("PDF read refuses Git metadata path: {}", git_path.display());
            }
            let slice = match confine_peer_attachment_preview_path(
                core,
                &actor,
                shared_client,
                &effective_path,
                &cwd,
            )
            .await?
            {
                Some(ConfinedImageTarget::Anchored {
                    root_dir,
                    relative,
                    resolved,
                }) => {
                    files::read_pdf_slice_anchored(root_dir, relative, resolved, offset, length)
                        .await?
                }
                Some(ConfinedImageTarget::Workspace(resolved)) => {
                    files::read_pdf_slice_resolved(resolved, offset, length).await?
                }
                None => files::read_pdf_slice(path, cwd, offset, length).await?,
            };
            Ok(serde_json::to_value(slice)?)
        }
        Request::WriteDocument {
            path,
            cwd,
            content,
            hash,
            ..
        } => {
            let saved =
                match confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await? {
                    Some(resolved) => core.state.files.write_resolved(&resolved, content, &hash)?,
                    None => core.state.files.write(&path, &cwd, content, &hash)?,
                };
            Ok(serde_json::to_value(saved)?)
        }
        Request::RenameDocument {
            path, cwd, name, ..
        } => {
            let renamed =
                match confine_peer_rename_paths(core, &actor, shared_client, &path, &cwd, &name)
                    .await?
                {
                    Some((src_resolved, dest_resolved)) => core
                        .state
                        .files
                        .rename_resolved(&src_resolved, &dest_resolved)?,
                    None => core.state.files.rename(&path, &cwd, &name)?,
                };
            Ok(serde_json::to_value(renamed)?)
        }
        Request::WatchDocument {
            path, cwd, token, ..
        } => {
            if let Some(watches) = watches {
                let mut state = watches.state.lock();
                if state.closed {
                    bail!("Session closed");
                }
                if state.canceled.remove(&token) {
                    bail!("Watch canceled");
                }
            }
            let confined =
                confine_peer_document_path(core, &actor, shared_client, &path, &cwd).await?;
            let emitter = core.clone();
            let document = match confined {
                Some(resolved) => {
                    let check_core = core.clone();
                    core.state.files.watch_confined(
                        &resolved,
                        token.clone(),
                        move |watched| verify_live_peer_confinement(&check_core, watched),
                        move |change| {
                            if let Err(error) = emitter.emit("file-changed", change) {
                                error!(%error, "emitting document change");
                            }
                        },
                    )?
                }
                None => core
                    .state
                    .files
                    .watch(&path, &cwd, token.clone(), move |change| {
                        if let Err(error) = emitter.emit("file-changed", change) {
                            error!(%error, "emitting document change");
                        }
                    })?,
            };
            if let Some(watches) = watches {
                let mut state = watches.state.lock();
                if state.closed {
                    drop(state);
                    core.state.files.unwatch(&token);
                    bail!("Session closed");
                }
                if state.canceled.remove(&token) {
                    drop(state);
                    core.state.files.unwatch(&token);
                    bail!("Watch canceled");
                }
                state.local.push(token);
            }
            Ok(serde_json::to_value(document)?)
        }
        Request::UnwatchDocument { token } => {
            if let Some(watches) = watches {
                let mut state = watches.state.lock();
                let before = state.local.len();
                state.local.retain(|held| *held != token);
                if state.local.len() == before && !state.closed {
                    state.canceled.insert(token.clone());
                }
            }
            core.state.files.unwatch(&token);
            Ok(Value::Null)
        }
        Request::PeerEvent { id, body } => {
            if !matches!(actor, Actor::Peer(_)) {
                bail!("peer_event is only for a linked daemon");
            }
            crate::peers::receive_outbox_with_policy(core, &actor, &policy, &id, &body).await
        }
        Request::Warp { caller, input } => {
            if !matches!(actor, Actor::Peer(_)) {
                bail!("warp over a session is only for a linked daemon");
            }
            Box::pin(crate::warps::execute_for_peer(
                core, &actor, &policy, &caller, input,
            ))
            .await
        }
        Request::PeerAnswer {
            caller,
            thread_id,
            id,
            answers,
        } => {
            let Actor::Peer(host) = &actor else {
                bail!("peer_answer is only for a linked daemon");
            };
            // The thread's Stop and Kill counts as the answer arrives, as
            // a local answer samples them as its tool call starts.
            let epochs = core.state.agent.epochs(&thread_id);
            {
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let target = reader.thread(&thread_id)?;
                ensure!(
                    reader.owns(&target),
                    "Thread {thread_id} is not owned by this host"
                );
                policy.require_thread_flags(&actor, &target.flags)?;
                if let Some(caller_row) = reader.find_thread(&caller)? {
                    policy.require_thread_flags(&actor, &caller_row.flags)?;
                }
            }
            // A linked daemon answers only as a thread it runs itself.
            match core.state.store.lock().find_thread(&caller)? {
                Some(source) if source.host == *host => {}
                Some(source) => bail!(
                    "Thread {caller} runs on {}, not on the host that sent its answer",
                    source.host
                ),
                None => bail!(
                    "This host has no copy of thread {caller} yet; retry once the link has synced"
                ),
            }
            crate::queue::answer_question(core, &thread_id, &id, answers, Some(&caller), epochs)?;
            Ok(json!({"thread": thread_id, "id": id, "answeredBy": caller, "status": "answered"}))
        }
        Request::ImportThread {
            manifest,
            offer,
            has_flags,
            has_no_trace,
        } => {
            let Actor::Peer(host) = &actor else {
                bail!("import_thread is only for a linked daemon");
            };
            let manifest = match offer {
                Some(token) => {
                    Box::pin(crate::handoff::fetch_offer(
                        core,
                        host,
                        token,
                        has_flags,
                        has_no_trace,
                    ))
                    .await?
                }
                None => manifest,
            };
            if !has_flags && crate::handoff::manifest_has_flags(&manifest) {
                bail!("import_thread manifest carries thread flags without declaring has_flags");
            }
            if !has_no_trace
                && (crate::handoff::manifest_has_no_trace_field(&manifest)
                    || (peer_supports_no_trace
                        && crate::handoff::manifest_is_explicitly_no_trace(&manifest)))
            {
                bail!(
                    "import_thread manifest carries no-trace lock without declaring has_no_trace"
                );
            }
            Box::pin(crate::handoff::import(core, host, manifest)).await
        }
        Request::HandoffOffer { token, .. } => {
            let Actor::Peer(host) = &actor else {
                bail!("handoff_offer is only for a linked daemon");
            };
            crate::handoff::offered(
                host,
                &token,
                policy.peer_supports_thread_flags,
                &policy.peer_supported_flags,
                peer_supports_no_trace,
            )
        }
        Request::ScriptEvent {
            thread_id,
            label,
            kind,
            text,
        } => {
            if actor != Actor::User {
                bail!("script_event is only for a script on this machine's control socket");
            }
            crate::script_event::post(core, &thread_id, label.as_deref(), kind, &text)
        }
        Request::HostRun {
            host,
            id,
            command,
            stdin,
            timeout_secs,
        } => {
            anyhow::ensure!(
                timeout_secs > 0,
                "a command's timeout must be at least one second"
            );
            let run = crate::host_exec::Run {
                command,
                stdin: crate::host_exec::decode(&stdin)?,
                timeout: std::time::Duration::from_secs(timeout_secs),
            };
            let host = host
                .as_deref()
                .map(str::trim)
                .filter(|host| !host.is_empty());
            // Shared daemons refuse `host_run` unconditionally regardless of
            // actor or command id.
            if core.state.config.lock().shared_daemon.enabled {
                bail!(
                    "{} is a shared daemon; run commands on it directly with `ssh` instead of `river-pilot exec`",
                    crate::remote_control::computer_name()
                );
            }
            match (&actor, host) {
                (Actor::User, None) => crate::host_exec::run(core, None, run).await,
                (Actor::User, Some(host)) => match crate::peers::named(core, host)? {
                    Some(peer) => crate::host_exec::forward(&peer, run).await,
                    None => crate::host_exec::run(core, None, run).await,
                },
                (Actor::Peer(from), None) => {
                    anyhow::ensure!(!id.is_empty(), "a linked host's host_run names its id");
                    crate::host_exec::run(core, Some((from, &id)), run).await
                }
                (Actor::Peer(_), Some(_)) => {
                    bail!("a command runs only on the host it was sent to; it is not sent on")
                }
                (actor, _) => bail!("{} may not run commands", actor.describe()),
            }
        }
        Request::HostRunStop { id } => {
            let Actor::Peer(from) = &actor else {
                bail!("only a linked host stops a command it asked for");
            };
            core.state.host_runs.stop(from, &id);
            Ok(Value::Null)
        }
        Request::UsageEvents {} => Ok(Value::Null),
        Request::UsageState => Ok(json!({ "usage": false, "usageSaved": true })),
        Request::SimulatorConsent {
            op,
            udid,
            allowed,
            enabled,
            local_probe,
        } => {
            ensure!(
                actor == Actor::User,
                "simulator_consent is only for a local user session"
            );
            let root = core.state.root.clone();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                if !crate::simulator::permissions::verify_local_probe(&local_probe) {
                    if op == "get" {
                        return Ok(json!({ "supported": false }));
                    }
                    bail!(
                        "Connected daemon is on a remote host and does not control local simulators."
                    );
                }
                if op == "local_check" {
                    return Ok(json!({ "supported": true }));
                }
                let state = match op.as_str() {
                    "get" => {
                        let udid = udid.context("simulator_consent get requires udid")?;
                        crate::simulator::permissions::consent_state(&root, &udid)
                    }
                    "set_device" => {
                        let udid = udid.context("simulator_consent set_device requires udid")?;
                        let allowed =
                            allowed.context("simulator_consent set_device requires allowed")?;
                        crate::simulator::permissions::set_device_allowed(&root, &udid, allowed)?
                    }
                    "set_enabled" => {
                        let enabled =
                            enabled.context("simulator_consent set_enabled requires enabled")?;
                        crate::simulator::permissions::set_agent_tools_enabled(&root, enabled)?
                    }
                    "set_isolation" => {
                        let isolated =
                            enabled.context("simulator_consent set_isolation requires enabled")?;
                        let mode = if isolated {
                            crate::simulator::permissions::IsolationMode::Isolated
                        } else {
                            crate::simulator::permissions::IsolationMode::Shared
                        };
                        crate::simulator::permissions::set_isolation_mode(
                            &root,
                            mode,
                            udid.as_deref(),
                        )?
                    }
                    "set_device_shared" => {
                        let udid =
                            udid.context("simulator_consent set_device_shared requires udid")?;
                        let shared = allowed.or(enabled).context(
                            "simulator_consent set_device_shared requires allowed or enabled",
                        )?;
                        crate::simulator::permissions::set_device_shared(&root, &udid, shared)?
                    }
                    other => bail!("unknown simulator_consent op {other:?}"),
                };
                Ok(json!({ "supported": true, "state": state }))
            })
            .await
            .context("handling simulator consent")?
        }
        Request::SimulatorLifecycle {
            op,
            udid,
            owner,
            generation,
            local_probe,
            thread,
        } => {
            ensure!(
                actor == Actor::User,
                "Only a local user session asks about the simulators' lifecycle"
            );
            let shared =
                core.state.config.lock().shared_daemon.enabled || core.state.peers.is_shared();
            let require_probe = shared || policy.require_simulator_probe;
            match local_probe {
                Some(token) => {
                    let verified = tokio::task::spawn_blocking(move || {
                        crate::simulator::permissions::verify_local_probe(&token)
                    })
                    .await
                    .context("verifying local simulator probe")?;
                    if !verified {
                        return Ok(json!({ "supported": false }));
                    }
                }
                None if require_probe => {
                    return Ok(json!({ "supported": false }));
                }
                None => {}
            }
            let is_live = crate::workflow::simulator_live_thread_fn(core);
            let is_busy = crate::workflow::simulator_busy_thread_fn(core);
            let mut reply = crate::simulator::lifecycle::answer_ask(
                &core.state.root,
                crate::simulator::lifecycle::LifecycleAsk {
                    op,
                    udid,
                    owner,
                    generation,
                    thread,
                    is_live_thread: is_live,
                    is_busy_thread: is_busy,
                },
            )
            .await?;
            if let Some(obj) = reply.as_object_mut() {
                obj.insert("supported".into(), json!(true));
            }
            Ok(reply)
        }
        Request::ProcessSample {} => Ok(Value::Null),
        Request::Focus { focused, thread } => {
            // A linked daemon tells focus on its link's own line, which
            // never sets the window's focus; only a window calls this.
            if let Actor::Peer(host) = &actor {
                bail!("focus is a window's to report, not linked host {host}'s");
            }
            core.platform.set_focused(focused, thread.as_deref());
            crate::badge::viewing(core);
            crate::peers::focus_changed(core);
            Ok(Value::Null)
        }
        Request::Ping { sent_at } => Ok(pong(&core.state.host, &core.state.version, sent_at)),
        Request::SaveAttachment {
            name,
            media_type,
            bytes,
            bytes_base64,
            ..
        } => {
            const LIMIT: usize = ATTACHMENT_LIMIT;
            let bytes = match bytes_base64 {
                // Refused by its length, so an over-long attachment is
                // never decoded.
                Some(encoded) if encoded.len() > LIMIT.div_ceil(3) * 4 => {
                    bail!("Attachment exceeds 20 MiB")
                }
                Some(encoded) => base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .context("decoding the attachment")?,
                None => bytes,
            };
            if bytes.len() > LIMIT {
                bail!("Attachment exceeds 20 MiB");
            }
            let media_type = normalize_attachment_media_type(media_type, &bytes);
            let hash = sha2::Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            let extension = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            let directory = core.state.root.join("attachments");
            let path = directory.join(format!("{hash}{extension}"));
            // Held only whole: a file of another length at its name is what a
            // write cut short left there, so it is written again. The write
            // publishes only a whole file (`atomic_write_bytes`).
            let held = fs_err::metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64);
            if !held {
                let space = river_pilot_harness::disk::Space::of(&directory)?;
                river_pilot_harness::disk::ensure_room(space, &directory, "the attachment")?;
                fs_err::create_dir_all(&directory)?;
                crate::records::atomic_write_bytes(&path, &bytes)?;
            }
            Ok(json!(model::Attachment {
                path: path.to_string_lossy().into_owned(),
                name,
                media_type,
            }))
        }
        Request::OpenAttachment { path } => {
            let directory = fs_err::canonicalize(core.state.root.join("attachments"))?;
            let path = fs_err::canonicalize(crate::snapshot::current_attachment_path(&path))
                .context("Attachment is no longer available")?;
            if path.parent() != Some(directory.as_path()) || !path.is_file() {
                bail!("Only saved attachments can be opened from a message");
            }
            Ok(json!({"path": path}))
        }
    }
}

/// The identity of a reply's content: equal etags mean equal content, so a
/// caller that holds it need not be sent it again.
fn etag_of(content: &[u8]) -> String {
    sha2::Sha256::digest(content)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The peer a request belongs to, and the request to send it: it acts on
/// a thread this daemon only holds a replica of, or asks to create one on
/// a named host, which is rewritten to that host's id so the owner creates
/// it. Reads the replica answers (`Snapshot`, `TranscriptPage`,
/// `ItemsSince`, details, search) stay here, and so does `MoveThread`: the
/// sidebar order is this hub's own.
fn routed_to(core: &Core, request: Request) -> Result<Option<(String, Request)>> {
    let peers = &core.state.peers;
    let linked = |host: &str| -> Result<std::sync::Arc<crate::peers::Peer>> {
        peers.get(host).or_else(|| peers.by_name(host)).with_context(|| {
            format!(
                "{}{host} is not linked to this daemon; add it in Settings → Hosts or wait for it to come back",
                crate::link::LINK_ERROR
            )
        })
    };
    let thread_id = match &request {
        Request::SuggestNextMessage { thread_id, .. } => thread_id.clone(),
        Request::NextMessageDebug {
            thread_id: Some(thread_id),
            ..
        } => thread_id.clone(),
        Request::NextMessageDebug {
            thread_id: None, ..
        }
        | Request::SetNextMessagePrefetch { .. } => return Ok(None),
        Request::Act {
            action:
                crate::action::Action::SelectThread { .. }
                | crate::action::Action::SaveDraft { .. }
                | crate::action::Action::MoveThread { .. },
        } => return Ok(None),
        Request::Act { action } => {
            if let crate::action::Action::SetInstructions { id, .. } = action
                && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, id)
            {
                crate::warps::require_warp_orders_support(core, [host.as_str()])?;
            }
            // A shared daemon's thread joins no warp but one of that host's.
            if let crate::action::Action::AssignWarp {
                id,
                warp: Some(target),
            } = action
                && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, id)
                && crate::peers::is_shared_host(core, &host)
                && !core
                    .state
                    .store
                    .lock()
                    .warp(target)
                    .is_ok_and(|target| target.shared_host.as_deref() == Some(host.as_str()))
            {
                bail!("Cannot assign a thread on a shared host to a personal warp");
            }
            let Some(id) = action.thread_id() else {
                return Ok(None);
            };
            id.to_owned()
        }
        Request::Workflow {
            thread_id,
            operation,
            input,
        } => {
            if is_extension_workflow(operation) {
                return Ok(None);
            }
            if let Some(host) = input.as_ref().and_then(|input| input["host"].as_str()) {
                let host = host.to_owned();
                let own = core.state.host.clone();
                if host == own || host.is_empty() {
                    return Ok(None);
                }
                if crate::artifact_shares::is_share_workflow_op(operation)
                    && crate::peers::is_shared_host(core, &host)
                {
                    bail!("Not available on this host");
                }
                let peer = linked(&host)?;
                let mut input = input.clone().unwrap_or_default();
                input["host"] = json!(peer.host);
                let Request::Workflow {
                    thread_id,
                    operation,
                    ..
                } = request
                else {
                    return Ok(None);
                };
                return Ok(Some((
                    peer.host.clone(),
                    Request::Workflow {
                        thread_id,
                        operation,
                        input: Some(input),
                    },
                )));
            }
            // A diff is read from the owner's checkout. An owner that is
            // offline or predates the call is not asked: this daemon
            // answers that it is unavailable (`thread_diff::of_thread`).
            if operation == "thread_diff"
                && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
            {
                let asks = peers.get(&host).is_some_and(|peer| {
                    peer.session.connected() && peer.runs(crate::link::THREAD_DIFF)
                });
                return Ok(asks.then(|| (host, request.clone())));
            }
            if operation == "resolved_decisions"
                && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
            {
                let asks = peers.get(&host).is_some_and(|peer| {
                    peer.session.connected() && peer.runs(crate::link::RESOLVED_DECISIONS)
                });
                return Ok(asks.then(|| (host, request.clone())));
            }
            if operation == "resolved_decisions" {
                return Ok(None);
            }
            if matches!(operation.as_str(), "thread_prs" | "pr_preview") {
                if !thread_id.is_empty()
                    && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
                {
                    let asks = peers.get(&host).is_some_and(|peer| {
                        peer.session.connected()
                            && peer.runs(crate::link::THREAD_PRS)
                            && peer.runs(crate::link::PR_PREVIEW)
                    });
                    return Ok(asks.then(|| (host, request.clone())));
                }
                return Ok(None);
            }
            if operation == "thread_answers" {
                if !thread_id.is_empty()
                    && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
                {
                    let asks = peers.get(&host).is_some_and(|peer| {
                        peer.session.connected() && peer.runs(crate::link::THREAD_ANSWERS)
                    });
                    return Ok(asks.then(|| (host, request.clone())));
                }
                return Ok(None);
            }
            if operation == "set_answer_acks" {
                return Ok(None);
            }
            if matches!(operation.as_str(), "details" | "activity")
                && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
            {
                let online = peers
                    .get(&host)
                    .is_some_and(|peer| peer.session.connected());
                return Ok(online.then(|| (host, request.clone())));
            }
            if matches!(operation.as_str(), "details" | "activity") {
                return Ok(None);
            }
            thread_id.clone()
        }
        Request::Backend { method, params } => {
            if method == "tool_output" {
                let Some(id) = params["threadId"].as_str() else {
                    return Ok(None);
                };
                if let crate::peers::Owner::Peer(host) = crate::peers::owner(core, id) {
                    let through = match peers.get(&host).filter(|peer| peer.session.connected()) {
                        Some(_) => crate::peers::reads_through(core),
                        None => core.state.reader.lock().replica_reads_through(&host)?,
                    };
                    if through {
                        return Ok(Some((host, request)));
                    }
                }
                return Ok(None);
            }
            // `models` for the thread a call names goes to that thread's
            // host, whose models they are. One that names a `host`, for a
            // thread not started yet, is sent on where it is answered
            // (`model_host`).
            if !matches!(
                method.as_str(),
                "context" | "history" | "request_status" | "waiting" | "models"
            ) {
                return Ok(None);
            }
            let Some(id) = params["threadId"].as_str() else {
                return Ok(None);
            };
            id.to_owned()
        }
        Request::ListWorkspaceFiles {
            host: Some(host), ..
        }
        | Request::ResolveWorkspaceBasenames {
            host: Some(host), ..
        }
        | Request::ClassifyPath {
            host: Some(host), ..
        }
        | Request::FileRemoteUrl {
            host: Some(host), ..
        }
        | Request::PathHash {
            host: Some(host), ..
        }
        | Request::PreviewDocument {
            host: Some(host), ..
        }
        | Request::ReadDocument {
            host: Some(host), ..
        }
        | Request::ReadImage {
            host: Some(host), ..
        }
        | Request::ReadAttachmentPreview {
            host: Some(host), ..
        }
        | Request::ReadMediaSlice {
            host: Some(host), ..
        }
        | Request::ReadPdfSlice {
            host: Some(host), ..
        }
        | Request::WriteDocument {
            host: Some(host), ..
        }
        | Request::RenameDocument {
            host: Some(host), ..
        }
        | Request::WatchDocument {
            host: Some(host), ..
        } => {
            let own = core.state.host.clone();
            if *host == own || host.is_empty() {
                return Ok(None);
            }
            let peer = linked(host)?;
            let mut forwarded = request.clone();
            forwarded.clear_host();
            return Ok(Some((peer.host.clone(), forwarded)));
        }
        Request::SaveAttachment {
            host: Some(host), ..
        } => {
            let own = core.state.host.clone();
            if *host == own || host.is_empty() {
                return Ok(None);
            }
            let peer = linked(host)?;
            let Request::SaveAttachment {
                name,
                media_type,
                bytes,
                bytes_base64,
                ..
            } = request
            else {
                return Ok(None);
            };
            return Ok(Some((
                peer.host.clone(),
                Request::SaveAttachment {
                    name,
                    media_type,
                    host: None,
                    bytes,
                    bytes_base64,
                },
            )));
        }
        _ => return Ok(None),
    };
    Ok(match crate::peers::owner(core, &thread_id) {
        crate::peers::Owner::Peer(host) => {
            let mut request = request;
            if let Request::Workflow {
                operation, input, ..
            } = &mut request
                && crate::artifact_shares::is_peer_share_workflow_op(operation)
            {
                let obj = input.get_or_insert_with(|| json!({}));
                if obj.is_null() {
                    *obj = json!({});
                }
                if let Some(map) = obj.as_object_mut() {
                    map.insert("host".into(), json!(host));
                }
            }
            Some((host, request))
        }
        crate::peers::Owner::Here | crate::peers::Owner::Unknown => None,
    })
}

/// How far behind the log's head a `SnapshotSince` cursor may be: roughly one
/// week of a busy host's change log (~30,000 seqs/hour) so overnight sleep
/// stays incremental instead of rebasing to a full snapshot.
const SINCE_SEQS: i64 = 5_000_000;

/// The most thread rows a `SnapshotSince` reply carries, in bytes: under
/// the 2.36 MB of the snapshot it replaces.
const SINCE_BYTES: usize = 2 << 20;

/// The most bytes of items a page of `ItemsSince` carries, whatever it asks.
const ITEMS_PAGE_MAX: usize = 4 << 20;

/// The most threads a `SnapshotSince` may name in `refresh`.
pub const SINCE_REFRESH: usize = 2048;

#[expect(
    clippy::too_many_arguments,
    reason = "SnapshotSince fields plus session context"
)]
async fn snapshot_since(
    core: &Core,
    requester: &Actor,
    policy: &CallPolicy,
    generation: String,
    after: i64,
    refresh: Vec<String>,
    need_digests: Option<std::collections::BTreeMap<String, String>>,
    repos_digest: Option<String>,
) -> Result<Value> {
    let core = core.clone();
    let requester = requester.clone();
    let policy = policy.clone();
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let state = &core.state;
        crate::needs_human::reconcile(&core)?;
        let emit_seq = state.emit_seq.load(std::sync::atomic::Ordering::Acquire);
        let reader = state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        if refresh.len() > SINCE_REFRESH {
            return Ok(json!({"rebase": true}));
        }
        let Some(mut since) =
            reader.threads_since(&generation, after, &refresh, SINCE_SEQS, SINCE_BYTES)?
        else {
            return Ok(json!({"rebase": true}));
        };
        let (withheld, withheld_owned_count) =
            peer_withheld_threads(&reader, &requester, &policy)?;
        if !withheld.is_empty() {
            since.count = since.count.saturating_sub(withheld_owned_count as i64);
            let mut newly_withheld = Vec::new();
            since.threads.retain(|thread| {
                if withheld.contains(&thread.id) {
                    newly_withheld.push(thread.id.clone());
                    false
                } else {
                    true
                }
            });
            for id in newly_withheld {
                if !since.deleted.contains(&id) {
                    since.deleted.push(id);
                }
            }
            for id in &refresh {
                if withheld.contains(id) && !since.deleted.contains(id) {
                    since.deleted.push(id.clone());
                }
            }
            since.item_changed.retain(|id| !withheld.contains(id));
        }
        let mut open_items: Vec<Value> = {
            let mut stmt = reader.conn.prepare(
                "SELECT json_set(o.body, '$.seq', o.seq) FROM (
                    SELECT thread_id, body, seq FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'
                    UNION ALL
                    SELECT thread_id, body, seq FROM items WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'
                    UNION ALL
                    SELECT thread_id, body, seq FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending'
                    UNION ALL
                    SELECT thread_id, body, seq FROM items WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')
                ) o
                JOIN threads t ON t.id = o.thread_id
                WHERE json_extract(t.body,'$.host') = ?1
                ORDER BY o.seq",
            )?;
            stmt.query_map([&state.host], |row| row.get::<_, String>(0))?
                .map(|row| Ok(serde_json::from_str(&row?)?))
                .collect::<Result<Vec<Value>>>()?
        };
        reader.live_running.resolve(None, &mut open_items);
        if !withheld.is_empty() {
            open_items.retain(|item| {
                item["threadId"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
            });
        }
        let mut needs = crate::peers::merged_needs(&core, json!(reader.listed_needs(None)?));
        let mut queued = reader.queued(None)?;
        let mut inbox_pending = reader.inbox_counts()?;
        let mut outstanding = reader.outstanding_requests()?;
        let mut repo_urls = reader.repo_urls()?;
        if !withheld.is_empty() {
            queued.retain(|message| !withheld.contains(&message.thread_id));
            inbox_pending.retain(|id, _| !withheld.contains(id));
            outstanding.retain(|request| {
                request["threadId"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
                    && request["callerId"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
            });
            repo_urls.retain(|id, _| !withheld.contains(id));
            if let Some(entries) = needs.as_array_mut() {
                entries.retain(|entry| {
                    entry["threadId"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
                });
            }
        }
        let mut needs_delta = false;
        let mut needs_removed: Vec<String> = Vec::new();
        if let Some(client_digests) = need_digests.as_ref() {
            let owned_needs: Vec<Value> = needs
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry["ownerHost"].as_str() == Some(state.host.as_str()))
                .collect();
            let mut live_ids = std::collections::HashSet::with_capacity(owned_needs.len());
            let mut changed = Vec::new();
            for entry in owned_needs {
                let id = entry["id"].as_str().unwrap_or_default().to_owned();
                let digest = crate::sync::need_digest(&entry);
                live_ids.insert(id.clone());
                if client_digests.get(&id).map(String::as_str) != Some(digest.as_str()) {
                    changed.push(entry);
                }
            }
            needs_removed = client_digests
                .keys()
                .filter(|id| !live_ids.contains(id.as_str()))
                .cloned()
                .collect();
            needs = Value::Array(changed);
            needs_delta = true;
        }
        let repos_unchanged = repos_digest.as_deref().is_some_and(|client_digest| {
            crate::sync::repos_digest(
                repo_urls
                    .iter()
                    .map(|(thread, url)| (thread.as_str(), url.as_str())),
            ) == client_digest
        });
        let mut reply = json!({
            "partial": true,
            "threadCount": since.count,
            "threads": since.threads,
            "deleted": since.deleted,
            "others": since.others,
            "itemChangedThreads": since.item_changed,
            "openItems": open_items,
            "queued": queued,
            "inboxPending": inbox_pending,
            "outstandingRequests": outstanding,
            "needsHuman": needs,
            // Only a hub's catch-up asks for this (`link::SNAPSHOT_SINCE`); a
            // peer takes the threads this daemon owns.
            "repoUrls": if repos_unchanged { json!({}) } else { json!(repo_urls) },
            "warps": reader
                .warps()?
                .into_iter()
                .filter(|warp| {
                    warp.shared_host.is_none()
                        && (policy.peer_supports_warp_orders
                            || warp.standing_orders_str().is_empty())
                })
                .collect::<Vec<_>>(),
            "dissolvedWarps": reader.dissolved_warps()?,
            "changeGeneration": generation,
            "changeThrough": since.through,
            "emitSeq": emit_seq,
        });
        if needs_delta {
            reply["needsDelta"] = json!(true);
            if !needs_removed.is_empty() {
                reply["needsRemoved"] = json!(needs_removed);
            }
        }
        if repos_unchanged {
            reply["reposUnchanged"] = json!(true);
        }
        Ok(reply)
    })
    .await
    .context("joining a snapshot since a cursor")?
}

async fn snapshot(core: &Core, requester: &Actor, policy: &CallPolicy) -> Result<Value> {
    let core = core.clone();
    let requester = requester.clone();
    let policy = policy.clone();
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let state = &core.state;
        let started = std::time::Instant::now();
        crate::needs_human::reconcile(&core)?;
        let emit_seq = state.emit_seq.load(std::sync::atomic::Ordering::Acquire);
        let reader = state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        // Read before the rows, so a cursor made from it is never past them.
        let through = crate::log::head(&reader.conn)?;
        let mut snapshot = reader.startup_snapshot()?;
        snapshot["emitSeq"] = json!(emit_seq);
        // A fork staged for another host names no host; it is never shown.
        if let Some(threads) = snapshot["threads"].as_array_mut() {
            threads.retain(|thread| thread["host"] != "");
        }
        let (withheld, _) = peer_withheld_threads(&reader, &requester, &policy)?;
        let needs = json!(reader.listed_needs(None)?);
        snapshot["needsHuman"] = crate::peers::merged_needs(&core, needs);
        // A peer takes the threads this daemon owns, as `repo_urls::publish` sends it.
        snapshot["repoUrls"] = match requester {
            Actor::Peer(_) => json!(reader.repo_urls()?),
            _ => crate::repo_urls::merged(&core, &reader)?,
        };
        // A peer takes this daemon's warps, never a shared daemon's.
        let warps = match requester {
            Actor::Peer(_) => reader
                .warps()?
                .into_iter()
                .filter(|warp| {
                    warp.shared_host.is_none()
                        && (policy.peer_supports_warp_orders
                            || warp.standing_orders_str().is_empty())
                })
                .collect(),
            _ => reader.warps()?,
        };
        snapshot["warps"] = json!(warps);
        snapshot["dissolvedWarps"] = json!(reader.dissolved_warps()?);
        snapshot["welcome"] = reader.welcome()?;
        if matches!(requester, Actor::Peer(_)) {
            let (generation, mut seqs) = reader.retired_change_seqs()?;
            if !withheld.is_empty() {
                seqs.retain(|id, _| !withheld.contains(id));
            }
            snapshot["changeGeneration"] = json!(generation);
            snapshot["changeThrough"] = json!(through.0);
            snapshot["retiredChangeSeq"] = json!(seqs);
        }
        if !withheld.is_empty() {
            if let Some(threads) = snapshot["threads"].as_array_mut() {
                threads.retain(|thread| {
                    thread["id"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
                });
            }
            for key in ["items", "queued", "needsHuman"] {
                if let Some(entries) = snapshot[key].as_array_mut() {
                    entries.retain(|entry| {
                        entry["threadId"]
                            .as_str()
                            .is_none_or(|id| !withheld.contains(id))
                    });
                }
            }
            if let Some(requests) = snapshot["outstandingRequests"].as_array_mut() {
                requests.retain(|request| {
                    request["threadId"]
                        .as_str()
                        .is_none_or(|id| !withheld.contains(id))
                        && request["callerId"]
                            .as_str()
                            .is_none_or(|id| !withheld.contains(id))
                });
            }
            for key in ["alerts", "inboxPending", "repoUrls"] {
                if let Some(map) = snapshot[key].as_object_mut() {
                    map.retain(|id, _| !withheld.contains(id));
                }
            }
        }
        let local_budgets = (!matches!(requester, Actor::Peer(_)))
            .then(|| reader.warp_budgets())
            .transpose()?;
        drop(_snapshot);
        drop(reader);
        snapshot["view"] = serde_json::to_value(&*state.view.lock())?;
        snapshot["config"] = state.config.lock().for_window(state)?;
        snapshot["configPath"] = json!(crate::config::file());
        {
            let project = state.launch_project.lock();
            let mut threads = state.launch_threads.lock();
            snapshot["project"] = json!(*project);
            snapshot["launchThreads"] = json!(threads.take());
        }
        snapshot["error"] = json!(state.startup_error.lock().take());
        snapshot["notices"] = json!(*state.notices.lock());
        if let Some(budgets) = local_budgets {
            snapshot["warpBudgets"] = json!(budgets);
        }
        snapshot["home"] = json!(crate::machine::home_dir().unwrap_or_default());
        match &requester {
            Actor::Peer(host) => {
                if !crate::fork::peer_reads_completed_forks(&core, host) {
                    crate::fork::hide_copying(&mut snapshot);
                }
            }
            _ => {
                // What a window follows to learn that a thread's
                // closability changed (`views`).
                snapshot["closableTables"] = json!(crate::store::CLOSABLE_TABLES);
                let deleted_threads = crate::client_view::snapshot(&mut snapshot);
                if !deleted_threads.is_empty() {
                    snapshot["deletedThreads"] = json!(deleted_threads);
                }
            }
        }
        debug!(
            ?requester,
            elapsed_ms = started.elapsed().as_millis(),
            "startup metadata loaded"
        );
        let background = core.clone();
        core.runtime().spawn_blocking(move || {
            let started = std::time::Instant::now();
            let activity = background.state.archive.lock().edit_activity(None);
            match activity.and_then(|activity| background.emit("river-pilot-activity", activity)) {
                Ok(()) => debug!(
                    elapsed_ms = started.elapsed().as_millis(),
                    "startup edit activity loaded"
                ),
                Err(error) => {
                    crate::errors::internal(
                        &background,
                        None,
                        "Loading thread edit totals failed",
                        &error,
                    );
                }
            }
        });
        Ok(snapshot)
    })
    .await
    .context("Joining startup snapshot")?
}

pub async fn transcript_page(core: &Core, thread_id: String, before: Option<i64>) -> Result<Value> {
    transcript_page_for_session(
        core,
        &Actor::User,
        &CallPolicy::default(),
        thread_id,
        before,
        true,
        false,
    )
    .await
}

pub(crate) async fn transcript_page_with_stale(
    core: &Core,
    thread_id: String,
    before: Option<i64>,
    allow_stale: bool,
) -> Result<Value> {
    transcript_page_for_session(
        core,
        &Actor::RemoteControl,
        &CallPolicy::default(),
        thread_id,
        before,
        allow_stale,
        false,
    )
    .await
}

async fn transcript_page_for_session(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    thread_id: String,
    before: Option<i64>,
    allow_stale: bool,
    lean: bool,
) -> Result<Value> {
    if !matches!(actor, Actor::Peer(_)) {
        if let Some(page) =
            crate::peers::owner_page_with_options(core, &thread_id, before, lean).await?
        {
            return Ok(page);
        }
        if allow_stale {
            core.state
                .allow_stale_threads
                .lock()
                .insert(thread_id.clone());
            crate::replica::complete_before_read_unless_syncing(core, &thread_id).await?;
        } else {
            crate::replica::complete_before_read(core, &thread_id).await?;
        }
    }
    #[cfg(test)]
    run_test_pre_read_hook(&core.state.host, Some(&thread_id)).await;
    let peer_owner = match crate::peers::owner(core, &thread_id) {
        crate::peers::Owner::Peer(host) => {
            if matches!(actor, Actor::Peer(_)) {
                bail!("Peer transcript reads are only served by the owning host for {thread_id}");
            }
            let peer = core.state.peers.get(&host);
            let connected = peer.as_ref().is_some_and(|peer| peer.session.connected());
            let synced = connected
                && peer
                    .as_ref()
                    .is_some_and(|peer| peer.synced.load(std::sync::atomic::Ordering::Relaxed));
            let name = peer.as_ref().map_or(host, |peer| peer.name.clone());
            let since = peer
                .as_ref()
                .and_then(|peer| peer.session.state()["since"].as_str().map(str::to_owned));
            Some((name, connected, synced, since))
        }
        _ => None,
    };
    let queued = std::time::Instant::now();
    let core = core.clone();
    let actor = actor.clone();
    let policy = policy.clone();
    tokio::task::spawn_blocking(move || {
        let queue_ms = queued.elapsed().as_secs_f64() * 1000.0;
        let waiting = std::time::Instant::now();
        let store = core.state.reader.lock();
        let lock_ms = waiting.elapsed().as_secs_f64() * 1000.0;
        let _snapshot = store
            .conn
            .is_autocommit()
            .then(|| store.conn.unchecked_transaction())
            .transpose()?;
        let found = store.find_thread(&thread_id)?;
        if matches!(actor, Actor::Peer(_)) {
            let Some(ref thread) = found else {
                bail!("Thread not found: {thread_id}");
            };
            ensure!(
                store.owns(thread),
                "Peer transcript reads are only served by the owning host for {thread_id}"
            );
            policy.require_thread_flags(&actor, &thread.flags)?;
        }
        let replica_incomplete = peer_owner.is_some()
            && found
                .as_ref()
                .is_some_and(|thread| !store.owns(thread) && !thread.deleted)
            && !store.replica_complete(&thread_id)?;
        #[cfg(test)]
        run_test_mid_tx_hook(&core.state.host, &thread_id);
        let started = std::time::Instant::now();
        let allow_fork_preview = before.is_none() && matches!(actor, Actor::User | Actor::Peer(_));
        let page = store.transcript_page_with_options(&thread_id, before, allow_fork_preview, lean);
        drop(_snapshot);
        drop(store);
        debug!(
            thread_id,
            before,
            queue_ms,
            lock_ms,
            query_ms = started.elapsed().as_secs_f64() * 1000.0,
            "transcript page loaded"
        );
        let mut page = page?;
        if let Some((host, connected, synced, since)) = peer_owner {
            let state = if !connected {
                Some("offline")
            } else if !synced {
                Some("syncing")
            } else if replica_incomplete {
                Some("fetching")
            } else {
                None
            };
            if let Some(state) = state {
                let mut marker = json!({
                    "host": host,
                    "state": state,
                });
                if let Some(since) = since {
                    marker["since"] = json!(since);
                }
                page["stale"] = marker;
            }
        }
        Ok(page)
    })
    .await
    .context("Joining transcript page load")?
}

/// The sign-in account a `sign_in_*` call names.
fn account(params: &Value) -> Result<&str> {
    params["account"]
        .as_str()
        .context("A sign-in call names its account")
}

/// Every backend method's `Replay`, one entry for each method `backend`
/// answers, and `handle_in` before it, behind the same `cfg` as its arm.
/// It is also the list of methods there are: `handle_in` refuses any name
/// not here as unknown before anything dispatches it (`undeclared`), and
/// `every_declared_method_is_answered` fails while an entry names a method
/// nothing answers.
pub(crate) const BACKEND_REPLAY: &[(&str, Replay)] = &[
    ("dismiss_welcome", Replay::Unsafe),
    ("welcome_connectivity", Replay::Safe),
    ("models", Replay::Safe),
    ("list_dir", Replay::Safe),
    ("model_route", Replay::Safe),
    ("model_availability", Replay::Safe),
    ("check_provider", Replay::Safe),
    ("github_cli_status", Replay::Safe),
    // Lists the presets compiled into this build.
    ("provider_presets", Replay::Safe),
    // Asks a preset's service whether its launch offer shows now; only reads.
    ("provider_offer", Replay::Safe),
    // Reads the linked hosts' sign-in states, kept in memory.
    ("linked_sign_ins", Replay::Safe),
    ("linked_sign_in_offer", Replay::Unsafe),
    ("linked_sign_in_release", Replay::Unsafe),
    // Reads one configured sign-in's state, held in memory.
    ("sign_in_status", Replay::Safe),
    ("sign_in_relay_begin", Replay::Unsafe),
    ("sign_in_relay_finish", Replay::Unsafe),
    ("sign_in_code_begin", Replay::Unsafe),
    ("sign_in_code_finish", Replay::Unsafe),
    ("sign_in_default", Replay::Unsafe),
    ("sign_in_relay_fail", Replay::Unsafe),
    ("sign_in_cancel", Replay::Unsafe),
    ("sign_in_sign_out", Replay::Unsafe),
    ("provider_limits", Replay::Unsafe),
    ("provider_billing", Replay::Unsafe),
    ("refresh_provider_billing", Replay::Unsafe),
    ("provider_billing_checkout_subscription", Replay::Unsafe),
    ("provider_billing_change_subscription", Replay::Unsafe),
    ("provider_billing_checkout_topup", Replay::Unsafe),
    ("provider_billing_portal", Replay::Unsafe),
    ("provider_billing_set_spend_limit", Replay::Unsafe),
    ("provider_billing_auto_reload_setup", Replay::Unsafe),
    ("provider_billing_set_auto_reload", Replay::Unsafe),
    ("provider_billing_request_refund", Replay::Unsafe),
    ("provider_wallets", Replay::Unsafe),
    ("refresh_provider_wallets", Replay::Unsafe),
    ("top_up_provider_wallet_saved_card", Replay::Unsafe),
    ("poll_provider_wallet_saved_card", Replay::Unsafe),
    ("create_provider_wallet_checkout", Replay::Unsafe),
    ("overflow_thread_to_wallet", Replay::Unsafe),
    ("ensure_wallet_preset", Replay::Unsafe),
    ("ensure_sign_in", Replay::Unsafe),
    ("provider_sharing", Replay::Unsafe),
    ("provider_sharing_set", Replay::Unsafe),
    ("provider_referral", Replay::Unsafe),
    ("provider_referral_claim", Replay::Unsafe),
    // Works the folder out from the environment; touches no file.
    ("worktree_directory", Replay::Safe),
    ("process_memory", Replay::Safe),
    ("extension_metadata", Replay::Safe),
    // Reads the last sweep's report file, if there is one.
    ("worktree_cleanup_report", Replay::Safe),
    ("worktree_cleanup_run", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_status", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_resets", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_use_reset", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_relay_begin", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_relay_finish", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_relay_fail", Replay::Unsafe),
    ("web_search", Replay::Unsafe),
    ("web_search_set_key", Replay::Unsafe),
    ("web_search_remove_key", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_cancel", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_sign_out", Replay::Unsafe),
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt_retry", Replay::Unsafe),
    ("open_external", Replay::Unsafe),
    ("open_image", Replay::Unsafe),
    ("open_project", Replay::Unsafe),
    ("reconnect_host", Replay::Unsafe),
    ("set_default_host", Replay::Unsafe),
    ("add_host", Replay::Unsafe),
    ("remove_host", Replay::Unsafe),
    ("host_check", Replay::Unsafe),
    ("host_install", Replay::Unsafe),
    ("host_install_cancel", Replay::Unsafe),
    // Reads the daemon's Iroh host-link state, endpoint status, and iroh-hosts.toml.
    ("host_iroh_status", Replay::Safe),
    ("host_iroh_allow", Replay::Unsafe),
    ("host_iroh_disallow", Replay::Unsafe),
    ("host_iroh_enable", Replay::Unsafe),
    ("host_iroh_disable", Replay::Unsafe),
    // Probes a remote host's river-pilot/ssh/1 banner without mutating config or links.
    ("host_iroh_probe", Replay::Safe),
    ("host_iroh_reach", Replay::Unsafe),
    ("ssh_hosts", Replay::Unsafe),
    // Reads this machine's name, the links' states in memory, and hosts.toml.
    ("hosts", Replay::Safe),
    #[cfg(feature = "desktop-test")]
    ("test_delivery_acknowledgement", Replay::Unsafe),
    #[cfg(feature = "desktop-test")]
    ("test_restart", Replay::Unsafe),
    #[cfg(feature = "desktop-test")]
    ("test_patch_thread", Replay::Unsafe),
    // Lists the sound files of the system's sound folder.
    ("sounds", Replay::Safe),
    ("delete_local_history", Replay::Unsafe),
    ("full_reset", Replay::Unsafe),
    ("delete_local_history_status", Replay::Unsafe),
    ("delete_local_history_retry", Replay::Unsafe),
    ("phones", Replay::Unsafe),
    ("phone_addresses", Replay::Unsafe),
    ("phone_pair", Replay::Unsafe),
    ("phone_pair_state", Replay::Unsafe),
    ("phone_pair_cancel", Replay::Unsafe),
    ("phone_rest", Replay::Unsafe),
    ("phone_revoke", Replay::Unsafe),
    ("phone_reset", Replay::Unsafe),
    ("phone_allow", Replay::Unsafe),
    ("phone_deny", Replay::Unsafe),
    ("phone_rename", Replay::Unsafe),
    ("phone_unpair_all", Replay::Unsafe),
    ("phone_notice_dismiss", Replay::Unsafe),
    ("phone_migrate", Replay::Unsafe),
    ("daily", Replay::Unsafe),
    ("daily_file_text", Replay::Unsafe),
    ("daily_moments", Replay::Unsafe),
    ("state", Replay::Unsafe),
    ("request_status", Replay::Unsafe),
    // Only reads what waits in a thread and the work it handed out.
    ("waiting", Replay::Safe),
    ("request_outcomes", Replay::Unsafe),
    ("search_threads", Replay::Safe),
    ("context", Replay::Safe),
    ("tool_output", Replay::Safe),
    // Reads which host a thread lives on, from the replicas map or the
    // store's reader, and writes nothing. A message's or an answer's send
    // asks it first, so refusing it after a restart as "may have run" would
    // fail a send that never started.
    ("thread_host", Replay::Safe),
    ("history", Replay::Unsafe),
    ("team.shares.list", Replay::Safe),
    ("team.share.upsert", Replay::Unsafe),
    ("team.share.revoke", Replay::Unsafe),
    ("team.share.pause_writes", Replay::Unsafe),
    ("team.thread.set_local_only", Replay::Unsafe),
    ("team.metrics", Replay::Safe),
    ("team.directory.status", Replay::Safe),
    ("team.directory.sync", Replay::Unsafe),
    ("team.directory.set_enabled", Replay::Unsafe),
];

/// Backend method `method`'s `Replay`; `None` for a name that is no method.
fn backend_replay(method: &str) -> Option<Replay> {
    BACKEND_REPLAY
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, replay)| *replay)
}

/// The parameters of each backend operation that takes a fixed set of them.
/// A call naming any other is refused before the operation runs, so a
/// misspelt one (`fresh` for `models`'s `refresh`) fails rather than being
/// ignored. An operation whose parameters a type of its own reads (`state`,
/// `search_threads`, `context`, `daily`, the phone and host operations that
/// take a request) is not listed: that type answers for them.
pub(crate) const PARAMETERS: &[(&str, &[&str])] = &[
    ("dismiss_welcome", &[]),
    ("welcome_connectivity", &[]),
    ("models", &["refresh", "provider", "host", "threadId"]),
    ("github_cli_status", &["host"]),
    ("list_dir", &["path"]),
    ("model_route", &["model", "host"]),
    ("model_availability", &["model", "host"]),
    ("provider_presets", &[]),
    ("provider_offer", &["preset"]),
    ("sign_in_status", &["account"]),
    ("sign_in_relay_begin", &["account", "port"]),
    ("sign_in_relay_finish", &["account", "state", "code", "iss"]),
    ("sign_in_code_begin", &["account", "keepDefault"]),
    ("sign_in_code_finish", &["account", "code"]),
    ("sign_in_default", &["account", "model"]),
    ("sign_in_relay_fail", &["account", "state", "error"]),
    ("sign_in_cancel", &["account", "state"]),
    ("sign_in_sign_out", &["account", "moveThreads"]),
    ("provider_limits", &["chatgpt"]),
    ("provider_billing", &[]),
    ("refresh_provider_billing", &[]),
    (
        "provider_billing_checkout_subscription",
        &["account", "signIn", "planId"],
    ),
    (
        "provider_billing_change_subscription",
        &[
            "account",
            "signIn",
            "planId",
            "expectedUnitAmountCents",
            "expectedBillingInterval",
            "expectedQuantity",
        ],
    ),
    (
        "provider_billing_checkout_topup",
        &["account", "signIn", "amountCents"],
    ),
    ("provider_billing_portal", &["account", "signIn"]),
    (
        "provider_billing_set_spend_limit",
        &["account", "signIn", "monthlyLimitMicroUsd"],
    ),
    ("provider_billing_auto_reload_setup", &["account", "signIn"]),
    (
        "provider_billing_set_auto_reload",
        &[
            "account",
            "signIn",
            "enabled",
            "thresholdMicroUsd",
            "reloadAmountMicroUsd",
            "monthlyLimitMicroUsd",
            "consentAccepted",
            "chargeImmediately",
            "revision",
        ],
    ),
    (
        "provider_billing_request_refund",
        &["account", "signIn", "requestedMicroUsd", "note"],
    ),
    ("provider_wallets", &[]),
    ("refresh_provider_wallets", &[]),
    (
        "top_up_provider_wallet_saved_card",
        &["account", "amountCents", "requestId"],
    ),
    ("poll_provider_wallet_saved_card", &["account", "paymentId"]),
    (
        "create_provider_wallet_checkout",
        &["account", "amountCents"],
    ),
    (
        "overflow_thread_to_wallet",
        &["threadId", "model", "providerId"],
    ),
    ("ensure_wallet_preset", &["preset"]),
    ("ensure_sign_in", &["account"]),
    ("provider_sharing", &[]),
    (
        "provider_sharing_set",
        &[
            "account", "signIn", "enabled", "version", "epoch", "subject",
        ],
    ),
    ("provider_referral", &[]),
    ("provider_referral_claim", &["account", "signIn", "code"]),
    ("worktree_directory", &[]),
    ("process_memory", &["host"]),
    ("extension_metadata", &[]),
    ("worktree_cleanup_report", &[]),
    ("worktree_cleanup_run", &[]),
    ("chatgpt_status", &[]),
    ("chatgpt_resets", &[]),
    ("chatgpt_use_reset", &["choice"]),
    ("chatgpt_relay_begin", &[]),
    ("chatgpt_relay_finish", &["state", "code"]),
    ("chatgpt_relay_fail", &["state", "error"]),
    ("chatgpt_cancel", &[]),
    ("chatgpt_sign_out", &[]),
    ("chatgpt_retry", &[]),
    ("web_search", &[]),
    ("web_search_set_key", &["key"]),
    ("web_search_remove_key", &[]),
    ("open_external", &["path", "cwd", "host"]),
    ("open_image", &["path", "cwd", "host"]),
    ("open_project", &["path"]),
    ("reconnect_host", &["host"]),
    ("set_default_host", &["host"]),
    ("remove_host", &["host"]),
    ("host_check", &["host", "id"]),
    ("host_install", &["host", "id"]),
    ("host_install_cancel", &["host", "id"]),
    ("host_iroh_status", &[]),
    (
        "host_iroh_allow",
        &["endpoint", "name", "native", "linkHost"],
    ),
    ("host_iroh_disallow", &["endpoint"]),
    (
        "host_iroh_enable",
        &["host", "endpoint", "relays", "addrs", "fallbackSsh"],
    ),
    ("host_iroh_disable", &["host"]),
    ("host_iroh_probe", &["endpoint", "relays", "addrs", "host"]),
    ("host_iroh_reach", &["host"]),
    ("ssh_hosts", &[]),
    ("hosts", &[]),
    ("sounds", &[]),
    ("delete_local_history", &["id"]),
    ("full_reset", &["id"]),
    ("delete_local_history_status", &[]),
    ("delete_local_history_retry", &[]),
    ("request_status", &["threadId", "requestId"]),
    ("waiting", &["threadId"]),
    ("request_outcomes", &["threadId", "ids"]),
    ("thread_host", &["threadId"]),
    ("history", &["threadId"]),
    ("tool_output", &["threadId", "itemId"]),
];

/// Refuses a call to an operation `PARAMETERS` lists that names a
/// parameter the operation does not take, naming the ones it does. Public
/// so a client's tests hold what it sends to what the daemon takes.
pub fn check_parameters(method: &str, params: &Value) -> Result<()> {
    let Some((_, accepted)) = PARAMETERS.iter().find(|(name, _)| *name == method) else {
        return Ok(());
    };
    let unknown: Vec<&str> = match params {
        Value::Null => return Ok(()),
        Value::Object(params) => params
            .keys()
            .map(String::as_str)
            .filter(|name| !accepted.contains(name))
            .collect(),
        other => bail!("{method} takes named parameters, not {other}"),
    };
    if unknown.is_empty() {
        return Ok(());
    }
    let takes = if accepted.is_empty() {
        "takes no parameters".to_owned()
    } else {
        format!("takes {}", accepted.join(", "))
    };
    bail!("{method} {takes}; it does not take {}", unknown.join(", "))
}

/// The linked host whose models a `models`, `model_route` or
/// `model_availability` call asks about (`link::HOST_MODELS`): the one its
/// `host` names, unless that is none or this daemon, whose own models it
/// asks about then.
fn model_host(core: &Core, params: &Value) -> Option<String> {
    params["host"]
        .as_str()
        .filter(|host| !host.is_empty() && *host != core.state.host)
        .map(str::to_owned)
}

/// Refuses `method` if no table declares it (`BACKEND_REPLAY`), before
/// anything runs it.
fn declared_backend(method: &str) -> Result<()> {
    if backend_replay(method).is_some() {
        return Ok(());
    }
    Err(refuse_undeclared(
        "backend method",
        method,
        format!("Unknown backend operation: {method}"),
    ))
}

/// Refuses a call to forward to another host that names a backend method
/// or workflow operation no table declares, as the dispatcher here would:
/// this daemon forwards only calls it knows, whose replay it declares, so
/// none it would refuse runs anywhere for its caller.
fn forwardable(request: &Request) -> Result<()> {
    match request {
        Request::Backend { method, .. } => declared_backend(method),
        Request::Workflow { operation, .. } => {
            crate::workflow::declared(operation)?;
            if crate::artifact_shares::is_share_workflow_op(operation)
                && !crate::artifact_shares::is_peer_share_workflow_op(operation)
            {
                bail!("Not available on this host");
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The backend methods a linked peer daemon (`Actor::Peer(_)`) may call:
/// strictly the read-only queries a hub forwards to a peer (`routed_to`,
/// `peers::backend`, `peers::search`). Every other backend method requires
/// `Actor::User`, and every other non-user actor may call no backend method.
pub(crate) const PEER_BACKEND_ALLOWLIST: &[&str] = &[
    "github_cli_status",
    "models",
    "list_dir",
    "model_route",
    "model_availability",
    "process_memory",
    "request_status",
    "waiting",
    "request_outcomes",
    "search_threads",
    "context",
    "history",
    "tool_output",
];

/// What Settings shows of web search: the user's own key, and the search
/// each signed-in account has now.
async fn web_search_status(core: &Core) -> Value {
    let presets = crate::provider::presets();
    crate::account_search::refresh_for_settings(core, presets).await;
    let settings = core.state.config.lock().web_search.clone();
    let mut status = core.state.web_search.status(&settings);
    status["accounts"] = json!(crate::account_search::statuses(core, presets));
    status
}

fn authorize_backend(actor: &Actor, method: &str) -> Result<()> {
    match actor {
        Actor::User => Ok(()),
        Actor::Peer(_) if PEER_BACKEND_ALLOWLIST.contains(&method) => Ok(()),
        _ => {
            if method.starts_with("web_search_") {
                bail!("Only this computer's user may change its web search key");
            }
            if method.starts_with("linked_sign_in") {
                bail!("Only this computer's user may sign its linked hosts in or out");
            }
            if crate::host_install::METHODS.contains(&method) {
                bail!("Only this computer's user may install River Pilot on its hosts");
            }
            if crate::iroh_hosts::METHODS.contains(&method) {
                bail!("Only this computer's user may manage Iroh host links");
            }
            if crate::team_sharing::rpcs::is_rpc_method(method) {
                bail!("Only this computer's user may manage team sharing");
            }
            if method == "provider_limits" {
                bail!("Only this computer's user may see its providers' usage limits");
            }
            if matches!(
                method,
                "provider_billing"
                    | "refresh_provider_billing"
                    | "provider_billing_checkout_subscription"
                    | "provider_billing_change_subscription"
                    | "provider_billing_checkout_topup"
                    | "provider_billing_portal"
            ) || crate::provider_billing_controls::METHODS.contains(&method)
            {
                bail!(
                    "Only this computer's user may view or manage its providers' plans and billing"
                );
            }
            if matches!(
                method,
                "provider_wallets"
                    | "refresh_provider_wallets"
                    | "top_up_provider_wallet_saved_card"
                    | "poll_provider_wallet_saved_card"
                    | "create_provider_wallet_checkout"
                    | "overflow_thread_to_wallet"
                    | "ensure_wallet_preset"
            ) {
                bail!(
                    "Only this computer's user may manage its providers' wallets or credit overflow"
                );
            }
            if method.starts_with("provider_sharing") {
                bail!(
                    "Only this computer's user may see or answer what its providers ask it to share"
                );
            }
            if method.starts_with("provider_referral") {
                bail!("Only this computer's user may see its providers' invites or enter a code");
            }
            if method.starts_with("delete_local_history") || method == "full_reset" {
                bail!("Only this computer's user may delete its history");
            }
            if method == "check_provider" {
                bail!("Only this computer's user may check a provider, as only they may add one");
            }
            bail!(
                "Only this computer's user may call backend method {method} ({} is not permitted)",
                actor.describe()
            );
        }
    }
}

#[cfg(any(test, not(feature = "desktop-test")))]
pub(crate) fn reject_rpc_host_command(command: &[String]) -> Result<()> {
    if !command.is_empty() {
        bail!("Custom host commands cannot be configured over RPC; edit hosts.toml directly");
    }
    Ok(())
}

/// Answers backend method `method` for `actor`: the one function that
/// does, whatever path the call came by. A method no table declares is
/// refused here before anything else (`refuse_undeclared`); then only
/// `Actor::User` (or `Actor::Peer(_)` for methods in `PEER_BACKEND_ALLOWLIST`)
/// may proceed.
pub(crate) fn precheck_peer_act(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    action: &crate::action::Action,
) -> Result<Vec<String>> {
    if !matches!(actor, Actor::Peer(_)) {
        return Ok(Vec::new());
    }
    let mut tracked_ids = Vec::new();
    let reader = core.state.reader.lock();
    let _snapshot = reader
        .conn
        .is_autocommit()
        .then(|| reader.conn.unchecked_transaction())
        .transpose()?;
    if let Some(tid) = action.thread_id() {
        if let Some(target) = reader.find_thread(tid)? {
            policy.require_thread_flags(actor, &target.flags)?;
        }
        tracked_ids.push(tid.to_owned());
    }
    match action {
        crate::action::Action::SetParent { parent, .. } => {
            if let Some(target) = reader.find_thread(parent)? {
                policy.require_thread_flags(actor, &target.flags)?;
            }
            tracked_ids.push(parent.clone());
        }
        crate::action::Action::CreateWarp { threads, .. } => {
            for tid in threads {
                if let Some(target) = reader.find_thread(tid)? {
                    policy.require_thread_flags(actor, &target.flags)?;
                }
                tracked_ids.push(tid.clone());
            }
        }
        crate::action::Action::DeleteWarp { warp }
        | crate::action::Action::MoveWarp { warp, .. } => {
            if let Ok(resolved) = reader.resolve_warp(warp) {
                for member in reader.members_of(&[resolved.id.as_str()])? {
                    policy.require_thread_flags(actor, &member.flags)?;
                    tracked_ids.push(member.id);
                }
            }
        }
        _ => {}
    }
    Ok(tracked_ids)
}

pub(crate) fn sanitize_peer_thread_reply(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    flag_seq_before: u64,
    tracked_ids: &[String],
    check_root_id: bool,
    reply: &mut Value,
) -> Result<HashSet<String>> {
    let (mut withheld, non_owned) = {
        let reader = core.state.reader.lock();
        let threads = reader.threads()?;
        let mut withheld = HashSet::new();
        let mut non_owned = HashSet::new();
        for t in threads {
            if !reader.owns(&t) {
                non_owned.insert(t.id.clone());
            }
            if policy.require_thread_flags(actor, &t.flags).is_err() {
                withheld.insert(t.id);
            }
        }
        (withheld, non_owned)
    };
    withheld.extend(crate::store::threads_flagged_since(
        &core.state.host,
        flag_seq_before,
        |flags| policy.require_thread_flags(actor, flags).is_err(),
    ));

    let flags_unsupported = |val: &Value| -> bool {
        for field in [&val["flags"], &val["thread"]["flags"], &val["threadFlags"]] {
            let Some(arr) = field.as_array() else {
                continue;
            };
            let flags: BTreeSet<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            if !flags.is_empty() && policy.require_thread_flags(actor, &flags).is_err() {
                return true;
            }
        }
        false
    };
    let entry_allowed = |entry: &Value| -> bool {
        if flags_unsupported(entry) {
            return false;
        }
        for id in [
            entry["id"].as_str(),
            entry["threadId"].as_str(),
            entry["thread"].as_str(),
            entry["thread"]["id"].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            if withheld.contains(id) {
                return false;
            }
        }
        true
    };

    for tid in tracked_ids {
        if withheld.contains(tid) {
            bail!("Peer does not support all flags on thread {tid}");
        }
    }

    match reply {
        Value::Array(arr) => {
            arr.retain(entry_allowed);
        }
        Value::Object(_) => {
            if flags_unsupported(reply) {
                bail!("Peer does not support all flags on target thread");
            }
            if check_root_id
                && (reply.get("status").is_some()
                    || reply.get("placement").is_some()
                    || reply.get("cwd").is_some())
                && let Some(id) = reply["id"].as_str()
                && withheld.contains(id)
            {
                bail!("Peer does not support all flags on thread {id}");
            }
            if let Some(id) = reply["thread"]
                .as_str()
                .or_else(|| reply["thread"]["id"].as_str())
                && withheld.contains(id)
            {
                bail!("Peer does not support all flags on thread {id}");
            }
            for key in ["threads", "unwarped", "moved", "reordered", "members"] {
                if let Some(arr) = reply.get_mut(key).and_then(Value::as_array_mut) {
                    arr.retain(entry_allowed);
                }
            }
            if let Some(warps) = reply.get_mut("warps").and_then(Value::as_array_mut) {
                for warp in warps {
                    if let Some(arr) = warp.get_mut("threads").and_then(Value::as_array_mut) {
                        arr.retain(entry_allowed);
                    }
                }
            }
            if let Some(events) = reply.get_mut("events").and_then(Value::as_array_mut) {
                events.retain(|ev| ev["from"].as_str().is_none_or(|id| !withheld.contains(id)));
            }
        }
        _ => {}
    }

    Ok(non_owned)
}

#[cfg(test)]
pub(crate) async fn backend(
    core: &Core,
    actor: &Actor,
    method: &str,
    params: Value,
) -> Result<Value> {
    backend_for_session(core, actor, &CallPolicy::default(), false, method, params).await
}

async fn backend_for_session(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    shared_client: bool,
    method: &str,
    params: Value,
) -> Result<Value> {
    declared_backend(method)?;
    authorize_backend(actor, method)?;
    // Reached only if the gate let an undeclared name through
    // (`replay_tests`): one shape a method could be answered by.
    #[cfg(test)]
    if matches!(method, "review_guarded_one" | "review_guarded_two") {
        return Ok(json!("dispatched"));
    }
    if method == "check_provider" {
        // A check sends a key to the address the caller names: only an
        // actor that may save a provider may check one, by the very rule
        // that lets it save one.
        if !crate::app::may_check_provider(actor) {
            bail!("Only this computer's user may check a provider, as only they may add one");
        }
        let config = core.state.config.lock().clone();
        return crate::app::check_provider(
            &config,
            &core.state.catalog,
            params["provider"].clone(),
        )
        .await;
    }
    backend_method(core, actor, policy, shared_client, method, params).await
}

/// The arms of `backend`, past its gate and its checks of who may call:
/// called by `backend_for_session` alone.
async fn backend_method(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    shared_client: bool,
    method: &str,
    params: Value,
) -> Result<Value> {
    // Reached only if the gate let an undeclared name through (`replay_tests`).
    #[cfg(test)]
    if method == "review_early_operation" {
        return Ok(json!("dispatched"));
    }
    check_parameters(method, &params)?;
    let state = &core.state;
    match method {
        "dismiss_welcome" => {
            // First run never writes a recommendation over the user's model.
            state.store.lock().dismiss_welcome()?;
            Ok(json!({}))
        }
        "welcome_connectivity" => crate::providers::check_connection(core).await.inspect_err(
            |error| {
                tracing::warn!(error = %format!("{error:#}"), "welcome connection check failed");
            },
        ),
        "github_cli_status" => {
            ensure!(
                !shared_client
                    && !state.peers.is_shared()
                    && !state.config.lock().shared_daemon.enabled,
                "GitHub status is private to personal computers"
            );
            if let Actor::Peer(peer) = actor {
                ensure!(
                    !crate::peers::is_shared_host(core, peer),
                    "GitHub status is not available on shared links"
                );
            }
            if let Some(host) = model_host(core, &params) {
                ensure!(
                    *actor == Actor::User && !crate::peers::is_shared_host(core, &host),
                    "Only this computer’s user may check a personal linked host"
                );
                let status =
                    crate::peers::backend(core, &host, crate::github_cli::METHOD, method, params)
                        .await?;
                // The remedy may have changed while this link was offline.
                crate::github_cli::peer_health(core, &host, &status["state"], false);
                return Ok(status);
            }
            crate::github_cli::read(core).await
        }
        "models" => {
            if let Some(host) = model_host(core, &params) {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may query models on another linked host"
                );
                return crate::peers::backend(
                    core,
                    &host,
                    crate::link::REFRESH_MODELS,
                    method,
                    params,
                )
                .await;
            }
            let config = state.config.lock().clone();
            let list = if let Some(provider) = params["provider"].as_str() {
                crate::app::recheck_provider(&config, &state.catalog, provider).await?
            } else {
                let fresh = params["refresh"].as_bool().unwrap_or(false);
                crate::app::picker_models(&config, &state.catalog, fresh).await?
            };
            if matches!(actor, Actor::Peer(_)) {
                return Ok(crate::remote_control::phone_models(&config, list));
            }
            Ok(list)
        }
        "list_dir" => {
            if core.state.config.lock().shared_daemon.enabled && !matches!(actor, Actor::User) {
                bail!("Directory listing is not available on a shared daemon");
            }
            match actor {
                Actor::Peer(host) => list_dir_for_peer(core, actor, host, params).await,
                _ => crate::remote_control::list_dir_local(core, params).await,
            }
        }
        "model_route" => {
            if let Some(host) = model_host(core, &params) {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may query models on another linked host"
                );
                return crate::peers::backend(
                    core,
                    &host,
                    crate::link::REFRESH_MODELS,
                    method,
                    params,
                )
                .await;
            }
            let config = state.config.lock().clone();
            let model = params["model"].as_str().unwrap_or(&config.default_model);
            crate::providers::route(state, model)
                .await
                .map(|route| route.description(&state.config.lock().providers))
        }
        "model_availability" => {
            if let Some(host) = model_host(core, &params) {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may query models on another linked host"
                );
                return crate::peers::backend(
                    core,
                    &host,
                    crate::link::MODEL_AVAILABILITY,
                    method,
                    params,
                )
                .await;
            }
            let config = state.config.lock().clone();
            let model = params["model"]
                .as_str()
                .context("model_availability names a model")?;
            Ok(crate::providers::availability(&state.catalog, &config, model).await)
        }
        "provider_presets" => {
            crate::provider::presets_answer(crate::provider::presets(), crate::provider::env_set)
        }
        "provider_offer" => {
            let preset = params["preset"]
                .as_str()
                .context("provider_offer names its preset")?;
            crate::launch_offer::answer(preset).await
        }
        "linked_sign_ins" => Ok(crate::linked_sign_in::summary(core)),
        "linked_sign_in_offer" | "linked_sign_in_release" => {
            let host = params["host"]
                .as_str()
                .context("A linked sign-in call names its host")?;
            let account = account(&params)?;
            if method == "linked_sign_in_offer" {
                crate::linked_sign_in::offer(core, host, account, true).await?;
            } else {
                crate::linked_sign_in::release(core, host, account).await?;
            }
            Ok(crate::linked_sign_in::summary(core))
        }
        "sign_in_status" => Ok(serde_json::to_value(
            state.sign_ins.status(account(&params)?)?,
        )?),
        "sign_in_relay_begin" => {
            let port = params["port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .context("sign_in_relay_begin takes the desktop's port")?;
            let session = state.sign_ins.get(account(&params)?)?;
            Ok(json!(session.begin_relayed(port).await?))
        }
        "sign_in_relay_finish" => {
            let attempt = params["state"]
                .as_str()
                .context("sign_in_relay_finish takes the sign-in state")?;
            let code = params["code"]
                .as_str()
                .context("sign_in_relay_finish takes the authorization code")?;
            let callback = crate::loopback::Callback {
                code: code.to_owned(),
                iss: params["iss"].as_str().map(str::to_owned),
            };
            state
                .sign_ins
                .get(account(&params)?)?
                .finish_relayed(attempt, callback)?;
            Ok(json!({}))
        }
        "sign_in_code_begin" => {
            let presets = crate::provider::presets();
            let keep = params["keepDefault"] == true;
            let page = crate::oauth::begin_code(core, presets, account(&params)?, keep).await?;
            Ok(json!(page))
        }
        "sign_in_default" => {
            let account = account(&params)?;
            Box::pin(crate::oauth::default_beside(
                core,
                account,
                params.get("model"),
            ))
            .await
        }
        "sign_in_code_finish" => {
            let code = params["code"]
                .as_str()
                .context("sign_in_code_finish takes the code the sign-in page showed")?;
            state.sign_ins.finish_code(account(&params)?, code)?;
            Ok(json!({}))
        }
        "sign_in_relay_fail" => {
            let attempt = params["state"]
                .as_str()
                .context("sign_in_relay_fail takes the sign-in state")?;
            let error = params["error"]
                .as_str()
                .context("sign_in_relay_fail takes the error")?;
            state
                .sign_ins
                .get(account(&params)?)?
                .fail_relayed(attempt, error);
            Ok(json!({}))
        }
        "sign_in_cancel" => {
            let attempt = params["state"].as_str();
            state.sign_ins.cancel(account(&params)?, attempt)?;
            Ok(json!({}))
        }
        "sign_in_sign_out" => {
            let account = account(&params)?;
            if params["moveThreads"] == true {
                return Box::pin(crate::oauth::sign_out(core, account)).await;
            }
            state.sign_ins.get(account)?.sign_out().await?;
            Ok(json!({}))
        }
        "provider_limits" => {
            #[cfg(river_pilot_chatgpt_sign_in)]
            if let Some(mode) = params.get("chatgpt") {
                let force = match mode.as_str() {
                    Some("read") => false,
                    Some("refresh") => true,
                    _ => bail!("Invalid ChatGPT usage mode"),
                };
                return Ok(json!(
                    crate::provider_limits::read_with_chatgpt(core, force).await
                ));
            }
            Ok(json!(crate::provider_limits::read_all(core).await))
        }
        "provider_billing" => Ok(json!(crate::provider_billing::read_all(core).await)),
        "refresh_provider_billing" => Ok(json!(crate::provider_billing::refresh_all(core).await)),
        "provider_billing_checkout_subscription" => Ok(json!(
            crate::provider_billing::checkout_subscription(
                core,
                account(&params)?,
                params["signIn"].as_u64().context("takes signIn")?,
                params["planId"].as_str().context("takes planId")?,
            )
            .await?
        )),
        "provider_billing_change_subscription" => Ok(json!(
            crate::provider_billing::change_subscription(
                core,
                account(&params)?,
                params["signIn"].as_u64().context("takes signIn")?,
                params["planId"].as_str().context("takes planId")?,
                params["expectedUnitAmountCents"]
                    .as_i64()
                    .context("takes expectedUnitAmountCents")?,
                params["expectedBillingInterval"]
                    .as_str()
                    .context("takes expectedBillingInterval")?,
                params["expectedQuantity"]
                    .as_u64()
                    .context("takes expectedQuantity")?,
            )
            .await?
        )),
        "provider_billing_checkout_topup" => Ok(json!(
            crate::provider_billing::checkout_topup(
                core,
                account(&params)?,
                params["signIn"].as_u64().context("takes signIn")?,
                params["amountCents"]
                    .as_u64()
                    .context("takes amountCents")?,
            )
            .await?
        )),
        "provider_billing_portal" => Ok(json!(
            crate::provider_billing::create_portal(
                core,
                account(&params)?,
                params["signIn"].as_u64().context("takes signIn")?,
            )
            .await?
        )),
        _ if crate::provider_billing_controls::METHODS.contains(&method) => {
            crate::provider_billing_controls::call(core, method, account(&params)?, &params).await
        }
        "provider_wallets" => Ok(json!(crate::provider_wallet::read_all(core).await)),
        "refresh_provider_wallets" => Ok(json!(crate::provider_wallet::refresh_all(core).await)),
        "top_up_provider_wallet_saved_card" => {
            let amount_cents = params["amountCents"]
                .as_u64()
                .context("top_up_provider_wallet_saved_card takes amountCents")?;
            let request_id = params["requestId"]
                .as_str()
                .context("top_up_provider_wallet_saved_card takes requestId")?;
            Ok(json!(
                crate::provider_wallet::top_up_saved_card(
                    core,
                    account(&params)?,
                    amount_cents,
                    request_id,
                )
                .await?
            ))
        }
        "poll_provider_wallet_saved_card" => {
            let payment_id = params["paymentId"]
                .as_str()
                .context("poll_provider_wallet_saved_card takes paymentId")?;
            Ok(json!(
                crate::provider_wallet::poll_saved_card_topup(core, account(&params)?, payment_id,)
                    .await?
            ))
        }
        "create_provider_wallet_checkout" => {
            let amount_cents = params["amountCents"]
                .as_u64()
                .context("create_provider_wallet_checkout takes amountCents")?;
            Ok(json!(
                crate::provider_wallet::create_top_up_checkout(
                    core,
                    account(&params)?,
                    amount_cents,
                )
                .await?
            ))
        }
        "overflow_thread_to_wallet" => {
            let thread_id = params["threadId"]
                .as_str()
                .context("overflow_thread_to_wallet takes threadId")?;
            let model = params["model"].as_str();
            let provider_id = params["providerId"].as_str();
            crate::providers::overflow_thread_to_wallet(core, thread_id, model, provider_id).await
        }
        "ensure_wallet_preset" => {
            let preset = params["preset"]
                .as_str()
                .context("ensure_wallet_preset takes preset")?;
            crate::providers::ensure_wallet_preset(core, preset).await
        }
        "ensure_sign_in" => {
            let account = params["account"]
                .as_str()
                .context("ensure_sign_in takes account")?;
            crate::providers::ensure_sign_in(core, account).await
        }
        "provider_sharing" => Ok(json!(crate::sharing::offers(core).await)),
        "provider_sharing_set" => {
            let enabled = params["enabled"]
                .as_bool()
                .context("provider_sharing_set takes whether sharing is on")?;
            let shown = crate::sharing::Shown {
                sign_in: params["signIn"]
                    .as_u64()
                    .context("provider_sharing_set takes the sign-in the answer was shown for")?,
                version: params["version"].clone(),
                epoch: params["epoch"].as_str().map(str::to_owned),
                subject: params["subject"].as_str().map(str::to_owned),
            };
            let answered = crate::sharing::set(core, account(&params)?, enabled, shown).await;
            // The service may offer its search only to accounts that share.
            state.account_search.ask_now();
            answered
        }
        "provider_referral" => Ok(json!(crate::provider_referral::read_all(core).await)),
        "provider_referral_claim" => {
            let sign_in = params["signIn"]
                .as_u64()
                .context("provider_referral_claim takes the sign-in the invite was shown for")?;
            let code = params["code"]
                .as_str()
                .context("provider_referral_claim takes the code")?;
            crate::provider_referral::claim(core, account(&params)?, sign_in, code).await
        }
        "worktree_directory" => crate::config::managed_worktree_directory().map(|path| json!(path)),
        "process_memory" => {
            if let Some(host) = params["host"].as_str().map(str::to_owned) {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may query process memory on another linked host"
                );
                return crate::peers::backend(
                    core,
                    &host,
                    crate::link::PROCESS_MEMORY,
                    method,
                    params,
                )
                .await;
            }
            Ok(serde_json::to_value(crate::process::memory()?)?)
        }
        "worktree_cleanup_report" => Ok(json!(crate::worktree_cleanup::last_report(core)?)),
        "worktree_cleanup_run" => {
            crate::worktree_cleanup::run_now(core)?;
            Ok(json!({}))
        }
        "extension_metadata" => Ok(serde_json::to_value(crate::modules::ui_metadata())?),
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_status" => Ok(serde_json::to_value(state.chatgpt.status())?),
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_resets" => Ok(json!(state.chatgpt.saved_resets().await?)),
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_use_reset" => Ok(json!(
            state
                .chatgpt
                .use_reset(params["choice"].as_str().context("takes choice")?)
                .await?
        )),
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_relay_begin" => Ok(json!(state.chatgpt.begin_relayed().await?)),
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_relay_finish" => {
            let attempt = params["state"]
                .as_str()
                .context("chatgpt_relay_finish takes the sign-in state")?;
            let code = params["code"]
                .as_str()
                .context("chatgpt_relay_finish takes the authorization code")?;
            state.chatgpt.finish_relayed(attempt, code.to_owned())?;
            Ok(json!({}))
        }
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_relay_fail" => {
            let attempt = params["state"]
                .as_str()
                .context("chatgpt_relay_fail takes the sign-in state")?;
            let error = params["error"]
                .as_str()
                .context("chatgpt_relay_fail takes the error")?;
            state.chatgpt.fail_relayed(attempt, error);
            Ok(json!({}))
        }
        "web_search" => Ok(web_search_status(core).await),
        "web_search_set_key" => {
            let key = params["key"]
                .as_str()
                .context("web_search_set_key takes the key")?;
            state.web_search.set_key(key)?;
            Ok(web_search_status(core).await)
        }
        "web_search_remove_key" => {
            state.web_search.remove_key()?;
            Ok(web_search_status(core).await)
        }
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_cancel" => {
            state.chatgpt.cancel();
            Ok(json!({}))
        }
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_sign_out" => {
            state.chatgpt.sign_out().await?;
            Ok(json!({}))
        }
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_retry" => {
            state.chatgpt.try_recover(true).await?;
            Ok(serde_json::to_value(state.chatgpt.status())?)
        }
        "open_external" | "open_image" => {
            let path = params["path"].as_str().context("A path is required")?;
            let cwd = params["cwd"].as_str().context("A cwd is required")?;
            if let Some(host) = params["host"].as_str().filter(|host| !host.is_empty()) {
                let name = state
                    .peers
                    .get(host)
                    .map(|peer| peer.name.clone())
                    .unwrap_or_else(|| host.to_owned());
                bail!("{path} is on {name}; this machine has no app to open it with");
            }
            crate::legacy::reject_remote_cwd(cwd)?;
            if method == "open_image" {
                crate::files::open_image(&*core.platform, path, cwd)?;
            } else {
                crate::files::open_external(&*core.platform, path, cwd)?;
            }
            Ok(json!({}))
        }
        "open_project" => {
            let path = params["path"].as_str().context("A path is required")?;
            let project = crate::project::root(&crate::machine::Machine, path).await?;
            let threads = {
                let store = state.store.lock();
                crate::project::threads_in(&store, &project)?
            };
            *state.launch_project.lock() = Some(project.clone());
            *state.launch_threads.lock() = Some(threads.clone());
            core.emit(
                "river-pilot-open-project",
                json!({"project": project, "threads": threads}),
            )?;
            Ok(json!({}))
        }
        "reconnect_host" => {
            let name = params["host"].as_str().context("A host is required")?;
            if crate::peers::reconnect_host(core, name)? {
                crate::peers::emit_hosts(core);
            }
            Ok(json!({}))
        }
        "set_default_host" => {
            let name = params["host"].as_str().unwrap_or_default();
            let hosts = crate::config::Hosts::update(|hosts| {
                hosts.default_host = name.to_owned();
                Ok((true, hosts.clone()))
            })?;
            crate::peers::emit_hosts(core);
            Ok(json!(hosts))
        }
        "add_host" => {
            let mut host: crate::config::Host = serde_json::from_value(params)?;
            #[cfg(not(feature = "desktop-test"))]
            reject_rpc_host_command(&host.command)?;
            let hosts = crate::config::with_apply_lock(|| -> Result<crate::config::Hosts> {
                if state.config.lock().shared_daemon.enabled {
                    bail!("This daemon is in shared mode; outbound host links are disabled.");
                }
                if crate::warp_budgets::has_active_budgets(core) {
                    bail!("{}", crate::warp_budgets::ERR_REMOVE_BUDGETS_TO_LINK);
                }
                // A host remembered as a shared daemon stays one; read before
                // the hosts' files are held, never under that hold.
                let remembered = state.store.lock().remembered_shared_by_name(&host.name)?;
                let (hosts, host) = crate::config::Hosts::update(|hosts| {
                    host.shared =
                        remembered || hosts.host(&host.name).is_some_and(|known| known.shared);
                    hosts.hosts.retain(|known| known.name != host.name);
                    hosts.hosts.push(host.clone());
                    Ok((true, (hosts.clone(), host)))
                })?;
                crate::peers::dial_host_locked(core, &host)?;
                Ok(hosts)
            })?;
            crate::peers::emit_hosts(core);
            Ok(json!(hosts))
        }
        "remove_host" => {
            let name = params["host"].as_str().context("A host is required")?;
            let hosts = crate::peers::remove_host(core, name)?;
            crate::iroh_hosts::remove_dial_on_host_removal(core, name);
            crate::peers::emit_hosts(core);
            Ok(json!(hosts))
        }
        "host_check" | "host_install" | "host_install_cancel" => {
            crate::host_install::backend(core, method, &params).await
        }
        "host_iroh_status" | "host_iroh_allow" | "host_iroh_disallow" | "host_iroh_enable"
        | "host_iroh_disable" | "host_iroh_probe" | "host_iroh_reach" => {
            crate::iroh_hosts::backend(core, method, &params).await
        }
        method if crate::team_sharing::rpcs::is_rpc_method(method) => {
            crate::team_sharing::rpcs::handle(core, actor, shared_client, method, params).await
        }
        "ssh_hosts" => Ok(json!({"hosts": crate::ssh_config::hosts().unwrap_or_default()})),
        "hosts" => {
            let mut self_info = json!({
                "id": state.host,
                "name": crate::remote_control::computer_name(),
                "shared": state.config.lock().shared_daemon.enabled,
                "os": std::env::consts::OS,
            });
            if let Some(home) = crate::machine::home_dir() {
                self_info["home"] = json!(home);
            }
            let mut response = json!({
                "self": self_info,
                "hosts": state.peers.summary(),
                "config": crate::config::Hosts::load()?,
            });
            // Only expose Iroh host-link configuration and endpoint identity to
            // this computer's local user, never to remote peers, phone
            // sessions, or remote SHARED_CLIENT windows.
            if *actor == Actor::User && !shared_client {
                let iroh = crate::iroh_hosts::hosts_summary(core);
                response["self"]["irohEndpoint"] = json!(iroh.self_endpoint);
                response["irohHosts"] = iroh.iroh_hosts;
            }
            Ok(response)
        }
        #[cfg(feature = "desktop-test")]
        "test_delivery_acknowledgement" => {
            crate::queue::test_delivery_acknowledgement(core, params).await
        }
        #[cfg(feature = "desktop-test")]
        "test_restart" => crate::sleep::test_restart(core, &params).map(|()| json!({})),
        #[cfg(feature = "desktop-test")]
        "test_patch_thread" => crate::sleep::test_patch_thread(core, &params).map(|()| json!({})),
        "sounds" => Ok(json!({"sounds": crate::notify::sounds()})),
        "delete_local_history" => crate::local_history::admit(
            core,
            params["id"].as_str().unwrap_or_default(),
            crate::local_history::Scope::History,
        )
        .await
        .map(|id| json!({ "id": id, "root": state.root })),
        // Its own operation, which a daemon from before full resets refuses
        // as unknown, rather than a scope it would ignore and delete only
        // history.
        "full_reset" => crate::local_history::admit(
            core,
            params["id"].as_str().unwrap_or_default(),
            crate::local_history::Scope::Everything,
        )
        .await
        .map(|id| json!({ "id": id, "root": state.root })),
        "delete_local_history_status" => crate::local_history::status(&state.root),
        "delete_local_history_retry" => crate::local_history::retry(core).await.map(|()| json!({})),
        "phones"
        | "phone_addresses"
        | "phone_pair"
        | "phone_pair_state"
        | "phone_pair_cancel"
        | "phone_rest"
        | "phone_revoke"
        | "phone_reset"
        | "phone_allow"
        | "phone_deny"
        | "phone_rename"
        | "phone_unpair_all"
        | "phone_notice_dismiss"
        | "phone_migrate" => crate::phones::backend(core, method, &params).await,
        "daily" | "daily_file_text" | "daily_moments" => {
            crate::daily::backend(core, method, &params)
        }
        "state" => {
            // Needs you lists every host's needs, a retired thread's
            // included; a filter keeps those of the threads it selects.
            let mut params = params;
            let filtered = !params["filter"].is_null();
            // Whether a thread needs you is known once linked hosts' needs
            // are in, so that filter applies here, after the merge.
            let wanted = params
                .get_mut("filter")
                .and_then(Value::as_object_mut)
                .and_then(|filter| filter.remove("needsHuman"))
                .and_then(|needs| needs.as_bool());
            let query = serde_json::from_value(params).context("Invalid state request")?;
            let mut sidebar = state.store.lock().sidebar(query)?;
            let own = sidebar["needsHuman"].take();
            let mut needs = crate::peers::merged_needs(core, own.clone());
            if let (Some(wanted), Some(threads)) = (wanted, sidebar["threads"].as_array_mut()) {
                let waiting: std::collections::HashSet<&Value> = needs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|need| need["dismissed"] != true)
                    .map(|need| &need["threadId"])
                    .collect();
                threads.retain(|thread| waiting.contains(&thread["id"]) == wanted);
            }
            let scoped: std::collections::HashSet<String> = sidebar["threads"]
                .as_array()
                .into_iter()
                .chain(own.as_array())
                .flatten()
                .filter_map(|row| row["threadId"].as_str().or(row["id"].as_str()))
                .map(str::to_owned)
                .collect();
            if filtered && let Some(needs) = needs.as_array_mut() {
                needs.retain(|need| {
                    need["threadId"]
                        .as_str()
                        .is_some_and(|thread| scoped.contains(thread))
                });
            }
            sidebar["needsHuman"] = needs;
            Ok(sidebar)
        }
        "request_status" => {
            let thread = params["threadId"]
                .as_str()
                .context("request_status takes threadId")?;
            let request = params["requestId"]
                .as_str()
                .context("request_status takes requestId")?;
            state
                .reader
                .lock()
                .request_status_filtered(thread, request, |t| {
                    policy.require_thread_flags(actor, &t.flags).is_ok()
                })
        }
        "waiting" => {
            let thread = params["threadId"]
                .as_str()
                .context("waiting takes threadId")?;
            state.reader.lock().waiting_filtered(thread, |t| {
                policy.require_thread_flags(actor, &t.flags).is_ok()
            })
        }
        "request_outcomes" => {
            let thread = params["threadId"]
                .as_str()
                .context("request_outcomes takes threadId")?
                .to_owned();
            let ids: Vec<String> = serde_json::from_value(params["ids"].clone())
                .context("request_outcomes takes ids, a list of message ids")?;
            ensure!(
                ids.len() <= REQUEST_OUTCOMES_IDS,
                "request_outcomes takes at most {REQUEST_OUTCOMES_IDS} ids"
            );
            let owner = state.replicas.lock().get(&thread).cloned();
            if let Some(host) = owner {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may forward request_outcomes to another host"
                );
                return crate::peers::backend(
                    core,
                    &host,
                    crate::link::REQUEST_OUTCOMES,
                    "request_outcomes",
                    json!({"threadId": thread, "ids": ids}),
                )
                .await;
            }
            let reader = state.reader.lock();
            let _snapshot = reader
                .conn
                .is_autocommit()
                .then(|| reader.conn.unchecked_transaction())
                .transpose()?;
            if matches!(actor, Actor::Peer(_)) {
                let target = reader.thread(&thread)?;
                policy.require_thread_flags(actor, &target.flags)?;
            }
            Ok(Value::Object(reader.request_outcomes(&thread, &ids)?))
        }
        "search_threads" => {
            if let Some(host) = params["host"].as_str() {
                ensure!(
                    *actor == Actor::User,
                    "Only this computer's user may search threads on another linked host"
                );
                return crate::peers::search(core, host, params.clone()).await;
            }
            let mut request: crate::search::Request = serde_json::from_value(params)?;
            if *actor != Actor::User {
                request.owned = true;
            }
            let exclude_local_only = matches!(actor, Actor::Peer(_));
            let permit = search_semaphore(core)
                .acquire_owned()
                .await
                .context("Acquiring thread search slot")?;
            let worker = core.clone();
            let mut result = tokio::task::spawn_blocking(move || {
                // Retain the semaphore permit inside the blocking worker so
                // aborting the outer request future (e.g. on data-link
                // disconnect) cannot release capacity while the SQLite search
                // is still running.
                let _permit = permit;
                // Open a dedicated read-only connection so slow FTS5 queries
                // never hold the shared `state.archive` mutex (blocking
                // `edit_activity`, pruning, backfills, and every subsequent
                // search keystroke behind one lock).
                let mut search_store = {
                    let reader = worker.state.reader.lock();
                    reader.archive_reader()?
                };
                let agent = worker.state.agent.clone();
                search_store
                    .conn
                    .progress_handler(
                        SEARCH_SHUTDOWN_CHECK_STEPS,
                        Some(move || agent.shutting_down()),
                    )
                    .context("Ending thread search reads at shutdown")?;
                #[cfg(test)]
                TEST_SEARCH_HOOKS.run(&(worker.state.host.clone(), request.query.clone()));
                if exclude_local_only {
                    crate::search::run_excluding_local_only(&search_store, &request)
                } else {
                    crate::search::run(&search_store, &request)
                }
            })
            .await
            .context("Joining thread search")??;
            result["hosts"] = if *actor == Actor::User {
                json!(crate::peers::search_hosts(core))
            } else {
                json!([])
            };
            Ok(result)
        }
        "context" => thread_context(core, &params).await,
        "thread_host" => {
            let thread_id = params["threadId"]
                .as_str()
                .context("A thread is required")?;
            let replica = state.replicas.lock().get(thread_id).cloned();
            let host = match replica {
                Some(host) => host,
                None => state.reader.lock().thread(thread_id)?.host,
            };
            Ok(json!(host))
        }
        "history" => {
            let thread_id = params["threadId"]
                .as_str()
                .context("A thread is required")?;
            let reader = state.reader.lock();
            let _snapshot = reader
                .conn
                .is_autocommit()
                .then(|| reader.conn.unchecked_transaction())
                .transpose()?;
            let target = reader.thread(thread_id)?;
            if matches!(actor, Actor::Peer(_)) {
                policy.require_thread_flags(actor, &target.flags)?;
            }
            Ok(json!({"count": reader.history(thread_id)?.active.len()}))
        }
        "tool_output" => {
            let thread_id = params["threadId"]
                .as_str()
                .context("A thread is required")?
                .to_owned();
            let item_id = params["itemId"]
                .as_str()
                .context("An item is required")?
                .to_owned();
            let core = core.clone();
            let actor = actor.clone();
            let policy = policy.clone();
            let output = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let target = reader.thread(&thread_id)?;
                if matches!(actor, Actor::Peer(_)) {
                    ensure!(
                        reader.owns(&target),
                        "Peer tool output reads are only served by the owning host for {thread_id}"
                    );
                    policy.require_thread_flags(&actor, &target.flags)?;
                }
                reader.tool_output(&thread_id, &item_id)
            })
            .await
            .context("Joining tool output read")??;
            Ok(json!({"output": output}))
        }
        // Reached only if the gate let an undeclared name through (`replay_tests`).
        #[cfg(test)]
        method
            if matches!(
                method,
                "review_undeclared_operation_one" | "review_undeclared_operation_two"
            ) && params.is_null() =>
        {
            Ok(json!("dispatched"))
        }
        other => bail!("Unknown backend operation: {other}"),
    }
}

/// Bounds concurrent full-text searches per store so rapid keystroke bursts
/// never starve Tokio's blocking pool or open unbounded SQLite connections,
/// while allowing fast queries to finish concurrently without waiting behind
/// an earlier broad prefix scan.
pub(crate) const MAX_CONCURRENT_SEARCHES: usize = 4;
/// SQLite virtual-machine steps between shutdown checks on a search reader.
const SEARCH_SHUTDOWN_CHECK_STEPS: std::ffi::c_int = 1_000;

type SearchSemaphoreEntry = (
    std::sync::Weak<crate::app::State>,
    std::sync::Arc<tokio::sync::Semaphore>,
);

static SEARCH_SEMAPHORES: std::sync::LazyLock<parking_lot::Mutex<Vec<SearchSemaphoreEntry>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(Vec::new()));

fn search_semaphore(core: &Core) -> std::sync::Arc<tokio::sync::Semaphore> {
    let weak = std::sync::Arc::downgrade(&core.state);
    let mut pools = SEARCH_SEMAPHORES.lock();
    pools.retain(|(entry, _)| entry.strong_count() > 0);
    if let Some((_, sem)) = pools.iter().find(|(entry, _)| entry.ptr_eq(&weak)) {
        return sem.clone();
    }
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SEARCHES));
    pools.push((weak, sem.clone()));
    sem
}

#[cfg(test)]
type SearchHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static TEST_SEARCH_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<(String, String), SearchHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn search_available_permits(core: &Core) -> usize {
    search_semaphore(core).available_permits()
}

#[cfg(test)]
pub(crate) fn set_test_search_hook(
    host: &str,
    query: &str,
    hook: SearchHook,
) -> crate::test_hooks::ScopedHookGuard<(String, String), SearchHook> {
    TEST_SEARCH_HOOKS.set((host.to_owned(), query.to_owned()), hook)
}

const DISCOVERY_CACHE_CAPACITY: usize = 64;
const DISCOVERY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: meta.ctime(),
            #[cfg(unix)]
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathStamp {
    link: Option<FileStamp>,
    target: Option<FileStamp>,
}

/// Cheap metadata fingerprint for a filesystem path: one `lstat`, plus one
/// `stat` when the entry is a symlink so both link retargeting and target
/// edits invalidate cached entries immediately.
pub(crate) fn stat_path(path: &Path) -> PathStamp {
    let Ok(sym) = std::fs::symlink_metadata(path) else {
        return PathStamp {
            link: None,
            target: None,
        };
    };
    let link = Some(FileStamp::from_metadata(&sym));
    let target = if sym.file_type().is_symlink() {
        std::fs::metadata(path)
            .ok()
            .map(|meta| FileStamp::from_metadata(&meta))
    } else {
        None
    };
    PathStamp { link, target }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DiscoveryKey {
    cwd: PathBuf,
    skill_roots: Vec<PathBuf>,
    home: Option<PathBuf>,
}

#[derive(Clone)]
struct DiscoveryStamp(Vec<(PathBuf, PathStamp)>);

impl DiscoveryStamp {
    fn capture_before(cwd: &Path, skill_roots: &[PathBuf], home: Option<&Path>) -> Self {
        let mut paths = BTreeSet::new();
        paths.insert(cwd.to_path_buf());
        let start = fs_err::canonicalize(cwd)
            .map(river_pilot_installer::ipc::strip_windows_verbatim)
            .unwrap_or_else(|_| cwd.to_path_buf());
        let home_canon = home.map(|dir| {
            fs_err::canonicalize(dir)
                .map(river_pilot_installer::ipc::strip_windows_verbatim)
                .unwrap_or_else(|_| dir.to_path_buf())
        });
        let temp_dirs = discovery_forbidden_temp_dirs();
        let mut candidate_roots: Vec<PathBuf> = skill_roots.to_vec();
        for root in skill_roots {
            paths.insert(root.clone());
        }

        let mut dir = Some(start.as_path());
        while let Some(current) = dir {
            if current.parent().is_none() || temp_dirs.iter().any(|tmp| tmp == current) {
                break;
            }
            let dot_git = current.join(".git");
            let has_git = std::fs::symlink_metadata(&dot_git).is_ok();
            paths.insert(dot_git);
            paths.insert(current.join("AGENTS.md"));
            for dot in [".agents", ".claude"] {
                let container = current.join(dot);
                let skills_dir = container.join("skills");
                paths.insert(container);
                paths.insert(skills_dir.clone());
                candidate_roots.push(skills_dir);
            }
            if has_git || home_canon.as_deref() == Some(current) {
                break;
            }
            dir = current.parent();
        }

        let mut seen_roots = HashSet::new();
        for root in candidate_roots {
            if !seen_roots.insert(root.clone()) {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let entry_path = entry.path();
                    paths.insert(entry_path.join("SKILL.md"));
                    paths.insert(entry_path);
                }
            }
        }

        Self(
            paths
                .into_iter()
                .map(|path| {
                    let stamp = stat_path(&path);
                    (path, stamp)
                })
                .collect(),
        )
    }

    fn extend_from_discovery(&mut self, discovery: &river_pilot_harness::ops::Discovery) {
        let mut existing: HashSet<PathBuf> = self.0.iter().map(|(p, _)| p.clone()).collect();
        let mut add = |path: PathBuf| {
            if existing.insert(path.clone()) {
                let stamp = stat_path(&path);
                self.0.push((path, stamp));
            }
        };
        for (doc_path, _) in &discovery.docs {
            add(doc_path.clone());
        }
        for skill in &discovery.skills {
            if !skill.path.starts_with("river-pilot://") {
                add(PathBuf::from(&skill.path));
            }
        }
        for invalid in &discovery.invalid_skills {
            add(PathBuf::from(&invalid.path));
        }
    }

    fn is_unchanged(&self) -> bool {
        self.0
            .iter()
            .all(|(path, expected)| stat_path(path) == *expected)
    }
}

fn discovery_forbidden_temp_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |path: PathBuf| {
        if let Ok(real) =
            std::fs::canonicalize(&path).map(river_pilot_installer::ipc::strip_windows_verbatim)
            && !dirs.contains(&real)
        {
            dirs.push(real);
        }
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    };
    for fixed in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
        push(PathBuf::from(fixed));
    }
    push(std::env::temp_dir());
    dirs
}

fn discovery_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()));
    home.map(PathBuf::from)
}

struct CachedDiscovery {
    discovery: river_pilot_harness::ops::Discovery,
    stamp: DiscoveryStamp,
    cached_at: std::time::Instant,
}

/// Per-`cwd` cache of workspace skill and `AGENTS.md` discovery, validated by
/// path metadata stamps and bounded by a short TTL and entry cap.
#[derive(Default)]
pub(crate) struct DiscoveryCache {
    entries: parking_lot::Mutex<HashMap<DiscoveryKey, CachedDiscovery>>,
}

impl DiscoveryCache {
    async fn discover(
        &self,
        captures_dir: PathBuf,
        skill_roots: Vec<PathBuf>,
        cwd: PathBuf,
    ) -> Result<river_pilot_harness::ops::Discovery> {
        let roots_for_exec = skill_roots.clone();
        let cwd_for_exec = cwd.clone();
        self.discover_with(cwd, skill_roots, DISCOVERY_CACHE_TTL, move || {
            let executor = river_pilot_harness::ops::LocalExecutor::new(
                captures_dir,
                roots_for_exec,
                Vec::new(),
            );
            executor.discover_sync(&cwd_for_exec)
        })
        .await
    }

    pub(crate) async fn discover_with<F>(
        &self,
        cwd: PathBuf,
        skill_roots: Vec<PathBuf>,
        ttl: std::time::Duration,
        load: F,
    ) -> Result<river_pilot_harness::ops::Discovery>
    where
        F: FnOnce() -> Result<river_pilot_harness::ops::Discovery> + Send + 'static,
    {
        let home = discovery_home();
        let key = DiscoveryKey {
            cwd: cwd.clone(),
            skill_roots: skill_roots.clone(),
            home: home.clone(),
        };
        let candidate = {
            let entries = self.entries.lock();
            entries.get(&key).and_then(|entry| {
                (entry.cached_at.elapsed() < ttl)
                    .then(|| (entry.stamp.clone(), entry.discovery.clone()))
            })
        };
        let (discovery, new_stamp) = tokio::task::spawn_blocking(move || -> Result<_> {
            if let Some((stamp, cached)) = candidate
                && stamp.is_unchanged()
            {
                return Ok((cached, None));
            }
            let mut stamp = DiscoveryStamp::capture_before(&cwd, &skill_roots, home.as_deref());
            let discovery = load()?;
            stamp.extend_from_discovery(&discovery);
            Ok((discovery, Some(stamp)))
        })
        .await
        .map_err(|err| anyhow::anyhow!("workspace discovery task failed: {err}"))??;

        if let Some(stamp) = new_stamp {
            let mut entries = self.entries.lock();
            if !entries.contains_key(&key)
                && entries.len() >= DISCOVERY_CACHE_CAPACITY
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.cached_at)
                    .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(
                key,
                CachedDiscovery {
                    discovery: discovery.clone(),
                    stamp,
                    cached_at: std::time::Instant::now(),
                },
            );
        }
        Ok(discovery)
    }
}

/// The project documents and skills a thread's next session sees.
async fn thread_context(core: &Core, params: &Value) -> Result<Value> {
    let thread_id = params["threadId"]
        .as_str()
        .context("A thread is required")?;
    let thread = core.state.reader.lock().thread(thread_id)?;
    crate::legacy::require_local(&thread, "Reading the thread's instructions and skills")?;
    let optional = crate::tools::optional_skills(&core.state.config.lock());
    let discovery = core
        .state
        .discovery_cache
        .discover(
            core.state.root.join("captures").join(thread_id),
            crate::user_context::skill_roots(),
            PathBuf::from(&thread.cwd),
        )
        .await?;
    let skills = river_pilot_harness::skills::with_optional(discovery.skills, &optional)?;
    let docs: Vec<Value> = river_pilot_harness::context::with_global(
        Some(&crate::user_context::agents_md()),
        discovery.docs,
    )
    .into_iter()
    .map(|(path, content)| json!({"path": path, "bytes": content.len()}))
    .collect();
    Ok(json!({"docs": docs, "skills": skills, "invalidSkills": discovery.invalid_skills}))
}

/// Resolves `path` for peer-document confinement: expands relative paths
/// against the process cwd, resolves symlinks at every existing component
/// (including dangling symlinks, using cycle detection and memoization so
/// symlink cycles fail closed and symlink DAGs stay linear), and collapses `..`
/// lexically only after symlinks on existing ancestors have been resolved.
pub(crate) fn resolve_for_confinement(path: &Path) -> Result<PathBuf> {
    let mut visiting = HashSet::new();
    let mut memo = HashMap::new();
    resolve_for_confinement_inner(path, &mut visiting, &mut memo)
}

fn resolve_for_confinement_inner(
    path: &Path,
    visiting: &mut HashSet<PathBuf>,
    memo: &mut HashMap<PathBuf, PathBuf>,
) -> Result<PathBuf> {
    let abs =
        std::path::absolute(path).with_context(|| format!("resolving path {}", path.display()))?;
    let mut resolved = PathBuf::new();
    let mut existing = true;
    for component in abs.components() {
        match component {
            std::path::Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            std::path::Component::RootDir => resolved.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
                if !existing {
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = river_pilot_installer::ipc::strip_windows_verbatim(canon);
                            existing = true;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("resolving path {}", resolved.display()));
                        }
                    }
                }
            }
            std::path::Component::Normal(part) => {
                resolved.push(part);
                if existing {
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = river_pilot_installer::ipc::strip_windows_verbatim(canon)
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            let is_link = match std::fs::symlink_metadata(&resolved) {
                                Ok(meta) if meta.file_type().is_symlink() => Ok(true),
                                #[cfg(windows)]
                                Ok(meta) => {
                                    use std::os::windows::fs::MetadataExt as _;
                                    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                                    Ok((meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                                        && std::fs::read_link(&resolved).is_ok())
                                }
                                #[cfg(not(windows))]
                                Ok(_) => Ok(false),
                                Err(meta_err)
                                    if meta_err.kind() == std::io::ErrorKind::NotFound =>
                                {
                                    Ok(false)
                                }
                                Err(meta_err) => Err(meta_err),
                            };
                            match is_link {
                                Ok(true) => {
                                    if let Some(cached) = memo.get(&resolved) {
                                        resolved = cached.clone();
                                    } else {
                                        let link_path = resolved.clone();
                                        ensure!(
                                            visiting.insert(link_path.clone()),
                                            "Symbolic link cycle while resolving {}",
                                            link_path.display()
                                        );
                                        let expanded = std::fs::read_link(&link_path)
                                            .with_context(|| {
                                                format!("reading symlink {}", link_path.display())
                                            })
                                            .and_then(|target| {
                                                let next = if target.is_absolute() {
                                                    target
                                                } else {
                                                    link_path
                                                        .parent()
                                                        .unwrap_or_else(|| Path::new("/"))
                                                        .join(target)
                                                };
                                                resolve_for_confinement_inner(&next, visiting, memo)
                                            });
                                        visiting.remove(&link_path);
                                        let expanded = expanded?;
                                        memo.insert(link_path, expanded.clone());
                                        resolved = expanded;
                                    }
                                    existing = std::fs::metadata(&resolved).is_ok();
                                }
                                Ok(false) => existing = false,
                                Err(meta_err) => {
                                    return Err(meta_err).with_context(|| {
                                        format!("inspecting path {}", resolved.display())
                                    });
                                }
                            }
                        }
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("resolving path {}", resolved.display()));
                        }
                    }
                }
            }
        }
    }
    Ok(resolved)
}

/// Strips any Windows verbatim prefix (`\\?\UNC\` -> `\\`, `\\?\` -> ``) for
/// logical path prefix comparison regardless of path length so >248-unit
/// verbatim descendants still match short protected or workspace roots.
fn normalize_confinement_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    if let Some(raw) = path.to_str() {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return std::borrow::Cow::Owned(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return std::borrow::Cow::Owned(PathBuf::from(rest));
        }
    }
    std::borrow::Cow::Borrowed(path)
}

fn confinement_component_eq(
    a: std::path::Component<'_>,
    b: std::path::Component<'_>,
    case_insensitive: bool,
) -> bool {
    if !case_insensitive {
        return a == b;
    }
    match (a, b) {
        (std::path::Component::Normal(x), std::path::Component::Normal(y)) => {
            match (x.to_str(), y.to_str()) {
                (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                _ => x == y,
            }
        }
        (std::path::Component::Prefix(x), std::path::Component::Prefix(y)) => {
            match (x.as_os_str().to_str(), y.as_os_str().to_str()) {
                (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                _ => x == y,
            }
        }
        _ => a == b,
    }
}

pub(crate) fn confinement_strip_prefix_mode(
    path: &Path,
    base: &Path,
    case_insensitive: bool,
) -> Option<PathBuf> {
    let path = normalize_confinement_path(path);
    let base = normalize_confinement_path(base);
    let mut path_it = path.components();
    for base_comp in base.components() {
        match path_it.next() {
            Some(path_comp) if confinement_component_eq(path_comp, base_comp, case_insensitive) => {
            }
            _ => return None,
        }
    }
    Some(path_it.collect())
}

pub(crate) fn confinement_starts_with_mode(
    path: &Path,
    base: &Path,
    case_insensitive: bool,
) -> bool {
    confinement_strip_prefix_mode(path, base, case_insensitive).is_some()
}

/// Whether `path` lies strictly beneath `base` by path components (`path`
/// starts with `base` and has at least one additional component), normalizing
/// Windows verbatim prefixes.
pub(crate) fn confinement_strictly_under_mode(
    path: &Path,
    base: &Path,
    case_insensitive: bool,
) -> bool {
    confinement_strip_prefix_mode(path, base, case_insensitive)
        .is_some_and(|rel| rel.components().next().is_some())
}

/// Returns `<data_dir>/worktrees/<entry>` when `target` lies inside a managed
/// git worktree directory under `data_dir` (never `data_dir` itself, never
/// `data_dir/worktrees` itself, and never any sibling data subdirectory).
pub(crate) fn managed_worktree_root(target: &Path, data_dir: &Path) -> Option<PathBuf> {
    let rel = confinement_strip_prefix_mode(target, data_dir, cfg!(target_os = "windows"))?;
    let mut components = rel.components();
    match components.next()? {
        std::path::Component::Normal(first)
            if first == "worktrees"
                || (cfg!(target_os = "windows")
                    && first
                        .to_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("worktrees"))) => {}
        _ => return None,
    }
    let std::path::Component::Normal(entry) = components.next()? else {
        return None;
    };
    Some(data_dir.join("worktrees").join(entry))
}

/// Checks whether `target` (after symlink and `..` resolution) is outside all
/// directories protected by River Pilot and inside at least one bound workspace in
/// `workspaces`. Returns `(resolved_target, authorizing_workspaces)`.
///
/// Denylist checks (`strict_denied`, `data_denied`) fold case on Windows to fail
/// safe against case variations; workspace allowlist checks normalize verbatim
/// `\\?\` prefixes without folding case so distinct case-sensitive NTFS
/// directories are never conflated.
pub(crate) fn check_peer_path_confinement(
    target: &Path,
    workspaces: &[PathBuf],
    strict_denied: &[PathBuf],
    data_denied: &[PathBuf],
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let resolved = resolve_for_confinement(target)?;
    check_resolved_peer_path_confinement(resolved, workspaces, strict_denied, data_denied)
}

fn check_resolved_peer_path_confinement(
    resolved: PathBuf,
    workspaces: &[PathBuf],
    strict_denied: &[PathBuf],
    data_denied: &[PathBuf],
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let deny_ci = cfg!(target_os = "windows");
    for denied in strict_denied {
        if confinement_starts_with_mode(&resolved, denied, deny_ci) {
            bail!(
                "Peer document access denied: {} is inside a protected River Pilot directory",
                resolved.display()
            );
        }
    }
    let mut required_worktree_roots = Vec::new();
    for data_dir in data_denied {
        if confinement_starts_with_mode(&resolved, data_dir, deny_ci) {
            let Some(wt_root) = managed_worktree_root(&resolved, data_dir) else {
                bail!(
                    "Peer document access denied: {} is inside River Pilot's data directory",
                    resolved.display()
                );
            };
            required_worktree_roots.push(wt_root);
        }
    }
    let authorizing: Vec<PathBuf> = workspaces
        .iter()
        .filter(|ws| {
            confinement_starts_with_mode(&resolved, ws, false)
                && !strict_denied
                    .iter()
                    .any(|denied| confinement_starts_with_mode(ws, denied, deny_ci))
                && required_worktree_roots
                    .iter()
                    .all(|wt_root| confinement_starts_with_mode(ws, wt_root, false))
        })
        .cloned()
        .collect();
    if authorizing.is_empty() {
        bail!(
            "Peer document access denied: {} is outside this host's bound thread workspaces",
            resolved.display()
        );
    }
    Ok((resolved, authorizing))
}

/// An already-opened, identity-verified directory root outside bound thread
/// workspaces from which read-only `Request::ReadImage` may serve regular
/// image files. Holding the open OS directory handle preserves the verified
/// directory identity across authorization and reading even if the pathname is
/// later swapped for a symlink.
pub(crate) struct VerifiedImageRoot {
    /// Canonical logical directory path (`<canon_parent>/<name>`), computed
    /// without resolving a symlink at `<name>`.
    pub(crate) path: PathBuf,
    /// Open handle to that verified directory.
    pub(crate) dir: std::fs::File,
}

/// Result of peer/shared-client `Request::ReadImage` confinement.
pub(crate) enum ConfinedImageTarget {
    /// Authorized via a verified image root (`captures/`, `attachments/`, or
    /// the daemon's verified private `TMPDIR` root); read anchored to
    /// `root_dir`.
    Anchored {
        root_dir: std::fs::File,
        relative: PathBuf,
        resolved: PathBuf,
    },
    /// Authorized via a bound thread workspace; read via `read_image_resolved`.
    Workspace(PathBuf),
}

#[cfg(unix)]
pub(crate) fn open_verified_subdir(parent: &Path, name: &std::ffi::OsStr) -> Option<std::fs::File> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    let target = parent.join(name);
    let mut components = target.components();
    if !matches!(components.next(), Some(std::path::Component::RootDir)) {
        return None;
    }
    let mut current = std::fs::File::from(
        openat(
            CWD,
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    for component in components {
        let std::path::Component::Normal(part) = component else {
            return None;
        };
        let next = openat(
            &current,
            part,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        current = std::fs::File::from(next);
    }
    current
        .metadata()
        .ok()
        .is_some_and(|meta| meta.is_dir())
        .then_some(current)
}

#[cfg(windows)]
fn file_information(
    file: &std::fs::File,
) -> Option<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;

    // SAFETY: `file` owns the live handle and the output is a plain Win32 struct.
    let mut info = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &raw mut info) };
    (ok != 0).then_some(info)
}

#[cfg(windows)]
pub(crate) fn open_verified_subdir(parent: &Path, name: &std::ffi::OsStr) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle as _;

    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
    };
    let path = parent.join(name);
    let wide = river_pilot_installer::ipc::to_wide_null(path.as_os_str());
    // SAFETY: opening existing directory without following reparse points,
    // requesting `FILE_LIST_DIRECTORY` without `FILE_SHARE_DELETE` so Windows
    // share-access accounting prevents renaming or swapping it while held.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return None;
    }
    // SAFETY: `handle` is a valid, freshly opened OS handle owned exclusively here.
    let file = unsafe { std::fs::File::from_raw_handle(handle.cast()) };
    let info = file_information(&file)?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
    {
        return None;
    }
    let actual_final = files::final_path_by_handle(&file).ok()?;
    if normalize_confinement_path(&actual_final) != normalize_confinement_path(&path) {
        return None;
    }
    Some(file)
}

/// Opens and verifies the directories outside bound thread workspaces from
/// which read-only `Request::ReadImage` may serve regular image files:
/// - `<root>/captures` and `<root>/attachments` under this daemon's resolved
///   data directory (opened component-by-component without following symlinks
///   on Unix, or verified by `GetFinalPathNameByHandleW` against the expected
///   canonical path on Windows), and
/// - this daemon's verified private managed `TMPDIR` root (`river-pilot-*`),
///   opened and privacy-checked on the same OS handle via
///   [`river_pilot_harness::tmpdir::open_existing_root`] so pathname
///   substitution cannot redirect root acquisition, authorization, or reading.
pub(crate) fn river_pilot_verified_image_roots(
    root: &Path,
    tmpdir_parent: &Path,
    tmpdir_record: &Path,
) -> Vec<VerifiedImageRoot> {
    let mut allowed = Vec::new();
    let mut seen = BTreeSet::new();
    if let Ok(canon_root) = resolve_for_confinement(root) {
        for sub in ["captures", "attachments"] {
            if let Some(dir) = open_verified_subdir(&canon_root, std::ffi::OsStr::new(sub)) {
                let path = canon_root.join(sub);
                if seen.insert(path.clone()) {
                    allowed.push(VerifiedImageRoot { path, dir });
                }
            }
        }
    }
    if let Some((canon_tmpdir, dir)) =
        river_pilot_harness::tmpdir::open_existing_root(tmpdir_parent, tmpdir_record)
    {
        let path = river_pilot_installer::ipc::strip_windows_verbatim(canon_tmpdir);
        if seen.insert(path.clone()) {
            allowed.push(VerifiedImageRoot { path, dir });
        }
    }
    allowed
}

/// Returns `<root>/attachments` under this daemon's resolved data directory
/// (opened without following symlinks on Unix, or verified by handle on Windows).
/// Unlike [`river_pilot_verified_image_roots`], `captures/` and the managed
/// private `TMPDIR` are excluded so `ReadAttachmentPreview` never exposes
/// tool-output capture text or scratch files.
pub(crate) fn river_pilot_verified_attachment_roots(root: &Path) -> Vec<VerifiedImageRoot> {
    let mut allowed = Vec::new();
    if let Ok(canon_root) = resolve_for_confinement(root)
        && let Some(dir) = open_verified_subdir(&canon_root, std::ffi::OsStr::new("attachments"))
    {
        allowed.push(VerifiedImageRoot {
            path: canon_root.join("attachments"),
            dir,
        });
    }
    allowed
}

/// Checks whether `target` (after symlink and `..` resolution) may be read via
/// read-only `Request::ReadImage`. Permits either a path strictly beneath one
/// of `allowed_image_roots` (provided no protected directory equal to or inside
/// that allowed root covers `resolved`, preserving its verified directory
/// handle for anchored reading), or any path allowed by
/// [`check_peer_path_confinement`].
pub(crate) fn check_peer_image_path_confinement(
    target: &Path,
    workspaces: &[PathBuf],
    strict_denied: &[PathBuf],
    data_denied: &[PathBuf],
    allowed_image_roots: Vec<VerifiedImageRoot>,
) -> Result<ConfinedImageTarget> {
    let resolved = resolve_for_confinement(target)?;
    let deny_ci = cfg!(target_os = "windows");
    for root in allowed_image_roots {
        if let Some(relative) = confinement_strip_prefix_mode(&resolved, &root.path, false)
            && relative.components().next().is_some()
            && !strict_denied.iter().any(|denied| {
                confinement_starts_with_mode(&resolved, denied, deny_ci)
                    && !confinement_strictly_under_mode(&root.path, denied, false)
            })
            && !data_denied.iter().any(|denied| {
                confinement_starts_with_mode(&resolved, denied, deny_ci)
                    && !confinement_strictly_under_mode(&root.path, denied, false)
            })
        {
            return Ok(ConfinedImageTarget::Anchored {
                root_dir: root.dir,
                relative,
                resolved,
            });
        }
    }
    let (resolved, _) =
        check_resolved_peer_path_confinement(resolved, workspaces, strict_denied, data_denied)?;
    Ok(ConfinedImageTarget::Workspace(resolved))
}

pub(crate) fn join_document_path(path: &str, cwd: &str) -> PathBuf {
    let expanded = PathBuf::from(crate::machine::expand_home(path));
    if expanded.is_absolute() {
        expanded
    } else {
        Path::new(cwd).join(expanded)
    }
}

fn owned_raw_workspaces(core: &Core) -> Result<Vec<String>> {
    let reader = core.state.reader.lock();
    let mut raw = BTreeSet::new();
    for thread in reader.threads()? {
        if thread.host == core.state.host && !thread.deleted && !thread.cwd.trim().is_empty() {
            raw.insert(thread.cwd);
        }
    }
    let mut statement = reader.conn.prepare(
        "SELECT DISTINCT json_extract(w.body, '$.cwd') \
         FROM workspaces w \
         JOIN threads t ON t.id = w.thread_id \
         WHERE json_extract(t.body, '$.host') = ?1 \
           AND coalesce(json_extract(t.body, '$.deleted'), 0) = 0",
    )?;
    let rows = statement.query_map([&core.state.host], |row| row.get::<_, Option<String>>(0))?;
    for row in rows {
        if let Some(cwd) = row?
            && !cwd.trim().is_empty()
        {
            raw.insert(cwd);
        }
    }
    Ok(raw.into_iter().collect())
}

pub(crate) fn river_pilot_protected_roots(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut strict_raw = Vec::new();
    let mut data_raw = Vec::new();
    if let Some(config_dir) = crate::config::file().parent() {
        strict_raw.push(config_dir.to_path_buf());
    }
    data_raw.push(root.to_path_buf());
    if let Some(river_pilot_home) = std::env::var_os("RIVER_PILOT_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(river_pilot_home);
        strict_raw.push(base.join("config"));
        strict_raw.push(base.join("state"));
        data_raw.push(base.join("data"));
    }
    let flavor = crate::flavor::current();
    let slugs = if flavor.installer.slug == crate::flavor::AppFlavor::OSS.installer.slug {
        vec![(
            flavor.installer.slug,
            flavor.dev_slug,
            flavor.installer.bundle_id,
            flavor.dev_bundle_id,
        )]
    } else {
        vec![
            (
                crate::flavor::AppFlavor::OSS.installer.slug,
                crate::flavor::AppFlavor::OSS.dev_slug,
                crate::flavor::AppFlavor::OSS.installer.bundle_id,
                crate::flavor::AppFlavor::OSS.dev_bundle_id,
            ),
            (
                flavor.installer.slug,
                flavor.dev_slug,
                flavor.installer.bundle_id,
                flavor.dev_bundle_id,
            ),
        ]
    };
    if let Some(instance_home) =
        std::env::var_os("RIVER_PILOT_INSTANCE_HOME").filter(|v| !v.is_empty())
    {
        let base = PathBuf::from(instance_home);
        strict_raw.push(base.join("config"));
        strict_raw.push(base.join("state"));
        data_raw.push(base.join("data"));
    }
    if let Some(xdg_config) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg_config);
        for &(slug, dev_slug, _, _) in &slugs {
            strict_raw.push(base.join(slug));
            strict_raw.push(base.join(dev_slug));
        }
    }
    if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg_data);
        for &(slug, dev_slug, _, _) in &slugs {
            data_raw.push(base.join(slug));
            data_raw.push(base.join(dev_slug));
            strict_raw.push(base.join(format!("{slug}-instances")));
        }
    }
    if let Some(xdg_state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg_state);
        for &(slug, dev_slug, _, _) in &slugs {
            strict_raw.push(base.join(slug));
            strict_raw.push(base.join(dev_slug));
        }
    }
    for win_var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(win_var).filter(|v| !v.is_empty()) {
            let base = PathBuf::from(base);
            for &(slug, dev_slug, bundle_id, dev_bundle_id) in &slugs {
                if win_var == "APPDATA" {
                    strict_raw.push(base.join(slug));
                    strict_raw.push(base.join(dev_slug));
                    strict_raw.push(base.join(bundle_id));
                    strict_raw.push(base.join(dev_bundle_id));
                } else {
                    data_raw.push(base.join(slug));
                    data_raw.push(base.join(dev_slug));
                    strict_raw.push(base.join(bundle_id));
                    strict_raw.push(base.join(dev_bundle_id));
                    strict_raw.push(base.join(format!("{slug}-instances")));
                }
            }
        }
    }
    // Protect BOTH `HOME` and `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH` independently
    // so environments where `HOME` differs from `USERPROFILE` (e.g. Git Bash on
    // Windows) still protect both profile trees.
    let mut homes: Vec<PathBuf> = Vec::new();
    let mut push_home = |candidate: PathBuf| {
        if !candidate.as_os_str().is_empty() && !homes.iter().any(|h| h == &candidate) {
            homes.push(candidate);
        }
    };
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        push_home(PathBuf::from(h));
    }
    if let Some(h) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        push_home(PathBuf::from(h));
    }
    if let (Some(drive), Some(path)) = (
        std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
        std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
    ) {
        let mut combined = drive;
        combined.push(path);
        push_home(PathBuf::from(combined));
    }
    for base in &homes {
        for &(slug, dev_slug, bundle_id, dev_bundle_id) in &slugs {
            strict_raw.push(base.join(".config").join(slug));
            strict_raw.push(base.join(".config").join(dev_slug));
            strict_raw.push(base.join(".local/state").join(slug));
            strict_raw.push(base.join(".local/state").join(dev_slug));
            strict_raw.push(base.join("Library/Application Support").join(bundle_id));
            strict_raw.push(base.join("Library/Application Support").join(dev_bundle_id));
            data_raw.push(base.join(".local/share").join(slug));
            data_raw.push(base.join(".local/share").join(dev_slug));
            strict_raw.push(base.join(".local/share").join(format!("{slug}-instances")));
            strict_raw.push(base.join("AppData/Roaming").join(slug));
            strict_raw.push(base.join("AppData/Roaming").join(dev_slug));
            strict_raw.push(base.join("AppData/Roaming").join(bundle_id));
            strict_raw.push(base.join("AppData/Roaming").join(dev_bundle_id));
            data_raw.push(base.join("AppData/Local").join(slug));
            data_raw.push(base.join("AppData/Local").join(dev_slug));
            strict_raw.push(base.join("AppData/Local").join(bundle_id));
            strict_raw.push(base.join("AppData/Local").join(dev_bundle_id));
            strict_raw.push(base.join("AppData/Local").join(format!("{slug}-instances")));
        }
    }
    let resolve_unique = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
        let mut unique = BTreeSet::new();
        for path in paths {
            if let Ok(resolved) = resolve_for_confinement(&path) {
                unique.insert(resolved);
            }
        }
        unique.into_iter().collect()
    };
    (resolve_unique(strict_raw), resolve_unique(data_raw))
}

fn resolve_owned_workspaces(raw: Vec<String>) -> Vec<PathBuf> {
    let mut unique = BTreeSet::new();
    for cwd in raw {
        let expanded = PathBuf::from(crate::machine::expand_home(&cwd));
        if let Ok(resolved) = resolve_for_confinement(&expanded) {
            unique.insert(resolved);
        }
    }
    unique.into_iter().collect()
}

fn verify_live_peer_confinement(core: &Core, target: &Path) -> Result<()> {
    let raw_workspaces = owned_raw_workspaces(core)?;
    let workspaces = resolve_owned_workspaces(raw_workspaces);
    let (strict_denied, data_denied) = river_pilot_protected_roots(&core.state.root);
    check_peer_path_confinement(target, &workspaces, &strict_denied, &data_denied)?;
    Ok(())
}

async fn confine_peer_target(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    target: PathBuf,
) -> Result<Option<PathBuf>> {
    match actor {
        Actor::User if !shared_client => return Ok(None),
        Actor::User | Actor::Peer(_) => {}
        other => bail!(
            "{} may not access workspace documents on this host",
            other.describe()
        ),
    }
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    let resolved = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let (resolved, _) =
            check_peer_path_confinement(&target, &workspaces, &strict_denied, &data_denied)?;
        Ok(resolved)
    })
    .await
    .context("Joining peer document confinement check")??;
    Ok(Some(resolved))
}

/// Lists a folder for a linked daemon, which asks for the phone paired with
/// it that is picking where a new thread works. A peer reads only inside the
/// workspaces this host's threads use, as its every other file read does
/// (`confine_peer_target`), and a shared host reads none. With no path it
/// lists the default workspace where that is such a folder; where it is not,
/// the answer names the default workspace, lists those workspaces in place of
/// its folders, and says so (`roots`), so the picker has somewhere to start.
async fn list_dir_for_peer(core: &Core, actor: &Actor, host: &str, params: Value) -> Result<Value> {
    if crate::peers::is_shared_host(core, host) {
        bail!("Directory listing is not available to a shared daemon");
    }
    let asked = params["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let target = match asked {
        Some(raw) => {
            crate::legacy::reject_remote_cwd(raw)?;
            crate::machine::expand_home(raw)
        }
        None => match crate::remote_control::list_dir_default(core) {
            Ok(default) => default,
            Err(_) => return peer_workspace_roots(core, String::new()).await,
        },
    };
    let confined = match confine_peer_target(core, actor, false, PathBuf::from(&target)).await {
        Ok(confined) => confined.context("A peer's folder is always confined")?,
        Err(_) if asked.is_none() => return peer_workspace_roots(core, target).await,
        Err(error) => return Err(error),
    };
    tokio::task::spawn_blocking(move || -> Result<Value> {
        if crate::remote_control::has_forbidden_dot_component(&confined) {
            bail!(
                "Refusing hidden or Git metadata directory: {}",
                confined.display()
            );
        }
        // Read through the folder as it is opened here, so a link put in its
        // path once it is confined shows nothing of where the link leads.
        let folder = OpenFolder::open(&confined).with_context(|| {
            format!(
                "Opening directory {}: it is no folder, or a link now stands in its path",
                confined.display()
            )
        })?;
        let entries: Vec<Value> = folder
            .folders()?
            .into_iter()
            .map(|(name, is_git_repo)| {
                json!({
                    "path": confined.join(&name).to_string_lossy(),
                    "name": name,
                    "isGitRepo": is_git_repo,
                })
            })
            .collect();
        Ok(json!({ "path": confined.to_string_lossy(), "entries": entries }))
    })
    .await
    .context("Joining a peer's folder listing")?
}

/// A folder opened where its path says it is, through no link in any part of
/// that path (`open_verified_subdir`). Its entries and its Git marker are read
/// from the handle on every system, never by its path, so they are this
/// folder's even if its path leads elsewhere by then: the handle does not
/// keep the folder from being made a link in place, nor one above it from
/// being replaced.
pub(crate) struct OpenFolder {
    path: PathBuf,
    dir: std::fs::File,
}

impl OpenFolder {
    /// Opens `path`, which names no link: a resolved path
    /// (`resolve_for_confinement`).
    pub(crate) fn open(path: &Path) -> Option<Self> {
        let dir = open_verified_subdir(path.parent()?, path.file_name()?)?;
        Some(Self {
            path: path.to_path_buf(),
            dir,
        })
    }

    /// The folders in this one that `list_dir` shows, and whether each is a
    /// Git checkout: those that are folders themselves, never a link to one,
    /// under no hidden name, sorted and capped as `list_dir_local` does.
    pub(crate) fn folders(&self) -> Result<Vec<(String, bool)>> {
        let mut names = self.folder_names()?;
        names.retain(|name| !name.is_empty() && !name.starts_with('.'));
        names.sort_by(|a, b| {
            a.to_ascii_lowercase()
                .cmp(&b.to_ascii_lowercase())
                .then_with(|| a.cmp(b))
        });
        names.truncate(crate::remote_control::LIST_DIR_LIMIT);
        Ok(names
            .into_iter()
            .map(|name| {
                let is_git_repo = self.child(&name).is_some_and(|child| child.holds_git());
                (name, is_git_repo)
            })
            .collect())
    }

    #[cfg(unix)]
    fn folder_names(&self) -> Result<Vec<String>> {
        use rustix::fs::{Dir, FileType};
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.dir)
            .map_err(std::io::Error::from)
            .with_context(|| format!("Reading directory {}", self.path.display()))?
        {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let is_folder = match entry.file_type() {
                FileType::Directory => true,
                // A file system that does not say what an entry is.
                FileType::Unknown => !matches!(name, "." | "..") && self.child(name).is_some(),
                _ => false,
            };
            if is_folder {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    #[cfg(windows)]
    fn folder_names(&self) -> Result<Vec<String>> {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        Ok(self
            .entries()?
            .into_iter()
            .filter(|(_, attributes)| {
                attributes & FILE_ATTRIBUTE_DIRECTORY != 0
                    && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
            })
            .map(|(name, _)| name)
            .collect())
    }

    /// Every entry of this folder and its attributes, read from the handle
    /// itself and never by the folder's path: a folder made a junction once
    /// it is open still gives its own entries, not those the junction leads
    /// to.
    #[cfg(windows)]
    fn entries(&self) -> Result<Vec<(String, u32)>> {
        use std::os::windows::io::AsRawHandle as _;

        use windows_sys::Win32::{
            Foundation::ERROR_NO_MORE_FILES,
            Storage::FileSystem::{
                FILE_ID_BOTH_DIR_INFO, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
                GetFileInformationByHandleEx,
            },
        };
        let handle = self.dir.as_raw_handle().cast();
        // `u64`s, so every record in it is aligned as the system writes it.
        let mut buffer = vec![0u64; 4096];
        let bytes = std::mem::size_of_val(buffer.as_slice());
        let mut class = FileIdBothDirectoryRestartInfo;
        let mut entries = Vec::new();
        loop {
            // SAFETY: `handle` is live while `self.dir` is, and `buffer`
            // holds `bytes` writable bytes.
            let read = unsafe {
                GetFileInformationByHandleEx(
                    handle,
                    class,
                    buffer.as_mut_ptr().cast(),
                    bytes as u32,
                )
            };
            if read == 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok(entries);
                }
                return Err(error)
                    .with_context(|| format!("Reading directory {}", self.path.display()));
            }
            class = FileIdBothDirectoryInfo;
            let start = buffer.as_ptr().cast::<u8>();
            let mut offset = 0usize;
            loop {
                anyhow::ensure!(
                    offset + std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>() <= bytes,
                    "Reading directory {}: a record runs past its buffer",
                    self.path.display()
                );
                // SAFETY: the system wrote a record at `offset`, inside the
                // buffer as checked above and aligned for it.
                let record = unsafe { start.add(offset).cast::<FILE_ID_BOTH_DIR_INFO>() };
                // SAFETY: `record` points at a record the system filled in.
                let (next, attributes, name_bytes) = unsafe {
                    (
                        (*record).NextEntryOffset as usize,
                        (*record).FileAttributes,
                        (*record).FileNameLength as usize,
                    )
                };
                let name_offset = offset + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
                anyhow::ensure!(
                    name_offset + name_bytes <= bytes,
                    "Reading directory {}: a name runs past its buffer",
                    self.path.display()
                );
                // SAFETY: the name is `name_bytes` bytes of UTF-16 at
                // `name_offset`, inside the buffer as checked above.
                let name = unsafe {
                    std::slice::from_raw_parts(start.add(name_offset).cast::<u16>(), name_bytes / 2)
                };
                if let Ok(name) = String::from_utf16(name)
                    && !matches!(name.as_str(), "." | "..")
                {
                    entries.push((name, attributes));
                }
                if next == 0 {
                    break;
                }
                offset += next;
            }
        }
    }

    /// The folder `name` in this one, opened through no link: on Unix from
    /// this folder's handle, on Windows by its path, as a folder that is no
    /// junction itself and whose handle says it is at that path.
    #[cfg(unix)]
    fn child(&self, name: &str) -> Option<Self> {
        use rustix::fs::{Mode, OFlags, openat};
        let dir = openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        Some(Self {
            path: self.path.join(name),
            dir: std::fs::File::from(dir),
        })
    }

    #[cfg(windows)]
    fn child(&self, name: &str) -> Option<Self> {
        let dir = open_verified_subdir(&self.path, std::ffi::OsStr::new(name))?;
        Some(Self {
            path: self.path.join(name),
            dir,
        })
    }

    /// Whether this folder holds a `.git`, whatever that is.
    #[cfg(unix)]
    pub(crate) fn holds_git(&self) -> bool {
        rustix::fs::statat(&self.dir, ".git", rustix::fs::AtFlags::SYMLINK_NOFOLLOW).is_ok()
    }

    #[cfg(windows)]
    pub(crate) fn holds_git(&self) -> bool {
        self.entries().is_ok_and(|entries| {
            entries
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(".git"))
        })
    }
}

/// The workspaces a peer may list, as `list_dir` gives a folder's folders:
/// each one that opens as a folder now (`OpenFolder`), outside River Pilot's
/// own directories, and under no other of them, under `path`, the default
/// workspace's, or none where this host has neither that nor a home.
async fn peer_workspace_roots(core: &Core, path: String) -> Result<Value> {
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    tokio::task::spawn_blocking(move || {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let listable: Vec<&PathBuf> = workspaces
            .iter()
            .filter(|workspace| {
                !crate::remote_control::has_forbidden_dot_component(workspace)
                    && check_peer_path_confinement(
                        workspace,
                        &workspaces,
                        &strict_denied,
                        &data_denied,
                    )
                    .is_ok()
            })
            .collect();
        let mut roots: Vec<(String, &PathBuf, bool)> = listable
            .iter()
            .filter(|workspace| {
                !listable
                    .iter()
                    .any(|other| other != *workspace && workspace.starts_with(other))
            })
            .filter_map(|workspace| {
                let name = workspace.file_name()?.to_str()?.to_owned();
                let is_git_repo = OpenFolder::open(workspace)?.holds_git();
                Some((name, *workspace, is_git_repo))
            })
            .collect();
        roots.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.1.cmp(b.1))
        });
        roots.truncate(crate::remote_control::LIST_DIR_LIMIT);
        let entries: Vec<Value> = roots
            .into_iter()
            .map(|(name, workspace, is_git_repo)| {
                json!({
                    "name": name,
                    "path": workspace.to_string_lossy(),
                    "isGitRepo": is_git_repo,
                })
            })
            .collect();
        json!({ "path": path, "entries": entries, "roots": true })
    })
    .await
    .context("Joining the listing of a peer's workspaces")
}

async fn confine_peer_workspace_dir(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    cwd: &str,
) -> Result<Option<PathBuf>> {
    confine_peer_target(core, actor, shared_client, PathBuf::from(cwd)).await
}

pub(crate) async fn confine_peer_document_path(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    path: &str,
    cwd: &str,
) -> Result<Option<PathBuf>> {
    confine_peer_target(core, actor, shared_client, join_document_path(path, cwd)).await
}

async fn confine_peer_image_path(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    path: &str,
    cwd: &str,
) -> Result<Option<ConfinedImageTarget>> {
    let target = join_document_path(path, cwd);
    ensure!(
        !has_git_metadata_component(&target),
        "Image read refuses Git metadata path: {}",
        target.display()
    );
    match actor {
        Actor::User if !shared_client => {
            if let Ok(resolved) = resolve_for_confinement(&target) {
                ensure!(
                    !has_git_metadata_component(&resolved),
                    "Image read refuses Git metadata path: {}",
                    resolved.display()
                );
            }
            return Ok(None);
        }
        Actor::User | Actor::Peer(_) | Actor::RemoteControl => {}
        other => bail!(
            "{} may not access workspace documents on this host",
            other.describe()
        ),
    }
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    let tmpdir_parent = crate::agent::tmpdir_parent(core);
    let tmpdir_record = crate::agent::tmpdir_record(core);
    let confined = tokio::task::spawn_blocking(move || -> Result<ConfinedImageTarget> {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let allowed_image_roots =
            river_pilot_verified_image_roots(&root, &tmpdir_parent, &tmpdir_record);
        let target = check_peer_image_path_confinement(
            &target,
            &workspaces,
            &strict_denied,
            &data_denied,
            allowed_image_roots,
        )?;
        let resolved = match &target {
            ConfinedImageTarget::Anchored { resolved, .. }
            | ConfinedImageTarget::Workspace(resolved) => resolved,
        };
        ensure!(
            !has_git_metadata_component(resolved),
            "Image read refuses Git metadata path: {}",
            resolved.display()
        );
        Ok(target)
    })
    .await
    .context("Joining peer image confinement check")??;
    Ok(Some(confined))
}

pub(crate) fn has_git_metadata_component(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case(".git"))
}

fn read_saved_attachment_slice(
    root: &Path,
    path: &str,
    offset: u64,
    length: usize,
) -> Result<files::AttachmentSlice> {
    ensure!(
        (1..=files::MAX_ATTACHMENT_SLICE_BYTES).contains(&length),
        "Attachment slice length must be between 1 byte and 2 MiB"
    );
    let target = PathBuf::from(crate::snapshot::current_attachment_path(path));
    // SaveAttachment and thread handoff write direct children. Check this
    // before resolving anything the caller names, even a workspace file.
    ensure!(
        target.is_absolute()
            && target.parent() == Some(root.join("attachments").as_path())
            && !has_git_metadata_component(&target),
        "Only saved attachments can be downloaded"
    );
    let name = target.file_name().context("Missing attachment name")?;
    #[cfg(windows)]
    ensure!(
        !name.to_string_lossy().contains(':'),
        "Invalid attachment name"
    );
    let (strict, data) = river_pilot_protected_roots(root);
    let ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = check_peer_image_path_confinement(
        &target,
        &[],
        &strict,
        &data,
        river_pilot_verified_attachment_roots(root),
    )?
    else {
        bail!("Attachment is not in the verified store");
    };
    ensure!(
        relative == Path::new(name) && !has_git_metadata_component(&resolved),
        "The saved attachment path changed"
    );
    let (file, metadata) =
        files::open_regular_anchored(&root_dir, &relative, &resolved, "Attachment")?;
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&metadata);
    #[cfg(windows)]
    let links = file_information(&file)
        .context("Inspecting attachment links")?
        .nNumberOfLinks;
    ensure!(links == 1, "Refusing a hard-linked attachment");
    ensure!(
        metadata.len() <= ATTACHMENT_LIMIT as u64,
        "Attachment exceeds 20 MiB"
    );
    files::read_revisioned_slice(
        file,
        &metadata,
        Path::new(path),
        offset,
        length,
        "Attachment",
    )
}

async fn confine_peer_attachment_preview_path(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    path: &str,
    cwd: &str,
) -> Result<Option<ConfinedImageTarget>> {
    let target = join_document_path(path, cwd);
    ensure!(
        !has_git_metadata_component(&target),
        "Attachment preview refuses Git metadata path: {}",
        target.display()
    );
    match actor {
        Actor::User if !shared_client => {
            if let Ok(resolved) = resolve_for_confinement(&target) {
                ensure!(
                    !has_git_metadata_component(&resolved),
                    "Attachment preview refuses Git metadata path: {}",
                    resolved.display()
                );
            }
            return Ok(None);
        }
        Actor::User | Actor::Peer(_) | Actor::RemoteControl => {}
        other => bail!(
            "{} may not access workspace documents on this host",
            other.describe()
        ),
    }
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    let confined = tokio::task::spawn_blocking(move || -> Result<ConfinedImageTarget> {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let allowed_attachment_roots = river_pilot_verified_attachment_roots(&root);
        let target = check_peer_image_path_confinement(
            &target,
            &workspaces,
            &strict_denied,
            &data_denied,
            allowed_attachment_roots,
        )?;
        let resolved = match &target {
            ConfinedImageTarget::Anchored { resolved, .. }
            | ConfinedImageTarget::Workspace(resolved) => resolved,
        };
        ensure!(
            !has_git_metadata_component(resolved),
            "Attachment preview refuses Git metadata path: {}",
            resolved.display()
        );
        Ok(target)
    })
    .await
    .context("Joining peer attachment preview confinement check")??;
    Ok(Some(confined))
}

async fn confine_peer_media_path(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    path: &str,
    cwd: &str,
) -> Result<Option<ConfinedImageTarget>> {
    let target = join_document_path(path, cwd);
    ensure!(
        !has_git_metadata_component(&target),
        "Media read refuses Git metadata path: {}",
        target.display()
    );
    match actor {
        Actor::User if !shared_client => {
            if let Ok(resolved) = resolve_for_confinement(&target) {
                ensure!(
                    !has_git_metadata_component(&resolved),
                    "Media read refuses Git metadata path: {}",
                    resolved.display()
                );
            }
            return Ok(None);
        }
        Actor::User | Actor::Peer(_) | Actor::RemoteControl => {}
        other => bail!(
            "{} may not access workspace documents on this host",
            other.describe()
        ),
    }
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    let tmpdir_parent = crate::agent::tmpdir_parent(core);
    let tmpdir_record = crate::agent::tmpdir_record(core);
    let confined = tokio::task::spawn_blocking(move || -> Result<ConfinedImageTarget> {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let allowed_roots = river_pilot_verified_image_roots(&root, &tmpdir_parent, &tmpdir_record);
        let target = check_peer_image_path_confinement(
            &target,
            &workspaces,
            &strict_denied,
            &data_denied,
            allowed_roots,
        )?;
        let resolved = match &target {
            ConfinedImageTarget::Anchored { resolved, .. }
            | ConfinedImageTarget::Workspace(resolved) => resolved,
        };
        ensure!(
            !has_git_metadata_component(resolved),
            "Media read refuses Git metadata path: {}",
            resolved.display()
        );
        Ok(target)
    })
    .await
    .context("Joining peer media confinement check")??;
    Ok(Some(confined))
}

async fn confine_peer_rename_paths(
    core: &Core,
    actor: &Actor,
    shared_client: bool,
    path: &str,
    cwd: &str,
    name: &str,
) -> Result<Option<(PathBuf, PathBuf)>> {
    match actor {
        Actor::User if !shared_client => return Ok(None),
        Actor::User | Actor::Peer(_) => {}
        other => bail!(
            "{} may not rename workspace documents on this host",
            other.describe()
        ),
    }
    if name.trim().is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
        bail!("Document name must be a nonempty basename without directory separators: {name:?}");
    }
    let source = join_document_path(path, cwd);
    let name = name.to_owned();
    let raw_workspaces = owned_raw_workspaces(core)?;
    let root = core.state.root.clone();
    let pair = tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
        let workspaces = resolve_owned_workspaces(raw_workspaces);
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let (src_resolved, src_workspaces) =
            check_peer_path_confinement(&source, &workspaces, &strict_denied, &data_denied)?;
        let destination = src_resolved.with_file_name(&name);
        let (_dest_resolved, dest_workspaces) =
            check_peer_path_confinement(&destination, &workspaces, &strict_denied, &data_denied)?;
        let shared_workspace = src_workspaces
            .iter()
            .any(|ws| *ws != src_resolved && dest_workspaces.contains(ws));
        ensure!(
            shared_workspace,
            "Peer document rename denied: source and destination must stay inside the same bound workspace"
        );
        Ok((src_resolved, destination))
    })
    .await
    .context("Joining peer document rename confinement check")??;
    Ok(Some(pair))
}

/// Evaluates one call line from a session and returns its serialized JSON reply
/// frame without coupling execution to socket delivery.
pub async fn eval_call(
    core: &Core,
    line: &str,
    actor: Actor,
    watches: Option<&Watches>,
) -> Result<std::sync::Arc<str>> {
    let reply = match serde_json::from_str::<Call>(line) {
        Ok(Call { id, request }) => {
            let name = request.name();
            match handle_in(core, actor, request, watches).await {
                Ok(ok) => Frame::Reply {
                    id,
                    ok: Some(ok),
                    error: None,
                },
                Err(error) => {
                    debug!(id, request = name, error = %format!("{error:#}"), "session call failed");
                    Frame::Reply {
                        id,
                        ok: None,
                        // A session client parks no call that may have run.
                        error: Some(crate::link::serve::as_told(
                            crate::errors::refusal(&error),
                            false,
                        )),
                    }
                }
            }
        }
        Err(error) => {
            let id = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|value| value["id"].as_u64())
                .unwrap_or(0);
            Frame::Reply {
                id,
                ok: None,
                error: Some(format!("malformed session call: {error}")),
            }
        }
    };
    Ok(serde_json::to_string(&reply)?.into())
}

/// Answers one call line from a session on `out`.
pub async fn answer_call(
    core: &Core,
    line: &str,
    out: &tokio::sync::mpsc::Sender<std::sync::Arc<str>>,
    actor: Actor,
    watches: Option<&Watches>,
) -> Result<()> {
    let reply = eval_call(core, line, actor, watches).await?;
    out.send(reply).await.context("the session writer is gone")
}

#[cfg(test)]
mod phone_pair_offer_tests {
    use super::*;

    #[tokio::test]
    async fn routed_to_never_forwards_phone_pair_offer() -> Result<()> {
        struct StubPeer;
        impl crate::peers::Session for StubPeer {
            fn request(
                &self,
                _: Request,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
            {
                Box::pin(async { Ok(Value::Null) })
            }
            fn connected(&self) -> bool {
                true
            }
            fn state(&self) -> Value {
                json!({"state": "connected"})
            }
        }
        let root = tempfile::tempdir()?;
        let core = crate::projector_tests::core(root.path())?;
        core.state
            .peers
            .register(std::sync::Arc::new(crate::peers::Peer::new(
                "peer-1".into(),
                "dev-vm".into(),
                std::sync::Arc::new(StubPeer),
            )))?;
        let req = Request::PhonePairOffer {
            public_key: "key".into(),
        };
        assert_eq!(req.requires(), Some(crate::link::PHONE_PAIR_OFFER));
        assert!(!req.replay_safe());
        assert!(req.only_while_connected());
        assert!(routed_to(&core, req)?.is_none());
        Ok(())
    }
}
