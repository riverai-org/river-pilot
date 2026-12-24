use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    action::Action,
    compose::{
        Compose, Draft, Event, Outgoing, OutgoingAnswer, PendingState, Transport, Undelivered,
    },
    model::Attachment,
    queue::Delivery,
};

fn draft(thread: &str, text: &str, rev: u64) -> Draft {
    Draft {
        thread_id: thread.into(),
        text: text.into(),
        attachments: Vec::new(),
        rev,
        host: String::new(),
    }
}

fn outgoing(thread: &str, prompt: &str, created_at: &str) -> Outgoing {
    Outgoing {
        id: uuid::Uuid::new_v4().to_string(),
        host: "vm".into(),
        thread_id: thread.into(),
        prompt: prompt.into(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery: Delivery::Queue,
        steer: false,
        created_at: created_at.into(),
        cleared_rev: None,
        failed: None,
        unconfirmed: false,
        page: None,
    }
}

/// How the fake host answers one attempt: `Ok` applies and answers, `Lost`
/// applies but the answer never arrives, `Down` never reaches the host,
/// `Refuse` reaches it and is refused.
#[derive(Clone, Copy, Debug)]
enum Attempt {
    Ok,
    Lost,
    Down,
    Refuse,
}

/// A host that deduplicates sends by request id, like the daemon's store.
#[derive(Clone, Default)]
struct FakeHost {
    host: Arc<Mutex<Option<String>>>,
    script: Arc<Mutex<VecDeque<Attempt>>>,
    /// Every request id that reached the host, in order, repeats included.
    attempts: Arc<Mutex<Vec<String>>>,
    /// The messages the host holds, one per request id.
    messages: Arc<Mutex<Vec<(String, String)>>>,
    steered: Arc<Mutex<Vec<String>>>,
    /// Whether the host records a repeated answer without side effects;
    /// `None` until the connection said.
    retries: Arc<Mutex<Option<bool>>>,
}

impl FakeHost {
    fn new(script: &[Attempt]) -> Self {
        let host = Self {
            retries: Arc::new(Mutex::new(Some(true))),
            ..Self::default()
        };
        *host.host.lock() = Some("vm".into());
        host.script.lock().extend(script);
        host
    }
}

impl Transport for FakeHost {
    fn host(&self) -> Option<String> {
        self.host.lock().clone()
    }

    async fn act(&self, action: Action) -> Result<Value, Undelivered> {
        match action {
            Action::Send {
                request, prompt, ..
            } => {
                let request = request.expect("the outbox always names its request");
                let attempt = self.script.lock().pop_front().unwrap_or(Attempt::Ok);
                if matches!(attempt, Attempt::Down) {
                    return Err(Undelivered::Unconfirmed(
                        "[link] Not connected to vm".into(),
                    ));
                }
                self.attempts.lock().push(request.clone());
                if matches!(attempt, Attempt::Refuse) {
                    return Err(Undelivered::Refused(
                        "Restore this thread before sending a message".into(),
                    ));
                }
                let mut messages = self.messages.lock();
                if !messages.iter().any(|(id, _)| *id == request) {
                    messages.push((request.clone(), prompt));
                }
                match attempt {
                    Attempt::Lost => Err(Undelivered::Unconfirmed(
                        "[link] Disconnected from vm".into(),
                    )),
                    _ => Ok(json!({ "request": request })),
                }
            }
            Action::SendQueued { request, .. } => {
                self.steered.lock().push(request);
                Ok(Value::Null)
            }
            other => panic!("unexpected action {other:?}"),
        }
    }

    fn retries_answers(&self) -> Option<bool> {
        *self.retries.lock()
    }

    async fn workflow(
        &self,
        thread_id: String,
        operation: &'static str,
        input: Value,
    ) -> Result<Value, Undelivered> {
        assert_eq!(operation, "answer_question");
        let attempt = self.script.lock().pop_front().unwrap_or(Attempt::Ok);
        if matches!(attempt, Attempt::Down) {
            return Err(Undelivered::Unconfirmed(
                "[link] Not connected to vm".into(),
            ));
        }
        let question = input["id"].as_str().expect("question id").to_owned();
        self.attempts.lock().push(question.clone());
        if matches!(attempt, Attempt::Refuse) {
            return Err(Undelivered::Refused(
                "These questions have already been answered".into(),
            ));
        }
        let mut messages = self.messages.lock();
        if !messages.iter().any(|(id, _)| *id == question) {
            messages.push((question, format!("{thread_id}:{}", input["answers"])));
        }
        match attempt {
            Attempt::Lost => Err(Undelivered::Unconfirmed(
                "[link] Disconnected from vm".into(),
            )),
            _ => Ok(Value::Null),
        }
    }
}

async fn settle(compose: &Compose, done: impl Fn(&Compose) -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !done(compose) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the outbox settled");
}

fn states(compose: &Compose) -> Vec<PendingState> {
    compose
        .pending()
        .into_iter()
        .map(|pending| pending.state)
        .collect()
}

#[test]
fn a_draft_survives_reopening_and_ignores_older_saves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Compose::open(root.path())?;
    assert!(compose.save_draft(draft("t", "hello wor", 2))?);
    assert!(compose.save_draft(draft("t", "hello world", 3))?);
    assert!(!compose.save_draft(draft("t", "hello", 1))?);
    drop(compose);

    let reopened = Compose::open(root.path())?;
    assert_eq!(reopened.drafts(), vec![draft("t", "hello world", 3)]);
    Ok(())
}

/// Deleting local history deletes every draft, outbox message and answer,
/// on disk and as the window lists them, and nothing comes back on reopening.
#[test]
fn clearing_deletes_every_draft_message_and_answer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("t", "half a thought", 2))?;
    compose.send(outgoing("u", "ship it", "2026-11-01T22:40:00Z"), None)?;
    compose.answer(answer("v", "Which?", "This one")?)?;
    let published = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let seen = published.clone();
    compose.set_listener(move |event| *seen.lock() = Some(event));

    // A malformed draft an earlier run set aside, with its text.
    fs_err::write(
        root.path().join("compose/drafts/old.json.unreadable"),
        "half a secret",
    )?;
    compose.seal();
    assert!(
        compose.save_draft(draft("t", "written back", 3)).is_err(),
        "sealed"
    );
    assert!(
        compose
            .send(outgoing("u", "again", "2026-11-01T22:41:00Z"), None)
            .is_err()
    );
    compose.clear_all()?;
    assert!(compose.drafts().is_empty() && compose.pending().is_empty());
    for dir in ["drafts", "outbox", "answers"] {
        assert_eq!(
            fs_err::read_dir(root.path().join("compose").join(dir))?.count(),
            0,
            "{dir}"
        );
    }
    assert!(compose.save_draft(draft("w", "new", 1))?, "writable again");
    compose.discard_draft("w", 1)?;
    assert!(compose.answers().is_empty());
    assert!(matches!(
        &*published.lock(),
        Some(Event::Outbox { pending, answers }) if pending.is_empty() && answers.is_empty()
    ));
    drop(compose);
    let reopened = Compose::open(root.path())?;
    assert!(reopened.drafts().is_empty() && reopened.pending().is_empty());
    assert!(reopened.answers().is_empty());
    Ok(())
}

#[test]
fn a_message_sent_before_a_restart_is_kept_and_waits_for_a_retry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("t", "ship it", 5))?;
    let message = outgoing("t", "ship it", "2026-11-01T22:40:00Z");
    compose.send(message.clone(), Some(6))?;
    compose.send(message.clone(), Some(6))?;
    drop(compose);

    let reopened = Compose::open(root.path())?;
    let pending = reopened.pending();
    assert_eq!(pending.len(), 1, "a repeated send is one message");
    assert_eq!(pending[0].outgoing.id, message.id);
    assert_eq!(pending[0].outgoing.prompt, "ship it");
    assert_eq!(pending[0].state, PendingState::Failed);
    assert!(
        pending[0]
            .outgoing
            .failed
            .as_deref()
            .is_some_and(|reason| reason.contains("closed")),
        "{pending:?}"
    );
    assert_eq!(reopened.drafts(), vec![draft("t", "", 6)]);
    Ok(())
}

#[test]
fn a_crash_between_the_outbox_write_and_the_composer_clear_finishes_the_clear() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("t", "only once", 5))?;
    compose.save_draft(draft("u", "same words", 5))?;
    drop(compose);
    // The outbox writes landed; the clears did not. `u` is edited again
    // after the next open, to the same words.
    for (thread, prompt) in [("t", "only once"), ("u", "same words")] {
        let mut sent = outgoing(thread, prompt, "2026-11-01T22:40:00Z");
        sent.cleared_rev = Some(6);
        fs_err::write(
            root.path().join(format!("compose/outbox/{}.json", sent.id)),
            serde_json::to_vec(&sent)?,
        )?;
    }
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("u", "same words", 7))?;
    drop(compose);

    let reopened = Compose::open(root.path())?;
    let mut drafts = reopened.drafts();
    drafts.sort_by(|a, b| a.thread_id.cmp(&b.thread_id));
    assert_eq!(drafts, vec![draft("t", "", 6), draft("u", "same words", 7)]);
    assert_eq!(reopened.pending().len(), 2);
    Ok(())
}

#[test]
fn an_unreadable_file_is_kept_aside_rather_than_deleted() -> Result<()> {
    let root = tempfile::tempdir()?;
    drop(Compose::open(root.path())?);
    let broken = root.path().join("compose/drafts/t.json");
    fs_err::write(&broken, "{\"threadId\":\"t\",\"text\":\"half")?;
    let compose = Compose::open(root.path())?;
    assert!(compose.drafts().is_empty());
    assert!(root.path().join("compose/drafts/t.unreadable").exists());
    Ok(())
}

#[tokio::test]
async fn each_message_is_handed_over_once_and_leaves_only_on_the_hosts_answer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    compose.set_listener(move |event| seen.lock().push(event));
    let host = FakeHost::new(&[Attempt::Ok, Attempt::Lost]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    let first = outgoing("t", "first", "2026-11-01T22:40:00Z");
    let second = outgoing("t", "second", "2026-11-01T22:40:01Z");
    compose.send(first.clone(), Some(1))?;
    compose.send(second.clone(), Some(2))?;
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert_eq!(
        *host.attempts.lock(),
        vec![first.id.clone(), second.id.clone(), second.id.clone()],
        "a lost answer is handed over again on its own, under the same request id"
    );
    assert_eq!(host.messages.lock().len(), 2, "the repeat was deduplicated");
    let delivered: Vec<String> = events
        .lock()
        .iter()
        .filter_map(|event| match event {
            Event::Delivered { id, .. } => Some(id.clone()),
            Event::Outbox { .. } => None,
        })
        .collect();
    assert_eq!(delivered, vec![first.id, second.id]);
    assert!(
        fs_err::read_dir(root.path().join("compose/outbox"))?
            .next()
            .is_none()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_outbox_snapshot_drops_a_message_before_its_delivered_event() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let early = Arc::new(Mutex::new(Vec::new()));
    let seen = early.clone();
    let order = Mutex::new((HashSet::new(), HashSet::new()));
    compose.set_listener(move |event| {
        let (listed, delivered) = &mut *order.lock();
        match event {
            Event::Delivered { id, .. } => {
                delivered.insert(id);
            }
            Event::Outbox { pending, .. } => {
                let now: HashSet<String> =
                    pending.into_iter().map(|send| send.outgoing.id).collect();
                seen.lock().extend(
                    listed
                        .difference(&now)
                        .filter(|id| !delivered.contains(*id))
                        .cloned(),
                );
                *listed = now;
            }
        }
    });
    tokio::spawn(compose.clone().deliver(FakeHost::new(&[])));
    let sender = compose.clone();
    tokio::task::spawn_blocking(move || {
        for n in 0..200 {
            let message = outgoing("t", &format!("message {n}"), "2026-11-01T22:40:00Z");
            sender.send(message, Some(n)).unwrap();
        }
    })
    .await?;
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert_eq!(
        *early.lock(),
        Vec::<String>::new(),
        "a snapshot without these reached the window before their Delivered"
    );
    Ok(())
}

#[tokio::test]
async fn a_message_left_from_before_a_restart_is_sent_again_only_on_retry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = FakeHost::new(&[Attempt::Lost, Attempt::Down, Attempt::Down, Attempt::Down]);
    let message = outgoing("t", "applied, ack lost", "2026-11-01T22:40:00Z");
    {
        let compose = Arc::new(Compose::open(root.path())?);
        let delivering = tokio::spawn(compose.clone().deliver(host.clone()));
        compose.send(message.clone(), Some(1))?;
        settle(&compose, |compose| {
            compose
                .pending()
                .first()
                .is_some_and(|pending| pending.outgoing.unconfirmed)
        })
        .await;
        delivering.abort();
        host.script.lock().clear();
    }

    let reopened = Arc::new(Compose::open(root.path())?);
    tokio::spawn(reopened.clone().deliver(host.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(states(&reopened), vec![PendingState::Failed]);
    assert_eq!(
        host.attempts.lock().len(),
        1,
        "nothing is resent on its own"
    );

    reopened.retry(&message.id)?;
    settle(&reopened, |compose| compose.pending().is_empty()).await;
    assert_eq!(host.messages.lock().len(), 1, "delivered exactly once");
    assert_eq!(*host.attempts.lock(), vec![message.id.clone(), message.id]);
    Ok(())
}

#[tokio::test]
async fn a_failed_message_stays_until_retried_or_dismissed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Refuse]);
    *host.host.lock() = None;
    let refused = outgoing("t", "to a retired thread", "2026-11-01T22:40:00Z");
    compose.send(refused.clone(), Some(1))?;
    assert!(
        compose.dismiss(&refused.id).is_err(),
        "a waiting message cannot be dismissed"
    );
    *host.host.lock() = Some("vm".into());
    tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| {
        states(compose) == vec![PendingState::Failed]
    })
    .await;

    assert!(
        compose.pending()[0]
            .outgoing
            .failed
            .as_deref()
            .is_some_and(|reason| reason.contains("Restore this thread"))
    );

    compose.dismiss(&refused.id)?;
    assert!(compose.pending().is_empty());
    assert!(Compose::open(root.path())?.pending().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_released_builds_steer_in_the_outbox_follows_queueing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[]);
    *host.host.lock() = None;
    tokio::spawn(compose.clone().deliver(host.clone()));
    let elsewhere = Outgoing {
        steer: true,
        ..outgoing("t", "for the vm", "2026-11-01T22:40:00Z")
    };
    compose.send(elsewhere.clone(), Some(1))?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(states(&compose), vec![PendingState::Waiting]);
    assert!(
        host.attempts.lock().is_empty(),
        "nothing is sent before the hub answers"
    );

    *host.host.lock() = Some("hub".into());
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert_eq!(*host.steered.lock(), vec![elsewhere.id.clone()]);
    Ok(())
}

#[tokio::test]
async fn a_delivered_message_keeps_its_record_until_the_composer_clear_is_on_disk() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    compose.save_draft(draft("t", "sent once", 5))?;
    let drafts = root.path().join("compose/drafts");
    fs_err::set_permissions(&drafts, std::fs::Permissions::from_mode(0o500))?;
    let message = outgoing("t", "sent once", "2026-11-01T22:40:00Z");
    compose.send(message.clone(), Some(6))?;
    let host = FakeHost::new(&[Attempt::Ok]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert!(
        root.path()
            .join(format!("compose/outbox/{}.json", message.id))
            .exists(),
        "the record stays while the clear could not be written"
    );
    fs_err::set_permissions(&drafts, std::fs::Permissions::from_mode(0o700))?;

    let reopened = Compose::open(root.path())?;
    assert_eq!(
        reopened.drafts(),
        vec![draft("t", "", 6)],
        "the sent text never comes back"
    );
    assert_eq!(host.messages.lock().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_send_with_no_local_draft_still_records_its_clear() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let drafts = root.path().join("compose/drafts");
    fs_err::set_permissions(&drafts, std::fs::Permissions::from_mode(0o500))?;
    let message = outgoing("t", "seeded by the host", "2026-11-01T22:40:00Z");
    compose.send(message.clone(), Some(1))?;
    let host = FakeHost::new(&[Attempt::Ok]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| compose.pending().is_empty()).await;
    let record = root
        .path()
        .join(format!("compose/outbox/{}.json", message.id));
    assert!(record.exists(), "no local draft is not a finished clear");
    fs_err::set_permissions(&drafts, std::fs::Permissions::from_mode(0o700))?;

    let reopened = Compose::open(root.path())?;
    assert_eq!(
        reopened.drafts(),
        vec![Draft {
            host: "vm".into(),
            ..draft("t", "", 1)
        }],
        "a legacy host draft cannot come back"
    );
    Ok(())
}

#[test]
fn a_dismissed_draft_leaves_disk_and_no_other_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("gone", "rescue me", 1))?;
    compose.save_draft(draft("kept", "stay", 1))?;
    drop(compose);
    let reopened = Compose::open(root.path())?;
    reopened.save_draft(draft("gone", "rescue me and more", 2))?;
    assert!(!reopened.discard_draft("gone", 1)?, "a newer edit is kept");
    assert!(reopened.discard_draft("gone", 2)?);
    assert_eq!(reopened.drafts(), vec![draft("kept", "stay", 1)]);
    assert_eq!(
        Compose::open(root.path())?.drafts(),
        vec![draft("kept", "stay", 1)]
    );
    Ok(())
}

#[test]
fn a_move_waits_for_the_outbox_and_for_drafts_with_attachments() -> Result<()> {
    let root = tempfile::tempdir()?;
    crate::compose::require_movable(root.path(), "moving it")?;
    let compose = Compose::open(root.path())?;
    compose.save_draft(draft("cleared", "", 1))?;
    crate::compose::require_movable(root.path(), "moving it")?;
    compose.save_draft(draft("text-only", "typed for this host", 1))?;
    let refused = crate::compose::require_movable(root.path(), "moving it")
        .expect_err("a text draft blocks the move");
    assert!(format!("{refused:#}").contains("1 unsent draft(s)"));
    compose.save_draft(draft("text-only", "", 2))?;
    compose.save_draft(Draft {
        attachments: vec![Attachment {
            path: "/Users/ada/shot.png".into(),
            name: "shot.png".into(),
            media_type: "image/png".into(),
        }],
        ..draft("with-file", "", 2)
    })?;
    let refused = crate::compose::require_movable(root.path(), "moving it")
        .expect_err("a draft with a local file blocks the move");
    assert!(format!("{refused:#}").contains("1 unsent draft(s)"));
    compose.save_draft(draft("with-file", "", 3))?;
    compose.send(outgoing("t", "not there yet", "2026-11-01T22:40:00Z"), None)?;
    let refused = crate::compose::require_movable(root.path(), "moving it")
        .expect_err("a pending message blocks the move");
    assert!(format!("{refused:#}").contains("1 message(s)"));
    Ok(())
}

#[tokio::test]
async fn a_message_sent_while_the_link_is_down_waits_and_arrives_once_on_its_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Down, Attempt::Down]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    let first = outgoing("t", "while offline", "2026-11-01T22:40:00Z");
    let second = outgoing("t", "after it", "2026-11-01T22:40:01Z");
    compose.send(first.clone(), Some(1))?;
    compose.send(second.clone(), Some(2))?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !states(&compose).contains(&PendingState::Failed),
        "a link failure is never shown as not sent"
    );
    settle(&compose, |compose| compose.pending().is_empty()).await;
    let held: Vec<String> = host
        .messages
        .lock()
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(
        held,
        vec![first.id, second.id],
        "each arrives once, in order"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_message_waiting_through_a_long_drop_retries_at_most_every_few_seconds() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Down; 7]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    let sent = tokio::time::Instant::now();
    compose.send(
        outgoing("t", "during the drop", "2026-11-01T22:40:00Z"),
        Some(1),
    )?;
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert!(
        sent.elapsed() <= Duration::from_secs(28),
        "seven failed attempts back off 1, 2, 4, then 5 s each: {:?}",
        sent.elapsed()
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_message_waiting_on_the_link_goes_out_as_soon_as_it_is_woken() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Down; 4]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    compose.send(
        outgoing("t", "during the drop", "2026-11-01T22:40:00Z"),
        Some(1),
    )?;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !host.script.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let woken = tokio::time::Instant::now();
    compose.wake();
    settle(&compose, |compose| compose.pending().is_empty()).await;
    assert!(
        woken.elapsed() < Duration::from_secs(1),
        "the link came back: the message goes now, not after the backoff: {:?}",
        woken.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn a_thread_whose_host_is_down_holds_back_only_its_own_messages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Down, Attempt::Ok, Attempt::Down, Attempt::Down]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    let offline = outgoing("on-the-vm", "waits", "2026-11-01T22:40:00Z");
    let local = outgoing("on-this-mac", "goes", "2026-11-01T22:40:01Z");
    compose.send(offline.clone(), Some(1))?;
    compose.send(local.clone(), Some(2))?;
    settle(&compose, |_| {
        host.messages.lock().iter().any(|(id, _)| *id == local.id)
    })
    .await;
    assert!(
        compose
            .pending()
            .iter()
            .any(|pending| pending.outgoing.id == offline.id),
        "the offline thread's message still waits"
    );
    settle(&compose, |compose| compose.pending().is_empty()).await;
    Ok(())
}

#[tokio::test]
async fn only_a_host_refusal_is_not_sent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Refuse]);
    tokio::spawn(compose.clone().deliver(host.clone()));
    compose.send(outgoing("t", "refused", "2026-11-01T22:40:00Z"), None)?;
    settle(&compose, |compose| {
        states(compose) == vec![PendingState::Failed]
    })
    .await;
    assert!(!compose.pending()[0].outgoing.unconfirmed);
    Ok(())
}

fn answer(thread: &str, question: &str, text: &str) -> Result<OutgoingAnswer> {
    Ok(OutgoingAnswer {
        id: uuid::Uuid::new_v4().to_string(),
        host: "vm".into(),
        thread_id: thread.into(),
        question: question.into(),
        answers: serde_json::from_value(json!({(question): {"text": text}}))?,
        note: None,
        created_at: chrono::Utc::now().to_rfc3339(),
        failed: None,
    })
}

/// An answer submitted while the daemon restarts is kept, handed over again
/// on its own once the host is back, and recorded once; it never waits for
/// a Retry and never shows as a failed message.
#[tokio::test]
async fn an_answer_submitted_during_a_daemon_restart_arrives_once_on_its_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Down, Attempt::Down, Attempt::Lost]);
    compose.answer(answer("t", "q3", "third")?)?;
    compose.answer(answer("t", "q1", "first")?)?;
    assert_eq!(compose.answers().len(), 2, "on disk before any delivery");
    assert!(compose.pending().is_empty(), "an answer is never a message");
    let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| compose.answers().is_empty()).await;
    deliverer.abort();
    assert_eq!(
        host.messages
            .lock()
            .iter()
            .map(|(question, _)| question.as_str())
            .collect::<Vec<_>>(),
        vec!["q3", "q1"],
        "each answer is recorded once, in submission order"
    );
    assert!(
        host.attempts.lock().len() >= 3,
        "the lost reply was handed over again"
    );
    Ok(())
}

/// An answer the app closed on is handed over at the next launch, not left
/// waiting for a Retry. A refused answer stays, marked failed, until the
/// question is submitted again, which replaces it, or it is dismissed. An
/// answer for a thread another host owns goes through the hub like any
/// other: the hub routes it to the owner by the thread.
#[tokio::test]
async fn an_answer_left_by_a_closed_app_is_delivered_and_a_refusal_is_kept() -> Result<()> {
    let root = tempfile::tempdir()?;
    let left = answer("t", "q1", "first")?;
    Compose::open(root.path())?.answer(left.clone())?;
    let compose = Arc::new(Compose::open(root.path())?);
    assert_eq!(compose.answers(), vec![left]);
    let host = FakeHost::new(&[Attempt::Ok, Attempt::Ok, Attempt::Refuse, Attempt::Ok]);
    let elsewhere = OutgoingAnswer {
        host: "laptop".into(),
        thread_id: "peer-thread".into(),
        ..answer("t", "q4", "other host")?
    };
    compose.answer(elsewhere.clone())?;
    let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| compose.answers().is_empty()).await;
    assert_eq!(
        host.messages
            .lock()
            .iter()
            .map(|(question, _)| question.as_str())
            .collect::<Vec<_>>(),
        vec!["q1", "q4"],
        "the peer thread's answer went through the hub by its thread"
    );

    let refused = answer("t", "q2", "may have run")?;
    compose.answer(refused.clone())?;
    settle(&compose, |compose| {
        compose
            .answers()
            .iter()
            .any(|held| held.id == refused.id && held.failed.is_some())
    })
    .await;
    assert_eq!(
        Compose::open(root.path())?.answers().len(),
        1,
        "a refused answer is kept on disk"
    );
    let again = answer("t", "q2", "may have run")?;
    compose.answer(again)?;
    settle(&compose, |compose| compose.answers().is_empty()).await;
    deliverer.abort();
    assert_eq!(
        host.messages
            .lock()
            .iter()
            .map(|(question, _)| question.as_str())
            .collect::<Vec<_>>(),
        vec!["q1", "q4", "q2"]
    );

    let dismissed = OutgoingAnswer {
        failed: Some("Question not found in this thread".into()),
        ..answer("t", "q5", "gone")?
    };
    compose.answer(dismissed.clone())?;
    let pending = answer("t", "q6", "not refused")?;
    compose.answer(pending.clone())?;
    assert!(
        compose.dismiss_answer(&pending.id).is_err(),
        "only a refused answer is dismissed"
    );
    compose.dismiss_answer(&dismissed.id)?;
    assert_eq!(Compose::open(root.path())?.answers(), vec![pending]);
    Ok(())
}

/// Against a host that does not record a repeated answer without side
/// effects, an answer that may have arrived is not handed over again: it
/// stays, marked failed, for the user to check the thread and resubmit or
/// dismiss.
#[tokio::test]
async fn an_unconfirmed_answer_is_not_repeated_to_a_host_without_answer_retries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[Attempt::Lost]);
    *host.retries.lock() = Some(false);
    let lost = answer("t", "q1", "first")?;
    compose.answer(lost.clone())?;
    let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| {
        compose.answers().iter().all(|held| held.failed.is_some())
    })
    .await;
    deliverer.abort();
    assert_eq!(
        *host.attempts.lock(),
        vec!["q1".to_owned()],
        "handed over once"
    );
    let kept = compose.answers();
    assert_eq!(kept.len(), 1);
    assert!(
        kept[0]
            .failed
            .as_deref()
            .is_some_and(|reason| reason.contains("may have recorded")),
        "{kept:?}"
    );
    Ok(())
}

/// An answer left by a closed app waits while the connection has not said
/// whether the host records repeats safely, and is handed over once it has.
#[tokio::test]
async fn a_restored_answer_waits_for_the_hosts_capabilities() -> Result<()> {
    let root = tempfile::tempdir()?;
    let left = answer("t", "q1", "first")?;
    Compose::open(root.path())?.answer(left.clone())?;
    let compose = Arc::new(Compose::open(root.path())?);
    let host = FakeHost::new(&[]);
    *host.retries.lock() = None;
    let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        host.attempts.lock().is_empty(),
        "nothing is handed over before the hello"
    );
    assert_eq!(compose.answers(), vec![left], "kept and not failed");
    *host.retries.lock() = Some(true);
    settle(&compose, |compose| compose.answers().is_empty()).await;
    deliverer.abort();
    assert_eq!(*host.attempts.lock(), vec!["q1".to_owned()]);
    Ok(())
}

/// An answer cleared while an earlier one is being handed over is not handed
/// over: deleting local history drops every answer not yet delivered.
#[tokio::test]
async fn an_answer_cleared_during_a_delivery_is_not_handed_over() -> Result<()> {
    #[derive(Clone, Default)]
    struct Gated {
        entered: Arc<tokio::sync::Notify>,
        open: Arc<tokio::sync::Notify>,
        handed: Arc<Mutex<Vec<String>>>,
    }
    impl Transport for Gated {
        fn host(&self) -> Option<String> {
            Some("vm".into())
        }
        async fn act(&self, action: Action) -> Result<Value, Undelivered> {
            panic!("unexpected action {action:?}")
        }
        fn retries_answers(&self) -> Option<bool> {
            Some(true)
        }
        async fn workflow(
            &self,
            _thread_id: String,
            _operation: &'static str,
            input: Value,
        ) -> Result<Value, Undelivered> {
            let first = {
                let mut handed = self.handed.lock();
                handed.push(input["id"].as_str().unwrap_or_default().to_owned());
                handed.len() == 1
            };
            if first {
                self.entered.notify_one();
                self.open.notified().await;
            }
            Ok(Value::Null)
        }
    }
    let root = tempfile::tempdir()?;
    let compose = Arc::new(Compose::open(root.path())?);
    compose.answer(answer("a", "First?", "1")?)?;
    compose.answer(answer("b", "Second?", "2")?)?;
    let host = Gated::default();
    let delivering = tokio::spawn(compose.clone().deliver(host.clone()));
    host.entered.notified().await;
    compose.clear_all()?;
    host.open.notify_one();
    // An answer given after the clear is handed over once the batch is done.
    compose.answer(answer("c", "Third?", "3")?)?;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !host.handed.lock().iter().any(|id| id == "Third?") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let handed = host.handed.lock().clone();
    assert_eq!(handed.len(), 2, "{handed:?}");
    assert_eq!(handed[1], "Third?");
    delivering.abort();
    Ok(())
}

/// Clearing everything for a deletion changes only the compose store's own
/// folders: a compose store that is a link goes as a link, and nothing it
/// points at is touched.
#[test]
fn clearing_everything_never_goes_through_a_link() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let window = dir.path().join("window");
    let outside = dir.path().join("outside");
    fs_err::create_dir_all(&window)?;
    fs_err::create_dir_all(&outside)?;
    symlink(&outside, window.join("compose"))?;
    let compose = Compose::open(&window)?;
    // What lies where the link points, written once the store is open.
    fs_err::write(outside.join("drafts/keep.json"), "mine")?;
    compose.clear_all()?;
    assert_eq!(
        fs_err::read_to_string(outside.join("drafts/keep.json"))?,
        "mine"
    );
    let store = fs_err::symlink_metadata(window.join("compose"))?;
    assert!(store.is_dir() && !store.is_symlink(), "a store of its own");
    Ok(())
}

/// An answer with pictures waits in the outbox under a name a build from
/// before answers carried pictures does not read: that build would read it
/// without its pictures, hand over the rest, and remove it. This build reads
/// it back whole after a restart, hands it over with its pictures, and
/// removes the file. An answer without pictures is kept as before.
#[tokio::test]
async fn an_answer_with_pictures_waits_where_an_earlier_build_does_not_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    let answers = root.path().join("compose/answers");
    let names = || -> Result<Vec<String>> {
        let mut names: Vec<String> = fs_err::read_dir(&answers)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?;
        names.sort();
        Ok(names)
    };
    // What a build from before reads: the `.json` files, each as an answer
    // with no pictures in it.
    let earlier_build_reads = || -> Result<Vec<String>> {
        Ok(names()?
            .into_iter()
            .filter(|name| name.ends_with(".json"))
            .collect())
    };
    let picture =
        json!({"path": "/data/attachments/a.png", "name": "a.png", "mediaType": "image/png"});
    let pictured = OutgoingAnswer {
        answers: serde_json::from_value(
            json!({"q1": {"text": "As pictured", "attachments": [picture]}}),
        )?,
        ..answer("t", "q1", "")?
    };
    let plain = answer("t", "q2", "typed")?;
    {
        let compose = Compose::open(root.path())?;
        compose.answer(pictured.clone())?;
        compose.answer(plain.clone())?;
    }
    assert_eq!(
        earlier_build_reads()?,
        vec![format!("{}.json", plain.id)],
        "an earlier build reads the answer without pictures only"
    );
    assert_eq!(names()?.len(), 2);

    let compose = Arc::new(Compose::open(root.path())?);
    let mut restored = compose.answers();
    restored.sort_by(|a, b| a.question.cmp(&b.question));
    assert_eq!(restored, vec![pictured.clone(), plain.clone()]);

    // Refused, it stays under the same name; dismissed, it is gone.
    let host = FakeHost::new(&[Attempt::Refuse, Attempt::Refuse]);
    let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
    settle(&compose, |compose| {
        compose.answers().iter().all(|held| held.failed.is_some())
    })
    .await;
    deliverer.abort();
    assert_eq!(
        earlier_build_reads()?,
        vec![format!("{}.json", plain.id)],
        "a refused answer with pictures is still out of an earlier build's reach"
    );
    assert_eq!(names()?.len(), 2);
    compose.dismiss_answer(&pictured.id)?;
    assert_eq!(names()?, vec![format!("{}.json", plain.id)]);
    Ok(())
}

/// A form's note waits under a name no build from before notes reads, and
/// reaches the host whole: apart from the answers where the host takes
/// notes, folded into an answer's text where it does not, never dropped.
#[tokio::test]
async fn a_forms_note_reaches_a_host_with_or_without_notes() -> Result<()> {
    #[derive(Clone, Default)]
    struct Noting {
        notes: Arc<Mutex<Option<bool>>>,
        handed: Arc<Mutex<Vec<Value>>>,
    }
    impl Transport for Noting {
        fn host(&self) -> Option<String> {
            Some("vm".into())
        }
        async fn act(&self, action: Action) -> Result<Value, Undelivered> {
            panic!("unexpected action {action:?}")
        }
        fn retries_answers(&self) -> Option<bool> {
            Some(true)
        }
        fn takes_answer_notes(&self) -> Option<bool> {
            *self.notes.lock()
        }
        async fn workflow(
            &self,
            _thread_id: String,
            _operation: &'static str,
            input: Value,
        ) -> Result<Value, Undelivered> {
            self.handed.lock().push(input);
            Ok(Value::Null)
        }
    }
    for notes in [true, false] {
        let root = tempfile::tempdir()?;
        let compose = Arc::new(Compose::open(root.path())?);
        let noted = OutgoingAnswer {
            note: Some("Two of us arrive late".into()),
            ..answer("t", "q1", "Lakeside")?
        };
        compose.answer(noted.clone())?;
        let names: Vec<String> = fs_err::read_dir(root.path().join("compose/answers"))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?;
        assert_eq!(names, vec![format!("{}.noted", noted.id)]);
        // This build reads it back whole after a restart.
        drop(compose);
        let compose = Arc::new(Compose::open(root.path())?);
        assert_eq!(compose.answers(), vec![noted]);

        // While the host's builds are not known, the answer waits, whole.
        let host = Noting::default();
        *host.notes.lock() = None;
        let deliverer = tokio::spawn(compose.clone().deliver(host.clone()));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            host.handed.lock().is_empty(),
            "nothing is folded before the hello"
        );
        assert_eq!(compose.answers().len(), 1);
        *host.notes.lock() = Some(notes);
        settle(&compose, |compose| compose.answers().is_empty()).await;
        deliverer.abort();
        let handed = host.handed.lock().clone();
        assert_eq!(handed.len(), 1);
        let text = handed[0]["answers"]["q1"]["text"]
            .as_str()
            .unwrap_or_default();
        if notes {
            assert_eq!(handed[0]["note"], "Two of us arrive late");
            assert_eq!(text, "Lakeside");
        } else {
            assert!(handed[0].get("note").is_none(), "{:?}", handed[0]);
            assert_eq!(
                text,
                format!(
                    "Lakeside\n\n{}Two of us arrive late",
                    crate::questions::FORM_NOTE_LABEL
                )
            );
        }
    }
    Ok(())
}
