//! Store lock load harness: history writers and user sends against one core.
//! `RIVER_PILOT_PERF_STORE=<dir with threads.sqlite> cargo test -p river-pilot-core
//! store_lock_load -- --ignored --nocapture` runs it against a reflinked copy
//! of a real store; without the variable it uses a fresh one.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor},
    app::{Core, Events, Install, NoopPlatform, State},
    model::{RuntimeEvent, Status, Workspace},
    queue::Delivery,
    session::Request,
    store::Store,
    store_lock,
};

struct Discard;

impl Events for Discard {
    fn emit(&self, _: &str, payload: Value) -> Result<()> {
        serde_json::to_vec(&payload)?;
        Ok(())
    }
}

struct Load {
    writers: usize,
    /// Pause between one writer's history items.
    write_every: Duration,
    warmup: Duration,
    seconds: u64,
    background: bool,
    /// Extra threads, each in its own deleted directory, for the repository sweep.
    workspaces: usize,
    sweep_every: Duration,
}

#[derive(Default)]
struct Report {
    send_ms: Vec<f64>,
    write_ms: Vec<f64>,
    wait_p99_ms: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn workspace() -> Workspace {
    Workspace {
        cwd: "/nonexistent/river-pilot-store-lock".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn model_item(index: usize, call: &str) -> Result<river_pilot_harness::Item> {
    let value = if index.is_multiple_of(2) {
        json!({"type":"function_call","call_id":call,"name":"bash","arguments":json!({"command":"cargo check -p river-pilot-core"}).to_string()})
    } else {
        json!({"type":"function_call_output","call_id":call,"output":"warning: unused variable\n".repeat(200)})
    };
    Ok(serde_json::from_value(value)?)
}

/// One history item through the agent loop's `Event::Persist` path: the
/// durable write, then its display items. The caller then reports the open
/// tool calls, as `emit_tools` does.
fn write_history(core: &Core, thread: &str, index: usize, call: &str) -> Result<f64> {
    let item = model_item(index, call)?;
    let started = Instant::now();
    crate::agent::persist_item(&mut core.state.store.lock(), thread, &item)?;
    for ui in crate::agent::ui_items(thread, &item, &mut Default::default(), false) {
        crate::agent::try_emit(core, thread, RuntimeEvent::Item { item: Box::new(ui) })?;
    }
    Ok(started.elapsed().as_secs_f64() * 1e3)
}

/// Load runs from start to `until`; samples count from `measured`, after
/// every task has started and warmed its caches.
#[derive(Clone, Copy)]
struct Window {
    measured: Instant,
    until: Instant,
}

async fn writer(core: Core, thread: String, every: Duration, window: Window) -> Result<Vec<f64>> {
    let mut times = Vec::new();
    let mut index = 0;
    while Instant::now() < window.until {
        let call = format!("call-{}", index / 2);
        let (worker, id) = (core.clone(), thread.clone());
        let measured = Instant::now() >= window.measured;
        let ms = tokio::task::spawn_blocking(move || {
            let ms = write_history(&worker, &id, index, &call)?;
            let running = if index.is_multiple_of(2) {
                vec![call]
            } else {
                Vec::new()
            };
            crate::agent::try_emit(
                &worker,
                &id,
                RuntimeEvent::Tools {
                    running,
                    waiting: false,
                },
            )?;
            anyhow::Ok(ms)
        })
        .await??;
        if measured {
            times.push(ms);
        }
        index += 1;
        if index.is_multiple_of(40) {
            for status in [Status::Idle, Status::Running] {
                let (worker, id) = (core.clone(), thread.clone());
                tokio::task::spawn_blocking(move || {
                    crate::agent::try_emit(
                        &worker,
                        &id,
                        RuntimeEvent::Status {
                            status,
                            turn: true,
                            failed_on: None,
                        },
                    )
                })
                .await??;
            }
        }
        tokio::time::sleep(every).await;
    }
    Ok(times)
}

async fn sender(core: Core, thread: String, window: Window) -> Result<Vec<f64>> {
    let mut times = Vec::new();
    while Instant::now() < window.until {
        let started = Instant::now();
        let reply = crate::action::dispatch(
            &core,
            Actor::User,
            Action::Send {
                id: thread.clone(),
                request: Some(Uuid::new_v4().to_string()),
                prompt: "Queued while the agent works".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: Delivery::Queue,
                page: None,
            },
        )
        .await?;
        if started >= window.measured {
            times.push(started.elapsed().as_secs_f64() * 1e3);
        }
        let request = reply["request"]
            .as_str()
            .context("send replied without a request")?
            .to_owned();
        crate::action::dispatch(
            &core,
            Actor::User,
            Action::DeleteQueued {
                id: thread.clone(),
                request,
            },
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(times)
}

/// A desktop client reloading what it shows while agents work.
async fn reader(core: Core, thread: String, until: Instant) -> Result<()> {
    while Instant::now() < until {
        for request in [
            Request::Snapshot,
            Request::TranscriptPage {
                thread_id: thread.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            },
        ] {
            crate::session::handle_in(&core, Actor::User, request, None).await?;
        }
        for operation in ["pr_index", "plans"] {
            crate::workflow::execute(&core, "", operation, json!({}), false).await?;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

/// The background loops a daemon runs that only read and write the store,
/// with every workspace's repository stale on each sweep.
/// `app::start` also resumes persistent threads, which would run a real
/// store's agents.
fn start_background(core: &Core, sweep_every: Duration) -> Result<()> {
    store_lock::checkpoint_in_background(core)?;
    crate::search::start(core);
    let needs = core.clone();
    core.runtime().spawn(async move {
        crate::needs_human::publish_periodically(&needs, Duration::from_secs(5)).await;
    });
    let urls = core.clone();
    core.runtime().spawn(async move {
        loop {
            urls.state
                .store
                .lock()
                .conn
                .execute(
                    "UPDATE repo_urls SET body=json_set(body,'$.checkedAt','2000-01-01T00:00:00Z')",
                    [],
                )
                .expect("aging repository checks");
            crate::repo_urls::refresh_all(&urls)
                .await
                .expect("refreshing repositories");
            tokio::time::sleep(sweep_every).await;
        }
    });
    Ok(())
}

fn open(root: &Path, load: &Load) -> Result<(tokio::runtime::Runtime, Core, Vec<String>)> {
    let mut store = Store::open(root)?;
    let ids: Vec<String> = (0..=load.writers)
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    for id in &ids {
        store.create(id, "Lock load", workspace())?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    }
    for index in 0..load.workspaces {
        let mut workspace = workspace();
        workspace.cwd = root
            .join(format!("deleted-{index}"))
            .to_string_lossy()
            .into_owned();
        store.create(&Uuid::new_v4().to_string(), "Deleted worktree", workspace)?;
    }
    let install = Install {
        root: root.to_path_buf(),
        resource_dir: root.to_path_buf(),
        system_config_dir: root.to_path_buf(),
        version: "perf".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_name("store-lock-load")
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Discard), Arc::new(NoopPlatform)) });
    if load.background {
        runtime.block_on(async { start_background(&core, load.sweep_every) })?;
    }
    Ok((runtime, core, ids))
}

fn run(root: &Path, load: &Load) -> Result<Report> {
    let (runtime, core, ids) = open(root, load)?;
    let measured = Instant::now() + load.warmup;
    let window = Window {
        measured,
        until: measured + Duration::from_secs(load.seconds),
    };
    let until = window.until;
    let (write_ms, send_ms) = runtime.block_on(async {
        let writers: Vec<_> = ids[1..]
            .iter()
            .map(|id| tokio::spawn(writer(core.clone(), id.clone(), load.write_every, window)))
            .collect();
        let send = tokio::spawn(sender(core.clone(), ids[0].clone(), window));
        let resetting = core.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(measured.into()).await;
            resetting.state.store.reset();
            resetting.state.reader.reset();
        });
        let read = tokio::spawn(reader(core.clone(), ids[1].clone(), until));
        let mut write_ms = Vec::new();
        for writer in writers {
            write_ms.extend(writer.await??);
        }
        read.await??;
        anyhow::Ok((write_ms, send.await??))
    })?;
    let mut report = Report {
        send_ms,
        write_ms,
        wait_p99_ms: 0.0,
    };
    report.send_ms.sort_by(f64::total_cmp);
    report.write_ms.sort_by(f64::total_cmp);
    let mut sites: Vec<(String, store_lock::Site)> = core.state.store.sites().into_iter().collect();
    sites.extend(
        core.state
            .reader
            .sites()
            .into_iter()
            .map(|(site, stats)| (format!("reader {site}"), stats)),
    );
    sites.sort_by_key(|(_, site)| std::cmp::Reverse(site.hold.max));
    println!(
        "{:<40} {:>7} {:>7} {:>7} {:>9} {:>9} {:>9} {:>9} {:>9}",
        "site",
        "count",
        "commits",
        "hold_s",
        "wait_p99",
        "wait_max",
        "hold_p50",
        "hold_p99",
        "hold_max"
    );
    for (name, site) in sites.iter().take(30) {
        let ms = |duration: Duration| duration.as_secs_f64() * 1e3;
        println!(
            "{:<40} {:>7} {:>7} {:>7.2} {:>9.1} {:>9.1} {:>9.2} {:>9.1} {:>9.1}",
            name.replace("crates/core/src/", ""),
            site.count,
            site.commits,
            site.hold.total.as_secs_f64(),
            ms(site.wait.quantile(0.99)),
            ms(site.wait.max),
            ms(site.hold.quantile(0.5)),
            ms(site.hold.quantile(0.99)),
            ms(site.hold.max),
        );
    }
    let mut waits = store_lock::Histogram::default();
    for (_, site) in &sites {
        waits.merge(&site.wait);
    }
    report.wait_p99_ms = waits.quantile(0.99).as_secs_f64() * 1e3;
    for (label, values) in [("send_ms", &report.send_ms), ("write_ms", &report.write_ms)] {
        println!(
            "{label} p50={:.1} p99={:.1} max={:.1} n={}",
            percentile(values, 0.5),
            percentile(values, 0.99),
            percentile(values, 1.0),
            values.len()
        );
    }
    println!(
        "lock_wait p99={:.1} max={:.1} n={}",
        report.wait_p99_ms,
        waits.max.as_secs_f64() * 1e3,
        waits.count()
    );
    drop(core);
    runtime.shutdown_timeout(Duration::from_secs(5));
    Ok(report)
}

#[test]
#[ignore = "load harness; set RIVER_PILOT_PERF_STORE for a real store"]
fn store_lock_load() -> Result<()> {
    let number = |name: &str, default: u64| -> Result<u64> {
        std::env::var(name)
            .ok()
            .map_or(Ok(default), |value| value.parse())
            .with_context(|| format!("parsing {name}"))
    };
    let load = Load {
        writers: number("RIVER_PILOT_PERF_WRITERS", 8)? as usize,
        write_every: Duration::from_millis(number("RIVER_PILOT_PERF_WRITE_MS", 50)?),
        warmup: Duration::from_secs(2),
        seconds: number("RIVER_PILOT_PERF_SECS", 20)?,
        background: number("RIVER_PILOT_PERF_BACKGROUND", 1)? == 1,
        workspaces: number("RIVER_PILOT_PERF_WORKSPACES", 0)? as usize,
        sweep_every: Duration::from_secs(number("RIVER_PILOT_PERF_SWEEP_SECS", 10)?),
    };
    let root = tempfile::tempdir_in(
        std::env::var_os("RIVER_PILOT_PERF_TMP").unwrap_or_else(|| std::env::temp_dir().into()),
    )?;
    if let Some(source) = std::env::var_os("RIVER_PILOT_PERF_STORE") {
        let status = std::process::Command::new("cp")
            .arg("--reflink=auto")
            .arg(Path::new(&source).join("threads.sqlite"))
            .arg(root.path().join("threads.sqlite"))
            .status()?;
        anyhow::ensure!(status.success(), "cloning the store failed");
    }
    run(root.path(), &load)?;
    Ok(())
}

#[test]
fn a_repository_sweep_holds_the_store_lock_once_per_phase() -> Result<()> {
    let root = tempfile::tempdir()?;
    let load = Load {
        writers: 0,
        write_every: Duration::ZERO,
        warmup: Duration::ZERO,
        seconds: 0,
        background: false,
        workspaces: 200,
        sweep_every: Duration::ZERO,
    };
    let (runtime, core, _) = open(root.path(), &load)?;
    runtime.block_on(crate::repo_urls::refresh_all(&core))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let checked: i64 = core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM repo_urls WHERE json_extract(body,'$.failures')=1",
            [],
            |row| row.get(0),
        )?;
        if checked > 200 {
            break;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the sweep recorded {checked} of 201 deleted workspaces in 30 s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let sweep: Vec<_> = core
        .state
        .store
        .sites()
        .into_iter()
        .filter(|(site, _)| site.contains("repo_urls.rs"))
        .collect();
    let (locks, commits) = sweep.iter().fold((0, 0), |(locks, commits), (_, site)| {
        (locks + site.count, commits + site.commits)
    });
    assert!(
        locks <= 2 && commits <= 2,
        "a sweep of 200 workspaces took the store lock {locks} times with {commits} commits: {sweep:#?}"
    );
    assert!(
        core.state.store.lock().claim_stale_repos(None)?.is_empty(),
        "a failed workspace waits before the next sweep"
    );
    drop(core);
    runtime.shutdown_timeout(Duration::from_secs(5));
    Ok(())
}

/// No program starts while the store is locked, by any of its locks: one
/// can take any time to finish, a hung git forever, and every other user of
/// the store, the daemon's stop included, would wait for it. A test build
/// panics, naming where the lock was taken; outside the lock it starts.
#[test]
fn no_program_starts_while_the_store_is_locked() -> Result<()> {
    fn start() -> std::io::Result<()> {
        #[cfg(unix)]
        let mut command = {
            let mut command = river_pilot_harness::environment::Grouped::new("/bin/sh");
            command.args(["-c", "exit 0"]);
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = river_pilot_harness::environment::Grouped::new("cmd.exe");
            command.args(["/c", "exit 0"]);
            command
        };
        command
            .output_blocking(None, river_pilot_harness::environment::Leftovers::Kill)
            .map(drop)
    }
    fn refused(locked: impl FnOnce()) -> String {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(locked))
            .expect_err("a program started while the store was locked")
            .downcast::<String>()
            .map(|message| *message)
            .unwrap_or_default()
    }
    let root = tempfile::tempdir()?;
    let store = Store::open(&root.path().join("data"))?;
    let archive = store_lock::TimedMutex::forbidding_spawns(store.archive_reader()?);
    let lock = store_lock::StoreLock::new(store)?;
    for message in [
        refused(|| {
            let _store = lock.lock();
            let _ = start();
        }),
        refused(|| {
            let _store = lock.try_lock().expect("the store was free");
            let _ = start();
        }),
        refused(|| lock.lock_fair(|_| drop(start()))),
        refused(|| {
            let _archive = archive.lock();
            let _ = start();
        }),
    ] {
        assert!(
            message.contains("store_lock_tests.rs"),
            "the panic names where the store was locked: {message}"
        );
    }
    start()?;
    Ok(())
}

/// Locking the same `Readers` pool twice on one thread would deadlock once
/// `count` threads do it concurrently (e.g. `briefs::read_one` calling
/// `peers::owner` while holding a reader). A test/debug build panics naming
/// both sites, while distinct pools on the same thread stay independent.
#[test]
fn nested_reader_lock_panics_and_distinct_pools_are_allowed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store_a = Store::open(&root.path().join("a"))?;
    let store_b = Store::open(&root.path().join("b"))?;
    let pool_a = store_lock::Readers::open(&store_a, 4)?;
    let pool_b = store_lock::Readers::open(&store_b, 2)?;

    let message = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _outer = pool_a.lock();
        let _inner = pool_a.lock();
    }))
    .expect_err("nested lock on the same reader pool must panic in test builds")
    .downcast::<String>()
    .map(|text| *text)
    .unwrap_or_default();
    assert!(
        message.contains("store_lock_tests.rs"),
        "panic should name the call sites: {message}"
    );

    // Unwinding cleaned up HELD_READERS, so the pool can be locked again,
    // and locking a second distinct pool on the same thread is allowed.
    let guard_a = pool_a.lock();
    let guard_b = pool_b.lock();
    drop(guard_a);
    drop(guard_b);
    let _again = pool_a.lock();

    // Release-mode warning path deduplicates per (outer, inner) pair.
    let outer = std::panic::Location::caller();
    let inner = std::panic::Location::caller();
    assert!(store_lock::nested_reader_lock(outer, inner, false));
    assert!(!store_lock::nested_reader_lock(outer, inner, false));
    Ok(())
}
