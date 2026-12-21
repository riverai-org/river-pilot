//! Whether a sign-in preset's launch offer shows now: the first-run setup
//! promotes an offer (`crate::provider::Offer`) only while its service says
//! it does, where the offer names a `url` to ask. The service answers
//! `{"offer": {...}}` while it shows, and `{"offer": null}` when it does
//! not; anything else, an error, a status other than success or no answer
//! in time counts as not shown, so a promotion the service has switched
//! off, or cannot vouch for, never shows. An offer that names no `url` is
//! the preset's own and always shows.

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tracing::debug;

/// How long the window waits on the service before it shows no offer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Older windows read only `shown`. New ones also show the advertised models.
pub async fn answer(id: &str) -> Result<Value> {
    let preset = crate::provider::presets()
        .iter()
        .find(|preset| preset.id == id)
        .with_context(|| format!("No preset {id:?}"))?;
    Ok(match preset.offer.as_ref() {
        None => json!({"shown": false}),
        Some(offer) if offer.url.is_empty() => json!({"shown": true}),
        Some(offer) => answer_at(&offer.url).await,
    })
}

pub(crate) async fn answer_at(url: &str) -> Value {
    answer_at_with_ua(url, crate::provider::is_preset_service_url(url)).await
}

pub(crate) async fn answer_at_with_ua(url: &str, send_client_ua: bool) -> Value {
    match ask(url, send_client_ua).await {
        Ok(answer) => answer,
        Err(error) => {
            debug!(url, error = %format!("{error:#}"), "the launch offer's service did not say");
            json!({"shown": false})
        }
    }
}

async fn ask(url: &str, send_client_ua: bool) -> Result<Value> {
    let mut builder = rustls_provider::http_client()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT);
    if send_client_ua {
        builder = builder.user_agent(river_pilot_harness::build::user_agent());
    }
    let client = builder
        .build()
        .context("Create the launch offer's HTTP client")?;
    let response = client.get(url).send().await.context("Ask for the offer")?;
    anyhow::ensure!(
        response.status().is_success(),
        "The service answered {}",
        response.status()
    );
    let text = response.text().await.context("Read the offer")?;
    Ok(parse(&text))
}

/// A title still suffices when the service doesn't list models. Keep the
/// preset's own copy and branding; only the model ids come from the service.
pub(crate) fn parse(text: &str) -> Value {
    let answer = serde_json::from_str::<Value>(text).unwrap_or_default();
    let offer = &answer["offer"];
    if offer["title"]
        .as_str()
        .is_none_or(|title| title.trim().is_empty())
    {
        return json!({"shown": false});
    }
    let models: Vec<_> = offer["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();
    json!({"shown": true, "models": models})
}
