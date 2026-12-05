//! Coming back to the front: is the old session still alive, or does a
//! fresh dial get in first?

use std::sync::Arc;

use tokio::sync::watch;

use crate::{
    cancel::Cancel,
    client::Inner,
    dial::{self, Dial, DialEvent},
    error::PhoneError,
    records::{DaemonAddress, Welcome},
    session::Session,
};

/// How a race ended.
// The welcome makes this variant large only where pointers are 64 bits: on
// a 32-bit target (armeabi-v7a) the lint does not fire.
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::large_enum_variant,
        reason = "one outcome per race, handed over once: a box would cost an allocation to save a move"
    )
)]
pub enum RaceOutcome {
    /// The old session answered first, and stays.
    Kept,
    /// A fresh dial got in first; the old session is closed.
    Replaced {
        session: Arc<Session>,
        welcome: Welcome,
    },
}

/// How the race's task finished, before `outcome()` acts on it.
enum Raced {
    Kept,
    Replaced {
        session: Arc<Session>,
        welcome: Box<Welcome>,
        old: Arc<Session>,
    },
}

/// The task's result, held under one lock with the checks of the end, so a
/// `cancel()` and an `outcome()` never both act on it.
type Settled = Arc<parking_lot::Mutex<Option<Result<Raced, PhoneError>>>>;

/// One race between an old session's ping and a fresh dial.
///
/// The ping's answer comes behind the old session's frames the app has not
/// taken, so the app keeps calling `recv()` on the old session while the
/// race runs: otherwise the fresh session wins the race against a live one,
/// and the frames waiting on the old one go with it.
pub struct Race {
    settled: Settled,
    /// Set once the task has left its result.
    done: watch::Receiver<bool>,
    cancel: Cancel,
    /// The race's own dial, so `cancel()` ends it at once: its signer is
    /// never asked once `cancel()` has returned.
    fresh: Arc<Dial>,
}

pub(crate) fn start(
    inner: Arc<Inner>,
    session: Arc<Session>,
    daemon: DaemonAddress,
    cancel: Cancel,
) -> Arc<Race> {
    inner.network_change();
    let fresh = dial::start(inner.clone(), daemon, None, inner.adopt());
    let settled = Settled::default();
    let (done_tx, done) = watch::channel(false);
    let task_cancel = cancel.clone();
    let task_settled = settled.clone();
    let task_fresh = fresh.clone();
    inner.clone().runtime.spawn(async move {
        let raced = tokio::select! {
            biased;
            () = task_cancel.cancelled() => Err(PhoneError::Cancelled),
            raced = run(session, &task_fresh, &task_cancel) => raced,
        };
        // A dial that lost, or never finished, ends here; one that won has
        // already handed its session over, and its end sends nothing.
        task_fresh.cancel();
        if let Err(error) = &raced {
            inner.note_error(error);
        }
        {
            let mut held = task_settled.lock();
            if task_cancel.is_cancelled() {
                drop(held);
                if let Ok(Raced::Replaced { session, .. }) = raced {
                    session.shutdown();
                }
            } else {
                *held = Some(raced);
            }
        }
        done_tx.send_replace(true);
    });
    Arc::new(Race {
        settled,
        done,
        cancel,
        fresh,
    })
}

impl Race {
    /// How the race ended; once cancelled, `Cancelled`. On `Replaced` the
    /// old session is shut down here, as the outcome is handed over.
    pub async fn outcome(&self) -> Result<RaceOutcome, PhoneError> {
        let mut done = self.done.clone();
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
            _ = done.wait_for(|done| *done) => {}
        }
        // Decided under the lock a cancel takes: a cancel either came first
        // and shut a new session down, or waits until the old one is shut
        // and the new one is the app's.
        let mut held = self.settled.lock();
        if self.cancel.is_cancelled() {
            return Err(PhoneError::Cancelled);
        }
        match held.take() {
            Some(Ok(Raced::Kept)) => Ok(RaceOutcome::Kept),
            Some(Ok(Raced::Replaced {
                session,
                welcome,
                old,
            })) => {
                old.shutdown();
                Ok(RaceOutcome::Replaced {
                    session,
                    welcome: *welcome,
                })
            }
            Some(Err(error)) => Err(error),
            None => Err(PhoneError::invalid("the race is over")),
        }
    }

    /// Ends the race. Never blocks; nothing more happens once it returns:
    /// its dial is cancelled at once, and a new session not yet handed over
    /// is shut down.
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.fresh.cancel();
        let taken = self.settled.lock().take();
        if let Some(Ok(Raced::Replaced { session, .. })) = taken {
            session.shutdown();
        }
    }

    /// Whether the race's own dial has ended, for tests.
    #[cfg(test)]
    pub(crate) fn dial_cancelled(&self) -> bool {
        self.fresh.cancelled()
    }
}

impl Drop for Race {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The race: a ping on the old session against a key-only dial on the same
/// endpoint. Bounded only by QUIC's idle timeout and `cancel`.
async fn run(old: Arc<Session>, fresh: &Dial, cancel: &Cancel) -> Result<Raced, PhoneError> {
    let ping = old.ping();
    let dialled = fresh.next();
    tokio::pin!(ping, dialled);
    let (mut ping_done, mut dial_done) = (false, false);
    let mut last_error;
    loop {
        tokio::select! {
            () = cancel.cancelled() => return Err(PhoneError::Cancelled),
            pinged = &mut ping, if !ping_done => {
                ping_done = true;
                match pinged {
                    // The old session is alive: the fresh dial is ended,
                    // and a session it produced late is closed with it.
                    Ok(()) => return Ok(Raced::Kept),
                    Err(error) => last_error = error,
                }
            }
            event = &mut dialled, if !dial_done => {
                dial_done = true;
                match event {
                    Ok(DialEvent::Welcomed { session, welcome }) => {
                        return Ok(Raced::Replaced {
                            session,
                            welcome: Box::new(welcome),
                            old: old.clone(),
                        });
                    }
                    Ok(DialEvent::AwaitingApproval { .. }) => {
                        last_error =
                            PhoneError::protocol("a key-only dial was asked to wait for Allow");
                    }
                    Err(error) => last_error = error,
                }
            }
        }
        if ping_done && dial_done {
            return Err(last_error);
        }
    }
}
