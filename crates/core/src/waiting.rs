//! What an idle thread still waits for, so its row does not read as finished
//! (`docs/agents.md`). It is shown and nothing more: it never wakes the
//! thread, arms a nudge (`nudge.rs`) or holds a request open.

use std::collections::BTreeSet;

use anyhow::{Result, bail};
use chrono::{Duration, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    app::Core,
    delegation::{PeerEvent, PeerKind},
    model::{Placement, Status, Thread, WaitingFor},
    placement_undo::UNDO_WINDOW_SECS,
    store::Store,
};

/// The threads of this host (?1) that wait for one that can no longer
/// answer: retired, deleted or gone from this store. A retirement the user
/// can still undo waits for its deadline. Another host keeps its deadlines to
/// itself, so there it is a retirement, which stamps `lastUsedAt`, before ?2.
pub(crate) const UNANSWERABLE: &str =
    "SELECT waiter.id FROM threads AS waiter INDEXED BY threads_waiting_for
    LEFT JOIN threads AS awaited ON awaited.id=json_extract(waiter.body,'$.waitingFor.thread')
    WHERE json_extract(waiter.body,'$.waitingFor.thread') IS NOT NULL
        AND json_extract(waiter.body,'$.host')=?1 AND json_extract(waiter.body,'$.deleted') IS NOT 1
        AND coalesce(json_extract(awaited.body,'$.placement'),'retired')='retired'
        AND NOT EXISTS(SELECT 1 FROM deferred_retirements WHERE thread_id=awaited.id)
        AND NOT coalesce(json_extract(awaited.body,'$.host')!=?1
            AND json_extract(awaited.body,'$.deleted') IS NOT 1
            AND julianday(json_extract(awaited.body,'$.lastUsedAt'))>julianday(?2),0)";

impl Store {
    /// The numbers of the open pull requests `thread` still has to merge,
    /// whatever their checks say: those it owns, and those it attached for its
    /// parent. A draft is parked, so it is none.
    fn prs_to_merge(&self, thread: &Thread) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT json_extract(body,'$.number') FROM prs
                 WHERE (thread_id=?1 OR json_extract(body,'$.via')=?1)
                   AND json_extract(body,'$.state')='OPEN' AND coalesce(json_extract(body,'$.isDraft'),0)=0
                   AND json_type(body,'$.number')='integer'
                 ORDER BY rowid",
            )?
            .query_map([&thread.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The threads pull request `id` may be shown on: its owner and the
    /// thread that attached it.
    pub(crate) fn pr_threads(&self, id: &str) -> Result<Vec<String>> {
        let threads: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT thread_id,json_extract(body,'$.via') FROM prs WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(threads
            .into_iter()
            .flat_map(|(owner, via)| std::iter::once(owner).chain(via))
            .collect())
    }

    /// Brings `thread.waiting_for` up to date: its pull requests while it is
    /// idle, and nothing at all once it is retired or put on hold.
    pub(crate) fn settle_waiting(&self, thread: &mut Thread) -> Result<()> {
        let waiting = thread.waiting_for.take().unwrap_or_default();
        if thread.placement == Placement::Retired || !thread.hold.is_empty() {
            return Ok(());
        }
        let prs = if thread.status == Status::Idle {
            self.prs_to_merge(thread)?
        } else {
            Vec::new()
        };
        thread.waiting_for = WaitingFor { prs, ..waiting }.some();
        Ok(())
    }

    /// `settle_waiting` for a stored idle thread, after one of its pull
    /// requests changed. Returns the thread when that changed what it waits
    /// for.
    pub(crate) fn refresh_waiting(&mut self, id: &str) -> Result<Option<Thread>> {
        let Some(mut thread) = self.find_thread(id)? else {
            return Ok(None);
        };
        if thread.status != Status::Idle || thread.deleted || !self.owns(&thread) {
            return Ok(None);
        }
        let before = thread.waiting_for.clone();
        self.settle_waiting(&mut thread)?;
        if thread.waiting_for == before {
            return Ok(None);
        }
        self.save_thread(&thread)?;
        Ok(Some(thread))
    }

    /// Records what `id` says it waits for (`ui set_waiting`): another
    /// thread, or in its own words anyone or anything else. With neither, it
    /// no longer waits.
    pub(crate) fn set_waiting(
        &mut self,
        id: &str,
        on: Option<String>,
        text: Option<String>,
    ) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        let text = text
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        if let Some(on) = &on {
            if text.is_some() {
                bail!("Set thread or waiting_for, not both");
            }
            if on == id {
                bail!("A thread cannot wait for itself");
            }
            if self.thread(on)?.placement == Placement::Retired {
                bail!("Thread {on} is retired and will not answer");
            }
        }
        thread.waiting_for = WaitingFor {
            thread: on,
            text,
            prs: Vec::new(),
        }
        .some();
        self.settle_waiting(&mut thread)?;
        self.save_thread(&thread)?;
        Ok(thread)
    }

    /// `id` reads `events`: one from the thread it waits for is the answer.
    /// A watch digest or a progress note is not.
    pub(crate) fn answer_waiting(
        conn: &rusqlite::Connection,
        id: &str,
        events: &[PeerEvent],
    ) -> Result<()> {
        let senders: Vec<&str> = events
            .iter()
            .filter(|event| !matches!(event.kind, PeerKind::Watch | PeerKind::Progress))
            .map(|event| event.from.as_str())
            .collect();
        if senders.is_empty() {
            return Ok(());
        }
        // The pull requests are read again when the turn ends.
        conn.execute(
            "UPDATE threads SET body=json_remove(body,'$.waitingFor') WHERE id=?1 AND json_extract(body,'$.waitingFor.thread') IN (SELECT value FROM json_each(?2))",
            params![id, serde_json::to_string(&senders)?],
        )?;
        Ok(())
    }

    /// Ends the waits `UNANSWERABLE` finds; returns the threads that waited.
    fn end_unanswerable_waits(&mut self) -> Result<Vec<Thread>> {
        let undoable = Utc::now() - Duration::seconds(UNDO_WINDOW_SECS);
        let waiters: Vec<String> = self
            .conn
            .prepare_cached(UNANSWERABLE)?
            .query_map([&self.host, &undoable.to_rfc3339()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ended = Vec::new();
        for waiter in waiters {
            let mut thread = self.thread(&waiter)?;
            thread.waiting_for = None;
            self.settle_waiting(&mut thread)?;
            self.save_thread(&thread)?;
            ended.push(thread);
        }
        Ok(ended)
    }
}

/// `Store::refresh_waiting` for `threads`, whose pull request changed,
/// announced to the windows.
pub(crate) fn refresh(core: &Core, threads: &[String]) -> Result<()> {
    for id in threads {
        let changed = core.state.store.lock().refresh_waiting(id)?;
        if let Some(thread) = changed {
            crate::warps::emit_thread(core, &thread)?;
        }
    }
    Ok(())
}

/// Ends the waits for threads that can no longer answer and announces the
/// rows. The scheduler runs it, so it covers every way a thread goes away:
/// a parent, an expired undo, a deletion, another host.
pub(crate) fn end_unanswerable(core: &Core) -> Result<()> {
    let ended = core.state.store.lock().end_unanswerable_waits()?;
    if ended.is_empty() {
        return Ok(());
    }
    crate::warps::emit_threads(core, &ended)
}

/// Cuts the waits in `sent` to what a linked computer may know, and returns
/// whether it cut any. One that may not see some thread here (`private`) gets
/// every wait as `{}`: that a thread waits, not for what. Which wait names
/// the hidden thread or its pull request is not asked, as a row can come to
/// name one in many ways: an import, an undo, a copy of another host's row.
///
/// Everything sent to a linked computer passes here: each reply in
/// `session::handle_in_with_session_policy`, each live event in
/// `link::serve::PeerFlagFilter`. A new way to send it something must too.
pub(crate) fn for_peer(
    host: &str,
    may_see: impl Fn(&BTreeSet<String>) -> bool,
    sent: &mut Value,
) -> bool {
    fn blank(value: &mut Value, cut: &mut bool) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if key == "waitingFor" && value.is_object() {
                        *value = json!({});
                        *cut = true;
                    } else {
                        blank(value, cut);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| blank(item, cut)),
            _ => {}
        }
    }
    let mut cut = false;
    if crate::store::hides_a_thread(host, may_see) {
        blank(sent, &mut cut);
    }
    cut
}

/// Takes every wait out of a tool's answer. The answer stands in the calling
/// thread's transcript, where `for_peer` can't cut it: a linked computer that
/// reads the transcript would learn of a hidden thread's pull request.
pub(crate) fn leave_out(answer: &mut Value) {
    match answer {
        Value::Object(fields) => {
            if fields.get("waitingFor").is_some_and(Value::is_object) {
                fields.shift_remove("waitingFor");
            }
            fields.values_mut().for_each(leave_out);
        }
        Value::Array(items) => items.iter_mut().for_each(leave_out),
        _ => {}
    }
}
