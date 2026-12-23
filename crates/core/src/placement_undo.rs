//! User-initiated sidebar moves. The owner stores one inverse per gesture in
//! the same transaction as the move. Nothing irreversible (not even answering
//! a pending question) happens until expiry or explicit deletion. Each
//! claims its work in the transaction that consumes the inverse.

use std::collections::{BTreeSet, HashSet};

use anyhow::{Context, Result, ensure};
use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::Core,
    delegation::{PeerEvent, PeerKind},
    journal::JournalActor,
    model::{
        ApprovalRule, Delegation, Nudge, Persistence, Placement, Status, Thread, ThreadReminder,
        ThreadSleep, WaitingFor,
    },
    store::Store,
};

pub(crate) const UNDO_WINDOW_SECS: i64 = 300;

/// Older owners cannot settle suspended questions and requests. A superseded
/// move still needs settlement, so check the deferrals, not the Undo deadline.
pub(crate) fn fence(conn: &Connection) -> Result<i64> {
    // Migration can check a database before this table exists.
    let initialized: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='deferred_retirements')",
        [], |row| row.get(0),
    )?;
    let pending = initialized
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM deferred_retirements)",
            [],
            |row| row.get(0),
        )?;
    Ok(if pending { 7 } else { 2 })
}

#[derive(Deserialize, Serialize)]
struct Move {
    from: Placement,
    to: Placement,
    before: Option<String>,
    after: Option<String>,
    index: usize,
    detached_parent: Option<String>,
    members: Vec<Member>,
}

// Only the fields the move can change. In particular, never overwrite newer
// drafts, titles, navigation, work or warp edits with a saved Thread.
#[derive(Deserialize, Serialize)]
struct Member {
    id: String,
    placement: Placement,
    position: i64,
    retire_on_idle: bool,
    retired: Option<Retirement>,
}

#[derive(Deserialize, Serialize)]
struct Retirement {
    last_used_at: String,
    retired_at: String,
    status: Status,
    sleep: Option<ThreadSleep>,
    reminder: Option<ThreadReminder>,
    persistent: Option<Persistence>,
    nudge: Option<Nudge>,
    waiting_for: Option<WaitingFor>,
    allowed: Vec<ApprovalRule>,
}

impl Store {
    pub(crate) fn has_pending_placement_undo(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM placement_undos WHERE thread_id=?1) OR EXISTS(SELECT 1 FROM deferred_retirements WHERE thread_id=?1)",
            [id], |row| row.get(0),
        )?)
    }

    pub(crate) fn has_deferred_retirement(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM deferred_retirements WHERE thread_id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    /// An explicit cancellation also applies to state hidden by retirement.
    pub(crate) fn revoke_placement_undo_grant(&self, id: &str, rule: ApprovalRule) -> Result<()> {
        self.edit_retirement(id, |r| r.allowed.retain(|held| *held != rule))
    }

    pub(crate) fn cancel_suspended_sleep(&self, id: &str) -> Result<()> {
        self.edit_retirement(id, |r| {
            r.sleep = None;
            r.reminder = None;
        })
    }

    pub(crate) fn cancel_suspended_persistence(&self, id: &str) -> Result<()> {
        self.edit_retirement(id, |r| {
            r.persistent = None;
            r.reminder = None;
            r.sleep = r.sleep.take().filter(|sleep| !sleep.tick);
        })
    }

    fn edit_retirement(&self, id: &str, edit: impl Fn(&mut Retirement)) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT token,body FROM placement_undos JOIN deferred_retirements USING(token) WHERE deferred_retirements.thread_id=?1",
        )?;
        let rows = stmt
            .query_map([id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (token, body) in rows {
            let mut saved: Move = serde_json::from_str(&body)?;
            for member in &mut saved.members {
                if member.id == id
                    && let Some(retired) = &mut member.retired
                {
                    edit(retired);
                }
            }
            self.conn.execute(
                "UPDATE placement_undos SET body=?2 WHERE token=?1",
                params![token, serde_json::to_string(&saved)?],
            )?;
        }
        Ok(())
    }
}

// A pre-Undo owner can open a store with Backlog moves. It journals changes
// but cannot invalidate tokens, even if it moves a thread away and back.
// Check only the affected threads' journal tails before accepting new moves.
pub(crate) fn invalidate_legacy_moves(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT u.thread_id FROM placement_undos u
         WHERE u.expires_at!='' AND json_extract(u.body,'$.to')='backlog'
           AND EXISTS(SELECT 1 FROM journal j INDEXED BY journal_thread
                      WHERE j.thread_id=u.thread_id AND j.id>u.journal_id
                        AND j.kind='settings' AND json_type(j.data,'$.placement') IS NOT NULL)",
    )?;
    let ids = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for id in ids {
        invalidate_conn(conn, &id)?;
    }
    Ok(())
}

// A non-reversible placement change supersedes earlier inverses, including
// Active → Backlog → Active. Unrelated edits and reorders do not.
pub(crate) fn invalidate_conn(conn: &Connection, id: &str) -> Result<()> {
    // A message can reopen only a parent, leaving its children retired.
    // Close the list gap now, but keep the family's settlement work durable
    // until the scheduler can inspect the committed placements. An empty
    // deadline marks a superseded gesture, never an undoable one.
    let mut stmt = conn.prepare_cached(
        "UPDATE placement_undos SET expires_at='' WHERE thread_id=?1 AND expires_at!='' RETURNING body",
    )?;
    let removed = stmt
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !removed.is_empty() {
        conn.execute(
            "DELETE FROM placement_undos WHERE thread_id=?1 AND NOT EXISTS
             (SELECT 1 FROM deferred_retirements d WHERE d.token=placement_undos.token)",
            [id],
        )?;
        for body in removed {
            serde_json::from_str::<Move>(&body)?.close_gap(conn, 0)?;
        }
    }
    Ok(())
}

fn check_retire(core: &Core, store: &Store, t: &Thread) -> Result<()> {
    let in_flight: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending')
             OR EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=?1 AND json_extract(body,'$.state')='sending')
             OR EXISTS(SELECT 1 FROM requests r INDEXED BY requests_outstanding_peers
                  WHERE json_extract(r.body,'$.caller.kind')='thread' AND json_extract(r.body,'$.caller.thread')=?1
                    AND json_extract(r.body,'$.state')!='completed'
                    AND NOT EXISTS(SELECT 1 FROM queued_messages q JOIN threads t ON t.id=q.thread_id
                                   WHERE q.id=r.id AND json_extract(q.body,'$.from')=?1
                                     AND json_extract(q.body,'$.state')!='sending'
                                     AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host)))",
        [&t.id], |row| row.get(0),
    )?;
    ensure!(
        !t.active_turn
            && t.status != Status::Running
            && !in_flight
            && !core.state.agent.has_live_approval(&t.id),
        "Stop the active turn before retiring this thread"
    );
    Ok(())
}

struct Change {
    root: Thread,
    changed: Vec<Thread>,
    previous: Placement,
    resumed: Vec<String>,
    effects: Option<Effects>,
}

impl Change {
    fn announce(self, core: &Core, epochs: crate::agent::Epochs) -> Result<Value> {
        if !self.changed.is_empty() {
            crate::warps::emit_threads(core, &self.changed)?;
            if let Some(effects) = self.effects {
                effects.emit(core)?;
            }
            if self.root.placement == Placement::Retired || self.previous == Placement::Retired {
                crate::needs_human::emit(core)?;
            }
            if self.previous == Placement::Retired {
                crate::sleep::check_due(core);
                crate::action::resume_memory_agent(core, &self.root, epochs)?;
                // A restart while suspended skips both incoming work and
                // deliveries queued on other threads by this caller.
                for id in self.resumed {
                    let counts = if id == self.root.id {
                        epochs
                    } else {
                        core.state.agent.epochs(&id)
                    };
                    resume_reopened(core, &id, counts)?;
                }
            }
        }
        Ok(serde_json::to_value(self.root)?)
    }
}

// Both Undo and ordinary reopening release the work startup skipped while
// this thread was retired. Recheck eligibility after the transaction commits.
fn resume_reopened(core: &Core, id: &str, epochs: crate::agent::Epochs) -> Result<()> {
    let (member, recipients) = {
        let store = core.state.store.lock();
        let Some(member) = store.find_thread(id)? else {
            return Ok(());
        };
        if member.deleted || !store.owns(&member) || member.placement == Placement::Retired {
            return Ok(());
        }
        (member, store.queued_recipients(id)?)
    };
    for callee in recipients {
        let counts = core.state.agent.epochs(&callee);
        crate::queue::advance(core, &callee, None, crate::queue::Delivery::Queue, counts);
    }
    if crate::sleep::can_start_held(&member) && member.sleep.is_none() && member.hold.is_empty() {
        crate::sleep::start_waiting(core, id, epochs)?;
    } else if (member.status == Status::Delegating || member.armed_tick())
        && !member.stopped_by_user
        && !member.stopped_by_all
        && member.remote.is_none()
    {
        // An outstanding request or an armed tick prevents a queue start,
        // but ordinary peer input can still wake this caller.
        core.state.agent.wake_peer(core, id)?;
    }
    Ok(())
}

/// Move the thread and its family. `from` is the placement the user saw.
pub(crate) fn place(
    core: &Core,
    id: &str,
    from: Placement,
    placement: Placement,
    token: &str,
    receipt: Option<&str>,
    epochs: crate::agent::Epochs,
) -> Result<Value> {
    Uuid::parse_str(token).context("Invalid placement undo token")?;
    ensure!(
        placement != Placement::Active && placement != from,
        "Expected a move to Backlog or Retired"
    );
    let change = core
        .state
        .store
        .lock()
        .with_journal_actor(JournalActor::Human, |store| {
            store.atomically("place_with_undo", |store| {
                let change = move_family(store, core, id, from, placement, token)?;
                crate::receipts::committed(store, receipt)?;
                Ok(change)
            })
        })?;
    change.announce(core, epochs)
}

fn move_family(
    store: &mut Store,
    core: &Core,
    id: &str,
    from: Placement,
    placement: Placement,
    token: &str,
) -> Result<Change> {
    store.writable(id)?;
    let old = store.thread(id)?;
    store.require_lease(&old)?;
    if let Some((owner, body)) = store
        .conn
        .query_row(
            "SELECT thread_id,body FROM placement_undos WHERE token=?1",
            [token],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let saved: Move = serde_json::from_str(&body)?;
        ensure!(
            owner == id && saved.from == from && saved.to == placement,
            "Undo token already used for a different move"
        );
        return Ok(Change {
            root: store.view(&old)?,
            changed: vec![],
            previous: from,
            resumed: Vec::new(),
            effects: None,
        });
    }
    ensure!(
        old.placement == from,
        "Thread placement changed before the move"
    );
    let family = store.family(id)?;
    let all = store.threads()?;
    let list: Vec<_> = all
        .iter()
        .filter(|t| !t.deleted && t.placement == from && (t.id == id || !family.contains(&t.id)))
        .collect();
    let index = list
        .iter()
        .position(|t| t.id == id)
        .context("Thread is no longer in the list")?;
    let before = index.checked_sub(1).map(|i| list[i].id.clone());
    let after = list.get(index + 1).map(|t| t.id.clone());
    // Count slots left by earlier moves too. Otherwise consecutive moves
    // can both save the same index between the same surviving neighbours.
    let mut index = index;
    for (slot, width) in missing_slots(store, from)? {
        if slot <= index {
            index += width;
        }
    }
    let moving: Vec<_> = all
        .iter()
        .filter(|t| {
            family.contains(&t.id)
                && !t.deleted
                && (t.placement != Placement::Retired || t.id == id)
        })
        .collect();
    for t in &moving {
        store.require_lease(t)?;
        if placement == Placement::Retired && t.placement != placement {
            check_retire(core, store, t)?;
        }
    }
    let placed = store.patch_inner(json!({"id":id,"placement":placement}), true)?;
    let members: Vec<_> = moving
        .into_iter()
        .map(|t| Member {
            id: t.id.clone(),
            placement: t.placement,
            position: t.position,
            retire_on_idle: t.retire_on_idle,
            retired: (placement == Placement::Retired && t.placement != placement).then(|| {
                Retirement {
                    last_used_at: t.last_used_at.clone(),
                    retired_at: placed.last_used_at.clone(),
                    status: t.status,
                    sleep: t.sleep.clone(),
                    reminder: t.reminder.clone(),
                    persistent: t.persistent.clone(),
                    nudge: t.nudge.clone(),
                    waiting_for: t.waiting_for.clone(),
                    allowed: t.allowed.clone(),
                }
            }),
        })
        .collect();
    let detached_parent = old.parent.filter(|_| placed.parent.is_none());
    let saved = Move {
        from,
        to: placement,
        before,
        after,
        index,
        detached_parent,
        members,
    };
    let expires = (Utc::now() + Duration::seconds(UNDO_WINDOW_SECS))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    store.conn.execute(
        "INSERT INTO placement_undos(token,thread_id,expires_at,body) VALUES(?1,?2,?3,?4)",
        params![token, id, expires, serde_json::to_string(&saved)?],
    )?;
    for member in &saved.members {
        if member.retired.is_some() {
            store.conn.execute(
                "INSERT INTO deferred_retirements(token,thread_id) VALUES(?1,?2)",
                params![token, member.id],
            )?;
        }
    }
    if placement == Placement::Retired {
        store.sync_flag_schema_version()?;
    }
    let ordered = store.arrange(placement)?;
    saved.change(store, id, ordered, from, None)
}

/// One gap per outstanding move from this list, including its children.
/// Only unexpired or not-yet-finalized inverses can occupy a gap.
fn missing_slots(store: &Store, from: Placement) -> Result<Vec<(usize, usize)>> {
    let mut stmt = store.conn.prepare(
        "SELECT json_extract(u.body,'$.index'),
                (SELECT count(*) FROM json_each(u.body,'$.members') m WHERE json_extract(m.value,'$.placement')=?1)
         FROM placement_undos u JOIN threads t ON t.id=u.thread_id
         WHERE u.expires_at!='' AND json_extract(u.body,'$.from')=?1 AND json_extract(t.body,'$.placement')!=?1
         ORDER BY 1",
    )?;
    Ok(stmt
        .query_map(
            [json!(from).as_str().context("Expected a placement name")?],
            |row| {
                Ok((
                    row.get::<_, u32>(0)? as usize,
                    row.get::<_, u32>(1)? as usize,
                ))
            },
        )?
        .collect::<rusqlite::Result<_>>()?)
}

impl Move {
    // Release only the slots that did not come back. A deleted child still
    // counted towards this family's gap while the move was outstanding.
    fn close_gap(&self, conn: &Connection, restored: usize) -> Result<()> {
        let width = self
            .members
            .iter()
            .filter(|m| m.placement == self.from)
            .count()
            .saturating_sub(restored);
        if width == 0 {
            return Ok(());
        }
        conn.execute(
            "UPDATE placement_undos SET body=json_set(body,'$.index',max(?2,json_extract(body,'$.index')-?3))
             WHERE json_extract(body,'$.from')=?1 AND json_extract(body,'$.index')>?2",
            params![json!(self.from).as_str(), self.index as i64, width as i64],
        )?;
        Ok(())
    }

    fn change(
        &self,
        store: &Store,
        id: &str,
        mut changed: Vec<Thread>,
        previous: Placement,
        effects: Option<Effects>,
    ) -> Result<Change> {
        let mut seen: HashSet<String> = changed.iter().map(|t| t.id.clone()).collect();
        // Advance older inverses too: stacking a reversible move or undoing it
        // is not an intervening placement by an older owner.
        let mut checkpoint = store.conn.prepare_cached(
            "UPDATE placement_undos SET journal_id=(SELECT coalesce(max(id),0) FROM journal)
             WHERE thread_id=?1",
        )?;
        for member in &self.members {
            checkpoint.execute([&member.id])?;
            if seen.insert(member.id.clone())
                && let Some(t) = store.find_thread(&member.id)?
            {
                changed.push(t);
            }
        }
        Ok(Change {
            root: store.view(&store.thread(id)?)?,
            changed,
            previous,
            resumed: if previous == Placement::Retired {
                vec![id.to_owned()]
            } else {
                Vec::new()
            },
            effects,
        })
    }

    // An unchanged neighbour is more reliable than an absolute index after
    // other threads have moved. Keep the restored row in its current warp.
    fn insert_at(&self, list: &[Thread], warp: Option<&str>, index: usize) -> usize {
        let left = self
            .before
            .as_ref()
            .and_then(|id| list.iter().position(|t| t.id == *id))
            .map(|i| i + 1);
        let right = self
            .after
            .as_ref()
            .and_then(|id| list.iter().position(|t| t.id == *id));
        let lo = left.unwrap_or(0);
        let hi = right.unwrap_or(list.len());
        let index = index.clamp(lo, hi.max(lo));
        if self.from != Placement::Retired
            && warp.is_some()
            && let Some(first) = list.iter().position(|t| t.warp.as_deref() == warp)
            && let Some(last) = list.iter().rposition(|t| t.warp.as_deref() == warp)
        {
            return index.clamp(first, last + 1);
        }
        index
    }

    fn restore(&self, core: &Core, store: &mut Store, id: &str) -> Result<Change> {
        store.writable(id)?;
        let root = store.thread(id)?;
        store.require_lease(&root)?;
        ensure!(root.placement == self.to, "Thread moved since this action");
        if self.from == Placement::Retired {
            store.may_retire(&root)?;
        }
        let family = store.family(id)?;
        ensure!(!root.delegated(), "Thread delegation changed");
        for child in &family {
            if !self.members.iter().any(|member| member.id == *child) {
                ensure!(
                    store.thread(child)?.placement == Placement::Retired,
                    "Thread gained a delegate"
                );
            }
        }
        let mut restored = Vec::new();
        for member in &self.members {
            let Some(mut t) = store.find_thread(&member.id)? else {
                continue;
            };
            if t.deleted || !family.contains(&t.id) || t.placement != self.to {
                continue;
            }
            store.require_lease(&t)?;
            crate::delegation::keeps_pin(&t, member.placement, t.warp.as_deref())?;
            if t.id == id {
                t.rev += 1;
                if let Some(parent) = &self.detached_parent {
                    let p = store.thread(parent)?;
                    ensure!(
                        t.parent.is_none()
                            && t.delegation.is_none()
                            && !p.deleted
                            && p.warp == t.warp
                            && !family.contains(parent)
                            && store.owns(&p),
                        "Thread delegation changed"
                    );
                    t.parent = Some(parent.clone());
                    t.delegation = Some(Delegation::Finished);
                }
            }
            if member.placement == Placement::Retired && self.to != member.placement {
                check_retire(core, store, &t)?;
                t.sleep = None;
                t.reminder = None;
                t.persistent = None;
                t.nudge = None;
                t.waiting_for = None;
                t.allowed.clear();
                if t.status.busy() {
                    t.status = Status::Idle;
                }
            }
            if let Some(r) = &member.retired {
                if t.last_used_at == r.retired_at {
                    t.last_used_at.clone_from(&r.last_used_at);
                }
                t.sleep = t.sleep.or_else(|| r.sleep.clone());
                t.reminder = t.reminder.or_else(|| r.reminder.clone());
                t.persistent = t.persistent.or_else(|| r.persistent.clone());
                t.nudge = t.nudge.or_else(|| r.nudge.clone());
                t.waiting_for = t.waiting_for.or_else(|| r.waiting_for.clone());
                for rule in &r.allowed {
                    if !t.allowed.contains(rule) {
                        t.allowed.push(*rule);
                    }
                }
                if t.status == Status::Idle && !t.active_turn {
                    match r.status {
                        Status::Waiting if store.pending_question(&t.id)?.is_some() => {
                            t.status = Status::Waiting
                        }
                        Status::Delegating if store.unresolved_work(&t.id)? => {
                            t.status = Status::Delegating
                        }
                        _ => {}
                    }
                }
            }
            t.retire_on_idle |= member.retire_on_idle && t.active_turn;
            t.placement = member.placement;
            t.position = member.position;
            store.settle_waiting(&mut t)?;
            store.save_thread(&t)?;
            if t.placement == self.from {
                restored.push(t);
            }
        }
        let mut list: Vec<_> = store
            .threads()?
            .into_iter()
            .filter(|t| {
                !t.deleted && t.placement == self.from && !restored.iter().any(|m| m.id == t.id)
            })
            .collect();
        let resumed = if self.to == Placement::Retired {
            restored.iter().map(|t| t.id.clone()).collect()
        } else {
            Vec::new()
        };
        let missing: usize = missing_slots(store, self.from)?
            .into_iter()
            .filter(|(slot, _)| *slot < self.index)
            .map(|(_, width)| width)
            .sum();
        let index = self.insert_at(
            &list,
            root.warp.as_deref(),
            self.index.saturating_sub(missing),
        );
        self.close_gap(&store.conn, restored.len())?;
        list.splice(index..index, restored);
        let reordered = store.write_order(list, Vec::new(), None)?;
        // A family member may have become independent while retired. Undo
        // cannot move it back, but releasing the last deferral must still
        // settle its requests. Restored members resume in announce instead.
        let effects = if self.from == Placement::Retired || self.to == Placement::Retired {
            Some(self.settle(store, id, false)?)
        } else {
            None
        };
        let mut change = self.change(store, id, reordered, self.to, effects)?;
        change.resumed = resumed;
        Ok(change)
    }
}

/// Restore the most recent outstanding move on this thread. A later move
/// on another thread does not prevent an individual undo.
pub(crate) fn undo(
    core: &Core,
    id: &str,
    token: &str,
    receipt: Option<&str>,
    epochs: crate::agent::Epochs,
) -> Result<Value> {
    Uuid::parse_str(token).context("Invalid placement undo token")?;
    let change = core
        .state
        .store
        .lock()
        .with_journal_actor(JournalActor::Human, |store| {
            store.atomically("undo_placement", |store| {
                let body: String = store.conn.query_row(
                "DELETE FROM placement_undos WHERE token=?1 AND thread_id=?2 AND expires_at>?3
                 AND seq=(SELECT max(seq) FROM placement_undos WHERE thread_id=?2) RETURNING body",
                params![token, id, store.now()?], |row| row.get(0),
            ).optional()?.context("Undo expired or a newer move must be undone first")?;
                let saved: Move = serde_json::from_str(&body)?;
                let change = saved.restore(core, store, id)?;
                crate::receipts::committed(store, receipt)?;
                Ok(change)
            })
        })?;
    change.announce(core, epochs)
}

#[derive(Default)]
pub(crate) struct Settlement {
    queues: BTreeSet<String>,
    wake: Vec<String>,
    digests: Vec<(String, PeerEvent)>,
}

#[derive(Default)]
struct Effects {
    settlement: Settlement,
    skipped: Vec<Value>,
    reopened: Vec<String>,
    updated: Vec<Thread>,
    detached: Option<(String, PeerEvent)>,
    deleted: Option<(String, Vec<String>)>,
}

/// Claim just the member being deleted. The tombstone invalidates its own
/// moves, but a parent's Undo must still work for the surviving family.
pub(crate) fn settle_before_delete(store: &mut Store, thread: &Thread) -> Result<Settlement> {
    let id = &thread.id;
    let deferred = store
        .conn
        .execute("DELETE FROM deferred_retirements WHERE thread_id=?1", [id])?;
    let mut effects = Settlement::default();
    if deferred > 0 {
        store.sync_flag_schema_version()?;
    }
    if thread.placement != Placement::Retired || deferred > 0 {
        effects.settle_requests(store, id)?;
        if thread.placement == Placement::Retired {
            effects.digests = store.watch_retired(id)?;
        }
    }
    Ok(effects)
}

impl Move {
    fn settle(&self, store: &mut Store, id: &str, resume_reopened: bool) -> Result<Effects> {
        let mut effects = Effects::default();
        for delta in &self.members {
            if self.to == Placement::Retired && delta.retired.is_none() {
                continue;
            }
            let Some(mut member) = store.find_thread(&delta.id)? else {
                continue;
            };
            if member.deleted
                || !store.owns(&member)
                || store.has_deferred_retirement(&member.id)?
            {
                continue;
            }
            if member.placement != Placement::Retired {
                if resume_reopened {
                    effects.reopened.push(member.id);
                }
                continue;
            }
            if delta
                .retired
                .as_ref()
                .is_some_and(|r| r.status == Status::Waiting)
            {
                member.queue_paused = true;
                member.stopped_by_user = true;
                member.stopped_by_all = false;
                member.interrupted_by_all = false;
                store.save_thread(&member)?;
                effects.updated.push(member.clone());
            }
            if let Some(item) = effects.settlement.settle_requests(store, &member.id)? {
                let mut item = serde_json::to_value(item)?;
                store.set_item_seq(&mut item)?;
                effects.skipped.push(item);
            }
        }
        if effects.settlement.wake.iter().any(|member| member == id) {
            effects.settlement.digests = store.watch_retired(id)?;
        }
        // Undo and expiry both delete the inverse and its deferrals in this
        // transaction, even when no surviving thread needed a write.
        if self.to == Placement::Retired {
            store.sync_flag_schema_version()?;
        }
        Ok(effects)
    }

    fn finalize(&self, store: &mut Store, id: &str) -> Result<Effects> {
        let root = store.find_thread(id)?;
        if root.as_ref().is_none_or(|t| t.placement != self.from) {
            self.close_gap(&store.conn, 0)?;
        }
        let root = root.filter(|t| !t.deleted && store.owns(t));
        if self.to == Placement::Retired {
            let deleted = if let Some(root) = root
                && root.placement == Placement::Retired
                && !store.has_deferred_retirement(id)?
                && store.closable(&root)?
            {
                Some((id.to_owned(), store.delete_closable(id)?))
            } else {
                None
            };
            // A later move of the parent need not have moved its children.
            return Ok(Effects {
                deleted,
                ..self.settle(store, id, false)?
            });
        }
        let mut effects = Effects::default();
        if let Some(root) = root
            && let Some(parent) = &self.detached_parent
            && root.parent.is_none()
            && let Some(p) = store.find_thread(parent)?
            && !p.deleted
            && p.placement != Placement::Retired
        {
            let event = store.post_peer(
                parent, id, None, PeerKind::Message,
                "The user made this child independent. Outstanding request results will still be delivered to their callers.",
            )?;
            effects.detached = Some((parent.clone(), event));
        }
        Ok(effects)
    }
}

impl Settlement {
    fn settle_requests(
        &mut self,
        store: &mut Store,
        id: &str,
    ) -> Result<Option<crate::model::Item>> {
        self.queues.extend(store.queued_recipients(id)?);
        self.queues.insert(id.to_owned());
        self.wake.push(id.to_owned());
        let skipped = store.skip_pending_question(
            id,
            None,
            crate::questions::SKIPPED_BY_RETIREMENT.into(),
        )?;
        if skipped.is_some() {
            store.complete_requests(id, Status::Killed, None)?;
        }
        store.settle_retired_requests(id)?;
        Ok(skipped)
    }

    pub(crate) fn emit(self, core: &Core) -> Result<()> {
        for queue in &self.queues {
            crate::queue::emit(core, queue)?;
        }
        for thread in &self.wake {
            core.state.agent.wake_recipients(core, thread)?;
        }
        crate::delegation::deliver_watches(core, self.digests);
        Ok(())
    }
}

impl Effects {
    fn emit(self, core: &Core) -> Result<()> {
        for id in self.reopened {
            resume_reopened(core, &id, core.state.agent.epochs(&id))?;
        }
        if let Some((parent, event)) = self.detached {
            crate::delegation::emit_peers(core, &parent, &[event]);
            core.state.agent.wake_peer(core, &parent)?;
        }
        if !self.updated.is_empty() {
            crate::warps::emit_threads(core, &self.updated)?;
        }
        for item in &self.skipped {
            core.emit(
                "river-pilot-event",
                json!({"kind":"item","threadId":item["threadId"],"item":item}),
            )?;
        }
        if !self.settlement.wake.is_empty() {
            self.settlement.emit(core)?;
            crate::agent::sweep_tmpdirs(core);
            crate::simulator::lifecycle::threads_retired(core);
            crate::needs_human::emit(core)?;
            crate::badge::refresh(core);
        }
        Ok(())
    }
}

/// The same indexed expiry pass runs at startup and on the scheduler tick.
/// Recheck eligibility in the delete transaction: unsaved work can arrive
/// after the move, and the user can restore the thread from another client.
pub(crate) fn finalize_due(core: &Core) -> Result<usize> {
    let due = {
        let store = core.state.store.lock();
        let mut stmt = store.conn.prepare_cached(
            "SELECT token FROM placement_undos WHERE expires_at<=?1 ORDER BY expires_at,seq LIMIT 64",
        )?;
        stmt.query_map([store.now()?], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut count = 0;
    for token in due {
        let order = crate::warps::ANNOUNCE.lock();
        let effects =
            core.state
                .store
                .lock()
                .with_journal_actor(JournalActor::System, |store| {
                    store.atomically("expire_move", |store| {
                        let row = store
                            .conn
                            .query_row(
                                "DELETE FROM placement_undos WHERE token=?1 AND expires_at<=?2
                     RETURNING thread_id,body,expires_at!=''",
                                params![token, store.now()?],
                                |row| {
                                    Ok((
                                        row.get::<_, String>(0)?,
                                        row.get::<_, String>(1)?,
                                        row.get::<_, bool>(2)?,
                                    ))
                                },
                            )
                            .optional()?;
                        let Some((id, body, expired)) = row else {
                            return Ok(None);
                        };
                        let saved: Move = serde_json::from_str(&body)?;
                        let effects = if expired {
                            saved.finalize(store, &id)?
                        } else {
                            saved.settle(store, &id, true)?
                        };
                        Ok(Some((effects, expired)))
                    })
                })?;
        if let Some((effects, expired)) = effects {
            if let Some((id, recipients)) = &effects.deleted {
                crate::action::emit_thread_deleted(core, id, recipients)?;
            }
            drop(order);
            effects.emit(core)?;
            count += usize::from(expired);
        }
    }
    Ok(count)
}
