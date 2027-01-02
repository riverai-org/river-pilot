//! Providers, where models run and how River Pilot talks to them, and the presets
//! that create them. A model is a provider and the model id that provider
//! serves, written `<provider>/<model>`; nothing is inferred from a model's
//! name. One deliberate exception: Tab suggestions recommend fast model
//! families by name (`crate::next_message::fast_model`).
//!
//! A preset is data: one file in `presets/` naming the providers it creates
//! and how the user connects them (a key, a sign-in, nothing for a local
//! server, or a URL of their own).

use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

use anyhow::{Context, Result, bail, ensure};
use river_pilot_harness::{AuthScheme, Credential, Dialect, Endpoint};
use serde::{Deserialize, Serialize};

/// Fixed custom request headers loaded from `api-keys/provider-headers.toml`.
/// Values may be secrets: never serialized into `config.toml` or client views,
/// and masked in `Debug` output.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct CustomHeaders(BTreeMap<String, String>);

impl CustomHeaders {
    pub fn from_map(headers: BTreeMap<String, String>) -> Self {
        Self(headers)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl std::fmt::Debug for CustomHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(self.0.keys().map(|k| (k, "[redacted]")))
            .finish()
    }
}

/// One place models run.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Provider {
    /// The first part of its models' references: lowercase letters, digits
    /// and `-`, unique among the providers.
    pub id: String,
    /// What Settings and the model picker call it.
    #[serde(default)]
    pub name: String,
    /// The preset that created it, for Settings.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    pub api: Api,
    pub base_url: String,
    #[serde(default)]
    pub auth: AuthScheme,
    #[serde(default = "no_credential")]
    pub credential: Credential,
    #[serde(default)]
    pub dialect: Dialect,
    /// Dialects for the models its listing names with another `owned_by`,
    /// for a server that relays several vendors on one wire API.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owner_dialects: BTreeMap<String, Dialect>,
    #[serde(default, skip_serializing_if = "ModelSource::is_default")]
    pub models: ModelSource,
    /// Fixed custom request headers loaded from `api-keys/provider-headers.toml`.
    #[serde(skip)]
    pub headers: CustomHeaders,
}

fn no_credential() -> Credential {
    Credential::None
}

/// The wire API a provider speaks.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// `POST /responses`.
    Responses,
    /// `POST /messages`.
    Messages,
    /// `POST /interactions`.
    Interactions,
    /// `POST /chat/completions`.
    Chat,
}

impl Api {
    pub fn label(self) -> &'static str {
        match self {
            Self::Responses => "Responses",
            Self::Messages => "Messages",
            Self::Interactions => "Interactions",
            Self::Chat => "Chat Completions",
        }
    }
}

/// Which models a provider offers.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelSource {
    /// An OpenAI-shaped `GET` listing (`data[]` with `id` and `owned_by`)
    /// to read instead of the wire API's own, with the provider's
    /// credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Keep only the listed models with one of these owners.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owned_by: Vec<String>,
    /// Drop the listed models with one of these owners.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub except_owned_by: Vec<String>,
    /// Keep only the models whose id starts with one of these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    /// Models the provider serves without listing them. With no `url`, the
    /// provider is not asked for a listing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
}

impl ModelSource {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether a listing entry is one of this provider's models.
    pub fn keeps(&self, id: &str, owned_by: Option<&str>) -> bool {
        let owner = owned_by.unwrap_or_default();
        (self.owned_by.is_empty() || self.owned_by.iter().any(|kept| kept == owner))
            && !self.except_owned_by.iter().any(|dropped| dropped == owner)
            && (self.prefixes.is_empty()
                || self
                    .prefixes
                    .iter()
                    .any(|prefix| id.starts_with(prefix.as_str())))
    }

    /// Whether the provider is asked for a listing at all.
    pub fn listed(&self) -> bool {
        self.url.is_some() || self.fixed.is_empty()
    }
}

impl Provider {
    /// A provider with no preset and the default dialect.
    pub fn new(id: &str, api: Api, base_url: impl Into<String>, credential: Credential) -> Self {
        Self {
            id: id.to_owned(),
            name: id.to_owned(),
            preset: String::new(),
            api,
            base_url: base_url.into(),
            auth: AuthScheme::default(),
            credential,
            dialect: Dialect::default(),
            owner_dialects: BTreeMap::new(),
            models: ModelSource::default(),
            headers: CustomHeaders::default(),
        }
    }

    pub fn is_custom(&self) -> bool {
        self.preset.is_empty() || self.preset == "custom"
    }
}

pub(crate) fn valid_http_origin(raw: &str) -> bool {
    reqwest::Url::parse(raw.trim()).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.origin().is_tuple()
            && u.path() == "/"
            && u.query().is_none()
            && u.fragment().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (reqwest::Url::parse(a.trim()), reqwest::Url::parse(b.trim())) else {
        return false;
    };
    a.origin().is_tuple() && a.origin() == b.origin()
}

pub(crate) fn same_models_url(saved: &Provider, checked: &Provider) -> bool {
    match (saved.models.url.as_deref(), checked.models.url.as_deref()) {
        (_, None) => true,
        (Some(saved_url), Some(url)) => same_origin(saved_url, url),
        (None, Some(url)) => same_origin(&saved.base_url, url),
    }
}

impl Provider {
    pub fn endpoint(&self) -> Endpoint {
        Endpoint {
            base_url: self.base_url.clone(),
            auth: self.auth,
            credential: self.credential.clone(),
        }
    }

    /// Only the preset's own API gets its app identity and native Chat
    /// extensions. Settings can rename or duplicate a provider, or point it
    /// at a proxy. Match the destination, not the provider id.
    pub(crate) fn open_router(&self) -> bool {
        self.api == Api::Chat
            && preset(&self.preset).is_some_and(|preset| preset.open_router)
            && self.endpoint().is_open_router()
    }

    /// The public catalog accepts invalid keys. Use the account catalog for
    /// both the connection check and the picker, unless explicitly overridden.
    pub(crate) fn models_url(&self) -> Option<String> {
        self.models.url.clone().or_else(|| {
            self.open_router()
                .then(|| self.endpoint().url("models/user"))
        })
    }

    /// What Settings and the model picker call it.
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    /// The dialect for `model`, which the listing names with `owned_by`,
    /// with an unset reasoning scope filled in: the provider's id, or the id
    /// and the owner for an owner's own dialect (`owner_dialect`). The preset that made the
    /// provider adds what it keeps out of saved dialects
    /// (`Preset::chat_cache_key`, `Preset::progress_keepalive_owners`,
    /// `Preset::preserve_tool_choice_on_compaction_owners`,
    /// `Preset::inline_developer_as_user_owners`,
    /// `Preset::search_tool_owners`, `Preset::native_pdf_providers` while the
    /// provider still points at the preset's own server), and gives a model
    /// it names its own efforts (`Preset::model_efforts`) where the provider
    /// takes any.
    pub fn dialect_for(&self, model: &str, owned_by: Option<&str>) -> Dialect {
        let (mut dialect, scope) = match owned_by
            .and_then(|owner| self.owner_dialect(owner).map(|dialect| (dialect, owner)))
        {
            Some((dialect, owner)) => (dialect.clone(), format!("{}:{owner}", self.id)),
            None => (self.dialect.clone(), self.id.clone()),
        };
        if dialect.reasoning_scope.is_empty() {
            dialect.reasoning_scope = scope;
        }
        let preset = preset(&self.preset);
        if preset.is_some_and(|preset| preset.chat_cache_key) {
            dialect.chat_cache_key = true;
        }
        dialect.repeatable_header = preset.and_then(|preset| preset.repeatable_header.clone());
        if self.open_router() {
            dialect.open_router = true;
            dialect.progress_keepalives = true;
        }
        if let Some(preset) = preset {
            if self.owner_matches(&preset.progress_keepalive_owners, owned_by) {
                dialect.progress_keepalives = true;
            }
            if self.owner_matches(&preset.preserve_tool_choice_on_compaction_owners, owned_by) {
                dialect.preserve_tool_choice_on_compaction = true;
            }
            if self.owner_matches(&preset.inline_developer_as_user_owners, owned_by) {
                dialect.inline_developer_as_user = true;
            }
            if self.owner_matches(&preset.search_tool_owners, owned_by) {
                dialect.prefers_search_tool = true;
            }
            dialect.native_pdf = preset.native_pdf_providers.contains(&self.id)
                && self.api != Api::Chat
                && self
                    .preset_provider()
                    .is_some_and(|own| same_origin(&own.base_url, &self.base_url));
        }
        if let Some(efforts) = preset.and_then(|preset| preset.model_efforts.get(model))
            && !dialect.efforts.is_empty()
        {
            dialect.efforts.clone_from(efforts);
        }
        dialect
    }

    /// `owner`'s own dialect: the one saved with this provider, else the one
    /// its preset's provider of the same id gives, so a provider saved before
    /// the preset named that owner gets it too.
    pub fn owner_dialect(&self, owner: &str) -> Option<&Dialect> {
        self.owner_dialects
            .get(owner)
            .or_else(|| self.preset_provider()?.owner_dialects.get(owner))
    }

    /// Whether any owner has a dialect of its own here (`owner_dialect`).
    pub(crate) fn has_owner_dialects(&self) -> bool {
        !self.owner_dialects.is_empty()
            || self
                .preset_provider()
                .is_some_and(|provider| !provider.owner_dialects.is_empty())
    }

    fn preset_provider(&self) -> Option<&'static Provider> {
        preset(&self.preset)?
            .providers
            .iter()
            .find(|provider| provider.id == self.id)
    }

    fn owner_matches(&self, owners: &[String], owned_by: Option<&str>) -> bool {
        if owners.is_empty() {
            return false;
        }
        let listed = |owner: &str| owners.iter().any(|kept| kept == owner);
        match owned_by {
            Some(owner) => listed(owner),
            None => {
                !self.models.owned_by.is_empty()
                    && self.models.owned_by.iter().all(|owner| listed(owner))
            }
        }
    }

    /// Whether resolving preset-level owner-scoped flags (`progress_keepalives`,
    /// `preserve_tool_choice_on_compaction`, `inline_developer_as_user`,
    /// `prefers_search_tool`) or an owner dialect inherited from the preset
    /// (`owner_dialect`) needs the listing's `owned_by` for a model on this
    /// provider. Only the flags its wire API reads count, and providers
    /// restricted solely to listed or non-listed owners (`models.owned_by`)
    /// settle them without a listing lookup.
    pub fn needs_preset_owner_lookup(&self) -> bool {
        let Some(preset) = preset(&self.preset) else {
            return false;
        };
        let messages = self.api == Api::Messages;
        let responses = self.api == Api::Responses;
        let chat = self.api == Api::Chat;
        if (responses || chat) && self.has_owner_dialects() {
            return true;
        }
        let lists = [
            (responses || chat, &preset.progress_keepalive_owners),
            (
                responses || chat,
                &preset.preserve_tool_choice_on_compaction_owners,
            ),
            (responses || chat, &preset.inline_developer_as_user_owners),
            (responses || messages, &preset.search_tool_owners),
        ];
        let read = lists.into_iter().filter(|(reads, _)| *reads);
        read.map(|(_, owners)| owners).any(|owners| {
            if owners.is_empty() {
                return false;
            }
            if !self.models.owned_by.is_empty() {
                let any_listed = self
                    .models
                    .owned_by
                    .iter()
                    .any(|o| owners.iter().any(|kept| kept == o));
                let all_listed = self
                    .models
                    .owned_by
                    .iter()
                    .all(|o| owners.iter().any(|kept| kept == o));
                any_listed && !all_listed
            } else {
                owners
                    .iter()
                    .any(|owner| !self.models.except_owned_by.iter().any(|ex| ex == owner))
            }
        })
    }

    /// The account a `session:` credential names.
    pub fn account(&self) -> Option<&str> {
        match &self.credential {
            Credential::Session(account) => Some(account),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.id),
            "providers: {:?} is not a valid provider id; use lowercase letters, digits and `-`",
            self.id
        );
        let url = reqwest::Url::parse(&self.base_url)
            .with_context(|| format!("providers.{}.baseUrl is not a URL", self.id))?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "providers.{}.baseUrl must be an http or https URL",
            self.id
        );
        for dialect in std::iter::once(&self.dialect).chain(self.owner_dialects.values()) {
            ensure!(
                !river_pilot_harness::item::ReasoningSource::reserved(&dialect.reasoning_scope),
                "providers.{}: reasoningScope {:?} is reserved for its wire API",
                self.id,
                dialect.reasoning_scope
            );
        }
        if let Some(listing) = &self.models.url {
            let url = reqwest::Url::parse(listing)
                .with_context(|| format!("providers.{}.models.url is not a URL", self.id))?;
            ensure!(
                matches!(url.scheme(), "http" | "https"),
                "providers.{}.models.url must be an http or https URL",
                self.id
            );
        }
        Ok(())
    }
}

/// A provider id or sign-in account name: lowercase letters, digits and
/// `-`, not starting with `-`.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): account names become file names and provider ids part of every
/// model reference, so 64 characters keeps them short.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Checks a provider list: each provider, and no id twice.
pub fn validate(providers: &[Provider]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for provider in providers {
        provider.validate()?;
        ensure!(
            seen.insert(provider.id.as_str()),
            "providers: {:?} appears more than once",
            provider.id
        );
    }
    Ok(())
}

/// The provider each provider reads as, by id: the first of `providers`
/// from the same preset on the same `session:` account, so the providers
/// one sign-in adds (one per wire API) read as one in Settings and the
/// model picker, under the first one's name. A provider of no preset, or
/// on a key, reads as itself: a key preset adds one provider at a time.
pub fn group_leads(providers: &[Provider]) -> HashMap<&str, &Provider> {
    let mut leads: HashMap<(&str, &str), &Provider> = HashMap::new();
    providers
        .iter()
        .map(|provider| {
            let lead = match provider.account() {
                Some(account) if !provider.preset.is_empty() => *leads
                    .entry((provider.preset.as_str(), account))
                    .or_insert(provider),
                _ => provider,
            };
            (provider.id.as_str(), lead)
        })
        .collect()
}

/// Whether `url` points at a loopback host (`localhost`, `*.localhost`, or
/// a loopback IPv4/IPv6 address).
pub(crate) fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost")
        || bare.to_ascii_lowercase().ends_with(".localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Classifies how `provider` reached the model for `routing`: directly at a
/// vendor API, through a multi-vendor gateway/relay, or on a local server.
pub(crate) fn classify_route(
    provider: &Provider,
    routing: &river_pilot_harness::Routing,
) -> river_pilot_harness::RouteKind {
    use river_pilot_harness::RouteKind;
    let has_gateway_header = routing
        .headers
        .keys()
        .any(|name| name.starts_with("x-gateway-"));
    if let Some(found) = preset(&provider.preset) {
        if found.connect == Connect::Local {
            return RouteKind::Local;
        }
        if found.gateway || !provider.owner_dialects.is_empty() || has_gateway_header {
            return RouteKind::Gateway;
        }
        if found.connect == Connect::Custom && is_loopback_url(&routing.base_url) {
            return RouteKind::Local;
        }
        return RouteKind::Direct;
    }
    if !provider.owner_dialects.is_empty() || has_gateway_header {
        RouteKind::Gateway
    } else if is_loopback_url(&routing.base_url) {
        RouteKind::Local
    } else {
        RouteKind::Direct
    }
}

/// A model reference split into its provider and the model id that
/// provider serves; `None` when it names no configured provider.
pub fn split<'a, 'b>(
    providers: &'a [Provider],
    reference: &'b str,
) -> Option<(&'a Provider, &'b str)> {
    let (id, model) = reference.split_once('/')?;
    let provider = providers.iter().find(|provider| provider.id == id)?;
    (!model.is_empty()).then_some((provider, model))
}

/// How a user connects a preset's providers.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Connect {
    /// An API key: stored, or read from an environment variable or file.
    Key,
    /// A sign-in driver's account (`sign_in`).
    SignIn,
    /// A server on this machine that needs no key.
    Local,
    /// A server of the user's own: its base URL, and a key if it needs one.
    Custom,
}

/// One launch card of an offer's picture: its display type, a line each, on
/// its own ground.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OfferCard {
    /// The model it is for, as the service's answer names it: the card shows
    /// only while the service offers that model. Unset, it always shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model's own brand, by name, with its mark as one SVG path on a
    /// 24-unit square: the card wears them in place of the service's. Both
    /// unset, the service's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub headline: Vec<String>,
    /// Its ground's stops; unset, the offer's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ground: Vec<String>,
}

/// What a sign-in preset's service gives an account that signs up, as the
/// first-run setup promotes it: a short label, a headline and a line.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Offer {
    pub badge: String,
    pub title: String,
    pub text: String,
    /// The colours of its picture's ground, a diagonal gradient's stops,
    /// from the service's own brand, drawn as they are; unset, the theme's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ground: Vec<String>,
    /// Its ground in light mode, where it differs; unset, `ground`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ground_light: Vec<String>,
    /// Its mark's colours on its light-mode ground; unset, `mark`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mark_light: Vec<String>,
    /// The colours its mark is drawn in there, a gradient's stops from top
    /// to bottom, and its pattern in the corner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mark: Vec<String>,
    /// What its service connects to, as setup's line says it ("Use … to
    /// connect to …"); unset, models.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub serves: String,
    /// The offer card's button, in place of "Sign in to" its name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cta: String,
    /// The slide's own heading under its picture, where the picture already
    /// shows the title; unset, the title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tagline: String,
    /// Its picture's display type, a line each: the first large, the rest
    /// under it. Unset, the title.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headline: Vec<String>,
    /// Its picture as several launch cards fanned together, one for each
    /// thing it gives, in place of the one card `headline` and `ground`
    /// draw. Unset, that one card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<OfferCard>,
    /// Keep promotion artwork out of `cards`: older windows can fan only two cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live_cards: Vec<OfferCard>,
    /// The models an account gets there, by name, as the offer shows them;
    /// `free` marks those the offer gives at no cost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<OfferModel>,
    /// Display names for IDs in the service's answer. Feature the first if offered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_names: Vec<OfferModelName>,
    /// Its service's logo, its mark with its name, for the picture's top:
    /// one SVG path in the text's colour. Unset, the preset's icon and name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<Logo>,
    /// Where its service says whether the offer shows now
    /// (`crate::launch_offer`), so it can be switched off after a build
    /// ships: setup promotes it only while that says it does. Unset, the
    /// offer always shows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// What setup's card says while its service says the offer is off, or
    /// has not said yet: the same sign-in in the same colours, with these
    /// words and no badge. Unset, setup shows the sign-in as a plain button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<OfferOff>,
    /// Promotions the service may run after a build ships, each shown only
    /// while its answer offers every model the promotion names: the first
    /// that does leads with those models and says its own words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live: Vec<OfferLive>,
}

/// One promotion an offer's service may switch on (`Offer::live`): the
/// models it gives, as the service's answer names them, and the words the
/// offer says in place of its own while it runs.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OfferLive {
    pub models: Vec<String>,
    /// In place of the offer's `tagline`; unset, the offer's.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tagline: String,
    /// In place of the offer's `serves`; unset, the offer's.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub serves: String,
}

/// An offer's card without the offer (`Offer::off`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OfferOff {
    pub title: String,
    pub text: String,
}

/// A display name, not a promise of free access.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OfferModelName {
    pub id: String,
    pub name: String,
}

/// A model an offer names.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OfferModel {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
}

/// A logo drawn as one SVG path: its `d`, and the `viewBox` it fills.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Logo {
    pub view_box: String,
    pub path: String,
}

/// A way to add providers, offered in Settings.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Preset {
    pub id: String,
    pub name: String,
    /// What it is, in words that also follow "Add": under a step titled by
    /// its name, the window says "Add <description>".
    pub description: String,
    pub connect: Connect,
    /// Where to get a key, for a key preset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_url: String,
    /// How its vendor's API keys start, for a key preset, so a pasted key
    /// says whose it is; empty when its keys carry no mark of their own. A
    /// key names at most one preset: none of these starts another preset's
    /// (`distinct_key_prefixes`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_prefixes: Vec<String>,
    /// The sign-in account its providers use, for a sign-in preset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sign_in: String,
    /// The OAuth sign-in the preset adds as `[signIns.<signIn>]`; the
    /// ChatGPT sign-in is built in and needs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<crate::oauth::SignInConfig>,
    /// Part of the configuration River Pilot starts with once it is set up: a key
    /// preset's providers when the environment sets their keys, a sign-in
    /// preset's when its account is signed in (`defaults_where`).
    #[serde(default)]
    pub default: bool,
    /// The model to start with on its providers, an id one of them serves:
    /// the default model when no configured provider serves the one set
    /// (`crate::providers::Catalog::served_default`). Unset, the first chat
    /// model its provider lists.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recommended_model: String,
    /// Offered at first run, beside using your own providers: signing in to it
    /// sets it up.
    #[serde(default)]
    pub first_run: bool,
    /// Where Settings lists it, lowest first.
    #[serde(default)]
    pub order: u32,
    /// Offered as an experiment, which Settings says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub experimental: bool,
    /// What to know before using it, shown wherever it is set up, with a
    /// link to `notice_url` when there is one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notice: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notice_url: String,
    /// What its service gives an account that signs up, in its own words,
    /// which the first-run setup promotes beside signing in to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
    /// The logo Settings shows beside its name, its owner's mark: the `d` of
    /// one SVG path on a 24×24 grid (`path_data`), drawn in the text's color.
    /// Every preset has one but the custom one, which Settings draws as a
    /// server; a provider no preset made shows its name's first letter.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// Where its owner offers River Pilot's iPhone app, linked from the window's
    /// phone button; an https URL, opened only on the user's click.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ios_app_url: String,
    /// Where someone whose account its service blocked can appeal, for a
    /// sign-in preset; an https URL. The service names the same page when it
    /// refuses to renew that account's session (`appeal_page`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub appeal_url: String,
    /// The data sharing its service may offer a signed-in account
    /// (`crate::sharing`), for a sign-in preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing: Option<Sharing>,
    /// Current rolling usage limit percentages and reset times its service
    /// reports for signed-in accounts (`crate::provider_limits`), for a
    /// sign-in preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    /// The invite its service gives a signed-in account to share, and what
    /// both people get for it (`crate::provider_referral`), for a sign-in
    /// preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referral: Option<Referral>,
    /// The web search its service runs for a signed-in account's threads on
    /// its models (`crate::account_search`), for a sign-in preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<Search>,
    /// Pay-as-you-go wallet balance and credit top-up endpoints exposed by a
    /// sign-in preset's service (`crate::provider_wallet`). Kept separate from
    /// `limits` so percentage-only usage meters never carry dollar amounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet: Option<Wallet>,
    /// Account plan, subscription, and self-serve billing endpoints exposed by
    /// a sign-in preset's service (`crate::provider_billing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
    /// Hosted team directory endpoints exposed by a sign-in preset's service
    /// (`crate::team_sharing`). Explicit opt-in via `team-sharing.toml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<PresetTeam>,
    /// Hosted public (`anyone_with_link`) artifact sharing endpoints exposed by
    /// a sign-in preset's service. Hidden and refused fail-closed until
    /// `capabilities_url` advertises public sharing enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_shares: Option<PresetPublicShares>,
    /// Its providers send `prompt_cache_key` on Chat Completions
    /// (`Dialect::chat_cache_key`), for a service that keeps a conversation
    /// on the replica holding its prompt cache by that field. Here rather
    /// than in its providers' dialect, which Settings saves with each
    /// provider: an older build refuses a dialect key it does not know, and
    /// a provider saved before the preset set it gets it too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat_cache_key: bool,
    /// Use OpenRouter's authenticated catalog, attribution and Chat extensions
    /// at this preset's own API. Like `chat_cache_key`, never saved.
    #[serde(default, skip_serializing)]
    pub open_router: bool,
    /// The header its service marks a 503 it may be sent again after with
    /// (`Dialect::repeatable_header`): its providers wait out only a 503 that
    /// has it, and give one without it, such as a load balancer's own, the
    /// answered-retry budget. Like `chat_cache_key`, never saved.
    #[serde(default, skip_serializing)]
    pub repeatable_header: Option<String>,
    /// The reasoning efforts a model its providers serve takes, by model
    /// id, lowest first, where they differ from its provider's
    /// (`Dialect::efforts`): a model that thinks at a level the provider's
    /// other models do not. They take the provider's place only where the
    /// provider takes efforts at all, so one set to take none still sends
    /// none. Here rather than in its providers' dialect, as
    /// `chat_cache_key` is, so a provider saved before a model was named
    /// gets it too, and a configuration this build saves still loads in an
    /// older one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_efforts: BTreeMap<String, Vec<String>>,
    /// Model `owned_by` values whose Responses streams send SSE comment
    /// keepalives to signal forward progress (`Dialect::progress_keepalives`).
    /// Kept on the preset rather than in saved dialects, as `chat_cache_key`
    /// is, so saved configurations remain compatible with older builds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress_keepalive_owners: Vec<String>,
    /// Model `owned_by` values whose read-only compaction summary requests keep
    /// `"tool_choice": "auto"` (`Dialect::preserve_tool_choice_on_compaction`)
    /// so the server renders the same tool-declaration prefix as earlier turns.
    /// Kept on the preset rather than in saved dialects, as `chat_cache_key`
    /// and `progress_keepalive_owners` are, so existing saved providers get it
    /// on upgrade and saved configurations remain compatible with older builds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserve_tool_choice_on_compaction_owners: Vec<String>,
    /// Model `owned_by` values whose Responses `input` maps mid-conversation
    /// `developer`/`system` messages to `"role": "user"`
    /// (`Dialect::inline_developer_as_user`) so chat templates that coalesce
    /// system/developer roles do not hoist durable updates ahead of tools.
    /// Kept on the preset rather than in saved dialects so existing saved
    /// providers get it on upgrade and saved configs remain rollback-compatible.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_developer_as_user_owners: Vec<String>,
    /// Model `owned_by` values that search with River Pilot's own `web_search`
    /// tool while a session has it, rather than with the provider's hosted
    /// search (`Dialect::prefers_search_tool`). Kept on the preset rather than
    /// in saved dialects, as `inline_developer_as_user_owners` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_tool_owners: Vec<String>,
    /// The ids of its providers whose server reads an attached PDF's bytes
    /// as a document (`Dialect::native_pdf`). Each names one of its own
    /// providers on a wire API other than Chat Completions. Like
    /// `chat_cache_key`, never saved.
    #[serde(default, skip_serializing)]
    pub native_pdf_providers: Vec<String>,
    /// Whether this preset routes requests through a multi-vendor gateway or
    /// relay (used for latency route classification). Kept on the preset
    /// rather than in saved provider configs so older builds never reject an
    /// unknown key on rollback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gateway: bool,
    /// The field of its service's model listing that says how the account
    /// gets each model (`river_pilot_harness::responses::ModelOffer`), which the model
    /// picker shows. Like `chat_cache_key`, never saved.
    #[serde(default, skip_serializing)]
    pub model_offer_field: Option<String>,
    pub providers: Vec<Provider>,
}

impl Preset {
    /// The environment variable its providers read their key from, for a key
    /// preset: the one its first provider's `env:` credential names.
    pub fn key_variable(&self) -> Option<&str> {
        match &self.providers.first()?.credential {
            Credential::Env(name) if self.connect == Connect::Key => Some(name),
            _ => None,
        }
    }
}

/// Where a sign-in preset's service says what data it would like its
/// signed-in accounts to share and keeps each account's answer
/// (`crate::sharing`): `GET` reads the offer, worded by the service, and
/// `PUT` turns it on or off, both with the account's session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Sharing {
    pub url: String,
    /// Optional request header sent with `"no-store"` on inference calls for
    /// locked threads (and threadless calls) to this preset's own service
    /// origin; omitted for unlocked threads. Never serialized into saved
    /// configs or client views.
    #[serde(default, skip_serializing)]
    pub trace_header: String,
    /// Optional response header (`"1"`) emitted by this preset's own service
    /// origin when a turn is untraced, permanently locking the thread to
    /// `"no-store"`. Never serialized into saved configs or client views.
    #[serde(default, skip_serializing)]
    pub no_trace_response_header: String,
    /// Optional response header (`"allow"` or `"no-store"`) emitted by this
    /// preset's own service origin; an explicit non-`"allow"` value locks the
    /// thread to `"no-store"`, while a missing header leaves state unchanged.
    /// Never serialized into saved configs or client views.
    #[serde(default, skip_serializing)]
    pub trace_state_response_header: String,
}

/// Where a sign-in preset's service reports current usage limit percentages
/// and reset times (`crate::provider_limits`): `GET` reads them with the
/// account's session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Limits {
    pub url: String,
    /// Allow paired phones to read the hosted account's percentage windows.
    #[serde(default, skip_serializing)]
    pub phone: bool,
}

/// Where a sign-in preset's service keeps a signed-in account's invite
/// (`crate::provider_referral`): `GET` reads the link, the reward and how
/// many friends joined; `POST` to `claim` under it enters a friend's code.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Referral {
    pub url: String,
}

/// Where a sign-in preset's service searches the web for a signed-in account
/// (`crate::account_search`): `GET` says whether it does now and what the
/// account used today, and `POST` runs one search, both with the account's
/// session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Search {
    pub url: String,
    /// Who else gets a query, in a sentence Settings shows.
    pub disclosure: String,
}

/// Where a sign-in preset's service exposes pay-as-you-go wallet balance and
/// credit top-up actions (`crate::provider_wallet`): `GET` reads the wallet
/// snapshot and `POST` initiates saved-card or Checkout top-ups, all with the
/// account's OAuth session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Wallet {
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checkout_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub saved_card_url: String,
}

/// Where a sign-in preset's service exposes account plan, subscription, credit
/// balance, and self-serve checkout/portal endpoints (`crate::provider_billing`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Billing {
    pub account_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plans_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checkout_subscription_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub change_subscription_url: String,
    /// Self-serve credit top-up checkout URL for presets whose billing service
    /// and account are separate from `[wallet]`. Ignored when `[wallet]` also
    /// configures top-ups so a preset never exposes two top-up paths.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checkout_topup_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub portal_url: String,
    /// Where the owner caps, automates and asks back what they buy
    /// (`crate::provider_billing_controls`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub spend_limit_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auto_reload_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auto_reload_setup_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub refund_requests_url: String,
    /// Where the service's customers get help, linked wherever billing says to contact support.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub support_url: String,
    /// Optional product key within `effective_plans` (e.g. `"river_pilot"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub product: String,
    /// Optional advice from this service's origin, never an update requirement.
    #[serde(default, skip_serializing)]
    pub min_client_version_header: String,
}

/// Team sharing service endpoint exposed by a sign-in preset's service
/// (`crate::team_sharing`). Nothing is registered or shared until enabled;
/// opening Settings in a downstream build checks whether the account can use it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PresetTeam {
    pub base_url: String,
}

impl PresetTeam {
    pub fn normalized_base_url(&self) -> &str {
        self.base_url.trim_end_matches('/')
    }
}

/// Hosted public (`anyone_with_link`) artifact sharing endpoints exposed by a
/// sign-in preset's service.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PresetPublicShares {
    pub capabilities_url: String,
    pub base_url: String,
    pub public_view_origin: String,
}

impl Preset {
    /// Reserved public-share provider ID (`"<id>-public"`) when this preset
    /// declares OAuth sign-in and `[publicShares]`.
    pub fn public_share_provider_id(&self) -> Option<String> {
        (self.oauth.is_some() && self.public_shares.is_some())
            .then(|| format!("{}-public", self.id))
    }
}

/// Checks that `icon` is the `d` of one SVG path on the 24×24 grid an icon
/// is drawn on, and nothing else: it starts with a moveto, gives each command
/// it names whole sets of finite numbers (an arc's flags `0` or `1`), at
/// least one but for a closepath, separated by spaces and at most one comma
/// between two numbers, and moves or draws to no point outside the grid.
/// Empty is no icon.
fn path_data(icon: &str) -> Result<()> {
    /// How far a point may stray outside the grid: what rounding leaves.
    const SLACK: f64 = 0.01;
    let bytes = icon.as_bytes();
    let mut at = 0;
    let space = |at: &mut usize| {
        while bytes
            .get(*at)
            .is_some_and(|byte| b" \t\r\n\x0c".contains(byte))
        {
            *at += 1;
        }
    };
    let mut command = None::<u8>;
    // A command named that has had no whole set of numbers yet.
    let mut waiting = false;
    // Whether a number came last: only a number may stand before a comma.
    let mut after_number = false;
    let (mut x, mut y, mut start_x, mut start_y) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    let mut numbers = Vec::with_capacity(7);
    let named = |command: Option<u8>| command.map_or('?', char::from);
    loop {
        space(&mut at);
        let Some(&next) = bytes.get(at) else { break };
        if next == b',' {
            at += 1;
            space(&mut at);
            ensure!(
                after_number
                    && bytes
                        .get(at)
                        .is_some_and(|byte| !byte.is_ascii_alphabetic() && *byte != b','),
                "a comma stands only between two numbers, at byte {at}"
            );
            after_number = false;
            continue;
        }
        if next.is_ascii_alphabetic() {
            ensure!(
                numbers.is_empty() && !waiting,
                "{} takes more numbers before {:?}",
                named(command),
                char::from(next)
            );
            ensure!(
                b"MmLlHhVvCcSsQqTtAaZz".contains(&next),
                "{:?} is no path command",
                char::from(next)
            );
            ensure!(
                command.is_some() || next.eq_ignore_ascii_case(&b'm'),
                "a path starts with a moveto"
            );
            command = Some(next);
            at += 1;
            after_number = false;
            waiting = !next.eq_ignore_ascii_case(&b'z');
            if !waiting {
                (x, y) = (start_x, start_y);
            }
            continue;
        }
        let Some(current) = command else {
            bail!("a path starts with a moveto")
        };
        let arity = match current.to_ascii_lowercase() {
            b'z' => bail!("z takes no numbers"),
            b'h' | b'v' => 1,
            b'm' | b'l' | b't' => 2,
            b's' | b'q' => 4,
            b'c' => 6,
            _ => 7,
        };
        // An arc's flags are one digit each, which may run into what follows.
        let flag = current.eq_ignore_ascii_case(&b'a') && matches!(numbers.len(), 3 | 4);
        let begin = at;
        if flag {
            ensure!(
                matches!(next, b'0' | b'1'),
                "an arc's flags are 0 or 1, at byte {begin}"
            );
            at += 1;
        } else {
            if matches!(bytes.get(at), Some(b'+' | b'-')) {
                at += 1;
            }
            let digits = |at: &mut usize| {
                let from = *at;
                while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
                    *at += 1;
                }
                *at > from
            };
            let whole = digits(&mut at);
            let fraction = bytes.get(at) == Some(&b'.') && {
                at += 1;
                digits(&mut at)
            };
            ensure!(whole || fraction, "a number is wanted at byte {begin}");
            if matches!(bytes.get(at), Some(b'e' | b'E')) {
                at += 1;
                if matches!(bytes.get(at), Some(b'+' | b'-')) {
                    at += 1;
                }
                ensure!(digits(&mut at), "an exponent is wanted at byte {at}");
            }
        }
        let text = &icon[begin..at];
        let number: f64 = text.parse().context("a number")?;
        ensure!(number.is_finite(), "{text} is out of range");
        numbers.push(number);
        after_number = true;
        if numbers.len() < arity {
            continue;
        }
        waiting = false;
        let relative = current.is_ascii_lowercase();
        let (base_x, base_y) = if relative { (x, y) } else { (0.0, 0.0) };
        (x, y) = match current.to_ascii_lowercase() {
            b'h' => (base_x + numbers[0], y),
            b'v' => (x, base_y + numbers[0]),
            _ => (base_x + numbers[arity - 2], base_y + numbers[arity - 1]),
        };
        ensure!(
            (-SLACK..=24.0 + SLACK).contains(&x) && (-SLACK..=24.0 + SLACK).contains(&y),
            "the point ({x}, {y}) is outside the 24×24 grid"
        );
        if current.eq_ignore_ascii_case(&b'm') {
            (start_x, start_y) = (x, y);
            // The numbers after a moveto's first pair draw lines.
            command = Some(if relative { b'l' } else { b'L' });
        }
        numbers.clear();
    }
    ensure!(
        numbers.is_empty() && !waiting,
        "{} takes more numbers",
        named(command)
    );
    Ok(())
}

/// Every preset file in `presets/`, by file stem (`build.rs`).
const FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/presets.rs"));

fn validate_https_urls(file: &str, fields: &[(&str, &str, bool)]) -> Result<()> {
    for &(field, raw, required) in fields {
        if !required && raw.is_empty() {
            continue;
        }
        let url = reqwest::Url::parse(raw)
            .with_context(|| format!("presets/{file}.toml: {field} is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: {field} must be https"
        );
    }
    Ok(())
}

pub(crate) fn parse(file: &str, text: &str) -> Result<Preset> {
    let mut preset: Preset =
        toml::from_str(text).with_context(|| format!("presets/{file}.toml"))?;
    ensure!(
        preset.id == file,
        "presets/{file}.toml: its id must be {file:?}"
    );
    ensure!(
        !preset.providers.is_empty(),
        "presets/{file}.toml creates no provider"
    );
    if preset.connect == Connect::SignIn && preset.sign_in.is_empty() {
        bail!("presets/{file}.toml: a sign-in preset names its driver in signIn");
    }
    ensure!(
        !preset.first_run || preset.connect == Connect::SignIn,
        "presets/{file}.toml: only a sign-in preset is offered at first run"
    );
    ensure!(
        preset.key_prefixes.is_empty() || preset.connect == Connect::Key,
        "presets/{file}.toml: only a key preset says how its keys start in keyPrefixes"
    );
    for prefix in &preset.key_prefixes {
        ensure!(
            prefix.len() >= 3 && prefix.bytes().all(|byte| byte.is_ascii_graphic()),
            "presets/{file}.toml: keyPrefixes {prefix:?} must be at least 3 ASCII characters, none a space or a control character"
        );
    }
    match &preset.oauth {
        Some(oauth) => oauth
            .validate(&preset.sign_in)
            .with_context(|| format!("presets/{file}.toml"))?,
        None => ensure!(
            preset.connect != Connect::SignIn || preset.sign_in == crate::oauth::CHATGPT,
            "presets/{file}.toml: a sign-in preset other than ChatGPT describes its sign-in in [oauth]"
        ),
    }
    path_data(&preset.icon).with_context(|| {
        format!("presets/{file}.toml: icon is the d of one SVG path on a 24×24 grid")
    })?;
    if !preset.notice_url.is_empty() {
        let url = reqwest::Url::parse(&preset.notice_url)
            .with_context(|| format!("presets/{file}.toml: noticeUrl is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: noticeUrl must be https"
        );
    }
    validate_https_urls(
        file,
        &[
            ("iosAppUrl", preset.ios_app_url.as_str(), false),
            ("appealUrl", preset.appeal_url.as_str(), false),
        ],
    )?;
    if let Some(sharing) = &preset.sharing {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] offers data sharing"
        );
        let url = reqwest::Url::parse(&sharing.url)
            .with_context(|| format!("presets/{file}.toml: sharing.url is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: sharing.url must be https"
        );
        let has_trace = !sharing.trace_header.is_empty();
        let has_no_trace = !sharing.no_trace_response_header.is_empty();
        let has_trace_state = !sharing.trace_state_response_header.is_empty();
        ensure!(
            (has_trace && has_no_trace && has_trace_state)
                || (!has_trace && !has_no_trace && !has_trace_state),
            "presets/{file}.toml: sharing.traceHeader, sharing.noTraceResponseHeader, and sharing.traceStateResponseHeader must either all be set or all be omitted"
        );
        if has_trace {
            for (field, raw) in [
                ("sharing.traceHeader", sharing.trace_header.as_str()),
                (
                    "sharing.noTraceResponseHeader",
                    sharing.no_trace_response_header.as_str(),
                ),
                (
                    "sharing.traceStateResponseHeader",
                    sharing.trace_state_response_header.as_str(),
                ),
            ] {
                let header =
                    reqwest::header::HeaderName::from_bytes(raw.as_bytes()).with_context(|| {
                        format!("presets/{file}.toml: {field} is not a valid HTTP header")
                    })?;
                ensure!(
                    header.as_str() == raw,
                    "presets/{file}.toml: {field} must be lowercase"
                );
            }
        }
    }
    if let Some(offer) = preset.offer.as_ref().filter(|offer| !offer.url.is_empty()) {
        let url = reqwest::Url::parse(&offer.url)
            .with_context(|| format!("presets/{file}.toml: offer.url is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: offer.url must be https"
        );
    }
    for card in preset
        .offer
        .iter()
        .flat_map(|offer| offer.cards.iter().chain(&offer.live_cards))
    {
        ensure!(
            card.brand.is_some() == card.icon.is_some(),
            "presets/{file}.toml: an offer card names its brand and its icon together"
        );
        if let Some(icon) = &card.icon {
            path_data(icon).with_context(|| {
                format!("presets/{file}.toml: an offer card's icon is not a path on the 24×24 grid")
            })?;
        }
    }
    for id in &preset.native_pdf_providers {
        ensure!(
            preset
                .providers
                .iter()
                .any(|provider| &provider.id == id && provider.api != Api::Chat),
            "presets/{file}.toml: nativePdfProviders {id:?} names none of its providers on a wire API other than Chat Completions"
        );
    }
    if let Some(limits) = &preset.limits {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] reports usage limits"
        );
        let url = reqwest::Url::parse(&limits.url)
            .with_context(|| format!("presets/{file}.toml: limits.url is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: limits.url must be https"
        );
    }
    if let Some(referral) = &preset.referral {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] offers an invite"
        );
        let url = reqwest::Url::parse(&referral.url)
            .with_context(|| format!("presets/{file}.toml: referral.url is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: referral.url must be https"
        );
    }
    if let Some(search) = &preset.search {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] offers web search"
        );
        let url = reqwest::Url::parse(&search.url)
            .with_context(|| format!("presets/{file}.toml: search.url is not a URL"))?;
        ensure!(
            url.scheme() == "https",
            "presets/{file}.toml: search.url must be https"
        );
        ensure!(
            !search.disclosure.trim().is_empty(),
            "presets/{file}.toml: search.disclosure says who else gets a query"
        );
    }
    if let Some(wallet) = &preset.wallet {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] exposes a wallet"
        );
        validate_https_urls(
            file,
            &[
                ("wallet.url", wallet.url.as_str(), true),
                ("wallet.checkoutUrl", wallet.checkout_url.as_str(), false),
                ("wallet.savedCardUrl", wallet.saved_card_url.as_str(), false),
            ],
        )?;
    }
    if let Some(billing) = &preset.billing {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] exposes billing"
        );
        validate_https_urls(
            file,
            &[
                ("billing.accountUrl", billing.account_url.as_str(), true),
                ("billing.plansUrl", billing.plans_url.as_str(), false),
                (
                    "billing.checkoutSubscriptionUrl",
                    billing.checkout_subscription_url.as_str(),
                    false,
                ),
                (
                    "billing.changeSubscriptionUrl",
                    billing.change_subscription_url.as_str(),
                    false,
                ),
                (
                    "billing.checkoutTopupUrl",
                    billing.checkout_topup_url.as_str(),
                    false,
                ),
                ("billing.portalUrl", billing.portal_url.as_str(), false),
                (
                    "billing.spendLimitUrl",
                    billing.spend_limit_url.as_str(),
                    false,
                ),
                (
                    "billing.autoReloadUrl",
                    billing.auto_reload_url.as_str(),
                    false,
                ),
                (
                    "billing.autoReloadSetupUrl",
                    billing.auto_reload_setup_url.as_str(),
                    false,
                ),
                (
                    "billing.refundRequestsUrl",
                    billing.refund_requests_url.as_str(),
                    false,
                ),
                ("billing.supportUrl", billing.support_url.as_str(), false),
            ],
        )?;
        if !billing.product.is_empty() {
            ensure!(
                billing.product.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'_'
                    || b == b'-'),
                "presets/{file}.toml: billing.product must be lowercase ASCII letters, digits, '_' or '-'"
            );
        }
    }
    if let Some(team) = &preset.team {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only a preset that signs in through [oauth] exposes a team directory"
        );
        validate_https_urls(file, &[("team.baseUrl", team.base_url.as_str(), true)])?;
    }
    if let Some(ps) = &preset.public_shares {
        ensure!(
            preset.connect == Connect::SignIn && preset.oauth.is_some(),
            "presets/{file}.toml: only an [oauth] sign-in preset exposes public artifact sharing"
        );
        validate_https_urls(
            file,
            &[
                ("publicShares.capabilitiesUrl", &ps.capabilities_url, true),
                ("publicShares.baseUrl", &ps.base_url, true),
                (
                    "publicShares.publicViewOrigin",
                    &ps.public_view_origin,
                    true,
                ),
            ],
        )?;
        for (field, raw) in [
            ("publicShares.capabilitiesUrl", &ps.capabilities_url),
            ("publicShares.baseUrl", &ps.base_url),
        ] {
            let u = reqwest::Url::parse(raw)?;
            ensure!(
                u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none(),
                "presets/{file}.toml: {field} must not include credentials, query, or fragment"
            );
        }
        ensure!(
            valid_http_origin(&ps.public_view_origin)
                && same_origin(&ps.capabilities_url, &ps.base_url)
                && !same_origin(&ps.public_view_origin, &ps.base_url),
            "presets/{file}.toml: invalid publicShares origins"
        );
    }
    for provider in &mut preset.providers {
        provider.preset = preset.id.clone();
    }
    validate(&preset.providers).with_context(|| format!("presets/{file}.toml"))?;
    Ok(preset)
}

/// Parses and merges base presets with extension-module presets (an extension
/// preset with the same `id` overrides the base entry; new `id`s are added).
/// What is left names each key at most once (`distinct_key_prefixes`).
pub fn parse_and_merge_presets(
    base: &[(&str, &str)],
    extras: &[(&str, &str)],
) -> Result<Vec<Preset>> {
    let mut by_id: BTreeMap<String, Preset> = BTreeMap::new();
    for (file, text) in base.iter().chain(extras.iter()) {
        let preset = parse(file, text)?;
        by_id.insert(preset.id.clone(), preset);
    }
    let mut presets: Vec<Preset> = by_id.into_values().collect();
    presets.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
    distinct_key_prefixes(&presets)?;
    Ok(presets)
}

/// Checks that a key names at most one of `presets`: no preset's key prefix
/// (`Preset::key_prefixes`) is another preset's, or the start of one. Checked
/// over the merged presets rather than each file, since an extension's preset
/// may replace a base one or add a vendor.
fn distinct_key_prefixes(presets: &[Preset]) -> Result<()> {
    let prefixes = || {
        presets.iter().flat_map(|preset| {
            let prefixes = preset.key_prefixes.iter();
            prefixes.map(move |prefix| (preset.id.as_str(), prefix.as_str()))
        })
    };
    for (file, prefix) in prefixes() {
        for (other, longer) in prefixes() {
            ensure!(
                file == other || !longer.starts_with(prefix),
                "presets/{file}.toml: keyPrefixes {prefix:?} also starts {longer:?} in presets/{other}.toml, so a key could name both presets"
            );
        }
    }
    Ok(())
}

static PRESETS: LazyLock<Vec<Preset>> = LazyLock::new(|| {
    let extras = crate::modules::registered_presets();
    parse_and_merge_presets(FILES, &extras).expect("a preset compiled into River Pilot parses")
});

/// Every preset, in Settings' order.
pub fn presets() -> &'static [Preset] {
    &PRESETS
}

/// Whether `url` targets a built-in preset's hosted HTTPS service origin
/// (derived from the shipped presets' service endpoints so no host is
/// hard-coded in Rust and third-party user-configured endpoints never receive
/// the client `User-Agent`).
pub(crate) fn is_preset_service_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || parsed.port().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    presets().iter().any(|preset| {
        [
            preset.oauth.as_ref().map(|oauth| oauth.issuer.as_str()),
            preset.offer.as_ref().map(|offer| offer.url.as_str()),
            preset.sharing.as_ref().map(|sharing| sharing.url.as_str()),
            preset.limits.as_ref().map(|limits| limits.url.as_str()),
            preset
                .referral
                .as_ref()
                .map(|referral| referral.url.as_str()),
            preset
                .billing
                .as_ref()
                .map(|billing| billing.account_url.as_str()),
            preset
                .public_shares
                .as_ref()
                .map(|public_shares| public_shares.base_url.as_str()),
            preset
                .public_shares
                .as_ref()
                .map(|public_shares| public_shares.capabilities_url.as_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|candidate| !candidate.is_empty())
        .filter_map(|candidate| reqwest::Url::parse(candidate).ok())
        .any(|preset_url| {
            preset_url.scheme() == "https"
                && preset_url.port().is_none()
                && preset_url.host_str().is_some_and(|preset_host| {
                    host.eq_ignore_ascii_case(preset_host.trim_end_matches('.'))
                })
        })
    })
}

pub fn preset(id: &str) -> Option<&'static Preset> {
    presets().iter().find(|preset| preset.id == id)
}

/// The account to sign in to from a shell on a host with no provider set up:
/// that of the first preset offered at first run that signs in through
/// `[oauth]`, if this build has one.
pub fn first_sign_in() -> Option<&'static str> {
    presets()
        .iter()
        .find(|preset| preset.first_run && preset.oauth.is_some())
        .map(|preset| preset.sign_in.as_str())
}

/// Where an account blocked at `issuer` can appeal, for a preset's own
/// sign-in there as `client_id`. A server may link any refusal to a page that
/// explains it, so only a link to this very page says the account is blocked.
pub(crate) fn appeal_page(issuer: &str, client_id: &str) -> Option<&'static str> {
    presets()
        .iter()
        .find(|preset| {
            preset
                .oauth
                .as_ref()
                .is_some_and(|oauth| oauth.issuer == issuer && oauth.client_id == client_id)
        })
        .map(|preset| preset.appeal_url.as_str())
        .filter(|url| !url.is_empty())
}

/// The providers River Pilot starts with before it knows any account: those of
/// the default presets whose keys the environment sets (`defaults_where`).
pub fn defaults() -> Vec<Provider> {
    defaults_where(|provider| set_up(provider, env_set, |_| false))
}

/// The providers of the default presets, in Settings' order, whose every
/// provider `set_up` says is set up: nothing that still needs a key or a
/// sign-in. Everything else is added in Settings.
pub fn defaults_where(set_up: impl Fn(&Provider) -> bool) -> Vec<Provider> {
    presets()
        .iter()
        .filter(|preset| preset.default && preset.providers.iter().all(&set_up))
        .flat_map(|preset| preset.providers.iter().cloned())
        .collect()
}

/// Whether `provider` can be used without the user doing anything more: a
/// key from an environment variable `env` says is set, an account
/// `signed_in` says is signed in, or any other credential, which the user
/// gave.
pub fn set_up(
    provider: &Provider,
    env: impl Fn(&str) -> bool,
    signed_in: impl Fn(&str) -> bool,
) -> bool {
    match &provider.credential {
        Credential::Env(name) => env(name),
        Credential::Session(account) => signed_in(account),
        Credential::None | Credential::File(_) | Credential::Token(_) => true,
    }
}

/// Whether the environment that launched River Pilot sets `name`, not empty.
pub fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

/// What `provider_presets` answers: each of `presets` as it is written, and
/// `keyInEnvironment` on a key preset whose key `env` says the environment
/// sets (`Preset::key_variable`), so Settings can offer it without asking for
/// one. `env` is asked only whether a variable is set, as `set_up` asks it:
/// the answer says that it is, never what it holds. A preset whose key is
/// not set, or that takes none, has no such field.
pub fn presets_answer(presets: &[Preset], env: impl Fn(&str) -> bool) -> Result<serde_json::Value> {
    let entries = presets.iter().map(|preset| {
        let mut entry = serde_json::to_value(preset)?;
        if preset.key_variable().is_some_and(&env) {
            entry["keyInEnvironment"] = true.into();
        }
        Ok(entry)
    });
    Ok(serde_json::Value::Array(entries.collect::<Result<_>>()?))
}

/// Where a configuration's providers came from, which decides how they are
/// settled against what is set up here (`settle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// Given whole, as a test or a caller builds them: kept as they are.
    #[default]
    Given,
    /// The config file names none: the defaults, worked out afresh.
    Defaults,
    /// The config file's own list: kept as it is.
    Saved,
}

/// Settles a configuration's providers against what is set up here, as
/// `set_up` says. With none saved (`Source::Defaults`) they are the
/// default presets' that are set up, so a ChatGPT account signed in by a
/// build that started everyone with ChatGPT keeps it. A list the file
/// saves, or a caller gives, is kept as it is: nothing tells a row earlier
/// builds saved unasked from one the user added the same way.
pub fn settle(providers: &mut Vec<Provider>, source: Source, set_up: impl Fn(&Provider) -> bool) {
    if source == Source::Defaults {
        *providers = defaults_where(set_up);
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
pub(crate) mod tests;
