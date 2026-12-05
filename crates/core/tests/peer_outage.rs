#![cfg(unix)]
//! A linked host that refuses, cannot be reached, catches up for minutes,
//! or drops mid-sync never delays work on this machine: a local thread is
//! created, sent a message, and replies while the peer is still held and
//! every `git` this machine runs is blocked.

// Removals are the reset's concern only (`crates/core/clippy.toml`).
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

mod common;

use std::{
    future::Future,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Once,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use common::{Collected, Provider, assistant_texts, eventually, serve};
use river_pilot_core::{
    action::{Action, Actor, dispatch},
    app::Core,
    link::{
        Transport,
        serve::Broadcast,
        wire::{ControlMsg, Line, encode},
    },
    model::{Status, Workspace},
    peers::{self, Peer, Session},
    queue::Delivery,
    session::{Request, handle},
};
use serde_json::{Value, json};
use uuid::Uuid;

/// The peer snapshot written while the local turn runs. Main writes it in
/// one transaction that holds the store lock throughout, about 0.13 s at
/// this size in a debug build, so the local turn waits on it, never on the
/// peer.
const PEER_THREADS: usize = 300;

/// A local turn that waited on the gated `git` would resume when the
/// command's 30 s limit in `workflow::run` gave up on it, so the turn must
/// finish well before that.
const BEFORE_GIT_GIVES_UP: Duration = Duration::from_secs(15);

static ENVIRONMENT: Once = Once::new();
/// Held by each test for its whole run: they share one `git` gate, and the
/// latency each prints would measure the other's outage.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn git_bin() -> PathBuf {
    std::env::temp_dir().join(format!(
        "river-pilot-peer-outage-git-{}",
        std::process::id()
    ))
}

/// Blocks every `git` this process runs until dropped, so a local thread that
/// waits on git never replies. The gate is a FIFO the fake `git` reads; this
/// end holds it open read-write so opening never blocks, and dropping it
/// swaps in an empty file and closes the FIFO, which ends every blocked read.
struct GitGate {
    path: PathBuf,
    fifo: Option<OwnedFd>,
}

impl GitGate {
    fn close() -> Result<Self> {
        let path = git_bin().join("gate");
        let _ = fs_err::remove_file(&path);
        let status = std::process::Command::new("mkfifo").arg(&path).status()?;
        ensure!(
            status.success(),
            "mkfifo {} failed: {status}",
            path.display()
        );
        let fifo = rustix::fs::open(
            &path,
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .with_context(|| format!("opening the git gate {}", path.display()))?;
        Ok(Self {
            path,
            fifo: Some(fifo),
        })
    }
}

impl Drop for GitGate {
    fn drop(&mut self) {
        let open = self.path.with_extension("open");
        let _ = fs_err::write(&open, "");
        let _ = fs_err::rename(&open, &self.path);
        drop(self.fifo.take());
    }
}

/// A fresh core with a fake model, launched at the returned instant, with
/// every `git` it runs held at the returned gate.
async fn launch(home: &Path) -> Result<(Core, Arc<Collected>, Provider, Instant, GitGate)> {
    ENVIRONMENT.call_once(|| {
        let bin = git_bin();
        fs_err::create_dir_all(&bin).expect("a directory for the gated git");
        let git = bin.join("git");
        river_pilot_harness::fixture::executable(
            &git,
            format!(
                "#!/bin/sh\ncat '{}' >/dev/null 2>&1\necho 'fatal: not a git repository' >&2\nexit 128\n",
                bin.join("gate").display()
            ),
        )
        .expect("the gated git");
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // SAFETY: every test in this binary calls this before anything in
        // it reads the environment, and `Once` makes the rest wait for it;
        // the config directory must not be the user's.
        unsafe {
            common::own_config(&std::env::temp_dir().join("river-pilot-peer-outage"));
            std::env::set_var("PATH", path);
        }
    });
    let gate = GitGate::close()?;
    let provider = Provider::default();
    let endpoint = serve(provider.clone()).await;
    let root = home.join("data");
    fs_err::create_dir_all(&root)?;
    let events = Arc::new(Collected::default());
    let launched = Instant::now();
    let core = common::core(&root, endpoint, events.clone())?;
    Ok((core, events, provider, launched, gate))
}

/// Creates a thread on this machine the way the window does, sends it a
/// message, and fails unless it replies while the caller holds the peer and
/// the `git` gate; prints how long after launch it replied.
async fn local_thread_runs(
    core: &Core,
    events: &Collected,
    home: &Path,
    launched: Instant,
    probe: &str,
) -> Result<()> {
    let mut phases = vec![("core ready", launched.elapsed())];
    let workspace = home.join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let id = Uuid::new_v4().to_string();
    let local = async {
        let created = handle(
            core,
            Actor::User,
            Request::Workflow {
                thread_id: id.clone(),
                operation: "create".into(),
                input: Some(json!({"title": "Local", "cwd": workspace})),
            },
        )
        .await?;
        ensure!(created["id"] == id, "create returned {created}");
        phases.push(("created", launched.elapsed()));
        dispatch(
            core,
            Actor::User,
            Action::Send {
                id: id.clone(),
                request: None,
                prompt: "Say hello".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: Delivery::Now,
                page: None,
            },
        )
        .await?;
        phases.push(("sent", launched.elapsed()));
        eventually("the local thread to reply and go idle", || {
            let store = core.state.store.lock();
            Ok(!assistant_texts(&store, &id)?.is_empty()
                && store.thread(&id)?.status == Status::Idle)
        })
        .await
    };
    let outcome = tokio::time::timeout(BEFORE_GIT_GIVES_UP, local).await;
    match outcome {
        Ok(result) => result.with_context(|| breakdown(core, &phases, probe))?,
        Err(_) => bail!(
            "the local thread did not reply within {} s, before a gated git would time out\n{}",
            BEFORE_GIT_GIVES_UP.as_secs(),
            breakdown(core, &phases, probe)
        ),
    }
    let took = launched.elapsed();
    ensure!(
        events.statuses(&id).last().map(String::as_str) == Some("idle"),
        "the window was not told the thread went idle: {:?}",
        events.statuses(&id)
    );
    phases.push(("replied", took));
    eprintln!(
        "the local thread replied {} ms after launch\n{}",
        took.as_millis(),
        breakdown(core, &phases, probe)
    );
    Ok(())
}

/// Where a slow run spent its time: the local thread's phases, the disk
/// probe, and each store-lock call site's waits and holds, worst first.
fn breakdown(core: &Core, phases: &[(&str, Duration)], probe: &str) -> String {
    let mut lines: Vec<String> = phases
        .iter()
        .map(|(phase, at)| format!("phase {phase} at {} ms", at.as_millis()))
        .collect();
    lines.push(format!("probe {probe}"));
    let mut sites: Vec<_> = core.state.store.sites().into_iter().collect();
    sites.sort_by_key(|(_, site)| std::cmp::Reverse(site.wait.total + site.hold.total));
    for (name, site) in sites.iter().take(12) {
        lines.push(format!(
            "site {name} count={} commits={} wait={}/{}ms hold={}/{}ms (total/max)",
            site.count,
            site.commits,
            site.wait.total.as_millis(),
            site.wait.max.as_millis(),
            site.hold.total.as_millis(),
            site.hold.max.as_millis(),
        ));
    }
    lines.join("\n")
}

/// The disk this test runs on: what one SQLite commit costs, and what
/// writing the whole peer snapshot costs in one transaction.
fn disk_probe(home: &Path, snapshot: &Value, host: &str) -> Result<String> {
    let conn = rusqlite::Connection::open(home.join("probe.sqlite"))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x INTEGER);")?;
    let started = Instant::now();
    for x in 0..70 {
        conn.execute("INSERT INTO t VALUES(?1)", [x])?;
    }
    let commits = started.elapsed();
    let mut store = river_pilot_core::store::Store::open(&home.join("probe-store"))?;
    let started = Instant::now();
    river_pilot_core::replica::apply_snapshot_to(&mut store, host, snapshot)?;
    let write = started.elapsed();
    Ok(format!(
        "70 commits {} ms; one-transaction snapshot write {} ms",
        commits.as_millis(),
        write.as_millis()
    ))
}

fn dial_command(core: &Core, name: &str, script: String) {
    peers::dial(
        core,
        Arc::new(Broadcast::default()),
        name,
        Transport::Command {
            argv: vec!["sh".into(), "-c".into(), script],
        },
    );
}

fn host_summary(core: &Core, name: &str) -> Value {
    core.state
        .peers
        .summary()
        .into_iter()
        .find(|host| host["name"] == name)
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_refuses_this_version_leaves_local_threads_running() -> Result<()> {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = tempfile::tempdir()?;
    let (core, events, _provider, launched, _git) = launch(home.path()).await?;
    let refusal = encode(&Line::<ControlMsg>::Refused {
        reason:
            "this river-pilot-daemon speaks link protocol 2 and the client 1; update the older one"
                .into(),
    });
    dial_command(
        &core,
        "vm",
        format!("read hello; printf '%s\\n' '{refusal}'"),
    );
    local_thread_runs(&core, &events, home.path(), launched, "none").await?;
    eventually("the host to report the refusal", || {
        Ok(host_summary(&core, "vm")["error"]
            .as_str()
            .is_some_and(|error| error.contains("link protocol 2")))
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_host_leaves_local_threads_running() -> Result<()> {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = tempfile::tempdir()?;
    let (core, events, _provider, launched, _git) = launch(home.path()).await?;
    dial_command(&core, "vm", "exec sleep 600".into());
    local_thread_runs(&core, &events, home.path(), launched, "none").await?;
    ensure!(
        host_summary(&core, "vm")["state"] != "connected",
        "{}",
        host_summary(&core, "vm")
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A peer's link that answers `Snapshot` with `PEER_THREADS` threads and
/// then either never answers `ItemsSince` or drops it.
struct FakePeer {
    snapshot: Value,
    drop_items: bool,
    connected: AtomicBool,
    snapshots: AtomicUsize,
    drops: AtomicUsize,
}

impl Session for FakePeer {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::Snapshot => {
                    self.snapshots.fetch_add(1, Ordering::Relaxed);
                    Ok(self.snapshot.clone())
                }
                Request::ItemsSince { .. } if self.drop_items => {
                    self.drops.fetch_add(1, Ordering::Relaxed);
                    bail!("the link dropped mid-call")
                }
                Request::ItemsSince { .. } => std::future::pending().await,
                other => bail!("the fake peer does not answer {}", other.name()),
            }
        })
    }

    fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "data": "up"})
    }
}

/// `PEER_THREADS` threads owned by `host`, the shape of a long-used host:
/// a few live, the rest retired.
fn peer_snapshot(home: &Path, host: &str) -> Result<Value> {
    let scratch = river_pilot_core::store::Store::open(&home.join("scratch"))?;
    let template = Uuid::new_v4().to_string();
    let mut scratch = scratch;
    scratch.create(
        &template,
        "Remote",
        Workspace {
            cwd: "/home/remote".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let template = serde_json::to_value(scratch.thread(&template)?)?;
    let threads: Vec<Value> = (0..PEER_THREADS)
        .map(|index| {
            let mut thread = template.clone();
            thread["id"] = json!(Uuid::new_v4().to_string());
            thread["host"] = json!(host);
            if index >= 30 {
                thread["placement"] = json!("retired");
            }
            thread
        })
        .collect();
    Ok(json!({"threads": threads, "warps": [], "queued": [], "outstandingRequests": []}))
}

/// How long the peer snapshot's write held the store lock, from the lock's
/// own per-site record of `replica::apply_snapshot`.
fn snapshot_write(core: &Core) -> Option<Duration> {
    core.state
        .store
        .sites()
        .into_iter()
        .find(|(site, _)| {
            site.starts_with("crates/core/src/replica.rs") || site.contains("/replica.rs:")
        })
        .filter(|(_, site)| site.count > 0)
        .map(|(_, site)| site.hold.max)
}

fn fake_peer(home: &Path, drop_items: bool) -> Result<(String, Arc<FakePeer>)> {
    let host = Uuid::new_v4().to_string();
    let fake = Arc::new(FakePeer {
        snapshot: peer_snapshot(home, &host)?,
        drop_items,
        connected: AtomicBool::new(true),
        snapshots: AtomicUsize::new(0),
        drops: AtomicUsize::new(0),
    });
    Ok((host, fake))
}

fn link(core: &Core, host: &str, fake: &Arc<FakePeer>) -> Result<()> {
    let session: Arc<dyn Session> = fake.clone();
    core.state
        .peers
        .register(Arc::new(Peer::new(host.to_owned(), "vm".into(), session)))?;
    peers::spawn_sync(core, host);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catch_up_that_runs_for_minutes_leaves_local_threads_running() -> Result<()> {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let (host, fake) = fake_peer(fake_home.path(), false)?;
    let probe = disk_probe(fake_home.path(), &fake.snapshot, &host)?;
    let (core, events, _provider, launched, _git) = launch(home.path()).await?;
    link(&core, &host, &fake)?;
    eventually("the peer's snapshot write to hold the store", || {
        Ok(fake.snapshots.load(Ordering::Relaxed) == 1 && core.state.store.try_lock().is_none())
    })
    .await?;
    let writing = Instant::now();
    local_thread_runs(&core, &events, home.path(), launched, &probe).await?;
    let write = snapshot_write(&core).context("the snapshot write never held the store")?;
    eprintln!(
        "snapshot write held the store {} ms; the local turn started inside it and replied {} ms later",
        write.as_millis(),
        writing.elapsed().as_millis()
    );
    ensure!(fake.snapshots.load(Ordering::Relaxed) == 1);
    ensure!(
        core.state.peers.all().iter().all(|peer| !peer.synced()),
        "the catch-up is still waiting on the peer"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_drops_mid_sync_leaves_local_threads_running() -> Result<()> {
    let _one_at_a_time = ONE_AT_A_TIME.lock().await;
    let home = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let (host, fake) = fake_peer(fake_home.path(), true)?;
    let probe = disk_probe(fake_home.path(), &fake.snapshot, &host)?;
    let (core, events, _provider, launched, _git) = launch(home.path()).await?;
    link(&core, &host, &fake)?;
    local_thread_runs(&core, &events, home.path(), launched, &probe).await?;
    eventually("the catch-up to drop and start over", || {
        Ok(fake.drops.load(Ordering::Relaxed) >= 1 && fake.snapshots.load(Ordering::Relaxed) >= 2)
    })
    .await?;
    let restarted = Instant::now();
    local_thread_runs(&core, &events, home.path(), restarted, &probe).await?;
    fake.connected.store(false, Ordering::Relaxed);
    core.state.agent.shutdown();
    Ok(())
}
