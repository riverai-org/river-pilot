//! Usage analytics: which pages the window shows and which actions are
//! taken, sent to the Mixpanel project a build names
//! (`RIVER_PILOT_MIXPANEL_TOKEN`, `docs/releasing.md`). A build that names
//! none makes, queues and stores nothing.
//!
//! An event is a name with fixed words, counts and flags: every value is a
//! variant of a type in this file or a key of `keybindings.json`, so no
//! title, message text, path, host name or id can be sent
//! (`docs/privacy.md`, "Usage analytics in the desktop app"). The window
//! reports only what it alone knows (`usage_track`); sends, answers,
//! approvals and new threads are reported here, where the host does them.
//!
//! The first-launch card asks, already checked, and nothing is sent until
//! it is answered; after that it is on until turned off in Settings →
//! Privacy. The install id is random, kept in `usage.json` in the data
//! directory, and deleted with the switch.
//! Events wait in memory only. There is no Mixpanel library: `Usage` posts
//! to Mixpanel's HTTP API.

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::debug;

/// The build's Mixpanel project: empty in a build that names none.
const TOKEN: &str = env!("RIVER_PILOT_MIXPANEL_TOKEN");
/// `ip=0`: Mixpanel neither stores the address nor derives a place from it.
const ENDPOINT: &str = "https://api.mixpanel.com/track?ip=0&verbose=1";
/// How long events gather before they are sent together.
const BATCH_WAIT: Duration = Duration::from_secs(5);
/// How long to wait after a send that did not get through.
const RETRY_WAIT: Duration = Duration::from_secs(60);
/// The longest the window's question of how usage analytics stand waits for
/// the daemon's record of a full reset.
const FOLLOW_WAIT: Duration = Duration::from_secs(5);
/// The most events one request carries.
const BATCH: usize = 50;
/// The most events kept while none can be sent; older ones are dropped.
const QUEUE_LIMIT: usize = 500;

/// Defines an enum of fixed words with its `ALL` list and each word's text.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }

        // The allowlist a test writes and checks (`usageAllowlist.json`) reads these.
        #[cfg(test)]
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn text(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

words! {
    /// A page the sidebar opens in the main pane (`destinations.ts`).
    MainView {
        Inbox => "inbox",
        Prs => "prs",
        History => "history",
        Overview => "overview",
    }
}

words! {
    /// A kind of workspace tab (`WORKSPACE_TAB_KINDS`, `workspace.ts`).
    WorkspaceView {
        Work => "work",
        Changes => "changes",
        ThreadPrs => "thread-prs",
        ThreadAnswers => "thread-answers",
        Plans => "plans",
        Briefs => "briefs",
        Instructions => "instructions",
        Scratchpad => "scratchpad",
        Daily => "daily",
        Needs => "needs",
        Analytics => "analytics",
        Simulator => "simulator",
        Browser => "browser",
        Memory => "memory",
        Plan => "plan",
        NewPlan => "new-plan",
        External => "external",
        Image => "image",
        Pdf => "pdf",
        File => "file",
        Reader => "reader",
    }
}

words! {
    /// A page of Settings (`SETTINGS_PAGES`, `Settings.tsx`).
    SettingsView {
        General => "general",
        Appearance => "appearance",
        Agent => "agent",
        Endpoints => "endpoints",
        Hosts => "hosts",
        Phones => "phones",
        Sharing => "sharing",
        Privacy => "privacy",
        Keys => "keys",
        About => "about",
    }
}

words! {
    /// How a command was run: by its shortcut, or from a menu or the
    /// command palette.
    Via {
        Key => "key",
        Menu => "menu",
    }
}

words! {
    /// What a row of the command palette was.
    PaletteKind {
        Command => "command",
        Thread => "thread",
        Setting => "setting",
        File => "file",
    }
}

words! {
    /// When a sent message is to reach the agent.
    Delivery {
        Queue => "queue",
        QueueAfterTurn => "queue_after_turn",
        Steer => "steer",
        Now => "now",
    }
}

impl From<river_pilot_core::queue::Delivery> for Delivery {
    fn from(delivery: river_pilot_core::queue::Delivery) -> Self {
        use river_pilot_core::queue::Delivery as Core;
        match delivery {
            Core::Queue => Self::Queue,
            Core::QueueAfterTurn => Self::QueueAfterTurn,
            Core::Steer => Self::Steer,
            Core::Now => Self::Now,
        }
    }
}

words! {
    /// A step of first-run setup.
    SetupStep {
        Folder => "folder",
        Appearance => "appearance",
        Connect => "connect",
        FirstThread => "first_thread",
    }
}

words! {
    /// How first-run setup ended: with a first thread, with sessions
    /// brought over from another tool, or put off.
    SetupEnd {
        FirstThread => "first_thread",
        Import => "import",
        Later => "later",
    }
}

words! {
    /// What setup's Connect step was answered with.
    ConnectChoice {
        SignIn => "sign_in",
        OwnProvider => "own_provider",
    }
}

words! {
    /// How a provider connects (`ProviderPreset.connect`), never which.
    ProviderKind {
        Key => "key",
        SignIn => "sign-in",
        Local => "local",
        Custom => "custom",
    }
}

words! {
    /// What brought the window to a thread from outside it.
    OpenedFrom {
        Notification => "notification",
        Tray => "tray",
    }
}

words! {
    /// A step of signing in to an account, never which account.
    SignInStep {
        Started => "started",
        CodeStarted => "code_started",
        CodeFinished => "code_finished",
        Cancelled => "cancelled",
        SignedOut => "signed_out",
    }
}

words! {
    /// What was done to a thread.
    ThreadAction {
        Rename => "rename",
        Stop => "stop",
        StopAll => "stop_all",
        Resume => "resume",
        ResumeAll => "resume_all",
        Kill => "kill",
        Delete => "delete",
        Fork => "fork",
        ForkToHost => "fork_to_host",
        Retire => "retire",
        MoveBacklog => "move_backlog",
        MoveActive => "move_active",
        UndoMove => "undo_move",
        Persist => "persist",
        Delegate => "delegate",
        FinishDelegation => "finish_delegation",
        MakeIndependent => "make_independent",
        Sleep => "sleep",
        Wake => "wake",
        Restore => "restore",
        Import => "import",
        ChangeModel => "change_model",
    }
}

words! {
    /// What was done to a Needs-you item.
    NeedAction {
        Dismiss => "dismiss",
        Complete => "complete",
        Restore => "restore",
    }
}

words! {
    /// What was done to a memory.
    MemoryAction {
        Approve => "approve",
        Edit => "edit",
        Invalidate => "invalidate",
        Promote => "promote",
        Purge => "purge",
    }
}

words! {
    /// What was done to a plan.
    PlanAction {
        Create => "create",
        Build => "build",
        Trash => "trash",
        Restore => "restore",
    }
}

words! {
    /// What was done to a thread's pull requests.
    PrAction {
        Attach => "attach",
        Detach => "detach",
    }
}

words! {
    /// What was done to a shared artifact.
    ShareAction {
        Create => "create",
        Update => "update",
        LiveSync => "live_sync",
        Revoke => "revoke",
    }
}

words! {
    /// A step of pairing or unpairing a phone.
    PhoneAction {
        Pair => "pair",
        Allow => "allow",
        Deny => "deny",
        Revoke => "revoke",
        UnpairAll => "unpair_all",
    }
}

words! {
    /// What was done to another computer this one works on.
    HostAction {
        Add => "add",
        Remove => "remove",
        Reconnect => "reconnect",
        Install => "install",
    }
}

words! {
    /// What was asked of the updater.
    UpdateAction {
        Check => "check",
        Install => "install",
        Channel => "channel",
        GoBack => "go_back",
    }
}

/// The page shown, by the pane that shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "pane", content = "view", rename_all = "snake_case")]
pub enum View {
    Main(MainView),
    Workspace(WorkspaceView),
    Settings(SettingsView),
}

/// The commands a shortcut, menu or the palette runs: the keys of
/// `keybindings.json`, so a command is reported by a name the repository
/// holds and never by anything else.
static KEYBINDINGS: &str = include_str!("../../src/keybindings.json");

/// The commands that are reported: those of the app and
/// its menus. Typing ones (send, a new line, indenting the daily note) are
/// not commands in this sense, and sends are counted as `message_sent`.
pub fn commands() -> Vec<String> {
    let bindings: serde_json::Map<String, Value> =
        serde_json::from_str(KEYBINDINGS).expect("keybindings.json is an object");
    bindings
        .iter()
        .filter(|(_, binding)| matches!(binding["scope"].as_str(), Some("app" | "menu")))
        .map(|(name, _)| name.clone())
        .collect()
}

/// A command the window ran: one of `commands()`, checked as it is read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Command(String);

impl<'de> Deserialize<'de> for Command {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        if commands().contains(&name) {
            Ok(Self(name))
        } else {
            // Never the value: it is whatever the window sent.
            Err(serde::de::Error::custom(
                "not a command of keybindings.json",
            ))
        }
    }
}

/// The provider and model a message went to, read from a thread's model
/// reference (`provider/model`) and the address its provider is set to, and
/// kept only where both are public names: a provider is named only if a
/// preset compiled into River Pilot has its id, is a hosted service, and
/// gives that very address, and a model only if its name is one River Pilot
/// itself was built with (`listed_models`). A server of the user's own, a
/// local one, a built-in provider pointed at another address, and any model
/// not on that list (a fine-tune, an account's own model, one newer than this
/// build) is `other`: nothing the user or a service typed is ever sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelUsed {
    pub provider: String,
    pub model: String,
}

/// What stands for a provider or model that is not named.
const OTHER: &str = "other";
/// The longest model name sent.
const MODEL_NAME_LIMIT: usize = 80;

impl ModelUsed {
    /// `base_url` is where the thread's host sends that provider's requests.
    /// The provider's id alone says nothing about what its models are
    /// called: one pointed at a gateway of the user's own serves their names.
    pub fn of(reference: &str, base_url: &str) -> Self {
        use river_pilot_core::provider::{Connect, preset};
        let other = || Self {
            provider: OTHER.to_owned(),
            model: OTHER.to_owned(),
        };
        let Some((provider, model)) = reference.split_once('/') else {
            return other();
        };
        let address = |url: &str| url.trim().trim_end_matches('/').to_ascii_lowercase();
        let hosted = preset(provider).is_some_and(|preset| {
            matches!(preset.connect, Connect::Key | Connect::SignIn)
                && !base_url.trim().is_empty()
                && preset
                    .providers
                    .iter()
                    .any(|its| address(&its.base_url) == address(base_url))
        });
        if !hosted {
            return other();
        }
        Self {
            provider: provider.to_owned(),
            model: if public_model(model) && listed_models().contains(model) {
                model.to_owned()
            } else {
                OTHER.to_owned()
            },
        }
    }
}

/// Every model name that may be sent: the ones written into this build, in
/// its presets (the model each recommends, those it serves without a listing,
/// those it names thinking levels or an offer for) and in the context windows
/// River Pilot starts with. They are fixed words like any other the reports
/// carry; a name read from a provider's listing or typed by the user is not
/// among them unless it is also one of these.
fn listed_models() -> &'static std::collections::BTreeSet<String> {
    static LISTED: std::sync::LazyLock<std::collections::BTreeSet<String>> =
        std::sync::LazyLock::new(|| {
            let presets = river_pilot_core::provider::presets().iter();
            let from_presets = presets.flat_map(|preset| {
                let served = preset
                    .providers
                    .iter()
                    .flat_map(|provider| provider.models.fixed.iter().cloned());
                let offered = preset
                    .offer
                    .iter()
                    .flat_map(|offer| offer.model_names.iter().map(|model| model.id.clone()));
                std::iter::once(preset.recommended_model.clone())
                    .chain(preset.model_efforts.keys().cloned())
                    .chain(served)
                    .chain(offered)
            });
            let windows = river_pilot_core::config::Config::default().models;
            from_presets
                .chain(windows.into_keys())
                // A pattern (`gpt-*`) names no one model.
                .filter(|name| !name.is_empty() && !name.contains('*'))
                .collect()
        });
    &LISTED
}

/// Whether `model` reads as a provider's catalog name: short, of the
/// characters such names are made of, and neither a fine-tune (`ft:…`, which
/// carries its organization) nor a model under an account other than the
/// provider's own (`accounts/<name>/…`).
fn public_model(model: &str) -> bool {
    let plain = !model.is_empty()
        && model.len() <= MODEL_NAME_LIMIT
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@'));
    let own_account = model
        .strip_prefix("accounts/")
        .is_none_or(|rest| rest.starts_with("fireworks/"));
    plain && !model.starts_with("ft:") && own_account
}

impl<'de> Deserialize<'de> for ModelUsed {
    /// Read from what the window hands over, the thread's model reference
    /// and its provider's address; only what `of` keeps of them goes on.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Sent {
            reference: String,
            #[serde(default)]
            base_url: String,
        }
        let sent = Sent::deserialize(deserializer)?;
        Ok(Self::of(&sent.reference, &sent.base_url))
    }
}

/// What the window reports: only what the host cannot see for itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WindowEvent {
    /// The window came to the front after being behind another app.
    AppForegrounded,
    ViewOpened(View),
    CommandRun {
        command: Command,
        via: Via,
    },
    PalettePicked {
        kind: PaletteKind,
    },
    /// A step of first-run setup came on screen.
    SetupStepShown {
        step: SetupStep,
    },
    SetupFinished {
        how: SetupEnd,
    },
    SetupConnectChosen {
        choice: ConnectChoice,
    },
    /// A provider was added: how it connects, never which.
    ProviderAdded {
        kind: ProviderKind,
    },
    /// Sessions were brought over from another tool: how many, never which.
    SessionsImported {
        imported: usize,
        failed: usize,
    },
    SearchResultOpened,
    /// The composer's suggested message was taken.
    SuggestionAccepted,
    /// A thread was opened from outside the window.
    ThreadOpenedFrom {
        from: OpenedFrom,
    },
    /// A message went to a model: `model` is the thread's model reference,
    /// of which `ModelUsed` keeps only public names.
    ModelUsed {
        model: ModelUsed,
    },
}

/// Everything usage analytics may send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UsageEvent {
    AppOpened,
    AppForegrounded,
    ViewOpened(View),
    CommandRun {
        command: Command,
        via: Via,
    },
    PalettePicked {
        kind: PaletteKind,
    },
    /// A message was sent: how many files came with it, never which.
    MessageSent {
        attachments: usize,
        delivery: Delivery,
    },
    ThreadStarted,
    QuestionAnswered,
    ApprovalAnswered {
        allow: bool,
    },
    SetupStepShown {
        step: SetupStep,
    },
    SetupFinished {
        how: SetupEnd,
    },
    SetupConnectChosen {
        choice: ConnectChoice,
    },
    ProviderAdded {
        kind: ProviderKind,
    },
    SessionsImported {
        imported: usize,
        failed: usize,
    },
    SearchResultOpened,
    SuggestionAccepted,
    ThreadOpenedFrom {
        from: OpenedFrom,
    },
    ModelUsed {
        provider: String,
        model: String,
    },
    SignIn {
        step: SignInStep,
    },
    ThreadAction {
        action: ThreadAction,
    },
    NeedHandled {
        action: NeedAction,
    },
    MemoryAction {
        action: MemoryAction,
    },
    PlanAction {
        action: PlanAction,
    },
    PrAction {
        action: PrAction,
    },
    ArtifactShared {
        action: ShareAction,
    },
    PhoneAction {
        action: PhoneAction,
    },
    HostAction {
        action: HostAction,
    },
    UpdateAction {
        action: UpdateAction,
    },
}

impl UsageEvent {
    /// What the user did by `action`, where that is something to count:
    /// never which thread, and nothing the window does by itself (selecting
    /// a thread, saving a draft, opening a document).
    pub fn of_action(action: &river_pilot_core::action::Action) -> Option<Self> {
        use river_pilot_core::action::Action as A;
        use river_pilot_core::model::Placement;
        let thread = |action| Some(Self::ThreadAction { action });
        let placed = |placement: &Placement| {
            thread(match placement {
                Placement::Retired => ThreadAction::Retire,
                Placement::Backlog => ThreadAction::MoveBacklog,
                Placement::Active => ThreadAction::MoveActive,
            })
        };
        match action {
            A::Approve { allow, .. } => Some(Self::ApprovalAnswered { allow: *allow }),
            A::SetTitle { .. } => thread(ThreadAction::Rename),
            A::SetModel { .. } => thread(ThreadAction::ChangeModel),
            A::Stop { .. } => thread(ThreadAction::Stop),
            A::StopAll { .. } => thread(ThreadAction::StopAll),
            A::Resume { .. } => thread(ThreadAction::Resume),
            A::ResumeAll => thread(ThreadAction::ResumeAll),
            A::KillThread { .. } | A::KillThreadAndTools { .. } => thread(ThreadAction::Kill),
            A::DeleteThread { .. } => thread(ThreadAction::Delete),
            A::ForkThread { .. } => thread(ThreadAction::Fork),
            A::ForkToHost { .. } => thread(ThreadAction::ForkToHost),
            A::SetPlacement { placement, .. } | A::PlaceWithUndo { placement, .. } => {
                placed(placement)
            }
            A::UndoPlacement { .. } => thread(ThreadAction::UndoMove),
            A::SetPersistent { .. } => thread(ThreadAction::Persist),
            A::SetDelegate { .. } => thread(ThreadAction::Delegate),
            A::FinishDelegation { .. } => thread(ThreadAction::FinishDelegation),
            A::MakeIndependent { .. } => thread(ThreadAction::MakeIndependent),
            A::DismissNeed { .. } => Some(Self::NeedHandled {
                action: NeedAction::Dismiss,
            }),
            A::CompleteNeed { .. } => Some(Self::NeedHandled {
                action: NeedAction::Complete,
            }),
            A::RestoreNeed { .. } => Some(Self::NeedHandled {
                action: NeedAction::Restore,
            }),
            A::Memory { op } => {
                use river_pilot_core::memory::MemoryOp as Op;
                // Only a change to the memories: looking at them is a page.
                let action = match op {
                    Op::Approve { .. } => MemoryAction::Approve,
                    Op::Edit { .. } => MemoryAction::Edit,
                    Op::Invalidate { .. } => MemoryAction::Invalidate,
                    Op::Promote { .. } => MemoryAction::Promote,
                    Op::Purge { .. } => MemoryAction::Purge,
                    _ => return None,
                };
                Some(Self::MemoryAction { action })
            }
            _ => None,
        }
    }

    /// What the user did by a thread's workflow `operation`, where that is
    /// something to count. Reads only its name.
    pub fn of_workflow(operation: &str) -> Option<Self> {
        let thread = |action| Some(Self::ThreadAction { action });
        let plan = |action| Some(Self::PlanAction { action });
        let pr = |action| Some(Self::PrAction { action });
        let share = |action| Some(Self::ArtifactShared { action });
        match operation {
            "create" => Some(Self::ThreadStarted),
            "sleep_thread" => thread(ThreadAction::Sleep),
            "wake_thread" => thread(ThreadAction::Wake),
            "restore" => thread(ThreadAction::Restore),
            "import" => thread(ThreadAction::Import),
            "create_plan" => plan(PlanAction::Create),
            "build_plan" => plan(PlanAction::Build),
            "trash_plan" => plan(PlanAction::Trash),
            "restore_plan" => plan(PlanAction::Restore),
            "attach_pr" => pr(PrAction::Attach),
            "detach_pr" => pr(PrAction::Detach),
            "share_create" => share(ShareAction::Create),
            "share_update" => share(ShareAction::Update),
            "share_set_live_sync" => share(ShareAction::LiveSync),
            "share_revoke" => share(ShareAction::Revoke),
            _ => None,
        }
    }

    /// What the user did by a backend `method`, where that is something to
    /// count. Reads only its name.
    pub fn of_backend(method: &str) -> Option<Self> {
        let phone = |action| Some(Self::PhoneAction { action });
        let host = |action| Some(Self::HostAction { action });
        match method {
            "phone_pair" => phone(PhoneAction::Pair),
            "phone_allow" => phone(PhoneAction::Allow),
            "phone_deny" => phone(PhoneAction::Deny),
            "phone_revoke" => phone(PhoneAction::Revoke),
            "phone_unpair_all" => phone(PhoneAction::UnpairAll),
            "add_host" => host(HostAction::Add),
            "remove_host" => host(HostAction::Remove),
            "reconnect_host" => host(HostAction::Reconnect),
            "host_install" => host(HostAction::Install),
            _ => None,
        }
    }
}

impl From<WindowEvent> for UsageEvent {
    fn from(event: WindowEvent) -> Self {
        match event {
            WindowEvent::AppForegrounded => Self::AppForegrounded,
            WindowEvent::ViewOpened(view) => Self::ViewOpened(view),
            WindowEvent::CommandRun { command, via } => Self::CommandRun { command, via },
            WindowEvent::PalettePicked { kind } => Self::PalettePicked { kind },
            WindowEvent::SetupStepShown { step } => Self::SetupStepShown { step },
            WindowEvent::SetupFinished { how } => Self::SetupFinished { how },
            WindowEvent::SetupConnectChosen { choice } => Self::SetupConnectChosen { choice },
            WindowEvent::ProviderAdded { kind } => Self::ProviderAdded { kind },
            WindowEvent::SessionsImported { imported, failed } => {
                Self::SessionsImported { imported, failed }
            }
            WindowEvent::SearchResultOpened => Self::SearchResultOpened,
            WindowEvent::SuggestionAccepted => Self::SuggestionAccepted,
            WindowEvent::ThreadOpenedFrom { from } => Self::ThreadOpenedFrom { from },
            WindowEvent::ModelUsed { model } => Self::ModelUsed {
                provider: model.provider,
                model: model.model,
            },
        }
    }
}

#[cfg(test)]
fn texts<T: Copy>(all: &[T], text: fn(T) -> &'static str) -> Vec<&'static str> {
    all.iter().map(|each| text(*each)).collect()
}

/// Every event and every value each property may take, as
/// `apps/desktop/src/usageAllowlist.json` holds it. A count is `"count"`, a
/// flag `"flag"`.
#[cfg(test)]
pub fn allowlist() -> Value {
    json!({
        "app_opened": [{}],
        "app_foregrounded": [{}],
        "view_opened": [
            { "pane": ["main"], "view": texts(MainView::ALL, MainView::text) },
            { "pane": ["workspace"], "view": texts(WorkspaceView::ALL, WorkspaceView::text) },
            { "pane": ["settings"], "view": texts(SettingsView::ALL, SettingsView::text) },
        ],
        "command_run": [{ "command": commands(), "via": texts(Via::ALL, Via::text) }],
        "palette_picked": [{ "kind": texts(PaletteKind::ALL, PaletteKind::text) }],
        "message_sent": [{ "attachments": "count", "delivery": texts(Delivery::ALL, Delivery::text) }],
        "thread_started": [{}],
        "question_answered": [{}],
        "approval_answered": [{ "allow": "flag" }],
        "setup_step_shown": [{ "step": texts(SetupStep::ALL, SetupStep::text) }],
        "setup_finished": [{ "how": texts(SetupEnd::ALL, SetupEnd::text) }],
        "setup_connect_chosen": [{ "choice": texts(ConnectChoice::ALL, ConnectChoice::text) }],
        "provider_added": [{ "kind": texts(ProviderKind::ALL, ProviderKind::text) }],
        "sessions_imported": [{ "imported": "count", "failed": "count" }],
        "search_result_opened": [{}],
        "suggestion_accepted": [{}],
        "thread_opened_from": [{ "from": texts(OpenedFrom::ALL, OpenedFrom::text) }],
        "model_used": [{ "provider": "preset", "model": "name" }],
        "sign_in": [{ "step": texts(SignInStep::ALL, SignInStep::text) }],
        "thread_action": [{ "action": texts(ThreadAction::ALL, ThreadAction::text) }],
        "need_handled": [{ "action": texts(NeedAction::ALL, NeedAction::text) }],
        "memory_action": [{ "action": texts(MemoryAction::ALL, MemoryAction::text) }],
        "plan_action": [{ "action": texts(PlanAction::ALL, PlanAction::text) }],
        "pr_action": [{ "action": texts(PrAction::ALL, PrAction::text) }],
        "artifact_shared": [{ "action": texts(ShareAction::ALL, ShareAction::text) }],
        "phone_action": [{ "action": texts(PhoneAction::ALL, PhoneAction::text) }],
        "host_action": [{ "action": texts(HostAction::ALL, HostAction::text) }],
        "update_action": [{ "action": texts(UpdateAction::ALL, UpdateAction::text) }],
    })
}

/// What `usage.json` holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// The random id events are counted under; absent while off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install: Option<String>,
    /// The user turned usage analytics off.
    #[serde(default)]
    off: bool,
    /// The first-launch card was answered: until then events only wait.
    #[serde(default)]
    asked: bool,
    /// The full reset this record last started over for, by the id the
    /// daemon records it under (`local_history::last_full_reset`): a reset
    /// with another id has not been followed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reset: Option<String>,
}

impl Saved {
    /// A first launch after the full reset `reset`: a new install id, on,
    /// and the card to answer again.
    fn started_over(reset: Option<String>) -> Self {
        Self {
            install: Some(uuid::Uuid::new_v4().to_string()),
            off: false,
            asked: false,
            reset,
        }
    }

    /// Reporting nothing, with no install id, where the record could not be
    /// read or kept.
    const fn closed(asked: bool) -> Self {
        Self {
            install: None,
            off: true,
            asked,
            reset: None,
        }
    }
}

/// An event waiting to be sent.
#[derive(Clone, Debug)]
struct Waiting {
    event: UsageEvent,
    /// When it happened, in milliseconds since 1970.
    at: i64,
    /// What Mixpanel drops a repeat of, so a retried batch counts once.
    insert: String,
}

/// How a send ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    /// Mixpanel refused the batch: sending it again would be refused again.
    Refused,
    /// Nothing reached Mixpanel: the batch is kept for later.
    Unreachable,
}

type Sent = Pin<Box<dyn Future<Output = Outcome> + Send>>;
/// Posts one request body to Mixpanel.
type Poster = Arc<dyn Fn(Value) -> Sent + Send + Sync>;

#[derive(Default)]
struct State {
    /// What `usage.json` held when last read or written.
    saved: Saved,
    /// A choice or a full reset could not be written: `saved` reports
    /// nothing and the file, which says otherwise, is not read again until
    /// one is.
    unkept: bool,
    queue: VecDeque<Waiting>,
}

struct Reporter {
    token: String,
    /// The app's version as the build names it.
    version: String,
    file: PathBuf,
    state: Mutex<State>,
    /// Whether the daemon's record of a full reset has been read
    /// (`Usage::follow_reset`): until it has, nothing is sent.
    followed: AtomicBool,
    /// Held while `usage.json` or the daemon's record is read or written, so
    /// an older reading never replaces a newer one. Taken before `state`,
    /// which `track` waits for and is never held across the disk.
    following: Mutex<()>,
    wake: Notify,
    send: Poster,
}

/// What Settings → Privacy shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct UsageState {
    /// This build names a project: without one there is nothing to show.
    available: bool,
    on: bool,
    /// The first-launch card was answered.
    asked: bool,
}

/// The app's usage analytics. `None` inside when the build names no project.
#[derive(Clone)]
pub struct Usage(Option<Arc<Reporter>>);

impl Usage {
    /// The build's reporter for the app at `version`, keeping its install id
    /// under `data`.
    pub fn open(data: &Path, version: &str) -> Self {
        // A test run never reports, whatever the build names.
        if TOKEN.is_empty() || cfg!(test) || cfg!(feature = "desktop-test") {
            return Self(None);
        }
        match poster() {
            Some(send) => Self::with(TOKEN, version, data, send),
            None => Self(None),
        }
    }

    /// A reporter for `token` that sends through `send`.
    fn with(token: &str, version: &str, data: &Path, send: Poster) -> Self {
        let file = data.join("usage.json");
        let reporter = Reporter {
            token: token.to_owned(),
            version: version.to_owned(),
            state: Mutex::new(State {
                saved: load(&file),
                ..State::default()
            }),
            file,
            followed: AtomicBool::new(false),
            following: Mutex::new(()),
            wake: Notify::new(),
            send,
        };
        let new = |saved: &Saved| !saved.off && saved.install.is_none();
        let first = new(&reporter.state.lock().saved);
        if first {
            // An id that cannot be kept would be a new install every launch:
            // `change` then reports nothing.
            let _ = reporter.change(|saved| {
                new(saved).then(|| Saved {
                    install: Some(uuid::Uuid::new_v4().to_string()),
                    ..saved.clone()
                })
            });
        }
        Self(Some(Arc::new(reporter)))
    }

    /// Queues `event`. Returns at once: nothing on an interaction path waits
    /// for the network.
    pub fn track(&self, event: impl Into<UsageEvent>) {
        let Some(reporter) = &self.0 else { return };
        let mut state = reporter.state.lock();
        if state.saved.off {
            return;
        }
        if state.queue.len() == QUEUE_LIMIT {
            state.queue.pop_front();
        }
        state.queue.push_back(Waiting {
            event: event.into(),
            at: chrono::Utc::now().timestamp_millis(),
            insert: uuid::Uuid::new_v4().simple().to_string(),
        });
        drop(state);
        reporter.wake.notify_one();
    }

    /// The window's word that a full reset went through: drops what waits and
    /// starts over as a first launch, under a new install id and with the
    /// card to answer again, so nothing later is counted with what came
    /// before. Does nothing more where the host already followed the reset
    /// the daemon records in `root`, its data directory.
    pub fn reset(&self, root: Option<&Path>) {
        let Some(reporter) = &self.0 else { return };
        let _following = reporter.following.lock();
        let id = recorded_reset(root).ok().flatten();
        reporter.start_over(id);
    }

    /// Starts over if the daemon records a full reset this record has not
    /// followed: one this launch asked for, or an earlier one whose window
    /// never said so or whose new record could not be kept. `root` is the
    /// data directory of the window's daemon, which need not be the app's
    /// own; `None` where no daemon on this computer is the window's.
    ///
    /// Until this has read the record, nothing is sent: whether a reset is
    /// owed is not known. Whether it could be read.
    fn follow_reset(&self, root: Option<&Path>) -> bool {
        let Some(reporter) = &self.0 else { return true };
        let _following = reporter.following.lock();
        reporter.refresh();
        let known = match recorded_reset(root) {
            Ok(id) => {
                if id.is_some() && reporter.state.lock().saved.reset != id {
                    reporter.start_over(id);
                }
                true
            }
            Err(error) => {
                debug!(error = %format!("{error:#}"), "usage analytics: full reset record not read");
                false
            }
        };
        reporter.followed.store(known, Ordering::SeqCst);
        known
    }

    /// `follow_reset` in the data directory of the window's daemon.
    pub async fn follow_daemon(&self) -> bool {
        self.follow_in(crate::hub::local_daemon_root()).await
    }

    /// `follow_reset` in the directory `root` finds.
    async fn follow_in(&self, root: impl Future<Output = DaemonRoot>) -> bool {
        let Some(reporter) = &self.0 else { return true };
        match root.await {
            Ok(root) => {
                let usage = self.clone();
                tokio::task::spawn_blocking(move || usage.follow_reset(root.as_deref()))
                    .await
                    .unwrap_or(false)
            }
            Err(error) => {
                debug!(error = %format!("{error:#}"), "usage analytics: daemon's data not found");
                reporter.followed.store(false, Ordering::SeqCst);
                false
            }
        }
    }

    /// `state` once a full reset the daemon records has been followed, so the
    /// card is not left out on the word of a record about to be replaced. Read
    /// each time: another window of the same daemon may have asked for one,
    /// and this one reloads after it (`localHistory.ts`).
    async fn settled_state(&self, root: impl Future<Output = DaemonRoot>) -> UsageState {
        let _ = tokio::time::timeout(FOLLOW_WAIT, self.follow_in(root)).await;
        if let Some(reporter) = &self.0 {
            let _following = reporter.following.lock();
            reporter.refresh();
        }
        self.state()
    }

    pub fn state(&self) -> UsageState {
        match &self.0 {
            None => UsageState {
                available: false,
                on: false,
                asked: false,
            },
            Some(reporter) => {
                let state = reporter.state.lock();
                UsageState {
                    available: true,
                    on: !state.saved.off,
                    asked: state.saved.asked,
                }
            }
        }
    }

    /// The user's choice, from the first-launch card or Settings → Privacy.
    /// Off drops what waits and forgets the install id, so turning usage
    /// analytics on again starts a new one. On lets what waited be sent.
    ///
    /// The choice stands only once `usage.json` holds it. If it cannot be
    /// written, this fails, and nothing is reported for the rest of this run
    /// whichever way the choice went: the next launch reads the file, so a
    /// choice kept only in memory would be undone there without a word.
    ///
    /// The card's answer (`prompt`) is the first word on it, never the last:
    /// where the choice was made meanwhile, here or in another running app
    /// that shares the file, that stands and the answer changes nothing.
    pub fn set(&self, on: bool, prompt: bool) -> anyhow::Result<UsageState> {
        if let Some(reporter) = &self.0 {
            let _following = reporter.following.lock();
            reporter.change(|saved| {
                (!prompt || !saved.asked).then(|| Saved {
                    install: on.then(|| {
                        let kept = saved.install.clone();
                        kept.unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
                    }),
                    off: !on,
                    asked: true,
                    reset: saved.reset.clone(),
                })
            })?;
            reporter.wake.notify_one();
        }
        Ok(self.state())
    }

    /// Sends what waits, a batch at a time, for as long as the app runs.
    pub async fn run(self) {
        let Some(reporter) = self.0.clone() else {
            return;
        };
        while !self.follow_daemon().await {
            tokio::time::sleep(RETRY_WAIT).await;
        }
        loop {
            reporter.wake.notified().await;
            tokio::time::sleep(BATCH_WAIT).await;
            loop {
                match self.send_next(crate::hub::local_daemon_root()).await {
                    Next::More => {}
                    Next::Later => tokio::time::sleep(RETRY_WAIT).await,
                    Next::Idle => break,
                }
            }
        }
    }

    /// Sends one batch, once `usage.json` and the daemon's record have been
    /// read again: another running app that shares them may have turned usage
    /// analytics off, or asked for a full reset, since the last one, and
    /// nothing goes out under what it ended.
    async fn send_next(&self, root: impl Future<Output = DaemonRoot>) -> Next {
        let Some(reporter) = &self.0 else {
            return Next::Idle;
        };
        if !self.follow_in(root).await {
            return Next::Later;
        }
        reporter.flush().await
    }
}

/// The data directory of the window's daemon (`hub::local_daemon_root`).
type DaemonRoot = anyhow::Result<Option<PathBuf>>;

/// What follows a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// Nothing waits.
    Idle,
    /// More waits and may be sent now.
    More,
    /// The batch did not get through: it waits to be sent again.
    Later,
}

/// The full reset recorded in `root`, a daemon's data directory.
fn recorded_reset(root: Option<&Path>) -> anyhow::Result<Option<String>> {
    root.map_or(Ok(None), river_pilot_core::local_history::last_full_reset)
}

impl Reporter {
    /// Takes up what `usage.json` holds now, which another running app may
    /// have changed. Called with `following` held.
    fn refresh(&self) {
        if !self.state.lock().unkept {
            self.take(load(&self.file));
        }
    }

    /// Goes on as `saved` says. What waits is dropped where it was gathered
    /// under another install id, or where usage analytics are off.
    fn take(&self, saved: Saved) {
        let mut state = self.state.lock();
        if saved.off || saved.install != state.saved.install {
            state.queue.clear();
        }
        state.saved = saved;
        state.unkept = false;
    }

    /// Replaces what `usage.json` holds with what `next` makes of it, or
    /// leaves it where that is `None`. No other running app writes the file
    /// between the reading and the writing. Where it cannot be written, this
    /// fails and nothing is reported until it can. Called with `following`
    /// held.
    fn change(&self, next: impl FnOnce(&Saved) -> Option<Saved>) -> anyhow::Result<()> {
        let locked = lock(&self.file);
        self.refresh();
        let now = self.state.lock().saved.clone();
        let Some(next) = next(&now) else {
            return Ok(());
        };
        if let Err(error) = locked.and_then(|_locked| save(&self.file, &next)) {
            let mut state = self.state.lock();
            state.queue.clear();
            state.unkept = true;
            state.saved = Saved {
                // A full reset counts as followed for this run; the file
                // names no such reset, so the next launch starts over again.
                reset: next.reset,
                ..Saved::closed(now.asked && next.asked)
            };
            return Err(error.context("usage.json could not be saved"));
        }
        self.take(next);
        Ok(())
    }

    /// Starts over for the full reset `reset`, unless `usage.json` says this
    /// or another running app already has. Called with `following` held.
    fn start_over(&self, reset: Option<String>) {
        let changed = self.change(|saved| {
            (reset.is_none() || saved.reset != reset).then(|| Saved::started_over(reset))
        });
        if let Err(error) = changed {
            debug!(error = %format!("{error:#}"), "usage analytics: full reset not kept");
        }
    }

    /// Sends one batch.
    async fn flush(&self) -> Next {
        if !self.followed.load(Ordering::SeqCst) {
            return Next::Idle;
        }
        let (body, count) = {
            let state = self.state.lock();
            // Nothing leaves before the first-launch card is answered.
            if !state.saved.asked {
                return Next::Idle;
            }
            let Some(install) = state.saved.install.as_deref() else {
                return Next::Idle;
            };
            let batch: Vec<&Waiting> = state.queue.iter().take(BATCH).collect();
            if batch.is_empty() {
                return Next::Idle;
            }
            (
                body(&self.token, &self.version, install, &batch),
                batch.len(),
            )
        };
        // Sent under no lock: the first of the batch tells whether the queue
        // still starts with it (a full queue drops its oldest; a full reset
        // or the switch turned off empties it).
        let first = body[0]["properties"]["$insert_id"].clone();
        let outcome = (self.send)(body).await;
        if outcome == Outcome::Unreachable {
            return Next::Later;
        }
        let mut state = self.state.lock();
        if state.queue.front().map(|waiting| json!(waiting.insert)) == Some(first) {
            let sent = count.min(state.queue.len());
            state.queue.drain(..sent);
        }
        if state.queue.is_empty() {
            Next::Idle
        } else {
            Next::More
        }
    }
}

/// What posts a request body to Mixpanel, or none where no HTTP client can be made.
fn poster() -> Option<Poster> {
    let client = rustls_provider::http_client()
        .timeout(Duration::from_secs(20))
        .user_agent("river-pilot-desktop")
        .build();
    let client = match client {
        Ok(client) => client,
        Err(error) => {
            debug!(%error, "usage analytics: no HTTP client");
            return None;
        }
    };
    Some(Arc::new(move |body| {
        let client = client.clone();
        Box::pin(async move {
            // The body is written and read here, so this crate asks nothing
            // of the HTTP client's own JSON support.
            let request = client
                .post(ENDPOINT)
                .header("content-type", "application/json")
                .body(body.to_string());
            match request.send().await {
                // `verbose=1`: Mixpanel answers 200 either way and says in the
                // body whether it took the batch.
                Ok(response) if response.status().is_success() => match response.bytes().await {
                    Ok(answer) => answered(&answer),
                    Err(error) => {
                        debug!(error = %error.without_url(), "usage analytics: unreadable answer");
                        Outcome::Unreachable
                    }
                },
                // Too many requests or too slow a one: the batch waits.
                Ok(response) if matches!(response.status().as_u16(), 408 | 429) => {
                    debug!(status = %response.status(), "usage analytics: asked to wait");
                    Outcome::Unreachable
                }
                Ok(response) if response.status().is_client_error() => {
                    debug!(status = %response.status(), "usage analytics: refused");
                    Outcome::Refused
                }
                Ok(response) => {
                    debug!(status = %response.status(), "usage analytics: not accepted");
                    Outcome::Unreachable
                }
                Err(error) => {
                    debug!(error = %error.without_url(), "usage analytics: not sent");
                    Outcome::Unreachable
                }
            }
        })
    }))
}

/// What Mixpanel's answer to a batch it received says became of it.
fn answered(answer: &[u8]) -> Outcome {
    match serde_json::from_slice::<Value>(answer) {
        Ok(answer) if answer["status"] == 1 => Outcome::Accepted,
        Ok(_) => {
            debug!("usage analytics: Mixpanel did not take the batch");
            Outcome::Refused
        }
        Err(error) => {
            debug!(%error, "usage analytics: unreadable answer");
            Outcome::Unreachable
        }
    }
}

/// What `file` holds. None yet is a first launch. One that cannot be read or
/// understood says nothing about what the user chose, so nothing is reported
/// and the card asks again, with its box cleared.
fn load(file: &Path) -> Saved {
    match fs_err::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            debug!(%error, "usage analytics: usage.json not understood");
            Saved::closed(false)
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
        Err(error) => {
            debug!(%error, "usage analytics: usage.json not read");
            Saved::closed(false)
        }
    }
}

/// Keeps other running apps from changing `file` until dropped, through a
/// lock file beside it: `save` replaces `file` itself. A file system without
/// locks goes without.
fn lock(file: &Path) -> anyhow::Result<std::fs::File> {
    let beside = fs_err::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(file.with_extension("lock"))?
        .into_parts()
        .0;
    match beside.lock() {
        Err(error) if error.kind() != std::io::ErrorKind::Unsupported => Err(error.into()),
        _ => Ok(beside),
    }
}

/// Replaces `file` whole: written beside it and renamed over it, so a write
/// cut short leaves the last choice in place rather than half of a new one.
fn save(file: &Path, saved: &Saved) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(saved)?;
    let beside = file.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = fs_err::write(&beside, bytes).and_then(|()| fs_err::rename(&beside, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    Ok(written?)
}

/// Mixpanel's name for the system the app runs on.
const fn os() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac OS X"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    }
}

/// The request body for `batch`: each event's name, its own properties, and
/// the same few about the app. Nothing here comes from the user's work.
fn body(token: &str, version: &str, install: &str, batch: &[&Waiting]) -> Value {
    batch
        .iter()
        .map(|waiting| {
            let mut properties = match serde_json::to_value(&waiting.event) {
                Ok(Value::Object(properties)) => properties,
                _ => serde_json::Map::new(),
            };
            let name = properties.remove("event").unwrap_or(Value::Null);
            properties.insert("token".into(), json!(token));
            properties.insert("distinct_id".into(), json!(format!("$device:{install}")));
            properties.insert("$device_id".into(), json!(install));
            properties.insert("$insert_id".into(), json!(waiting.insert));
            properties.insert("time".into(), json!(waiting.at));
            properties.insert("$os".into(), json!(os()));
            properties.insert("$app_version_string".into(), json!(version));
            json!({ "event": name, "properties": properties })
        })
        .collect()
}

/// Queues what the window reports.
#[tauri::command]
pub fn usage_track(event: WindowEvent, usage: tauri::State<'_, Usage>) {
    usage.track(event);
}

/// The window's word that a full reset went through.
#[tauri::command]
pub async fn usage_reset(usage: tauri::State<'_, Usage>) -> Result<(), String> {
    let root = crate::hub::local_daemon_root().await.ok().flatten();
    let usage = usage.inner().clone();
    tokio::task::spawn_blocking(move || usage.reset(root.as_deref()))
        .await
        .map_err(|error| error.to_string())
}

/// The user's choice; `prompt` where it answers the first-launch card.
#[tauri::command]
pub async fn usage_set(
    on: bool,
    prompt: bool,
    usage: tauri::State<'_, Usage>,
) -> Result<UsageState, String> {
    let usage = usage.inner().clone();
    tokio::task::spawn_blocking(move || usage.set(on, prompt))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub async fn usage_state(usage: tauri::State<'_, Usage>) -> Result<UsageState, String> {
    Ok(usage.settled_state(crate::hub::local_daemon_root()).await)
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
