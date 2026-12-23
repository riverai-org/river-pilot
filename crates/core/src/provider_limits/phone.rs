//! Read-only projections for a directly paired phone, and for an agent on this
//! computer (`super::agent`). Never serialize a desktop snapshot: account names
//! and sign-in epochs stay local, and a phone gets no service-defined labels.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use super::{
    Core, Outcome, Preset, ProviderLimitSnapshot, UsageLimitPool, UsageLimitWindow, bound_accounts,
    read_one, session_still_current,
};

fn hosted(presets: &[Preset]) -> Option<&Preset> {
    presets.iter().find(|preset| {
        preset.first_run && preset.limits.as_ref().is_some_and(|limits| limits.phone)
    })
}

pub(crate) fn supported() -> bool {
    cfg!(river_pilot_chatgpt_sign_in) || hosted(crate::provider::presets()).is_some()
}

pub(crate) fn invalidate(core: &Core) {
    core.state
        .phone_feed
        .send_to_phones("river-pilot-limits-changed", &json!({}));
}

/// Invalidate an open reading on sign-out or replacement, not a token refresh.
pub(crate) fn invalidator(core: &Core) -> impl Fn(&Core, &str, u64, bool) + use<> {
    let account = hosted(crate::provider::presets()).map(|p| p.sign_in.as_str());
    let epoch = AtomicU64::new(
        account
            .and_then(|id| core.state.sign_ins.get(id).ok())
            .map_or(0, |s| s.epoch()),
    );
    move |core, id, sign_in, ready| {
        if account == Some(id) && (epoch.swap(sign_in, Ordering::Relaxed) != sign_in || !ready) {
            invalidate(core);
        }
    }
}

/// Whom a reading is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reader {
    Phone,
    /// Told which models each pool of usage is for, by the names the service
    /// gives them, and nothing of a plan's credits, which are an amount.
    Agent,
}

pub(crate) async fn read(core: &Core, presets: &[Preset]) -> Value {
    read_for(core, presets, Reader::Phone).await
}

pub(super) async fn read_for(core: &Core, presets: &[Preset], reader: Reader) -> Value {
    let mut providers = Vec::new();
    let hosted_read = async {
        let preset = hosted(presets)?;
        let providers = core.state.config.lock().providers.clone();
        let (_, sources) = bound_accounts(core, &providers, std::slice::from_ref(preset), |p| {
            p.limits.as_ref()
        });
        let source = sources.iter().find(|s| s.account == preset.sign_in)?;
        Some((preset, source.sign_in, read_one(core, source).await))
    };
    #[cfg(river_pilot_chatgpt_sign_in)]
    let chatgpt = &core.state.chatgpt;
    #[cfg(river_pilot_chatgpt_sign_in)]
    let (epoch, revision) = (chatgpt.usage_epoch(), chatgpt.usage_revision());
    #[cfg(river_pilot_chatgpt_sign_in)]
    let (hosted_read, ()) = tokio::join!(hosted_read, chatgpt.ensure_usage(true));
    #[cfg(not(river_pilot_chatgpt_sign_in))]
    let hosted_read = hosted_read.await;

    // Either provider may have changed while waiting for the other.
    if let Some((preset, sign_in, outcome)) = hosted_read
        && session_still_current(core, &preset.sign_in, sign_in)
    {
        let windows = match outcome {
            Outcome::Limits(snapshot) => Some(rows(&snapshot, reader)),
            Outcome::Empty => Some(Vec::new()),
            Outcome::Transient { .. } | Outcome::Stale => None,
        };
        providers.push(json!({"provider":preset.name, "windows":windows}));
    }
    #[cfg(river_pilot_chatgpt_sign_in)]
    if chatgpt.status().ready && epoch == chatgpt.usage_epoch() {
        let snapshot = chatgpt.usage_since(revision);
        let mut provider = json!({
            "provider":"ChatGPT",
            "windows":snapshot.as_ref().map(|s| rows(s, reader)),
        });
        if reader == Reader::Phone {
            provider["credits"] = json!(snapshot.and_then(|s| s.credits));
        }
        providers.push(provider);
    }
    json!({"providers":providers})
}

fn rows(snapshot: &ProviderLimitSnapshot, reader: Reader) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut append = |windows: &[UsageLimitWindow], pool: Option<(usize, &UsageLimitPool)>| {
        for (index, window) in windows.iter().enumerate() {
            let label = match window.window_seconds {
                Some(s) if s % 86400 == 0 => format!("{}d", s / 86400),
                Some(s) if s % 3600 == 0 => format!("{}h", s / 3600),
                Some(s) if s % 60 == 0 => format!("{}m", s / 60),
                Some(s) => format!("{s}s"),
                None => match window.id.as_str() {
                    "five_hour" => "5h".into(),
                    "seven_day" => "7d".into(),
                    "monthly" => "Monthly".into(),
                    _ => format!("Window {}", index + 1),
                },
            };
            let mut row = json!({"label":label, "remainingPercent":window.remaining_percent});
            match pool {
                Some((number, _)) if reader == Reader::Phone => {
                    row["pool"] = json!(format!("Pool {number}"));
                }
                Some((_, pool)) => {
                    row["pool"] = json!(pool.label);
                    row["models"] = json!(pool.models);
                }
                None => {}
            }
            if let Some(reset) = &window.resets_at {
                row["resetsAt"] = json!(reset);
            }
            rows.push(row);
        }
    };
    // A primary pool already includes the top-level windows.
    if snapshot.primary_pool_key.is_none() {
        append(&snapshot.windows, None);
    }
    for (index, pool) in snapshot.pools.iter().enumerate() {
        let grouped = snapshot.pools.len() > 1
            || snapshot.primary_pool_key.is_none()
            // Which models a lone pool is for is said nowhere else.
            || reader == Reader::Agent;
        append(&pool.windows, grouped.then_some((index + 1, pool)));
    }
    rows
}
