//! Current usage limits reported by sign-in presets' services
//! (`crate::provider::Limits`): percentage-only rolling windows and reset
//! timestamps, never dollar amounts.
//!
//! Each configured sign-in account whose preset declares `[limits]` is read
//! with its OAuth session bound to its current sign-in epoch
//! (`crate::sharing::Bound`). Accounts that are signed out, unmetered (service
//! answers an empty `windows` list), or talking to a service without the route
//! (`404`) produce no meter; transient upstream errors are marked in
//! `transient` with the sign-in epoch so the window can hold its last reading
//! for that same sign-in without flickering while still clearing immediately
//! on sign-out or sign-in change.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use chrono::{DateTime, SecondsFormat};
use reqwest::{Method, StatusCode};
use river_pilot_harness::{AuthScheme, Endpoint, SessionAuth};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::{
    app::Core,
    provider::{Preset, Provider},
    sharing::Bound,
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

struct Configured<'a> {
    account: &'a str,
    name: &'a str,
    url: &'a str,
    provider: &'a Provider,
}

struct Source<'a> {
    account: &'a str,
    name: &'a str,
    url: &'a str,
    provider: &'a Provider,
    session: Arc<Bound>,
    sign_in: u64,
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

/// `read_all`, with `presets` for the presets compiled into River Pilot.
pub(crate) async fn read_all_in(core: &Core, presets: &[Preset]) -> ProviderLimits {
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

fn configured<'a>(providers: &'a [Provider], presets: &'a [Preset]) -> Vec<Configured<'a>> {
    let leads = crate::provider::group_leads(providers);
    let mut seen = BTreeSet::new();
    providers
        .iter()
        .filter_map(|provider| {
            let account = provider.account()?;
            let preset = presets.iter().find(|preset| preset.id == provider.preset)?;
            let limits = preset.limits.as_ref()?;
            seen.insert(account).then(|| Configured {
                account,
                name: leads
                    .get(provider.id.as_str())
                    .map_or(provider.display_name(), |lead| lead.display_name()),
                url: &limits.url,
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

async fn read_one(core: &Core, source: &Source<'_>) -> Outcome {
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
    let response = river_pilot_harness::auth::json_at(
        Endpoint {
            auth: AuthScheme::Bearer,
            ..source.provider.endpoint()
        },
        Some(source.session.clone() as Arc<dyn SessionAuth>),
        Method::GET,
        source.url,
        None,
    )
    .await;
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

fn parse_answer(source: &Source<'_>, text: &str) -> Option<ProviderLimitSnapshot> {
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
    })
}

fn canonical_rfc3339(raw: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(raw.trim()).ok()?;
    Some(dt.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true))
}
