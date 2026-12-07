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

/// What `provider_offer` answers for the preset `id`: `{"shown": bool}`.
pub async fn answer(id: &str) -> Result<Value> {
    let preset = crate::provider::presets()
        .iter()
        .find(|preset| preset.id == id)
        .with_context(|| format!("No preset {id:?}"))?;
    let shown = match preset.offer.as_ref() {
        None => false,
        Some(offer) if offer.url.is_empty() => true,
        Some(offer) => shown_at(&offer.url).await,
    };
    Ok(json!({ "shown": shown }))
}

/// Whether the service at `url` says its offer shows now.
pub(crate) async fn shown_at(url: &str) -> bool {
    match ask(url).await {
        Ok(shown) => shown,
        Err(error) => {
            debug!(url, error = %format!("{error:#}"), "the launch offer's service did not say");
            false
        }
    }
}

async fn ask(url: &str) -> Result<bool> {
    let client = rustls_provider::http_client()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        .build()
        .context("Create the launch offer's HTTP client")?;
    let response = client.get(url).send().await.context("Ask for the offer")?;
    anyhow::ensure!(
        response.status().is_success(),
        "The service answered {}",
        response.status()
    );
    let text = response.text().await.context("Read the offer")?;
    Ok(shows(&text))
}

/// Whether an answer says the offer shows: an object under `offer` with a
/// title to show.
pub(crate) fn shows(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|answer| {
        answer["offer"]["title"]
            .as_str()
            .is_some_and(|title| !title.trim().is_empty())
    })
}
