//! Web search a sign-in preset's service runs for its signed-in account
//! (`crate::provider::Search`), so a thread on that service's models can
//! search without a search key of the user's own.
//!
//! A saved key always wins: while this host has one, nothing is asked of the
//! service (`offered`, `search`). Otherwise `web_search` is offered to a
//! thread whose model is on the account's own provider, which receives the
//! thread's queries anyway, once the service said the search is on. A service
//! without the route (404), one that turned it off, and an account it refuses
//! offer nothing. The service counts and limits the account's searches, so
//! the limits on the user's own key (`config::WebSearch`) do not apply.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use reqwest::{Method, StatusCode};
use river_pilot_harness::responses::SignedIn;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::debug;

use crate::app::Core;
use crate::provider::{Preset, Search};
use crate::provider_wallet::{BoundAccount, bound_accounts, session_still_current};

/// How often the service is asked whether its search is on.
const RECHECK: Duration = Duration::from_secs(10 * 60);
/// How long one question or search may take. The service itself gives its
/// search provider 30 seconds.
const TIMEOUT: Duration = Duration::from_secs(45);
/// How long Settings waits for the services before it shows what they said
/// last.
const SETTINGS_WAIT: Duration = Duration::from_secs(3);
/// Refusals that say no more searches today, on which a key of the user's own
/// would still work.
const USED_UP: [&str; 2] = ["search_limit_reached", "search_capacity_reached"];

const NOT_OFFERED: &str = "Web search is not available on the model this turn runs on, so do not call web_search again in this turn. The user can add their own Serper key: Settings → Agent → Serper.";

/// What the services last said.
#[derive(Default)]
pub struct Known {
    accounts: Mutex<BTreeMap<String, Answer>>,
    /// Each account's sign-in as last heard of, and whether it was ready
    /// (`Known::sign_in_changed`).
    sign_ins: Mutex<BTreeMap<String, (u64, bool)>>,
    /// Numbers every question, so the answer to an earlier one never replaces
    /// the answer to a later one.
    questions: AtomicU64,
    ask: tokio::sync::Notify,
    /// The question [`run`] last had every service answer.
    answered: tokio::sync::watch::Sender<u64>,
    /// The presets [`search_in_turn`] uses instead of the built-in ones.
    #[cfg(test)]
    pub(crate) presets: Mutex<Option<Vec<Preset>>>,
}

/// What a service said of one account's search.
struct Answer {
    question: u64,
    sign_in: u64,
    /// `None` while the service offers none.
    status: Option<Status>,
}

impl Known {
    /// Has every service asked again now, as when an account signed in or
    /// answered data sharing.
    pub fn ask_now(&self) {
        self.ask.notify_one();
    }

    /// Asks again once `account` is ready with another sign-in, not when its
    /// token was only renewed, which asking may itself do.
    pub fn sign_in_changed(&self, account: &str, sign_in: u64, ready: bool) {
        let now = (sign_in, ready);
        let before = self.sign_ins.lock().insert(account.to_owned(), now);
        if ready && before != Some(now) {
            self.ask_now();
        }
    }

    fn question(&self) -> u64 {
        self.questions.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// The search a signed-in account has today, as its service reports it and
/// Settings shows it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Status {
    available: bool,
    #[serde(default)]
    used_today: u64,
    /// `None` for no limit.
    #[serde(default)]
    daily_limit: Option<u64>,
}

/// Asks at launch, on [`Known::ask_now`], and every [`RECHECK`].
pub fn start(core: &Core) {
    let presets = crate::provider::presets().to_vec();
    core.runtime().spawn(run(core.clone(), presets));
}

pub(crate) async fn run(core: Core, presets: Vec<Preset>) {
    let known = &core.state.account_search;
    loop {
        let question = known.question();
        refresh(&core, &presets).await;
        known.answered.send_replace(question);
        tokio::select! {
            () = tokio::time::sleep(RECHECK) => {}
            () = known.ask.notified() => {}
        }
    }
}

/// Asks each signed-in account's service, unless this host has a key of its
/// own. A service that does not answer keeps what it said last.
pub(crate) async fn refresh(core: &Core, presets: &[Preset]) {
    if core.state.web_search.configured() {
        return;
    }
    let providers = core.state.config.lock().providers.clone();
    let (accounts, sources) = bound_accounts(core, &providers, presets, |p| p.search.as_ref());
    core.state
        .account_search
        .accounts
        .lock()
        .retain(|account, _| accounts.contains(account));
    futures_util::future::join_all(sources.iter().map(|source| async move {
        let question = core.state.account_search.question();
        let status = match ask(source, Method::GET, None).await {
            Ok((status, text)) if status.is_success() => serde_json::from_str::<Status>(&text)
                .ok()
                .filter(|status| status.available),
            Ok((status, _))
                if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS =>
            {
                debug!(account = source.account, %status, "the account's web search did not answer");
                return;
            }
            // Refused, or a service without the route.
            Ok(_) => None,
            Err(error) => {
                debug!(account = source.account, error = %format!("{error:#}"), "asking for the account's web search failed");
                return;
            }
        };
        remember(core, source, question, status);
    }))
    .await;
}

/// Has [`run`] ask every service, and waits [`SETTINGS_WAIT`] for the answers,
/// which Settings then shows. A slower one is kept when it comes.
pub(crate) async fn refresh_for_settings(core: &Core, presets: &[Preset]) {
    let providers = core.state.config.lock().providers.clone();
    let (_, sources) = bound_accounts(core, &providers, presets, |p| p.search.as_ref());
    if core.state.web_search.configured() || sources.is_empty() {
        return;
    }
    let known = &core.state.account_search;
    let mut answered = known.answered.subscribe();
    let question = known.question();
    known.ask_now();
    let later = answered.wait_for(|answered| *answered > question);
    if tokio::time::timeout(SETTINGS_WAIT, later).await.is_err() {
        debug!("a service's web search answers slowly");
    }
}

/// Keeps what the service said to `question`, unless it has answered a later
/// one, or the account signed out or in again since: a late answer says
/// nothing of the new sign-in.
fn remember(core: &Core, source: &BoundAccount<'_, Search>, question: u64, status: Option<Status>) {
    if !session_still_current(core, source.account, source.sign_in) {
        return;
    }
    let mut known = core.state.account_search.accounts.lock();
    if known
        .get(source.account)
        .is_some_and(|answer| answer.question > question)
    {
        return;
    }
    let sign_in = source.sign_in;
    let answer = Answer {
        question,
        sign_in,
        status,
    };
    known.insert(source.account.to_owned(), answer);
}

async fn ask(
    source: &BoundAccount<'_, Search>,
    method: Method,
    body: Option<&Value>,
) -> Result<(StatusCode, String)> {
    tokio::time::timeout(TIMEOUT, source.request(method, &source.config.url, body))
        .await
        .with_context(|| format!("{} did not answer within {TIMEOUT:?}", source.name))?
}

tokio::task_local! {
    /// Whose model asked for the `web_search` call this task runs
    /// (`RiverPilotHost::call_on_account`), or none.
    pub(crate) static ANSWERED_BY: Option<SignedIn>;
}

/// The account that the provider of `model` signs in with.
fn account(core: &Core, model: &str) -> Option<String> {
    let config = core.state.config.lock();
    let provider = match crate::provider::split(&config.providers, model) {
        Some((provider, _)) => provider,
        // A bare id may be any provider's, so all must share the account.
        None => {
            let first = config.providers.first()?;
            let shared =
                |provider: &crate::provider::Provider| provider.account() == first.account();
            config.providers.iter().all(shared).then_some(first)?
        }
    };
    provider.account().map(str::to_owned)
}

/// Whether `account` may search now: the service offers it, to the sign-in
/// that is still current, and this host has no key of its own.
fn may_search(core: &Core, account: &str) -> bool {
    if core.state.web_search.configured() {
        return false;
    }
    let sign_in = {
        let known = core.state.account_search.accounts.lock();
        match known.get(account) {
            Some(answer) if answer.status.is_some() => answer.sign_in,
            _ => return false,
        }
    };
    session_still_current(core, account, sign_in)
}

/// Whether a thread on `model` is offered `web_search` through its account.
pub(crate) fn offered(core: &Core, model: &str) -> bool {
    account(core, model).is_some_and(|account| may_search(core, &account))
}

/// Each account's search for Settings: whose it is, who else gets a query,
/// and today's count.
pub(crate) fn statuses(core: &Core, presets: &[Preset]) -> Vec<Value> {
    let providers = core.state.config.lock().providers.clone();
    let (_, sources) = bound_accounts(core, &providers, presets, |p| p.search.as_ref());
    let known = core.state.account_search.accounts.lock();
    sources
        .iter()
        .filter_map(|source| {
            let answer = known.get(source.account)?;
            let status = answer.status.as_ref()?;
            (answer.sign_in == source.sign_in).then(|| {
                json!({
                    "name": source.name,
                    "disclosure": source.config.disclosure,
                    "usedToday": status.used_today,
                    "dailyLimit": status.daily_limit,
                })
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct Refusal {
    error: RefusalBody,
}

#[derive(Deserialize)]
struct RefusalBody {
    code: String,
    message: String,
}

/// [`search`] for a tool call of a turn, with the account whose model asked
/// for it. A model picked meanwhile, or wallet credits the turn moved to
/// since, change nothing about it, and it never runs for a later sign-in.
pub(crate) async fn search_in_turn(
    core: &Core,
    query: &crate::web_search::Query,
    sent: impl FnOnce(),
) -> Result<Value> {
    let account = ANSWERED_BY.try_with(Clone::clone).ok().flatten();
    let account = account.context(NOT_OFFERED)?;
    let presets = crate::provider::presets();
    #[cfg(test)]
    let stand_in = core.state.account_search.presets.lock().clone();
    #[cfg(test)]
    let presets = stand_in.as_deref().unwrap_or(presets);
    search(core, presets, &account, query, sent).await
}

/// Runs one `web_search` call with the account of `by` and returns the results in the
/// tool's own shape. `sent` runs just before the query leaves.
pub(crate) async fn search(
    core: &Core,
    presets: &[Preset],
    by: &SignedIn,
    query: &crate::web_search::Query,
    sent: impl FnOnce(),
) -> Result<Value> {
    ensure!(may_search(core, &by.account), NOT_OFFERED);
    let providers = core.state.config.lock().providers.clone();
    let (_, sources) = bound_accounts(core, &providers, presets, |p| p.search.as_ref());
    let source = sources
        .iter()
        .find(|source| source.account == by.account && source.sign_in == by.sign_in)
        .context(NOT_OFFERED)?;
    let body = json!({"query": query.text, "num": query.num, "type": query.kind});
    let question = core.state.account_search.question();
    sent();
    let (status, text) = ask(source, Method::POST, Some(&body))
        .await
        .with_context(|| format!("Could not search with your {} account", source.name))?;
    if !status.is_success() {
        let refusal = serde_json::from_str::<Refusal>(&text).ok().map(|r| r.error);
        if status == StatusCode::NOT_FOUND
            || refusal
                .as_ref()
                .is_some_and(|refusal| refusal.code == "search_off")
        {
            // Not offered again until the service says so.
            remember(core, source, question, None);
        }
        match refusal {
            Some(refusal) if USED_UP.contains(&refusal.code.as_str()) => bail!(
                "{} The user can keep searching with their own Serper key: Settings → Agent → Serper.",
                refusal.message
            ),
            Some(refusal) => bail!("{}", refusal.message),
            None => bail!(
                "{} web search returned HTTP {}.",
                source.name,
                status.as_u16()
            ),
        }
    }
    let mut answer: Map<String, Value> = serde_json::from_str(&text)
        .ok()
        .with_context(|| format!("{}'s web search answer is not JSON", source.name))?;
    ensure!(
        answer.get("results").is_some_and(Value::is_array),
        "{}'s web search answer lists no results",
        source.name
    );
    if let Ok(status) = serde_json::from_value::<Status>(json!({
        "available": true,
        "used_today": answer.get("used_today"),
        "daily_limit": answer.get("daily_limit"),
    })) {
        remember(core, source, question, Some(status));
    }
    let mut result = Map::new();
    result.insert("notice".to_owned(), json!(crate::web_search::NOTICE));
    for field in ["results", "answerBox", "knowledgeGraph"] {
        if let Some(value) = answer.remove(field) {
            result.insert(field.to_owned(), value);
        }
    }
    result.insert("query".to_owned(), json!(query.text));
    result.insert("type".to_owned(), json!(query.kind));
    Ok(Value::Object(result))
}
