#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::collections::HashMap;

use std::ops::Not;

use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::thread_refs::mark as thread_ref;
use crate::{
    agent::Turn,
    app::Core,
    delegation::RequestState,
    journal::JournalActor,
    model::{
        Attachment, Item, ItemKind, ItemState, Placement, RuntimeEvent, ScrollAnchor, SetupState,
        Skill, Status, Thread,
    },
    queue::{self, Delivery, QueuedMessage},
};

/// What the window, a phone or a peer asks of this host. Every field that
/// names a thread is marked with `thread_refs::mark`: the window sends none
/// naming a thread its host has not confirmed (`thread_refs`).
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    SelectThread {
        #[schemars(transform = thread_ref)]
        id: Option<String>,
    },
    SetModel {
        #[schemars(transform = thread_ref)]
        id: String,
        model: String,
        effort: String,
        #[serde(default)]
        window: u64,
        #[serde(default, rename = "contextWindow", alias = "context_window")]
        context_window: Option<u64>,
    },
    SetTitle {
        #[schemars(transform = thread_ref)]
        id: String,
        title: String,
    },
    SetUnread {
        #[schemars(transform = thread_ref)]
        id: String,
        unread: bool,
        /// What the reader showed, set on a read of a peer thread: the
        /// owner keeps the thread unread unless it is still that process and
        /// has not raised it since.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seen: Option<Seen>,
    },
    DismissNeed {
        #[schemars(transform = thread_ref)]
        id: String,
        need: String,
        #[serde(default)]
        version: Option<String>,
    },
    RestoreNeed {
        #[schemars(transform = thread_ref)]
        id: String,
        need: String,
        #[serde(default)]
        version: Option<String>,
    },
    /// The user marks a declared action done: it resolves, as the thread's
    /// own `resolve_need` would.
    CompleteNeed {
        #[schemars(transform = thread_ref)]
        id: String,
        need: String,
        #[serde(default)]
        version: Option<String>,
    },
    DismissAlert {
        #[schemars(transform = thread_ref)]
        id: String,
        item: String,
    },
    DismissError {
        #[schemars(transform = thread_ref)]
        id: String,
        item: String,
    },
    /// An error the window hit on a thread, for that thread's agent.
    ReportError {
        #[schemars(transform = thread_ref)]
        id: String,
        error: String,
    },
    DismissNotice {
        notice: String,
    },
    SetInstructions {
        #[schemars(transform = thread_ref)]
        id: String,
        instructions: String,
    },
    SetScratchpad {
        #[schemars(transform = thread_ref)]
        id: String,
        text: String,
        revision: u64,
    },
    OpenDocument {
        #[schemars(transform = thread_ref)]
        id: String,
        document: String,
    },
    MoveThread {
        #[schemars(transform = thread_ref)]
        id: String,
        position: usize,
        #[serde(default)]
        warp: Option<String>,
        #[serde(default, skip_serializing_if = "Not::not")]
        raise_only: bool,
    },
    MoveWarp {
        warp: String,
        placement: Placement,
        #[schemars(transform = thread_ref)]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "crate::warps::WarpAnchor::is_member")]
        anchor: crate::warps::WarpAnchor,
    },
    CreateWarp {
        name: String,
        color: Option<u8>,
        #[serde(default)]
        #[schemars(transform = thread_ref)]
        threads: Vec<String>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            rename = "budgetLimit"
        )]
        budget_limit: Option<u64>,
    },
    UpdateWarp {
        warp: String,
        name: Option<String>,
        color: Option<u8>,
        #[serde(default, rename = "standingOrders")]
        standing_orders: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<crate::warp_budgets::WarpBudgetPatch>,
    },
    /// A read of memory, or a change to it, made by the user.
    Memory {
        op: crate::memory::MemoryOp,
    },
    /// A change to Daily, made by the user.
    Daily {
        op: crate::daily::DailyOp,
    },
    AssignWarp {
        #[schemars(transform = thread_ref)]
        id: String,
        warp: Option<String>,
    },
    DeleteWarp {
        warp: String,
    },
    FinishDelegation {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    MakeIndependent {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    /// Puts thread `id`, which has no parent, under `parent` in its warp
    /// (`Store::set_parent`); `MakeIndependent` undoes it.
    SetParent {
        #[schemars(transform = thread_ref)]
        id: String,
        #[schemars(transform = thread_ref)]
        parent: String,
    },
    ForkThread {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(default)]
        item: Option<String>,
    },
    /// Forks `id`, through `item` when given, onto the linked host whose
    /// id is `host`; the fork is that host's thread (`crate::handoff`).
    ForkToHost {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(default)]
        item: Option<String>,
        host: String,
    },
    CloseThread {
        #[schemars(transform = thread_ref)]
        id: String,
        /// Close only a thread still under its placeholder title, as the
        /// window's discard of a new thread left unused does, and answer
        /// `{"kept": true}` rather than an error for any other. Needs
        /// `link::CLOSE_IF_UNTITLED`: an older owner would close regardless.
        #[serde(
            default,
            rename = "ifUntitled",
            skip_serializing_if = "std::ops::Not::not"
        )]
        if_untitled: bool,
    },
    /// Deletes a retired thread for good; only the user may.
    DeleteThread {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    SetPlacement {
        #[schemars(transform = thread_ref)]
        id: String,
        placement: Placement,
    },
    /// A separate action so an older owner can never apply a move while
    /// ignoring the request to keep it reversible. `from` is the placement
    /// the user saw; the client supplies the same token on every retry.
    PlaceWithUndo {
        #[schemars(transform = thread_ref)]
        id: String,
        from: Placement,
        placement: Placement,
        token: String,
        /// Original gesture time in Unix milliseconds, required without a command envelope.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    UndoPlacement {
        #[schemars(transform = thread_ref)]
        id: String,
        token: String,
        /// When the user pressed Undo, required without a command envelope.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    SetHold {
        #[schemars(transform = thread_ref)]
        id: String,
        hold: String,
    },
    /// What thread `id` says it waits for once idle (`waiting.rs`). With
    /// neither, it no longer waits.
    SetWaiting {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(transform = thread_ref)]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waiting_for: Option<String>,
    },
    /// The thread `id` answers to: its `notify_user` goes there as a peer
    /// event. `None` clears it.
    SetReportsTo {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(default)]
        #[schemars(transform = thread_ref)]
        thread: Option<String>,
    },
    SetPersistent {
        #[schemars(transform = thread_ref)]
        id: String,
        persistent: Option<crate::model::Persistence>,
    },
    /// The user marks a thread as acting for them, or stops it.
    SetDelegate {
        #[schemars(transform = thread_ref)]
        id: String,
        delegate: bool,
    },
    /// Enable or disable Code Mode (`exec` QuickJS subprocess + RISC toolset) on a thread.
    SetCodeMode {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(rename = "codeMode")]
        code_mode: bool,
    },
    /// Sets or clears an extension-owned boolean flag on a thread.
    SetFlag {
        #[schemars(transform = thread_ref)]
        id: String,
        flag: String,
        enabled: bool,
    },
    SaveDraft {
        #[schemars(transform = thread_ref)]
        id: String,
        draft: Option<String>,
        scroll: Option<f64>,
        #[serde(rename = "scrollAnchor")]
        scroll_anchor: Option<ScrollAnchor>,
    },
    Send {
        #[schemars(transform = thread_ref)]
        id: String,
        #[serde(default)]
        request: Option<String>,
        prompt: String,
        #[serde(default)]
        skills: Vec<Skill>,
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// `steer` joins the running turn; `queue` waits for it to end, for
        /// the send-after-turn key and for every released client's Queue.
        #[serde(default)]
        delivery: Delivery,
        /// Provenance and structured payload when sent from an interactive HTML
        /// preview (`link::PAGE_REPLY`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<Box<crate::message::PageReply>>,
    },
    Resume {
        #[schemars(transform = thread_ref)]
        id: String,
        request: String,
    },
    EditQueued {
        #[schemars(transform = thread_ref)]
        id: String,
        request: String,
        prompt: Option<String>,
        #[serde(default)]
        attachments: Option<Vec<Attachment>>,
        editing: bool,
    },
    DeleteQueued {
        #[schemars(transform = thread_ref)]
        id: String,
        request: String,
    },
    SendQueued {
        #[schemars(transform = thread_ref)]
        id: String,
        request: String,
        delivery: Delivery,
        prompt: Option<String>,
        #[serde(default)]
        attachments: Option<Vec<Attachment>>,
    },
    Stop {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    /// Clears a thread's history and scratchpad and has it rebuild its
    /// situation from live state. Its instructions, standing orders,
    /// watches, board items and pull requests stay.
    Roll {
        #[schemars(transform = thread_ref)]
        id: String,
        /// Why, or what to look at first; the thread reads it.
        #[serde(default)]
        note: String,
    },
    /// Stops every running turn and pauses every persistent thread's tick,
    /// including threads that act for the user when `include_acting`;
    /// what it paused is marked so `ResumeAll` can release exactly that.
    StopAll {
        #[serde(default = "default_true")]
        include_acting: bool,
    },
    /// Releases the threads `StopAll` paused: ticks re-arm, and threads it
    /// interrupted mid-turn resume.
    ResumeAll,
    /// Ends the thread's session at once and puts the thread on hold.
    KillThread {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    /// `KillThread`, and every process the thread's tools started is
    /// terminated as well, including ones that left their process group. A
    /// separate action, so a daemon without it refuses it instead of killing
    /// only the thread.
    KillThreadAndTools {
        #[schemars(transform = thread_ref)]
        id: String,
    },
    /// `KillThread`, or with `tools` `KillThreadAndTools`, once per `kill`:
    /// an id the window makes at the click and sends again, unchanged, until
    /// it hears an answer. A repeat runs nothing: it answers with the thread
    /// once the kill is done, the kill's error if it failed, or "kill still
    /// in progress". `at` is the click, in Unix milliseconds; a kill older
    /// than `KILLS_RUN_FOR`, or more than `KILLS_AHEAD` in this daemon's
    /// future, is refused. A separate action, so a daemon without it refuses
    /// it instead of running each repeat as a new kill.
    KillRequest {
        #[schemars(transform = thread_ref)]
        id: String,
        kill: String,
        #[serde(default)]
        tools: bool,
        at: i64,
    },
    CancelTool {
        #[schemars(transform = thread_ref)]
        id: String,
        call: String,
    },
    Approve {
        #[schemars(transform = thread_ref)]
        id: String,
        request: String,
        allow: bool,
        #[serde(default)]
        answers: HashMap<String, String>,
        /// Also allow, for the rest of thread `id`, every call the rule
        /// behind this request would hold. Only the user may.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        for_thread: bool,
    },
    /// The user takes back a rule a thread was allowed for its whole life
    /// (`Thread::allowed`); the thread asks again.
    RevokeGrant {
        #[schemars(transform = thread_ref)]
        id: String,
        rule: crate::model::ApprovalRule,
    },
    SetView {
        #[serde(flatten)]
        patch: ViewPatch,
    },
    SetConfig {
        patch: Value,
    },
    /// Legacy action from older clients that configured usage analytics.
    /// Accepted and ignored without error so older windows do not break.
    SetUsage {},
    PreviewSound {
        sound: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentAction {
    OpenDocument {
        document: String,
    },
    SetPlacement {
        placement: Placement,
    },
    SetHold {
        hold: String,
    },
    SetWaiting {
        /// set_waiting: the ID of the thread you wait for. Ends when it sends
        /// you something, and with a new request.
        #[serde(default)]
        thread: Option<String>,
        /// set_waiting: anyone or anything else you wait for, in a few plain
        /// words that finish "Waiting for …". Ends with your next turn.
        #[serde(default)]
        waiting_for: Option<String>,
    },
    SetTitle {
        /// Thread name, ≤40 characters; put task details in the prompt.
        #[serde(deserialize_with = "crate::tools::deserialize_title")]
        title: String,
    },
}

impl AgentAction {
    pub fn into_action(self, id: String) -> Action {
        match self {
            Self::OpenDocument { document } => Action::OpenDocument { id, document },
            Self::SetPlacement { placement } => Action::SetPlacement { id, placement },
            Self::SetHold { hold } => Action::SetHold { id, hold },
            Self::SetWaiting {
                thread,
                waiting_for,
            } => Action::SetWaiting {
                id,
                thread,
                waiting_for,
            },
            Self::SetTitle { title } => Action::SetTitle { id, title },
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub enum Actor {
    User,
    Agent(String),
    /// A paired phone (`crate::phones`).
    RemoteControl,
    /// A linked daemon forwarding its user's request; the host id.
    Peer(String),
    /// A thread doing what the user could do on another thread, by the
    /// authority `Store::authority_over` found (`warp op=act`).
    OnBehalf {
        agent: String,
        authority: crate::delegation::Authority,
    },
}

impl Actor {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::User => "the user",
            Self::Agent(_) => "an agent",
            Self::RemoteControl => "remote control",
            Self::Peer(_) => "a linked daemon",
            Self::OnBehalf { .. } => "a thread acting with your authority",
        }
    }

    fn journal_actor(&self) -> JournalActor {
        match self {
            Self::Agent(id) | Self::OnBehalf { agent: id, .. } => JournalActor::Thread(id.clone()),
            Self::User | Self::RemoteControl | Self::Peer(_) => JournalActor::Human,
        }
    }

    /// The user: at this window, a phone, or a linked daemon's window.
    fn human(&self) -> bool {
        self.journal_actor() == JournalActor::Human
    }

    /// The user made this action themself: at this window, a phone or a
    /// linked daemon's window, or through a thread acting for them. Their
    /// delivery carries along a steer they are editing again, as their
    /// own send always has (`queue::submit_as`); every other one leaves it.
    pub(crate) fn for_user(&self) -> bool {
        self.human()
            || matches!(
                self,
                Self::OnBehalf {
                    authority: crate::delegation::Authority::ActsForUser,
                    ..
                }
            )
    }

    fn thread(&self) -> Option<&str> {
        match self {
            Self::Agent(id) => Some(id),
            Self::User | Self::RemoteControl | Self::Peer(_) | Self::OnBehalf { .. } => None,
        }
    }
}

/// What `Actor::OnBehalf` may do on another thread: a parent or captain
/// runs its worker's lifecycle; a thread acting for the user also changes
/// its settings and answers for the user.
pub fn on_behalf_permits(authority: crate::delegation::Authority, action: &Action) -> bool {
    // Replacing a queued request's text or attachments keeps its sender, so
    // it speaks as that sender: only a thread acting for the user may.
    let rewrites = matches!(
        action,
        Action::EditQueued {
            prompt: Some(_),
            ..
        } | Action::EditQueued {
            attachments: Some(_),
            ..
        } | Action::SendQueued {
            prompt: Some(_),
            ..
        } | Action::SendQueued {
            attachments: Some(_),
            ..
        }
    );
    if rewrites {
        return authority == crate::delegation::Authority::ActsForUser;
    }
    let lifecycle = matches!(
        action,
        Action::Resume { .. }
            | Action::Stop { .. }
            | Action::Roll { .. }
            | Action::KillThread { .. }
            | Action::KillThreadAndTools { .. }
            | Action::KillRequest { .. }
            | Action::CancelTool { .. }
            | Action::EditQueued { .. }
            | Action::DeleteQueued { .. }
            | Action::SendQueued { .. }
            | Action::SetPlacement { .. }
            | Action::SetHold { .. }
            | Action::SetPersistent { .. }
            | Action::DismissAlert { .. }
            | Action::DismissError { .. }
            | Action::SetUnread { .. }
    );
    let for_user = matches!(
        action,
        Action::Approve {
            for_thread: false,
            allow,
            request,
            ..
        } if !allow || !crate::team_sharing::is_human_only_approval_id(request)
    ) || matches!(
        action,
        Action::SetModel { .. }
            | Action::SetTitle { .. }
            | Action::SetInstructions { .. }
            | Action::MakeIndependent { .. }
            | Action::SetParent { .. }
            | Action::DismissNeed { .. }
            | Action::RestoreNeed { .. }
            | Action::CompleteNeed { .. }
            | Action::SetReportsTo { .. }
            | Action::MoveThread { .. }
            | Action::MoveWarp { .. }
    );
    lifecycle || (for_user && authority == crate::delegation::Authority::ActsForUser)
}

/// The row a hub's window showed when the user read a peer thread.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    /// The row's `unread_rev`; 0 for a row from before the owner counted.
    pub unread_rev: u64,
    /// The owner's `link::INSTANCE` the count belongs to.
    pub instance: String,
}

impl Seen {
    /// Whether the owner holds nothing the reader did not see: the same
    /// process, raised no further.
    fn current(&self, instance: &str, unread_rev: Option<u64>) -> bool {
        self.instance == instance && unread_rev.unwrap_or(0) <= self.unread_rev
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub selected: Option<String>,
    pub settings_open: bool,
    pub record_tab: String,
    pub activity_open: bool,
    pub palette_open: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ViewPatch {
    pub settings_open: Option<bool>,
    pub record_tab: Option<String>,
    pub activity_open: Option<bool>,
    pub palette_open: Option<bool>,
}

impl Action {
    pub fn name(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|value| value["action"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{self:?}"))
    }

    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::SelectThread { id } => id.as_deref(),
            Self::SetModel { id, .. }
            | Self::SetTitle { id, .. }
            | Self::SetUnread { id, .. }
            | Self::DismissNeed { id, .. }
            | Self::RestoreNeed { id, .. }
            | Self::CompleteNeed { id, .. }
            | Self::DismissAlert { id, .. }
            | Self::DismissError { id, .. }
            | Self::ReportError { id, .. }
            | Self::SetInstructions { id, .. }
            | Self::SetScratchpad { id, .. }
            | Self::OpenDocument { id, .. }
            | Self::MoveThread { id, .. }
            | Self::AssignWarp { id, .. }
            | Self::FinishDelegation { id }
            | Self::MakeIndependent { id }
            | Self::SetParent { id, .. }
            | Self::ForkThread { id, .. }
            | Self::ForkToHost { id, .. }
            | Self::CloseThread { id, .. }
            | Self::DeleteThread { id }
            | Self::SetPlacement { id, .. }
            | Self::PlaceWithUndo { id, .. }
            | Self::UndoPlacement { id, .. }
            | Self::SetHold { id, .. }
            | Self::SetWaiting { id, .. }
            | Self::SetReportsTo { id, .. }
            | Self::SetPersistent { id, .. }
            | Self::SetDelegate { id, .. }
            | Self::SetCodeMode { id, .. }
            | Self::SetFlag { id, .. }
            | Self::SaveDraft { id, .. }
            | Self::Send { id, .. }
            | Self::Resume { id, .. }
            | Self::EditQueued { id, .. }
            | Self::DeleteQueued { id, .. }
            | Self::SendQueued { id, .. }
            | Self::Stop { id }
            | Self::Roll { id, .. }
            | Self::KillThread { id }
            | Self::KillThreadAndTools { id }
            | Self::KillRequest { id, .. }
            | Self::CancelTool { id, .. }
            | Self::Approve { id, .. }
            | Self::RevokeGrant { id, .. } => Some(id),
            Self::SetView { .. }
            | Self::DismissNotice { .. }
            | Self::StopAll { .. }
            | Self::ResumeAll
            | Self::SetConfig { .. }
            | Self::SetUsage { .. }
            | Self::PreviewSound { .. }
            | Self::MoveWarp { .. }
            | Self::CreateWarp { .. }
            | Self::UpdateWarp { .. }
            | Self::Memory { .. }
            | Self::Daily { .. }
            | Self::DeleteWarp { .. } => None,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Whether a command (`crate::receipts`) may wrap `action`: one a phone
/// may send, or one a daemon names a capability for.
pub fn commandable(action: &Action) -> bool {
    permitted(&Actor::RemoteControl, action) || command_capability(action).is_some()
}

/// The capability a daemon lists when it runs a command wrapping `action`,
/// for an action a phone may not send. A daemon from before it refuses
/// such a command, so a client sends the bare action to it.
pub fn command_capability(action: &Action) -> Option<&'static str> {
    match action {
        Action::SetTitle { .. } => Some(crate::link::COMMAND_SET_TITLE),
        Action::SetPlacement { .. } => Some(crate::link::COMMAND_SET_PLACEMENT),
        _ => None,
    }
}

pub fn permitted(actor: &Actor, action: &Action) -> bool {
    match actor {
        Actor::User => true,
        // Memory is managed by the user on the host that keeps it: a linked
        // daemon neither records a directive in the user's name nor reads
        // the store.
        Actor::Peer(_) => !matches!(
            action,
            Action::SelectThread { .. }
                | Action::SetView { .. }
                | Action::SetConfig { .. }
                | Action::SetUsage { .. }
                | Action::Memory { .. }
        ),
        Actor::Agent(owner) => match action {
            Action::OpenDocument { id, .. }
            | Action::SetPlacement { id, .. }
            | Action::SetHold { id, .. }
            | Action::SetWaiting { id, .. }
            | Action::SetPersistent { id, .. }
            | Action::SetTitle { id, .. } => id == owner,
            _ => false,
        },
        Actor::OnBehalf { authority, .. } => on_behalf_permits(*authority, action),
        Actor::RemoteControl => match action {
            Action::Send { .. }
            | Action::Stop { .. }
            | Action::StopAll { .. }
            | Action::ResumeAll
            | Action::KillThread { .. }
            | Action::KillThreadAndTools { .. }
            | Action::KillRequest { .. }
            | Action::CancelTool { .. }
            | Action::Approve {
                for_thread: false, ..
            }
            | Action::SetUnread { .. }
            | Action::Resume { .. }
            | Action::EditQueued { .. }
            | Action::DeleteQueued { .. }
            | Action::SendQueued { .. }
            | Action::DismissNeed { .. }
            | Action::RestoreNeed { .. }
            | Action::CompleteNeed { .. }
            | Action::DismissAlert { .. }
            | Action::DismissError { .. }
            | Action::SetModel { .. }
            | Action::SetPlacement { .. }
            | Action::PlaceWithUndo { .. }
            | Action::UndoPlacement { .. }
            // The phone rearranges and renames warps from a sheet; threads stay in the desktop's order.
            | Action::MoveWarp { .. }
            | Action::UpdateWarp { budget: None, .. } => true,
            Action::UpdateWarp {
                budget: Some(_), ..
            }
            | Action::SelectThread { .. }
            | Action::ReportError { .. }
            | Action::DismissNotice { .. }
            | Action::SetTitle { .. }
            | Action::SetInstructions { .. }
            | Action::SetScratchpad { .. }
            | Action::OpenDocument { .. }
            | Action::MoveThread { .. }
            | Action::CreateWarp { .. }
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
            | Action::SetHold { .. }
            | Action::SetWaiting { .. }
            | Action::SetReportsTo { .. }
            | Action::SetPersistent { .. }
            | Action::SetDelegate { .. }
            | Action::SetCodeMode { .. }
            | Action::Roll { .. }
            | Action::SetFlag { .. }
            | Action::SaveDraft { .. }
            | Action::SetView { .. }
            | Action::SetConfig { .. }
            | Action::SetUsage { .. }
            | Action::Approve {
                for_thread: true, ..
            }
            | Action::RevokeGrant { .. }
            | Action::PreviewSound { .. } => false,
        },
    }
}

/// A phone's `send` always steers: the phone apps have no queue, and a build
/// that asks for `queue`, or names no delivery, steers as well. Applied after
/// a command's receipt is matched, which holds the request as the phone sent
/// it.
pub(crate) fn steer_from_phone(actor: &Actor, action: &mut Action) {
    if matches!(actor, Actor::RemoteControl)
        && let Action::Send { delivery, .. } = action
    {
        *delivery = match *delivery {
            Delivery::QueueAfterTurn => Delivery::Queue,
            _ => Delivery::Steer,
        };
    }
}

pub(crate) fn move_or_assign(
    c: &Core,
    a: &Actor,
    id: &str,
    w: Option<&str>,
    pos: Option<usize>,
) -> Result<Vec<Thread>> {
    let g = crate::team_sharing::rpcs::lock_share_mutations();
    let mut st = c.state.store.lock();
    let old_warp = st.find_thread(id)?.and_then(|t| t.warp);
    let auth = crate::team_sharing::WarpWriteAuth::for_actor(c, &st, a);
    let op = pos.map_or("assign_warp", |_| "move_thread");
    let moved = st.with_journal_actor(a.journal_actor(), |st| {
        st.atomically(op, |st| {
            let in_w = |m: &String| {
                st.find_thread(m)
                    .ok()
                    .flatten()
                    .is_none_or(|t| t.warp.as_deref() == w)
            };
            let same = pos.is_some() && st.family(id)?.iter().all(in_w);
            let out = match pos {
                Some(p) if same => st.reorder_positions(id, p)?,
                _ => st.set_thread_warp(id, w, pos, (&auth, &g))?,
            };
            st.count_move(id, out)
        })
    })?;
    drop(st);
    if let Some(old) = old_warp.filter(|o| Some(o.as_str()) != w) {
        c.state.warp_budget_waits.wake(&old, false);
    }
    crate::warp_budgets::reconcile_orphaned(c);
    Ok(moved)
}

/// Refuses `action` when `actor` may not take it.
pub fn authorize(actor: &Actor, action: &Action) -> Result<()> {
    if permitted(actor, action) {
        return Ok(());
    }
    match actor {
        Actor::RemoteControl => bail!(
            "Remote control may only send, stop, approve, answer, change the model or placement, arrange warps, and manage the queue; {} is desktop-only",
            action.name()
        ),
        Actor::OnBehalf { authority, .. } => bail!(
            "A thread that is this thread's {} may not {}; only a thread acting for the user may",
            authority.label(),
            action.name()
        ),
        _ => bail!(
            "Agents may only change their own thread's document, placement, hold, persistence, or title"
        ),
    }
}

/// The shared daemon that owns warp `warp` here, if one does: what is done
/// to that warp is that host's to do.
fn shared_warp_host(core: &Core, warp: &str) -> Option<String> {
    core.state
        .store
        .lock()
        .warp(warp)
        .ok()
        .and_then(|warp| warp.shared_host)
}

/// The linked host that makes a warp of `threads`, when they are all its:
/// it writes the warp and moves them in one transaction, and this daemon
/// takes the warp in as it replicates that host's rows. `None` when they
/// are all this daemon's. Threads on several hosts are refused before
/// anything is written: no one host could make the warp with all of them.
fn warp_home(core: &Core, threads: &[String]) -> Result<Option<String>> {
    // Read before the store is held: a host away is looked up in it.
    let shared = crate::peers::shared_hosts(core);
    let store = core.state.store.lock();
    let mut homes: Vec<Option<String>> = Vec::new();
    for id in threads {
        let thread = store
            .find_thread(id)?
            .with_context(|| format!("Thread {id} not found; no warp was made"))?;
        let home = (!store.owns(&thread)).then_some(thread.host);
        if !homes.contains(&home) {
            homes.push(home);
        }
    }
    match homes.as_slice() {
        [] => Ok(None),
        [home] => Ok(home.clone()),
        several => match several
            .iter()
            .flatten()
            .filter(|host| shared.contains(*host))
            .count()
        {
            0 => bail!(
                "Threads on different hosts cannot be combined into one new warp; no warp was made. Make it with one host's threads, then move the others into it"
            ),
            1 => bail!(
                "Threads on a shared host cannot be combined into a warp with personal threads"
            ),
            _ => bail!("Threads on different shared hosts cannot be combined into one warp"),
        },
    }
}
/// The address of a relay or a lookup can hold a password, also in a change that
/// is refused. The log says that it changed, and of the connection settings keeps
/// only switches and numbers.
fn leave_addresses_out(patch: &mut Value) {
    let Some(connections) = patch.get_mut("connections") else {
        return;
    };
    let hide = |value: &mut Value| {
        if !(value.is_null() || value.is_boolean() || value.is_number()) {
            *value = "changed".into();
        }
    };
    match connections {
        Value::Object(settings) => settings.values_mut().for_each(hide),
        other => hide(other),
    }
}

/// Does the same, as the store opens, to what an earlier version logged. Someone
/// may go back to one at any time, so it starts from where it last got to.
pub(crate) fn clean_logged_addresses(conn: &rusqlite::Connection) -> Result<()> {
    const PLACE: &str = "SELECT (SELECT coalesce(max(seq),0) FROM events),
        (SELECT through FROM maintenance WHERE task='addresses_out')";
    let (newest, through): (i64, Option<i64>) =
        conn.query_row(PLACE, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if through == Some(newest) {
        return Ok(());
    }
    let logged: Vec<(i64, String)> = conn
        .prepare(
            "SELECT seq,body FROM events INDEXED BY events_kind_thread
                WHERE json_extract(body,'$.kind')='action' AND thread_id IS NULL AND seq>?1
                AND json_type(body,'$.action.patch.connections') IS NOT NULL",
        )?
        .query_map([through.unwrap_or(0)], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (seq, body) in logged {
        let Ok(mut event) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        leave_addresses_out(&mut event["action"]["patch"]);
        let clean = event.to_string();
        if clean != body {
            conn.execute("UPDATE events SET body=?2 WHERE seq=?1", (seq, clean))?;
        }
    }
    conn.execute(
        "INSERT OR REPLACE INTO maintenance(task,through,done) VALUES('addresses_out',?1,1)",
        [newest],
    )?;
    Ok(())
}

pub fn dispatch(core: &Core, actor: Actor, action: Action) -> impl Future<Output = Result<Value>> {
    dispatch_with_receipt(core, actor, action, None)
}

pub(crate) async fn dispatch_with_receipt(
    core: &Core,
    actor: Actor,
    action: Action,
    receipt: Option<&str>,
) -> Result<Value> {
    let dispatch_started = std::time::Instant::now();
    authorize(&actor, &action)?;
    let state = &core.state;
    let mut action = match action {
        Action::SelectThread { id: Some(id) } if state.store.lock().find_thread(&id)?.is_none() => {
            tracing::debug!(%id, "selecting nothing: the selected thread was deleted");
            Action::SelectThread { id: None }
        }
        action => action,
    };
    // The thread's Stop and Kill counts as the user acted: read first, in
    // the hold of the store's lock that records the action (a Stop raises
    // them under it), before anything the action does. Every handler that
    // can release a delivery passes these on (`queue::submit`,
    // `queue::advance`, `resume_stopped`), so a Stop at any later point
    // applies to what the action releases.
    let mut pressed = None;
    if !matches!(action, Action::SaveDraft { .. } | Action::SetModel { .. }) {
        let mut store = state.store.lock();
        pressed = action.thread_id().map(|id| state.agent.epochs(id));
        if let Some(id) = action.thread_id()
            && store.find_thread(id)?.is_none()
        {
            drop(store);
            if matches!(action, Action::CloseThread { .. }) {
                core.emit(
                    "river-pilot-event",
                    json!({"kind":"threadDeleted","threadId":id}),
                )?;
                return Ok(Value::Null);
            }
            bail!("Thread {id} no longer exists");
        }
        steer_from_phone(&actor, &mut action);
        // A memory operation's text is the memory store's, redacted and
        // purgeable there; the log keeps only what was done.
        let mut logged = match &action {
            Action::Memory { op } => json!({"action": "memory", "op": op.name()}),
            action => json!(action),
        };
        if let Action::SetConfig { .. } = action
            && let Some(patch) = logged.get_mut("patch")
        {
            crate::config::redact(patch);
            leave_addresses_out(patch);
        }
        let record = json!({"kind":"action","actor":actor,"action":logged});
        store.record(action.thread_id(), &record)?;
    }
    let result = match action {
        Action::SelectThread { id } => {
            if let Some(id) = &id {
                let thread = state.store.lock().touch_thread(id)?;
                crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
            }
            state.view.lock().selected = id.clone();
            crate::peers::selection_changed(core, id.as_deref());
            emit_view(core)?;
            crate::badge::viewing(core);
            Value::Null
        }
        Action::SetView { patch } => {
            {
                let mut view = state.view.lock();
                if let Some(value) = patch.settings_open {
                    view.settings_open = value;
                }
                if let Some(value) = patch.record_tab {
                    view.record_tab = value;
                }
                if let Some(value) = patch.activity_open {
                    view.activity_open = value;
                }
                if let Some(value) = patch.palette_open {
                    view.palette_open = value;
                }
            }
            emit_view(core)?;
            Value::Null
        }
        Action::SetConfig { patch } => {
            crate::config::patch(core, patch).await?;
            Value::Null
        }
        Action::SetUsage {} => {
            json!({ "usage": false, "usageSaved": true })
        }
        Action::PreviewSound { sound } => {
            crate::notify::preview(&sound).await?;
            Value::Null
        }
        action @ Action::SetModel { .. } => set_model(core, &actor, action).await?,
        Action::SetUnread { id, unread, seen } => {
            let thread = {
                let mut store = state.store.lock();
                let instance = state.peers.instance.lock().clone();
                let unseen = match &seen {
                    Some(seen) if !unread => {
                        !seen.current(&instance, store.thread(&id)?.unread_rev)
                    }
                    _ => false,
                };
                if unseen {
                    None
                } else {
                    store.set_unread(&id, unread)?
                }
            };
            if let Some(thread) = &thread {
                crate::warps::emit_threads(core, std::slice::from_ref(thread))?;
            }
            json!(thread)
        }
        Action::DismissNeed { id, need, version } => {
            let released =
                state
                    .store
                    .lock()
                    .with_journal_actor(actor.journal_actor(), |store| {
                        let held = store.pending_question(&id)?.is_some();
                        store.set_need_dismissed(&id, &need, version.as_deref(), true)?;
                        if held {
                            store.release_held(&id)
                        } else {
                            Ok(Vec::new())
                        }
                    })?;
            crate::needs_human::emit(core)?;
            if !released.is_empty() {
                let thread = state.store.lock().thread(&id)?;
                crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
                state.agent.wake_recipients(core, &id)?;
            }
            json!({"dismissed": need})
        }
        Action::RestoreNeed { id, need, version } => {
            state
                .store
                .lock()
                .with_journal_actor(actor.journal_actor(), |store| {
                    store.set_need_dismissed(&id, &need, version.as_deref(), false)
                })?;
            crate::needs_human::emit(core)?;
            json!({"restored": need})
        }
        Action::CompleteNeed { id, need, version } => {
            state
                .store
                .lock()
                .with_journal_actor(actor.journal_actor(), |store| {
                    store.complete_need(&id, &need, version.as_deref())
                })?;
            crate::needs_human::emit(core)?;
            json!({"completed": need})
        }
        Action::DismissError { id, item } => {
            let thread = state.store.lock().dismiss_error(&id, &item)?;
            crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
            json!(thread)
        }
        Action::ReportError { id, error } => {
            let sent = crate::errors::to_agent(core, &id, &error)?;
            json!({"sent": sent})
        }
        Action::DismissNotice { notice } => json!(crate::errors::dismiss(core, &notice)?),
        Action::DismissAlert { id, item } => {
            let started = std::time::Instant::now();
            let mut store = state.store.lock();
            let lock_wait = started.elapsed();
            let result = store.dismiss_alert(&id, &item).and_then(|mut item| {
                store.set_item_seq(&mut item)?;
                Ok(item)
            });
            drop(store);
            tracing::debug!(
                thread = %id,
                alert = %item,
                dispatch_before_ms = started.duration_since(dispatch_started).as_secs_f64() * 1000.0,
                lock_wait_ms = lock_wait.as_secs_f64() * 1000.0,
                store_ms = (started.elapsed() - lock_wait).as_secs_f64() * 1000.0,
                success = result.is_ok(),
                "dismiss_alert completed"
            );
            let item = result?;
            core.emit(
                "river-pilot-event",
                json!({"kind":"item","threadId":id,"item":item}),
            )?;
            item
        }
        Action::SetTitle { id, title } => {
            patch_thread(core, &actor, &id, json!({"title":title, "untitled": false}))?
        }
        Action::SetInstructions { id, instructions } => {
            patch_thread_with(core, &actor, &id, |store| {
                let key = match store.thread(&id)?.instructions_file {
                    Some(_) => "standingOrders",
                    None => "instructions",
                };
                Ok(json!({key: instructions}))
            })?
        }
        Action::SetScratchpad { id, text, revision } => {
            let thread = state.store.lock().set_scratchpad(&id, &text, revision)?;
            crate::warps::emit_thread(core, &thread)?;
            json!(thread)
        }
        Action::OpenDocument { id, document } => {
            let document = if document == "status" {
                "needs".to_owned()
            } else {
                state.store.lock().document_ref(&document)?
            };
            let thread = patch_thread(core, &actor, &id, json!({"document":document}))?;
            core.emit("river-pilot-open-document", &id)?;
            thread
        }
        Action::FinishDelegation { id } => {
            let thread = state.store.lock().finish_delegation(&id, None)?;
            crate::warps::emit_thread(core, &thread)?;
            crate::delegation::retired(core, &id);
            if let Some(parent) = &thread.parent {
                state.store.lock().post_peer(
                    parent,
                    &id,
                    None,
                    crate::delegation::PeerKind::Message,
                    "The user accepted this delegated result. This child is finished.",
                )?;
            }
            state.agent.wake_recipients(core, &id)?;
            json!(thread)
        }
        Action::ForkThread { id, item } => {
            let mut fork = crate::fork::execute_for(core, Some(&actor), id, item).await?;
            state.store.lock().watch_created(&fork.id);
            crate::delegation::flush_watches(core, actor.thread());
            if let Actor::Peer(host) = &actor
                && !crate::fork::peer_reads_completed_forks(core, host)
            {
                let id = fork.id.clone();
                fork = await_workspace(crate::fork::LEGACY_FORK_WAIT, || {
                    state.store.lock().thread(&id)
                })
                .await
                .with_context(|| {
                    format!("Fork {id} is still copying its history; it appears on this host once the copy completes")
                })?;
            }
            json!(fork)
        }
        Action::ForkToHost { id, item, host } => {
            json!(crate::handoff::fork_to_host(core, &id, item.as_deref(), &host).await?)
        }
        Action::MakeIndependent { id } => {
            let parent = state.store.lock().thread(&id)?.parent;
            // A retired parent takes no peer events (`post_peer`), so it is
            // not told; the child is independent all the same.
            let parent = parent.filter(|parent| {
                state
                    .store
                    .lock()
                    .find_thread(parent)
                    .ok()
                    .flatten()
                    .is_some_and(|parent| parent.placement != Placement::Retired)
            });
            let thread = make_independent(core, &id)?;
            crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
            if let Some(parent) = parent {
                let event = state.store.lock().post_peer(&parent, &id, None, crate::delegation::PeerKind::Message, "The user made this child independent. Outstanding request results will still be delivered to their callers.")?;
                crate::delegation::emit_peers(core, &parent, &[event]);
                state.agent.wake_peer(core, &parent)?;
            }
            json!(thread)
        }
        Action::SetParent { id, parent } => {
            // A window's or a forwarded `warp act` reaches the thread's owner
            // (`session::routed_to`, `warps::foreign_target`); an owner that
            // cannot run it is refused by the link (`link::SET_PARENT`).
            // Nobody is told or woken: the move changes no one's work.
            let (threads, holders) = {
                let mut store = state.store.lock();
                let (thread, holders) = store.set_parent(&id, &parent)?;
                (vec![thread, store.thread(&parent)?], holders)
            };
            crate::warps::emit_threads(core, &threads)?;
            for holder in &holders {
                core.emit("river-pilot-changed", holder)?;
            }
            crate::waiting::refresh(core, &holders)?;
            json!(threads[0])
        }
        Action::DeleteThread { id } => delete_thread(core, &id).await?,
        Action::CloseThread { id, if_untitled } => {
            // A host on an older build may show this thread in a window that
            // cannot offer back unsaved editor text, so an automatic close
            // waits until no host that may observe it runs one.
            let older_host = if_untitled
                && !crate::peers::older_hosts(core, crate::link::CLOSE_IF_UNTITLED)?.is_empty();
            let _order = crate::warps::ANNOUNCE.lock();
            let deleted = {
                let mut store = state.store.lock();
                if if_untitled && (older_host || !store.thread(&id)?.untitled) {
                    None
                } else if !if_untitled && store.has_pending_placement_undo(&id)? {
                    bail!(
                        "This thread can still be moved back. Undo the move or wait for Undo to expire before closing it."
                    );
                } else {
                    store.delete_empty_thread(&id)?
                }
            };
            match deleted {
                Some(recipients) => {
                    emit_thread_deleted(core, &id, &recipients)?;
                    Value::Null
                }
                None if if_untitled => json!({"kept": true}),
                None => bail!(
                    "Only unused threads can be closed. Retire this thread to keep its saved content."
                ),
            }
        }
        Action::PlaceWithUndo {
            id,
            from,
            placement,
            token,
            ..
        } => crate::placement_undo::place(
            core,
            &id,
            from,
            placement,
            &token,
            receipt,
            pressed.context("the counts as the user acted")?,
        )?,
        Action::UndoPlacement { id, token, .. } => crate::placement_undo::undo(
            core,
            &id,
            &token,
            receipt,
            pressed.context("the counts as the user acted")?,
        )?,
        Action::SetPlacement { id, placement } => {
            let epochs = pressed.context("the counts as the user acted")?;
            if matches!(actor, Actor::Agent(_)) && placement == Placement::Retired {
                let queues = state.store.lock().queued_recipients(&id)?;
                let thread = state.store.lock().retire_after_reply(&id)?;
                if thread.placement == Placement::Retired {
                    // Retired at once (it was idle): what only it booted or used is let go of.
                    crate::simulator::lifecycle::threads_retired(core);
                }
                crate::warps::emit_thread(core, &thread)?;
                for thread_id in &queues {
                    queue::emit(core, thread_id)?;
                }
                state.agent.wake_recipients(core, &id)?;
                let mut result = json!(thread);
                result["retirement"] = json!(if !thread.retire_on_idle {
                    "retired"
                } else if thread.delegated() {
                    "after_reply_and_parent_acceptance"
                } else {
                    "after_reply"
                });
                result
            } else {
                if placement == Placement::Retired {
                    end_wait(core, &id).await?;
                }
                let patched = patch_thread(core, &actor, &id, json!({"placement":placement}))?;
                // The memory agent restored: the proposals that waited
                // unfiled while it was retired are asked for now.
                // A retired empty thread may be gone now; only a restored
                // thread is read back, for the memory agent's sake.
                let restored = (placement != Placement::Retired)
                    .then(|| state.store.lock().thread(&id))
                    .transpose()?;
                if let Some(restored) = restored {
                    resume_memory_agent(core, &restored, epochs)?;
                }
                patched
            }
        }
        Action::SetHold { id, hold } => patch_thread(core, &actor, &id, json!({"hold":hold}))?,
        Action::SetWaiting {
            id,
            thread,
            waiting_for,
        } => {
            if let Some(on) = thread.as_deref() {
                crate::peers::reject_shared_thread(core, on, "waiting for a thread")?;
            }
            let saved = state.store.lock().set_waiting(&id, thread, waiting_for)?;
            crate::warps::emit_thread(core, &saved)?;
            json!({"waiting": saved.waiting_for.is_some()})
        }
        Action::SetReportsTo { id, thread } => {
            if let Some(target) = thread.as_deref() {
                crate::peers::reject_shared_thread(
                    core,
                    target,
                    "reporting to a thread on a shared host",
                )?;
            }
            let updated = state.store.lock().set_reports_to(&id, thread)?;
            crate::warps::emit_thread(core, &updated)?;
            json!(updated)
        }
        Action::SetPersistent { id, persistent } => {
            let thread = state.store.lock().set_persistent(&id, persistent)?;
            crate::warps::emit_thread(core, &thread)?;
            crate::sleep::check_due(core);
            json!(thread)
        }
        Action::SetCodeMode { id, code_mode } => {
            patch_thread(core, &actor, &id, json!({ "codeMode": code_mode }))?
        }
        Action::SetDelegate { id, delegate } => {
            if !matches!(actor, Actor::User | Actor::Peer(_)) {
                bail!("Only the user can mark a thread as acting for them");
            }
            let (thread, revoked) = {
                let mut store = state.store.lock();
                let running_ext_rid = if delegate && store.is_running_external_team_turn(&id)? {
                    store.thread(&id)?.request_id
                } else {
                    None
                };
                let thread = store.set_delegate(&id, delegate)?;
                if delegate {
                    let canceled = store.cancel_external_team_requests_for_thread(&id)?;
                    let revoked = crate::team_sharing::RevokedExternalTurns {
                        affected_threads: (canceled > 0).then(|| id.clone()).into_iter().collect(),
                        running_external: running_ext_rid
                            .map(|rid| (id.clone(), rid))
                            .into_iter()
                            .collect(),
                        ..Default::default()
                    };
                    (store.thread(&id)?, revoked)
                } else {
                    (thread, crate::team_sharing::RevokedExternalTurns::default())
                }
            };
            if !revoked.is_empty() {
                crate::team_sharing::finish_revoked_external_turns(core, &revoked).await;
            }
            crate::warps::emit_thread(core, &thread)?;
            json!(thread)
        }
        Action::SetFlag { id, flag, enabled } => {
            if !matches!(actor, Actor::User | Actor::Peer(_)) {
                bail!("Only the user can change thread flags");
            }
            let is_local_only_flag = flag == crate::team_sharing::LOCAL_ONLY_FLAG;
            let (thread, revoked) = {
                let mut store = state.store.lock();
                let existing = store.thread(&id)?;
                // `local_only` ("Exclude from sharing") applies immediately even
                // mid-turn to freeze external sharing and stop any active
                // external turn without disrupting an active owner turn.
                if enabled
                    && !is_local_only_flag
                    && !existing.flags.contains(&flag)
                    && (existing.active_turn
                        || existing.compacting
                        || existing.retry.is_some()
                        || matches!(existing.status, Status::Running))
                {
                    bail!(
                        "Stop or wait for the current turn to finish before enabling thread flags"
                    );
                }
                crate::modules::validate_thread_flag(core, Some(&existing), &flag, enabled)?;
                let running_ext_rid = if enabled && store.is_running_external_team_turn(&id)? {
                    existing.request_id.clone()
                } else {
                    None
                };
                let updated = store.set_flag(&id, &flag, enabled)?;
                if enabled && crate::artifact_shares::is_thread_blocked_for_sharing(&updated) {
                    let canceled = store.cancel_external_team_requests_for_thread(&id)?;
                    let revoked = crate::team_sharing::RevokedExternalTurns {
                        affected_threads: (canceled > 0).then(|| id.clone()).into_iter().collect(),
                        running_external: running_ext_rid
                            .map(|rid| (id.clone(), rid))
                            .into_iter()
                            .collect(),
                        ..Default::default()
                    };
                    (store.thread(&id)?, revoked)
                } else {
                    (
                        updated,
                        crate::team_sharing::RevokedExternalTurns::default(),
                    )
                }
            };
            if enabled && crate::artifact_shares::is_thread_blocked_for_sharing(&thread) {
                crate::artifact_shares::revoke_thread_shares(core, &id)?;
                if let Err(error) = crate::team_sharing::on_thread_blocked(core, &id) {
                    tracing::warn!(
                        thread = %id,
                        error = %format!("{error:#}"),
                        "revoking team shares for blocked thread"
                    );
                } else {
                    let _ = crate::team_sharing::rpcs::sync_share_fence(core);
                    crate::phones::configure(core);
                }
            }
            if !revoked.is_empty() {
                crate::team_sharing::finish_revoked_external_turns(core, &revoked).await;
            }
            crate::warps::emit_thread(core, &thread)?;
            json!(thread)
        }
        Action::SaveDraft {
            id,
            draft,
            scroll,
            scroll_anchor,
        } => {
            let mut patch = json!({});
            if let Some(draft) = draft {
                patch["draft"] = json!(draft);
            }
            if let Some(scroll) = scroll {
                patch["scroll"] = json!(scroll);
                patch["scrollAnchor"] = json!(scroll_anchor);
            }
            patch_thread(core, &actor, &id, patch)?
        }
        Action::MoveThread {
            id,
            position,
            warp,
            raise_only: true,
        } => {
            let a = actor.journal_actor();
            crate::warps::raise_pos(core, a, (&id, position, warp.as_deref()))?
        }
        Action::MoveThread {
            id, position, warp, ..
        } => {
            let mut owner_rev = None;
            if let crate::peers::Owner::Peer(host) = crate::peers::owner(core, &id)
                && state.store.lock().thread(&id)?.warp != warp
            {
                let ok = crate::team_sharing::allow_human_in(core, None, &actor);
                let msg = "Only the human user can move a peer-owned thread across warps";
                anyhow::ensure!(ok, "{msg}");
                if let Some(target) = warp.as_deref()
                    && crate::peers::is_shared_host(core, &host)
                    && !state
                        .store
                        .lock()
                        .warp(target)
                        .is_ok_and(|target| target.shared_host.as_deref() == Some(host.as_str()))
                {
                    bail!("Cannot assign a thread on a shared host to a personal warp");
                }
                if let Some(target_warp) = warp.as_deref() {
                    let store = state.store.lock();
                    let resolved = store.resolve_warp(target_warp).ok();
                    let has_budget = resolved
                        .as_ref()
                        .is_some_and(|w| store.warp_budget(&w.id).ok().flatten().is_some());
                    anyhow::ensure!(
                        !has_budget,
                        "{} Threads from another computer cannot join a warp with a local token budget.",
                        crate::warp_budgets::ERR_ONE_COMPUTER
                    );
                    let has_orders = resolved.is_some_and(|w| !w.standing_orders_str().is_empty());
                    drop(store);
                    if has_orders {
                        crate::warps::require_warp_orders_support(core, [host.as_str()])?;
                    }
                }
                let assigned = crate::peers::forward_to_owner(
                    core,
                    &id,
                    Action::AssignWarp {
                        id: id.clone(),
                        warp: warp.clone(),
                    },
                )
                .await?;
                owner_rev = assigned
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["id"] == id.as_str()))
                    .and_then(|row| row["rev"].as_u64());
            }
            let threads = move_or_assign(core, &actor, &id, warp.as_deref(), Some(position))?;
            crate::warps::emit_warps(core)?;
            crate::warps::emit_threads(core, &threads)?;
            crate::delegation::flush_watches(core, actor.thread());
            let mut moved = json!(threads);
            if let Some(rev) = owner_rev
                && let Some(row) = moved
                    .as_array_mut()
                    .and_then(|rows| rows.iter_mut().find(|row| row["id"] == id.as_str()))
            {
                row["rev"] = json!(rev);
            }
            moved
        }
        Action::MoveWarp {
            warp,
            placement,
            before,
            anchor,
        } => {
            let threads =
                state
                    .store
                    .lock()
                    .reorder_warp_at(&warp, placement, before.as_deref(), anchor)?;
            crate::warps::emit_threads(core, &threads)?;
            json!(threads)
        }
        Action::CreateWarp {
            name,
            threads,
            color,
            budget_limit,
        } => {
            let budget_guard = if let Some(limit) = budget_limit {
                anyhow::ensure!(
                    actor == Actor::User,
                    "Only the user can set a warp token budget."
                );
                anyhow::ensure!(
                    state.replicas.lock().is_empty(),
                    "{}",
                    crate::warp_budgets::ERR_LINKED_HOST
                );
                crate::warp_budgets::validate_limit(limit)?;
                Some(state.peers.begin_budget_activation()?)
            } else {
                None
            };
            if let Some(host) = warp_home(core, &threads)? {
                anyhow::ensure!(
                    budget_limit.is_none(),
                    "{} This warp has threads on another computer.",
                    crate::warp_budgets::ERR_ONE_COMPUTER
                );
                return crate::peers::forward(
                    core,
                    &host,
                    crate::session::Request::Act {
                        action: Action::CreateWarp {
                            name,
                            threads,
                            color,
                            budget_limit: None,
                        },
                    },
                )
                .await;
            }
            let (warp, moved, old_warps) = {
                let guard = crate::team_sharing::rpcs::lock_share_mutations();
                let mut store = state.store.lock();
                // Every member is looked up before anything is written, and
                // the warp is made with its members in one transaction: an
                // unknown or deleted member, or one that cannot move, leaves
                // no warp and moves no thread.
                let all = store.threads()?;
                let mut old_warps = std::collections::HashSet::new();
                for id in &threads {
                    let thread = store
                        .find_thread(id)?
                        .with_context(|| format!("Thread {id} not found; no warp was made"))?;
                    if thread.deleted {
                        bail!("Thread {id} was deleted; no warp was made");
                    }
                    let family = store.family(id)?;
                    for member in all.iter().filter(|member| family.contains(&member.id)) {
                        crate::delegation::keeps_pin(member, member.placement, None)?;
                        if let Some(old) = &member.warp {
                            old_warps.insert(old.clone());
                        }
                    }
                }
                let auth = crate::team_sharing::WarpWriteAuth::new_unshared_warp();
                let (warp, moved) = store.atomically("create_warp", |store| {
                    let mut warp = store.create_warp(&name)?;
                    if color.is_some() {
                        warp = store.update_warp(&warp.id, None, color)?;
                    }
                    let mut moved: Vec<Thread> = Vec::new();
                    for id in &threads {
                        let changed = store.with_journal_actor(actor.journal_actor(), |store| {
                            store.set_thread_warp(id, Some(&warp.id), None, (&auth, &guard))
                        })?;
                        moved.retain(|thread| !changed.iter().any(|row| row.id == thread.id));
                        moved.extend(changed);
                    }
                    if let Some(limit) = budget_limit {
                        store.set_warp_budget_in(&warp.id, limit, false)?;
                    }
                    Ok((warp, moved))
                })?;
                if budget_limit.is_some() {
                    crate::warp_budgets::sync_active_count(core, &store);
                }
                drop(budget_guard);
                (warp, moved, old_warps)
            };
            for old in old_warps {
                if old != warp.id {
                    state.warp_budget_waits.wake(&old, false);
                }
            }
            crate::warp_budgets::reconcile_orphaned(core);
            if budget_limit.is_some() {
                crate::warp_budgets::emit_budgets(core);
            }
            crate::warps::emit_warps(core)?;
            crate::warps::emit_threads(core, &moved)?;
            crate::delegation::flush_watches(core, actor.thread());
            json!(warp)
        }
        Action::UpdateWarp {
            warp,
            name,
            color,
            standing_orders,
            budget,
        } => {
            anyhow::ensure!(
                budget.is_none() || actor == Actor::User,
                "Only the user can change a warp token budget."
            );
            if let Some(host) = shared_warp_host(core, &warp) {
                anyhow::ensure!(
                    budget.is_none(),
                    "{} This warp belongs to a shared host.",
                    crate::warp_budgets::ERR_ONE_COMPUTER
                );
                if standing_orders.is_some() {
                    crate::warps::require_warp_orders_support(core, [host.as_str()])?;
                }
                return crate::peers::forward(
                    core,
                    &host,
                    crate::session::Request::Act {
                        action: Action::UpdateWarp {
                            warp,
                            name,
                            color,
                            standing_orders,
                            budget: None,
                        },
                    },
                )
                .await;
            }
            let mut budget_guard = None;
            if let Some(crate::warp_budgets::WarpBudgetPatch::Set {
                limit_tokens,
                reset_used,
            }) = &budget
            {
                crate::warp_budgets::validate_limit(*limit_tokens)?;
                if state.replicas.lock().is_empty() {
                    budget_guard = state.peers.begin_budget_activation().ok();
                }
                if budget_guard.is_none() {
                    let existing = state.store.lock().warp_budget(&warp)?;
                    let raising = existing
                        .as_ref()
                        .is_none_or(|b| *reset_used || *limit_tokens > b.limit_tokens);
                    anyhow::ensure!(!raising, "{}", crate::warp_budgets::ERR_LINKED_HOST);
                }
                state.store.lock().require_local_only_warp(&warp)?;
            }
            if let Some(orders) = standing_orders.as_deref()
                && !orders.trim().is_empty()
            {
                {
                    let store = state.store.lock();
                    let target = store.warp(&warp)?;
                    let trimmed = orders.trim();
                    if trimmed.len() > crate::instructions::MAX_BYTES {
                        anyhow::bail!(
                            "Standing orders exceed {} bytes ({} bytes)",
                            crate::instructions::MAX_BYTES,
                            trimmed.len()
                        );
                    }
                    for member in store.members_of(&[target.id.as_str()])? {
                        if member.placement == crate::model::Placement::Retired {
                            continue;
                        }
                        let thread_orders = if member.instructions_file.is_some() {
                            member.standing_orders.as_str()
                        } else {
                            ""
                        };
                        let combined = crate::instructions::composed_with_warp(
                            &member.instructions,
                            trimmed,
                            thread_orders,
                        )
                        .len();
                        if combined > crate::instructions::MAX_BYTES {
                            anyhow::bail!(
                                "Warp standing orders would push thread {} effective instructions to {combined} bytes (limit {} bytes)",
                                member.id,
                                crate::instructions::MAX_BYTES
                            );
                        }
                    }
                }
                let mut visited = std::collections::HashSet::new();
                crate::warps::require_mesh_supports_warp_orders(core, &mut visited).await?;
            }
            let (updated_warp, budget_outcome) = {
                let mut store = state.store.lock();
                store.atomically("update_warp", |store| {
                    let mut updated = store.update_warp(&warp, name.as_deref(), color)?;
                    if let Some(orders) = standing_orders.as_deref() {
                        if !orders.trim().is_empty() {
                            crate::warps::require_local_peers_support_warp_orders(core, store, [])?;
                        }
                        updated = store.set_warp_standing_orders(&updated.id, orders)?;
                    }
                    let outcome = budget
                        .map(|p| {
                            crate::warp_budgets::apply_patch_in(
                                store,
                                &updated.id,
                                p,
                                budget_guard.is_some(),
                            )
                        })
                        .transpose()?;
                    Ok((updated, outcome))
                })?
            };
            if let Some(outcome) = budget_outcome {
                crate::warp_budgets::finish_patch(core, &updated_warp.id, outcome);
            }
            drop(budget_guard);
            crate::warps::emit_warps(core)?;
            json!(updated_warp)
        }
        Action::Memory { op } => crate::memory::execute(core, op)?,
        Action::Daily { op } => crate::daily::execute(core, None, op)?,
        Action::AssignWarp { id, warp } => {
            if warp
                .as_deref()
                .is_some_and(|target| shared_warp_host(core, target).is_some())
            {
                bail!("Cannot assign a personal thread to a warp owned by a shared host");
            }
            if let Some(target_warp) = warp.as_deref() {
                let remote_hosts: Vec<String> = {
                    let store = state.store.lock();
                    let has_orders = store
                        .resolve_warp(target_warp)
                        .ok()
                        .is_some_and(|w| !w.standing_orders_str().is_empty());
                    if has_orders {
                        store
                            .family(&id)
                            .ok()
                            .map(|fam| {
                                fam.into_iter()
                                    .filter_map(|tid| store.thread(&tid).ok())
                                    .filter(|m| {
                                        m.placement != Placement::Retired && m.host != state.host
                                    })
                                    .map(|m| m.host)
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                };
                let refs: Vec<&str> = remote_hosts.iter().map(String::as_str).collect();
                crate::warps::require_warp_orders_support(core, refs)?;
            }
            let threads = move_or_assign(core, &actor, &id, warp.as_deref(), None)?;
            crate::warps::emit_warps(core)?;
            crate::warps::emit_threads(core, &threads)?;
            crate::delegation::flush_watches(core, actor.thread());
            json!(threads)
        }
        Action::DeleteWarp { warp } => {
            if let Some(host) = shared_warp_host(core, &warp) {
                return crate::peers::forward(
                    core,
                    &host,
                    crate::session::Request::Act {
                        action: Action::DeleteWarp { warp },
                    },
                )
                .await;
            }
            let (threads, hosts, stop_external, dissolved_budgets) = {
                let mut store = state.store.lock();
                let threads = store
                    .with_journal_actor(actor.journal_actor(), |store| store.delete_warp(&warp))?;
                let dissolved_budgets = crate::warp_budgets::clear_dissolved_in(
                    &mut store,
                    std::slice::from_ref(&warp),
                );
                let stop_external =
                    match crate::team_sharing::on_warp_deleted(core, &mut store, &warp) {
                        Ok(rev) => rev,
                        Err(error) => {
                            tracing::warn!(
                                warp = %warp,
                                error = %format!("{error:#}"),
                                "revoking team shares for deleted warp"
                            );
                            crate::team_sharing::RevokedExternalTurns::default()
                        }
                    };
                let mut hosts: Vec<String> = threads
                    .iter()
                    .filter(|thread| !store.owns(thread))
                    .map(|thread| thread.host.clone())
                    .collect();
                hosts.sort();
                hosts.dedup();
                (threads, hosts, stop_external, dissolved_budgets)
            };
            if !stop_external.is_empty() {
                crate::team_sharing::finish_revoked_external_turns(core, &stop_external).await;
            }
            crate::phones::configure(core);
            crate::warps::emit_warps(core)?;
            crate::warps::emit_threads(core, &threads)?;
            crate::warp_budgets::finish_dissolve(core, &dissolved_budgets);
            if !matches!(actor, Actor::Peer(_)) {
                for host in hosts {
                    crate::peers::forward(
                        core,
                        &host,
                        crate::session::Request::Act {
                            action: Action::DeleteWarp { warp: warp.clone() },
                        },
                    )
                    .await?;
                }
            }
            Value::Null
        }
        Action::Send {
            id,
            request,
            prompt,
            skills,
            attachments,
            delivery,
            page,
        } => {
            let epochs = pressed.context("the counts as the user acted")?;
            #[cfg(test)]
            action_pause::at(&id, "sampled").await;
            let (prompt, origin) = match page {
                Some(page) => {
                    let page = *page;
                    page.validate()?;
                    let display = page.display_text();
                    (display, queue::RequestOrigin::PageReply { request, page })
                }
                None => (
                    prompt,
                    queue::RequestOrigin::Send {
                        request,
                        from: None,
                    },
                ),
            };
            let delivery = if delivery == Delivery::QueueAfterTurn {
                Delivery::Queue
            } else {
                delivery
            };
            let (request, delivered) = queue::submit_as(
                core,
                &id,
                prompt,
                skills,
                attachments,
                delivery,
                origin,
                actor.for_user(),
                epochs,
            )?;
            if delivery != Delivery::Queue {
                acknowledge_delivery(core, &id, delivered).await?;
            }
            json!({"request": request})
        }
        Action::Resume { id, request } => {
            let epochs = pressed.context("the counts as the user acted")?;
            #[cfg(test)]
            action_pause::at(&id, "sampled").await;
            let (stopped_by_all, peer_only, outage) = {
                let store = state.store.lock();
                let thread = store.thread(&id)?;
                let quota = thread.status == Status::Failed
                    && thread
                        .persistent
                        .as_ref()
                        .is_some_and(|persistent| persistent.retry_after.is_some());
                let outage = thread.status == Status::Failed && thread.failed_on.is_some();
                let peer_only = (quota || outage) && store.peer_only_interruption(&thread)?;
                (thread.stopped_by_all, peer_only, outage)
            };
            let resumed = if stopped_by_all {
                // A Resume its checks reject changed nothing (`resume_stopped`),
                // so there is nothing to put back.
                let thread = state.store.lock().thread(&id)?;
                resume_stopped(core, &thread, epochs, actor.for_user())?;
                json!({"resumed": id})
            } else if peer_only {
                if let Some(event) = release_peer_only(core, &id, epochs)? {
                    wake_peer_only(core, &id, &event)?;
                }
                json!({"resumed": id})
            } else {
                let (request, _) = queue::submit_as(
                    core,
                    &id,
                    String::new(),
                    Vec::new(),
                    Vec::new(),
                    Delivery::Now,
                    queue::RequestOrigin::Resume { request },
                    actor.for_user(),
                    epochs,
                )?;
                json!({"request": request})
            };
            if outage {
                // The threads that failed with it, its workers among them.
                crate::gateway::ask_now(core);
            }
            resumed
        }
        Action::EditQueued {
            id,
            request,
            prompt,
            attachments,
            editing,
        } => {
            let epochs = pressed.context("the counts as the user acted")?;
            #[cfg(test)]
            action_pause::at(&id, "sampled").await;
            state
                .store
                .lock()
                .edit_queued(&id, &request, prompt, attachments, editing)?;
            queue::emit(core, &id)?;
            if !editing {
                queue::advance(core, &id, None, Delivery::Queue, epochs);
            }
            Value::Null
        }
        Action::DeleteQueued { id, request } => {
            let epochs = pressed.context("the counts as the user acted")?;
            #[cfg(test)]
            action_pause::at(&id, "sampled").await;
            state.store.lock().delete_queued(&id, &request)?;
            queue::emit_canceled(core, &id, &[&request])?;
            state.agent.wake_recipients(core, &id)?;
            queue::advance(core, &id, None, Delivery::Queue, epochs);
            Value::Null
        }
        Action::SendQueued {
            id,
            request,
            delivery,
            prompt,
            attachments,
        } => {
            if matches!(delivery, Delivery::Queue | Delivery::QueueAfterTurn) {
                bail!("Choose Send now or Steer for a queued message");
            }
            // A Stop (or Stop All) at any point after the user pressed Send
            // cancels this delivery, which checks the count before it claims
            // the message.
            let epochs = pressed.context("the counts as the user acted")?;
            #[cfg(test)]
            action_pause::at(&id, "sampled").await;
            // Before the delivery, which a drain may hold past this
            // daemon's restart: the queue is released, as the delivery would
            // release it, and the message, with any edit, waits as Queued,
            // so the user's choice still goes after a restart. A Stop since
            // the user pressed Send leaves the queue as the Stop left it
            // (it raises the count under this lock), and sends nothing.
            let stopped = {
                let mut store = state.store.lock();
                let checked = store.edit_to_send(&id, &request, prompt, attachments)?;
                !state.agent.release_queue(&mut store, checked, epochs)?
            };
            let thread = state.store.lock().touch_thread(&id)?;
            crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
            if stopped {
                queue::emit(core, &id)?;
                return Ok(Value::Null);
            }
            #[cfg(test)]
            action_pause::at(&id, "saved").await;
            let delivered =
                queue::advance_as(core, &id, Some(request), delivery, actor.for_user(), epochs);
            acknowledge_delivery(core, &id, delivered).await?;
            Value::Null
        }
        Action::Stop { id } => {
            stop(core, &id).await?;
            Value::Null
        }
        Action::Roll { id, note } => {
            crate::staff::roll(
                core,
                &actor,
                &id,
                &note,
                pressed.unwrap_or_else(|| state.agent.epochs(&id)),
            )
            .await?
        }
        Action::StopAll { include_acting } => {
            // Every target is marked and its queue paused first, so a stop
            // that fails (an agent that has to be killed) cannot leave the
            // threads after it running; failures are collected, not fatal.
            let (threads, own, waiting) = {
                let store = state.store.lock();
                // Threads with a message waiting to start a turn, as one a
                // drain holds: it starts when the drain ends
                // (`queue::deliver`) or at the restart
                // (`sleep::start_held`) unless Stop All holds it too.
                // A message a delivery has claimed but not yet handed over
                // (Sending) counts: its turn has not been admitted.
                let mut waiting: std::collections::HashSet<String> = store
                    .queued(None)?
                    .into_iter()
                    .filter(|message| {
                        matches!(
                            message.state,
                            queue::QueueState::Queued | queue::QueueState::Sending
                        )
                    })
                    .map(|message| message.thread_id)
                    .collect();
                // And threads with peer events or answers waiting, which a
                // wake would start a turn for: one in flight, or one a drain
                // holds for its end (`agent::wake_held`) or the restart.
                let threads = store.threads()?;
                for thread in &threads {
                    if store.has_pending_peers(&thread.id)?
                        || store.has_pending_answers(&thread.id)?
                    {
                        waiting.insert(thread.id.clone());
                    }
                }
                (threads, store.host.clone(), waiting)
            };
            let chosen: Vec<String> = threads
                .into_iter()
                .filter(|thread| {
                    thread.host == own
                        && thread.placement != Placement::Retired
                        && thread.moved_to.is_none()
                        && (thread.delegate.not() || include_acting)
                })
                .filter_map(|thread| {
                    let busy = thread.status.busy() || thread.active_turn;
                    let ticking = thread.persistent.is_some() && !thread.queue_paused;
                    // A dream's analyses are the memory agent's work
                    // though no turn of its thread: pausing its queue
                    // ends them (`memory_agent::takes_dreams`) and holds
                    // the dream they lead to.
                    let dreaming = thread.memory_agent && state.memory.analyzing();
                    let held = !thread.queue_paused && waiting.contains(&thread.id);
                    (busy || ticking || dreaming || held).then_some(thread.id)
                })
                .collect();
            #[cfg(test)]
            for id in &chosen {
                action_pause::at(id, "chosen").await;
            }
            // Whether each target is busy is read again in the hold of the
            // store's lock that pauses it: a turn that started since the
            // threads were read (a delivery a drain held, released between
            // the two) is stopped, not merely paused. A delivery marks its
            // thread Running under this lock, and one after it is refused at
            // the gate.
            let targets: Vec<(String, bool)> = {
                let mut store = state.store.lock();
                let mut targets = Vec::with_capacity(chosen.len());
                for id in chosen {
                    let thread = store.thread(&id)?;
                    let busy = thread.status.busy() || thread.active_turn;
                    take_for_stop_all(state, &mut store, &id, busy)?;
                    targets.push((id, busy));
                }
                targets
            };
            let mut stopped = 0usize;
            let mut paused = 0usize;
            let mut failures = Vec::new();
            for (id, busy) in &targets {
                if !*busy {
                    paused += 1;
                    let thread = state.store.lock().thread(id)?;
                    crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
                    continue;
                }
                let outcome: Result<()> = async {
                    let _guard = state.agent.lock_delivery(id).await?;
                    let was_stopped = state.agent.stop(core, id).await?;
                    let status = state.store.lock().thread(id)?.status;
                    if !was_stopped && (status.busy() || status == Status::Failed) {
                        crate::agent::emit(
                            core,
                            id,
                            RuntimeEvent::Status {
                                status: Status::Idle,
                                turn: false,
                                failed_on: None,
                            },
                        );
                    }
                    Ok(())
                }
                .await;
                match outcome {
                    Ok(()) => stopped += 1,
                    Err(error) => {
                        // Killed rather than stopped: the thread is no longer
                        // running either way, and Resume All recovers it.
                        stopped += 1;
                        failures.push(format!("{id}: {error:#}"));
                    }
                }
            }
            let mut totals = json!({"stopped": stopped, "paused": paused, "failures": failures});
            if !matches!(actor, Actor::Peer(_)) {
                crate::peers::fan_out(core, &Action::StopAll { include_acting }, &mut totals).await;
            }
            totals
        }
        Action::ResumeAll => {
            // A persistent thread's armed tick is its recovery; a
            // non-persistent turn that Stop All cut short gets the same
            // recovery request the Resume button sends. One thread's
            // failure keeps its markers and does not stop the others.
            // Every target and its Stop count as the user pressed Resume All,
            // read in one pass under the store's lock, where Stop raises the
            // count, before any thread resumes: a Stop on any of them after
            // the press, even one landing while an earlier thread resumes,
            // wins over this Resume All.
            let targets: Vec<_> = {
                let store = state.store.lock();
                let own = store.host.clone();
                store
                    .threads()?
                    .into_iter()
                    .filter(|thread| thread.host == own && thread.stopped_by_all)
                    .map(|thread| {
                        let epochs = state.agent.epochs(&thread.id);
                        (thread, epochs)
                    })
                    .collect()
            };
            #[cfg(test)]
            for (thread, _) in &targets {
                action_pause::at(&thread.id, "sampled").await;
            }
            let mut resumed = 0usize;
            let mut failures = Vec::new();
            for (thread, epochs) in targets {
                let id = thread.id.clone();
                let outcome = resume_stopped(core, &thread, epochs, actor.for_user());
                #[cfg(test)]
                action_pause::at(&id, "resumed").await;
                match outcome {
                    Ok(true) => resumed += 1,
                    Ok(false) => {}
                    // Rejected before it changed anything (`resume_stopped`).
                    Err(error) => failures.push(format!("{id}: {error:#}")),
                }
            }
            let mut totals = json!({"resumed": resumed, "failures": failures});
            if !matches!(actor, Actor::Peer(_)) {
                crate::peers::fan_out(core, &Action::ResumeAll, &mut totals).await;
            }
            totals
        }
        Action::KillThread { id } => kill_thread(core, &id, false, Kill::Direct).await?,
        Action::KillThreadAndTools { id } => kill_thread(core, &id, true, Kill::Direct).await?,
        Action::KillRequest {
            id,
            kill,
            tools,
            at,
        } => {
            let age = chrono::Utc::now().timestamp_millis() - at;
            if age > KILLS_RUN_FOR.num_milliseconds() {
                bail!("kill expired: {kill} was made {}s ago", age / 1000);
            }
            if -age > KILLS_AHEAD.num_milliseconds() {
                bail!(
                    "kill from the future: {kill} was made {}s ahead of this daemon (clock skew)",
                    -age / 1000
                );
            }
            kill_thread(core, &id, tools, Kill::Request(&kill)).await?
        }
        Action::CancelTool { id, call } => {
            state.agent.cancel_tool(&id, &call)?;
            Value::Null
        }
        Action::Approve {
            id,
            request,
            allow,
            answers,
            for_thread,
        } => {
            let ok = crate::team_sharing::allow_human_in(core, None, &actor);
            if allow && crate::team_sharing::is_human_only_approval_id(&request) && !ok {
                bail!("Only the human user can approve team sharing widening");
            }
            if allow && state.agent.is_human_only_approval(&request) && !ok {
                bail!("Only the user can approve a link that anyone can open.");
            }
            if allow
                && let Some(expected) = state.agent.required_share_digest(&request)
                && !answers
                    .get("confirmationDigest")
                    .is_some_and(|g| g.eq_ignore_ascii_case(&expected))
            {
                bail!("To approve a public link, use the latest River Pilot on your computer.");
            }
            if for_thread && allow {
                if !matches!(actor, Actor::User | Actor::Peer(_)) {
                    bail!("Only the user can allow a request for the rest of a thread");
                }
                let thread =
                    state
                        .agent
                        .approve_for_thread(core, &id, &request, |store, rule| {
                            store.set_allowed(&id, rule, true)
                        })?;
                crate::warps::emit_thread(core, &thread)?;
            } else {
                state.agent.approve_in(&id, &request, allow)?;
            }
            Value::Null
        }
        Action::RevokeGrant { id, rule } => {
            let thread = state.store.lock().set_allowed(&id, rule, false)?;
            crate::warps::emit_thread(core, &thread)?;
            json!(thread)
        }
    };
    crate::badge::refresh(core);
    Ok(result)
}

/// How long a `kill_request` receipt is kept, as an SQLite date modifier. A
/// window gives up resending a kill after ten minutes.
const KILLS_KEPT_FOR: &str = "-7 days";

/// How old a `kill_request` may be and still run: inside `KILLS_KEPT_FOR`,
/// so a repeat that runs nothing is never mistaken for a new kill.
const KILLS_RUN_FOR: chrono::TimeDelta = chrono::TimeDelta::days(6);

/// How far ahead of this daemon's clock a `kill_request` may be made: a
/// window clock further ahead could keep a repeat young past its receipt.
const KILLS_AHEAD: chrono::TimeDelta = chrono::TimeDelta::days(1);

/// The user's Stop: pauses the thread's queue and ends its turn.
pub(crate) async fn stop(core: &Core, id: &str) -> Result<()> {
    admit_stop(core, &mut core.state.store.lock(), id)?;
    end_turn(core, id).await
}

/// Stop's store-locked first step: the queue pauses, so nothing new starts,
/// and the thread is marked stopped by the user.
fn admit_stop(core: &Core, store: &mut crate::store::Store, id: &str) -> Result<()> {
    // The user's own Stop supersedes a Stop All: Resume All is not
    // the way back for this thread any more.
    store.pause_queue(id)?;
    let mut thread = store.thread(id)?;
    thread.stopped_by_all = false;
    thread.interrupted_by_all = false;
    thread.stopped_by_user = true;
    store.save_thread(&thread)?;
    // A delivery waiting for workspace setup holds the delivery lock,
    // and setup may take minutes. It gives up instead, leaving its
    // message queued, so Stop does not wait for setup.
    core.state.agent.request_stop(id);
    Ok(())
}

/// Stop's second step, after `admit_stop`: ends the turn and settles the
/// thread idle.
async fn end_turn(core: &Core, id: &str) -> Result<()> {
    let state = &core.state;
    let _guard = state.agent.lock_delivery(id).await?;
    state.store.lock().pause_queue(id)?;
    let stopped = state.agent.stop(core, id).await?;
    let status = state.store.lock().thread(id)?.status;
    if !stopped && (status.busy() || status == Status::Failed) {
        crate::agent::emit(
            core,
            id,
            RuntimeEvent::Status {
                status: Status::Idle,
                turn: false,
                failed_on: None,
            },
        );
    }
    Ok(())
}

/// Ends the wait of a thread the user retires while it waits on them, so
/// the store accepts the retirement: it stops, and its open question is
/// skipped. One store-locked step checks that the thread may retire, admits
/// the stop and skips the question: a status the session records after it
/// finds the queue paused, which settles the thread's requests as stopped
/// (`Store::event`), and no question to record the thread waiting again.
async fn end_wait(core: &Core, id: &str) -> Result<()> {
    let skipped = {
        let mut store = core.state.store.lock();
        let thread = store.thread(id)?;
        if thread.placement == Placement::Retired || thread.status != Status::Waiting {
            return Ok(());
        }
        store.writable(id)?;
        let family = store.family(id)?;
        for member in store.threads()?.iter().filter(|t| family.contains(&t.id)) {
            crate::delegation::keeps_pin(member, Placement::Retired, member.warp.as_deref())?;
        }
        store.may_retire(&thread)?;
        admit_stop(core, &mut store, id)?;
        let skipped = store.skip_pending_question(
            id,
            None,
            crate::questions::SKIPPED_BY_RETIREMENT.into(),
        )?;
        skipped
            .map(|item| -> Result<Value> {
                let mut item = serde_json::to_value(item)?;
                store.set_item_seq(&mut item)?;
                Ok(item)
            })
            .transpose()?
    };
    if let Some(item) = skipped {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":id,"item":item}),
        )?;
        crate::needs_human::emit(core)?;
    }
    end_turn(core, id).await
}

/// Makes this host's thread `id` independent (`Store::make_independent`).
/// Its PRs come back to it from the threads that held them, so each says so
/// and shows what it waits on now.
fn make_independent(core: &Core, id: &str) -> Result<Thread> {
    let (thread, holders) = core.state.store.lock().make_independent(id)?;
    for holder in &holders {
        core.emit("river-pilot-changed", holder)?;
    }
    crate::waiting::refresh(core, &holders)?;
    Ok(thread)
}

/// Deletes thread `id` from any placement. A published thread, or one whose
/// workspace setup or history copy runs, is refused before anything of it
/// is changed. Otherwise its live subthreads are made independent on the
/// hosts that own them, then it is stopped as Kill does, and, in one hold of
/// the store's lock, its callers hear that their requests end, as when it
/// retires, and it is marked deleted.
async fn delete_thread(core: &Core, id: &str) -> Result<Value> {
    let state = &core.state;
    let behind = crate::peers::lacking(core, crate::link::DELETE_THREAD);
    if !behind.is_empty() {
        bail!(
            "Cannot delete thread {id}: update {} to delete threads it shares, or unlink it in Settings → Hosts. A host on an older River Pilot keeps its copy of the thread and would undo the delete",
            behind.join(", ")
        );
    }
    let children = {
        let store = state.store.lock();
        let thread = store.thread(id)?;
        store.writable(id)?;
        store.require_lease(&thread)?;
        if crate::store::setting_up(&thread) {
            bail!("Workspace setup is still running for this thread; delete again in a moment");
        }
        if thread.publication.is_some() {
            bail!("Thread {id} is published; unpublish it before deleting it");
        }
        store
            .threads()?
            .into_iter()
            .filter(|child| child.parent.as_deref() == Some(id) && !child.deleted)
            .map(|child| {
                let owned = store.owns(&child);
                (child.id, owned)
            })
            .collect::<Vec<_>>()
    };
    for (child, owned) in &children {
        let child = if *owned {
            make_independent(core, child)?
        } else {
            let answer = crate::peers::forward_to_owner(
                core,
                child,
                Action::MakeIndependent { id: child.clone() },
            )
            .await
            .with_context(|| {
                format!("Cannot delete thread {id}: its subthread {child} could not be made independent on its host")
            })?;
            let detached: Thread = serde_json::from_value(answer)
                .with_context(|| format!("Decoding subthread {child} as its host detached it"))?;
            let mut store = state.store.lock();
            store.replica_put_thread(&detached)?;
            store.thread(child)?
        };
        crate::warps::emit_threads(core, std::slice::from_ref(&child))?;
    }
    kill_thread(core, id, true, Kill::Delete).await?;
    let (thread, effects) = {
        let mut store = state.store.lock();
        let current = store.thread(id)?;
        if current.status.busy() || current.active_turn {
            bail!("Thread {id} started a turn while it was being deleted; delete it again");
        }
        // A delivery that claimed a message after the kill has not started:
        // stopped, it never does, and its message is settled below.
        state.agent.request_stop(id);
        state.agent.fence(id);
        store.release_sending(id)?;
        let deleted = store.delete_thread_with_effects(id)?;
        state.agent.forget_wake_failure(id);
        deleted
    };
    effects.emit(core)?;
    if let Err(error) = crate::artifact_shares::revoke_thread_shares(core, id) {
        tracing::warn!(thread = %id, error = %format!("{error:#}"), "revoking artifact shares for deleted thread");
    }
    crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
    crate::needs_human::emit(core)?;
    crate::purge::spawn(core);
    // A simulator only it owned is shut down, as for a thread that retires.
    crate::simulator::lifecycle::threads_retired(core);
    Ok(json!(thread))
}

#[derive(Clone, Copy)]
enum Kill<'a> {
    Direct,
    Request(&'a str),
    Delete,
}

/// Kills thread `id`: Stop, the Stop shortcut, and Kill all end here.
/// One store-locked step takes the thread: it moves the kill epoch, pauses
/// the queue, marks the stop, and saves `killed` when Stop cut an active
/// request short, `idle` otherwise. From then on nothing the old session
/// sends records a status (`agent::record_event`) and no turn admitted
/// before starts a session; the session is killed after. With `tools`,
/// every process its tools started is killed too. No new session starts
/// until the kill ends (`Agent::cleanup`): a Send meanwhile waits to
/// start, and a peer event or answer that arrived meanwhile wakes the
/// thread after it if the queue allows, whether the kill succeeded or
/// not. Nothing resumes until the user sends or resumes.
///
/// A `kill` a window may send again (`Action::KillRequest`) runs once: the
/// same step records its receipt first, and a repeat changes nothing and
/// answers with the thread as it is.
async fn kill_thread(core: &Core, id: &str, tools: bool, kill: Kill<'_>) -> Result<Value> {
    let Some(admitted) = admit_kill(core, id, kill)? else {
        let store = core.state.store.lock();
        return Ok(serde_json::to_value(store.view(&store.thread(id)?)?)?);
    };
    let killed = end_and_reap(core, id, tools, admitted).await;
    if let Kill::Request(kill) = kill {
        core.state.store.lock().conn.execute(
            "UPDATE kill_receipts SET state=?3, error=?4 WHERE thread_id=?1 AND kill=?2",
            rusqlite::params![
                id,
                kill,
                if killed.is_ok() { "done" } else { "failed" },
                killed.as_ref().err().map(|error| format!("{error:#}")),
            ],
        )?;
    }
    if let Err(error) = core.state.agent.wake_peer(core, id) {
        crate::errors::internal(core, Some(id), "Waking the thread after its kill", &error);
    }
    killed
}

/// `kill_thread` after its admission, up to the wake: its `Cleanup` guard
/// drops on every return.
async fn end_and_reap(
    core: &Core,
    id: &str,
    tools: bool,
    admitted: Result<crate::agent::Cleanup<'_>>,
) -> Result<Value> {
    let state = &core.state;
    #[cfg(test)]
    BEFORE_KILL_SESSION.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let session = state.agent.kill_session(id);
    let cleanup = admitted?;
    let killed = if tools {
        state.agent.wait_killed(id, session).await?;
        #[cfg(test)]
        BEFORE_REAP.with(|hook| hook.borrow_mut().take().map_or(Ok(()), |hook| hook()))?;
        river_pilot_harness::ops::kill_thread_processes(id)
            .with_context(|| format!("Killing the tool processes of thread {id}"))?
    } else {
        0
    };
    drop(cleanup);
    let thread = {
        let store = state.store.lock();
        store.view(&store.thread(id)?)?
    };
    crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
    let (summary, detail) = if tools {
        (
            "Killed by user, with its tools",
            json!({"tools": true, "processes": killed}),
        )
    } else {
        ("Killed by user", json!({}))
    };
    state.store.lock().journal(id, "kill", summary, detail)?;
    Ok(serde_json::to_value(thread)?)
}

#[cfg(test)]
thread_local! {
    /// Runs once in a Kill, after its admission and before it kills the
    /// session.
    pub(crate) static BEFORE_KILL_SESSION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in a Kill with tools, after its session ended and before it
    /// reaps the thread's processes; its error fails the kill there.
    pub(crate) static BEFORE_REAP: std::cell::RefCell<Option<FallibleHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) type FallibleHook = Box<dyn FnOnce() -> Result<()>>;

/// Takes thread `id` for a kill in one store-locked step: records a
/// window's `kill` receipt, then moves its kill epoch, stops it, returns the
/// messages handed to its session to the queue, and saves its status. The
/// kill's cleanup is marked under way until the returned guard drops.
///
/// The outer error refuses a repeat of a `kill` that failed or still runs;
/// `None` is a repeat of one done, which changes nothing. Both come before
/// the fence, so a repeat never stops anything.
fn admit_kill<'a>(
    core: &'a Core,
    id: &str,
    kill: Kill<'_>,
) -> Result<Option<Result<crate::agent::Cleanup<'a>>>> {
    let state = &core.state;
    let mut store = state.store.lock();
    if let Kill::Request(kill) = kill
        && !take_receipt(&mut store, id, kill)?
    {
        return Ok(None);
    }
    let suspended = matches!(kill, Kill::Delete)
        && store.has_deferred_retirement(id)?
        && store.thread(id)?.placement == Placement::Retired;
    // Like Stop, a kill cancels a delivery waiting on setup and supersedes
    // a Stop All, so Resume All does not restart this thread's queue.
    state.agent.request_stop(id);
    state.agent.fence(id);
    let cleanup = state.agent.cleanup(id);
    if suspended {
        // Still reap the session and its tools. A Killed status would finish
        // the held request even if the tombstone later rolls back.
        return Ok(Some(Ok(cleanup)));
    }
    let stopped = (|| -> Result<()> {
        store.pause_queue(id)?;
        store.release_sending(id)?;
        let mut thread = store.thread(id)?;
        thread.stopped_by_all = false;
        thread.interrupted_by_all = false;
        thread.stopped_by_user = true;
        thread.sleep = None;
        store.save_thread(&thread)
    })();
    if let Err(error) = stopped {
        return Ok(Some(Err(error)));
    }
    let interrupted = match store.requests(id, RequestState::Active) {
        Ok(requests) => !requests.is_empty(),
        Err(error) => return Ok(Some(Err(error))),
    };
    let emitted = crate::agent::emit_locked(
        core,
        store,
        id,
        RuntimeEvent::Status {
            status: if interrupted {
                Status::Killed
            } else {
                Status::Idle
            },
            turn: false,
            failed_on: None,
        },
    );
    Ok(Some(emitted.map(|()| cleanup)))
}

/// Records `kill` on thread `id` as pending. False for a repeat of one done,
/// and an error for a repeat of one that failed or still runs.
fn take_receipt(store: &mut crate::store::Store, id: &str, kill: &str) -> Result<bool> {
    store.conn.execute(
        "DELETE FROM kill_receipts WHERE at < strftime('%Y-%m-%dT%H:%M:%fZ','now',?1)",
        [KILLS_KEPT_FOR],
    )?;
    let taken = store.conn.execute(
        "INSERT INTO kill_receipts(thread_id,kill) VALUES(?1,?2) ON CONFLICT DO NOTHING",
        [id, kill],
    )?;
    if taken == 0 {
        let (outcome, error): (String, Option<String>) = store.conn.query_row(
            "SELECT state,error FROM kill_receipts WHERE thread_id=?1 AND kill=?2",
            [id, kill],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        match outcome.as_str() {
            "done" => return Ok(false),
            "failed" => bail!("{}", error.unwrap_or_default()),
            _ => bail!("kill still in progress: {kill}"),
        }
    }
    Ok(true)
}

pub(crate) fn context_window_settings(
    config: &crate::config::Config,
    thread: &crate::model::Thread,
    model: &str,
    requested: Option<u64>,
) -> Result<(u64, Option<u64>)> {
    let current_model = if thread.model.is_empty() {
        &config.default_model
    } else {
        &thread.model
    };
    if model == current_model
        && thread.context_window.is_none()
        && thread.window > 0
        && requested == Some(thread.window)
    {
        return Ok((thread.window, None));
    }
    config.validate_context_window(model, requested)?;
    Ok((0, requested))
}

/// Sets a thread's model in one hold of the store's lock: the action's
/// record, the read of the thread it is checked against, and the patch.
async fn set_model(core: &Core, actor: &Actor, action: Action) -> Result<Value> {
    let record = json!({"kind": "action", "actor": actor, "action": action});
    let Action::SetModel {
        id,
        model,
        effort,
        window,
        context_window,
    } = action
    else {
        bail!("set_model was given a {} action", action.name());
    };
    if model.trim().is_empty() {
        bail!("Model must not be empty");
    }
    let config = core.state.config.lock().clone();
    let model = core
        .state
        .catalog
        .resolve(&config, &model)
        .await?
        .unwrap_or_else(|| model.trim().to_owned());
    let requested = context_window.or((window > 0).then_some(window));
    patch_thread_with(core, actor, &id, |store| {
        let Some(thread) = store.find_thread(&id)? else {
            bail!("Thread {id} no longer exists");
        };
        if thread.privacy_locked && crate::providers::is_trace_shared_model(core, &config, &model) {
            bail!(
                "This thread is privacy-locked. Choose a model that doesn’t require data sharing."
            );
        }
        store.record(Some(&id), &record)?;
        let (window, context_window) =
            context_window_settings(&config, &thread, &model, requested)?;
        // Only the user's own pick makes the model theirs; an agent's, or
        // the memory agent's upgrade, makes it not (`user_model_at`).
        let user_model_at = (actor.human() && !thread.memory_agent).then(crate::store::utc_now);
        Ok(
            json!({"model": model, "effort": effort, "window": window, "contextWindow": context_window, "userModelAt": user_model_at}),
        )
    })
}

fn patch_thread(core: &Core, actor: &Actor, id: &str, patch: Value) -> Result<Value> {
    patch_thread_with(core, actor, id, |_| Ok(patch))
}

/// Patches thread `id` with what `patch` makes of the store, in the same
/// hold of its lock that writes the patch.
fn patch_thread_with(
    core: &Core,
    actor: &Actor,
    id: &str,
    patch: impl FnOnce(&mut crate::store::Store) -> Result<Value>,
) -> Result<Value> {
    let state = &core.state;
    let order = crate::warps::ANNOUNCE.lock();
    let (thread, deleted, changed, skipped, queues, retiring) = {
        let mut store = state.store.lock();
        let mut patch = patch(&mut store)?;
        patch["id"] = json!(id);
        let moved = patch.get("placement").is_some();
        let retiring =
            patch["placement"] == "retired" && store.thread(id)?.placement != Placement::Retired;
        let queues = if retiring {
            let mut queues = store.queued_recipients(id)?;
            queues.push(id.to_owned());
            queues
        } else {
            Vec::new()
        };
        let thread = store.with_journal_actor(actor.journal_actor(), |store| store.patch(patch))?;
        let mut skipped = Vec::new();
        if retiring {
            for member in store.family(id)? {
                let item = crate::store::rows(
                    &store.conn,
                    "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' ORDER BY seq DESC LIMIT 1",
                    [&member],
                )?.pop();
                if let Some(item) = item.filter(|item| item["request"]["skipReason"].is_string()) {
                    skipped.push(item);
                }
            }
        }
        let deleted = store.delete_empty_retired(id)?;
        let changed = if deleted.is_some() {
            Vec::new()
        } else if moved {
            let mut changed = store.arrange(thread.placement)?;
            for member in store.family(id)? {
                if !changed.iter().any(|other| other.id == member) {
                    changed.push(store.thread(&member)?);
                }
            }
            changed
        } else {
            vec![thread.clone()]
        };
        (thread, deleted, changed, skipped, queues, retiring)
    };
    if let Some(recipients) = &deleted {
        emit_thread_deleted(core, id, recipients)?;
    }
    drop(order);
    for item in &skipped {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":item["threadId"],"item":item}),
        )?;
        state.agent.wake_recipients(
            core,
            item["threadId"]
                .as_str()
                .context("Skipped question has no thread ID")?,
        )?;
    }
    if !skipped.is_empty() {
        crate::needs_human::emit(core)?;
    }
    let thread = changed
        .iter()
        .find(|t| t.id == thread.id)
        .cloned()
        .unwrap_or(thread);
    crate::warps::emit_threads(core, &changed)?;
    if retiring && deleted.is_none() {
        crate::delegation::retired(core, id);
        for thread_id in &queues {
            queue::emit(core, thread_id)?;
        }
        state.agent.wake_recipients(core, id)?;
    }
    Ok(serde_json::to_value(thread)?)
}

/// Announces a deleted thread, then removes its archive folder in the
/// background: the archiver lock waits out a sweep's rewrite of an archive,
/// and a caller holds `ANNOUNCE`, which every status emit takes.
pub(crate) fn emit_thread_deleted(core: &Core, id: &str, recipients: &[String]) -> Result<()> {
    // A simulator only it booted or used is shut down, as for a thread that retires: an empty
    // thread retired (deleted at once) or closed never reaches `delegation::retired`.
    crate::simulator::lifecycle::threads_retired(core);
    let remover = core.clone();
    let thread = id.to_owned();
    core.runtime().spawn_blocking(move || {
        let archive = remover.state.archiver.lock().forget_thread_archive(&thread);
        if archive.exists()
            && let Err(error) = fs_err::remove_dir_all(&archive)
        {
            crate::errors::internal(
                &remover,
                None,
                "Removing a deleted thread's archive failed",
                &error.into(),
            );
        }
    });
    {
        let mut view = core.state.view.lock();
        if view.selected.as_deref() == Some(id) {
            view.selected = None;
        }
    }
    emit_view(core)?;
    core.emit(
        "river-pilot-event",
        json!({"kind":"threadDeleted","threadId":id}),
    )?;
    for recipient in recipients {
        crate::delegation::emit_inbox(core, recipient);
    }
    Ok(())
}

pub fn emit_view(core: &Core) -> Result<()> {
    let view = core.state.view.lock().clone();
    core.emit("river-pilot-view", &view)?;
    Ok(())
}

pub(crate) fn resume_memory_agent(
    core: &Core,
    restored: &Thread,
    epochs: crate::agent::Epochs,
) -> Result<()> {
    if !restored.memory_agent {
        return Ok(());
    }
    crate::memory_agent::request_missing_filings(core)?;
    // And what already waited in its queue runs, unless a
    // hold — memory's, or the user's pause or Stop — stands.
    if !restored.memory_hold
        && !restored.queue_paused
        && !restored.stopped_by_user
        && !restored.stopped_by_all
    {
        queue::advance(core, &restored.id, None, Delivery::Queue, epochs);
    }
    Ok(())
}

/// Normal immediate sends acknowledge backend delivery. Setup can begin
/// while they wait for the delivery lock, so keep checking rather than
/// choosing once at dispatch. During setup, acknowledge queue acceptance
/// instead: dropping the JoinHandle leaves delivery running, with its result
/// reported in the thread, without outlasting an attached client's deadline.
async fn acknowledge_delivery(
    core: &Core,
    id: &str,
    mut delivered: tokio::task::JoinHandle<Result<()>>,
) -> Result<()> {
    loop {
        // A delivery a drain holds waits with its message queued, which is
        // all a sender can be told until the drain ends.
        if core.state.store.lock().thread(id)?.setup.is_some() || core.state.agent.draining() {
            return Ok(());
        }
        tokio::select! {
            result = &mut delivered => return result.context("Joining message delivery")?,
            () = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
        }
    }
}

pub async fn await_setup(core: &Core, id: &str) -> Result<Thread> {
    let state = &core.state;
    await_workspace(state.agent.delivery_wait, || state.store.lock().thread(id)).await
}

pub(crate) async fn await_workspace(
    wait: std::time::Duration,
    mut read: impl FnMut() -> Result<Thread>,
) -> Result<Thread> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let thread = read()?;
        match &thread.setup {
            None => return Ok(thread),
            Some(setup) if setup.state == SetupState::Failed => {
                bail!(
                    "Workspace setup failed: {}. Retry setup or bind a valid checkout before starting this request",
                    setup.detail
                )
            }
            Some(_) if tokio::time::Instant::now() >= deadline => {
                bail!(
                    "Workspace setup is still running after {} seconds",
                    wait.as_secs()
                )
            }
            Some(_) => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
        }
    }
}

pub(crate) enum DeliveryOutcome {
    Accepted,
    ReportedFailure,
    /// The thread was killed or stopped before its turn was admitted (its
    /// gate refused it) or while waiting for workspace setup, or River Pilot began
    /// shutting down before the request started; it stays queued.
    Killed,
    /// An external-team request failed live authorization at `Agent::admit_turn`
    /// and was settled as `'canceled'`. Unlike `Killed`, it is dropped without
    /// pausing the thread's queue so unrelated user messages behind it proceed.
    Refused,
}

/// Only structured `Notice::Tick` messages with no attachments or skills may
/// be tail-folded when silent — never prompt-text matching, so user messages
/// or reminders carrying identical wording are never folded.
pub(crate) fn is_silent_fold_tick(
    message: &crate::queue::QueuedMessage,
    attachments: &[crate::model::Attachment],
) -> bool {
    attachments.is_empty()
        && message.skills.is_empty()
        && matches!(
            message.message,
            Some(crate::message::Message::Notice {
                notice: crate::message::Notice::Tick { .. }
            })
        )
}

/// Whether `message`, delivered into `thread`'s turn under way (waiting on
/// running tools, or by then on an approval), joins it quietly: it asks
/// nothing of the turn, settles as it joins, and leaves the turn's own
/// request current. A safety-net tick does, and so does a persistent
/// thread's dated reminder, which takes the tick's place. The memory agent's
/// asks borrow the reminder notice and need an answer, so they never join.
pub(crate) fn joins_quietly(thread: &Thread, message: &crate::queue::QueuedMessage) -> bool {
    matches!(thread.status, Status::Running | Status::Waiting)
        && message.attachments.is_empty()
        && message.skills.is_empty()
        && match &message.message {
            Some(crate::message::Message::Notice { notice }) => match notice {
                crate::message::Notice::Tick { .. } => true,
                crate::message::Notice::Reminder { .. } => {
                    thread.persistent.is_some() && !thread.memory_agent
                }
                _ => false,
            },
            _ => false,
        }
}

/// Decides, as `message` is handed to `thread`'s session, whether it joins
/// the turn under way quietly (`joins_quietly`), and records that on the
/// queued message, where the store reads it when the session takes it. The
/// harness joins on the same decision (`fold_if_silent`), so a later change
/// to the thread, such as Persist turned off, cannot set the two apart.
pub(crate) fn mark_joining(
    store: &mut crate::store::Store,
    thread: &Thread,
    message: &crate::queue::QueuedMessage,
) -> Result<bool> {
    let joins = joins_quietly(thread, message);
    if joins != message.joins {
        store.save_queued(&crate::queue::QueuedMessage {
            joins,
            ..message.clone()
        })?;
    }
    Ok(joins)
}

pub(crate) async fn send(
    core: &Core,
    message: &QueuedMessage,
    epoch: u64,
    stops: u64,
) -> Result<DeliveryOutcome> {
    let id = &message.thread_id;
    let prompt = &message.prompt;
    let attachments = &message.attachments;
    let state = &core.state;
    #[cfg(test)]
    crate::agent::gate_hook::run(id, "send");
    let team_cfg = state.config.lock().team_sharing;
    let (prompt, joins) = {
        let mut store = state.store.lock();
        // The single lowest-level turn gate (`Agent::admit_turn`): enforces
        // Stop/Kill epochs, queue pause, AND live external-team authorization
        // before counting or admitting the turn.
        let epochs = crate::agent::Epochs {
            stops,
            kills: epoch,
        };
        match state
            .agent
            .admit_turn(core, &team_cfg, &mut store, id, Some(&message.id), epochs)?
        {
            crate::agent::TurnAdmission::Admitted => {}
            crate::agent::TurnAdmission::RefusedExternal => {
                let updated = store.thread(id)?;
                drop(store);
                let _ = crate::warps::emit_thread(core, &updated);
                return Ok(DeliveryOutcome::Refused);
            }
            crate::agent::TurnAdmission::Held => {
                // A Kill since leaves the thread Killed, as it would have once
                // this delivery had marked it Running and then seen the Kill.
                let killed = state.agent.kill_epoch(id) != epoch
                    && store.thread(id)?.status != Status::Killed;
                drop(store);
                if killed {
                    crate::agent::emit(
                        core,
                        id,
                        RuntimeEvent::Status {
                            status: Status::Killed,
                            turn: false,
                            failed_on: None,
                        },
                    );
                }
                return Ok(DeliveryOutcome::Killed);
            }
        }
        let mut thread = store.thread(id)?;
        // A tick or reminder that joins a turn under way leaves that turn's
        // request current: the replies it owes stay that request's.
        let joins = mark_joining(&mut store, &thread, message)?;
        if !joins {
            thread.request_id = Some(message.id.clone());
            thread.peer_only = false;
        }
        store.save_thread(&thread)?;
        if thread.placement == Placement::Retired {
            bail!("Restore this thread before starting a turn");
        }
        if prompt.trim().is_empty() && attachments.is_empty() {
            bail!("Message must not be empty");
        }
        if thread.untitled && !prompt.trim().is_empty() {
            let named = store.patch(json!({
                "id": id,
                "title": crate::model::title_from(prompt),
            }))?;
            let _ = core.emit(
                "river-pilot-event",
                crate::warps::thread_event(&store, &named)?,
            );
            // The local title is immediate. Only ask the model once it has
            // accepted the message (agent::mark_read).
        }
        // A delegating thread's session is idle, waiting on its children:
        // this turn runs it. Marked here, in the lock hold that admitted the
        // turn, so a delivery a drain held marks it only once admitted.
        if !thread.status.busy() || thread.status == Status::Delegating {
            store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
            let _ = core.emit(
                "river-pilot-event",
                json!({"threadId":id,"kind":"status","status":"running"}),
            );
        }
        (crate::message::queued_prompt(&store, message)?, joins)
    };
    // The harness joins a turn quietly with a `fold_if_silent` input. A
    // reminder is one only when it joins: one that starts a turn of its own
    // because the turn ended meanwhile may then be folded if silent, as a
    // tick is.
    let fold_if_silent = joins || is_silent_fold_tick(message, attachments);
    let turn = Turn {
        id: message.id.clone(),
        prompt,
        skills: message.skills.clone(),
        attachments: attachments.clone(),
        fold_if_silent,
    };
    let started = async {
        if state.agent.kill_epoch(id) != epoch {
            return Ok(false);
        }
        crate::workflow::retry_failed_setup(core, id)?;
        // Setup that has finished wins over a Stop, as it does without one.
        let thread = tokio::select! {
            biased;
            thread = await_setup(core, id) => thread?,
            () = state.agent.stopped_since(id, stops) => return Ok(false),
        };
        let observing = core.clone();
        let observed = id.to_owned();
        core.runtime().spawn(async move {
            crate::git::observe_head(&observing, &observed).await;
        });
        state.agent.cleaned(id).await;
        if state.agent.kill_epoch(id) != epoch {
            return Ok(false);
        }
        state.agent.send(core, &thread, turn, epoch)
    }
    .await;
    let refused = started
        .as_ref()
        .is_err_and(|e| e.is::<crate::agent::ExternalTurnRefused>());
    if refused || matches!(started, Ok(false)) {
        // This delivery marked the thread Running before it saw the Kill,
        // Stop, or hosted-session refusal; put back what that left.
        let status = if !refused && state.agent.kill_epoch(id) != epoch {
            Status::Killed
        } else {
            Status::Idle
        };
        if state.store.lock().thread(id)?.status.busy() {
            crate::agent::emit(
                core,
                id,
                RuntimeEvent::Status {
                    status,
                    turn: false,
                    failed_on: None,
                },
            );
        }
        return Ok(if refused {
            DeliveryOutcome::Refused
        } else {
            DeliveryOutcome::Killed
        });
    }
    if started.is_err() && state.agent.shutting_down() {
        return Ok(DeliveryOutcome::Killed);
    }
    if let Err(error) = &started {
        state
            .store
            .lock()
            .request_delivery_failed(id, &message.id, &format!("{error:#}"))?;
        state.agent.kill(id);
        crate::agent::emit(
            core,
            id,
            RuntimeEvent::Item {
                item: Item {
                    id: format!("start-{}", uuid::Uuid::new_v4()),
                    thread_id: id.clone(),
                    kind: ItemKind::Error,
                    text: format!("{error:#}"),
                    state: ItemState::Complete,
                    request: None,
                    tool: None,
                    at: None,
                    done_at: None,
                    attachments: Vec::new(),
                    answer_to: None,
                    message: None,
                    from: None,
                    interrupted_at: None,
                    display: Default::default(),
                    notification: false,
                    answers: None,
                    needs: Vec::new(),
                    reply: false,
                    reply_to: None,
                    unacked: None,
                    scheduled: false,
                    to: None,
                    peer: None,
                    awaits_read: false,
                    read_at: None,
                }
                .into(),
            },
        );
        crate::agent::emit(
            core,
            id,
            RuntimeEvent::Status {
                status: Status::Failed,
                turn: false,
                failed_on: None,
            },
        );
        return Ok(DeliveryOutcome::ReportedFailure);
    }
    Ok(DeliveryOutcome::Accepted)
}

pub(crate) fn user_item(message: &QueuedMessage, at: String) -> Item {
    Item {
        id: message.id.clone(),
        thread_id: message.thread_id.clone(),
        kind: ItemKind::User,
        text: message.prompt.clone(),
        state: ItemState::Complete,
        attachments: message.attachments.clone(),
        answer_to: message.answer_to.clone(),
        message: message.message.clone(),
        request: None,
        tool: None,
        at: Some(at),
        done_at: None,
        from: message.from.clone(),
        interrupted_at: message.interrupted_at.clone(),
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: message.scheduled,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    }
}

/// Brings back one thread Stop All stopped, the way Resume Stopped Threads
/// does: unpause its queue, re-arm a persistent thread's tick, and send a
/// recovery request for a turn Stop All cut short.
/// Takes thread `id` for Stop All, in the caller's hold of the store's lock,
/// whatever made it a target (a turn, a message waiting or held, a tick, a
/// dream): its Stop count rises with its pause, as one step, so a delivery
/// that read the count before (a held message's, a restart notice's, a
/// tick's) leaves its message queued. Then it is marked as Stop All's. Stop
/// All pauses a queue no other way.
fn take_for_stop_all(
    state: &crate::app::State,
    store: &mut crate::store::Store,
    id: &str,
    busy: bool,
) -> Result<()> {
    state.agent.request_stop(id);
    store.pause_queue(id)?;
    let mut thread = store.thread(id)?;
    thread.stopped_by_all = true;
    thread.interrupted_by_all = busy;
    thread.stopped_by_user = false;
    store.save_thread(&thread)?;
    store.journal(id, "stop_all", "Stopped by Stop All Threads", json!({}))?;
    Ok(())
}

/// Resumes `thread`, which Stop All stopped, given its Stop count `epochs`
/// as the user pressed Resume (or Resume All). A Stop after the press wins:
/// one before this releases the queue (Stop raises the count under the
/// store's lock) leaves the thread as that Stop left it, and this returns
/// false; one after cancels what this delivers.
/// What River Pilot tells a thread whose peer-only turn Stop All cut short, as
/// Resume resumes it.
pub(crate) const STOP_ALL_RESUMED: &str = "Stop All Threads cut your last turn short, and Resume has resumed you. What you were working on is above: continue where you left off.";

/// What River Pilot tells a persistent thread whose peer-only turn failed on
/// quota exhaustion when Resume clears the cooldown.
const QUOTA_RESUMED: &str = "Quota cooldown was cleared by Resume. What you were working on is above: continue where you left off.";

/// Releases thread `id`, whose turn its peer events alone began and quota
/// exhaustion or an outage ended, and posts the note that starts that turn
/// again as it began. `wake_peer_only` then starts it, outside any hold of
/// the thread's delivery lock. `None` when a Stop since `epochs` holds it.
pub(crate) fn release_peer_only(
    core: &Core,
    id: &str,
    epochs: crate::agent::Epochs,
) -> Result<Option<crate::delegation::PeerEvent>> {
    let state = &core.state;
    {
        let mut store = state.store.lock();
        let current = store.thread(id)?;
        if current.status != Status::Failed && current.status != Status::Disconnected {
            // Resumed, or stopped, since the caller read it.
            return Ok(None);
        }
        let outage = current
            .failed_on
            .as_ref()
            .map(|crate::model::FailedOn::Gateway { since, .. }| {
                anyhow::Ok(format!(
                    "{} What you were working on is above: continue where you left off.",
                    crate::gateway::resume_prompt(since, &store.now()?)?
                ))
            })
            .transpose()?;
        let quota = current
            .persistent
            .as_ref()
            .is_some_and(|persistent| persistent.retry_after.is_some());
        let restart = current.status == Status::Disconnected;
        if !(quota || outage.is_some() || restart) || !store.peer_only_interruption(&current)? {
            bail!(
                "Thread {id} was not interrupted (it is {:?}); there is nothing to resume",
                current.status
            );
        }
        let checked = store.check_resume(&current, true)?;
        store.check_peer_resume(&current)?;
        if !state.agent.release_queue(&mut store, checked, epochs)? {
            return Ok(None);
        }
        let mut current = store.thread(id)?;
        if let Some(persistent) = &mut current.persistent {
            persistent.retry_after = None;
            persistent.failures = 0;
            persistent.quiet_ticks = 0;
        }
        if current.armed_tick() {
            current.sleep = None;
        }
        store.save_thread(&current)?;
        let note = if restart {
            "River Pilot restarted while this thread was working. What you were working on is above: continue where you left off."
        } else {
            outage.as_deref().unwrap_or(QUOTA_RESUMED)
        };
        let event = store.post_peer(
            id,
            crate::errors::SENDER,
            None,
            crate::delegation::PeerKind::Message,
            note,
        )?;
        store.event(&json!({"threadId": id, "kind": "status", "status": "idle"}))?;
        Ok(Some(event))
    }
}

/// Starts the turn `release_peer_only` released, with the note it posted.
pub(crate) fn wake_peer_only(
    core: &Core,
    id: &str,
    event: &crate::delegation::PeerEvent,
) -> Result<()> {
    let state = &core.state;
    crate::delegation::emit_peers(core, id, std::slice::from_ref(event));
    if let Err(error) = state.agent.wake_peer(core, id) {
        crate::errors::internal(core, Some(id), "Waking the resumed thread", &error);
    }
    let current = state.store.lock().thread(id)?;
    crate::warps::emit_threads(core, std::slice::from_ref(&current))?;
    Ok(())
}

fn resume_stopped(
    core: &Core,
    thread: &crate::model::Thread,
    epochs: crate::agent::Epochs,
    by_user: bool,
) -> Result<bool> {
    let state = &core.state;
    let id = thread.id.clone();
    // Everything Resume does to the store happens in one hold of its lock,
    // after every check that could reject it: the checks, the release, the
    // marks, and, for a turn Stop All cut short, its recovery recorded and
    // queued. So a Resume one of the checks rejects changes nothing, and
    // nothing can start on the thread between the release and the recovery
    // (a steer, a peer wake) and make the recovery fail after the release.
    let mut resumed_peers = None;
    let team_cfg = state.config.lock().team_sharing;
    let recovery = {
        let mut store = state.store.lock();
        // The thread as it is now, not as Resume All sampled it: a
        // retirement since, say, has cleared its persistence.
        let current = store.thread(&id)?;
        let persistent = current.persistent.is_some();
        let interrupted = current.interrupted_by_all || crate::sleep::interrupted(&current);
        // A turn its peer events alone started (a captain reading its
        // workers' reports) has no request to recover: it starts again as
        // it began, persistent or not.
        let peer_only = interrupted && store.peer_only_interruption(&current)?;
        // Check external-team provenance and live authorization BEFORE
        // `check_resume` and `release_queue` (which clears `interrupted_by_all`/
        // `stopped_by_all`): if revoked, settle/cancel and leave the thread
        // paused so no `Caller::User` tick restarts revoked external work; if
        // authorized on a persistent thread, run full `check_resume` and
        // enqueue recovery with `Caller::ExternalTeam` (skipping `arm_tick`).
        let carried_ext =
            interrupted && !peer_only && store.carried_external_team_caller(&id)?.is_some();
        let hosted_owner = carried_ext
            .then(|| crate::team_sharing::hosted_owner_check(core))
            .flatten();
        if carried_ext
            && !crate::team_sharing::authorize_external_team_thread_resume_for_owner(
                &state.root,
                &team_cfg,
                &mut store,
                &id,
                hosted_owner.as_ref().map(Option::as_deref),
            )?
        {
            let updated = store.thread(&id)?;
            drop(store);
            let _ = crate::warps::emit_thread(core, &updated);
            return Ok(false);
        }
        let recovers = interrupted && (!persistent || carried_ext);
        let checked = store.check_resume(&current, recovers)?;
        if peer_only {
            store.check_peer_resume(&current)?;
        }
        if !state.agent.release_queue(&mut store, checked, epochs)? {
            return Ok(false);
        }
        let mut current = store.thread(&id)?;
        current.stopped_by_all = false;
        current.interrupted_by_all = false;
        if let Some(persistent) = &mut current.persistent
            && persistent.retry_after.is_some()
        {
            persistent.retry_after = None;
            persistent.failures = 0;
            persistent.quiet_ticks = 0;
        }
        if persistent && !recovers {
            store.arm_tick(&mut current)?;
        }
        store.save_thread(&current)?;
        if peer_only {
            // The events it was reading are in its history (`take_peers`
            // recorded them as it handed them over); one more, from River Pilot,
            // wakes it to finish what it was doing, as a peer-only turn.
            if current.status != Status::Idle {
                store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
            }
            resumed_peers = Some(store.post_peer(
                &id,
                crate::errors::SENDER,
                None,
                crate::delegation::PeerKind::Message,
                STOP_ALL_RESUMED,
            )?);
            None
        } else if recovers {
            store.mark_interrupted_for_recovery(&id)?;
            if let Some((message, mut alerts)) =
                store.enqueue_resume_checked(&id, uuid::Uuid::new_v4().to_string())?
            {
                // One already being sent, or delivered, is that recovery.
                let underway = message.state == queue::QueueState::Sending
                    || store.queued_message(&id, &message.id).is_err();
                for item in &mut alerts {
                    store.set_item_seq(item)?;
                }
                Some((message.id, underway, alerts))
            } else {
                None
            }
        } else {
            None
        }
    };
    #[cfg(test)]
    action_pause::run_hook(&id, "released");
    if let Some((request, underway, alerts)) = recovery {
        for item in alerts {
            core.emit(
                "river-pilot-event",
                json!({"kind":"item","threadId":id,"item":item}),
            )?;
        }
        queue::emit(core, &id)?;
        if !underway {
            queue::advance_as(core, &id, Some(request), Delivery::Now, by_user, epochs);
        }
    } else {
        if let Some(event) = &resumed_peers {
            crate::delegation::emit_peers(core, &id, std::slice::from_ref(event));
        }
        queue::advance_as(core, &id, None, Delivery::Queue, by_user, epochs);
        // Peer events that arrived while paused keep a
        // persistent thread from arming a tick; they start
        // its turn instead. The Resume is done by now (its marks released,
        // its note posted, its queue advanced), so a wake that fails is not
        // its rejection: one whose session cannot start settles the thread
        // itself (Failed, its error in the transcript, its callers and
        // watchers told), and any other failure goes to the thread's agent,
        // as after a kill.
        if let Err(error) = state.agent.wake_peer(core, &id) {
            crate::errors::internal(core, Some(&id), "Waking the resumed thread", &error);
        }
        let current = state.store.lock().thread(&id)?;
        crate::warps::emit_threads(core, std::slice::from_ref(&current))?;
    }
    Ok(true)
}

/// Test-only pauses in Send now and Resume All, at named points for one
/// thread, so a test can act (a Stop, a Stop All) exactly there.
#[cfg(test)]
pub(crate) mod action_pause {
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    type Pause = (
        String,
        &'static str,
        oneshot::Sender<()>,
        oneshot::Receiver<()>,
    );

    static PAUSES: Mutex<Vec<Pause>> = Mutex::new(Vec::new());

    type Hook = (String, &'static str, Box<dyn FnOnce() + Send>);

    static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

    /// Runs `hook` once, where a synchronous step on `thread` reaches `point`.
    pub(crate) fn install_hook(thread: &str, point: &'static str, hook: Box<dyn FnOnce() + Send>) {
        HOOKS.lock().unwrap().push((thread.to_owned(), point, hook));
    }

    pub(crate) fn run_hook(thread: &str, point: &'static str) {
        let hook = {
            let mut hooks = HOOKS.lock().unwrap();
            hooks
                .iter()
                .position(|(at, named, _)| at == thread && *named == point)
                .map(|index| hooks.remove(index).2)
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Pauses the action on `thread` at `point`: the first receiver resolves
    /// when it gets there, and it goes on once the sender is used.
    pub(crate) fn install(
        thread: &str,
        point: &'static str,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, at) = oneshot::channel();
        let (release, held) = oneshot::channel();
        PAUSES
            .lock()
            .unwrap()
            .push((thread.to_owned(), point, reached, held));
        (at, release)
    }

    pub(crate) async fn at(thread: &str, point: &'static str) {
        let pause = {
            let mut pauses = PAUSES.lock().unwrap();
            pauses
                .iter()
                .position(|(id, at, _, _)| id == thread && *at == point)
                .map(|index| pauses.remove(index))
        };
        if let Some((_, _, reached, held)) = pause {
            let _ = reached.send(());
            let _ = held.await;
        }
    }
}
