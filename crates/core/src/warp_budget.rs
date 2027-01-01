//! A token budget for one warp, set by the user and enforced here
//! rather than asked of the model.
//!
//! Every model call a thread of the warp makes on this host is counted as its
//! usage arrives. The call that reaches the limit stops the warp's working
//! threads, and no thread of the warp sends another (`refusal`, asked before
//! every model call). A call already under way finishes and is counted, so a
//! warp can end slightly over its limit.
//!
//! The budget lives in its own table, which is never replicated: a linked
//! host's copy of the warp carries neither the limit nor the count back.

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    app::Core,
    model::Placement,
    queue::{Delivery, RequestOrigin},
    store::Store,
    warps::Warp,
};

/// The start of the title of the Needs-you card a spent warp shows.
const NOTICE: &str = "Warp budget used up";

/// What a thread the limit stopped is sent once its warp has budget again.
const CONTINUE: &str = "The warp's token budget was raised. Continue from where you stopped.";

/// A warp's limit and what it has used of it, as the windows show it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WarpBudget {
    /// The most tokens the warp's threads may use in all.
    pub limit: u64,
    /// The tokens its model calls have used since the budget was set.
    pub used: u64,
}

impl WarpBudget {
    pub fn spent(self) -> bool {
        self.used >= self.limit
    }
}

/// A count as people read it: 1234567 is 1,234,567.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

impl Store {
    /// Sets the limit of `warp`, keeping what it has used, or with `None`
    /// takes its budget away, the count with it.
    pub(crate) fn set_warp_budget(&mut self, warp: &str, limit: Option<u64>) -> Result<()> {
        let target = self.warp(warp)?;
        if target.shared_host.is_some() {
            bail!("A warp owned by a shared host takes no budget from here");
        }
        let Some(limit) = limit else {
            self.conn
                .execute("DELETE FROM warp_budgets WHERE warp_id=?1", [warp])?;
            return Ok(());
        };
        if limit == 0 {
            bail!("A warp budget must be at least 1 token");
        }
        let limit = i64::try_from(limit).context("That warp budget is too large")?;
        self.conn.execute(
            "INSERT INTO warp_budgets(warp_id,token_limit) VALUES(?1,?2) ON CONFLICT(warp_id) DO UPDATE SET token_limit=excluded.token_limit",
            params![warp, limit],
        )?;
        Ok(())
    }

    /// The warp thread `id` is in and its budget, when that warp has one.
    fn budget_of_thread(&self, id: &str) -> Result<Option<(String, WarpBudget)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT b.warp_id,b.token_limit,b.used FROM threads t JOIN warp_budgets b ON b.warp_id=json_extract(t.body,'$.warp') WHERE t.id=?1",
                [id],
                |row| {
                    Ok((
                        row.get(0)?,
                        WarpBudget {
                            limit: row.get::<_, i64>(1)?.unsigned_abs(),
                            used: row.get::<_, i64>(2)?.unsigned_abs(),
                        },
                    ))
                },
            )
            .optional()?)
    }

    /// Every budget set here, by warp ID.
    pub fn warp_budgets(&self) -> Result<std::collections::BTreeMap<String, WarpBudget>> {
        Ok(self
            .conn
            .prepare_cached("SELECT warp_id,token_limit,used FROM warp_budgets")?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    WarpBudget {
                        limit: row.get::<_, i64>(1)?.unsigned_abs(),
                        used: row.get::<_, i64>(2)?.unsigned_abs(),
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Counts `tokens` against the warp of thread `id`, if it has a budget,
    /// and returns the warp with its new count.
    fn spend_warp_tokens(&mut self, id: &str, tokens: u64) -> Result<Option<(String, WarpBudget)>> {
        let tokens = i64::try_from(tokens).unwrap_or(i64::MAX);
        let counted = self.conn.execute(
            "UPDATE warp_budgets SET used=min(used+?2,9000000000000000) WHERE warp_id=(SELECT json_extract(body,'$.warp') FROM threads WHERE id=?1)",
            params![id, tokens.min(1_000_000_000_000)],
        )?;
        if counted == 0 {
            return Ok(None);
        }
        self.budget_of_thread(id)
    }

    /// Refuses an agent's move of thread `id`'s family to `to` when it would
    /// take a thread out of a warp with a budget: only the user may.
    pub(crate) fn keep_in_budgeted_warp(&self, id: &str, to: Option<&str>) -> Result<()> {
        for member in self.family(id)? {
            if let Some((target, _)) = self.budget_of_thread(&member)?
                && to != Some(target.as_str())
            {
                bail!(
                    "Thread {member} is in a warp with a token budget; only the user can take it out"
                );
            }
        }
        Ok(())
    }

    /// Refuses an agent's removal of `warp` when it has a budget.
    pub(crate) fn keep_budgeted_warp(&self, warp: &str) -> Result<()> {
        if self.warp(warp)?.budget.is_some() {
            bail!("This warp has a token budget; only the user can dissolve it");
        }
        Ok(())
    }

    /// Takes the threads the limit of `warp` stopped, so they are resumed once.
    fn take_budget_stops(&mut self, warp: &str) -> Result<Vec<String>> {
        let stopped: Option<String> = self
            .conn
            .query_row(
                "SELECT stopped FROM warp_budgets WHERE warp_id=?1",
                [warp],
                |row| row.get(0),
            )
            .optional()?;
        self.conn.execute(
            "UPDATE warp_budgets SET stopped='[]' WHERE warp_id=?1",
            [warp],
        )?;
        Ok(match stopped {
            Some(stopped) => serde_json::from_str(&stopped)?,
            None => Vec::new(),
        })
    }

    fn note_budget_stop(&mut self, warp: &str, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE warp_budgets SET stopped=json_insert(stopped,'$[#]',?2) WHERE warp_id=?1 AND NOT EXISTS (SELECT 1 FROM json_each(stopped) WHERE value=?2)",
            params![warp, id],
        )?;
        Ok(())
    }
}

/// Why thread `id` may not send a model call now, when its warp is spent.
pub(crate) fn refusal(core: &Core, id: &str) -> Result<Option<String>> {
    let store = core.state.store.lock();
    let Some((warp, budget)) = store.budget_of_thread(id)?.filter(|(_, b)| b.spent()) else {
        return Ok(None);
    };
    let name = store.warp(&warp)?.name;
    Ok(Some(format!(
        "Warp {name:?} has used {} of its {} token budget. Only the user can raise it, in Edit warp",
        grouped(budget.used),
        grouped(budget.limit)
    )))
}

/// Counts one model call of thread `id`, and stops the warp if that call
/// reached its limit.
pub(crate) fn spend(core: &Core, id: &str, tokens: u64) -> Result<()> {
    let counted = core.state.store.lock().spend_warp_tokens(id, tokens)?;
    let Some((warp, budget)) = counted else {
        return Ok(());
    };
    if budget.spent() {
        // A call under way as the limit was reached lands here again: its
        // thread is stopping or stopped, and the card shows the new count.
        enforce(core, &warp)?;
    }
    announce(core)
}

/// Every warp's budget, by warp ID, for the windows that show them: a warp's
/// row, which they tail, leaves its budget out.
pub const EVENT: &str = "river-pilot-warp-budgets";

pub(crate) fn announce(core: &Core) -> Result<()> {
    let budgets = core.state.store.lock().warp_budgets()?;
    core.emit(EVENT, budgets)
}

fn title(name: &str) -> String {
    format!("{NOTICE}: {name}")
}

/// Takes away the card of each warp that is gone or has no spent budget.
pub(crate) fn withdraw_stale(core: &Core, warps: &[Warp]) {
    let spent: Vec<String> = warps
        .iter()
        .filter(|warp| warp.budget.is_some_and(WarpBudget::spent))
        .map(|warp| title(&warp.name))
        .collect();
    let prefix = title("");
    let stale: Vec<String> = core
        .state
        .notices
        .lock()
        .iter()
        .filter(|notice| notice.title.starts_with(&prefix) && !spent.contains(&notice.title))
        .map(|notice| notice.title.clone())
        .collect();
    for title in stale {
        crate::errors::withdraw(core, &title);
    }
}

/// The user renamed `warp` from `old`: its card, if still shown, follows.
pub(crate) fn renamed(core: &Core, warp: &str, old: &str) -> Result<()> {
    if crate::errors::withdraw(core, &title(old)) {
        enforce(core, warp)?;
    }
    Ok(())
}

/// Shows the card for the spent `warp` and stops its threads that are
/// working. Idle ones need no stop: `refusal` holds their next model call.
fn enforce(core: &Core, warp: &str) -> Result<()> {
    let (target, budget, working) = {
        let mut store = core.state.store.lock();
        let target = store.warp(warp)?;
        let Some(budget) = target.budget.filter(|budget| budget.spent()) else {
            return Ok(());
        };
        let working: Vec<String> = store
            .members_of(&[warp])?
            .into_iter()
            .filter(|thread| {
                store.owns(thread)
                    && thread.placement != Placement::Retired
                    && thread.status.busy()
                    && !thread.queue_paused
            })
            .map(|thread| thread.id)
            .collect();
        for id in &working {
            store.note_budget_stop(warp, id)?;
        }
        (target, budget, working)
    };
    let title = title(&target.name);
    crate::errors::withdraw(core, &title);
    crate::errors::needs_you(
        core,
        &title,
        &format!(
            "{} has used {} of its {} tokens, so its threads are stopped. Raise the budget in Edit warp to let them go on, or leave them stopped.",
            target.name,
            grouped(budget.used),
            grouped(budget.limit)
        ),
    );
    for id in working {
        // Stop waits for the turn to end, and the turn's events, this one
        // among them, are read by the task that is calling.
        let core = core.clone();
        core.runtime().clone().spawn(async move {
            // The user may have raised the budget since, which took this stop
            // off the list: landing now, it would leave the thread stopped.
            if matches!(refusal(&core, &id), Ok(None)) {
                return;
            }
            if let Err(error) = crate::action::stop(&core, &id).await {
                warn!(thread = %id, error = format!("{error:#}"), "stopping a thread of a spent warp");
            }
        });
    }
    Ok(())
}

/// The user set, raised or lowered the budget of `warp`. With room again, the
/// card goes and the threads the limit stopped, if still stopped, go on. When
/// the new limit is already used, the warp stops.
pub(crate) fn changed(core: &Core, warp: &str) -> Result<()> {
    let stopped: Vec<String> = {
        let mut store = core.state.store.lock();
        let target = store.warp(warp)?;
        if target.budget.is_some_and(WarpBudget::spent) {
            drop(store);
            return enforce(core, warp);
        }
        let stopped = store.take_budget_stops(warp)?;
        let stopped = stopped
            .into_iter()
            .filter(|id| {
                store.thread(id).is_ok_and(|thread| {
                    thread.queue_paused
                        && thread.placement != Placement::Retired
                        && thread.warp.as_deref() == Some(warp)
                })
            })
            .collect();
        drop(store);
        crate::errors::withdraw(core, &title(&target.name));
        stopped
    };
    for id in stopped {
        // One thread that will not go on leaves the others to.
        let sent = crate::queue::submit(
            core,
            &id,
            CONTINUE.into(),
            Vec::new(),
            Vec::new(),
            Delivery::Now,
            RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(&id),
        );
        if let Err(error) = sent {
            crate::errors::internal(
                core,
                Some(&id),
                "Going on after the warp's token budget was raised",
                &error,
            );
        }
    }
    Ok(())
}
