//! Account plans, subscriptions, credit balances, and self-serve checkout/portal
//! actions reported by sign-in presets' services (`crate::provider::Billing`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    app::Core,
    provider::{Billing, Preset},
    provider_wallet::{
        BoundAccount, bound_accounts, safe_https_url, session_still_current, validate_amount_cents,
    },
};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProviderBilling {
    pub accounts: Vec<String>,
    pub billing: Vec<ProviderBillingSnapshot>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub transient: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    default,
    rename_all(serialize = "camelCase", deserialize = "snake_case")
)]
pub struct BillingPlanView {
    pub plan_id: String,
    pub display_name: String,
    pub price_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_amount_cents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billing_interval: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub products: Vec<String>,
    pub included_credits_micro_usd: i64,
    pub allow_payg_overage: bool,
    pub checkout_enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    default,
    rename_all(serialize = "camelCase", deserialize = "snake_case")
)]
pub struct BillingSubscriptionView {
    pub id: String,
    pub plan_id: String,
    pub rail: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_period_end_ms: Option<i64>,
    pub cancel_at_period_end: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    default,
    rename_all(serialize = "camelCase", deserialize = "snake_case")
)]
pub struct BillingCreditSummary {
    pub balance_micro_usd: i64,
    pub overage_paused: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBillingSnapshot {
    pub account: String,
    pub name: String,
    pub sign_in: u64,
    pub checkout_enabled: bool,
    pub payg_eligible: bool,
    pub min_topup_usd: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<BillingPlanView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<BillingSubscriptionView>,
    pub credits: BillingCreditSummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub available_plans: Vec<BillingPlanView>,
    pub can_checkout_subscription: bool,
    pub can_checkout_topup: bool,
    pub can_open_portal: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BillingRedirectView {
    pub url: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AccountAnswer {
    checkout_enabled: Option<bool>,
    stripe_enabled: Option<bool>,
    payg_eligible: bool,
    min_topup_usd: Option<u32>,
    subscription: Option<BillingSubscriptionView>,
    plan: Option<BillingPlanView>,
    effective_plans: BTreeMap<String, Option<BillingPlanView>>,
    wallet: BillingCreditSummary,
}

enum Outcome {
    Snapshot(Box<ProviderBillingSnapshot>),
    Empty,
    Transient(String, u64),
    Stale,
}

fn wallet_owns_topup(preset: &Preset) -> bool {
    preset
        .wallet
        .as_ref()
        .is_some_and(|w| !w.checkout_url.is_empty() || !w.saved_card_url.is_empty())
}

pub async fn read_all(core: &Core) -> ProviderBilling {
    read_all_in(core, crate::provider::presets()).await
}

pub(crate) async fn read_all_in(core: &Core, presets: &[Preset]) -> ProviderBilling {
    let providers = core.state.config.lock().providers.clone();
    let (accounts, sources) = bound_accounts(core, &providers, presets, |p| p.billing.as_ref());
    let results = futures_util::future::join_all(sources.iter().map(|s| read_one(core, s))).await;
    let (mut billing, mut transient) = (Vec::new(), BTreeMap::new());
    for outcome in results {
        match outcome {
            Outcome::Snapshot(snapshot) => billing.push(*snapshot),
            Outcome::Transient(account, sign_in) => {
                transient.insert(account, sign_in);
            }
            Outcome::Empty | Outcome::Stale => {}
        }
    }
    ProviderBilling {
        accounts,
        billing,
        transient,
    }
}

pub async fn checkout_subscription(
    core: &Core,
    account: &str,
    sign_in: u64,
    plan_id: &str,
) -> Result<BillingRedirectView> {
    checkout_subscription_in(core, crate::provider::presets(), account, sign_in, plan_id).await
}

pub(crate) async fn checkout_subscription_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    sign_in: u64,
    plan_id: &str,
) -> Result<BillingRedirectView> {
    let plan_id = validate_plan_id(plan_id)?;
    post_redirect(
        core,
        presets,
        account,
        sign_in,
        |b, _| Ok(b.checkout_subscription_url.clone()),
        json!({ "plan_id": plan_id }),
        "starting plan checkout",
    )
    .await
}

pub async fn checkout_topup(
    core: &Core,
    account: &str,
    sign_in: u64,
    amount_cents: u64,
) -> Result<BillingRedirectView> {
    checkout_topup_in(
        core,
        crate::provider::presets(),
        account,
        sign_in,
        amount_cents,
    )
    .await
}

pub(crate) async fn checkout_topup_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    sign_in: u64,
    amount_cents: u64,
) -> Result<BillingRedirectView> {
    validate_amount_cents(amount_cents)?;
    post_redirect(
        core,
        presets,
        account,
        sign_in,
        |b, preset| {
            ensure!(
                !wallet_owns_topup(preset),
                "Credit top-up for account {account} is handled by its wallet"
            );
            Ok(b.checkout_topup_url.clone())
        },
        json!({ "amount_cents": amount_cents }),
        "starting credit checkout",
    )
    .await
}

pub async fn create_portal(
    core: &Core,
    account: &str,
    sign_in: u64,
) -> Result<BillingRedirectView> {
    create_portal_in(core, crate::provider::presets(), account, sign_in).await
}

pub(crate) async fn create_portal_in(
    core: &Core,
    presets: &[Preset],
    account: &str,
    sign_in: u64,
) -> Result<BillingRedirectView> {
    post_redirect(
        core,
        presets,
        account,
        sign_in,
        |b, _| Ok(b.portal_url.clone()),
        json!({}),
        "opening billing portal",
    )
    .await
}

fn validate_plan_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty()
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "Invalid plan identifier"
    );
    Ok(trimmed)
}

async fn post_redirect(
    core: &Core,
    presets: &[Preset],
    account: &str,
    expected_sign_in: u64,
    pick_url: impl FnOnce(&Billing, &Preset) -> Result<String>,
    body: Value,
    action: &str,
) -> Result<BillingRedirectView> {
    let providers = core.state.config.lock().providers.clone();
    let (accounts, bound) = bound_accounts(core, &providers, presets, |p| p.billing.as_ref());
    ensure!(
        accounts.iter().any(|item| item == account),
        "Account {account} does not support billing"
    );
    let target = bound
        .into_iter()
        .find(|item| item.account == account)
        .with_context(|| format!("Account {account} is not signed in"))?;
    ensure!(
        expected_sign_in > 0 && target.sign_in == expected_sign_in,
        "Sign-in changed since billing was loaded; please refresh and try again"
    );
    let url = pick_url(target.config, target.preset)?;
    ensure!(
        !url.is_empty(),
        "{action} is not configured for account {account}"
    );
    let (status, text) = target
        .request(Method::POST, &url, Some(&body))
        .await
        .context("requesting billing service")?;
    ensure!(
        session_still_current(core, target.account, target.sign_in),
        "Sign-in changed while contacting billing service; please try again"
    );
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")?
                    .as_str()
                    .and_then(sanitize_text)
            })
            .unwrap_or_else(|| format!("Unable to complete {action} (HTTP {})", status.as_u16()));
        bail!("{msg}");
    }
    let parsed: Value =
        serde_json::from_str(&text).with_context(|| format!("{action} returned invalid JSON"))?;
    let safe_url = safe_https_url(parsed.get("url").and_then(Value::as_str).unwrap_or(""))
        .with_context(|| format!("{action} returned an unsafe redirect URL"))?;
    Ok(BillingRedirectView { url: safe_url })
}

fn sanitize_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_owned())
}

fn sanitize_plan(raw: BillingPlanView) -> Option<BillingPlanView> {
    Some(BillingPlanView {
        plan_id: sanitize_text(&raw.plan_id)?,
        display_name: sanitize_text(&raw.display_name)?,
        price_kind: if raw.price_kind.trim().is_empty() {
            "free".to_owned()
        } else {
            sanitize_text(&raw.price_kind)?
        },
        unit_amount_cents: raw.unit_amount_cents.filter(|&c| c >= 0),
        billing_interval: raw.billing_interval.as_deref().and_then(sanitize_text),
        products: raw
            .products
            .iter()
            .filter_map(|p| sanitize_text(p))
            .collect(),
        included_credits_micro_usd: raw.included_credits_micro_usd.max(0),
        allow_payg_overage: raw.allow_payg_overage,
        checkout_enabled: raw.checkout_enabled,
    })
}

fn sanitize_subscription(raw: BillingSubscriptionView) -> Option<BillingSubscriptionView> {
    Some(BillingSubscriptionView {
        id: sanitize_text(&raw.id)?,
        plan_id: sanitize_text(&raw.plan_id)?,
        rail: sanitize_text(&raw.rail).unwrap_or_default(),
        status: sanitize_text(&raw.status)?,
        current_period_end_ms: raw.current_period_end_ms.filter(|&ms| ms > 0),
        cancel_at_period_end: raw.cancel_at_period_end,
    })
}

async fn read_one(core: &Core, source: &BoundAccount<'_, Billing>) -> Outcome {
    let transient = || Outcome::Transient(source.account.to_owned(), source.sign_in);
    let scope_key = crate::providers::session_scope_key(source.account);
    if core.state.catalog.is_backoff_busy(&scope_key) {
        debug!(account = source.account, "skipping billing poll in backoff");
        return transient();
    }
    let resp = source
        .request(Method::GET, &source.config.account_url, None)
        .await;
    if !session_still_current(core, source.account, source.sign_in) {
        return Outcome::Stale;
    }
    let mut answer: AccountAnswer = match resp {
        Ok((StatusCode::NOT_FOUND, _)) => return Outcome::Empty,
        Ok((status, text)) if status.is_success() => match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(error) => {
                debug!(account = source.account, %error, "billing account parse failed");
                return transient();
            }
        },
        Ok((status, _)) => {
            debug!(account = source.account, %status, "billing account non-success");
            return transient();
        }
        Err(error) => {
            debug!(account = source.account, error = %format!("{error:#}"), "billing account failed");
            return transient();
        }
    };

    let checkout_enabled = answer
        .checkout_enabled
        .or(answer.stripe_enabled)
        .unwrap_or(false);
    let product = source.config.product.trim();
    // Use `effective_plans[product]` when present (preserving an explicit `null`);
    // fall back to top-level `plan` only when absent (older server).
    let plan = if !product.is_empty() {
        answer
            .effective_plans
            .remove(product)
            .unwrap_or(answer.plan)
    } else {
        answer.plan
    }
    .and_then(sanitize_plan);
    let subscription = answer.subscription.and_then(sanitize_subscription);

    let mut available_plans = Vec::new();
    if checkout_enabled && !source.config.plans_url.is_empty() {
        let plans_resp = source
            .request(Method::GET, &source.config.plans_url, None)
            .await;
        if !session_still_current(core, source.account, source.sign_in) {
            return Outcome::Stale;
        }
        if let Ok((status, text)) = plans_resp
            && status.is_success()
            && let Ok(parsed) = serde_json::from_str::<Value>(&text)
            && let Some(raw_plans) = parsed
                .get("plans")
                .and_then(|v| serde_json::from_value::<Vec<BillingPlanView>>(v.clone()).ok())
        {
            let mut seen = BTreeSet::new();
            for plan in raw_plans.into_iter().filter_map(sanitize_plan) {
                if !product.is_empty()
                    && !plan.products.is_empty()
                    && !plan.products.iter().any(|p| p == product)
                {
                    continue;
                }
                if seen.insert(plan.plan_id.clone()) {
                    available_plans.push(plan);
                }
            }
        }
    }

    if plan.is_none() && !checkout_enabled && answer.wallet.balance_micro_usd <= 0 {
        return Outcome::Empty;
    }

    Outcome::Snapshot(Box::new(ProviderBillingSnapshot {
        account: source.account.to_owned(),
        name: source.name.to_owned(),
        sign_in: source.sign_in,
        checkout_enabled,
        payg_eligible: answer.payg_eligible,
        min_topup_usd: answer.min_topup_usd.unwrap_or(10).max(1),
        plan,
        subscription,
        credits: BillingCreditSummary {
            balance_micro_usd: answer.wallet.balance_micro_usd.max(0),
            overage_paused: answer.wallet.overage_paused,
        },
        available_plans,
        can_checkout_subscription: !source.config.checkout_subscription_url.is_empty(),
        can_checkout_topup: !wallet_owns_topup(source.preset)
            && !source.config.checkout_topup_url.is_empty(),
        can_open_portal: !source.config.portal_url.is_empty(),
    }))
}
