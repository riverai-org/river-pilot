use anyhow::Result;
use parking_lot::Mutex;
use tracing::{error, warn};

use crate::{
    action::{Action, Seen, View},
    app::Core,
    model::Thread,
};

/// Projects the store's unread count onto the dock badge. Called after every
/// path that can change a thread's status, placement, or the user's view.
pub fn refresh(core: &Core) {
    let state = &core.state;
    let count = match state.store.lock().unread_count() {
        Ok(count) => count,
        Err(error) => {
            error!(%error, "counting unread threads");
            return;
        }
    };
    core.platform.set_badge((count > 0).then_some(count));
}

/// Marks the current selection read when the window is focused and shows it.
/// A thread another host owns is marked read there: its owner is the only
/// writer of its `unread`, and its next event brings the read back here.
pub fn viewing(core: &Core) -> bool {
    let state = &core.state;
    let (read, focused) = match apply_viewing(
        &state.store,
        &state.view,
        || core.platform.is_focused(),
        |id| core.platform.shows(id),
        |host| {
            state
                .peers
                .get(host)
                .map(|peer| peer.session.instance())
                .unwrap_or_default()
        },
    ) {
        Ok(result) => result,
        Err(error) => {
            error!(%error, "marking thread read");
            return false;
        }
    };
    match read {
        Some(Read::Here(thread)) => {
            if let Err(error) = crate::warps::emit_threads(core, std::slice::from_ref(&thread)) {
                error!(%error, "publishing read thread");
            }
        }
        Some(Read::Owner(read)) => send_read(core, read),
        None => {}
    }
    refresh(core);
    focused
}

/// A read of a peer thread, with what the window showed. `seen` is none
/// for an owner that names no instance, which clears as before.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerRead {
    pub(crate) thread: String,
    pub(crate) seen: Option<Seen>,
}

/// Marks a peer thread read on its owner. The owner keeps the thread
/// unread if it restarted or raised it since the window showed it. A read
/// the link drops is not sent again.
fn send_read(core: &Core, read: OwnerRead) {
    let core = core.clone();
    core.runtime()
        .spawn(async move { deliver(&core, read).await });
}

pub(crate) async fn deliver(core: &Core, read: OwnerRead) {
    let action = Action::SetUnread {
        id: read.thread.clone(),
        unread: false,
        seen: read.seen,
    };
    if let Err(error) = crate::peers::forward_to_owner(core, &read.thread, action).await {
        warn!(thread = %read.thread, error = %format!("{error:#}"), "marking a peer thread read on its owner");
    }
}

#[derive(Debug)]
enum Read {
    Here(Box<Thread>),
    Owner(OwnerRead),
}

fn apply_viewing(
    store: &crate::store_lock::StoreLock,
    view: &Mutex<View>,
    focused: impl FnOnce() -> bool,
    shows: impl FnOnce(&str) -> bool,
    owner_instance: impl FnOnce(&str) -> String,
) -> Result<(Option<Read>, bool)> {
    let mut store = store.lock();
    let focused = focused();
    let selected = view.lock().selected.clone();
    store.viewing = selected.filter(|id| focused && shows(id));
    let Some(id) = store.viewing.clone() else {
        return Ok((None, focused));
    };
    let thread = store.thread(&id)?;
    let read = if store.owns(&thread) {
        store
            .set_unread(&id, false)?
            .map(|thread| Read::Here(Box::new(thread)))
    } else if thread.unread {
        let host = store.replicas.lock().get(&id).cloned().unwrap_or_default();
        let instance = owner_instance(&host);
        Some(Read::Owner(OwnerRead {
            seen: (!instance.is_empty()).then(|| Seen {
                unread_rev: thread.unread_rev.unwrap_or(0),
                instance,
            }),
            thread: id,
        }))
    } else {
        None
    };
    Ok((read, focused))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use anyhow::Result;
    use parking_lot::Mutex;
    use uuid::Uuid;

    use crate::{action::View, model::Workspace, store::Store};

    use super::{Read, apply_viewing};

    fn here(read: Option<Read>) -> Option<String> {
        read.map(|read| match read {
            Read::Here(thread) => thread.id,
            Read::Owner(read) => panic!("{} is owned here, not by a peer", read.thread),
        })
    }

    #[test]
    fn viewing_reads_focus_and_selection_after_acquiring_store() -> Result<()> {
        for focused_after in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let old = Uuid::new_v4().to_string();
            let selected = Uuid::new_v4().to_string();
            for id in [&old, &selected] {
                store.create(
                    id,
                    "Focus regression",
                    Workspace {
                        cwd: root.path().to_string_lossy().into_owned(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
            }
            let store = Arc::new(crate::store_lock::StoreLock::new(store)?);
            let view = Arc::new(Mutex::new(View {
                selected: Some(old.clone()),
                ..View::default()
            }));
            let focused = Arc::new(AtomicBool::new(true));
            let mut held = store.lock();
            let (entered, started) = mpsc::sync_channel(1);
            let (finished, result) = mpsc::sync_channel(1);
            let worker_store = store.clone();
            let worker_view = view.clone();
            let worker_focused = focused.clone();
            let worker = std::thread::Builder::new()
                .name(format!("badge-viewing-{focused_after}"))
                .spawn(move || {
                    entered.send(()).unwrap();
                    let result = apply_viewing(
                        &worker_store,
                        &worker_view,
                        || worker_focused.load(Ordering::SeqCst),
                        |_| true,
                        |_| String::new(),
                    );
                    finished.send(result).unwrap();
                })?;
            started.recv_timeout(Duration::from_secs(5))?;
            focused.store(focused_after, Ordering::SeqCst);
            view.lock().selected = Some(selected.clone());
            held.set_unread(&old, true)?;
            held.set_unread(&selected, true)?;
            drop(held);
            let (read, applied_focus) = result.recv_timeout(Duration::from_secs(5))??;
            worker.join().expect("badge viewing worker panicked");
            assert_eq!(applied_focus, focused_after);
            assert_eq!(here(read), focused_after.then(|| selected.clone()));
            {
                let store = store.lock();
                assert_eq!(store.viewing, focused_after.then(|| selected.clone()));
                assert!(store.thread(&old)?.unread);
                assert_eq!(store.thread(&selected)?.unread, !focused_after);
            }

            let (read, applied_focus) = apply_viewing(
                &store,
                &view,
                || {
                    assert!(
                        store.try_lock().is_none(),
                        "Focus must be read while apply_viewing holds the store lock"
                    );
                    view.lock().selected = Some(old.clone());
                    true
                },
                |_| true,
                |_| String::new(),
            )?;
            assert!(applied_focus);
            assert_eq!(here(read), Some(old.clone()));
            let store = store.lock();
            assert_eq!(store.viewing.as_deref(), Some(old.as_str()));
            assert!(!store.thread(&old)?.unread);
            assert_eq!(store.thread(&selected)?.unread, !focused_after);
        }
        Ok(())
    }

    /// Focus names the thread the window shows. While the daemon still has
    /// an older selection, focus marks nothing read; once the selection
    /// matches, it is marked read.
    #[test]
    fn focus_marks_read_only_the_thread_the_window_shows() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (stale, shown) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        for id in [&stale, &shown] {
            store.create(
                id,
                "Focus",
                Workspace {
                    cwd: root.path().to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            store.set_unread(id, true)?;
        }
        let store = crate::store_lock::StoreLock::new(store)?;
        let view = Mutex::new(View {
            selected: Some(stale.clone()),
            ..View::default()
        });
        let window = |id: &str| id == shown;

        let (read, focused) = apply_viewing(&store, &view, || true, window, |_| String::new())?;
        assert!(focused);
        assert!(read.is_none());
        assert!(store.lock().thread(&stale)?.unread);

        view.lock().selected = Some(shown.clone());
        let (read, _) = apply_viewing(&store, &view, || true, window, |_| String::new())?;
        assert_eq!(here(read), Some(shown.clone()));
        let store = store.lock();
        assert!(store.thread(&stale)?.unread);
        assert!(!store.thread(&shown)?.unread);
        Ok(())
    }
}
