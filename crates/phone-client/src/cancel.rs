//! How an object's work ends: once, by its `cancel()` or `shutdown()`, by
//! dropping it, or by its client's shutdown, and seen at once by every task
//! working for it.

use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use tokio::sync::Notify;

const IDLE: u8 = 0;
const SIGNING: u8 = 1;
const ENDED: u8 = 2;

/// One object's end, shared by the object and its tasks.
#[derive(Clone, Default)]
pub(crate) struct Cancel(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: AtomicU8,
    ended: Notify,
}

impl Cancel {
    /// Ends the work. Never blocks; true the first time.
    pub(crate) fn cancel(&self) -> bool {
        let was = self.0.state.swap(ENDED, Ordering::SeqCst);
        self.0.ended.notify_waiters();
        was != ENDED
    }

    /// Whether `other` is this same end.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.state.load(Ordering::SeqCst) == ENDED
    }

    /// Resolves once the work is ended.
    pub(crate) async fn cancelled(&self) {
        loop {
            let ended = self.0.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            ended.await;
        }
    }

    /// Commits to calling the signer, unless the work is already ended.
    ///
    /// This is the one point a signature is decided: `cancel` and this
    /// change the same state, so either the commit came first (the call
    /// goes ahead, and was under way when `cancel` returned) or `cancel`
    /// did (no call is made). No call is ever decided after `cancel` has
    /// returned, and `cancel` never waits for one.
    pub(crate) fn commit_to_sign(&self) -> bool {
        self.0
            .state
            .compare_exchange(IDLE, SIGNING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// The signer has returned.
    pub(crate) fn signed(&self) {
        let _ = self
            .0
            .state
            .compare_exchange(SIGNING, IDLE, Ordering::SeqCst, Ordering::SeqCst);
    }
}
