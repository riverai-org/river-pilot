//! A sign-in with a code to an account this host is not set up for, but that
//! a preset compiled into River Pilot signs in to: how a server with nothing set
//! up signs in from a shell. The attempt is held in memory alone. The
//! account's settings, its preset's providers and its session are written
//! only once its server has issued the session, so an attempt that is left,
//! refused or cancelled leaves nothing behind.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail, ensure};
use tokio::sync::oneshot;
use tracing::warn;

use super::{
    Attempt, LOGIN_TIMEOUT, Pending, Relayed, Remote, SignIns, Status, Stored, left_out,
    left_out_reason, pasted_answer,
};
use crate::{app::Core, loopback::Callback, provider::Preset};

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

/// Starts a sign-in to `account` with a code, and returns the page to open:
/// its own session's where it is set up here, or else one held in memory for
/// the first of `presets` that signs in to it.
pub(crate) async fn begin_code(core: &Core, presets: &[Preset], account: &str) -> Result<String> {
    let sign_ins = &core.state.sign_ins;
    let unset = match sign_ins.get(account) {
        Ok(session) => {
            make_way(&mut sign_ins.staged.lock(), account)?;
            return session.begin_code().await;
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
    let attempt = Attempt::new(config, metadata, page, state.clone(), true);
    let url = attempt.url()?;
    let (cancel, cancelled) = oneshot::channel();
    let (callback, answer) = oneshot::channel();
    let relay = Relayed {
        state: state.clone(),
        pasted: true,
        callback,
    };
    {
        let mut staged = sign_ins.staged.lock();
        make_way(&mut staged, account)?;
        let stage = Stage::Pending(Pending {
            cancel,
            relay: Some(relay),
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
    let added = crate::linked_sign_in::add(core, account, config.clone(), Some(preset), || {
        sign_ins.claim_staged(account, &attempt.state)
    })
    .await;
    let refused = match (added, sign_ins.get(account)) {
        (Ok(true), Ok(session)) => {
            session.checkpoint("keep:added").await;
            let epoch = sign_ins.staged(account, |staged| match staged.stage {
                Stage::Keeping(epoch) => epoch,
                Stage::Pending(_) | Stage::Ended(_) => None,
            });
            return session.install(config, epoch, stored).await;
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
