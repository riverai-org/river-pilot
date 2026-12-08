//! Store-lock load harness on a synthetic large host: thousands of mostly
//! retired threads, heavy persistent threads, a large `prs` table,
//! coordinators in `warp wait`, streaming workers, persistent turns that
//! settle thread callers' requests and tell watchers, and the archive sweep
//! writing to the same disk. Run on the disk under test:
//! `RIVER_PILOT_LOCK_LOAD_DIR=<dir> cargo test --release -p river-pilot-core
//! big_host_lock_load -- --ignored --nocapture`. `RIVER_PILOT_LOCK_LOAD_SECS`
//! sets the measured time (600), `RIVER_PILOT_LOCK_LOAD_SCALE` scales the
//! seeded data (1.0), and `RIVER_PILOT_LOCK_LOAD_SYNCHRONOUS` sets the write
//! connection's `PRAGMA synchronous` (the store's default when unset).

use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::emit,
    app::{Core, Events, Install, NoopPlatform, State},
    model::{Persistence, RuntimeEvent, Status, Workspace},
    store::Store,
    store_lock::Site,
};

const SLOW_MESSAGE: &str = "store lock was slow";

#[derive(Default)]
struct SlowLocks {
    count: AtomicU64,
    sites: Mutex<BTreeMap<String, (u64, u128)>>,
}

static SLOW: std::sync::LazyLock<SlowLocks> = std::sync::LazyLock::new(SlowLocks::default);
static MEASURING: AtomicBool = AtomicBool::new(false);

struct SlowSubscriber;

#[derive(Default)]
struct SlowFields {
    message: String,
    site: String,
    hold_ms: u128,
}

impl tracing::field::Visit for SlowFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            "site" => self.site = format!("{value:?}"),
            _ => {}
        }
    }

    fn record_u128(&mut self, field: &tracing::field::Field, value: u128) {
        if field.name() == "hold_ms" {
            self.hold_ms = value;
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.record_u128(field, u128::from(value));
    }
}

impl tracing::Subscriber for SlowSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = SlowFields::default();
        event.record(&mut fields);
        if fields.message != SLOW_MESSAGE || !MEASURING.load(Ordering::Relaxed) {
            return;
        }
        SLOW.count.fetch_add(1, Ordering::Relaxed);
        let mut sites = SLOW.sites.lock();
        let entry = sites.entry(fields.site).or_default();
        entry.0 += 1;
        entry.1 = entry.1.max(fields.hold_ms);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

struct Discard;

impl Events for Discard {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn env<T: std::str::FromStr>(name: &str, default: T) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|error| anyhow::anyhow!("{name}={value}: {error}")),
        Err(_) => Ok(default),
    }
}

fn workspace() -> Workspace {
    Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn item(thread: &str, id: &str, kind: &str, text: &str, state: &str) -> RuntimeEvent {
    let mut value = json!({"id":id,"threadId":thread,"kind":kind,"text":text,"state":state});
    if kind == "tool" {
        value["tool"] = json!({"name":"bash","arguments":{"command":"cargo test"},"output":text});
    }
    RuntimeEvent::Item {
        item: Box::new(serde_json::from_value(value).expect("item")),
    }
}

fn status(status: Status, turn: bool) -> RuntimeEvent {
    RuntimeEvent::Status {
        status,
        turn,
        failed_on: None,
    }
}

struct Seeded {
    heavy: Vec<String>,
    coordinators: Vec<String>,
    workers: Vec<Vec<String>>,
}

fn seed(store: &mut Store, scale: f64) -> Result<Seeded> {
    let started = Instant::now();
    let scaled = |n: f64| ((n * scale) as usize).max(1);
    let mut retired = Vec::new();
    for index in 0..scaled(3000.0) {
        let id = Uuid::new_v4().to_string();
        store.create(&id, &format!("Retired {index}"), workspace())?;
        retired.push(id);
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired')",
        [],
    )?;
    let mut created = |title: &str| -> Result<String> {
        let id = Uuid::new_v4().to_string();
        store.create(&id, title, workspace())?;
        Ok(id)
    };
    let heavy = (0..11)
        .map(|index| created(&format!("Persistent {index}")))
        .collect::<Result<Vec<_>>>()?;
    let coordinators = (0..9)
        .map(|index| created(&format!("Coordinator {index}")))
        .collect::<Result<Vec<_>>>()?;
    let workers = (0..9)
        .map(|group| {
            (0..3)
                .map(|index| created(&format!("Worker {group}.{index}")))
                .collect::<Result<Vec<_>>>()
        })
        .collect::<Result<Vec<_>>>()?;
    for index in 0..scaled(150.0) {
        created(&format!("Idle {index}"))?;
    }
    for id in &heavy {
        let mut thread = store.thread(id)?;
        thread.persistent = Some(Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        });
        store.save_thread(&thread)?;
    }
    for id in &coordinators {
        let mut thread = store.thread(id)?;
        thread.delegate = true;
        store.save_thread(&thread)?;
    }
    for (index, id) in heavy.iter().enumerate() {
        let items = scaled(15_000.0 + 1_000.0 * index as f64) as i64;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
            INSERT INTO items SELECT ?1,'seed-'||x,json_object('id','seed-'||x,'threadId',?1,
                'kind',CASE x%3 WHEN 0 THEN 'assistant' WHEN 1 THEN 'tool' ELSE 'reasoning' END,
                'state','complete','at','2026-12-01T00:00:00.000Z','text',hex(randomblob(3000))),x FROM n",
            rusqlite::params![id, items],
        )?;
    }
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
        INSERT INTO prs SELECT 'https://github.com/example/repo/pull/'||x,?1,json_object(
            'url','https://github.com/example/repo/pull/'||x,'number',x,'state','open',
            'lastCheckedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'checks',hex(randomblob(4300))) FROM n",
        rusqlite::params![heavy[0], scaled(3800.0) as i64],
    )?;
    for (coordinator, group) in coordinators.iter().zip(&workers) {
        for target in group.iter().chain(&heavy) {
            store.conn.execute(
                "INSERT INTO watches VALUES(?1,'thread',?2)",
                [coordinator, target],
            )?;
        }
    }
    store.conn.execute(
        "INSERT INTO watches VALUES(?1,'all','')",
        [&coordinators[0]],
    )?;
    let (threads, items, prs, bytes): (i64, i64, i64, i64) = store.conn.query_row(
        "SELECT (SELECT count(*) FROM threads),(SELECT count(*) FROM items),(SELECT count(*) FROM prs),
            (SELECT page_count*page_size FROM pragma_page_count(),pragma_page_size())",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    println!(
        "seeded threads={threads} retired={} items={items} prs={prs} db_mb={} seconds={:.0}",
        retired.len(),
        bytes >> 20,
        started.elapsed().as_secs_f64()
    );
    Ok(Seeded {
        heavy,
        coordinators,
        workers,
    })
}

async fn work(core: Core, thread: String, until: Instant) {
    let output = "x".repeat(60 * 1024);
    let mut turn = 0;
    while Instant::now() < until {
        turn += 1;
        emit(&core, &thread, status(Status::Running, true));
        let call = format!("call-{turn}-{}", Uuid::new_v4());
        emit(
            &core,
            &thread,
            RuntimeEvent::Tools {
                running: vec![call.clone()],
                waiting: false,
            },
        );
        emit(
            &core,
            &thread,
            item(&thread, &call, "tool", "cargo test", "running"),
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        emit(
            &core,
            &thread,
            item(&thread, &call, "tool", &output, "complete"),
        );
        emit(
            &core,
            &thread,
            RuntimeEvent::Tools {
                running: Vec::new(),
                waiting: false,
            },
        );
        let id = format!("reply-{turn}-{}", Uuid::new_v4());
        let mut text = String::new();
        for _ in 0..60 {
            text.push_str("Streaming tokens from a model at a realistic rate. ");
            emit(
                &core,
                &thread,
                item(&thread, &id, "assistant", &text, "running"),
            );
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
        emit(
            &core,
            &thread,
            item(&thread, &id, "assistant", &text, "complete"),
        );
        emit(&core, &thread, status(Status::Idle, false));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn persistent_turns(core: Core, seeded: Arc<Seeded>, until: Instant) -> u64 {
    let mut turns = 0;
    while Instant::now() < until {
        let thread = &seeded.heavy[turns as usize % seeded.heavy.len()];
        let caller = &seeded.coordinators[turns as usize % seeded.coordinators.len()];
        let request = Uuid::new_v4().to_string();
        core.state
            .store
            .lock()
            .conn
            .execute(
                "INSERT INTO requests VALUES(?1,?2,json_object('id',?1,'threadId',?2,'caller',json_object('kind','thread','thread',?3),'state','active'))",
                [&request, thread, caller],
            )
            .expect("request");
        emit(&core, thread, status(Status::Running, true));
        let reply = format!(
            "Checked https://github.com/example/repo/pull/{} and https://github.com/Example/Other/pull/{turns}.",
            turns + 1
        );
        emit(
            &core,
            thread,
            item(
                thread,
                &format!("reply-{request}"),
                "assistant",
                &reply,
                "complete",
            ),
        );
        emit(&core, thread, status(Status::Idle, false));
        turns += 1;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    turns
}

async fn coordinate(core: Core, caller: String, workers: Vec<String>, until: Instant) -> u64 {
    let mut waits = 0;
    while Instant::now() < until {
        let wait = crate::warps::execute(
            &core,
            &caller,
            json!({"op":"wait","threads":workers,"timeout_minutes":30}),
        );
        match tokio::time::timeout_at(until.into(), wait).await {
            Ok(result) => {
                result.expect("warp wait");
                waits += 1;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(_) => break,
        }
    }
    waits
}

fn fsync_pressure(dir: &Path, until: Instant) -> Result<u64> {
    let block = vec![7_u8; 4 << 20];
    let mut synced = 0;
    while Instant::now() < until {
        let path = dir.join(format!("pressure-{}", synced % 8));
        let mut file = fs_err::File::create(&path)?;
        file.write_all(&block)?;
        file.sync_all()?;
        synced += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(synced)
}

fn report(label: &str, site: &Site) {
    let ms = |duration: Duration| duration.as_secs_f64() * 1e3;
    println!(
        "{label} locks={} hold_p50_ms={:.2} hold_p99_ms={:.2} hold_max_ms={:.1} wait_p99_ms={:.2} wait_max_ms={:.1} hold_total_s={:.1} commits={}",
        site.count,
        ms(site.hold.quantile(0.5)),
        ms(site.hold.quantile(0.99)),
        ms(site.hold.max),
        ms(site.wait.quantile(0.99)),
        ms(site.wait.max),
        site.hold.total.as_secs_f64(),
        site.commits,
    );
}

#[test]
#[ignore = "load harness; needs RIVER_PILOT_LOCK_LOAD_DIR"]
fn big_host_lock_load() -> Result<()> {
    let dir = std::env::var_os("RIVER_PILOT_LOCK_LOAD_DIR")
        .context("RIVER_PILOT_LOCK_LOAD_DIR is unset")?;
    let seconds: u64 = env("RIVER_PILOT_LOCK_LOAD_SECS", 600)?;
    let scale: f64 = env("RIVER_PILOT_LOCK_LOAD_SCALE", 1.0)?;
    let synchronous = std::env::var("RIVER_PILOT_LOCK_LOAD_SYNCHRONOUS").ok();
    let _ = tracing::subscriber::set_global_default(SlowSubscriber);
    let root = tempfile::tempdir_in(&dir)?;
    let mut store = Store::open(root.path())?;
    let seeded = Arc::new(seed(&mut store, scale)?);
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "lock-load".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    if let Some(synchronous) = &synchronous {
        state
            .store
            .lock()
            .conn
            .pragma_update(None, "synchronous", synchronous)?;
    }
    let mode: i64 = state
        .store
        .lock()
        .conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(16)
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Discard), Arc::new(NoopPlatform)) });
    let pressure_dir = root.path().join("pressure");
    fs_err::create_dir_all(&pressure_dir)?;
    core.state.store.reset();
    core.state.reader.reset();
    MEASURING.store(true, Ordering::Relaxed);
    let cpu = crate::perf_tests::cpu_seconds()?;
    let started = Instant::now();
    let until = started + Duration::from_secs(seconds);
    let (turns, waits, sweeps, synced) = runtime.block_on(async {
        let mut workers = Vec::new();
        for id in seeded.workers.iter().flatten() {
            workers.push(tokio::spawn(work(core.clone(), id.clone(), until)));
        }
        let mut coordinators = Vec::new();
        for (caller, group) in seeded.coordinators.iter().zip(&seeded.workers) {
            coordinators.push(tokio::spawn(coordinate(
                core.clone(),
                caller.clone(),
                group.clone(),
                until,
            )));
        }
        let turns = tokio::spawn(persistent_turns(core.clone(), seeded.clone(), until));
        let archiver = core.clone();
        let sweeps = tokio::task::spawn_blocking(move || {
            let mut sweeps = 0;
            while Instant::now() < until {
                crate::records::archive_changed_shared(&archiver.state.archive, &|| {
                    Instant::now() >= until
                })
                .expect("archive sweep");
                sweeps += 1;
            }
            sweeps
        });
        let pressure = tokio::task::spawn_blocking(move || fsync_pressure(&pressure_dir, until));
        for worker in workers {
            worker.await?;
        }
        let mut waits = 0;
        for coordinator in coordinators {
            waits += coordinator.await?;
        }
        anyhow::Ok((turns.await?, waits, sweeps.await?, pressure.await??))
    })?;
    MEASURING.store(false, Ordering::Relaxed);
    let wall = started.elapsed().as_secs_f64();
    let cpu = crate::perf_tests::cpu_seconds()? - cpu;
    let mut total = Site::default();
    let mut sites: Vec<(String, Site)> = core.state.store.sites().into_iter().collect();
    for (_, site) in &sites {
        total.merge(site);
    }
    println!(
        "big_host_lock_load seconds={wall:.0} synchronous={mode} persistent_turns={turns} warp_waits={waits} archive_sweeps={sweeps} fsyncs={synced}"
    );
    println!(
        "slow_locks count={} cpu_cores={:.2}",
        SLOW.count.load(Ordering::Relaxed),
        cpu / wall
    );
    report("store_lock", &total);
    let readers = core.state.reader.sites();
    let mut read = Site::default();
    for site in readers.values() {
        read.merge(site);
    }
    report("readers", &read);
    for (site, stats) in readers.iter().filter(|(site, _)| site.contains("warps.rs")) {
        report(&format!("reader site={site}"), stats);
    }
    sites.sort_by_key(|(_, site)| std::cmp::Reverse(site.hold.total));
    for (site, stats) in sites.iter().take(12) {
        report(&format!("site={site}"), stats);
    }
    let mut slow: Vec<_> = SLOW.sites.lock().clone().into_iter().collect();
    slow.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    for (site, (count, max)) in slow.iter().take(12) {
        println!("slow_site site={site} count={count} hold_max_ms={max}");
    }
    Ok(())
}

#[test]
#[ignore = "load harness; needs RIVER_PILOT_LOCK_LOAD_DIR"]
fn many_concurrent_warp_waiters() -> Result<()> {
    let dir = std::env::var_os("RIVER_PILOT_LOCK_LOAD_DIR")
        .context("RIVER_PILOT_LOCK_LOAD_DIR is unset")?;
    let _ = tracing::subscriber::set_global_default(SlowSubscriber);
    let root = tempfile::tempdir_in(&dir)?;
    let mut store = Store::open(root.path())?;
    let seeded = Arc::new(seed(&mut store, 0.1)?);
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "waiters-load".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let worker_threads = 2;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Discard), Arc::new(NoopPlatform)) });
    let waiters = 36_usize;
    let seconds: u64 = env("RIVER_PILOT_LOCK_LOAD_SECS", 30)?;
    let until = Instant::now() + Duration::from_secs(seconds);
    core.state.store.reset();
    core.state.reader.reset();
    let timer_alive = Arc::new(AtomicBool::new(true));
    let timer_flag = timer_alive.clone();
    let timer_until = until;
    let timer = runtime.spawn(async move {
        let mut ticks = 0_u64;
        let mut max_gap_ms = 0_u64;
        let mut last_tick = Instant::now();
        while Instant::now() < timer_until && timer_flag.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let now = Instant::now();
            let gap = now.duration_since(last_tick).as_millis() as u64;
            if gap > max_gap_ms {
                max_gap_ms = gap;
            }
            last_tick = now;
            ticks += 1;
        }
        (ticks, max_gap_ms)
    });
    let (waits, completions) = runtime.block_on(async {
        for thread in seeded.workers.iter().flatten() {
            emit(&core, thread, status(Status::Running, true));
        }
        let mut handles = Vec::new();
        for index in 0..waiters {
            let caller = &seeded.coordinators[index % seeded.coordinators.len()];
            let workers: Vec<String> = seeded.workers[index % seeded.workers.len()].clone();
            let core = core.clone();
            let caller = caller.clone();
            handles.push(tokio::spawn(async move {
                let mut settled_waits = 0_u64;
                loop {
                    let wait = crate::warps::execute(
                        &core,
                        &caller,
                        json!({"op":"wait","threads":workers,"timeout_minutes":1}),
                    );
                    match tokio::time::timeout(Duration::from_secs(3), wait).await {
                        Ok(Ok(result)) => {
                            if result["threads"]
                                .as_array()
                                .is_some_and(|arr| arr.iter().all(|t| t["settled"] == true))
                            {
                                settled_waits += 1;
                            }
                        }
                        Ok(Err(error)) => panic!("warp wait failed: {error:#}"),
                        Err(_) => {}
                    }
                    if Instant::now() >= until {
                        break;
                    }
                }
                settled_waits
            }));
        }
        let trigger_core = core.clone();
        let trigger_seeded = seeded.clone();
        let trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            for thread in trigger_seeded.workers.iter().flatten() {
                emit(&trigger_core, thread, status(Status::Idle, false));
            }
            let mut triggered = 1_u64;
            while Instant::now() < until {
                for thread in trigger_seeded.workers.iter().flatten() {
                    emit(&trigger_core, thread, status(Status::Running, true));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                for thread in trigger_seeded.workers.iter().flatten() {
                    emit(&trigger_core, thread, status(Status::Idle, false));
                }
                triggered += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            triggered
        });
        let mut total_waits = 0_u64;
        let mut completions = 0_u64;
        for handle in handles {
            let w = handle.await.expect("waiter task");
            assert!(w > 0, "every waiter must see at least one settled result");
            total_waits += w;
            completions += 1;
        }
        let triggers = trigger.await.expect("trigger task");
        println!("triggers={triggers}");
        (total_waits, completions)
    });
    timer_alive.store(false, Ordering::Relaxed);
    let (timer_ticks, max_timer_gap_ms) = runtime.block_on(timer).expect("timer task");
    let readers = core.state.reader.sites();
    let mut read = Site::default();
    for site in readers.values() {
        read.merge(site);
    }
    let store_holds: u64 = core
        .state
        .store
        .sites()
        .values()
        .map(|s| s.hold.total.as_millis() as u64)
        .sum();
    println!(
        "many_concurrent_warp_waiters waiters={waiters} worker_threads={worker_threads} \
         warp_waits={waits} completions={completions} timer_ticks={timer_ticks} \
         max_timer_gap_ms={max_timer_gap_ms} seconds={seconds}"
    );
    report("readers", &read);
    for (site, stats) in readers.iter().filter(|(site, _)| site.contains("warps.rs")) {
        report(&format!("reader site={site}"), stats);
    }
    println!("store_hold_total_ms={store_holds}");
    assert_eq!(completions, waiters as u64, "all waiters must complete");
    assert!(
        waits > 0,
        "at least one waiter must have seen a settled result"
    );
    assert!(
        timer_ticks > 100,
        "async timer must tick steadily (got {timer_ticks}), proving workers were not starved"
    );
    assert!(
        max_timer_gap_ms < 1000,
        "max timer gap {max_timer_gap_ms}ms must be < 1000ms (workers not blocked)"
    );
    Ok(())
}
