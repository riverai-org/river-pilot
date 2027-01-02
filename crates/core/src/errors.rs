//! Where an error goes. An error about a thread goes to that thread's
//! agent as a peer event, which wakes it: the user would only paste it
//! there. Any error with no thread behind it, or one whose thread cannot
//! take it, is written to the daemon log and never shown in the window's
//! status bar. A repeat of the same error to the same thread within
//! `REPEAT_WINDOW` is dropped, so a failure the agent's own turn reproduces
//! cannot wake it in a loop. Only an error that needs the user's own hands
//! reaches the user, as a Needs-you card (`needs_you`) whose text spells
//! out the fix.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::Result;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tracing::{debug, error, warn};
use uuid::Uuid;

use crate::{app::Core, delegation::PeerKind};

/// The sender an error's peer event names.
pub const SENDER: &str = "river-pilot";

const REPEAT_WINDOW: Duration = Duration::from_secs(10 * 60);

static SENT: LazyLock<Mutex<HashMap<(String, String), Instant>>> = LazyLock::new(Mutex::default);

/// Sends `message` to `thread`'s agent, or writes it to the daemon log
/// when there is no thread or the thread cannot take it.
pub fn report(core: &Core, thread: Option<&str>, message: &str) {
    if let Some(thread) = thread {
        match to_agent(core, thread, message) {
            Ok(true) => return,
            Ok(false) => {
                debug!(%thread, %message, "dropped an error the agent just got");
                return;
            }
            Err(error) => {
                debug!(
                    %thread,
                    message = crate::credentials::scrub(message),
                    error = format!("{error:#}"),
                    "error could not reach the thread's agent"
                );
                return;
            }
        }
    }
    warn!(
        message = crate::credentials::scrub(message),
        "unscoped error"
    );
}

/// What a window is told when its call fails. A refusal River Pilot wrote for
/// the user passes through; a store, file or decoding failure underneath
/// is logged in full and the window gets one plain sentence.
pub fn refusal(error: &anyhow::Error) -> String {
    if error.chain().any(|cause| {
        cause.is::<rusqlite::Error>()
            || cause.is::<std::io::Error>()
            || cause.is::<serde_json::Error>()
    }) {
        error!(
            error = crate::credentials::scrub(&format!("{error:#}")),
            "a call failed in the store"
        );
        return INTERNAL_FAILURE.to_owned();
    }
    // Answered to a window or a linked host: no URL's credentials go with
    // it (`crate::credentials`).
    crate::credentials::scrub(&format!("{error:#}"))
}

/// What `refusal` tells a window about a failure underneath a call.
pub const INTERNAL_FAILURE: &str =
    "River Pilot could not complete that. Details are in the daemon log.";

/// A failure inside River Pilot, logged in full. One about a thread also goes to
/// that thread's agent when it can take it.
pub fn internal(core: &Core, thread: Option<&str>, what: &str, error: &anyhow::Error) {
    // Logged and posted to a thread, both of which leave this host: no
    // URL's credentials go with it (`crate::credentials`).
    let error = crate::credentials::scrub(&format!("{error:#}"));
    error!(thread = thread.unwrap_or(""), what, error);
    if let Some(thread) = thread
        && let Err(error) = to_agent(core, thread, &format!("{what}: {error}"))
    {
        debug!(%thread, what, error = format!("{error:#}"), "error could not reach the thread's agent");
    }
}

/// Posts `message` to `thread`'s agent and wakes it. Returns false when the
/// same message went to the same thread within `REPEAT_WINDOW`.
pub fn to_agent(core: &Core, thread: &str, message: &str) -> Result<bool> {
    let key = (thread.to_owned(), message.to_owned());
    {
        let mut sent = SENT.lock();
        let now = Instant::now();
        sent.retain(|_, at| now.duration_since(*at) < REPEAT_WINDOW);
        if sent.contains_key(&key) {
            return Ok(false);
        }
        sent.insert(key.clone(), now);
    }
    let text = format!(
        "River Pilot hit this error on your thread and sent it to you instead of showing it to the user. Fix it if it is yours to fix; otherwise tell the user what they need to do.\n\n{message}"
    );
    let posted = core
        .state
        .store
        .lock()
        .post_peer(thread, SENDER, None, PeerKind::Failure, &text);
    let event = match posted {
        Ok(event) => event,
        Err(error) => {
            SENT.lock().remove(&key);
            return Err(error);
        }
    };
    crate::delegation::emit_peers(core, thread, std::slice::from_ref(&event));
    core.state.agent.wake_peer(core, thread)?;
    Ok(true)
}

/// Overflow target metadata on a free-tier quota limit card (`Notice`),
/// enabling a 1-click continue-with-wallet action (sign in, top up, or
/// switch this thread privately onto wallet credits and resume).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverflowNotice {
    /// Target wallet preset id.
    pub preset: String,
    /// Bare model id that hit the free-tier limit.
    pub model: String,
    /// Thread id to switch and resume, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// A Needs-you card for something only the user can do. `text` says what
/// to do, never just what failed.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub id: String,
    pub title: String,
    pub text: String,
    /// A page the card links to, https only, such as the page a provider's
    /// refusal names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What the link to `url` says; without it, the card shows the page's
    /// address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_label: Option<String>,
    /// The sign-in account whose data sharing (`crate::sharing`) the card
    /// offers to turn on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing: Option<String>,
    /// The sign-in account the card offers to sign in to again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// Offers to open Settings → Providers so the user can add or switch
    /// providers (for example when a provider's quota or capacity is spent).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_providers: bool,
    /// Opens Settings → Hosts to check the GitHub CLI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_hosts: bool,
    /// Offers to check for a River Pilot update (for example when a provider
    /// refuses an outdated client build with `client_required`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_update: bool,
    /// Overflow action metadata when a free/trace-shared provider exhausts quota.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_target: Option<OverflowNotice>,
    /// The sign-in account or scoped account status key whose readiness or
    /// recovery supersedes this card (`withdraw_account`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Offers to open Edit warp for this warp ID (e.g. when its token budget
    /// is reached).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_warp: Option<String>,
}

impl Notice {
    /// A card saying `text` under `title`, with nothing more to offer.
    pub fn new(title: &str, text: &str) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title: title.to_owned(),
            text: text.to_owned(),
            ..Self::default()
        }
    }
}

/// Shows a Needs-you card until the user dismisses it. The same title and
/// text are shown once.
pub fn needs_you(core: &Core, title: &str, text: &str) {
    show(core, Notice::new(title, text));
}

/// `needs_you`, for a card that offers more than its text. A card with the
/// same title and text that offers the same fix, for the same account, is
/// shown once, with the page this one links to. A readiness card tagged with
/// `account` replaces any earlier readiness card for that same account so one
/// account never shows conflicting cards.
/// Inserts or replaces `notice` inside an already-locked `notices` list.
/// Account-tagged cards replace in place so each account has at most one card.
pub(crate) fn insert_notice_locked(notices: &mut Vec<Notice>, notice: Notice) {
    if let Some(wid) = notice.edit_warp.as_deref() {
        notices.retain(|n| n.edit_warp.as_deref() != Some(wid));
        notices.push(notice);
        return;
    }
    if let Some(account) = notice.account.as_deref() {
        if let Some(shown) = notices
            .iter_mut()
            .find(|shown| shown.account.as_deref() == Some(account))
        {
            shown.title = notice.title;
            shown.text = notice.text;
            shown.url = notice.url;
            shown.url_label = notice.url_label;
            shown.sharing = notice.sharing;
            shown.sign_in = notice.sign_in;
            shown.open_providers = notice.open_providers;
            shown.open_hosts = notice.open_hosts;
            shown.open_update = notice.open_update;
            shown.overflow_target = notice.overflow_target;
        } else {
            notices.push(notice);
        }
    } else {
        match notices.iter_mut().find(|shown| {
            shown.account.is_none()
                && shown.title == notice.title
                && shown.text == notice.text
                && shown.sharing == notice.sharing
                && shown.sign_in == notice.sign_in
                && shown.open_providers == notice.open_providers
                && shown.open_hosts == notice.open_hosts
                && shown.open_update == notice.open_update
                && shown.overflow_target.as_ref().map(|t| t.preset.as_str())
                    == notice.overflow_target.as_ref().map(|t| t.preset.as_str())
        }) {
            Some(shown) => {
                shown.url = notice.url;
                shown.url_label = notice.url_label;
                // Keep one provider-level limit card while updating its target
                // to the latest affected thread (each thread also renders its
                // own inline failed-turn overflow CTA).
                shown.overflow_target = notice.overflow_target;
            }
            None => notices.push(notice),
        }
    }
}

pub fn show(core: &Core, notice: Notice) {
    {
        let mut notices = core.state.notices.lock();
        insert_notice_locked(&mut notices, notice);
    }
    emit_notices(core);
}

/// Emits the current `core.state.notices` snapshot serialized under
/// `notices_publisher` so concurrent mutations never deliver a stale snapshot
/// after a newer one, without holding `core.state.notices` across `core.emit`.
pub(crate) fn emit_notices(core: &Core) {
    if let Err(error) = try_emit_notices(core) {
        error!(error = format!("{error:#}"), "emitting Needs-you notices");
    }
}

fn try_emit_notices(core: &Core) -> Result<()> {
    let _publishing = core.state.notices_publisher.lock();
    let snapshot = core.state.notices.lock().clone();
    core.emit("river-pilot-notices", &snapshot)
}

/// The one Needs-you card listing every file and folder River Pilot could not use.
pub const STARTUP_PROBLEMS: &str = "River Pilot could not use some of its files";

/// The part of `path`, a file River Pilot reads, that keeps River Pilot from using it,
/// and why, in words a user can act on; never the error itself, which the
/// log keeps.
pub fn diagnose(path: &Path) -> (PathBuf, &'static str) {
    // A folder on the way that is a file is what to fix.
    for folder in path.ancestors().skip(1) {
        match std::fs::metadata(folder) {
            Ok(found) if !found.is_dir() => {
                return (folder.to_path_buf(), "is a file, expected a folder");
            }
            Ok(_) => break,
            Err(_) => {}
        }
    }
    let reason = match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => "is a folder, expected a file",
        Ok(_) if std::fs::File::open(path).is_err() => "River Pilot may not read it",
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            "River Pilot may not read it"
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "is missing",
        _ => "is damaged",
    };
    (path.to_path_buf(), reason)
}

/// The startup-problems card's text for `problems`; `closed` while River Pilot runs
/// closed because its settings did not load (`config::degrade`).
pub fn startup_problems_text(problems: &[(PathBuf, &'static str)], closed: bool) -> String {
    let lines: Vec<String> = problems
        .iter()
        .map(|(path, reason)| format!("{} {reason}.", path.display()))
        .collect();
    let (it, it_is) = match problems.len() {
        1 => ("it", "it is"),
        _ => ("them", "they are"),
    };
    let closed = if closed {
        " Until its settings read, River Pilot keeps every thread paused and links to no other computer or model provider."
    } else {
        ""
    };
    format!(
        "{}\nRiver Pilot leaves {it} as {it_is}.{closed} Fix or move {it}, then restart River Pilot; the details are in the daemon log.",
        lines.join("\n")
    )
}

/// Lists `path`, a file River Pilot could not use, on the startup-problems card,
/// once, with why, and returns what it listed. The caller logs the details.
pub fn startup_problem(core: &Core, path: &Path) -> (PathBuf, &'static str) {
    list_startup_problem(core, diagnose(path))
}

/// Lists `problem`, a path and why River Pilot could not use it, on the
/// startup-problems card, once.
pub fn list_startup_problem(
    core: &Core,
    problem: (PathBuf, &'static str),
) -> (PathBuf, &'static str) {
    let text = {
        let mut problems = core.state.startup_problems.lock();
        if problems.iter().any(|(listed, _)| *listed == problem.0) {
            return problem;
        }
        problems.push(problem.clone());
        let closed = core
            .state
            .settings_closed
            .load(std::sync::atomic::Ordering::Relaxed);
        startup_problems_text(&problems, closed)
    };
    withdraw(core, STARTUP_PROBLEMS);
    needs_you(core, STARTUP_PROBLEMS, &text);
    problem
}

/// Removes the Needs-you card titled `title`, if one is shown, and reports
/// whether a card was removed.
pub fn withdraw(core: &Core, title: &str) -> bool {
    {
        let mut notices = core.state.notices.lock();
        let before = notices.len();
        notices.retain(|notice| notice.title != title);
        if notices.len() == before {
            return false;
        }
    }
    emit_notices(core);
    true
}

/// Removes any Needs-you card waiting on `account`'s readiness, if one is shown.
pub fn withdraw_account(core: &Core, account: &str) {
    {
        let mut notices = core.state.notices.lock();
        let before = notices.len();
        notices.retain(|notice| notice.account.as_deref() != Some(account));
        if notices.len() == before {
            return;
        }
    }
    emit_notices(core);
}

/// Removes any overflow limit card (`overflow_target.is_some()`) targeting
/// `thread_id`, or all overflow limit cards when `thread_id` is `None`.
pub fn withdraw_overflow(core: &Core, thread_id: Option<&str>) {
    {
        let mut notices = core.state.notices.lock();
        let before = notices.len();
        notices.retain(|notice| match &notice.overflow_target {
            Some(target) => match thread_id {
                Some(id) => target.thread_id.as_deref() != Some(id),
                None => false,
            },
            None => true,
        });
        if notices.len() == before {
            return;
        }
    }
    emit_notices(core);
}

pub fn withdraw_warp_budget(core: &Core, warp_id: &str) {
    let changed = {
        let mut n = core.state.notices.lock();
        let before = n.len();
        n.retain(|x| x.edit_warp.as_deref() != Some(warp_id));
        n.len() != before
    };
    if changed {
        emit_notices(core);
    }
}

/// Removes the Needs-you card `id`.
pub fn dismiss(core: &Core, id: &str) -> Result<Vec<Notice>> {
    let notices = {
        let mut notices = core.state.notices.lock();
        notices.retain(|notice| notice.id != id);
        notices.clone()
    };
    try_emit_notices(core)?;
    Ok(notices)
}
