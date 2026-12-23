//! Data sharing a provider offers: what a sign-in preset's service would
//! like a signed-in account to share with it, in the service's own words,
//! and the account's answer, which the service keeps
//! (`crate::provider::Sharing`). It is off unless the service says the user
//! turned it on, and nothing here words what is shared: Settings → Privacy
//! and the window's cards show the service's title, disclosure and policy.
//!
//! Every state the service answers carries its `revision`, which each
//! answer the service records raises, and the account's sign-in here
//! (`sign_in`), which each sign-in raises: a state lower in both, in that
//! order, is older whatever order it arrived in. An answer names the state
//! it answers, as the service gave it (its `epoch` and `account`), so the
//! service refuses one given to a state, or a person, it no longer holds. The host (`Held`) and the window each
//! keep the newest state of every configured account, shown or not, until
//! its provider is removed, and pass on nothing older. An account not signed
//! in, or a service that does not answer, answers with an error or with
//! anything but a state, shows nothing, quietly; one that no longer offers
//! sharing while it is on still lets the user turn it off.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use reqwest::{Method, StatusCode};
use river_pilot_harness::{
    AuthScheme, Endpoint, SessionAuth, SessionCredentials, tools::BoxFuture,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    app::Core,
    provider::{Preset, Provider},
};

/// What `offers` answers: every configured account whose preset offers
/// data sharing, signed in or not, and the newest state of each one read.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Sharing {
    pub accounts: Vec<String>,
    pub offers: Vec<Offer>,
    /// The signed-in accounts whose service gave no answer just now, rather
    /// than one that offers nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreachable: Vec<String>,
}

/// One signed-in account's data sharing, as the service answered it. The
/// window shows it while it is offered, or on.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    /// The sign-in account it is for.
    pub account: String,
    /// What Settings calls the account's providers (`provider::group_leads`).
    pub name: String,
    /// The account's sign-in epoch here when it was read
    /// (`crate::oauth::Session::epoch`): a state of an earlier sign-in,
    /// perhaps another person's, is older than any of a later one.
    pub sign_in: u64,
    /// The service's name for this state, which an answer sends back so the
    /// service can refuse one given to a state it no longer holds; opaque,
    /// and absent from a service that keeps none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    /// The service's opaque id of the account the session belongs to, sent
    /// back with an answer so it never lands on another person's account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The account's email, as the service shows it, for the user to see
    /// whose sharing it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Whether the service offers it now, in the words below. While it does
    /// not, the window offers only to turn off sharing that is on.
    pub offered: bool,
    /// Older services offered sharing only when they required it.
    pub required: bool,
    pub enabled: bool,
    /// The version of the words shown, a number or a string, sent back with
    /// an answer so the service knows which words the user answered.
    pub version: Value,
    /// The service's count of the account's recorded answers: a state with
    /// a lower one is older, whatever order it arrived in. 0 when the
    /// account never answered, or the service keeps no count.
    pub revision: u64,
    pub title: String,
    pub disclosure: String,
    /// The service's policy, an https URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_url: Option<String>,
    /// Whether the user has answered, so the window asks once: the service
    /// recorded an answer, or one was given here.
    pub asked: bool,
    /// The offer the service promotes with the sharing, as it words it
    /// now, which the model menu shows and asks for before choosing one of
    /// its models; none while the service promotes nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promotion: Option<Promotion>,
}

/// An offer a service promotes with its data sharing, worded and limited by
/// the service, so it can change or stop without a new release of River Pilot.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Promotion {
    pub title: String,
    pub label: String,
    /// What it gives, with its limits.
    pub text: String,
    /// The model ids, as the service serves them, it is for.
    pub models: Vec<String>,
}

/// What the service answers. Anything this does not read as an offer, or as
/// sharing that is on, offers nothing.
#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    offered: bool,
    required: Option<bool>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    version: Value,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    epoch: Option<String>,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    disclosure: String,
    #[serde(default)]
    policy_url: Option<String>,
    #[serde(default)]
    offer: Option<Promotion>,
}

/// The newest state seen of each account's data sharing, by account, kept
/// whether shown or not, so no older answer replaces it, until the account's
/// provider is removed.
#[derive(Default)]
pub struct Held(Mutex<HashMap<String, Offer>>);

impl Held {
    /// `incoming`, unless the state held is newer: that one then.
    fn newest(&self, incoming: Offer) -> Offer {
        let mut held = self.0.lock();
        match held.get(&incoming.account) {
            Some(current) if newer(current, &incoming) => current.clone(),
            _ => {
                held.insert(incoming.account.clone(), incoming.clone());
                incoming
            }
        }
    }

    /// Forgets the accounts no configured provider uses.
    fn keep(&self, accounts: &[String]) {
        self.0
            .lock()
            .retain(|account, _| accounts.contains(account));
    }

    /// Whether `account`'s last read data-sharing state for `sign_in` has
    /// sharing enabled; `None` if sharing has not been read for `account` at
    /// that exact sign-in epoch yet.
    pub(crate) fn is_enabled(&self, account: &str, sign_in: u64) -> Option<bool> {
        self.0
            .lock()
            .get(account)
            .filter(|offer| offer.sign_in == sign_in)
            .map(|offer| offer.enabled)
    }

    /// Seeds a sharing offer in unit tests without running an HTTP round-trip.
    #[cfg(test)]
    pub(crate) fn set_for_test(&self, offer: Offer) {
        self.0.lock().insert(offer.account.clone(), offer);
    }

    /// The accounts whose state is held.
    #[cfg(test)]
    pub(crate) fn accounts(&self) -> BTreeSet<String> {
        self.0.lock().keys().cloned().collect()
    }

    /// `account`'s state as held.
    #[cfg(test)]
    pub(crate) fn get(&self, account: &str) -> Option<Offer> {
        self.0.lock().get(account).cloned()
    }
}

/// Whether `held` is newer than `incoming`: of a later sign-in here, or of
/// the same one with a higher revision.
fn newer(held: &Offer, incoming: &Offer) -> bool {
    (held.sign_in, held.revision) > (incoming.sign_in, incoming.revision)
}

/// A configured account whose preset offers data sharing: where its service
/// keeps it, and the provider whose session asks.
struct Configured<'a> {
    preset: &'a Preset,
    account: &'a str,
    name: &'a str,
    url: &'a str,
    provider: &'a Provider,
}

/// A configured account that is signed in, with its session bound to its
/// sign-in epoch now.
struct Source<'a> {
    account: &'a str,
    name: &'a str,
    url: &'a str,
    provider: &'a Provider,
    session: Arc<Bound>,
    sign_in: u64,
}

/// An account's session for one sign-in: it hands out credentials, a
/// refresh after a rejected token included, only while the account's sign-in
/// epoch is the one it was made for, so nothing asked for one person goes
/// with another's token.
pub(crate) struct Bound {
    advice: Option<crate::provider_billing::VersionAdvice>,
    session: crate::oauth::Session,
    epoch: u64,
}

impl Bound {
    pub(crate) fn new(session: crate::oauth::Session, epoch: u64) -> Self {
        Self {
            session,
            epoch,
            advice: None,
        }
    }

    pub(crate) fn with_advice(mut self, core: &Core, preset: &Preset) -> Self {
        self.advice = crate::provider_billing::VersionAdvice::for_preset(core, preset);
        self
    }

    fn current(&self) -> Result<()> {
        ensure!(
            self.session.epoch() == self.epoch,
            "{} was signed in again; answer again",
            crate::providers::Account::label(&self.session)
        );
        Ok(())
    }
}

impl SessionAuth for Bound {
    fn observe_response(&self, url: &reqwest::Url, headers: &reqwest::header::HeaderMap) {
        if let Some(advice) = &self.advice {
            advice.observe(url, headers);
        }
    }

    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SessionCredentials>> {
        Box::pin(async move {
            self.current()?;
            let credentials = self.session.credentials(rejected).await?;
            self.current()?;
            Ok(credentials)
        })
    }

    fn rejected(&self, status: StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        self.session.rejected(status, headers)
    }
}

/// The sign-in account whose data sharing `provider`'s preset offers, among
/// the presets compiled into River Pilot: the account a refusal for not sharing
/// opens (`crate::providers`).
pub fn offered_by(provider: &Provider) -> Option<&str> {
    crate::provider::preset(&provider.preset)?
        .sharing
        .as_ref()?;
    provider.account()
}

/// Welcome reads sharing before testing inference. A check started before
/// sign-in must not race ahead of that read or reuse another account's choice.
pub(crate) fn can_probe(core: &Core, provider: &Provider) -> bool {
    let Some(account) = offered_by(provider) else {
        return true;
    };
    let epoch = epoch_of(core, account);
    core.state
        .sharing
        .0
        .lock()
        .get(account)
        .is_some_and(|offer| offer.sign_in == epoch && (!offer.required || offer.enabled))
}

/// The data sharing of every configured account whose preset offers it.
pub async fn offers(core: &Core) -> Sharing {
    offers_in(core, crate::provider::presets()).await
}

/// `offers`, with `presets` for the presets River Pilot has.
pub(crate) async fn offers_in(core: &Core, presets: &[Preset]) -> Sharing {
    let providers = core.state.config.lock().providers.clone();
    let configured = configured(&providers, presets);
    let accounts: Vec<String> = configured
        .iter()
        .map(|configured| configured.account.to_owned())
        .collect();
    core.state.sharing.keep(&accounts);
    let sources = sources(core, configured);
    let read = futures_util::future::join_all(
        sources
            .iter()
            .map(|source| async { read(core, source).await }),
    )
    .await;
    let asked = asked_accounts(&core.state.root);
    let mut offers = Vec::new();
    let mut unreachable = Vec::new();
    for (source, read) in sources.iter().zip(read) {
        match read {
            Ok(Some(offer)) => offers.push(answered(core.state.sharing.newest(offer), &asked)),
            Ok(None) => {}
            Err(Unanswered) => unreachable.push(source.account.to_owned()),
        }
    }
    Sharing {
        accounts,
        offers,
        unreachable,
    }
}

/// What the user was shown and answers: the account's sign-in here, and
/// the state's version, epoch and subject as the service gave them.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub sign_in: u64,
    pub version: Value,
    pub epoch: Option<String>,
    pub subject: Option<String>,
}

/// Turns `account`'s data sharing on or off, as an answer to what the user
/// was `shown`. An answer to an earlier sign-in here, perhaps another
/// person's, is refused before anything is sent; the service refuses one to
/// words, a state or an account it no longer holds. A refusal shows the
/// state the service holds now, read from the refusal or again, and
/// `changed` says to show it before the user answers again; nothing is sent
/// again on its own. Answers `{"offer", "changed"}`: the state as the
/// service holds it now, or a newer one held here, which may no longer be
/// shown; null when a change it took could not be read back. Any other
/// failure, or a sign-in again meanwhile, is an error.
pub async fn set(core: &Core, account: &str, enabled: bool, shown: Shown) -> Result<Value> {
    set_in(core, crate::provider::presets(), account, enabled, shown).await
}

/// `set`, with `presets` for the presets River Pilot has.
pub(crate) async fn set_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    enabled: bool,
    shown: Shown,
) -> Result<Value> {
    if !valid_version(&shown.version) {
        bail!("A data-sharing answer names the version of the words it answers");
    }
    let providers = core.state.config.lock().providers.clone();
    let sources = sources(core, configured(&providers, presets));
    let source = sources
        .iter()
        .find(|source| source.account == account)
        .with_context(|| format!("{account} is not signed in, or offers no data sharing"))?;
    ensure!(
        source.sign_in == shown.sign_in,
        "{account} was signed in again since this was shown; answer again"
    );
    let mut body = json!({"enabled": enabled, "version": shown.version});
    if let Some(epoch) = &shown.epoch {
        body["epoch"] = json!(epoch);
    }
    if let Some(subject) = &shown.subject {
        body["account"] = json!(subject);
    }
    let (status, text) = request(source, Method::PUT, Some(&body)).await?;
    if epoch_of(core, account) != source.sign_in {
        bail!("{account} was signed in again while this answer was sent; answer again");
    }
    let newest = |offer: Offer| {
        answered(
            core.state.sharing.newest(offer),
            &asked_accounts(&core.state.root),
        )
    };
    if status.is_success() {
        // The service holds the answer: a note that cannot be written here
        // only means the window may ask again, which the status bar says.
        if let Err(error) = mark_asked(&core.state.root, account, source.sign_in) {
            crate::errors::report(
                core,
                None,
                &format!("Could not note the data-sharing answer here: {error:#}"),
            );
        }
        // The service's answer when it is the state, else the state read
        // again.
        let offer = match offer(source, &text) {
            Some(offer) => Some(offer),
            None => read(core, source).await.ok().flatten(),
        };
        return Ok(json!({"offer": offer.map(newest), "changed": false}));
    }
    // A refusal of what was shown: the service holds another state now,
    // which the refusal may carry beside its error.
    if status.is_client_error() && status != StatusCode::UNAUTHORIZED {
        let current = match offer(source, &text) {
            Some(offer) => Some(offer),
            None => read(core, source).await.ok().flatten(),
        };
        if let Some(offer) = current.map(newest)
            && (offer.version != shown.version
                || offer.epoch != shown.epoch
                || offer.subject != shown.subject)
        {
            return Ok(json!({"offer": offer, "changed": true}));
        }
    }
    bail!(
        "{} did not take the change: HTTP {status}: {}",
        source.name,
        river_pilot_harness::auth::refusal_text(&text)
    )
}

/// The configured accounts whose preset offers data sharing, each once, by
/// the first of its providers in the configured order.
fn configured<'a>(providers: &'a [Provider], presets: &'a [Preset]) -> Vec<Configured<'a>> {
    let leads = crate::provider::group_leads(providers);
    let mut seen = BTreeSet::new();
    providers
        .iter()
        .filter_map(|provider| {
            let account = provider.account()?;
            let preset = presets.iter().find(|preset| preset.id == provider.preset)?;
            let sharing = preset.sharing.as_ref()?;
            seen.insert(account).then(|| Configured {
                account,
                name: leads
                    .get(provider.id.as_str())
                    .map_or(provider.display_name(), |lead| lead.display_name()),
                url: &sharing.url,
                provider,
                preset,
            })
        })
        .collect()
}

/// The `configured` accounts that are signed in, each session bound to its
/// sign-in now.
fn sources<'a>(core: &Core, configured: Vec<Configured<'a>>) -> Vec<Source<'a>> {
    configured
        .into_iter()
        .filter_map(|configured| {
            let session = core.state.sign_ins.get(configured.account).ok()?;
            if !crate::providers::Account::ready(&session) {
                return None;
            }
            let sign_in = session.epoch();
            Some(Source {
                account: configured.account,
                name: configured.name,
                url: configured.url,
                provider: configured.provider,
                session: Arc::new(
                    Bound::new(session, sign_in).with_advice(core, configured.preset),
                ),
                sign_in,
            })
        })
        .collect()
}

/// `account`'s sign-in epoch here (`crate::oauth::Session::epoch`), which
/// every sign-in and sign-out raises; 0 for an account with no OAuth
/// sign-in.
fn epoch_of(core: &Core, account: &str) -> u64 {
    core.state
        .sign_ins
        .get(account)
        .map_or(0, |session| session.epoch())
}

/// A request to `source`'s data sharing, with its session as a Bearer token
/// whatever scheme its provider's inference uses.
async fn request(
    source: &Source<'_>,
    method: Method,
    body: Option<&Value>,
) -> Result<(StatusCode, String)> {
    river_pilot_harness::auth::json_at(
        Endpoint {
            auth: AuthScheme::Bearer,
            ..source.provider.endpoint()
        },
        Some(source.session.clone() as Arc<dyn SessionAuth>),
        method,
        source.url,
        body,
    )
    .await
}

/// The service could not be reached, or failed to answer.
struct Unanswered;

/// `source`'s data sharing as its service holds it now; none when it offers
/// none, or the account was signed in again meanwhile.
async fn read(core: &Core, source: &Source<'_>) -> Result<Option<Offer>, Unanswered> {
    match request(source, Method::GET, None).await {
        Ok(_) if epoch_of(core, source.account) != source.sign_in => Ok(None),
        Ok((status, text)) if status.is_success() => Ok(offer(source, &text)),
        Ok((status, _)) => {
            debug!(account = source.account, %status, "the service offers no data sharing");
            if status.is_server_error() {
                Err(Unanswered)
            } else {
                Ok(None)
            }
        }
        Err(error) => {
            debug!(account = source.account, error = %format!("{error:#}"), "reading data sharing failed");
            Err(Unanswered)
        }
    }
}

/// The data sharing in a service's answer `text`, if it is a state with a
/// version to answer: offered when the service offers it with a title to
/// show.
fn offer(source: &Source<'_>, text: &str) -> Option<Offer> {
    let answer: Answer = serde_json::from_str(text).ok()?;
    if !valid_version(&answer.version) {
        return None;
    }
    let title = answer.title.trim();
    Some(Offer {
        account: source.account.to_owned(),
        name: source.name.to_owned(),
        sign_in: source.sign_in,
        epoch: answer.epoch,
        subject: answer.account,
        email: answer.email,
        offered: answer.offered && !title.is_empty(),
        required: answer.required.unwrap_or(answer.offered),
        enabled: answer.enabled,
        version: answer.version,
        revision: answer.revision,
        title: title.to_owned(),
        disclosure: answer.disclosure.trim().to_owned(),
        policy_url: answer.policy_url.filter(|url| https(url)),
        asked: false,
        promotion: answer
            .offer
            .filter(|promotion| !promotion.title.trim().is_empty() && !promotion.models.is_empty()),
    })
}

/// `offer`, saying whether the user answered: the service recorded an
/// answer, or one was given here to this sign-in (`asked`).
fn answered(mut offer: Offer, asked: &BTreeMap<String, u64>) -> Offer {
    offer.asked = offer.revision > 0 || asked.get(&offer.account) == Some(&offer.sign_in);
    offer
}

/// A version the service can be told back: a number or a non-empty string.
fn valid_version(version: &Value) -> bool {
    version.is_number() || version.as_str().is_some_and(|text| !text.trim().is_empty())
}

pub(crate) fn https(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| url.scheme() == "https")
}

/// Where the sign-ins the user answered for here are noted, in the data
/// directory.
fn asked_path(root: &Path) -> std::path::PathBuf {
    root.join("provider-sharing.json")
}

/// What `provider-sharing.json` holds: each account's sign-in epoch the user
/// answered for, so another sign-in to the account is asked afresh.
#[derive(Default, Deserialize, Serialize)]
struct Asked {
    #[serde(default)]
    asked: BTreeMap<String, u64>,
}

/// Keeps two answers from overwriting each other's notes.
static ASKED: Mutex<()> = Mutex::new(());

/// The sign-ins the user answered for here; none when the file is missing
/// or cannot be read, so a damaged file asks again rather than never.
fn asked_accounts(root: &Path) -> BTreeMap<String, u64> {
    let path = asked_path(root);
    match crate::private_file::read(&path, "provider sharing") {
        Ok(Some(bytes)) => serde_json::from_slice::<Asked>(&bytes)
            .map(|asked| asked.asked)
            .unwrap_or_default(),
        Ok(None) => BTreeMap::new(),
        Err(error) => {
            debug!(error = %format!("{error:#}"), "reading provider-sharing.json");
            BTreeMap::new()
        }
    }
}

fn mark_asked(root: &Path, account: &str, epoch: u64) -> Result<()> {
    let _held = ASKED.lock();
    let mut asked = Asked {
        asked: asked_accounts(root),
    };
    if asked.asked.insert(account.to_owned(), epoch) == Some(epoch) {
        return Ok(());
    }
    crate::private_file::write(
        &asked_path(root),
        &serde_json::to_vec(&asked)?,
        "provider sharing",
    )
}
