//! What an agent reads of the user's model providers
//! (`crate::tools::READ_PROVIDERS`): what is left of their usage limits, and
//! the models they can use. River Pilot asks each service itself, as it does for
//! its own usage display and model picker, so an agent never needs an
//! account's session, and gets neither the session nor an amount of money.

use anyhow::Result;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::phone::{Reader, read_for};
use crate::{app::Core, provider::Preset};

#[derive(Deserialize, JsonSchema)]
pub struct ReadProviders {
    /// limits: what is left of each usage limit. models: the models the user can use.
    view: View,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum View {
    Limits,
    Models,
}

pub(crate) async fn read(core: &Core, presets: &[Preset], request: ReadProviders) -> Result<Value> {
    match request.view {
        View::Limits => Ok(read_for(core, presets, Reader::Agent).await),
        View::Models => models(core).await,
    }
}

/// The ids in the model picker, and the providers that listed none. Why is in
/// words of our own: a service's may repeat the key it was sent.
async fn models(core: &Core) -> Result<Value> {
    let config = core.state.config.lock().clone();
    let list = crate::app::picker_models(&config, &core.state.catalog, false).await?;
    let rows = |key: &str| list[key].as_array().into_iter().flatten();
    let models: Vec<&Value> = rows("models").map(|model| &model["id"]).collect();
    let accounts = &core.state.catalog.accounts;
    let blocked = |row: &Value| {
        let mut providers = config.providers.iter();
        providers.any(|p| row["provider"] == p.id && accounts.blocked(p).is_some())
    };
    let unavailable: Vec<Value> = rows("unavailable")
        .map(|row| match blocked(row) {
            true => (row, "the account is blocked"),
            false => (row, "not signed in"),
        })
        .chain(rows("errors").map(|row| (row, "could not be read")))
        .map(|(row, why)| json!({"provider": row["providerName"], "reason": why}))
        .collect();
    Ok(json!({"models": models, "unavailable": unavailable}))
}
