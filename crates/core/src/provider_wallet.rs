//! Pay-as-you-go wallet balances and credit top-up actions reported by
//! sign-in presets' services (`crate::provider::Wallet`).
//!
//! Kept strictly separate from `crate::provider_limits` so percentage-only
//! usage limit meters never carry dollar amounts.
//!
//! Each configured sign-in account whose preset declares `[wallet]` is read
//! with its OAuth session bound to its current sign-in epoch
//! (`crate::sharing::Bound`). Accounts that are signed out or talking to a
//! service without the route (`404`) produce no wallet snapshot; transient
//! upstream errors are marked in `transient` with the sign-in epoch so the UI
//! can hold its last reading for that same sign-in without flickering while
//! still clearing immediately on sign-out or sign-in change.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, StatusCode, Url};
use river_pilot_harness::{AuthScheme, Endpoint, SessionAuth};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::debug;

use crate::{
    app::Core,
    provider::{Preset, Provider},
    sharing::Bound,
};

/// Minimum allowed top-up amount in cents ($1.00; the service enforces its own
/// `min_topup_usd`, typically $10).
const MIN_TOPUP_CENTS: u64 = 100;
/// Upper sanity bound on a single top-up in cents ($1,000,000.00).
const MAX_TOPUP_CENTS: u64 = 100_000_000;

/// What `read_all` / `refresh_all` answers: every configured account whose
/// preset declares `[wallet]` (signed in or not), the wallet snapshots read
/// from signed-in accounts, and any signed-in account whose fetch failed
/// transiently mapped to its sign-in epoch.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProviderWallets {
    pub accounts: Vec<String>,
    pub wallets: Vec<ProviderWalletSnapshot>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub transient: BTreeMap<String, u64>,
}

/// Billing rail governing how a wallet is funded.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BillingRail {
    Stripe,
    AwsMarketplace,
    Postpaid,
    Unconfigured,
    #[default]
    #[serde(other)]
    Unknown,
}

fn deserialize_billing_rail<'de, D>(deserializer: D) -> std::result::Result<BillingRail, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<BillingRail>::deserialize(deserializer)?.unwrap_or_default())
}

/// Non-sensitive summary of a saved payment card (never PANs or fingerprints).
/// Every field is optional to match the provider's nullable card summary.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CardSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last4: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp_month: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp_year: Option<u16>,
}

/// One signed-in account's pay-as-you-go wallet snapshot.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderWalletSnapshot {
    pub account: String,
    pub name: String,
    pub sign_in: u64,
    pub wallet_id: String,
    pub wallet_label: String,
    pub is_team: bool,
    pub balance_micro_usd: i64,
    pub credit_limit_micro_usd: i64,
    pub held_micro_usd: i64,
    pub available_micro_usd: i64,
    pub low_balance: bool,
    pub can_top_up: bool,
    pub billing_rail: BillingRail,
    pub has_saved_card: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_summary: Option<CardSummary>,
    pub min_topup_usd: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billing_url: Option<String>,
}

/// Result of creating a browser Stripe Checkout top-up session.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutTopupView {
    pub checkout_url: String,
    pub session_id: String,
}

/// Status of a saved-card top-up payment.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SavedCardTopupStatus {
    Succeeded,
    RequiresAction,
    Processing,
    Failed,
    #[serde(other)]
    Unknown,
}

/// Result of initiating or polling a saved-card top-up charge.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SavedCardTopupView {
    pub payment_id: String,
    pub status: SavedCardTopupStatus,
    pub amount_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Deserialize)]
struct WalletAnswer {
    wallet_id: String,
    wallet_label: String,
    #[serde(default)]
    is_team: bool,
    balance_micro_usd: i64,
    #[serde(default)]
    credit_limit_micro_usd: i64,
    #[serde(default)]
    held_micro_usd: i64,
    available_micro_usd: i64,
    #[serde(default)]
    low_balance: bool,
    #[serde(default)]
    can_top_up: bool,
    #[serde(default, deserialize_with = "deserialize_billing_rail")]
    billing_rail: BillingRail,
    #[serde(default)]
    has_saved_card: bool,
    #[serde(default)]
    card_summary: Option<AnswerCardSummary>,
    min_topup_usd: u32,
    #[serde(default)]
    billing_url: Option<String>,
}

#[derive(Deserialize)]
struct AnswerCardSummary {
    #[serde(default)]
    brand: Option<String>,
    #[serde(default)]
    last4: Option<String>,
    #[serde(default)]
    exp_month: Option<i32>,
    #[serde(default)]
    exp_year: Option<i32>,
}

#[derive(Deserialize)]
struct CheckoutAnswer {
    checkout_url: String,
    session_id: String,
}

#[derive(Deserialize)]
struct SavedCardAnswer {
    payment_id: String,
    status: SavedCardTopupStatus,
    amount_usd: f64,
    #[serde(default)]
    redirect_url: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

struct Configured<'a> {
    account: &'a str,
    name: &'a str,
    url: &'a str,
    checkout_url: &'a str,
    saved_card_url: &'a str,
    provider: &'a Provider,
}

struct Source<'a> {
    account: &'a str,
    name: &'a str,
    url: &'a str,
    checkout_url: &'a str,
    saved_card_url: &'a str,
    provider: &'a Provider,
    session: Arc<Bound>,
    sign_in: u64,
}

enum Outcome {
    Wallet(ProviderWalletSnapshot),
    Empty,
    Transient { account: String, sign_in: u64 },
    Stale,
}

/// Validates that `raw` is a clean `https://` URL with a host, no embedded
/// credentials, and no control characters.
pub(crate) fn safe_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(parsed.to_string())
}

/// Reads wallet snapshots for every configured account whose preset declares
/// `[wallet]`, skipping background polls while an account is in shared
/// rate-limit backoff.
pub async fn read_all(core: &Core) -> ProviderWallets {
    read_all_in(core, crate::provider::presets(), true).await
}

/// Explicitly refreshes wallet snapshots for every configured account whose
/// preset declares `[wallet]` (bypasses shared inference rate-limit backoff so
/// post-top-up refreshes always read fresh balance).
pub async fn refresh_all(core: &Core) -> ProviderWallets {
    read_all_in(core, crate::provider::presets(), false).await
}

/// `read_all` / `refresh_all` with explicit `presets` for tests.
pub(crate) async fn read_all_in(
    core: &Core,
    presets: &[Preset],
    respect_backoff: bool,
) -> ProviderWallets {
    let providers = core.state.config.lock().providers.clone();
    let configured = configured(&providers, presets);
    let accounts: Vec<String> = configured
        .iter()
        .map(|entry| entry.account.to_owned())
        .collect();
    let sources = sources(core, configured);
    let results = futures_util::future::join_all(
        sources
            .iter()
            .map(|source| async { read_one(core, source, respect_backoff).await }),
    )
    .await;
    let mut wallets = Vec::new();
    let mut transient = BTreeMap::new();
    for outcome in results {
        match outcome {
            Outcome::Wallet(snapshot) => wallets.push(snapshot),
            Outcome::Transient { account, sign_in } => {
                transient.insert(account, sign_in);
            }
            Outcome::Empty | Outcome::Stale => {}
        }
    }
    ProviderWallets {
        accounts,
        wallets,
        transient,
    }
}

/// Reads one signed-in account's live wallet snapshot against `presets`.
pub(crate) async fn read_account_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
) -> Option<ProviderWalletSnapshot> {
    let providers = core.state.config.lock().providers.clone();
    let configured = configured(&providers, presets);
    let source = sources(core, configured)
        .into_iter()
        .find(|entry| entry.account == account)?;
    match read_one(core, &source, false).await {
        Outcome::Wallet(snapshot) => Some(snapshot),
        Outcome::Empty | Outcome::Transient { .. } | Outcome::Stale => None,
    }
}

/// Creates a Stripe Checkout top-up session for `account` and returns a
/// validated `https://` checkout URL.
pub async fn create_top_up_checkout(
    core: &Core,
    account: &str,
    amount_cents: u64,
) -> Result<CheckoutTopupView> {
    create_top_up_checkout_in(core, crate::provider::presets(), account, amount_cents).await
}

pub(crate) async fn create_top_up_checkout_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    amount_cents: u64,
) -> Result<CheckoutTopupView> {
    validate_amount_cents(amount_cents)?;
    let providers = core.state.config.lock().providers.clone();
    let sources = sources(core, configured(&providers, presets));
    let source = sources
        .iter()
        .find(|source| source.account == account)
        .with_context(|| format!("{account} is not signed in, or does not expose a wallet"))?;
    ensure!(
        !source.checkout_url.is_empty(),
        "{} does not support checkout top-ups",
        source.name
    );
    let body = json!({ "amount_cents": amount_cents });
    let (status, text) = request(source, Method::POST, source.checkout_url, Some(&body)).await?;
    ensure!(
        session_still_current(core, source.account, source.sign_in),
        "{} was signed out or switched while starting checkout; try again",
        source.name
    );
    if !status.is_success() {
        bail!(
            "{} could not start checkout: HTTP {status}: {}",
            source.name,
            river_pilot_harness::auth::refusal_text(&text)
        );
    }
    parse_checkout_answer(source.name, &text)
}

/// Charges `account`'s saved payment card for `amount_cents` with idempotency
/// key `request_id`.
pub async fn top_up_saved_card(
    core: &Core,
    account: &str,
    amount_cents: u64,
    request_id: &str,
) -> Result<SavedCardTopupView> {
    top_up_saved_card_in(
        core,
        crate::provider::presets(),
        account,
        amount_cents,
        request_id,
    )
    .await
}

pub(crate) async fn top_up_saved_card_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    amount_cents: u64,
    request_id: &str,
) -> Result<SavedCardTopupView> {
    validate_amount_cents(amount_cents)?;
    let request_id = validate_token_id(request_id, "requestId")?;
    let providers = core.state.config.lock().providers.clone();
    let sources = sources(core, configured(&providers, presets));
    let source = sources
        .iter()
        .find(|source| source.account == account)
        .with_context(|| format!("{account} is not signed in, or does not expose a wallet"))?;
    ensure!(
        !source.saved_card_url.is_empty(),
        "{} does not support saved-card top-ups",
        source.name
    );
    let body = json!({
        "amount_cents": amount_cents,
        "request_id": request_id,
    });
    let (status, text) = request(source, Method::POST, source.saved_card_url, Some(&body)).await?;
    ensure!(
        session_still_current(core, source.account, source.sign_in),
        "{} was signed out or switched while charging the saved card; check your balance before retrying",
        source.name
    );
    if !status.is_success() {
        bail!(
            "{} could not charge the saved card: HTTP {status}: {}",
            source.name,
            river_pilot_harness::auth::refusal_text(&text)
        );
    }
    parse_saved_card_answer(source.name, &text)
}

/// Polls the status of a saved-card top-up payment (`payment_id`).
pub async fn poll_saved_card_topup(
    core: &Core,
    account: &str,
    payment_id: &str,
) -> Result<SavedCardTopupView> {
    poll_saved_card_topup_in(core, crate::provider::presets(), account, payment_id).await
}

pub(crate) async fn poll_saved_card_topup_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    payment_id: &str,
) -> Result<SavedCardTopupView> {
    let payment_id = validate_token_id(payment_id, "paymentId")?;
    let providers = core.state.config.lock().providers.clone();
    let sources = sources(core, configured(&providers, presets));
    let source = sources
        .iter()
        .find(|source| source.account == account)
        .with_context(|| format!("{account} is not signed in, or does not expose a wallet"))?;
    ensure!(
        !source.saved_card_url.is_empty(),
        "{} does not support saved-card top-ups",
        source.name
    );
    let url = format!(
        "{}/{}",
        source.saved_card_url.trim_end_matches('/'),
        payment_id
    );
    let (status, text) = request(source, Method::GET, &url, None).await?;
    ensure!(
        session_still_current(core, source.account, source.sign_in),
        "{} was signed out or switched while checking top-up status",
        source.name
    );
    if !status.is_success() {
        bail!(
            "{} could not read top-up status: HTTP {status}: {}",
            source.name,
            river_pilot_harness::auth::refusal_text(&text)
        );
    }
    parse_saved_card_answer(source.name, &text)
}

fn validate_amount_cents(amount_cents: u64) -> Result<()> {
    ensure!(
        (MIN_TOPUP_CENTS..=MAX_TOPUP_CENTS).contains(&amount_cents),
        "Top-up amount must be between $1 and $1,000,000"
    );
    Ok(())
}

fn validate_token_id<'a>(raw: &'a str, name: &str) -> Result<&'a str> {
    let id = raw.trim();
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "{name} must be a non-empty identifier containing only letters, digits, `-`, or `_`"
    );
    Ok(id)
}

fn configured<'a>(providers: &'a [Provider], presets: &'a [Preset]) -> Vec<Configured<'a>> {
    let leads = crate::provider::group_leads(providers);
    let mut seen = BTreeSet::new();
    providers
        .iter()
        .filter_map(|provider| {
            let account = provider.account()?;
            let preset = presets.iter().find(|preset| preset.id == provider.preset)?;
            let wallet = preset.wallet.as_ref()?;
            seen.insert(account).then(|| Configured {
                account,
                name: leads
                    .get(provider.id.as_str())
                    .map_or(provider.display_name(), |lead| lead.display_name()),
                url: &wallet.url,
                checkout_url: &wallet.checkout_url,
                saved_card_url: &wallet.saved_card_url,
                provider,
            })
        })
        .collect()
}

fn sources<'a>(core: &Core, configured: Vec<Configured<'a>>) -> Vec<Source<'a>> {
    configured
        .into_iter()
        .filter_map(|entry| {
            let session = core.state.sign_ins.get(entry.account).ok()?;
            if !crate::providers::Account::ready(&session) {
                return None;
            }
            let sign_in = session.epoch();
            Some(Source {
                account: entry.account,
                name: entry.name,
                url: entry.url,
                checkout_url: entry.checkout_url,
                saved_card_url: entry.saved_card_url,
                provider: entry.provider,
                session: Arc::new(Bound::new(session, sign_in)),
                sign_in,
            })
        })
        .collect()
}

fn session_still_current(core: &Core, account: &str, expected_epoch: u64) -> bool {
    core.state.sign_ins.get(account).is_ok_and(|session| {
        session.epoch() == expected_epoch && crate::providers::Account::ready(&session)
    })
}

async fn request(
    source: &Source<'_>,
    method: Method,
    url: &str,
    body: Option<&serde_json::Value>,
) -> Result<(StatusCode, String)> {
    river_pilot_harness::auth::json_at(
        Endpoint {
            auth: AuthScheme::Bearer,
            ..source.provider.endpoint()
        },
        Some(source.session.clone() as Arc<dyn SessionAuth>),
        method,
        url,
        body,
    )
    .await
}

async fn read_one(core: &Core, source: &Source<'_>, respect_backoff: bool) -> Outcome {
    if respect_backoff {
        let scope_key = crate::providers::session_scope_key(source.account);
        if core.state.catalog.is_backoff_busy(&scope_key) {
            debug!(
                account = source.account,
                "skipping wallet poll while account is in shared rate-limit backoff"
            );
            return Outcome::Transient {
                account: source.account.to_owned(),
                sign_in: source.sign_in,
            };
        }
    }
    let response = request(source, Method::GET, source.url, None).await;
    if !session_still_current(core, source.account, source.sign_in) {
        return Outcome::Stale;
    }
    match response {
        Ok((status, text)) if status.is_success() => match parse_wallet_answer(source, &text) {
            Some(snapshot) => Outcome::Wallet(snapshot),
            None => {
                debug!(
                    account = source.account,
                    "wallet response failed validation"
                );
                Outcome::Transient {
                    account: source.account.to_owned(),
                    sign_in: source.sign_in,
                }
            }
        },
        Ok((StatusCode::NOT_FOUND, _)) => Outcome::Empty,
        Ok((status, _)) => {
            debug!(
                account = source.account,
                %status,
                "reading provider wallet returned non-success status"
            );
            Outcome::Transient {
                account: source.account.to_owned(),
                sign_in: source.sign_in,
            }
        }
        Err(error) => {
            debug!(
                account = source.account,
                error = %format!("{error:#}"),
                "reading provider wallet failed"
            );
            Outcome::Transient {
                account: source.account.to_owned(),
                sign_in: source.sign_in,
            }
        }
    }
}

fn parse_wallet_answer(source: &Source<'_>, text: &str) -> Option<ProviderWalletSnapshot> {
    let answer: WalletAnswer = serde_json::from_str(text).ok()?;
    let wallet_id = answer.wallet_id.trim();
    let wallet_label = answer.wallet_label.trim();
    if wallet_id.is_empty() || wallet_id.len() > 128 || wallet_id.chars().any(char::is_control) {
        return None;
    }
    if wallet_label.is_empty()
        || wallet_label.chars().count() > 128
        || wallet_label.chars().any(char::is_control)
    {
        return None;
    }
    if answer.min_topup_usd == 0 || answer.min_topup_usd > 100_000 {
        return None;
    }
    // Degrade only `card_summary` to `None` when a card field fails validation
    // (for example, a PAN in `last4`) rather than discarding the entire wallet.
    let card_summary = if answer.has_saved_card {
        answer.card_summary.and_then(validate_card_summary)
    } else {
        None
    };
    let billing_url = answer.billing_url.as_deref().and_then(safe_https_url);
    Some(ProviderWalletSnapshot {
        account: source.account.to_owned(),
        name: source.name.to_owned(),
        sign_in: source.sign_in,
        wallet_id: wallet_id.to_owned(),
        wallet_label: wallet_label.to_owned(),
        is_team: answer.is_team,
        balance_micro_usd: answer.balance_micro_usd,
        credit_limit_micro_usd: answer.credit_limit_micro_usd,
        held_micro_usd: answer.held_micro_usd,
        available_micro_usd: answer.available_micro_usd,
        low_balance: answer.low_balance,
        can_top_up: answer.can_top_up,
        billing_rail: answer.billing_rail,
        has_saved_card: answer.has_saved_card,
        card_summary,
        min_topup_usd: answer.min_topup_usd,
        billing_url,
    })
}

fn validate_card_summary(raw: AnswerCardSummary) -> Option<CardSummary> {
    let brand = match raw.brand {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed.len() > 32
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-' || b == b'_')
            {
                return None;
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let last4 = match raw.last4 {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.len() != 4 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let exp_month = match raw.exp_month {
        Some(month) => {
            if !(1..=12).contains(&month) {
                return None;
            }
            Some(month as u8)
        }
        None => None,
    };
    let exp_year = match raw.exp_year {
        Some(year) => {
            if !(2000..=2199).contains(&year) {
                return None;
            }
            Some(year as u16)
        }
        None => None,
    };
    if brand.is_none() && last4.is_none() && exp_month.is_none() && exp_year.is_none() {
        return None;
    }
    Some(CardSummary {
        brand,
        last4,
        exp_month,
        exp_year,
    })
}

fn parse_checkout_answer(name: &str, text: &str) -> Result<CheckoutTopupView> {
    let answer: CheckoutAnswer = serde_json::from_str(text)
        .with_context(|| format!("{name} returned an invalid checkout response"))?;
    let checkout_url = safe_https_url(&answer.checkout_url)
        .with_context(|| format!("{name} returned an unsafe or invalid checkout URL"))?;
    let session_id = answer.session_id.trim();
    ensure!(
        !session_id.is_empty()
            && session_id.len() <= 256
            && !session_id.chars().any(char::is_control),
        "{name} returned an invalid checkout session ID"
    );
    Ok(CheckoutTopupView {
        checkout_url,
        session_id: session_id.to_owned(),
    })
}

fn parse_saved_card_answer(name: &str, text: &str) -> Result<SavedCardTopupView> {
    let answer: SavedCardAnswer = serde_json::from_str(text)
        .with_context(|| format!("{name} returned an invalid saved-card top-up response"))?;
    let payment_id = validate_token_id(&answer.payment_id, "payment_id")
        .with_context(|| format!("{name} returned an invalid payment ID"))?;
    ensure!(
        answer.amount_usd.is_finite() && answer.amount_usd >= 0.0,
        "{name} returned an invalid top-up amount"
    );
    let redirect_url = match answer.redirect_url.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(
            safe_https_url(raw)
                .with_context(|| format!("{name} returned an unsafe or invalid redirect URL"))?,
        ),
        _ => None,
    };
    let message = answer
        .message
        .as_deref()
        .map(str::trim)
        .filter(|msg| !msg.is_empty())
        .map(|msg| {
            let clean: String = msg
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .take(512)
                .collect();
            clean
        })
        .filter(|msg| !msg.is_empty());
    Ok(SavedCardTopupView {
        payment_id: payment_id.to_owned(),
        status: answer.status,
        amount_usd: answer.amount_usd,
        redirect_url,
        message,
    })
}
