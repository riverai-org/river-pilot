//! Optional, user-controlled per-warp token budgets (local pre-call wait gate).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use river_pilot_harness::responses::Usage;
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::{
    app::Core,
    errors::Notice,
    model::{Placement, Thread},
    store::Store,
    warps::{Warp, WarpOp},
};

pub const MIN_WARP_BUDGET_TOKENS: u64 = 1;
pub const MAX_WARP_BUDGET_TOKENS: u64 = 1_000_000_000_000;
pub const WARP_BUDGETS_EVENT: &str = "river-pilot-warp-budgets";
pub(crate) const ERR_ONE_COMPUTER: &str = "Token budgets apply to one computer at a time.";
pub(crate) const ERR_BUDGET_REACHED: &str = "Warp token budget reached.";
pub(crate) const ERR_LINKED_HOST: &str =
    "Token budgets aren't available yet on computers linked to other computers.";
pub(crate) const ERR_REMOVE_BUDGETS_TO_LINK: &str = "Remove warp token budgets on this computer before linking another computer. Budgets across linked computers are coming soon.";
const ERR_LEAVE: &str = "Only the user can move threads out of a warp that has a token budget.";
const SELECT_ONE: &str = "SELECT warp_id,limit_tokens,used_tokens,spent_at,updated_at FROM warp_budgets WHERE warp_id=?1";
const SELECT_ALL: &str =
    "SELECT warp_id,limit_tokens,used_tokens,spent_at,updated_at FROM warp_budgets ORDER BY rowid";
const UPSERT_SQL: &str = "INSERT INTO warp_budgets(warp_id,limit_tokens,used_tokens,spent_at,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(warp_id) DO UPDATE SET limit_tokens=excluded.limit_tokens,used_tokens=excluded.used_tokens,spent_at=excluded.spent_at,updated_at=excluded.updated_at";
const ADD_SQL: &str = "UPDATE warp_budgets SET used_tokens=CASE WHEN used_tokens>=?2-?3 THEN ?2 ELSE used_tokens+?3 END, spent_at=coalesce(spent_at,CASE WHEN (CASE WHEN used_tokens>=?2-?3 THEN ?2 ELSE used_tokens+?3 END)>=limit_tokens THEN ?4 ELSE NULL END), updated_at=?4 WHERE warp_id=?1 RETURNING warp_id,limit_tokens,used_tokens,spent_at,updated_at";
const STAMP_SQL: &str =
    "UPDATE warp_budgets SET spent_at=coalesce(spent_at,?2),updated_at=?2 WHERE warp_id=?1";

pub static EXHAUSTIONS: AtomicU64 = AtomicU64::new(0);
pub static CALLS_REFUSED: AtomicU64 = AtomicU64::new(0);
pub static WAITERS_ENTERED: AtomicU64 = AtomicU64::new(0);
pub static WAITERS_RELEASED: AtomicU64 = AtomicU64::new(0);
pub static AGENT_ESCAPES_BLOCKED: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct WaitGates(Mutex<HashMap<String, watch::Sender<u64>>>);

impl WaitGates {
    pub(crate) fn subscribe(&self, wid: &str) -> watch::Receiver<u64> {
        self.0
            .lock()
            .entry(wid.to_owned())
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }
    pub(crate) fn wake(&self, wid: &str, remove: bool) {
        let mut g = self.0.lock();
        if let Some(tx) = if remove {
            g.remove(wid)
        } else {
            g.get(wid).cloned()
        } {
            tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WarpBudget {
    pub warp_id: String,
    pub host: String,
    pub limit_tokens: u64,
    pub used_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent_at: Option<String>,
    pub updated_at: String,
}

impl WarpBudget {
    pub fn is_spent(&self) -> bool {
        self.spent_at.is_some() || self.used_tokens >= self.limit_tokens
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WarpBudgetPatch {
    Set {
        #[serde(rename = "limitTokens")]
        limit_tokens: u64,
        #[serde(default, rename = "resetUsed")]
        reset_used: bool,
    },
    Clear,
}

/// Raw total tokens (`input_tokens + output_tokens`, fallback `total_tokens`), matching Analytics "By warp".
pub(crate) fn counted_tokens(u: &Usage) -> u64 {
    let sum = u.input_tokens.saturating_add(u.output_tokens);
    if sum > 0 { sum } else { u.total_tokens }
}

pub fn validate_limit(limit: u64) -> Result<()> {
    let ok = (MIN_WARP_BUDGET_TOKENS..=MAX_WARP_BUDGET_TOKENS).contains(&limit);
    let m = "Enter a whole number of tokens between 1 and 1,000,000,000,000, or leave blank for no limit.";
    ensure!(ok, "{m}");
    Ok(())
}

pub(crate) fn format_tokens(v: u64) -> String {
    let f = v as f64;
    for (u, d) in [('B', 1e9), ('M', 1e6), ('k', 1e3)] {
        if f >= d {
            let s = f / d;
            return if s < 10.0 {
                format!("{s:.2}{u}")
            } else if s < 100.0 {
                format!("{s:.1}{u}")
            } else {
                format!("{s:.0}{u}")
            };
        }
    }
    v.to_string()
}

pub(crate) fn spent_budget_notice(w: &Warp, b: &WarpBudget) -> Notice {
    let (u, l) = (format_tokens(b.used_tokens), format_tokens(b.limit_tokens));
    let body = format!(
        "{} used {u} of its {l} token budget, so its threads are waiting before their next model call. Raise, reset, or clear the warp's token budget to continue.",
        w.name
    );
    let mut n = Notice::new(&format!("Token budget reached: {}", w.name), &body);
    n.edit_warp = Some(w.id.clone());
    n
}

/// Reconciles `wid`'s Needs-you card from current SQLite state under
/// `warp_budgets_publisher`, eliminating show-vs-withdraw races across
/// concurrent exhaustions and budget mutations.
pub(crate) fn sync_budget_notice(core: &Core, wid: &str) {
    let _pub = core.state.warp_budgets_publisher.lock();
    let desired = {
        let st = core.state.store.lock();
        match st.warp_budget(wid).ok().flatten() {
            Some(b) if b.is_spent() => st.warp(wid).ok().map(|w| spent_budget_notice(&w, &b)),
            _ => None,
        }
    };
    match desired {
        Some(notice) => crate::errors::show(core, notice),
        None => crate::errors::withdraw_warp_budget(core, wid),
    }
}

pub(crate) fn has_active_budgets(core: &Core) -> bool {
    core.state.active_warp_budgets.load(Ordering::Acquire) > 0
}

pub(crate) fn sync_active_count(core: &Core, st: &Store) {
    if let Ok(rows) = st.warp_budgets() {
        let n = rows.len();
        core.state.active_warp_budgets.store(n, Ordering::Release);
        core.state.peers.set_has_budgets(n > 0);
    }
}

/// Cleans up `warp_budgets` rows whose warp was implicitly deleted (such as
/// when moving or purging the last member empties the warp).
pub(crate) fn reconcile_orphaned(core: &Core) {
    if !has_active_budgets(core) {
        return;
    }
    let orphaned: Vec<String> = {
        let st = core.state.store.lock();
        let Ok(mut stmt) = st.conn.prepare(
            "DELETE FROM warp_budgets WHERE warp_id NOT IN (SELECT id FROM warps) RETURNING warp_id",
        ) else {
            return;
        };
        stmt.query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(std::result::Result::ok).collect())
            .unwrap_or_default()
    };
    finish_dissolve(core, &orphaned);
}

pub(crate) fn emit_budgets(core: &Core) {
    let _pub = core.state.warp_budgets_publisher.lock();
    let Ok(budgets) = core.state.store.lock().warp_budgets() else {
        return;
    };
    if let Err(err) = core.emit(WARP_BUDGETS_EVENT, &budgets) {
        warn!(error = format!("{err:#}"), "emitting warp budgets");
    }
}

fn read_row(host: &str, r: &rusqlite::Row<'_>) -> rusqlite::Result<WarpBudget> {
    Ok(WarpBudget {
        warp_id: r.get(0)?,
        host: host.to_owned(),
        limit_tokens: r.get::<_, i64>(1)?.max(0) as u64,
        used_tokens: r.get::<_, i64>(2)?.max(0) as u64,
        spent_at: r.get(3)?,
        updated_at: r.get(4)?,
    })
}

impl Store {
    pub fn warp_budget(&self, wid: &str) -> Result<Option<WarpBudget>> {
        let mut s = self.conn.prepare_cached(SELECT_ONE)?;
        s.query_row([wid], |r| read_row(&self.host, r))
            .optional()
            .context("reading warp token budget")
    }

    pub fn warp_budgets(&self) -> Result<Vec<WarpBudget>> {
        let mut s = self.conn.prepare_cached(SELECT_ALL)?;
        let rows = s.query_map([], |r| read_row(&self.host, r))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("listing warp token budgets")
    }

    pub fn warp_budget_for_thread(&self, tid: &str) -> Result<Option<WarpBudget>> {
        match self.find_thread(tid)?.and_then(|t| t.warp) {
            Some(wid) => self.warp_budget(&wid),
            None => Ok(None),
        }
    }

    pub fn warp_budget_spent_for_thread(&self, tid: &str) -> Result<Option<String>> {
        Ok(self
            .warp_budget_for_thread(tid)?
            .filter(WarpBudget::is_spent)
            .map(|b| b.warp_id))
    }

    fn stamp_spent(&self, b: &mut WarpBudget, now: &str) -> Result<()> {
        self.conn.execute(STAMP_SQL, params![&b.warp_id, now])?;
        b.spent_at = Some(now.to_owned());
        Ok(())
    }

    pub(crate) fn require_local_only_warp(&self, wid: &str) -> Result<()> {
        ensure!(
            self.warp(wid)?.shared_host.is_none(),
            "{ERR_ONE_COMPUTER} This warp belongs to a shared host."
        );
        let remote = self
            .members_of(&[wid])?
            .into_iter()
            .any(|t| !t.deleted && t.placement != Placement::Retired && t.host != self.host);
        ensure!(
            !remote,
            "{ERR_ONE_COMPUTER} This warp has active threads on another computer."
        );
        Ok(())
    }

    pub(crate) fn set_warp_budget_in(
        &mut self,
        wid: &str,
        limit: u64,
        reset: bool,
    ) -> Result<(WarpBudget, bool)> {
        validate_limit(limit)?;
        self.require_local_only_warp(wid)?;
        let now = crate::store::utc_now();
        self.atomically("set_warp_budget", |s| {
            let prev = s.warp_budget(wid)?;
            let was_spent = prev.as_ref().is_some_and(WarpBudget::is_spent);
            let used = if reset {
                0
            } else {
                prev.as_ref().map_or(0, |b| b.used_tokens)
            };
            let prev_at = prev.as_ref().and_then(|b| b.spent_at.clone());
            let spent = (used >= limit).then(|| prev_at.unwrap_or_else(|| now.clone()));
            s.conn.execute(
                UPSERT_SQL,
                params![wid, limit as i64, used as i64, spent, &now],
            )?;
            let b = s.warp_budget(wid)?.context("warp token budget missing")?;
            let newly = !was_spent && b.is_spent();
            Ok((b, newly))
        })
    }

    pub(crate) fn add_warp_budget_usage(
        &mut self,
        tid: &str,
        raw: u64,
    ) -> Result<Option<(WarpBudget, bool)>> {
        let Some(wid) = self.find_thread(tid)?.and_then(|t| t.warp) else {
            return Ok(None);
        };
        let (delta, max, now) = (
            raw.min(MAX_WARP_BUDGET_TOKENS) as i64,
            MAX_WARP_BUDGET_TOKENS as i64,
            crate::store::utc_now(),
        );
        self.atomically("add_warp_budget_usage", |s| {
            let Some(prev) = s.warp_budget(&wid)? else {
                return Ok(None);
            };
            let was_spent = prev.spent_at.is_some();
            let mut q = s.conn.prepare_cached(ADD_SQL)?;
            let b = q
                .query_row(params![&wid, max, delta, &now], |r| read_row(&s.host, r))
                .optional()?;
            Ok(b.map(|b| {
                let newly = !was_spent && b.spent_at.is_some();
                (b, newly)
            }))
        })
    }
}

fn deny(op: &str, caller: &str, msg: &str) -> Result<()> {
    AGENT_ESCAPES_BLOCKED.fetch_add(1, Ordering::Relaxed);
    debug!(op, caller, "blocked agent escape from budgeted warp");
    bail!("{msg}");
}

fn check_agent_move(
    st: &Store,
    op: &str,
    caller: &str,
    fam: impl IntoIterator<Item = String>,
    dst: Option<&str>,
) -> Result<()> {
    let dst_budgeted = dst.is_some_and(|w| st.warp_budget(w).ok().flatten().is_some());
    for mid in fam {
        let Some(t) = st.find_thread(&mid)? else {
            continue;
        };
        if t.warp.as_deref() != dst
            && t.warp
                .as_deref()
                .is_some_and(|w| st.warp_budget(w).ok().flatten().is_some())
        {
            deny(op, caller, ERR_LEAVE)?;
        }
        if dst_budgeted && t.placement != Placement::Retired && t.host != st.host {
            bail!(
                "{ERR_ONE_COMPUTER} Threads from another computer cannot join a warp with a local token budget."
            );
        }
    }
    Ok(())
}

/// Store-level guard for `workflow::create_thread`: revalidates under
/// `store.lock()` that an agent in a budgeted warp cannot spawn into another
/// warp even if the budget was enabled while async spawn setup ran.
pub(crate) fn check_spawn_destination(
    st: &Store,
    creator: &Thread,
    dst: Option<&str>,
) -> Result<()> {
    if let Some(cw) = creator.warp.as_deref()
        && st.warp_budget(cw)?.is_some()
        && dst != Some(cw)
    {
        deny(
            "spawn_cross_warp",
            &creator.id,
            "Threads in a warp with a token budget can only spawn inside that warp.",
        )?;
    }
    Ok(())
}

/// Store-level guard for `Store::delete_warp`: enforces under `store.lock()`
/// that a non-human actor cannot dissolve a locally budgeted warp even if the
/// budget was activated concurrently before `delete_warp` acquired the lock.
pub(crate) fn check_warp_delete(st: &Store, wid: &str) -> Result<()> {
    let kind: String = st.conn.query_row(
        "SELECT kind FROM journal_actor WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    if kind != "human" && st.warp_budget(wid)?.is_some() {
        deny(
            "dissolve",
            "",
            "Only the user can dissolve a warp that has a token budget.",
        )?;
    }
    Ok(())
}

/// Store-level guard for `Store::set_thread_warp`.
pub(crate) fn check_warp_move(
    st: &Store,
    all: &[Thread],
    fam: &HashSet<String>,
    wid: Option<&str>,
) -> Result<()> {
    let kind: String = st.conn.query_row(
        "SELECT kind FROM journal_actor WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    if kind != "human" {
        check_agent_move(st, "move_out", "", fam.iter().cloned(), wid)?;
    }
    if wid.is_some_and(|d| st.warp_budget(d).ok().flatten().is_some()) {
        let remote = all
            .iter()
            .any(|m| fam.contains(&m.id) && m.placement != Placement::Retired && m.host != st.host);
        let msg = format!(
            "{ERR_ONE_COMPUTER} Threads from another computer cannot join a warp with a local token budget."
        );
        ensure!(!remote, "{msg}");
    }
    Ok(())
}

/// Enforces agent warp-tool restrictions BEFORE `assign_and_raise` and `foreign_target`.
pub(crate) fn check_agent_warp_op(
    core: &Core,
    caller: &str,
    op: &WarpOp,
    from_peer: bool,
) -> Result<()> {
    if !has_active_budgets(core) {
        return Ok(());
    }
    let st = core.state.store.lock();
    let res = |w: Option<&str>| w.and_then(|w| st.resolve_warp(w).ok()).map(|w| w.id);
    let has = |w: Option<&str>| w.is_some_and(|w| st.warp_budget(w).ok().flatten().is_some());
    match op {
        WarpOp::Spawn {
            host,
            warp,
            new_warp,
            ..
        } => {
            let (cw, tw) = (
                st.find_thread(caller)?.and_then(|t| t.warp),
                res(warp.as_deref()),
            );
            let remote = host
                .as_deref()
                .is_some_and(|h| !h.trim().is_empty() && h != core.state.host);
            let (cb, tb) = (has(cw.as_deref()), has(tw.as_deref()));
            if remote && (cb || tb) {
                deny(
                    "spawn_remote",
                    caller,
                    "Cannot spawn a thread on another computer from or into a warp with a token budget.",
                )?;
            }
            if !remote && cb && (new_warp.is_some() || (tw.is_some() && tw != cw)) {
                deny(
                    "spawn_cross_warp",
                    caller,
                    "Cannot spawn a thread into another warp from inside a warp with a token budget.",
                )?;
            }
            if let Some(wid) = tw.as_deref().or(cw.as_deref()) {
                if from_peer && has(Some(wid)) {
                    deny(
                        "spawn_from_peer",
                        caller,
                        "Token budgets apply to one computer at a time. Cannot spawn a remote thread into a budgeted warp.",
                    )?;
                }
                ensure!(
                    !st.warp_budget(wid)?.is_some_and(|b| b.is_spent()),
                    "This warp's token budget has been reached."
                );
            }
        }
        WarpOp::Assign { thread, warp, .. } => {
            let (dst, id) = (res(warp.as_deref()), thread.as_deref().unwrap_or(caller));
            check_agent_move(
                &st,
                "assign_out",
                caller,
                st.family(id).unwrap_or_default(),
                dst.as_deref(),
            )?;
        }
        WarpOp::Act { thread, action, .. }
            if action["action"] == "move_thread" && action.get("warp").is_some() =>
        {
            let dst = res(action["warp"].as_str());
            check_agent_move(
                &st,
                "act_move_out",
                caller,
                st.family(thread).unwrap_or_default(),
                dst.as_deref(),
            )?;
        }
        WarpOp::Dissolve { warp } if has(res(Some(warp)).as_deref()) => {
            deny(
                "dissolve",
                caller,
                "Only the user can dissolve a warp that has a token budget.",
            )?;
        }
        _ => {}
    }
    Ok(())
}

struct WaitGuard<'a>(&'a Core, &'a str);
impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        self.0.state.agent.leave_budget_park(self.1);
        crate::keep_awake::refresh(self.0);
    }
}

/// Authoritative pre-call gate at the top of `RoutedClient::stream`.
/// Parked threads remain `Status::Running` (desktop derives "Waiting for token
/// budget" from `thread.status == "running"` + spent `warpBudgets`), while
/// `WaitGuard` keeps `keep_awake` best-effort excluded while parked.
pub(crate) async fn wait_for_budget(core: &Core, tid: &str, background: bool) -> Result<()> {
    if !has_active_budgets(core) {
        return Ok(());
    }
    let (mut guard, mut noted): (Option<WaitGuard<'_>>, bool) = (None, false);
    loop {
        let spent = {
            let st = core.state.store.lock();
            match st.warp_budget_for_thread(tid)?.filter(WarpBudget::is_spent) {
                Some(mut b) => {
                    let newly = b.spent_at.is_none();
                    if newly {
                        st.stamp_spent(&mut b, &crate::store::utc_now())?;
                    }
                    Some((b, newly))
                }
                None => None,
            }
        };
        let Some((b, newly)) = spent else {
            if guard.take().is_some() {
                WAITERS_RELEASED.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(());
        };
        if !std::mem::replace(&mut noted, true) {
            CALLS_REFUSED.fetch_add(1, Ordering::Relaxed);
        }
        if newly {
            EXHAUSTIONS.fetch_add(1, Ordering::Relaxed);
            info!(warp_id = %b.warp_id, used = b.used_tokens, limit = b.limit_tokens, "warp token budget reached");
            sync_budget_notice(core, &b.warp_id);
            emit_budgets(core);
        }
        ensure!(!background, "Warp token budget reached.");
        let mut rx = core.state.warp_budget_waits.subscribe(&b.warp_id);
        let current = core.state.store.lock().warp_budget_spent_for_thread(tid)?;
        if current.as_deref() != Some(b.warp_id.as_str()) {
            continue;
        }
        if guard.is_none() {
            core.state.agent.enter_budget_park(tid);
            crate::keep_awake::refresh(core);
            WAITERS_ENTERED.fetch_add(1, Ordering::Relaxed);
            guard = Some(WaitGuard(core, tid));
        }
        let _ = rx.changed().await;
    }
}

pub(crate) fn record_model_usage(core: &Core, tid: &str, usage: &Usage) {
    if !has_active_budgets(core) {
        return;
    }
    let rec = {
        let mut st = core.state.store.lock();
        match st.add_warp_budget_usage(tid, counted_tokens(usage)) {
            Ok(Some((b, newly))) => Some((b, newly)),
            Ok(None) => None,
            Err(err) => {
                warn!(
                    tid,
                    error = format!("{err:#}"),
                    "recording warp token budget usage"
                );
                None
            }
        }
    };
    if let Some((b, newly)) = rec {
        emit_budgets(core);
        if newly {
            EXHAUSTIONS.fetch_add(1, Ordering::Relaxed);
            info!(warp_id = %b.warp_id, used = b.used_tokens, limit = b.limit_tokens, "warp token budget reached");
            sync_budget_notice(core, &b.warp_id);
        }
    }
}

pub(crate) enum PatchOutcome {
    Set {
        budget: WarpBudget,
        newly_spent: bool,
    },
    Cleared(Vec<String>),
}

/// Applies `patch` inside the caller's transaction. Does NOT mutate in-memory
/// `active_warp_budgets` — call `finish_patch` only AFTER the transaction commits.
/// When `has_activation_guard` is `false` (peers are linked), creating or
/// raising/resetting a budget (including reactivating one cleared concurrently)
/// is refused atomically under `store.lock()`.
pub(crate) fn apply_patch_in(
    st: &mut Store,
    wid: &str,
    patch: WarpBudgetPatch,
    has_activation_guard: bool,
) -> Result<PatchOutcome> {
    match patch {
        WarpBudgetPatch::Set {
            limit_tokens,
            reset_used,
        } => {
            if !has_activation_guard {
                let existing = st.warp_budget(wid)?;
                let raising = existing
                    .as_ref()
                    .is_none_or(|b| reset_used || limit_tokens > b.limit_tokens);
                ensure!(!raising, "{ERR_LINKED_HOST}");
            }
            let (budget, newly_spent) = st.set_warp_budget_in(wid, limit_tokens, reset_used)?;
            Ok(PatchOutcome::Set {
                budget,
                newly_spent,
            })
        }
        WarpBudgetPatch::Clear => Ok(PatchOutcome::Cleared(clear_dissolved_in(
            st,
            &[wid.to_owned()],
        ))),
    }
}

pub(crate) fn finish_patch(core: &Core, wid: &str, outcome: PatchOutcome) {
    sync_active_count(core, &core.state.store.lock());
    match outcome {
        PatchOutcome::Set {
            budget,
            newly_spent,
        } => {
            if newly_spent {
                EXHAUSTIONS.fetch_add(1, Ordering::Relaxed);
                info!(warp_id = %budget.warp_id, used = budget.used_tokens, limit = budget.limit_tokens, "warp token budget reached");
            }
            sync_budget_notice(core, wid);
            if !budget.is_spent() {
                core.state.warp_budget_waits.wake(wid, false);
            }
            emit_budgets(core);
        }
        PatchOutcome::Cleared(cleared) => finish_dissolve(core, &cleared),
    }
}

pub(crate) fn clear_dissolved_in(st: &mut Store, wids: &[String]) -> Vec<String> {
    let mut cleared = Vec::new();
    for w in wids {
        if st
            .conn
            .execute("DELETE FROM warp_budgets WHERE warp_id=?1", [w])
            .unwrap_or(0)
            > 0
        {
            cleared.push(w.clone());
        }
    }
    cleared
}

pub(crate) fn finish_dissolve(core: &Core, wids: &[String]) {
    if wids.is_empty() {
        return;
    }
    sync_active_count(core, &core.state.store.lock());
    for wid in wids {
        sync_budget_notice(core, wid);
        core.state.warp_budget_waits.wake(wid, true);
    }
    emit_budgets(core);
}

pub(crate) fn reconcile_startup(core: &Core) -> Result<()> {
    let (spent_ids, orphaned): (Vec<String>, Vec<String>) = {
        let st = core.state.store.lock();
        let orphaned = st
            .conn
            .prepare("DELETE FROM warp_budgets WHERE warp_id NOT IN (SELECT id FROM warps) RETURNING warp_id")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        sync_active_count(core, &st);
        let now = crate::store::utc_now();
        let mut out = Vec::new();
        for mut b in st.warp_budgets()? {
            if !b.is_spent() {
                continue;
            }
            if b.spent_at.is_none() {
                st.stamp_spent(&mut b, &now)?;
            }
            out.push(b.warp_id);
        }
        (out, orphaned)
    };
    if !orphaned.is_empty() {
        finish_dissolve(core, &orphaned);
    }
    for wid in spent_ids {
        sync_budget_notice(core, &wid);
    }
    Ok(())
}
