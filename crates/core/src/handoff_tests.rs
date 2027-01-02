use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State, WeakCore},
    config::Config,
    model::{SetupState, Status, Workspace},
    peers::Peer,
    session::{CallPolicy, Request, handle_in, handle_in_with_policy},
    store::{Store, rows},
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    core_with(root, Arc::new(Silent))
}

/// Every event a core emitted, to a window, a phone or a linked host.
#[derive(Default)]
struct Emitted(parking_lot::Mutex<Vec<String>>);

impl Events for Emitted {
    fn emit(&self, event: &str, payload: Value) -> Result<()> {
        self.0.lock().push(format!("{event} {payload}"));
        Ok(())
    }
}

fn core_with(root: &Path, events: Arc<dyn Events>) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
}

/// How a linked peer answers: as its daemon would, or refusing.
enum Answer {
    Runs(WeakCore),
    /// Runs on the linked daemon, and keeps each request as it was sent and
    /// each answer as it came back.
    Records(WeakCore, Arc<parking_lot::Mutex<Vec<String>>>),
    Refuses,
}

/// A link to another daemon whose hello named `capabilities`.
struct Link {
    answer: Answer,
    from: String,
    capabilities: Vec<&'static str>,
    /// This end dialed the link, so it has a data connection.
    dialed: bool,
}

impl crate::peers::Session for Link {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match &self.answer {
                Answer::Runs(peer) => {
                    let peer = peer.upgrade().context("the linked daemon is gone")?;
                    handle_in(&peer, Actor::Peer(self.from.clone()), request, None).await
                }
                Answer::Records(peer, sent) => {
                    sent.lock().push(serde_json::to_string(&request)?);
                    let peer = peer.upgrade().context("the linked daemon is gone")?;
                    let answer =
                        handle_in(&peer, Actor::Peer(self.from.clone()), request, None).await;
                    sent.lock().push(match &answer {
                        Ok(answer) => answer.to_string(),
                        Err(error) => format!("{error:#}"),
                    });
                    answer
                }
                Answer::Refuses => anyhow::bail!("the disk is full"),
            }
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.capabilities}})
    }

    fn data_lane(&self) -> bool {
        self.dialed
    }
}

fn host(core: &Core) -> String {
    core.state.store.lock().host.clone()
}

/// Links `from` to `to` under the name `name`, answering as `answer`,
/// over a link `from` dialed.
fn link(from: &Core, to: &Core, name: &str, answer: Answer, capabilities: Vec<&'static str>) {
    link_as(from, to, name, answer, capabilities, true);
}

fn link_as(
    from: &Core,
    to: &Core,
    name: &str,
    answer: Answer,
    capabilities: Vec<&'static str>,
    dialed: bool,
) {
    from.state
        .peers
        .register(Arc::new(Peer::new(
            host(to),
            name.into(),
            Arc::new(Link {
                answer,
                from: host(from),
                capabilities,
                dialed,
            }),
        )))
        .unwrap();
}

const HANDOFF: [&str; 2] = [
    crate::session::HOSTS_CAPABILITY,
    crate::link::wire::THREAD_HANDOFF,
];

/// A thread with two exchanged messages, a scratchpad, saved
/// instructions, a queued message, and a PR.
fn source(core: &Core) -> Result<String> {
    source_in(core, workspace("/home/a/code/repo", None, None))
}

fn workspace(cwd: &str, repository: Option<&str>, branch: Option<&str>) -> Workspace {
    Workspace {
        cwd: cwd.into(),
        repository: repository.map(str::to_owned),
        branch: branch.map(str::to_owned),
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

/// `source` on `workspace`.
fn source_in(core: &Core, workspace: Workspace) -> Result<String> {
    let mut store = core.state.store.lock();
    let id = Uuid::new_v4().to_string();
    store.create(&id, "Source", workspace)?;
    for text in ["first", "second"] {
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":text,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
        store.event(&json!({"kind":"item","threadId":id,"item":{"id":text,"threadId":id,"kind":"user","text":text,"state":"complete"}}))?;
    }
    let image = core.state.root.join("attachments").join("shot.png");
    fs_err::create_dir_all(image.parent().unwrap())?;
    fs_err::write(&image, b"png bytes")?;
    let capture = core.state.root.join("captures").join(&id).join("out.txt");
    fs_err::create_dir_all(capture.parent().unwrap())?;
    fs_err::write(&capture, b"capture bytes")?;
    let attached = format!(
        "see image\nAttached file: {}\n(full output: {})",
        image.display(),
        capture.display()
    );
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":"third","role":"user","content":[{"type":"input_text","text":attached}]}}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"third","threadId":id,"kind":"user","text":"see image","state":"complete",
        "attachments":[{"path":image,"name":"shot.png","mediaType":"image/png"}]}}))?;
    store.set_scratchpad(&id, "open loops", 0)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.instructions','Be brief') WHERE id=?1",
        [&id],
    )?;
    store.enqueue(&id, "later".into(), Vec::new(), Vec::new())?;
    store.conn.execute(
        "INSERT INTO prs VALUES('https://github.com/a/b/pull/1',?1,json_object('url','https://github.com/a/b/pull/1','threadId',?1))",
        [&id],
    )?;
    Ok(id)
}

/// Everything thread `id` holds on `core` but the log of actions taken on
/// it, to compare before and after.
fn footprint(core: &Core, id: &str) -> Result<Vec<Value>> {
    let store = core.state.store.lock();
    let mut rows_of = rows(
        &store.conn,
        "SELECT body FROM threads WHERE id=?1 UNION ALL SELECT body FROM items WHERE thread_id=?1 UNION ALL SELECT body FROM queued_messages WHERE thread_id=?1 UNION ALL SELECT body FROM prs WHERE thread_id=?1",
        [id],
    )?;
    rows_of.push(json!(
        rows(
            &store.conn,
            "SELECT json_object('n',count(*)) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')!='action'",
            [id]
        )?
    ));
    Ok(rows_of)
}

/// Every thread `core` holds, owned or not.
fn all(core: &Core) -> Result<Vec<String>> {
    Ok(core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .map(|thread| thread.id)
        .collect())
}

/// The threads `core` owns.
fn owned(core: &Core) -> Result<Vec<String>> {
    let store = core.state.store.lock();
    Ok(store
        .threads()?
        .into_iter()
        .filter(|thread| store.owns(thread))
        .map(|thread| thread.id)
        .collect())
}

fn texts(core: &Core, id: &str) -> Result<Vec<Value>> {
    rows(
        &core.state.store.lock().conn,
        "SELECT json_quote(json_extract(body,'$.text')) FROM items WHERE thread_id=?1 ORDER BY seq",
        [id],
    )
}

async fn fork_to(a: &Core, id: &str, item: Option<&str>, b: &Core) -> Result<Value> {
    dispatch(
        a,
        Actor::User,
        Action::ForkToHost {
            id: id.into(),
            item: item.map(str::to_owned),
            host: host(b),
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_to_another_host_is_that_hosts_thread_and_leaves_the_source_as_it_was() -> Result<()>
{
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let id = source(&a)?;
    let before = footprint(&a, &id)?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let fork_id = fork["id"].as_str().unwrap().to_owned();
    assert_ne!(fork_id, id);
    assert_eq!(
        owned(&b)?,
        vec![fork_id.clone()],
        "the fork is the target's thread"
    );
    let thread = b.state.store.lock().thread(&fork_id)?;
    assert_eq!(thread.host, host(&b));
    assert_eq!(thread.status, Status::Idle);
    assert!(
        thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Failed),
        "a folder on the source is not taken as one here"
    );
    assert!(
        thread.title.starts_with("Source (from "),
        "{}",
        thread.title
    );
    assert_eq!(thread.scratchpad, "open loops");
    assert_eq!(thread.instructions, "Be brief");
    assert_eq!(
        texts(&b, &fork_id)?,
        texts(&a, &id)?,
        "the whole transcript went"
    );
    let store = b.state.store.lock();
    assert!(
        store.queued(Some(&fork_id))?.is_empty(),
        "queued work stays with the source"
    );
    let prs: i64 = store
        .conn
        .query_row("SELECT count(*) FROM prs", [], |row| row.get(0))?;
    assert_eq!(prs, 0, "PR ownership stays with the source");
    drop(store);
    let attached = rows(
        &b.state.store.lock().conn,
        "SELECT json_quote(json_extract(body,'$.attachments[0].path')) FROM items WHERE thread_id=?1 AND id='third'",
        [&fork_id],
    )?;
    let attached = attached[0].as_str().unwrap();
    assert!(
        attached.starts_with(b_root.path().to_str().unwrap()),
        "{attached}"
    );
    assert_eq!(
        fs_err::read(attached)?,
        b"png bytes",
        "the attached file went with it"
    );
    let history = serde_json::to_string(&b.state.store.lock().history(&fork_id)?.active)?;
    let b_needle = serde_json::to_string(&format!("Attached file: {}", b_root.path().display()))?;
    let a_needle = serde_json::to_string(a_root.path().to_str().unwrap())?;
    assert!(
        history.contains(&b_needle[1..b_needle.len() - 1])
            && !history.contains(&a_needle[1..a_needle.len() - 1]),
        "the model reads the attached file where it now is: {history}"
    );
    let carried: Vec<Vec<u8>> = fs_err::read_dir(b_root.path().join("attachments"))?
        .map(|entry| fs_err::read(entry?.path()).map_err(Into::into))
        .collect::<Result<_>>()?;
    assert!(
        carried.contains(&b"capture bytes".to_vec()),
        "the thread's captures went with it"
    );
    assert_eq!(footprint(&a, &id)?, before, "the source is untouched");
    assert_eq!(owned(&a)?, vec![id], "no fork is left behind on the source");
    assert!(
        a.state
            .store
            .lock()
            .thread(&fork_id)
            .is_ok_and(|row| row.host == host(&b)),
        "the source's host holds the fork as the target's"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_to_another_host_through_a_message_ends_at_that_message() -> Result<()> {
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let id = source(&a)?;

    let fork = fork_to(&a, &id, Some("first"), &b).await?;

    assert_eq!(
        texts(&b, fork["id"].as_str().unwrap())?,
        vec![json!("first")]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_dialed_the_owner_fetches_the_thread_over_its_own_link() -> Result<()> {
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link_as(
        &a,
        &b,
        "b",
        Answer::Runs(b.downgrade()),
        HANDOFF.to_vec(),
        false,
    );
    link(&b, &a, "a", Answer::Runs(a.downgrade()), HANDOFF.to_vec());
    let id = source(&a)?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let fork_id = fork["id"].as_str().unwrap();
    assert_eq!(owned(&b)?, vec![fork_id.to_owned()]);
    assert_eq!(texts(&b, fork_id)?, texts(&a, &id)?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_fork_to_another_host_leaves_both_hosts_as_they_were() -> Result<()> {
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Refuses, HANDOFF.to_vec());
    let id = source(&a)?;
    let before = footprint(&a, &id)?;

    let refused = fork_to(&a, &id, None, &b).await;

    assert!(
        format!("{:#}", refused.unwrap_err()).contains("the disk is full"),
        "the target's reason reaches the window"
    );
    assert_eq!(footprint(&a, &id)?, before);
    assert_eq!(all(&a)?, vec![id], "no transient fork survives a refusal");
    assert!(owned(&b)?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_thread_handoff_is_asked_to_update() -> Result<()> {
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(
        &a,
        &b,
        "old-vm",
        Answer::Runs(b.downgrade()),
        vec![crate::session::HOSTS_CAPABILITY],
    );
    let id = source(&a)?;

    let refused = fork_to(&a, &id, None, &b).await;

    assert!(
        format!("{:#}", refused.unwrap_err()).contains("Update River Pilot on old-vm"),
        "an older peer is named for an update"
    );
    assert_eq!(owned(&a)?, vec![id]);
    assert!(owned(&b)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_import_is_refused_from_anything_but_a_linked_daemon() -> Result<()> {
    let root = tempfile::tempdir()?;
    let b = core(root.path())?;
    let refused = handle_in(
        &b,
        Actor::RemoteControl,
        Request::ImportThread {
            manifest: json!({}),
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
        None,
    )
    .await;
    assert!(refused.is_err());
    Ok(())
}

/// Marks `id`'s move to host `b` pending, or ends it at a newer lease.
fn moving(core: &Core, id: &str, pending: bool) -> Result<()> {
    let store = core.state.store.lock();
    let mut thread = store.thread(id)?;
    thread.moved_to = pending.then(|| crate::model::MovedTo {
        host: "b".into(),
        name: "b".into(),
        at: String::new(),
        pending: true,
    });
    thread.lease += 1;
    store.save_thread(&thread)?;
    Ok(())
}

fn blank(core: &Core, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        title,
        Workspace {
            cwd: "/home/a".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn inbox(core: &Core, id: &str) -> Result<Vec<Value>> {
    rows(
        &core.state.store.lock().conn,
        "SELECT json_quote(json_extract(body,'$.text')) FROM peer_inbox WHERE recipient=?1 ORDER BY seq",
        [id],
    )
}

fn post(core: &Core, to: &Core, from: &str, recipient: &str, text: &str) -> Result<()> {
    core.state.store.lock().peer_outbox_push(
        &host(to),
        &json!({"op": "post_peer", "recipient": recipient, "event": {
            "id": Uuid::new_v4().to_string(), "from": from, "requestId": null,
            "kind": "message", "text": text, "at": "2026-11-18T00:00:00Z"
        }}),
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_event_for_a_moving_thread_waits_with_its_sender_and_holds_up_no_other() -> Result<()>
{
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let (pending, other) = (blank(&b, "Pending")?, blank(&b, "Other")?);
    moving(&b, &pending, true)?;
    for (recipient, text) in [(&pending, "first"), (&pending, "second"), (&other, "third")] {
        post(&a, &b, "sender", recipient, text)?;
    }

    crate::peers::deliver_outbox(&a, &host(&b)).await?;

    assert_eq!(
        inbox(&b, &other)?,
        vec![json!("third")],
        "the other thread's event arrives"
    );
    assert!(
        inbox(&b, &pending)?.is_empty(),
        "the moving thread takes none"
    );
    assert_eq!(
        a.state.store.lock().peer_outbox_pending(&host(&b))?.len(),
        2,
        "its sender keeps both"
    );
    moving(&b, &pending, false)?;
    crate::peers::deliver_outbox(&a, &host(&b)).await?;
    assert_eq!(
        inbox(&b, &pending)?,
        vec![json!("first"), json!("second")],
        "in order, once the move ends"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moving_sender_still_learns_its_recipient_was_deleted_once_the_move_ends() -> Result<()> {
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let (sender, gone) = (blank(&a, "Sender")?, blank(&b, "Gone")?);
    b.state.store.lock().mark_deleted(&gone)?;
    post(&a, &b, &sender, &gone, "hello")?;
    let pending = |a: &Core| a.state.store.lock().peer_outbox_pending(&host(&b));
    let (_, row) = pending(&a)?.remove(0);
    moving(&a, &sender, true)?;

    crate::peers::deliver_outbox(&a, &host(&b)).await?;
    assert!(inbox(&a, &sender)?.is_empty(), "no notice while it moves");
    assert_eq!(pending(&a)?.len(), 1, "the event stays to tell it later");

    moving(&a, &sender, false)?;
    crate::peers::deliver_outbox(&a, &host(&b)).await?;
    assert_eq!(
        inbox(&a, &sender)?.len(),
        1,
        "the notice arrives once the move ends"
    );
    assert!(pending(&a)?.is_empty());

    a.state.store.lock().peer_outbox_push(&host(&b), &row)?;
    crate::peers::deliver_outbox(&a, &host(&b)).await?;
    assert_eq!(
        inbox(&a, &sender)?.len(),
        1,
        "a redelivery stores no second notice"
    );
    assert!(pending(&a)?.is_empty());
    Ok(())
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// An origin with one commit on `main`, host a's checkout of it with a
/// worktree on `branch` one commit ahead, and host b's own checkout.
struct Repos {
    _dir: tempfile::TempDir,
    origin: String,
    origin_dir: std::path::PathBuf,
    a_checkout: std::path::PathBuf,
    a_worktree: std::path::PathBuf,
    b_checkout: std::path::PathBuf,
}

fn repos(branch: &str, pushed: bool) -> Result<Repos> {
    let dir = tempfile::tempdir()?;
    let root =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(dir.path())?);
    git(&root, &["init", "--bare", "-b", "main", "origin.git"])?;
    let origin_dir = root.join("origin.git");
    let origin = if cfg!(windows) {
        format!(
            "file:///{}",
            origin_dir.to_string_lossy().replace('\\', "/")
        )
    } else {
        origin_dir.to_string_lossy().into_owned()
    };
    let a_checkout = root.join("a").join("repo");
    fs_err::create_dir_all(&a_checkout)?;
    git(&a_checkout, &["init", "-b", "main"])?;
    fs_err::write(a_checkout.join("README"), "hi")?;
    git(&a_checkout, &["add", "."])?;
    git(&a_checkout, &["commit", "-m", "init"])?;
    git(&a_checkout, &["remote", "add", "origin", &origin])?;
    git(&a_checkout, &["push", "-u", "origin", "main"])?;
    let a_worktree = root.join("a").join("repo-work");
    git(
        &a_checkout,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            &a_worktree.to_string_lossy(),
        ],
    )?;
    fs_err::write(a_worktree.join("WORK"), "done")?;
    git(&a_worktree, &["add", "."])?;
    git(&a_worktree, &["commit", "-m", "work"])?;
    if pushed {
        git(&a_worktree, &["push", "-u", "origin", branch])?;
    }
    let b_checkout = root.join("b").join("repo");
    fs_err::create_dir_all(b_checkout.parent().unwrap())?;
    git(&root, &["clone", &origin, &b_checkout.to_string_lossy()])?;
    Ok(Repos {
        _dir: dir,
        origin,
        origin_dir,
        a_checkout,
        a_worktree,
        b_checkout,
    })
}

/// A thread on `repos`' worktree on host a.
fn source_on(a: &Core, repos: &Repos, branch: &str) -> Result<String> {
    let common = repos.a_checkout.join(".git");
    source_in(
        a,
        workspace(
            &repos.a_worktree.to_string_lossy(),
            Some(&common.to_string_lossy()),
            Some(branch),
        ),
    )
}

/// Gives host b a thread on its checkout, so it knows the repository.
fn knows_checkout(b: &Core, repos: &Repos) -> Result<()> {
    let common = repos.b_checkout.join(".git");
    b.state.store.lock().create(
        &Uuid::new_v4().to_string(),
        "Local",
        workspace(
            &repos.b_checkout.to_string_lossy(),
            Some(&common.to_string_lossy()),
            Some("main"),
        ),
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_to_a_host_with_the_repository_works_in_a_worktree_of_the_pushed_branch()
-> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;
    fs_err::remove_dir_all(&repos.a_worktree)?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let thread = crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    let cwd = Path::new(&thread.cwd);
    assert!(
        cwd.starts_with(repos.b_checkout.parent().unwrap()),
        "the fork works in a worktree of b's checkout: {}",
        thread.cwd
    );
    assert_eq!(git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?, "feature");
    let pushed = git(&repos.origin_dir, &["rev-parse", "feature"])?;
    assert_eq!(
        git(cwd, &["rev-parse", "HEAD"])?,
        pushed,
        "the worktree has the pushed work"
    );

    let again = fork_to(&a, &id, None, &b).await?;

    let second = crate::action::await_setup(&b, again["id"].as_str().unwrap()).await?;
    assert_ne!(second.cwd, thread.cwd);
    let cwd = Path::new(&second.cwd);
    assert_eq!(
        git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?,
        "feature-2",
        "a branch checked out here already gets a fresh name"
    );
    assert_eq!(git(cwd, &["rev-parse", "HEAD"])?, pushed);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_of_a_thread_on_the_default_branch_gets_a_fresh_branch_from_it() -> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let common = repos.a_checkout.join(".git");
    let id = source_in(
        &a,
        workspace(
            &repos.a_checkout.to_string_lossy(),
            Some(&common.to_string_lossy()),
            Some("main"),
        ),
    )?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let thread = crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    let cwd = Path::new(&thread.cwd);
    assert_ne!(cwd, repos.b_checkout.as_path());
    assert_eq!(git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?, "main-2");
    assert_eq!(
        git(cwd, &["rev-parse", "HEAD"])?,
        git(&repos.origin_dir, &["rev-parse", "main"])?
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_of_an_unpushed_branch_starts_that_branch_off_the_default_branch() -> Result<()> {
    let repos = repos("unpushed", false)?;
    git(
        &repos.a_checkout,
        &["push", "origin", "main:refs/heads/alice/unpushed"],
    )?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "stale")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let fork_id = fork["id"].as_str().unwrap();
    let thread = crate::action::await_setup(&b, fork_id).await?;
    let cwd = Path::new(&thread.cwd);
    assert!(cwd.starts_with(repos.b_checkout.parent().unwrap()));
    assert_eq!(
        git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?,
        "unpushed"
    );
    assert_eq!(
        git(cwd, &["rev-parse", "HEAD"])?,
        git(&repos.origin_dir, &["rev-parse", "main"])?,
        "the branch starts at origin's default branch"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_to_a_host_without_the_repository_says_to_clone_it() -> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let id = source_on(&a, &repos, "feature")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let fork_id = fork["id"].as_str().unwrap();
    let setup = b.state.store.lock().thread(fork_id)?.setup.unwrap();
    assert_eq!(setup.state, SetupState::Failed);
    assert_eq!(
        setup.reason,
        Some(crate::model::SetupFailure::RepositoryMissing)
    );
    assert!(setup.detail.contains(&repos.origin), "{}", setup.detail);
    crate::workflow::execute(&b, fork_id, "retry_setup", json!({}), false).await?;
    assert_eq!(
        b.state.store.lock().thread(fork_id)?.setup,
        Some(setup),
        "Retry keeps the failure that says what to do"
    );
    crate::workflow::retry_failed_setup(&b, fork_id)?;
    let refused = crate::action::await_setup(&b, fork_id).await;
    assert!(
        format!("{:#}", refused.unwrap_err()).contains(&repos.origin),
        "a message to the fork still names the missing repository"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn forks_imported_while_origin_is_unreachable_never_share_a_worktree() -> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;
    let away = repos.origin_dir.with_extension("git.away");
    fs_err::rename(&repos.origin_dir, &away)?;

    let first = fork_to(&a, &id, None, &b).await?;
    let second = fork_to(&a, &id, None, &b).await?;

    fs_err::rename(&away, &repos.origin_dir)?;
    let mut worktrees = Vec::new();
    for fork in [first, second] {
        let fork_id = fork["id"].as_str().unwrap();
        let setup = b.state.store.lock().thread(fork_id)?.setup.unwrap();
        assert_eq!(setup.state, SetupState::Failed, "{}", setup.detail);
        crate::workflow::retry_failed_setup(&b, fork_id)?;
        let thread = crate::action::await_setup(&b, fork_id).await?;
        let branch = git(
            Path::new(&thread.cwd),
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?;
        worktrees.push((thread.cwd, branch));
    }
    assert_ne!(
        worktrees[0].0, worktrees[1].0,
        "each fork has its own folder"
    );
    assert_eq!(worktrees[0].1, "feature");
    assert_eq!(worktrees[1].1, "feature-2");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_to_a_single_branch_checkout_fetches_the_branch_and_tracks_it() -> Result<()> {
    let repos = repos("feature", true)?;
    fs_err::remove_dir_all(&repos.b_checkout)?;
    git(
        repos.b_checkout.parent().unwrap(),
        &[
            "clone",
            "--single-branch",
            "--branch",
            "main",
            &repos.origin,
            &repos.b_checkout.to_string_lossy(),
        ],
    )?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let thread = crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    let cwd = Path::new(&thread.cwd);
    assert_eq!(
        git(cwd, &["rev-parse", "HEAD"])?,
        git(&repos.origin_dir, &["rev-parse", "feature"])?
    );
    assert_eq!(
        git(cwd, &["config", "branch.feature.merge"])?,
        "refs/heads/feature",
        "the branch pulls from and pushes to origin's"
    );
    keeps_the_clones_fetch_mapping(cwd, &repos, "feature")?;
    Ok(())
}

/// A fork into a single-branch clone leaves the clone's fetch mapping as it
/// was, so a plain fetch, in the clone or the fork's worktree, still works
/// once origin deletes the source branch (its pull request merged).
fn keeps_the_clones_fetch_mapping(cwd: &Path, repos: &Repos, from: &str) -> Result<()> {
    assert_eq!(
        git(
            &repos.b_checkout,
            &["config", "--get-all", "remote.origin.fetch"]
        )?,
        "+refs/heads/main:refs/remotes/origin/main",
        "the clone's fetch mapping is its own"
    );
    git(&repos.origin_dir, &["branch", "-D", from])?;
    git(&repos.b_checkout, &["fetch", "origin"])?;
    git(cwd, &["fetch"])?;
    Ok(())
}

/// A fork that takes a fresh branch name in a single-branch checkout, since
/// the checkout has a branch of the source's name, tracks the source's
/// branch under that name, and leaves the clone's fetch mapping alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_fork_in_a_single_branch_checkout_tracks_the_source_branch() -> Result<()> {
    let repos = repos("feature", true)?;
    fs_err::remove_dir_all(&repos.b_checkout)?;
    git(
        repos.b_checkout.parent().unwrap(),
        &[
            "clone",
            "--single-branch",
            "--branch",
            "main",
            &repos.origin,
            &repos.b_checkout.to_string_lossy(),
        ],
    )?;
    git(&repos.b_checkout, &["branch", "feature"])?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let thread = crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    let cwd = Path::new(&thread.cwd);
    let branch = git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    assert_ne!(
        branch, "feature",
        "the checkout's own feature is left alone"
    );
    assert_eq!(
        git(cwd, &["rev-parse", "HEAD"])?,
        git(&repos.origin_dir, &["rev-parse", "feature"])?
    );
    assert_eq!(
        git(cwd, &["config", &format!("branch.{branch}.merge")])?,
        "refs/heads/feature",
        "the fork tracks the source's branch"
    );
    keeps_the_clones_fetch_mapping(cwd, &repos, "feature")?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_in_the_origin_url_stays_on_the_sender() -> Result<()> {
    let repos = repos("feature", true)?;
    git(
        &repos.a_checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "https://user:secret@example.invalid/team/repo.git",
        ],
    )?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    let id = source_on(&a, &repos, "feature")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let detail = b
        .state
        .store
        .lock()
        .thread(fork["id"].as_str().unwrap())?
        .setup
        .unwrap()
        .detail;
    assert!(
        detail.contains("https://example.invalid/team/repo.git") && !detail.contains("secret"),
        "{detail}"
    );
    Ok(())
}

/// No form of origin URL takes a credential to another host: not in what a
/// fork sends, nor in the setup detail the other host writes. A form that
/// cannot be sent without one is not sent at all.
#[tokio::test(flavor = "multi_thread")]
async fn no_credential_in_any_form_of_origin_url_reaches_the_other_host() -> Result<()> {
    let repos = repos("feature", true)?;
    let a_root = tempfile::tempdir()?;
    let a = core(a_root.path())?;
    let id = source_on(&a, &repos, "feature")?;
    for (origin, shown) in [
        (
            "https://user:secret@example.invalid/team/repo.git",
            Some("https://example.invalid/team/repo.git"),
        ),
        (
            "https://secret@example.invalid/team/repo.git",
            Some("https://example.invalid/team/repo.git"),
        ),
        (
            "https://example.invalid/team/repo.git?access_token=secret#secret",
            None,
        ),
        ("ssh://user:secret@example.invalid/team/repo.git", None),
        (
            "git+ssh://user:secret@example.invalid:2222/team/repo.git",
            None,
        ),
        (
            "git+ssh://user@example.invalid:2222/team/repo.git",
            Some("git+ssh://user@example.invalid:2222/team/repo.git"),
        ),
        ("ssh://user%3Asecret@example.invalid/team/repo.git", None),
        ("ftp://user:pa(secret)@example.invalid/team/repo.git", None),
        (
            "file://user:secret@localhost/srv/team/repo.git",
            Some("file://localhost/srv/team/repo.git"),
        ),
        ("user:secret@example.invalid:team/repo.git", None),
        ("git@example.invalid:team/repo.git?secret", None),
        (
            "ext::sshpass -p secret ssh example.invalid %S /team/repo.git",
            None,
        ),
    ] {
        git(&repos.a_checkout, &["remote", "set-url", "origin", origin])?;
        // Another host, with no checkout of the repository: the fork's
        // setup detail names the origin it was sent.
        let b_root = tempfile::tempdir()?;
        let b = core(b_root.path())?;
        let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
        link(
            &a,
            &b,
            "b",
            Answer::Records(b.downgrade(), sent.clone()),
            HANDOFF.to_vec(),
        );

        let fork = fork_to(&a, &id, None, &b).await?;

        let sent = sent.lock().join("\n");
        assert!(!sent.is_empty(), "the fork sent nothing for {origin}");
        assert!(
            !sent.contains("secret"),
            "{origin} reached the other host: {sent}"
        );
        let detail = b
            .state
            .store
            .lock()
            .thread(fork["id"].as_str().unwrap())?
            .setup
            .unwrap()
            .detail;
        assert!(!detail.contains("secret"), "{origin}: {detail}");
        match shown {
            Some(shown) => {
                assert!(sent.contains(shown), "{origin} was sent as {shown}");
                assert!(detail.contains(shown), "{origin}: {detail}");
            }
            None => assert!(
                detail.starts_with("Choose a workspace"),
                "{origin} was not sent: {detail}"
            ),
        }
        assert!(!stored(&b)?.contains("secret"), "{origin} is stored on b");
    }
    Ok(())
}

/// Every text and blob a core's store holds, in one string.
fn stored(core: &Core) -> Result<String> {
    let store = core.state.store.lock();
    let tables = rows(
        &store.conn,
        "SELECT json_quote(name) FROM sqlite_master WHERE type='table'",
        [],
    )?;
    let mut all = String::new();
    for table in tables {
        let table = table.as_str().unwrap_or_default().to_owned();
        let mut query = store.conn.prepare(&format!("SELECT * FROM \"{table}\""))?;
        let columns = query.column_count();
        let mut found = query.query([])?;
        while let Some(row) = found.next()? {
            for column in 0..columns {
                if let rusqlite::types::ValueRef::Text(bytes)
                | rusqlite::types::ValueRef::Blob(bytes) = row.get_ref(column)?
                {
                    all.push_str(&String::from_utf8_lossy(bytes));
                    all.push('\n');
                }
            }
        }
    }
    Ok(all)
}

/// Every event and span field this process logs at debug or above that
/// holds `CAPTURED`, and how many it logged in all, while the guard is held.
fn logs() -> (Arc<Capture>, crate::test_process::GlobalSubscriberGuard) {
    let capture = Arc::new(Capture::default());
    let guard = crate::test_process::add_global_subscriber(capture.clone());
    (capture, guard)
}

/// What `logs` keeps: only lines with this in them, so a test can look for
/// a canary without the process's every log line.
const CAPTURED: &str = "Cnry";

#[derive(Default)]
struct Capture {
    kept: parking_lot::Mutex<String>,
    events: std::sync::atomic::AtomicUsize,
    spans: std::sync::atomic::AtomicU64,
}

impl Capture {
    fn keep(&self, line: String) {
        if line.contains(CAPTURED) {
            let mut kept = self.kept.lock();
            kept.push_str(&line);
            kept.push('\n');
        }
    }
}

struct Fields<'a>(&'a Capture);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.keep(format!("{}={value}", field.name()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.keep(format!("{}={value:?}", field.name()));
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::DEBUG
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut Fields(self));
        let id = self
            .spans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::span::Id::from_u64(id + 1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut Fields(self));
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        self.events
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        event.record(&mut Fields(self));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Each file under `root` whose bytes hold `canary`.
///
/// While a SQLite WAL store is open, pass `skip_open_sqlite_shm = true` to skip
/// `*.sqlite-shm` files: on Windows, SQLite WAL mode places mandatory Win32
/// byte-range locks (`LockFileEx`) on bytes 120..128 of the WAL-index file
/// during transactions and background checkpoints, so reading it from a
/// separate handle fails intermittently with `ERROR_LOCK_VIOLATION`
/// (`os error 33`). Per SQLite's WAL-index format, `*.sqlite-shm` holds only
/// the WAL-index header, 32-bit database page numbers, and 16-bit frame-hash
/// slots — never database page contents or row strings (which live in
/// `*.sqlite` and `*.sqlite-wal`, both still scanned byte-for-byte). Once the
/// stores close (checkpointing the WAL and removing the sidecars), the caller
/// runs a final unfiltered scan (`skip_open_sqlite_shm = false`) over every
/// surviving file with zero exclusions.
fn files_holding(root: &Path, canary: &str, skip_open_sqlite_shm: bool) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs_err::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if skip_open_sqlite_shm
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".sqlite-shm"))
            {
                continue;
            } else if fs_err::read(&path)?
                .windows(canary.len())
                .any(|window| window == canary.as_bytes())
            {
                found.push(path.to_string_lossy().into_owned());
            }
        }
    }
    Ok(found)
}

/// A credential in the receiving host's origin, a canary, never leaves that
/// host. Git quotes the origin when a thread's diff needs an object from it,
/// when a fork's first setup fails to reach it, on a Retry, and on a later
/// failure. After each, the canary is in nothing either host stores (its
/// database, work log, archive and every other file under its data
/// directory), emits to a window, phone or linked host, sends the other or
/// answers it, logs, or gives a linked host that syncs the threads.
#[tokio::test(flavor = "multi_thread")]
async fn a_canary_credential_in_an_origin_never_leaves_its_host() -> Result<()> {
    const CANARY: &str = "Cnry7Zq4Xv";
    let (logs, _log_guard) = logs();
    let repos = repos("feature", true)?;
    // The branch changes README, so its diff against main needs main's.
    fs_err::write(repos.a_worktree.join("README"), "changed")?;
    git(&repos.a_worktree, &["commit", "-am", "change"])?;
    git(&repos.a_worktree, &["push", "origin", "feature"])?;
    // b's checkout is a partial clone that has fetched no file yet: its
    // worktrees fetch what they check out, and a diff what it compares.
    git(
        &repos.origin_dir,
        &["config", "uploadpack.allowFilter", "true"],
    )?;
    fs_err::remove_dir_all(&repos.b_checkout)?;
    let filter_url = if repos.origin.starts_with("file://") {
        repos.origin.clone()
    } else {
        format!("file://{}", repos.origin)
    };
    git(
        repos.b_checkout.parent().unwrap(),
        &[
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--no-checkout",
            &filter_url,
            &repos.b_checkout.to_string_lossy(),
        ],
    )?;
    git(
        &repos.b_checkout,
        &["remote", "set-url", "origin", &repos.origin],
    )?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a_events, b_events) = (Arc::new(Emitted::default()), Arc::new(Emitted::default()));
    let a = core_with(a_root.path(), a_events.clone())?;
    let b = core_with(b_root.path(), b_events.clone())?;
    let sent = Arc::new(parking_lot::Mutex::new(Vec::new()));
    link(
        &a,
        &b,
        "b",
        Answer::Records(b.downgrade(), sent.clone()),
        HANDOFF.to_vec(),
    );
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;
    let clean = |when: &str, also: &str| -> Result<()> {
        for (place, text) in [
            ("what b stores", stored(&b)?),
            ("what a stores", stored(&a)?),
            ("what a and b sent each other", sent.lock().join("\n")),
            ("what b emitted", b_events.0.lock().join("\n")),
            ("what a emitted", a_events.0.lock().join("\n")),
            ("the log", logs.kept.lock().clone()),
            ("what came back", also.to_owned()),
        ] {
            assert!(
                !text.contains(CANARY),
                "{when}: the canary is in {place}: {text}"
            );
        }
        for root in [a_root.path(), b_root.path()] {
            let files = files_holding(root, CANARY, true)?;
            assert!(files.is_empty(), "{when}: the canary is in {files:?}");
        }
        Ok(())
    };
    let peer = |request: Value| {
        let (b, a) = (b.clone(), host(&a));
        async move {
            match handle_in(&b, Actor::Peer(a), serde_json::from_value(request)?, None).await {
                Ok(answer) => Ok::<_, anyhow::Error>(answer.to_string()),
                Err(error) => Ok(format!("{error:#}")),
            }
        }
    };

    // A fork lands in a worktree of b's checkout, while origin answers.
    let landed = fork_to(&a, &id, None, &b).await?;
    let landed = landed["id"].as_str().unwrap().to_owned();
    crate::action::await_setup(&b, &landed).await?;

    // Now b's origin holds the canary, and nothing answers there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    git(
        &repos.b_checkout,
        &[
            "remote",
            "set-url",
            "origin",
            &format!(
                "https://user:{CANARY}@127.0.0.1:{port}/team/repo.git?access_token={CANARY}#{CANARY}"
            ),
        ],
    )?;
    let diff = peer(json!({
        "request": "workflow",
        "threadId": landed,
        "operation": "thread_diff",
    }))
    .await?;
    // The diff needed main's README from origin, and git's words about it
    // are withheld, saying a remote holds a credential and why.
    assert!(
        diff.contains(crate::credentials::WITHHELD) && diff.contains("a remote has"),
        "{diff}"
    );
    clean("a diff", &diff)?;

    // Forks to b now fail to reach origin. A fork lands in a checkout whose
    // origin names the sender's repository, which an origin with a query
    // cannot be shown to (`credentials::repository`): b's names it plainly
    // for the fork to land, then holds the canary again for what follows.
    let plain = format!("https://127.0.0.1:{port}/team/repo.git");
    git(&repos.a_checkout, &["remote", "set-url", "origin", &plain])?;
    git(&repos.b_checkout, &["remote", "set-url", "origin", &plain])?;
    let fork = fork_to(&a, &id, None, &b).await?;
    let fork_id = fork["id"].as_str().unwrap().to_owned();
    // A failure's detail says what failed: git's own words while origin
    // holds no credential, and why they are withheld once it does.
    let failed = |fork_id: &str, says: &str| -> Result<()> {
        let setup = b.state.store.lock().thread(fork_id)?.setup.unwrap();
        assert_eq!(setup.state, SetupState::Failed);
        assert!(setup.detail.contains(says), "{says}: {}", setup.detail);
        Ok(())
    };
    failed(&fork_id, &format!("127.0.0.1:{port}"))?;
    clean("a fork's first setup", &fork.to_string())?;
    git(
        &repos.b_checkout,
        &[
            "remote",
            "set-url",
            "origin",
            &format!(
                "https://user:{CANARY}@127.0.0.1:{port}/team/repo.git?access_token={CANARY}#{CANARY}"
            ),
        ],
    )?;

    crate::workflow::execute(&b, &fork_id, "retry_setup", json!({}), false).await?;
    let retried = crate::action::await_setup(&b, &fork_id).await;
    let retried = format!("{:#}", retried.expect_err("origin is unreachable"));
    failed(&fork_id, "a remote has a user name, token or password")?;
    let journaled = rows(
        &b.state.store.lock().conn,
        "SELECT json_quote(text) FROM journal WHERE thread_id=?1 AND kind='setup'",
        [&fork_id],
    )?;
    assert!(!journaled.is_empty(), "the failed setup was journaled");
    clean("a Retry", &retried)?;

    crate::workflow::retry_failed_setup(&b, &fork_id)?;
    let later = crate::action::await_setup(&b, &fork_id).await;
    clean(
        "a later failure",
        &format!("{:#}", later.expect_err("still unreachable")),
    )?;

    // An ssh origin's password, which ssh quotes without a scheme: only
    // withholding keeps it, not any reading of the text. b's ssh answers as
    // ssh does.
    let ssh = repos.b_checkout.join(".git").join("answering-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        "#!/bin/sh\nfor a; do case \"$a\" in *@*) echo \"$a: Permission denied (publickey).\" >&2;; esac; done\nexit 255\n",
    )?;
    git(
        &repos.b_checkout,
        &["config", "core.sshCommand", &ssh.to_string_lossy()],
    )?;
    git(
        &repos.b_checkout,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("ssh://git:{CANARY}@example.invalid/team/repo.git"),
        ],
    )?;
    crate::workflow::retry_failed_setup(&b, &fork_id)?;
    let sshed = crate::action::await_setup(&b, &fork_id).await;
    let sshed = format!("{:#}", sshed.expect_err("ssh refuses"));
    assert!(
        sshed.contains(crate::credentials::WITHHELD) && sshed.contains("a remote has"),
        "{sshed}"
    );
    clean("an ssh origin's password", &sshed)?;

    let mut synced = peer(json!({"request": "snapshot"})).await?;
    for thread in [&landed, &fork_id] {
        synced.push_str(
            &peer(json!({"request": "items_since", "threadId": thread, "afterSeq": 0})).await?,
        );
    }
    clean("the synced copy on a linked host", &synced)?;

    // Retain sole ownership of both `State`s until every detached task drops
    // its `Arc<State>`, then synchronously drop each `State` here so SQLite
    // finishes joining its WAL checkpointer and closing every connection before
    // the final unfiltered scan runs over all surviving files.
    let mut states = std::collections::VecDeque::from([a.state.clone(), b.state.clone()]);
    drop((a, b));
    let closed_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while let Some(state) = states.pop_front() {
        match Arc::try_unwrap(state) {
            Ok(owned) => drop(owned),
            Err(shared) => {
                assert!(
                    tokio::time::Instant::now() < closed_deadline,
                    "timed out waiting for detached tasks to release Core state (strong_count={})",
                    Arc::strong_count(&shared)
                );
                states.push_back(shared);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
    for root in [a_root.path(), b_root.path()] {
        assert!(
            root.join("threads.sqlite").exists(),
            "expected threads.sqlite under {}",
            root.display()
        );
        let files = files_holding(root, CANARY, false)?;
        assert!(
            files.is_empty(),
            "after closing cores: the canary is in {files:?}"
        );
    }

    // The log capture saw this test's work, and keeps what it is asked to.
    tracing::warn!(probe = format!("{CAPTURED}Probe"), "log capture probe");
    assert!(
        logs.kept.lock().contains(&format!("{CAPTURED}Probe")),
        "the log capture keeps lines it is asked to"
    );
    assert!(
        logs.events.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "the log capture saw events"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_never_takes_the_worktree_cleanup_keeps_for_a_dormant_thread() -> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let kept = repos.b_checkout.with_file_name("repo-feature");
    let dormant = Uuid::new_v4().to_string();
    b.state.store.lock().create(
        &dormant,
        "Dormant",
        workspace(&kept.to_string_lossy(), None, Some("feature")),
    )?;
    {
        let store = b.state.store.lock();
        let mut thread = store.thread(&dormant)?;
        thread.worktree_removed = Some(crate::model::RemovedWorktree {
            pull_request: "https://github.com/a/b/pull/1".into(),
            number: 1,
            branch: "feature".into(),
            path: kept.to_string_lossy().into_owned(),
            repository: repos.b_checkout.to_string_lossy().into_owned(),
            removing: false,
            deleting: false,
            previous: None,
        });
        store.save_thread(&thread)?;
    }
    let id = source_on(&a, &repos, "feature")?;

    let fork = fork_to(&a, &id, None, &b).await?;

    let thread = crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    assert_ne!(Path::new(&thread.cwd), kept.as_path());
    assert_eq!(
        git(
            Path::new(&thread.cwd),
            &["rev-parse", "--abbrev-ref", "HEAD"]
        )?,
        "feature-2"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_waits_while_worktree_cleanup_is_choosing_names() -> Result<()> {
    let repos = repos("feature", true)?;
    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    link(&a, &b, "b", Answer::Runs(b.downgrade()), HANDOFF.to_vec());
    knows_checkout(&b, &repos)?;
    let id = source_on(&a, &repos, "feature")?;
    let naming = crate::worktree_cleanup::NAMING.lock().await;

    let fork = tokio::spawn({
        let (a, b, id) = (a.clone(), b.clone(), id.clone());
        async move { fork_to(&a, &id, None, &b).await }
    });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!fork.is_finished(), "the import waits for cleanup's names");
    drop(naming);
    let fork = fork.await??;
    crate::action::await_setup(&b, fork["id"].as_str().unwrap()).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn handoff_enforces_thread_flags_on_actual_transfer_and_offer_fetch() -> Result<()> {
    // 1. Wire capability requirements for ImportThread and HandoffOffer.
    assert_eq!(
        Request::ImportThread {
            manifest: Value::Null,
            offer: None,
            has_flags: false,
            has_no_trace: false,
        }
        .requires(),
        Some(crate::link::wire::THREAD_HANDOFF)
    );
    assert_eq!(
        Request::ImportThread {
            manifest: Value::Null,
            offer: None,
            has_flags: true,
            has_no_trace: false,
        }
        .requires(),
        Some(crate::link::wire::THREAD_FLAGS)
    );
    assert_eq!(
        Request::HandoffOffer {
            token: "tok".into(),
            has_flags: false,
            has_no_trace: false,
        }
        .requires(),
        Some(crate::link::wire::THREAD_HANDOFF)
    );
    assert_eq!(
        Request::HandoffOffer {
            token: "tok".into(),
            has_flags: true,
            has_no_trace: false,
        }
        .requires(),
        Some(crate::link::wire::THREAD_FLAGS)
    );

    let (a_root, b_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (a, b) = (core(a_root.path())?, core(b_root.path())?);
    let id = source(&a)?;
    a.state.store.lock().set_flag(&id, "private", true)?;
    let flagged_manifest = a.state.store.lock().manifest(&id)?;

    // 2. Direct ImportThread with has_flags: false carrying flags is refused by the receiver.
    let spoofed_err = handle_in(
        &b,
        Actor::Peer(host(&a)),
        Request::ImportThread {
            manifest: flagged_manifest.clone(),
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{spoofed_err:#}").contains("has_flags"),
        "expected has_flags mismatch error, got: {spoofed_err:#}"
    );
    assert!(owned(&b)?.is_empty());

    // 3. Direct data lane: control reports THREAD_FLAGS, data connection lacks it.
    struct SplitLaneLink {
        from: String,
        target: crate::app::WeakCore,
    }
    impl crate::peers::Session for SplitLaneLink {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                let data_caps = [
                    crate::session::HOSTS_CAPABILITY,
                    crate::link::wire::THREAD_HANDOFF,
                ];
                if let Some(needed) = request.requires()
                    && !data_caps.contains(&needed)
                {
                    anyhow::bail!("Update River Pilot on b: data lane lacks {needed}");
                }
                let peer = self.target.upgrade().context("peer gone")?;
                handle_in(&peer, Actor::Peer(self.from.clone()), request, None).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [
                        crate::session::HOSTS_CAPABILITY,
                        crate::link::wire::THREAD_HANDOFF,
                        crate::link::wire::THREAD_FLAGS,
                        crate::link::thread_flag_capability("private"),
                    ]
                }
            })
        }
        fn data_lane(&self) -> bool {
            true
        }
    }
    let split_session: Arc<dyn crate::peers::Session> = Arc::new(SplitLaneLink {
        from: host(&a),
        target: b.downgrade(),
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&b),
        "b".into(),
        split_session.clone(),
    )))?;
    let split_err = fork_to(&a, &id, None, &b).await.unwrap_err();
    assert!(
        format!("{split_err:#}").contains(crate::link::wire::THREAD_FLAGS),
        "split data lane without THREAD_FLAGS must reject ImportThread: {split_err:#}"
    );
    assert!(owned(&b)?.is_empty());
    a.state.peers.unregister(&host(&b), &split_session);

    // 4. Offer + HandoffOffer leg: when b dialed a (a has dialed=false), a sends an offer
    // and b fetches via HandoffOffer. If b's HandoffOffer connection lacks THREAD_FLAGS
    // (even if b omits has_flags on the wire), a refuses to hand out the flagged manifest.
    // Intercept offer token from a -> b so we can test HandoffOffer with downgraded CallPolicy.
    struct OfferDowngradeLink {
        offerer: crate::app::WeakCore,
        target_host: String,
    }
    impl crate::peers::Session for OfferDowngradeLink {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                let Request::ImportThread {
                    offer: Some(token),
                    has_flags: true,
                    ..
                } = request
                else {
                    anyhow::bail!("expected flagged ImportThread offer");
                };
                let offerer = self.offerer.upgrade().context("offerer gone")?;
                // Downgraded peer tries to fetch the offer with has_flags: false and
                // peer_supports_thread_flags: false on the HandoffOffer connection.
                handle_in_with_policy(
                    &offerer,
                    Actor::Peer(self.target_host.clone()),
                    Request::HandoffOffer {
                        token,
                        has_flags: false,
                        has_no_trace: false,
                    },
                    None,
                    CallPolicy {
                        require_simulator_probe: false,
                        peer_supports_thread_flags: false,
                        peer_supported_flags: std::collections::BTreeSet::new(),
                        peer_supports_warp_orders: false,
                    },
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [
                        crate::session::HOSTS_CAPABILITY,
                        crate::link::wire::THREAD_HANDOFF,
                        crate::link::wire::THREAD_FLAGS,
                        crate::link::thread_flag_capability("private"),
                    ]
                }
            })
        }
        fn data_lane(&self) -> bool {
            false
        }
    }
    let downgrade_session: Arc<dyn crate::peers::Session> = Arc::new(OfferDowngradeLink {
        offerer: a.downgrade(),
        target_host: host(&b),
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&b),
        "b".into(),
        downgrade_session.clone(),
    )))?;
    let offer_downgrade_err = fork_to(&a, &id, None, &b).await.unwrap_err();
    assert!(
        format!("{offer_downgrade_err:#}").contains("Update River Pilot"),
        "downgraded HandoffOffer connection must be refused: {offer_downgrade_err:#}"
    );
    assert!(owned(&b)?.is_empty());
    a.state.peers.unregister(&host(&b), &downgrade_session);

    // 5. Offer + HandoffOffer hands out the flagged manifest when the fetching connection
    // advertises THREAD_FLAGS, and fetch_offer requires THREAD_FLAGS on its outbound data lane.
    struct OfferVerifiedLink {
        offerer: crate::app::WeakCore,
        target_host: String,
    }
    impl crate::peers::Session for OfferVerifiedLink {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                let Request::ImportThread {
                    offer: Some(token),
                    has_flags: true,
                    ..
                } = request
                else {
                    anyhow::bail!("expected flagged ImportThread offer");
                };
                let offerer = self.offerer.upgrade().context("offerer gone")?;
                let fetched = handle_in_with_policy(
                    &offerer,
                    Actor::Peer(self.target_host.clone()),
                    Request::HandoffOffer {
                        token,
                        has_flags: true,
                        has_no_trace: false,
                    },
                    None,
                    CallPolicy {
                        require_simulator_probe: false,
                        peer_supports_thread_flags: true,
                        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
                        peer_supports_warp_orders: false,
                    },
                )
                .await?;
                assert!(
                    crate::handoff::manifest_has_flags(&fetched),
                    "capable HandoffOffer connection must receive flagged manifest"
                );
                let mut thread = fetched["details"]["thread"].clone();
                thread["host"] = json!(self.target_host);
                Ok(json!({
                    "outcome": "created",
                    "thread": thread,
                }))
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [
                        crate::session::HOSTS_CAPABILITY,
                        crate::link::wire::THREAD_HANDOFF,
                        crate::link::wire::THREAD_FLAGS,
                        crate::link::thread_flag_capability("private"),
                    ]
                }
            })
        }
        fn data_lane(&self) -> bool {
            false
        }
    }
    let verified_session: Arc<dyn crate::peers::Session> = Arc::new(OfferVerifiedLink {
        offerer: a.downgrade(),
        target_host: host(&b),
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&b),
        "b".into(),
        verified_session.clone(),
    )))?;
    let handed = fork_to(&a, &id, None, &b).await?;
    assert_eq!(handed["flags"], json!(["private"]));
    a.state.peers.unregister(&host(&b), &verified_session);

    // 6. Direct data lane to an OSS peer advertising generic THREAD_FLAGS without
    // `thread_flag:private` is refused BEFORE sending ImportThread.
    let direct_sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct OssDirectLink {
        sent: Arc<std::sync::atomic::AtomicBool>,
    }
    impl crate::peers::Session for OssDirectLink {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            self.sent.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { anyhow::bail!("must never send manifest to OSS peer") })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [
                        crate::session::HOSTS_CAPABILITY,
                        crate::link::wire::THREAD_HANDOFF,
                        crate::link::wire::THREAD_FLAGS,
                    ]
                }
            })
        }
        fn data_lane(&self) -> bool {
            true
        }
    }
    let oss_session: Arc<dyn crate::peers::Session> = Arc::new(OssDirectLink {
        sent: direct_sent.clone(),
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&b),
        "oss-b".into(),
        oss_session.clone(),
    )))?;
    let oss_err = fork_to(&a, &id, None, &b).await.unwrap_err();
    assert!(
        format!("{oss_err:#}").contains("private"),
        "OSS peer lacking thread_flag:private must be refused on direct handoff: {oss_err:#}"
    );
    assert!(
        !direct_sent.load(std::sync::atomic::Ordering::SeqCst),
        "private manifest must never be transmitted over ImportThread to an OSS peer"
    );
    a.state.peers.unregister(&host(&b), &oss_session);
    Ok(())
}

#[tokio::test]
async fn fork_to_host_gates_only_explicitly_locked_no_trace_threads_on_older_peers() -> Result<()> {
    let ta = tempfile::tempdir()?;
    let tb = tempfile::tempdir()?;
    let tc = tempfile::tempdir()?;
    let a = core(ta.path())?;
    let old_peer = core(tb.path())?;
    let new_peer = core(tc.path())?;

    // Older peer advertises THREAD_HANDOFF (without THREAD_NO_TRACE).
    link(
        &a,
        &old_peer,
        "OldMac",
        Answer::Runs(old_peer.downgrade()),
        HANDOFF.to_vec(),
    );
    // Newer peer advertises THREAD_HANDOFF + THREAD_NO_TRACE.
    let modern = vec![
        crate::session::HOSTS_CAPABILITY,
        crate::link::wire::THREAD_HANDOFF,
        crate::link::wire::THREAD_NO_TRACE,
    ];
    link(
        &a,
        &new_peer,
        "NewMac",
        Answer::Runs(new_peer.downgrade()),
        modern,
    );

    let locked_id = source(&a)?;
    let unlocked_id = Uuid::new_v4().to_string();
    {
        let mut store = a.state.store.lock();
        store.create(
            &unlocked_id,
            "Unlocked",
            workspace("/home/a/code/repo", None, None),
        )?;
        store.event(&json!({"kind":"modelItem","threadId":unlocked_id,"item":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"hello"}]}}))?;
        store.event(&json!({"kind":"item","threadId":unlocked_id,"item":{"id":"u1","threadId":unlocked_id,"kind":"user","text":"hello","state":"complete"}}))?;
    }
    a.state.store.lock().lock_no_trace(&locked_id)?;

    // 1. Forking an explicitly locked thread to the older peer is refused with plain copy.
    let err = fork_to(&a, &locked_id, None, &old_peer).await.unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        "Update River Pilot on OldMac before moving this thread there."
    );
    assert!(owned(&old_peer)?.is_empty());

    // 2. Forking an UNLOCKED thread to that exact same older peer succeeds cleanly.
    let moved_unlocked = fork_to(&a, &unlocked_id, None, &old_peer).await?;
    let moved_unlocked_id = moved_unlocked["id"].as_str().unwrap();
    assert!(!old_peer.state.store.lock().is_no_trace(moved_unlocked_id)?);
    assert_eq!(owned(&old_peer)?.len(), 1);

    // 3. Forking the locked thread to the newer peer succeeds, preserves `no_trace` + `thread_trace`,
    //    and leaves zero temporary staged fork UUIDs in the sender's `thread_trace` table.
    let moved_locked = fork_to(&a, &locked_id, None, &new_peer).await?;
    let moved_locked_id = moved_locked["id"].as_str().unwrap();
    assert!(
        new_peer
            .state
            .store
            .lock()
            .thread(moved_locked_id)?
            .no_trace
    );
    assert!(new_peer.state.store.lock().is_no_trace(moved_locked_id)?);
    let mut sender_trace_ids: Vec<String> = {
        let store = a.state.store.lock();
        let mut stmt = store.conn.prepare("SELECT thread_id FROM thread_trace")?;
        stmt.query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
    };
    sender_trace_ids.sort();
    let mut expected_trace_ids = vec![locked_id.clone(), moved_locked_id.to_owned()];
    expected_trace_ids.sort();
    assert_eq!(
        sender_trace_ids, expected_trace_ids,
        "manifest_for_host must clean up its temporary staged fork row from thread_trace"
    );

    // 4. Transport & offer-fetch gates enforce `THREAD_NO_TRACE` only when `has_no_trace` is true.
    assert!(
        Request::ImportThread {
            manifest: Value::Null,
            offer: None,
            has_flags: false,
            has_no_trace: true,
        }
        .requires_no_trace()
    );
    assert!(
        !Request::ImportThread {
            manifest: Value::Null,
            offer: None,
            has_flags: false,
            has_no_trace: false,
        }
        .requires_no_trace()
    );
    assert!(
        Request::HandoffOffer {
            token: "tok".into(),
            has_flags: false,
            has_no_trace: true,
        }
        .requires_no_trace()
    );
    let locked_manifest = a.state.store.lock().manifest(&locked_id)?;
    let undeclared_err = handle_in(
        &new_peer,
        Actor::Peer(host(&a)),
        Request::ImportThread {
            manifest: locked_manifest,
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(format!("{undeclared_err:#}").contains("has_no_trace"));

    // 5. Offer-fetch leg (`dialed = false`): peer lacking `peer_supports_no_trace` is refused.
    let offer_dir = tempfile::tempdir()?;
    let offer_peer = core(offer_dir.path())?;
    struct OfferCapture {
        offerer: WeakCore,
        target_host: String,
        peer_supports_no_trace: bool,
    }
    impl crate::peers::Session for OfferCapture {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                let Request::ImportThread {
                    offer: Some(token),
                    has_no_trace: true,
                    ..
                } = request
                else {
                    anyhow::bail!("expected locked ImportThread offer");
                };
                let offerer = self.offerer.upgrade().context("offerer gone")?;
                crate::session::handle_in_with_peer_no_trace(
                    &offerer,
                    Actor::Peer(self.target_host.clone()),
                    Request::HandoffOffer {
                        token,
                        has_flags: false,
                        has_no_trace: true,
                    },
                    None,
                    CallPolicy::default(),
                    false,
                    self.peer_supports_no_trace,
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": [
                crate::session::HOSTS_CAPABILITY,
                crate::link::wire::THREAD_HANDOFF,
                crate::link::wire::THREAD_NO_TRACE,
            ]}})
        }
        fn data_lane(&self) -> bool {
            false
        }
    }
    let bad_offer_sess: Arc<dyn crate::peers::Session> = Arc::new(OfferCapture {
        offerer: a.downgrade(),
        target_host: host(&offer_peer),
        peer_supports_no_trace: false,
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&offer_peer),
        "OfferPeer".into(),
        bad_offer_sess.clone(),
    )))?;
    let offer_err = fork_to(&a, &locked_id, None, &offer_peer)
        .await
        .unwrap_err();
    assert!(
        format!("{offer_err:#}").contains("before moving this thread there."),
        "{offer_err:#}"
    );
    a.state
        .peers
        .unregister(&host(&offer_peer), &bad_offer_sess);

    // 6. Pending in-memory lock (`no_trace_threads`) is enforced on `fork_to_host` even before SQLite write.
    let mem_only_id = Uuid::new_v4().to_string();
    {
        let mut store = a.state.store.lock();
        store.create(
            &mem_only_id,
            "MemOnly",
            workspace("/home/a/code/repo", None, None),
        )?;
        store.event(&json!({"kind":"modelItem","threadId":mem_only_id,"item":{"type":"message","id":"m1","role":"user","content":[{"type":"input_text","text":"hi"}]}}))?;
        store.event(&json!({"kind":"item","threadId":mem_only_id,"item":{"id":"m1","threadId":mem_only_id,"kind":"user","text":"hi","state":"complete"}}))?;
    }
    a.state.no_trace_threads.lock().insert(mem_only_id.clone());
    a.state
        .pending_no_trace_persist
        .lock()
        .insert(mem_only_id.clone());
    let mem_err = fork_to(&a, &mem_only_id, None, &old_peer)
        .await
        .unwrap_err();
    assert_eq!(
        format!("{mem_err:#}"),
        "Update River Pilot on OldMac before moving this thread there."
    );
    assert!(a.state.store.lock().is_no_trace(&mem_only_id)?);

    // 7. Split-lane transport reconnect: control reports THREAD_NO_TRACE while the
    //    independently reconnected data connection lacks it -> locked handoff rejected.
    struct SplitNoTraceLink {
        from: String,
        target: WeakCore,
    }
    impl crate::peers::Session for SplitNoTraceLink {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                let data_caps = [
                    crate::session::HOSTS_CAPABILITY,
                    crate::link::wire::THREAD_HANDOFF,
                ];
                if request.requires_no_trace()
                    && !data_caps.contains(&crate::link::wire::THREAD_NO_TRACE)
                {
                    anyhow::bail!(
                        "Update River Pilot on SplitPeer before moving this thread there."
                    );
                }
                let target = self.target.upgrade().context("target gone")?;
                handle_in(&target, Actor::Peer(self.from.clone()), request, None).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": [
                crate::session::HOSTS_CAPABILITY,
                crate::link::wire::THREAD_HANDOFF,
                crate::link::wire::THREAD_NO_TRACE,
            ]}})
        }
        fn data_lane(&self) -> bool {
            true
        }
    }
    let split_dir = tempfile::tempdir()?;
    let split_peer = core(split_dir.path())?;
    let split_sess: Arc<dyn crate::peers::Session> = Arc::new(SplitNoTraceLink {
        from: host(&a),
        target: split_peer.downgrade(),
    });
    a.state.peers.register(Arc::new(Peer::new(
        host(&split_peer),
        "SplitPeer".into(),
        split_sess.clone(),
    )))?;
    let split_err = fork_to(&a, &locked_id, None, &split_peer)
        .await
        .unwrap_err();
    assert!(
        format!("{split_err:#}").contains("before moving this thread there."),
        "{split_err:#}"
    );
    assert!(owned(&split_peer)?.is_empty());
    a.state.peers.unregister(&host(&split_peer), &split_sess);

    // 8. Old-sender -> upgraded-receiver compatibility: a pre-feature peer
    //    (`peer_supports_no_trace = false`) handing off a schema-4 `privacyLocked: true`
    //    thread without `has_no_trace` succeeds on BOTH direct ImportThread and
    //    offer-fetched ImportThread, and the upgraded receiver preserves its lock.
    let legacy_sender_dir = tempfile::tempdir()?;
    let legacy_receiver_dir = tempfile::tempdir()?;
    let legacy_sender = core(legacy_sender_dir.path())?;
    let legacy_receiver = core(legacy_receiver_dir.path())?;
    let priv_src_id = Uuid::new_v4().to_string();
    {
        let mut store = legacy_sender.state.store.lock();
        store.create(
            &priv_src_id,
            "WalletLocked",
            workspace("/home/a/code/repo", None, None),
        )?;
        store.patch(json!({"id": priv_src_id, "privacyLocked": true}))?;
    }
    let mut legacy_priv_manifest = legacy_sender.state.store.lock().manifest(&priv_src_id)?;
    legacy_priv_manifest["schemaVersion"] = json!(4);
    if let Some(t) = legacy_priv_manifest["details"]["thread"].as_object_mut() {
        t.remove("noTrace");
        t.insert("privacyLocked".into(), json!(true));
    }
    // 8a. Direct ImportThread from older peer (has_no_trace: false, peer_supports_no_trace: false).
    let direct_imported = crate::session::handle_in_with_peer_no_trace(
        &legacy_receiver,
        Actor::Peer(host(&legacy_sender)),
        Request::ImportThread {
            manifest: legacy_priv_manifest.clone(),
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
        None,
        CallPolicy::default(),
        false,
        false,
    )
    .await?;
    let direct_id = direct_imported["thread"]["id"].as_str().unwrap();
    assert!(
        legacy_receiver
            .state
            .store
            .lock()
            .thread(direct_id)?
            .privacy_locked
    );
    assert!(legacy_receiver.state.store.lock().is_no_trace(direct_id)?);

    // 8b. Offer-fetched ImportThread from older peer (has_no_trace: false, peer_supports_no_trace: false).
    let mut offer_manifest = legacy_priv_manifest;
    let offer_tid = Uuid::new_v4().to_string();
    offer_manifest["details"]["thread"]["id"] = json!(offer_tid);
    struct LegacyOfferPeer {
        manifest: Value,
    }
    impl crate::peers::Session for LegacyOfferPeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let manifest = self.manifest.clone();
            Box::pin(async move {
                let Request::HandoffOffer {
                    has_no_trace: false,
                    ..
                } = request
                else {
                    anyhow::bail!("legacy peer expects HandoffOffer with has_no_trace: false");
                };
                Ok(manifest)
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": [
                crate::session::HOSTS_CAPABILITY,
                crate::link::wire::THREAD_HANDOFF,
            ]}})
        }
        fn data_lane(&self) -> bool {
            true
        }
    }
    let legacy_offer_sess: Arc<dyn crate::peers::Session> = Arc::new(LegacyOfferPeer {
        manifest: offer_manifest,
    });
    legacy_receiver.state.peers.register(Arc::new(Peer::new(
        host(&legacy_sender),
        "LegacySender".into(),
        legacy_offer_sess.clone(),
    )))?;
    let offer_imported = crate::session::handle_in_with_peer_no_trace(
        &legacy_receiver,
        Actor::Peer(host(&legacy_sender)),
        Request::ImportThread {
            manifest: Value::Null,
            offer: Some("legacy-offer-token".into()),
            has_flags: false,
            has_no_trace: false,
        },
        None,
        CallPolicy::default(),
        false,
        false,
    )
    .await?;
    let offer_id = offer_imported["thread"]["id"].as_str().unwrap();
    assert!(
        legacy_receiver
            .state
            .store
            .lock()
            .thread(offer_id)?
            .privacy_locked
    );
    assert!(legacy_receiver.state.store.lock().is_no_trace(offer_id)?);
    legacy_receiver
        .state
        .peers
        .unregister(&host(&legacy_sender), &legacy_offer_sess);
    Ok(())
}
