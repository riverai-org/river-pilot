//! A sign-in with a code to an account this host is not set up for, but that
//! a preset compiled into River Pilot signs in to: how a server with nothing set
//! up signs in from a shell. The attempt is held in memory alone. The
//! account's settings, its preset's providers and its session are written
//! only once its server has issued the session, so an attempt that is left,
//! refused or cancelled leaves nothing behind.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tracing::warn;

use super::{
    Attempt, Kept, LOGIN_TIMEOUT, Mode, Pending, Relayed, Remote, SignIns, Status, Stored,
    left_out, left_out_reason, pasted_answer,
};
use crate::{
    app::Core,
    config::Config,
    loopback::Callback,
    provider::{Preset, Provider},
    providers::{Asking, on_account},
};

/// The newest attempt for one account.
pub(super) struct Staged {
    /// Names the attempt: its authorization request's `state`.
    state: String,
    /// What messages call it.
    what: String,
    stage: Stage,
}

enum Stage {
    /// Waits for its code, or redeems it (`Pending::relay` taken).
    Pending(Pending),
    /// The server issued its session, and the account is being set up to
    /// keep it, with its session's epoch once it has one
    /// (`SignIns::staged_at`): only a sign-out ends it now.
    Keeping(Option<u64>),
    /// Why it did not finish.
    Ended(String),
}

impl Staged {
    fn pending(&self) -> bool {
        !matches!(self.stage, Stage::Ended(_))
    }

    fn awaits_code(&self) -> bool {
        matches!(&self.stage, Stage::Pending(pending) if pending.awaits_code())
    }
}

/// Saves the change `make` makes of the settings as they are when it is
/// saved, and of what new threads start on without `account` by those very
/// settings (`Catalog::without`). Finding that out asks the providers, so it
/// is found out again if the default, a provider or a saved key changed
/// meanwhile. The settings it was found by, the model, and whether `make`
/// made a change.
async fn change_default(
    core: &Core,
    account: &str,
    mut make: impl FnMut(&Config, Option<&String>, bool) -> Result<Option<Value>>,
) -> Result<(Config, Option<String>, bool)> {
    let catalog = &core.state.catalog;
    let mut config = core.state.config.lock().clone();
    for _ in 0..4 {
        let (model, unset) = catalog.without(&config, account).await;
        let mut changed = None;
        let saved = crate::config::patch_with(core, |current| {
            let mut current = current.clone();
            catalog.accounts.settle(&mut current);
            current.key_generation = core.state.config.lock().key_generation;
            if config.key_generation == current.key_generation
                && config.providers == current.providers
                && config.default_model == current.default_model
            {
                return make(&current, model.as_ref(), unset);
            }
            changed = Some(current);
            Ok(None)
        })
        .await?;
        match changed {
            Some(current) => config = current,
            None => return Ok((config, model, saved)),
        }
    }
    bail!("The model settings kept changing meanwhile. Try again.")
}

/// Saves the change `make` makes for a sign-in to `account` from a shell or
/// by a linked host, which has its session but cannot be used yet, and with
/// it, as the default, the model new threads start on: they stay on it until
/// the person chooses another, since with no window nothing shows which model
/// a new thread is about to use. `make` makes none once the attempt is over.
/// Whether anything was saved.
pub(crate) async fn keep_default(
    core: &Core,
    account: &str,
    make: impl Fn(&Config) -> Result<Option<Value>>,
) -> Result<bool> {
    let (.., saved) = change_default(core, account, |current, model, unset| {
        let Some(mut patch) = make(current)? else {
            return Ok(None);
        };
        // A server's only provider is sent any name, listed or not
        // (`Catalog::route`), so a chosen one stays there, unless it names a
        // provider the sign-in adds.
        let only = || {
            let [only] = current.providers.as_slice() else {
                return None;
            };
            let after: Vec<Provider> =
                serde_json::from_value(patch.get("providers")?.clone()).ok()?;
            let default = &current.default_model;
            let theirs = crate::provider::split(&after, default).is_some();
            let chosen = current.default_model_explicit && !theirs;
            chosen.then(|| format!("{}/{default}", only.id))
        };
        let own = model.filter(|_| !unset).cloned().or_else(only);
        let own = own.filter(|model| *model != current.default_model);
        if let Some(model) = &own {
            patch["defaultModel"] = json!(model);
        }
        // In one step with the settings: an attempt that is over, or one
        // beside this, leaves what this one kept.
        let mut all = core.state.sign_ins.kept.lock();
        match own.filter(|_| !current.default_model_explicit) {
            Some(model) => drop(all.insert(account.to_owned(), (model, false))),
            // Recorded by an attempt that never finished: still to be asked.
            None if all.get(account) == Some(&(current.default_model.clone(), false)) => {}
            None => drop(all.remove(account)),
        }
        Ok((patch != json!({})).then_some(patch))
    })
    .await?;
    Ok(saved)
}

/// Signs out of `account` as a shell asks to, then moves new threads off it
/// (`move_off`): the `model` they start on, if one is known.
pub(crate) async fn sign_out(core: &Core, account: &str) -> Result<Value> {
    let before = core.state.config.lock().clone();
    let (epoch, _) = core.state.sign_ins.get(account)?.sign_out_noting().await?;
    let model = move_off(core, account, &before, epoch)
        .await
        .context("Signed out, but new threads may still be set to a model of this account")?;
    Ok(json!({"model": model}))
}

/// Once `account` is signed out of, which began with the settings `before`
/// and recorded `epoch`, unsets a default model only it serves, so new
/// threads start on another provider's: the one they start on, if one is
/// known. A default that names no provider is only known to be the account's
/// once every other has answered (`Catalog::only_on`), and none has gone
/// since. One set since stays, as does any once the account is signed in
/// again.
pub(crate) async fn move_off(
    core: &Core,
    account: &str,
    before: &Config,
    epoch: u64,
) -> Result<Option<Value>> {
    let session = core.state.sign_ins.get(account)?;
    let mut stuck = false;
    let (config, model, _) = change_default(core, account, |current, model, unset| {
        let same = current.default_model == before.default_model && session.epoch() == epoch;
        let mut all = before.providers.iter();
        let could = model.is_some() && all.all(|provider| current.providers.contains(provider));
        let moves = unset
            && same
            && (on_account(current, &current.default_model, account)
                || (could && core.state.catalog.only_on(current, account)));
        stuck = unset && !moves;
        Ok(moves.then(|| json!({"defaultModel": null})))
    })
    .await?;
    let model = model.filter(|_| !stuck);
    Ok(model.map(|model| named(&config, &model)))
}

/// What `sign-in` says of new threads: the `model` they start on, the one
/// `account` would `offer` them, and whether its newest sign-in with a code
/// `kept` them on a default nobody had chosen. With `model`, only makes that
/// the default.
pub(crate) async fn default_beside(
    core: &Core,
    account: &str,
    model: Option<&Value>,
) -> Result<Value> {
    if let Some(model) = model {
        crate::config::patch(core, json!({"defaultModel": model})).await?;
        return Ok(json!({}));
    }
    let catalog = &core.state.catalog;
    let config = core.state.config.lock().clone();
    let mut theirs = config.clone();
    let on = |provider: &Provider| provider.account() == Some(account);
    theirs.providers.retain(on);
    let offer = Box::pin(catalog.recommended(&theirs, Asking::List));
    let (model, offer) = tokio::join!(catalog.in_use(&config), offer);
    let chosen = || (config.default_model_explicit).then(|| config.default_model.clone());
    let kept = core.state.sign_ins.kept.lock().get(account).cloned();
    Ok(json!({
        "model": model.or_else(chosen).map(|model| named(&config, &model)),
        "offer": offer.map(|model| named(&config, &model)),
        "kept": kept.is_some_and(|(model, _)| model == config.default_model),
    }))
}

/// The model the newest sign-in to `account` kept new threads on, while they
/// are on it, for the linked host that made it: `daemon` is what to run here.
/// It is said where the sign-in finishes, not for good: a restart keeps the
/// model and forgets, by design, that there is news of it (`SignIns::kept`).
pub(crate) fn kept(core: &Core, account: &str, daemon: &str) -> Option<Kept> {
    let config = core.state.config.lock().clone();
    let kept = core.state.sign_ins.kept.lock().get(account).cloned();
    // An account with no provider here has no model to use instead.
    let on = |provider: &Provider| provider.account() == Some(account);
    let instead = config.providers.iter().any(on);
    let (reference, _) = kept.filter(|(it, _)| instead && *it == config.default_model)?;
    let named = named(&config, &reference);
    let shares = |preset: &Preset| preset.sign_in == account && preset.sharing.is_some();
    Some(Kept {
        model: format!(
            "{} ({})",
            named["name"].as_str()?,
            named["provider"].as_str()?
        ),
        command: format!("{daemon} sign-in default {account}"),
        shares: crate::provider::presets().iter().any(shares),
    })
}

/// `reference` by its last part, and the provider it names as Settings calls
/// it.
fn named(config: &Config, reference: &str) -> Value {
    let provider = crate::provider::split(&config.providers, reference).map(|(p, _)| p);
    let leads = crate::provider::group_leads(&config.providers);
    json!({
        "reference": reference,
        "name": reference.rsplit('/').next(),
        "provider": provider.map(|provider| leads[provider.id.as_str()].display_name()),
        "account": provider.and_then(Provider::account),
    })
}

/// Starts a sign-in to `account` with a code, and returns the page to open:
/// its own session's where it is set up here, or else one held in memory for
/// the first of `presets` that signs in to it. New threads stay on the model
/// they start on (`keep_default`), unless a window may be asking: Settings
/// signs in with a code only where the sign-in names its own page, and only
/// a shell says to `keep_default` there.
pub(crate) async fn begin_code(
    core: &Core,
    presets: &[Preset],
    account: &str,
    keep_default: bool,
) -> Result<String> {
    let sign_ins = &core.state.sign_ins;
    let unset = match sign_ins.get(account) {
        Ok(session) => {
            make_way(&mut sign_ins.staged.lock(), account)?;
            let keeps = keep_default || session.config().code_redirect.is_none();
            let keep = keeps.then(|| core.clone());
            return session.start_keeping(Mode::Code, keep).await;
        }
        Err(unset) => unset,
    };
    let preset = presets
        .iter()
        .find(|preset| preset.sign_in == account && preset.oauth.is_some())
        .filter(|_| !sign_ins.left_out.lock().contains_key(account));
    let Some((preset, config)) = preset.and_then(|preset| Some((preset, preset.oauth.clone()?)))
    else {
        return Err(unset);
    };
    if let Some(vendor) = left_out(&config) {
        bail!(left_out_reason(vendor));
    }
    let remote = Remote::new(account, config.clone())?;
    let what = remote.what();
    let metadata = remote.server(&config, &config.issuer, true).await?;
    let page = remote.code_page(&config, &metadata)?;
    let state = crate::loopback::random_secret();
    let attempt = Attempt::new(config, metadata.clone(), page, state.clone(), true);
    let url = attempt.url()?;
    let (cancel, cancelled) = oneshot::channel();
    let (callback, answer) = oneshot::channel();
    let relay = Relayed {
        state: state.clone(),
        pasted: Some(Box::new(metadata)),
        callback,
    };
    {
        let mut staged = sign_ins.staged.lock();
        make_way(&mut staged, account)?;
        let stage = Stage::Pending(Pending {
            cancel,
            relay: Some(relay),
            replacing: false,
        });
        staged.insert(account.to_owned(), Staged { state, what, stage });
    }
    let (core, preset) = (core.clone(), preset.clone());
    tokio::spawn(async move { run(&core, &preset, &remote, &attempt, answer, cancelled).await });
    Ok(url)
}

/// Makes way in `staged` for another try at `account`, as `Session::start`
/// does: one whose code was never pasted, or that has ended, is forgotten,
/// and one that goes on refuses the new one.
fn make_way(staged: &mut BTreeMap<String, Staged>, account: &str) -> Result<()> {
    if let Some(earlier) = staged.get(account) {
        ensure!(
            !earlier.pending() || earlier.awaits_code(),
            "{} is already in progress",
            earlier.what
        );
    }
    staged.remove(account);
    Ok(())
}

/// Waits for `attempt`'s code, redeems it, and keeps the session.
async fn run(
    core: &Core,
    preset: &Preset,
    remote: &Remote,
    attempt: &Attempt,
    answer: oneshot::Receiver<Callback>,
    cancelled: oneshot::Receiver<()>,
) {
    let login = async {
        let callback = answer.await.context("The sign-in ended")?;
        remote.redeem(attempt, &callback).await
    };
    let redeemed = tokio::select! {
        _ = cancelled => return,
        redeemed = tokio::time::timeout(LOGIN_TIMEOUT, login) => redeemed
            .unwrap_or_else(|_| Err(anyhow!("{} timed out. Try again.", remote.what()))),
    };
    let kept = match redeemed {
        Ok(stored) => keep(core, preset, remote, attempt, stored).await,
        Err(error) => Err(error),
    };
    let sign_ins = &core.state.sign_ins;
    {
        let mut staged = sign_ins.staged.lock();
        if let Some(current) = staged
            .get_mut(&remote.account)
            .filter(|current| current.state == attempt.state && current.pending())
        {
            match kept {
                Ok(()) => drop(staged.remove(&remote.account)),
                Err(error) => current.stage = Stage::Ended(format!("{error:#}")),
            }
        }
    }
    // Whoever read the status when the session was kept read that the
    // attempt still went on.
    if let Ok(session) = sign_ins.get(&remote.account) {
        session.changed();
    }
}

/// Sets the account up and keeps `stored` as its session. A session not
/// kept is ended at the server: the account was set up here meanwhile, which
/// changes no file, or was signed out of as it was set up.
async fn keep(
    core: &Core,
    preset: &Preset,
    remote: &Remote,
    attempt: &Attempt,
    stored: Stored,
) -> Result<()> {
    let account = remote.account.as_str();
    let sign_ins = &core.state.sign_ins;
    let config = &attempt.config;
    let added = keep_default(core, account, |current| {
        if current.sign_ins.contains_key(account) || !sign_ins.claim_staged(account, &attempt.state)
        {
            return Ok(None);
        }
        let addition = crate::linked_sign_in::addition_after;
        addition(current, account, config.clone(), Some(preset)).map(Some)
    })
    .await;
    let refused = match (added, sign_ins.get(account)) {
        (Ok(true), Ok(session)) => {
            session.checkpoint("keep:added").await;
            let epoch = sign_ins.staged(account, |staged| match staged.stage {
                Stage::Keeping(epoch) => epoch,
                Stage::Pending(_) | Stage::Ended(_) => None,
            });
            session.install(config, epoch, stored).await?;
            sign_ins.finish_kept(account);
            return Ok(());
        }
        (Ok(false), Ok(_)) => anyhow!(
            "{} was set up on this computer while you were signing in. Start signing in again.",
            remote.label()
        ),
        (Ok(_), Err(error)) | (Err(error), _) => error,
    };
    match sign_ins.get(account) {
        Ok(session) => {
            session.end(config, stored).await;
            session.note(&refused);
        }
        Err(_) => {
            if let Err(error) = remote.revoke(config, &stored).await {
                warn!(%account, error = %format!("{error:#}"), "ending a session nothing keeps failed");
            }
        }
    }
    Err(refused)
}

impl SignIns {
    /// What `read` makes of `account`'s newest attempt here, if it has one.
    fn staged<T>(&self, account: &str, read: impl FnOnce(&mut Staged) -> Option<T>) -> Option<T> {
        self.staged.lock().get_mut(account).and_then(read)
    }

    /// The status of `account`'s attempt here, and whether it is the
    /// account's even where the account is set up: its code was pasted, and
    /// it has not ended.
    pub(super) fn staged_status(&self, account: &str) -> Option<(Status, bool)> {
        self.staged(account, |staged| {
            let status = Status {
                pending: staged.pending(),
                awaiting_code: staged.awaits_code(),
                error: match &staged.stage {
                    Stage::Ended(error) => Some(error.clone()),
                    Stage::Pending(_) | Stage::Keeping(_) => None,
                },
                ..Status::default()
            };
            let decides = status.pending && !status.awaiting_code;
            Some((status, decides))
        })
    }

    /// A sign-in to `account` has its session saved: the default it kept is
    /// the person's to answer for now, and the next one takes it for theirs.
    pub(crate) fn finish_kept(&self, account: &str) {
        if let Some((_, finished)) = self.kept.lock().get_mut(account) {
            *finished = true;
        }
    }

    /// What messages call `account`'s attempt here, while it goes on.
    pub fn signing_in(&self, account: &str) -> Option<String> {
        self.staged(account, |staged| {
            staged.pending().then(|| staged.what.clone())
        })
    }

    /// Finishes the sign-in with a code `account` waits for with what the
    /// server's page showed (`pasted_answer`): the attempt here it is of, or
    /// the account's own session's.
    pub fn finish_code(&self, account: &str, pasted: &str) -> Result<()> {
        let (state, callback) = pasted_answer(pasted)?;
        let session = self.get(account);
        let here = self.staged(account, |staged| {
            let mine = staged.state == state || session.is_err();
            mine.then(|| {
                let pending = match &mut staged.stage {
                    Stage::Pending(pending) => Some(pending),
                    Stage::Keeping(_) => None,
                    Stage::Ended(error) => bail!("{error}"),
                };
                Pending::deliver(pending, &staged.what, state, true, callback.clone())
            })
        });
        if let Some(delivered) = here {
            return delivered;
        }
        session
            .map_err(|_| {
                anyhow!(
                    "This sign-in is no longer waiting for a code here. Start signing in again."
                )
            })?
            .deliver(state, true, callback)
    }

    /// Cancels `account`'s sign-in in progress: only the attempt `state`,
    /// if one is named, so a shell left open cannot end a newer one. One
    /// named that is no longer here is no error.
    pub fn cancel(&self, account: &str, state: Option<&str>) -> Result<()> {
        let cancelled = self.staged(account, |staged| {
            // Dropping the attempt's `Pending` ends it.
            let cancelled = Stage::Ended(format!("{} was cancelled.", staged.what));
            let named = state.is_none_or(|state| staged.state == state);
            (named && matches!(staged.stage, Stage::Pending(_))).then(|| staged.stage = cancelled)
        });
        match self.get(account) {
            Ok(session) => session.cancel_attempt(state),
            Err(error) if cancelled.is_none() && state.is_none() => return Err(error),
            Err(_) => {}
        }
        Ok(())
    }

    /// Whether the attempt `state` may set `account` up now: it was not
    /// cancelled, and from here on cannot be.
    fn claim_staged(&self, account: &str, state: &str) -> bool {
        self.staged(account, |staged| {
            let mine = staged.state == state && matches!(staged.stage, Stage::Pending(_));
            mine.then(|| staged.stage = Stage::Keeping(None))
        })
        .is_some()
    }

    /// `account`'s session starts at `epoch`, before anyone can sign out of
    /// it: what an attempt that is setting it up keeps its session under. A
    /// later epoch is a change since, which the attempt must lose to.
    pub(super) fn staged_at(&self, account: &str, epoch: u64) {
        self.staged(account, |staged| match &mut staged.stage {
            Stage::Keeping(at) => Some(*at.get_or_insert(epoch)),
            Stage::Pending(_) | Stage::Ended(_) => None,
        });
    }
}

#[cfg(test)]
#[path = "staged_tests.rs"]
mod tests;
