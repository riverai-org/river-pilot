//! The invite a sign-in preset's service gives a signed-in account
//! (`crate::provider::Referral`): a link to share, what both people get when
//! a friend joins, how many joined, and the bonus the account holds now.
//! Usage is only ever a percentage here, never tokens or an amount of money.
//!
//! Each configured sign-in account whose preset declares `[referral]` is
//! read with its OAuth session bound to its current sign-in epoch
//! (`crate::sharing::Bound`). The service decides whether there is an invite
//! at all: an account that is signed out, a service that says it is off
//! (`enabled: false`), one without the route (`404`), and an answer that does
//! not read as an invite all show nothing. A service that could not be
//! reached is named in `transient` with the sign-in epoch, so a window keeps
//! the invite it already showed that sign-in rather than flicker.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, SecondsFormat};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    app::Core,
    provider::{Preset, Referral},
    provider_wallet::{BoundAccount, bound_accounts, session_still_current},
};

/// The longest invite link and code read.
const MAX_URL_CHARS: usize = 512;
const MAX_CODE_CHARS: usize = 64;
/// More friends, percent or days than any invite gives; an answer past these
/// is not read as one.
const MAX_CAP: u32 = 1_000;
const MAX_PERCENT: u32 = 10_000;
const MAX_DAYS: u32 = 3_650;

/// Why a service refuses a friend's code, as it names them.
const REFUSALS: [&str; 4] = [
    "invalid_code",
    "not_eligible",
    "already_referred",
    "self_referral",
];

/// What `read_all` answers: every configured account whose preset gives an
/// invite (signed in or not), the invites read, and any signed-in account
/// whose service could not be reached, by its sign-in epoch.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProviderReferrals {
    pub accounts: Vec<String>,
    pub referrals: Vec<Invite>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub transient: BTreeMap<String, u64>,
}

/// One signed-in account's invite, as its service answered it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub account: String,
    /// What Settings calls the account's providers.
    pub name: String,
    pub sign_in: u64,
    /// The link to share, an https URL.
    pub url: String,
    pub code: String,
    /// Friends whose invite counted, and those who signed up but have not
    /// used the app enough yet.
    pub joined: u32,
    pub pending: u32,
    /// How many friends' bonuses stack.
    pub cap: u32,
    pub reward: Reward,
    /// Whether this account gets the reward too when an invite counts.
    pub inviter_rewarded: bool,
    /// The bonus the account holds now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus: Option<Bonus>,
    /// Whether the account may still enter a friend's code.
    pub can_claim: bool,
}

/// What one invite that counts gives: more usage, for some days.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Reward {
    pub percent: u32,
    pub days: u32,
}

/// Extra usage an account holds, and when the first of it ends.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Bonus {
    pub percent: u32,
    pub expires_at: String,
}

/// What the service answers. Every field but `enabled` may be missing from
/// an answer that says the invite is off.
#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    url: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    joined: u32,
    #[serde(default)]
    pending: u32,
    #[serde(default)]
    cap: u32,
    reward: Option<Reward>,
    #[serde(default)]
    inviter_rewarded: bool,
    /// Read leniently: a bonus that does not read leaves the invite standing.
    #[serde(default)]
    bonus: Value,
    #[serde(default)]
    can_claim: bool,
}

#[derive(Deserialize)]
struct AnswerBonus {
    percent: u32,
    expires_at: String,
}

enum Outcome {
    Invite(Invite),
    /// The service gives this account no invite now.
    None,
    /// The service could not be reached while the sign-in stood.
    Transient,
    /// The account was signed in again while the request was in flight.
    Stale,
}

/// Reads the invite of every configured account whose preset declares
/// `[referral]`.
pub async fn read_all(core: &Core) -> ProviderReferrals {
    read_all_in(core, crate::provider::presets()).await
}

/// `read_all`, with `presets` for the presets compiled into River Pilot.
pub(crate) async fn read_all_in(core: &Core, presets: &[Preset]) -> ProviderReferrals {
    let providers = core.state.config.lock().providers.clone();
    let (accounts, sources) = bound_accounts(core, &providers, presets, |p| p.referral.as_ref());
    let read = futures_util::future::join_all(
        sources
            .iter()
            .map(|source| async { read_one(core, source).await }),
    )
    .await;
    let mut referrals = Vec::new();
    let mut transient = BTreeMap::new();
    for (source, outcome) in sources.iter().zip(read) {
        match outcome {
            Outcome::Invite(invite) => referrals.push(invite),
            Outcome::Transient => {
                transient.insert(source.account.to_owned(), source.sign_in);
            }
            Outcome::None | Outcome::Stale => {}
        }
    }
    ProviderReferrals {
        accounts,
        referrals,
        transient,
    }
}

async fn read_one(core: &Core, source: &BoundAccount<'_, Referral>) -> Outcome {
    let scope_key = crate::providers::session_scope_key(source.account);
    if core.state.catalog.is_backoff_busy(&scope_key) {
        debug!(
            account = source.account,
            "skipping the invite while the account is in shared rate-limit backoff"
        );
        return Outcome::Transient;
    }
    let response = source.request(Method::GET, &source.config.url, None).await;
    if !session_still_current(core, source.account, source.sign_in) {
        return Outcome::Stale;
    }
    match response {
        Ok((status, text)) if status.is_success() => {
            parse(source, &text).map_or(Outcome::None, Outcome::Invite)
        }
        // A service without the route, or one that gives this account none.
        Ok((StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::GONE, _)) => Outcome::None,
        Ok((status, _)) => {
            debug!(account = source.account, %status, "reading the invite was refused");
            Outcome::Transient
        }
        Err(error) => {
            debug!(
                account = source.account,
                error = %format!("{error:#}"),
                "reading the invite failed"
            );
            Outcome::Transient
        }
    }
}

/// Enters a friend's `code` for `account`, as an answer to the invite shown
/// for `sign_in`. Answers `{"referral"}`, the account's invite as the
/// service holds it now (null when it no longer gives one), or `{"error"}`,
/// the service's reason for refusing the code, one of `REFUSALS`. Any other
/// failure, or a sign-in again meanwhile, is an error.
pub async fn claim(core: &Core, account: &str, sign_in: u64, code: &str) -> Result<Value> {
    claim_in(core, crate::provider::presets(), account, sign_in, code).await
}

/// `claim`, with `presets` for the presets River Pilot has.
pub(crate) async fn claim_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    sign_in: u64,
    code: &str,
) -> Result<Value> {
    let code = code.trim();
    if !valid_code(code) {
        return Ok(json!({"error": "invalid_code"}));
    }
    let providers = core.state.config.lock().providers.clone();
    let (_, sources) = bound_accounts(core, &providers, presets, |p| p.referral.as_ref());
    let source = sources
        .iter()
        .find(|source| source.account == account)
        .with_context(|| format!("{account} is not signed in, or gives no invite"))?;
    ensure!(
        source.sign_in == sign_in,
        "{account} was signed in again since this was shown; enter the code again"
    );
    let url = format!("{}/claim", source.config.url.trim_end_matches('/'));
    let (status, text) = source
        .request(Method::POST, &url, Some(&json!({"code": code})))
        .await?;
    ensure!(
        session_still_current(core, account, sign_in),
        "{account} was signed in again while the code was sent; enter it again"
    );
    if status.is_success() {
        return Ok(json!({"referral": parse(source, &text)}));
    }
    if status.is_client_error()
        && let Some(refusal) = refusal(&text)
    {
        return Ok(json!({"error": refusal}));
    }
    bail!("{} did not take the code: HTTP {status}", source.name)
}

/// The service's reason for refusing a code, when it is one this reads.
fn refusal(text: &str) -> Option<&'static str> {
    let answer: Value = serde_json::from_str(text).ok()?;
    let code = answer["error"]["code"].as_str()?;
    REFUSALS.into_iter().find(|known| *known == code)
}

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_CODE_CHARS
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The invite `text` answers, or none when it says the invite is off or does
/// not read as one.
fn parse(source: &BoundAccount<'_, Referral>, text: &str) -> Option<Invite> {
    let answer: Answer = serde_json::from_str(text).ok()?;
    if !answer.enabled {
        return None;
    }
    let invite = invite(source, answer);
    if invite.is_none() {
        debug!(account = source.account, "the invite did not read as one");
    }
    invite
}

fn invite(source: &BoundAccount<'_, Referral>, answer: Answer) -> Option<Invite> {
    let url = answer.url.trim();
    let parsed = reqwest::Url::parse(url).ok()?;
    let code = answer.code.trim();
    let reward = answer.reward?;
    if parsed.scheme() != "https"
        || url.chars().count() > MAX_URL_CHARS
        || url.chars().any(char::is_whitespace)
        || !valid_code(code)
        || !(1..=MAX_CAP).contains(&answer.cap)
        || !(1..=MAX_PERCENT).contains(&reward.percent)
        || !(1..=MAX_DAYS).contains(&reward.days)
    {
        return None;
    }
    Some(Invite {
        account: source.account.to_owned(),
        name: source.name.to_owned(),
        sign_in: source.sign_in,
        url: url.to_owned(),
        code: code.to_owned(),
        joined: answer.joined,
        pending: answer.pending,
        cap: answer.cap,
        reward,
        inviter_rewarded: answer.inviter_rewarded,
        bonus: bonus(answer.bonus),
        can_claim: answer.can_claim,
    })
}

/// A bonus that still runs; none for one that ended or does not read.
fn bonus(raw: Value) -> Option<Bonus> {
    let raw: AnswerBonus = serde_json::from_value(raw).ok()?;
    let expires = DateTime::parse_from_rfc3339(raw.expires_at.trim())
        .ok()?
        .to_utc();
    if !(1..=MAX_PERCENT).contains(&raw.percent) || expires <= chrono::Utc::now() {
        return None;
    }
    Some(Bonus {
        percent: raw.percent,
        expires_at: expires.to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}
