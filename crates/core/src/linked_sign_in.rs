//! Signing the person's other computers in. A daemon signed in to a sign-in
//! whose server exchanges tokens (RFC 8693, `oauth::Session::exchange`)
//! signs each host it is linked to in as well, with no prompt: when the link
//! comes up, when its own sign-in starts working, and when the linked host's
//! sign-in changes, it asks the host where it stands (`Op::Standing`); a host
//! that lacks a working session of that account, and whose person did not
//! sign it out, gets one. The session is the host's own, never a copy of this
//! one's: the server issues it by exchanging this daemon's current access
//! token, named for the host, and it travels over the link once
//! (`Op::Handoff`), to be kept by the host as its own sign-in
//! (`oauth::Session::adopt`), which adds the sign-in and its preset's
//! providers there if they are missing. A server stays on the model it had
//! (`oauth::keep_default`), and says so when it takes the session and when
//! asked where it stands.
//!
//! Only a linked host gets one: a daemon this one dials from `hosts.toml`,
//! or one that dialed it over its own socket, both the person's own. Nothing
//! is kept here of what was handed over, except, until the host's answer is
//! known, a session whose answer the link lost, so it can be revoked if the
//! host did not keep it. A session the host refused is revoked at once, so
//! none is left behind at the server.
//!
//! Each side keeps what happened for Settings, by host: what this daemon did
//! for the host (`given`) and what the host did for it (`received`).
//! Failures are kept until the next attempt, which the next link-up or
//! sign-in change makes. The person signs a host out from here
//! (`Op::Release`), which revokes its session at the server and moves a
//! server's new threads off its models (`oauth::move_off`); neither that
//! nor a sign-out on the host itself is undone until they sign in again,
//! there or from here (`explicit`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::{
    app::Core,
    config::Config,
    link,
    oauth::{ExchangeError, Grant, Kept, SignInConfig, SignedInBy, Standing},
    peers::Peer,
    session::Request,
};

/// The event Settings refreshes the hosts' sign-ins on.
pub const EVENT: &str = "river-pilot-linked-sign-ins";

/// What one linked host asks of another about a sign-in.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Op {
    /// Where this daemon stands with the sign-in `account` at `issuer` for
    /// `client_id` (`oauth::Standing`). `explicit`: the person asked on the
    /// linked host, so a sign-out here does not stand in the way.
    Standing {
        account: String,
        issuer: String,
        client_id: String,
        #[serde(default)]
        explicit: bool,
        /// The asking host's sign-in now (`oauth::Stored::sign_in_id`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<String>,
        /// A hand-off whose answer the link lost, to say what became of it
        /// (`Standing::handoff`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff: Option<String>,
    },
    /// A session the linked host made for this daemon, or why it could
    /// make none (`Handoff`).
    Handoff(Box<Handoff>),
    /// The person, on the linked host, signs this daemon out of `account`:
    /// its session is revoked at the server, and no linked host signs it in
    /// again until the person does.
    Release { account: String },
}

/// A session a linked host made for this daemon (`grant`), to keep as its
/// own sign-in `account`; or why it could make none (`error`). `handoff`
/// names the attempt, so a delivery repeated after a dropped link is
/// answered as done. `config` is the sign-in as the linked host has it, and
/// `preset` the preset it came from there: this daemon adds the sign-in, and
/// that preset's providers from its own presets, when it has no sign-in by
/// that name.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub account: String,
    pub handoff: String,
    pub config: SignInConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default)]
    pub explicit: bool,
    /// Where this daemon said it stood when asked (`Standing::version`):
    /// a sign-out here since then refuses the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// The linked host's sign-in that made the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Standing { .. } => "standing",
            Self::Handoff(_) => "handoff",
            Self::Release { .. } => "release",
        }
    }
}

/// What happened between this daemon and a linked host for one sign-in.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Signed in: the host by this daemon, or this daemon by the host.
    SignedIn,
    /// The host holds a working session already: its own, or one another
    /// host made (`detail` names that host).
    SignedInElsewhere,
    /// The person signed the host out, there or from here; only their word
    /// signs it in again.
    SignedOut,
    /// The host's session was ended at the server (revoked there, or gone
    /// unused) while this daemon's sign-in went on; only the person's word
    /// signs it in again, so a revocation at the server holds.
    Ended,
    /// The host would not take a session now (`detail` says why).
    Skipped,
    /// No session was made or kept (`detail` says why); tried again at the
    /// next link-up or sign-in change.
    Failed,
    /// The sign-in's server does not sign other computers in yet; tried
    /// again at the next link-up or sign-in change.
    NotYet,
    /// The host runs a River Pilot from before linked sign-in.
    Older,
}

/// One thing that happened, and when.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The model the host kept for new threads when this daemon signed it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Kept>,
    pub at: String,
}

impl Outcome {
    fn new(kind: Kind, detail: Option<String>) -> Self {
        Self {
            kind,
            detail,
            kept: None,
            at: crate::store::utc_now(),
        }
    }
}

/// What happened with one sign-in between this daemon and one host, both
/// ways.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// What Settings calls the sign-in.
    pub label: String,
    /// What this daemon did for the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<Outcome>,
    /// What the host did for this daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received: Option<Outcome>,
    /// A session this daemon made for the host that no host kept and the
    /// server could not be told to end yet: shown until it is ended,
    /// whatever happens since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<Outcome>,
}

/// A session handed to a host whose answer the link lost.
struct Unconfirmed {
    handoff: String,
    grant: Grant,
}

/// A session this daemon made that no host kept and the server could not
/// yet be told to end: tried again at the next attempt for its account.
struct Unrevoked {
    host: String,
    account: String,
    grant: Grant,
}

/// What became of the last hand-off a host made this daemon, for one
/// sign-in, as the host asks when the link lost the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Received {
    Processing,
    Kept,
    Refused,
}

impl Received {
    fn name(self) -> &'static str {
        match self {
            Self::Processing => "processing",
            Self::Kept => "kept",
            Self::Refused => "refused",
        }
    }
}

/// Held while one host and account's attempt runs.
type Attempt = Arc<tokio::sync::Mutex<()>>;

/// The linked sign-ins' state on this daemon, kept in memory.
#[derive(Default)]
pub struct LinkedSignIns {
    /// By host id, then account.
    entries: Mutex<BTreeMap<String, BTreeMap<String, Entry>>>,
    /// One attempt per host and account at a time.
    attempts: Mutex<HashMap<(String, String), Attempt>>,
    /// By host id and account.
    unconfirmed: Mutex<HashMap<(String, String), Unconfirmed>>,
    /// Sessions to end at the server still.
    unrevoked: Mutex<Vec<Unrevoked>>,
    /// The last hand-off each host made this daemon, by host id and
    /// account: its id, and what became of it.
    received: Mutex<HashMap<(String, String), (String, Received)>>,
    /// This daemon's own sign-ins that changed since the watcher last
    /// looked.
    changed: Mutex<BTreeSet<String>>,
    wake: tokio::sync::Notify,
    /// When the watcher may next try a host and account whose last attempt
    /// failed, and how long it waits after the next failure: a sign-in that
    /// renews at every attempt (short-lived tokens) never retries in a
    /// loop. A link-up and the person's word try at once.
    backoff: Mutex<HashMap<(String, String), (std::time::Instant, std::time::Duration)>>,
    /// Hosts and accounts whose sign-in changed while they waited out a
    /// failure: tried once the wait ends (`defer`), one timer each.
    deferred: Mutex<BTreeSet<(String, String)>>,
}

/// The first wait after a failed attempt, doubled after each one that
/// follows, up to `RETRY_MOST`.
const RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(2);
const RETRY_MOST: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl LinkedSignIns {
    /// This daemon's sign-in `account` changed; the watcher (`start`)
    /// signs the linked hosts in once it works.
    pub fn own_changed(&self, account: &str) {
        self.changed.lock().insert(account.to_owned());
        self.wake.notify_one();
    }

    /// Whether the watcher may try `host` and `account` now.
    fn may_retry(&self, host: &str, account: &str) -> bool {
        self.backoff
            .lock()
            .get(&(host.to_owned(), account.to_owned()))
            .is_none_or(|(next, _)| std::time::Instant::now() >= *next)
    }

    /// How an attempt for `host` and `account` ended: a failure puts the
    /// next automatic one off, anything else lets it through.
    fn attempted(&self, host: &str, account: &str, kind: Kind) {
        let key = (host.to_owned(), account.to_owned());
        let mut backoff = self.backoff.lock();
        if matches!(kind, Kind::Failed | Kind::NotYet) {
            let wait = backoff
                .get(&key)
                .map_or(RETRY_FIRST, |(_, wait)| (*wait * 2).min(RETRY_MOST));
            backoff.insert(key, (std::time::Instant::now() + wait, wait));
        } else {
            backoff.remove(&key);
        }
    }

    /// Shows, or clears, that a session made for `host` still has to be
    /// ended at the server.
    fn cleanup(&self, host: &str, account: &str, label: &str, detail: Option<String>) {
        let mut entries = self.entries.lock();
        let entry = entries
            .entry(host.to_owned())
            .or_default()
            .entry(account.to_owned())
            .or_default();
        entry.label = label.to_owned();
        entry.cleanup = detail.map(|detail| Outcome::new(Kind::Failed, Some(detail)));
    }

    fn attempt(&self, host: &str, account: &str) -> Attempt {
        self.attempts
            .lock()
            .entry((host.to_owned(), account.to_owned()))
            .or_default()
            .clone()
    }

    fn record(
        &self,
        host: &str,
        account: &str,
        label: &str,
        given: Option<Outcome>,
        received: Option<Outcome>,
    ) {
        let mut entries = self.entries.lock();
        let entry = entries
            .entry(host.to_owned())
            .or_default()
            .entry(account.to_owned())
            .or_default();
        entry.label = label.to_owned();
        if given.is_some() {
            entry.given = given;
        }
        if received.is_some() {
            entry.received = received;
        }
    }

    /// Every host's entries, by host id.
    pub fn summary(&self) -> BTreeMap<String, BTreeMap<String, Entry>> {
        self.entries.lock().clone()
    }
}

/// Runs the watcher for the life of the daemon: each time one of this
/// daemon's sign-ins changes and works, every linked host is offered it, so
/// an attempt that failed is made again. Changes that come while it looks
/// are taken together, and each host's attempts for an account run one at a
/// time; an offer to a host that needs nothing is one question.
pub fn start(core: &Core) {
    let core = core.clone();
    core.runtime().clone().spawn(async move {
        loop {
            core.state.linked_sign_ins.wake.notified().await;
            let changed = std::mem::take(&mut *core.state.linked_sign_ins.changed.lock());
            for account in changed {
                if core
                    .state
                    .sign_ins
                    .get(&account)
                    .is_ok_and(|session| session.status().ready)
                {
                    for peer in core.state.peers.all() {
                        if core.state.linked_sign_ins.may_retry(&peer.host, &account) {
                            spawn_offer(&core, &peer.host, &account, false);
                        } else {
                            defer(&core, &peer.host, &account);
                        }
                    }
                }
            }
        }
    });
}

/// A change of `account` came while `host` waited out a failed attempt: it
/// is tried once the wait ends, if the sign-in still works then, and put
/// off again if another failure moved the wait on. Changes meanwhile share
/// the one timer.
fn defer(core: &Core, host: &str, account: &str) {
    let key = (host.to_owned(), account.to_owned());
    if !core
        .state
        .linked_sign_ins
        .deferred
        .lock()
        .insert(key.clone())
    {
        return;
    }
    let core = core.clone();
    core.runtime().clone().spawn(async move {
        loop {
            let next = core
                .state
                .linked_sign_ins
                .backoff
                .lock()
                .get(&key)
                .map(|(next, _)| *next);
            match next {
                Some(next) if std::time::Instant::now() < next => {
                    tokio::time::sleep_until(next.into()).await;
                }
                _ => break,
            }
        }
        core.state.linked_sign_ins.deferred.lock().remove(&key);
        let (host, account) = key;
        if core.state.peers.get(&host).is_some()
            && core
                .state
                .sign_ins
                .get(&account)
                .is_ok_and(|session| session.status().ready)
        {
            spawn_offer(&core, &host, &account, false);
        }
    });
}

/// `peer` linked, or caught up again after its link came back: it is
/// offered each of this daemon's working sign-ins.
pub fn linked(core: &Core, peer: &Peer) {
    for (account, session) in core.state.sign_ins.sessions() {
        if session.status().ready {
            spawn_offer(core, &peer.host, &account, false);
        }
    }
}

/// The linked host `host` says its sign-in `account` changed: if it no
/// longer works there, this daemon offers it again.
pub fn peer_changed(core: &Core, host: &str, payload: &Value) {
    let Some(account) = payload["account"].as_str() else {
        return;
    };
    if core
        .state
        .sign_ins
        .get(account)
        .is_ok_and(|session| session.status().ready)
    {
        spawn_offer(core, host, account, false);
    }
}

/// The linked host `host` says its settings changed: where it kept a model
/// for new threads, it is asked whether they are still on it.
pub fn settings_changed(core: &Core, host: &str) {
    let entries = core.state.linked_sign_ins.summary();
    for (account, entry) in entries.get(host).into_iter().flatten() {
        if entry.given.as_ref().is_some_and(|it| it.kept.is_some()) {
            peer_changed(core, host, &json!({"account": account}));
        }
    }
}

fn spawn_offer(core: &Core, host: &str, account: &str, explicit: bool) {
    let (core, host, account) = (core.clone(), host.to_owned(), account.to_owned());
    core.runtime().clone().spawn(async move {
        if let Err(error) = offer(&core, &host, &account, explicit).await {
            warn!(%host, %account, error = %format!("{error:#}"), "signing a linked host in");
        }
    });
}

/// Whether an error from a call to a peer may have come after the peer ran
/// it: the link itself failed, so its answer is unknown.
fn unknown_outcome(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    message.starts_with(link::LINK_ERROR) || message.contains(link::REPLAY_UNKNOWN)
}

/// Offers the linked host `host` a session of this daemon's sign-in
/// `account` if it lacks one that works, recording what happened. With
/// `explicit`, the person asked, so a sign-out on the host does not stand
/// in the way. Errors only when there is no such host or sign-in here;
/// everything that happens with the host is recorded instead.
pub async fn offer(core: &Core, host: &str, account: &str, explicit: bool) -> Result<()> {
    let linked = &core.state.linked_sign_ins;
    let attempt = linked.attempt(host, account);
    let _one_at_a_time = attempt.lock().await;
    let peer = core
        .state
        .peers
        .get(host)
        .with_context(|| format!("No linked host has the id {host}"))?;
    let session = core.state.sign_ins.get(account)?;
    let label = session.display_name();
    let record_kept = |kind: Kind, detail: Option<String>, kept: Option<Kept>| {
        linked.attempted(host, account, kind);
        let mut given = Outcome::new(kind, detail);
        given.kept = kept;
        linked.record(host, account, &label, Some(given), None);
        emit(core);
    };
    let record = |kind: Kind, detail: Option<String>| record_kept(kind, detail, None);
    if !session.status().ready {
        if explicit {
            bail!("Sign in to {label} here first");
        }
        return Ok(());
    }
    match peer.capability(link::LINKED_SIGN_IN) {
        Some(true) => {}
        Some(false) => {
            record(Kind::Older, None);
            return Ok(());
        }
        None => {
            if explicit {
                bail!("{} is offline", peer.name);
            }
            return Ok(());
        }
    }
    retry_revocations(core, &session, account).await;
    session.retry_ends().await;
    let config = session.config();
    let key = (host.to_owned(), account.to_owned());
    let unconfirmed = linked
        .unconfirmed
        .lock()
        .get(&key)
        .map(|unconfirmed| unconfirmed.handoff.clone());
    let standing = peer
        .call(Request::LinkedSignIn {
            op: Box::new(Op::Standing {
                account: account.to_owned(),
                issuer: config.issuer.clone(),
                client_id: config.client_id.clone(),
                explicit,
                epoch: session.sign_in_id(),
                handoff: unconfirmed,
            }),
        })
        .await
        .and_then(|answer| Ok(serde_json::from_value::<Standing>(answer)?));
    let standing = match standing {
        Ok(standing) => standing,
        Err(error) => {
            record(
                Kind::Failed,
                Some(format!("Could not ask {}: {}", peer.name, plain(&error))),
            );
            return Ok(());
        }
    };
    if !settle_unconfirmed(core, &session, host, account, &standing).await {
        record(
            Kind::Failed,
            Some(format!(
                "{} is still taking the session this computer made for it; checking again shortly",
                peer.name
            )),
        );
        let (core, host, account) = (core.clone(), host.to_owned(), account.to_owned());
        core.runtime().clone().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            spawn_offer(&core, &host, &account, false);
        });
        return Ok(());
    }
    if !standing.wanted {
        let (kind, detail) = if standing.signed_in {
            match &standing.signed_in_by {
                Some(by) if by.host == core.state.host => (Kind::SignedIn, None),
                Some(by) => (Kind::SignedInElsewhere, Some(by.name.clone())),
                None => (Kind::SignedInElsewhere, None),
            }
        } else if standing.declined {
            (Kind::SignedOut, None)
        } else if standing.blocked {
            (Kind::Skipped, standing.reason.clone())
        } else if standing.ended {
            (Kind::Ended, None)
        } else {
            (Kind::Skipped, standing.reason.clone())
        };
        // Said of the session this very sign-in made: an earlier one may be
        // another person's, who shares otherwise.
        let kept = standing.kept.filter(|_| {
            let by = standing.signed_in_by.as_ref();
            by.is_some_and(|by| by.host == core.state.host && by.epoch == session.sign_in_id())
        });
        record_kept(kind, detail, kept);
        return Ok(());
    }
    let handoff = uuid::Uuid::new_v4().to_string();
    let preset = crate::provider::presets()
        .iter()
        .find(|preset| {
            preset.sign_in == account
                && preset.oauth.as_ref().is_some_and(|oauth| {
                    oauth.issuer == config.issuer && oauth.client_id == config.client_id
                })
        })
        .map(|preset| preset.id.clone());
    let deliver = |grant: Option<Grant>, epoch: Option<String>, error: Option<String>| {
        Request::LinkedSignIn {
            op: Box::new(Op::Handoff(Box::new(Handoff {
                account: account.to_owned(),
                handoff: handoff.clone(),
                config: config.clone(),
                preset: preset.clone(),
                explicit,
                since: standing.version,
                epoch,
                grant,
                error,
            }))),
        }
    };
    // Why no session was made is shown on the host too; a host that cannot
    // be told now hears at the next attempt.
    let failed = |kind: Kind, message: String| {
        record(kind, Some(message.clone()));
        let request = deliver(None, None, Some(message));
        let peer = peer.clone();
        async move {
            let _ = peer.call(request).await;
        }
    };
    match session.exchanges().await {
        Ok(true) => {}
        Ok(false) => {
            failed(
                Kind::NotYet,
                format!("{label} does not sign in other computers yet"),
            )
            .await;
            return Ok(());
        }
        Err(error) => {
            failed(Kind::Failed, format!("{error:#}")).await;
            return Ok(());
        }
    }
    let exchanged = match session.exchange(&peer.name).await {
        Ok(exchanged) => exchanged,
        Err(ExchangeError::Superseded(grant)) => {
            // Made for a sign-in that has since changed: never handed over,
            // and ended at the server, now or at the next attempt.
            if let Err(error) = session.revoke_grant(&grant).await {
                keep_to_end(core, host, account, &label, *grant, &error);
            }
            failed(
                Kind::Failed,
                "The sign-in changed meanwhile; trying again later".to_owned(),
            )
            .await;
            return Ok(());
        }
        Err(error) => {
            let kind = match error {
                ExchangeError::Unsupported(_) => Kind::NotYet,
                _ => Kind::Failed,
            };
            failed(kind, error.to_string()).await;
            return Ok(());
        }
    };
    let grant = exchanged.grant;
    match peer
        .call(deliver(Some(grant.clone()), exchanged.epoch, None))
        .await
    {
        Ok(answer) => {
            info!(%host, %account, "signed a linked host in");
            // Not there from a host that kept none, or from before it said so.
            let kept = serde_json::from_value(answer["kept"].clone());
            record_kept(Kind::SignedIn, None, kept.unwrap_or_default());
        }
        Err(error) if unknown_outcome(&error) => {
            // The host may have kept it: the next attempt asks about this
            // hand-off, and revokes it if the host did not keep it.
            linked
                .unconfirmed
                .lock()
                .insert(key, Unconfirmed { handoff, grant });
            record(
                Kind::Failed,
                Some(format!(
                    "The link to {} dropped while signing it in: {}",
                    peer.name,
                    plain(&error)
                )),
            );
        }
        Err(error) => {
            if let Err(revoked) = session.revoke_grant(&grant).await {
                warn!(%host, %account, error = %format!("{revoked:#}"), "revoking a session a linked host refused");
                keep_to_end(core, host, account, &label, grant, &revoked);
            }
            record(Kind::Failed, Some(plain(&error)));
        }
    }
    Ok(())
}

/// What Settings says of a session made for `name` the server could not be
/// told to end.
fn unrevoked(name: &str, error: &anyhow::Error) -> String {
    format!(
        "The session made for {name} could not be ended yet ({error:#}); trying again at the next attempt"
    )
}

/// Tries again to end, at the server, each session made for a host that no
/// host kept, of `account`; those it still cannot end stay, and Settings
/// says so for their host.
async fn retry_revocations(core: &Core, session: &crate::oauth::Session, account: &str) {
    let linked = &core.state.linked_sign_ins;
    let waiting: Vec<Unrevoked> = {
        let mut unrevoked = linked.unrevoked.lock();
        let (mine, others) = std::mem::take(&mut *unrevoked)
            .into_iter()
            .partition(|waiting| waiting.account == account);
        *unrevoked = others;
        mine
    };
    let mut hosts = BTreeSet::new();
    for waiting in waiting {
        hosts.insert(waiting.host.clone());
        if let Err(error) = session.revoke_grant(&waiting.grant).await {
            let name = core
                .state
                .peers
                .get(&waiting.host)
                .map_or_else(|| waiting.host.clone(), |peer| peer.name.clone());
            linked.cleanup(
                &waiting.host,
                account,
                &session.display_name(),
                Some(unrevoked(&name, &error)),
            );
            linked.unrevoked.lock().push(waiting);
        }
    }
    // A host whose sessions are all ended now shows none still to end.
    for host in hosts {
        let left = linked
            .unrevoked
            .lock()
            .iter()
            .any(|waiting| waiting.host == host && waiting.account == account);
        if !left {
            linked.cleanup(&host, account, &session.display_name(), None);
        }
    }
    emit(core);
}

/// Keeps `grant`, made for `host`, to end at the server at the next
/// attempt, and shows it until then.
fn keep_to_end(
    core: &Core,
    host: &str,
    account: &str,
    label: &str,
    grant: Grant,
    error: &anyhow::Error,
) {
    let linked = &core.state.linked_sign_ins;
    let name = core
        .state
        .peers
        .get(host)
        .map_or_else(|| host.to_owned(), |peer| peer.name.clone());
    linked.cleanup(host, account, label, Some(unrevoked(&name, error)));
    linked.unrevoked.lock().push(Unrevoked {
        host: host.to_owned(),
        account: account.to_owned(),
        grant,
    });
    emit(core);
}

/// A session handed to `host` earlier whose answer the link lost, as the
/// host now says (`Standing::handoff`): kept, or revoked at the server if
/// the host did not keep it. `false` while the host is still taking it,
/// when it stays to be asked about again.
async fn settle_unconfirmed(
    core: &Core,
    session: &crate::oauth::Session,
    host: &str,
    account: &str,
    standing: &Standing,
) -> bool {
    let linked = &core.state.linked_sign_ins;
    let key = (host.to_owned(), account.to_owned());
    let settled = {
        let mut unconfirmed = linked.unconfirmed.lock();
        let Some(waiting) = unconfirmed.get(&key) else {
            return true;
        };
        match settlement(&waiting.handoff, standing) {
            Settlement::Wait => return false,
            Settlement::Kept => {
                unconfirmed.remove(&key);
                return true;
            }
            Settlement::Revoke => unconfirmed.remove(&key),
        }
    };
    let Some(unconfirmed) = settled else {
        return true;
    };
    if let Err(error) = session.revoke_grant(&unconfirmed.grant).await {
        warn!(%host, %account, error = %format!("{error:#}"), "revoking a session a linked host did not keep");
        keep_to_end(
            core,
            host,
            account,
            &session.display_name(),
            unconfirmed.grant,
            &error,
        );
    }
    true
}

/// What to do with a hand-off whose answer the link lost.
#[derive(Debug, PartialEq, Eq)]
enum Settlement {
    /// The host kept it.
    Kept,
    /// The host is still taking it: ask again later.
    Wait,
    /// The host did not keep it: end it at the server.
    Revoke,
}

/// What `standing`, the host's answer about hand-off `handoff`, says to do
/// with it. A host that does not know the hand-off (it restarted since)
/// kept it only if its session is the one the hand-off made.
fn settlement(handoff: &str, standing: &Standing) -> Settlement {
    match standing.handoff.as_deref() {
        Some("processing") => Settlement::Wait,
        Some("kept") => Settlement::Kept,
        _ if standing.signed_in
            && standing
                .signed_in_by
                .as_ref()
                .is_some_and(|by| by.handoff == handoff) =>
        {
            Settlement::Kept
        }
        _ => Settlement::Revoke,
    }
}

/// An error from a call to a linked host, as Settings shows it.
fn plain(error: &anyhow::Error) -> String {
    let message = format!("{error:#}");
    message
        .strip_prefix(link::LINK_ERROR)
        .unwrap_or(&message)
        .to_owned()
}

/// Signs the linked host `host` out of `account`, at the server, on the
/// person's word in Settings here.
pub async fn release(core: &Core, host: &str, account: &str) -> Result<()> {
    let peer = core
        .state
        .peers
        .get(host)
        .with_context(|| format!("No linked host has the id {host}"))?;
    ensure_peer_runs(&peer)?;
    let label = core
        .state
        .sign_ins
        .get(account)
        .map(|session| session.display_name())
        .unwrap_or_else(|_| account.to_owned());
    let answer = peer
        .call(Request::LinkedSignIn {
            op: Box::new(Op::Release {
                account: account.to_owned(),
            }),
        })
        .await
        .map_err(|error| anyhow::anyhow!("{}", plain(&error)))?;
    // Signed out there; and, when its server could not be told, what the
    // host said of it.
    let note = answer["note"].as_str().map(str::to_owned);
    core.state.linked_sign_ins.record(
        host,
        account,
        &label,
        Some(Outcome::new(Kind::SignedOut, note)),
        None,
    );
    emit(core);
    Ok(())
}

fn ensure_peer_runs(peer: &Peer) -> Result<()> {
    match peer.capability(link::LINKED_SIGN_IN) {
        Some(true) => Ok(()),
        Some(false) => bail!(
            "{} runs a River Pilot from before linked sign-in; update it first",
            peer.name
        ),
        None => bail!("{} is offline", peer.name),
    }
}

/// Answers a linked host's `op`. `from` is the host's id, as its link says,
/// never what the op claims.
pub async fn answer(core: &Core, from: &str, op: Op) -> Result<Value> {
    answer_as(core, from, op, crate::instance::own_command()).await
}

/// `answer`, by a server that runs `daemon`, or by a desktop, whose window
/// shows the model before anything is sent. A daemon for Windows ships only
/// in the desktop's bundle, as the window's own (`docs/install.md`), so there
/// `own_command` rightly names none.
pub(crate) async fn answer_as(
    core: &Core,
    from: &str,
    op: Op,
    daemon: Option<&str>,
) -> Result<Value> {
    let name = core
        .state
        .peers
        .get(from)
        .map_or_else(|| from.to_owned(), |peer| peer.name.clone());
    match op {
        Op::Standing {
            account,
            issuer,
            client_id,
            explicit,
            epoch,
            handoff,
        } => {
            let mut standing = match core.state.sign_ins.get(&account) {
                Ok(session) => {
                    session.standing(from, epoch.as_deref(), &issuer, &client_id, explicit)?
                }
                // Not set up here: a session adds it, unless this build
                // leaves the sign-in out. Its epoch is the one a sign-in
                // added now starts at, so one set up, signed in and signed
                // out before the session arrives refuses it.
                Err(_) => match core.state.sign_ins.status(&account) {
                    Ok(status) if status.unavailable.is_some() => Standing {
                        reason: status.unavailable,
                        ..Standing::default()
                    },
                    _ => Standing {
                        wanted: true,
                        version: Some(0),
                        ..Standing::default()
                    },
                },
            };
            // A sign-in with a code goes on here, before the account is set
            // up: a session made now would only lose to it.
            if standing.wanted
                && let Some(what) = core.state.sign_ins.signing_in(&account)
            {
                standing.wanted = false;
                standing.reason = Some(format!("{what} is in progress here"));
            }
            if let Some(asked) = handoff {
                let received = core
                    .state
                    .linked_sign_ins
                    .received
                    .lock()
                    .get(&(from.to_owned(), account.clone()))
                    .filter(|(id, _)| *id == asked)
                    .map(|(_, received)| received.name());
                standing.handoff = Some(received.unwrap_or("unknown").to_owned());
            }
            if standing.signed_in {
                standing.kept = daemon.and_then(|it| crate::oauth::kept(core, &account, it));
            }
            Ok(serde_json::to_value(standing)?)
        }
        Op::Handoff(delivered) => {
            let Handoff {
                account,
                handoff,
                config,
                preset,
                explicit,
                since,
                epoch,
                grant,
                error,
            } = *delivered;
            // Where it stood when the linked host asked (`Standing::version`):
            // the session is kept only if nothing changed here since, so a
            // sign-out here after that wins over it. One that does not say
            // is never kept, whatever it claims: it is refused, and ended at
            // the server here when this daemon has the sign-in (the linked
            // host ends what it hears was refused too).
            let Some(since) = since else {
                let said = format!(
                    "Update River Pilot on {name}: it sent a session without saying where this computer stood"
                );
                if let Some(grant) = &grant
                    && let Ok(session) = core.state.sign_ins.get(&account)
                {
                    session.end_grant(grant).await;
                }
                core.state.linked_sign_ins.record(
                    from,
                    &account,
                    &account,
                    None,
                    Some(Outcome::new(Kind::Failed, Some(said.clone()))),
                );
                emit(core);
                bail!(said);
            };
            let label = if config.name.is_empty() {
                account.clone()
            } else {
                config.name.clone()
            };
            let Some(grant) = grant else {
                let error = error.unwrap_or_else(|| "it gave no reason".to_owned());
                core.state.linked_sign_ins.record(
                    from,
                    &account,
                    &label,
                    None,
                    Some(Outcome::new(Kind::Failed, Some(error))),
                );
                emit(core);
                return Ok(json!({}));
            };
            let received = (from.to_owned(), account.clone());
            core.state
                .linked_sign_ins
                .received
                .lock()
                .insert(received.clone(), (handoff.clone(), Received::Processing));
            let by = SignedInBy {
                host: from.to_owned(),
                name: name.clone(),
                handoff: handoff.clone(),
                epoch,
            };
            let result = keep(
                core,
                &account,
                config,
                preset.as_deref(),
                grant,
                by,
                explicit,
                since,
                daemon.is_some(),
            )
            .await;
            let outcome = match &result {
                Ok(()) => Outcome::new(Kind::SignedIn, None),
                Err(error) => Outcome::new(Kind::Failed, Some(format!("{error:#}"))),
            };
            {
                let mut received_now = core.state.linked_sign_ins.received.lock();
                if received_now
                    .get(&received)
                    .is_some_and(|(id, _)| *id == handoff)
                {
                    let state = if result.is_ok() {
                        Received::Kept
                    } else {
                        Received::Refused
                    };
                    received_now.insert(received, (handoff, state));
                }
            }
            core.state
                .linked_sign_ins
                .record(from, &account, &label, None, Some(outcome));
            emit(core);
            let kept = || daemon.and_then(|it| crate::oauth::kept(core, &account, it));
            result.map(|()| json!({"kept": kept()}))
        }
        Op::Release { account } => {
            let session = core.state.sign_ins.get(&account)?;
            let label = session.display_name();
            let before = core.state.config.lock().clone();
            let (epoch, note) = session.sign_out_noting().await?;
            core.state.linked_sign_ins.record(
                from,
                &account,
                &label,
                None,
                Some(Outcome::new(
                    Kind::SignedOut,
                    Some(format!("Signed out from {name}")),
                )),
            );
            emit(core);
            if daemon.is_some() {
                let (core, account) = (core.clone(), account.clone());
                let moving = core.runtime().clone().spawn(async move {
                    let moved = crate::oauth::move_off(&core, &account, &before, epoch).await;
                    if let Err(error) = moved {
                        warn!(%account, error = %format!("{error:#}"), "moving new threads off a signed-out account");
                    }
                });
                // It goes on by itself where a provider is slow to answer.
                let _ = tokio::time::timeout(crate::providers::HANGING_WAIT, moving).await;
            }
            Ok(json!({ "note": note }))
        }
    }
}

/// Keeps `grant` as this daemon's sign-in `account`, first adding the
/// sign-in when it has none by that name: `preset`'s, from this build's own
/// presets, with that preset's providers unless one already uses the
/// account, or else `config` alone. A sign-in this daemon has is never
/// changed: one set up for another server refuses the grant. New threads on
/// a `server` stay on the model they start on.
#[expect(clippy::too_many_arguments, reason = "one hand-off's whole content")]
async fn keep(
    core: &Core,
    account: &str,
    config: SignInConfig,
    preset: Option<&str>,
    grant: Grant,
    by: SignedInBy,
    explicit: bool,
    since: u64,
    server: bool,
) -> Result<()> {
    config.validate(account)?;
    anyhow::ensure!(
        grant.issuer == config.issuer && grant.client_id == config.client_id,
        "The session is for another server than the sign-in it came with"
    );
    let sign_ins = &core.state.sign_ins;
    let missing = sign_ins.get(account).is_err();
    // A vendor sign-in this build leaves out says so; any other is added.
    if missing
        && let Some(reason) = sign_ins
            .status(account)
            .ok()
            .and_then(|status| status.unavailable)
    {
        bail!(reason);
    }
    let preset = preset.and_then(crate::provider::preset);
    if server {
        let make = |current: &Config| {
            // Nothing for a session that is refused (`adopt_since`), as after
            // a change here since the linked host asked.
            if !current.sign_ins.contains_key(account) {
                let add = || addition_after(current, account, config.clone(), preset);
                return (since == 0).then(add).transpose();
            }
            let wanted = sign_ins.get(account).is_ok_and(|session| {
                let (host, epoch) = (&by.host, by.epoch.as_deref());
                let now = session.assess(host, epoch, &grant.issuer, &grant.client_id, explicit);
                now.wanted && session.epoch() == since
            });
            Ok(wanted.then(|| json!({})))
        };
        // Boxed: every linked call's future has room for this one.
        Box::pin(crate::oauth::keep_default(core, account, make)).await?;
    } else if missing {
        add(core, account, config, preset).await?;
    }
    let session = sign_ins.get(account)?;
    session.adopt_since(grant, by, explicit, since).await?;
    sign_ins.finish_kept(account);
    Ok(())
}

/// Adds the sign-in `account` to the settings (`addition`), unless they have
/// it; whether it did. The patch is made from the
/// settings as they are on disk when it is saved, under the lock every save
/// takes, so neither a Settings change nor another addition made meanwhile
/// is undone; and with the providers in use now (`Accounts::settle`), so
/// one that is there only by default is not dropped.
pub(crate) async fn add(
    core: &Core,
    account: &str,
    config: SignInConfig,
    preset: Option<&crate::provider::Preset>,
) -> Result<bool> {
    crate::config::patch_with(core, |current| {
        if current.sign_ins.contains_key(account) {
            return Ok(None);
        }
        let mut current = current.clone();
        core.state.catalog.accounts.settle(&mut current);
        addition(&current, account, config, preset).map(Some)
    })
    .await
}

/// The settings patch that adds the sign-in `account` to `current`:
/// `preset`'s, when it is the preset of that sign-in at the same server, with
/// its providers ahead of the others unless a provider already uses the
/// account (as first run sets a preset up), or else `config` alone.
pub(crate) fn addition(
    current: &crate::config::Config,
    account: &str,
    config: SignInConfig,
    preset: Option<&crate::provider::Preset>,
) -> Result<Value> {
    let preset = preset.filter(|preset| {
        preset.sign_in == account
            && preset.oauth.as_ref().is_some_and(|oauth| {
                oauth.issuer == config.issuer && oauth.client_id == config.client_id
            })
    });
    let sign_in = preset
        .and_then(|preset| preset.oauth.clone())
        .unwrap_or(config);
    let mut patch = json!({"signIns": {account: sign_in}});
    let credential = river_pilot_harness::Credential::Session(account.to_owned());
    if let Some(preset) = preset
        && !current
            .providers
            .iter()
            .any(|provider| provider.credential == credential)
    {
        let mut taken: Vec<String> = current
            .providers
            .iter()
            .map(|provider| provider.id.clone())
            .collect();
        let mut providers: Vec<crate::provider::Provider> = preset
            .providers
            .iter()
            .map(|template| {
                let mut provider = template.clone();
                provider.id = unique_id(&template.id, &taken);
                taken.push(provider.id.clone());
                provider
            })
            .collect();
        providers.extend(current.providers.iter().cloned());
        patch["providers"] = serde_json::to_value(&providers)?;
    }
    Ok(patch)
}

/// `addition` with the preset's providers after the others, so that no name
/// for a model, a nickname or the reviewer's, finds the account's first.
pub(crate) fn addition_after(
    current: &Config,
    account: &str,
    config: SignInConfig,
    preset: Option<&crate::provider::Preset>,
) -> Result<Value> {
    let mut patch = addition(current, account, config, preset)?;
    if let Some(Value::Array(providers)) = patch.get_mut("providers") {
        let added = providers.len() - current.providers.len();
        providers.rotate_left(added);
    }
    Ok(patch)
}

/// `base`, or `base-2`, `base-3`… the first not in `taken`, as Settings
/// names a preset's provider.
fn unique_id(base: &str, taken: &[String]) -> String {
    if !taken.iter().any(|id| id == base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken.contains(id))
        .expect("an unused id")
}

fn emit(core: &Core) {
    let _ = core.emit(EVENT, summary(core));
}

/// What Settings shows: by host id, each sign-in's entries both ways.
pub fn summary(core: &Core) -> Value {
    json!({"hosts": core.state.linked_sign_ins.summary()})
}

#[cfg(test)]
#[path = "linked_sign_in_tests.rs"]
mod tests;
