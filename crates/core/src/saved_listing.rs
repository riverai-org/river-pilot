//! The last successful model listing, kept in the data directory so a start
//! can tell an exact model reference from a nickname without listing again
//! (`providers::Catalog::listed_before`), and what new threads were on
//! while a provider does not answer (`providers::Catalog::in_use`).
//!
//! It holds model references only. Each provider is named by its id and a
//! hash of its id, wire API and base URL ([`fingerprint`]), never by the URL
//! itself, which can carry a key, and no token is ever written.
//!
//! The file fails closed. Missing, unreadable, not a private regular file
//! (mode 0600), corrupt, or written in another format version, it proves
//! nothing, and every model resolves through a listing as it would without
//! it. It is written whole and replaced in one rename at mode 0600
//! (`private_file::write`), never under the store's lock. A full reset
//! removes it (`local_history::RESET_FILES`); deleting local history keeps
//! it, as it holds no history.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use river_pilot_harness::Credential;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::Config;
use crate::provider::Provider;

/// Its name in the data directory.
pub const FILE: &str = "model-listing.json";

/// The format this build reads and writes. A file in any other proves
/// nothing, so a newer build's file is never misread.
const VERSION: u64 = 1;

/// What the last successful listing named, by provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedListing {
    version: u64,
    /// When it was written, RFC 3339.
    listed_at: String,
    /// By provider id.
    providers: BTreeMap<String, SavedProvider>,
    /// The one of these that new threads started on, last known where nobody
    /// had chosen one. Not in an earlier build's file, which ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_use: Option<InUse>,
}

/// A model new threads start on, with a hash of the settings behind it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InUse {
    pub model: String,
    settings: String,
}

impl InUse {
    /// `model` by the provider it names, as `config` sets that and the default
    /// up. `None` where another key or person could take over unseen: with a
    /// key in the settings themselves, which is not kept here in any form, or
    /// an account to sign in to.
    pub fn of(config: &Config, model: String) -> Option<Self> {
        let (provider, _) = crate::provider::split(&config.providers, &model)?;
        let person =
            |account| account == crate::oauth::CHATGPT || config.sign_ins.contains_key(account);
        if matches!(provider.credential, Credential::Token(_))
            || provider.account().is_some_and(person)
        {
            return None;
        }
        let settings = hex::encode(Sha256::digest(
            serde_json::to_vec(&(&config.default_model, provider)).ok()?,
        ));
        Some(Self { model, settings })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedProvider {
    /// The provider's [`fingerprint`] when it listed these.
    fingerprint: String,
    /// The references it listed, each `<provider>/<model>`.
    references: BTreeSet<String>,
}

/// A hash of `provider`'s id, wire API and base URL: what makes a provider
/// the one that listed a reference. Changing any of them makes its saved
/// references prove nothing. The URL itself is never written.
pub fn fingerprint(provider: &Provider) -> String {
    let api = serde_json::to_string(&provider.api).unwrap_or_default();
    let mut hash = Sha256::new();
    for part in [
        provider.id.as_str(),
        api.as_str(),
        provider.base_url.as_str(),
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

impl SavedListing {
    /// After a listing of `providers` that named `references` and failed for
    /// the providers in `failed`: a provider that listed keeps exactly what
    /// it named now, one whose listing failed keeps what it named before
    /// while it is unchanged, and a provider no longer configured goes.
    pub fn relisted(
        previous: Option<&Self>,
        providers: &[Provider],
        references: &[String],
        failed: &[&str],
        listed_at: String,
    ) -> Self {
        let providers = providers
            .iter()
            .filter_map(|provider| {
                let fingerprint = fingerprint(provider);
                if failed.contains(&provider.id.as_str()) {
                    let kept = previous?.providers.get(&provider.id)?;
                    return (kept.fingerprint == fingerprint)
                        .then(|| (provider.id.clone(), kept.clone()));
                }
                let prefix = format!("{}/", provider.id);
                let references = references
                    .iter()
                    .filter(|reference| reference.starts_with(&prefix))
                    .cloned()
                    .collect();
                Some((
                    provider.id.clone(),
                    SavedProvider {
                        fingerprint,
                        references,
                    },
                ))
            })
            .collect();
        Self {
            version: VERSION,
            listed_at,
            providers,
            in_use: None,
        }
    }

    /// Keeps what new threads start on, `now`, if it is listed, or else what
    /// `previous` kept, while its provider is one that `failed` to answer:
    /// had it answered, that would have been picked again.
    pub fn using(mut self, now: Option<InUse>, previous: Option<&Self>, failed: &[&str]) -> Self {
        let listed = |it: &InUse, silent: bool| {
            let mut all = self.providers.iter();
            all.any(|(id, saved)| {
                saved.references.contains(&it.model) && (!silent || failed.contains(&id.as_str()))
            })
        };
        let before = previous.and_then(|previous| previous.in_use.clone());
        let before = before.filter(|it| listed(it, true));
        self.in_use = now.filter(|it| listed(it, false)).or(before);
        self
    }

    /// Whether `provider`, configured as it is now, listed `reference`.
    pub fn lists(&self, provider: &Provider, reference: &str) -> bool {
        self.providers.get(&provider.id).is_some_and(|saved| {
            saved.fingerprint == fingerprint(provider) && saved.references.contains(reference)
        })
    }

    /// The model ids `provider`, configured as it is now, listed.
    pub fn models(&self, provider: &Provider) -> Vec<String> {
        let prefix = format!("{}/", provider.id);
        self.providers
            .get(&provider.id)
            .filter(|saved| saved.fingerprint == fingerprint(provider))
            .into_iter()
            .flat_map(|saved| &saved.references)
            .filter_map(|reference| reference.strip_prefix(&prefix))
            .map(str::to_owned)
            .collect()
    }

    /// A saved key can change without changing the provider's fingerprint.
    pub(crate) fn forget_keys(&mut self, path: &Path, accounts: &BTreeSet<&str>) -> bool {
        let before = self.providers.len();
        self.providers
            .retain(|id, _| !accounts.contains(crate::api_keys::account_for(path, id).as_str()));
        before != self.providers.len()
    }

    /// Whether `other` names the same references for the same providers, and
    /// the same one in use, whenever it was listed: nothing to write.
    pub fn names_the_same(&self, other: &Self) -> bool {
        self.providers == other.providers && self.in_use == other.in_use
    }
}

/// The saved listing in `file`, or `None` when there is none or it cannot
/// be trusted: unreadable, not private, corrupt, or another version.
pub fn load(file: &Path) -> Option<SavedListing> {
    let read = || -> Result<Option<SavedListing>> {
        let Some(bytes) = crate::private_file::read(file, "model listing")? else {
            return Ok(None);
        };
        let saved: SavedListing = serde_json::from_slice(&bytes)?;
        if saved.version != VERSION {
            warn!(
                version = saved.version,
                "ignoring a saved model listing of another version"
            );
            return Ok(None);
        }
        Ok(Some(saved))
    };
    read().unwrap_or_else(|error| {
        warn!(error = %format!("{error:#}"), "ignoring the saved model listing");
        None
    })
}

/// Replaces `file` with `saved`, privately and in one rename.
pub fn save(file: &Path, saved: &SavedListing) -> Result<()> {
    crate::private_file::write(file, &serde_json::to_vec_pretty(saved)?, "model listing")
}

/// Writes `saved`, of `generation`, unless `written`, the newest generation
/// on disk, is as new already; whether it wrote. `written` is held through
/// the write, so writes go one at a time and an older generation, such as
/// one a cancelled caller left running, never lands after a newer one. A
/// failed write leaves `written` as it was, for a later one to retry.
pub fn save_in_order(
    file: &Path,
    written: &parking_lot::Mutex<u64>,
    generation: u64,
    saved: &SavedListing,
) -> Result<bool> {
    let mut written = written.lock();
    if *written >= generation {
        return Ok(false);
    }
    save(file, saved)?;
    *written = generation;
    Ok(true)
}
