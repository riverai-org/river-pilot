//! Current usage limits reported by sign-in presets' services
//! (`crate::provider::Limits`): rolling windows, reset timestamps and, for
//! ChatGPT, optional plan credits. These are never dollar amounts.
//!
//! Each configured sign-in account whose preset declares `[limits]` is read
//! with its OAuth session bound to its current sign-in epoch
//! (`crate::sharing::Bound`). Accounts that are signed out, unmetered (service
//! answers an empty `windows` list), or talking to a service without the route
//! (`404`) produce no meter; transient upstream errors are marked in
//! `transient` with the sign-in epoch so the window can hold its last reading
//! for that same sign-in without flickering while still clearing immediately
//! on sign-out or sign-in change.

pub(crate) mod agent;
pub(crate) mod phone;

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::{
    app::Core,
    provider::{Limits, Preset},
    provider_wallet::{BoundAccount, bound_accounts, session_still_current},
};

/// Maximum number of usage limit windows accepted per pool or top-level answer.
const MAX_WINDOWS: usize = 8;
/// Maximum number of named usage pools retained per answer (aligned with the
/// service's per-plan named-pool cap of 32).
const MAX_POOLS: usize = 32;
/// Maximum length (in Unicode scalar values) of a named pool label (aligned
/// with the service's 80-char rule label limit).
const MAX_POOL_LABEL_CHARS: usize = 80;
/// Maximum length (in Unicode scalar values) of a model ID listed on a pool.
const MAX_MODEL_ID_CHARS: usize = 256;

/// What `read_all` answers: every configured account whose preset reports
/// usage limits (signed in or not), the non-empty limit snapshots read from
/// signed-in accounts, and any signed-in account whose fetch failed
/// transiently mapped to its sign-in epoch.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProviderLimits {
    pub accounts: Vec<String>,
    pub limits: Vec<ProviderLimitSnapshot>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub transient: BTreeMap<String, u64>,
}

/// One signed-in account's current usage limits.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLimitSnapshot {
    pub account: String,
    pub name: String,
    pub sign_in: u64,
    pub windows: Vec<UsageLimitWindow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<UsageLimitPool>,
    /// When the service explicitly reports that top-level `windows` mirrors one
    /// of `pools`, names that pool's `pool_key` so clients avoid duplicating it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_pool_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<PlanCredits>,
}

/// Plan credits are separate from the percentage windows and wallet funds.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlanCredits {
    pub has_credits: bool,
    pub unlimited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[derive(Deserialize)]
pub(crate) struct ChatgptUsage {
    rate_limit: Option<ChatgptLimits>,
    credits: Option<ChatgptCredits>,
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[derive(Deserialize, Default)]
struct ChatgptLimits {
    primary_window: Option<ChatgptWindow>,
    secondary_window: Option<ChatgptWindow>,
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[derive(Deserialize)]
struct ChatgptWindow {
    used_percent: Option<f64>,
    limit_window_seconds: Option<u32>,
    reset_at: Option<i64>,
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[derive(Deserialize)]
struct ChatgptCredits {
    has_credits: bool,
    unlimited: bool,
    balance: Option<String>,
}

#[cfg(river_pilot_chatgpt_sign_in)]
impl ProviderLimitSnapshot {
    /// OpenAI Codex's default rate-limit header family. Read only this allowlist;
    /// a response can report credits without windows or vice versa.
    pub(crate) fn chatgpt(headers: &reqwest::header::HeaderMap, sign_in: u64) -> Option<Self> {
        let get = |key: &str| headers.get(key)?.to_str().ok().map(str::trim);
        let flag = |key| match get(key)?.to_ascii_lowercase().as_str() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        };
        let credits = flag("x-codex-credits-has-credits")
            .zip(flag("x-codex-credits-unlimited"))
            .map(|(has_credits, unlimited)| ChatgptCredits {
                has_credits,
                unlimited,
                balance: get("x-codex-credits-balance").map(str::to_owned),
            });
        let window = |id: &str| {
            let field = |key| get(&format!("x-codex-{id}-{key}"));
            Some(ChatgptWindow {
                used_percent: Some(field("used-percent")?.parse().ok()?),
                limit_window_seconds: field("window-minutes")
                    .and_then(|s| s.parse::<u32>().ok())
                    .and_then(|m| m.checked_mul(60)),
                reset_at: field("reset-at").and_then(|s| s.parse().ok()),
            })
        };
        Self::from_chatgpt_usage(
            ChatgptUsage {
                rate_limit: Some(ChatgptLimits {
                    primary_window: window("primary"),
                    secondary_window: window("secondary"),
                }),
                credits,
            },
            sign_in,
        )
    }

    /// Baselines and live response headers have the same units and expiry rules.
    pub(crate) fn from_chatgpt_usage(usage: ChatgptUsage, sign_in: u64) -> Option<Self> {
        let credits = usage.credits.map(|c| PlanCredits {
            has_credits: c.has_credits,
            unlimited: c.unlimited,
            balance: c.balance.filter(|s| {
                let (whole, fraction) = s.split_once('.').unwrap_or((s, "0"));
                s.len() <= 40
                    && !whole.is_empty()
                    && !fraction.is_empty()
                    && whole
                        .bytes()
                        .chain(fraction.bytes())
                        .all(|b| b.is_ascii_digit())
            }),
        });
        let now = chrono::Utc::now();
        let mut windows = Vec::new();
        let limits = usage.rate_limit.unwrap_or_default();
        for (id, fallback, window) in [
            ("primary", "Primary", limits.primary_window),
            ("secondary", "Secondary", limits.secondary_window),
        ] {
            let Some(window) = window else { continue };
            let Some(used) = window.used_percent.filter(|v| (0.0..=100.0).contains(v)) else {
                continue;
            };
            let minutes = window
                .limit_window_seconds
                .map(|s| s / 60)
                .filter(|m| *m > 0);
            let reset = window.reset_at.and_then(|s| DateTime::from_timestamp(s, 0));
            if reset.is_some_and(|at| at <= now)
                || (used == 0.0 && minutes.is_none() && reset.is_none())
            {
                continue;
            }
            let label = match minutes {
                Some(m) if m % 1440 == 0 => format!("{}d", m / 1440),
                Some(m) if m % 60 == 0 => format!("{}h", m / 60),
                Some(m) => format!("{m}m"),
                None => fallback.to_owned(),
            };
            // A fractional reading must not trigger a false “Limit reached”.
            let used_percent = if used == 100.0 {
                100
            } else {
                (used.round() as u8).min(99)
            };
            windows.push(UsageLimitWindow {
                id: id.into(),
                label,
                used_percent,
                remaining_percent: 100 - used_percent,
                resets_at: reset.map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
                window_seconds: minutes.map(|m| i64::from(m) * 60),
            });
        }
        if windows.is_empty() && credits.is_none() {
            return None;
        }
        Some(Self {
            account: crate::oauth::CHATGPT.into(),
            name: "ChatGPT".into(),
            sign_in,
            windows,
            pools: Vec::new(),
            primary_pool_key: None,
            credits,
            checked_at: Some(now.to_rfc3339_opts(SecondsFormat::Secs, true)),
        })
    }
}

/// One named per-model usage pool (percentage-only, never dollar amounts).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitPool {
    pub pool_key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    pub windows: Vec<UsageLimitWindow>,
}

/// One percentage-only usage limit window (never dollar amounts).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitWindow {
    pub id: String,
    pub label: String,
    pub used_percent: u8,
    pub remaining_percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<i64>,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    windows: Vec<AnswerWindow>,
    /// Parsed leniently from raw JSON values so a non-array `pools` field or
    /// malformed pool entry never discards valid top-level `windows`.
    #[serde(default)]
    pools: Option<serde_json::Value>,
    #[serde(default)]
    primary_pool_key: Option<serde_json::Value>,
    #[serde(default)]
    checked_at: Option<String>,
}

#[derive(Deserialize)]
struct AnswerPool {
    #[serde(default)]
    pool_key: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    windows: Vec<AnswerWindow>,
}

#[derive(Deserialize)]
struct AnswerWindow {
    id: String,
    label: String,
    used_percent: u8,
    remaining_percent: u8,
    #[serde(default)]
    resets_at: Option<String>,
    #[serde(default)]
    window_seconds: Option<i64>,
}

enum Outcome {
    /// Authoritative non-empty limits snapshot.
    Limits(ProviderLimitSnapshot),
    /// Authoritative absence of limits (unmetered account, paused, or 404).
    Empty,
    /// Transient failure while the same sign-in epoch remained active.
    Transient { account: String, sign_in: u64 },
    /// Sign-in epoch changed while the request was in flight; discard.
    Stale,
}

/// Reads current usage limits for every configured account whose preset
/// declares `[limits]`.
pub async fn read_all(core: &Core) -> ProviderLimits {
    read_all_in(core, crate::provider::presets()).await
}

/// Only callers that handle ChatGPT sign-in changes may receive these readings.
#[cfg(river_pilot_chatgpt_sign_in)]
pub(crate) async fn read_with_chatgpt(core: &Core, force: bool) -> ProviderLimits {
    let (mut result, ()) = tokio::join!(read_all(core), core.state.chatgpt.ensure_usage(force));
    if let Some(snapshot) = core.state.chatgpt.usage() {
        result.accounts.push(snapshot.account.clone());
        result.limits.push(snapshot);
    }
    result
}

/// `read_all`, with `presets` for the presets compiled into River Pilot.
pub(crate) async fn read_all_in(core: &Core, presets: &[Preset]) -> ProviderLimits {
    let providers = core.state.config.lock().providers.clone();
    let (accounts, sources) = bound_accounts(core, &providers, presets, |p| p.limits.as_ref());
    let results = futures_util::future::join_all(
        sources
            .iter()
            .map(|source| async { read_one(core, source).await }),
    )
    .await;
    let mut limits = Vec::new();
    let mut transient = BTreeMap::new();
    for outcome in results {
        match outcome {
            Outcome::Limits(snapshot) => limits.push(snapshot),
            Outcome::Transient { account, sign_in } => {
                transient.insert(account, sign_in);
            }
            Outcome::Empty | Outcome::Stale => {}
        }
    }
    ProviderLimits {
        accounts,
        limits,
        transient,
    }
}

async fn read_one(core: &Core, source: &BoundAccount<'_, Limits>) -> Outcome {
    let scope_key = crate::providers::session_scope_key(source.account);
    if core.state.catalog.is_backoff_busy(&scope_key) {
        debug!(
            account = source.account,
            "skipping usage limits poll while account is in shared rate-limit backoff"
        );
        return Outcome::Transient {
            account: source.account.to_owned(),
            sign_in: source.sign_in,
        };
    }
    let response = source.request(Method::GET, &source.config.url, None).await;
    if !session_still_current(core, source.account, source.sign_in) {
        return Outcome::Stale;
    }
    match response {
        Ok((status, text)) if status.is_success() => match parse_answer(source, &text) {
            Some(snapshot) if snapshot.windows.is_empty() && snapshot.pools.is_empty() => {
                Outcome::Empty
            }
            Some(snapshot) => Outcome::Limits(snapshot),
            None => {
                debug!(
                    account = source.account,
                    "usage limits response failed validation"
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
                "reading usage limits returned non-success status"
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
                "reading usage limits failed"
            );
            Outcome::Transient {
                account: source.account.to_owned(),
                sign_in: source.sign_in,
            }
        }
    }
}

fn parse_windows(raw_windows: Vec<AnswerWindow>) -> Option<Vec<UsageLimitWindow>> {
    if raw_windows.len() > MAX_WINDOWS {
        return None;
    }
    let mut windows = Vec::with_capacity(raw_windows.len());
    let mut seen_ids = BTreeSet::new();
    for raw in raw_windows {
        let id = raw.id.trim();
        let label = raw.label.trim();
        if id.is_empty()
            || id.len() > 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            || !seen_ids.insert(id.to_owned())
        {
            return None;
        }
        if label.is_empty()
            || label.chars().count() > 32
            || label.chars().any(char::is_control)
            || label.contains('$')
        {
            return None;
        }
        if raw.used_percent > 100
            || raw.remaining_percent > 100
            || u16::from(raw.used_percent) + u16::from(raw.remaining_percent) != 100
        {
            return None;
        }
        let resets_at = match raw.resets_at {
            Some(ts) => Some(canonical_rfc3339(&ts)?),
            None => None,
        };
        if raw.window_seconds.is_some_and(|secs| secs <= 0) {
            return None;
        }
        windows.push(UsageLimitWindow {
            id: id.to_owned(),
            label: label.to_owned(),
            used_percent: raw.used_percent,
            remaining_percent: raw.remaining_percent,
            resets_at,
            window_seconds: raw.window_seconds,
        });
    }
    Some(windows)
}

fn is_valid_pool_key(pool_key: &str) -> bool {
    !pool_key.is_empty()
        && pool_key.len() <= 64
        && pool_key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn parse_one_pool(raw_value: serde_json::Value) -> Option<UsageLimitPool> {
    let raw: AnswerPool = serde_json::from_value(raw_value).ok()?;
    let pool_key = raw.pool_key.trim();
    let label = raw.label.trim();
    if !is_valid_pool_key(pool_key) {
        return None;
    }
    if label.is_empty()
        || label.chars().count() > MAX_POOL_LABEL_CHARS
        || label.chars().any(char::is_control)
        || label.contains('$')
    {
        return None;
    }
    // Filter out malformed or currency-bearing model strings without discarding
    // the pool's percentage windows.
    let models: Vec<String> = raw
        .models
        .into_iter()
        .filter_map(|model| {
            let trimmed = model.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_MODEL_ID_CHARS
                || trimmed.chars().any(char::is_control)
                || trimmed.contains('$')
            {
                return None;
            }
            Some(trimmed.to_owned())
        })
        .collect();
    let windows = parse_windows(raw.windows)?;
    if windows.is_empty() {
        return None;
    }
    Some(UsageLimitPool {
        pool_key: pool_key.to_owned(),
        label: label.to_owned(),
        models,
        windows,
    })
}

fn parse_pools(raw_pools: Option<serde_json::Value>) -> Vec<UsageLimitPool> {
    let Some(serde_json::Value::Array(raw_pools)) = raw_pools else {
        return Vec::new();
    };
    let mut pools = Vec::with_capacity(raw_pools.len().min(MAX_POOLS));
    let mut seen_keys = BTreeSet::new();
    for raw_value in raw_pools {
        if pools.len() >= MAX_POOLS {
            break;
        }
        let Some(pool) = parse_one_pool(raw_value) else {
            continue;
        };
        if !seen_keys.insert(pool.pool_key.clone()) {
            continue;
        }
        pools.push(pool);
    }
    pools
}

fn parse_answer(source: &BoundAccount<'_, Limits>, text: &str) -> Option<ProviderLimitSnapshot> {
    let answer: Answer = serde_json::from_str(text).ok()?;
    let checked_at = match answer.checked_at {
        Some(raw) => Some(canonical_rfc3339(&raw)?),
        None => None,
    };
    let windows = parse_windows(answer.windows)?;
    let pools = parse_pools(answer.pools);
    let primary_pool_key = answer
        .primary_pool_key
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|key| is_valid_pool_key(key) && pools.iter().any(|pool| pool.pool_key == *key))
        .map(str::to_owned);
    Some(ProviderLimitSnapshot {
        account: source.account.to_owned(),
        name: source.name.to_owned(),
        sign_in: source.sign_in,
        windows,
        pools,
        primary_pool_key,
        checked_at,
        credits: None,
    })
}

fn canonical_rfc3339(raw: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(raw.trim()).ok()?;
    Some(dt.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true))
}
