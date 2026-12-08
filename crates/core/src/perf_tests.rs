//! Load harness for the desktop's hot paths, run against a copy of a real
//! store: `RIVER_PILOT_PERF_STORE=<dir with threads.sqlite> cargo test -p
//! river-pilot-core perf_live_load -- --ignored --nocapture`. The directory also
//! holds the store's `remote-control-host-id`, or its threads are another
//! host's and the store does not open. It is cloned first; the original is
//! never opened.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::emit,
    app::{Core, Events, Install, NoopPlatform, State},
    model::{RuntimeEvent, Workspace},
    store::Store,
};

#[derive(Default)]
struct Recorder {
    totals: Mutex<BTreeMap<String, (u64, u64)>>,
    changed: tokio::sync::Notify,
}

impl Events for Recorder {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-changed" {
            self.changed.notify_one();
        }
        let bytes = serde_json::to_vec(&payload)?.len() as u64;
        let mut totals = self.totals.lock();
        let entry = totals.entry(name.to_owned()).or_default();
        entry.0 += 1;
        entry.1 += bytes;
        Ok(())
    }
}

pub(crate) fn cpu_seconds() -> Result<f64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "time=", "-p", &std::process::id().to_string()])
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    let mut seconds = 0.0;
    for part in text.trim().split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().context("parsing ps time")?;
    }
    Ok(seconds)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn item(thread: &str, id: &str, kind: &str, text: &str, state: &str) -> RuntimeEvent {
    let mut value = json!({"id":id,"threadId":thread,"kind":kind,"text":text,"state":state});
    if kind == "tool" {
        value["tool"] = json!({"name":"bash","arguments":{"command":text},"output":null});
    }
    RuntimeEvent::Item {
        item: Box::new(serde_json::from_value(value).expect("item")),
    }
}

async fn stream(core: Core, thread: String, until: Instant) {
    const CHUNK: &str = "Streaming tokens from a model at a realistic rate. ";
    let mut message = 0;
    while Instant::now() < until {
        message += 1;
        let id = format!("perf-{message}-{}", Uuid::new_v4());
        let call = format!("call-{id}");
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
            item(&thread, &call, "tool", "cargo check", "running"),
        );
        emit(
            &core,
            &thread,
            RuntimeEvent::Command {
                text: "cargo check".into(),
                exit_code: Some(0),
            },
        );
        emit(
            &core,
            &thread,
            item(&thread, &call, "tool", "cargo check", "complete"),
        );
        emit(
            &core,
            &thread,
            RuntimeEvent::Tools {
                running: Vec::new(),
                waiting: false,
            },
        );
        let mut text = String::new();
        for _ in 0..240 {
            if Instant::now() >= until {
                break;
            }
            text.push_str(CHUNK);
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
        emit(
            &core,
            &thread,
            RuntimeEvent::Usage {
                used: 1000,
                window: 200_000,
                trigger: 150_000,
                estimated: false,
            },
        );
    }
}

async fn time_create(core: &Core, cwd: &str) -> Result<f64> {
    let started = Instant::now();
    crate::workflow::execute(
        core,
        &Uuid::new_v4().to_string(),
        "create",
        json!({"title":"New thread","untitled":true,"cwd":cwd,"model":"claude-opus-5-5","effort":"high","contextWindow":null}),
        false,
    )
    .await?;
    Ok(started.elapsed().as_secs_f64() * 1e3)
}

/// How many of `threads`, a JSON array of ids, have no turns position.
fn unfolded(core: &Core, threads: &str) -> Result<i64> {
    Ok(core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM json_each(?1) WHERE value NOT IN (SELECT thread_id FROM turns_through
            WHERE generation=(SELECT generation FROM log_self))",
        [threads],
        |row| row.get(0),
    )?)
}

/// When every thread of `threads` has its turns, in seconds since `started`.
async fn folded_under_load(core: Core, threads: String, started: Instant) -> Result<f64> {
    while unfolded(&core, &threads)? > 0 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(started.elapsed().as_secs_f64())
}

/// What `backfill_under_load` saw, in seconds since the load started:
/// when the projector's first pass began, when every thread had its
/// directory row, the threads whose turns that start had to fold, and
/// when the last of them was folded, if the load outlasted it.
struct Backfill {
    from: f64,
    to: f64,
    first: String,
    folded: Option<f64>,
}

/// Starts the projector five seconds into the load, on a directory that
/// must be empty.
async fn backfill_under_load(
    core: Core,
    started: Instant,
) -> Result<(Backfill, tokio::task::JoinHandle<Result<f64>>)> {
    tokio::time::sleep(Duration::from_secs(5)).await;
    let count = |sql: &str| -> Result<i64> {
        Ok(core
            .state
            .reader
            .lock()
            .conn
            .query_row(sql, [], |row| row.get(0))?)
    };
    let rows = "SELECT count(*) FROM directory";
    anyhow::ensure!(
        count(rows)? == 0,
        "the directory holds rows before the projector starts"
    );
    let listed = count(
        "SELECT count(*) FROM threads WHERE json_extract(body,'$.host')=(SELECT host FROM log_self)
            AND json_extract(body,'$.deleted') IS NOT 1",
    )?;
    let first = {
        let reader = core.state.reader.lock();
        serde_json::to_string(&crate::turn_rows::behind(&reader.conn, &reader.host)?)?
    };
    let from = started.elapsed().as_secs_f64();
    crate::projector::spawn(&core);
    let folded = tokio::spawn(folded_under_load(core.clone(), first.clone(), started));
    while count(rows)? < listed {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let backfill = Backfill {
        from,
        to: started.elapsed().as_secs_f64(),
        first,
        folded: None,
    };
    Ok((backfill, folded))
}

fn summary(label: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    println!(
        "{label} p50={:.1} p95={:.1} max={:.1} n={}",
        percentile(&values, 0.5),
        percentile(&values, 0.95),
        percentile(&values, 1.0),
        values.len()
    );
}

fn clone_store(source: &Path, target: &Path) -> Result<()> {
    let status = std::process::Command::new("cp")
        .arg(if cfg!(target_os = "macos") {
            "-c"
        } else {
            "--reflink=auto"
        })
        .arg(source.join("threads.sqlite"))
        .arg(target.join("threads.sqlite"))
        .status()?;
    anyhow::ensure!(status.success(), "cloning the store failed");
    let host = "remote-control-host-id";
    if source.join(host).try_exists()? {
        fs_err::copy(source.join(host), target.join(host))?;
    }
    Ok(())
}

#[test]
#[ignore = "load harness; needs RIVER_PILOT_PERF_STORE"]
fn perf_live_load() -> Result<()> {
    let source =
        std::env::var_os("RIVER_PILOT_PERF_STORE").context("RIVER_PILOT_PERF_STORE is unset")?;
    let streams: usize = std::env::var("RIVER_PILOT_PERF_STREAMS")
        .ok()
        .map_or(Ok(10), |value| value.parse())?;
    let seconds: u64 = std::env::var("RIVER_PILOT_PERF_SECS")
        .ok()
        .map_or(Ok(30), |value| value.parse())?;
    let root = tempfile::tempdir()?;
    clone_store(Path::new(&source), root.path())?;
    let opened = Instant::now();
    let mut store = Store::open(root.path())?;
    let open_ms = opened.elapsed().as_secs_f64() * 1e3;
    for (name, call) in [
        (
            "threads",
            (|store: &Store| Ok(serde_json::to_vec(&store.threads()?)?.len()))
                as fn(&Store) -> Result<usize>,
        ),
        ("needs_human", |store| {
            Ok(serde_json::to_vec(&store.needs_human(None)?)?.len())
        }),
        ("pr_index", |store| {
            Ok(serde_json::to_vec(&store.pr_index()?)?.len())
        }),
        ("plans", |store| {
            Ok(serde_json::to_vec(&store.plans()?)?.len())
        }),
        ("repo_urls", |store| {
            Ok(serde_json::to_vec(&store.repo_urls()?)?.len())
        }),
        ("startup_snapshot", |store| {
            Ok(serde_json::to_vec(&store.startup_snapshot()?)?.len())
        }),
    ] {
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..7 {
            let at = Instant::now();
            bytes = call(&store)?;
            times.push(at.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "query {name:<18} median_ms={:>7.1} bytes={bytes}",
            percentile(&times, 0.5)
        );
    }
    let ids: Vec<String> = (0..streams).map(|_| Uuid::new_v4().to_string()).collect();
    for id in &ids {
        store.create(
            id,
            "Perf stream",
            Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    }
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        [],
    )?;
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "perf".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(16)
        .enable_all()
        .build()?;
    let recorder = Arc::new(Recorder::default());
    let core =
        runtime.block_on(async { Core::new(state, recorder.clone(), Arc::new(NoopPlatform)) });
    let projecting = std::env::var_os("RIVER_PILOT_PERF_PROJECTOR").is_some();
    let create_cwd = match std::env::var("RIVER_PILOT_PERF_CREATE_CWD") {
        Ok(cwd) => cwd,
        Err(_) => Path::new(&std::env::var("CARGO_MANIFEST_DIR")?)
            .join("../..")
            .canonicalize()?
            .to_string_lossy()
            .into_owned(),
    };
    let idle_creates = runtime.block_on(async {
        let mut times = Vec::new();
        for _ in 0..5 {
            times.push(time_create(&core, &create_cwd).await?);
        }
        anyhow::Ok(times)
    })?;
    let probe_id = ids[0].clone();
    let cpu = cpu_seconds()?;
    let started = Instant::now();
    let until = started + Duration::from_secs(seconds);
    let samples = runtime.block_on(async {
        let mut tasks = Vec::new();
        for id in &ids {
            tasks.push(tokio::spawn(stream(core.clone(), id.clone(), until)));
        }
        let (reloader, changes) = (core.clone(), recorder.clone());
        tasks.push(tokio::spawn(async move {
            while Instant::now() < until {
                if tokio::time::timeout_at(until.into(), changes.changed.notified())
                    .await
                    .is_err()
                {
                    break;
                }
                for operation in ["pr_index", "plans"] {
                    let core = reloader.clone();
                    tokio::spawn(async move {
                        let value =
                            crate::workflow::execute(&core, "", operation, json!({}), false)
                                .await?;
                        anyhow::Ok(serde_json::to_vec(&value)?.len())
                    })
                    .await
                    .expect("reload task")
                    .expect("reload");
                }
            }
        }));
        let (creator, cwd) = (core.clone(), create_cwd.clone());
        let loaded_creates = tokio::spawn(async move {
            let mut times = Vec::new();
            tokio::time::sleep(Duration::from_secs(3)).await;
            while Instant::now() + Duration::from_secs(2) < until {
                times.push(time_create(&creator, &cwd).await.expect("create"));
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            times
        });
        let ticker = core.clone();
        tasks.push(tokio::spawn(async move {
            let mut next = Instant::now() + Duration::from_secs(5);
            while next < until {
                tokio::time::sleep_until(next.into()).await;
                if let Err(error) = crate::repo_urls::refresh_all(&ticker).await {
                    panic!("refresh_all: {error:#}");
                }
                next += Duration::from_secs(60);
            }
        }));
        let backfill = projecting.then(|| tokio::spawn(backfill_under_load(core.clone(), started)));
        let mut samples = Vec::new();
        while Instant::now() < until {
            let asked = Instant::now();
            let probe = core.clone();
            let id = probe_id.clone();
            tokio::spawn(async move { probe.state.store.lock().thread(&id).map(|_| ()) }).await??;
            samples.push((
                asked.duration_since(started).as_secs_f64(),
                asked.elapsed().as_secs_f64() * 1e3,
            ));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for task in tasks {
            task.await?;
        }
        let backfill = match backfill {
            Some(backfill) => {
                let (mut backfill, folded) = backfill.await??;
                if folded.is_finished() {
                    backfill.folded = Some(folded.await??);
                } else {
                    folded.abort();
                }
                Some(backfill)
            }
            None => None,
        };
        anyhow::Ok((samples, loaded_creates.await?, backfill))
    })?;
    let (samples, loaded_creates, backfill) = samples;
    let wall = started.elapsed().as_secs_f64();
    let cpu = cpu_seconds()? - cpu;
    let mut latencies: Vec<f64> = samples.iter().map(|(_, ms)| *ms).collect();
    latencies.sort_by(f64::total_cmp);
    println!("perf_live_load streams={streams} seconds={seconds} store_open_ms={open_ms:.0}");
    println!(
        "probe_ms p50={:.1} p95={:.1} p99={:.1} max={:.1} n={} over_16ms={} over_100ms={}",
        percentile(&latencies, 0.5),
        percentile(&latencies, 0.95),
        percentile(&latencies, 0.99),
        percentile(&latencies, 1.0),
        latencies.len(),
        latencies.iter().filter(|ms| **ms > 16.0).count(),
        latencies.iter().filter(|ms| **ms > 100.0).count(),
    );
    let mut worst = samples.clone();
    worst.sort_by(|a, b| b.1.total_cmp(&a.1));
    println!(
        "probe_worst {}",
        worst
            .iter()
            .take(5)
            .map(|(at, ms)| format!("t={at:.1}s:{ms:.0}ms"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!("cpu_cores={:.2}", cpu / wall);
    let (rows, threads): (i64, i64) = core.state.store.lock().conn.query_row(
        "SELECT (SELECT count(*) FROM directory),
            (SELECT count(*) FROM threads WHERE json_extract(body,'$.host')=(SELECT host FROM log_self)
                AND json_extract(body,'$.deleted') IS NOT 1)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    println!("projector on={projecting} directory_rows={rows} listed_threads={threads}");
    if let Some(Backfill {
        from,
        to,
        first,
        folded,
    }) = backfill
    {
        let during: Vec<f64> = samples
            .iter()
            .filter(|(at, _)| (from..=to).contains(at))
            .map(|(_, ms)| *ms)
            .collect();
        println!(
            "projector backfill_from_s={from:.2} backfill_to_s={to:.2} probes_during={} probe_max_during_ms={:.1}",
            during.len(),
            during.iter().copied().fold(0.0, f64::max)
        );
        let threads = serde_json::from_str::<Vec<String>>(&first)?.len();
        match folded {
            Some(folded) => {
                println!("projector first_fold threads={threads} from_s={from:.2} to_s={folded:.2}")
            }
            None => println!(
                "projector first_fold threads={threads} unfinished left={}",
                unfolded(&core, &first)?
            ),
        }
    }
    for (site, stats) in core.state.store.sites() {
        if site.contains("projector.rs") || site.contains("turn_rows.rs") {
            println!(
                "projector_lock site={site} holds={} hold_p50_ms={:.2} hold_p95_ms={:.2} hold_max_ms={:.2} hold_total_ms={:.1}",
                stats.count,
                stats.hold.quantile(0.5).as_secs_f64() * 1e3,
                stats.hold.quantile(0.95).as_secs_f64() * 1e3,
                stats.hold.max.as_secs_f64() * 1e3,
                stats.hold.total.as_secs_f64() * 1e3
            );
        }
    }
    let (rows, bytes, folded): (i64, i64, i64) = core.state.store.lock().conn.query_row(
        "SELECT (SELECT count(*) FROM turns), (SELECT coalesce(sum(length(body)),0) FROM turns),
            (SELECT count(*) FROM turns_through)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let behind = {
        let reader = core.state.reader.lock();
        crate::turn_rows::behind(&reader.conn, &reader.host)?.len()
    };
    println!("turns rows={rows} bytes={bytes} folded_threads={folded} threads_behind={behind}");
    {
        let reader = core.state.reader.lock();
        let (mut directory, mut after) = (0, None);
        loop {
            let page = crate::sync::directory(
                &reader.conn,
                crate::sync::DirectoryArgs {
                    retired: false,
                    after: after.take(),
                    limit_bytes: None,
                },
            )?;
            directory += serde_json::to_vec(&page)?.len();
            after = serde_json::from_value(page["next"].clone())?;
            if after.is_none() {
                break;
            }
        }
        let newest = |rows: i64| -> Result<(i64, i64, i64)> {
            Ok(reader.conn.query_row(
                "SELECT count(*), count(newest), coalesce(sum(newest), 0) FROM (
                    SELECT (SELECT sum(length(body) + 96) FROM (
                        SELECT body FROM turns WHERE thread_id=directory.id ORDER BY seq DESC LIMIT ?1)) AS newest
                    FROM directory WHERE coalesce(json_extract(body,'$.placement'),'')!='retired')",
                [rows],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        };
        let ((live, folded, one), (_, _, three)) = (newest(1)?, newest(3)?);
        println!(
            "bootstrap directory_bytes={directory} live_threads={live} folded={folded} newest_row_bytes={one} newest_3_rows_bytes={three}"
        );
        let mut kinds = reader.conn.prepare(
            "SELECT kind, count(*), sum(length(value)), sum(text), max(text),
                    sum(text > 256), sum(text > 512), sum(text > 1024) FROM (
                SELECT value, coalesce(length(CAST(json_extract(value,'$.text') AS BLOB)), 0) AS text,
                    CASE json_extract(value,'$.kind')
                        WHEN 'assistant' THEN CASE
                            WHEN json_extract(value,'$.reply') THEN 'reply'
                            WHEN json_extract(value,'$.notification') THEN 'notification'
                            ELSE 'prose' END
                        ELSE json_extract(value,'$.kind') END AS kind
                FROM turns, json_each(turns.body,'$.entries'))
            GROUP BY kind ORDER BY 3 DESC",
        )?;
        let mut found = kinds.query([])?;
        while let Some(row) = found.next()? {
            println!(
                "entries kind={} n={} bytes={} text_bytes={} text_max={} over_256={} over_512={} over_1024={}",
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?
            );
        }
        let sizes: Vec<i64> = reader
            .conn
            .prepare("SELECT length(body) FROM turns ORDER BY 1")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if !sizes.is_empty() {
            let at = |p: f64| sizes[((sizes.len() - 1) as f64 * p) as usize];
            println!(
                "rows n={} bytes_p50={} p90={} p99={} max={}",
                sizes.len(),
                at(0.5),
                at(0.9),
                at(0.99),
                at(1.0)
            );
        }
    }
    summary("create_idle_ms", idle_creates);
    summary("create_loaded_ms", loaded_creates);
    let (mut count, mut bytes) = (0, 0);
    for (name, (n, b)) in recorder.totals.lock().iter() {
        count += n;
        bytes += b;
        println!(
            "emit {name:<20} per_s={:>8.1} kb_per_s={:>8.1} avg_bytes={:>7}",
            *n as f64 / wall,
            *b as f64 / wall / 1e3,
            b / n.max(&1),
        );
    }
    println!(
        "emit total per_s={:.1} kb_per_s={:.1}",
        count as f64 / wall,
        bytes as f64 / wall / 1e3
    );
    Ok(())
}

fn json_bytes(value: &impl serde::Serialize) -> Result<usize> {
    Ok(serde_json::to_vec(value)?.len())
}

/// Bytes of the large link replies and of each top-level field of a
/// thread's `details`, read in place from a scratch copy of a real store:
/// `RIVER_PILOT_REPLY_STORE=<dir with threads.sqlite> RIVER_PILOT_REPLY_THREAD=<id or
/// prefix> cargo test -p river-pilot-core reply_sizes -- --ignored --nocapture`.
/// The store is opened directly and may be migrated; never point it at a
/// live store.
#[test]
#[ignore = "measurement; needs RIVER_PILOT_REPLY_STORE"]
fn reply_sizes() -> Result<()> {
    let root = std::path::PathBuf::from(
        std::env::var_os("RIVER_PILOT_REPLY_STORE").context("RIVER_PILOT_REPLY_STORE is unset")?,
    );
    let store = Store::open(&root)?;
    println!("reply plans bytes={}", json_bytes(&store.plans()?)?);
    let mut summaries = store.plan_summaries()?;
    println!(
        "reply plan_summaries_local bytes={}",
        json_bytes(&summaries)?
    );
    if let Some(index) = summaries.as_object_mut() {
        index.remove("threads");
        index.remove("warps");
    }
    println!(
        "reply plan_summaries_window bytes={}",
        json_bytes(&summaries)?
    );
    println!(
        "reply snapshot_store bytes={}",
        json_bytes(&store.startup_snapshot()?)?
    );
    let status = crate::status_board::read(
        &root,
        &store.host,
        &crate::status_board::Query {
            today: Some(crate::status_board::local_day()?),
            ..Default::default()
        },
    )?;
    println!("reply status_activity bytes={}", json_bytes(&status)?);
    if let Some(prefix) = std::env::var_os("RIVER_PILOT_REPLY_THREAD") {
        let prefix = prefix.to_string_lossy();
        let thread = store
            .threads()?
            .into_iter()
            .find(|thread| thread.id.starts_with(prefix.as_ref()))
            .context("no thread matches RIVER_PILOT_REPLY_THREAD")?;
        let details = store.header_details(&thread.id, true, None)?;
        println!("reply details bytes={}", json_bytes(&details)?);
        let mut fields: Vec<(String, usize)> = details
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| Ok((name.clone(), json_bytes(value)?)))
            .collect::<Result<_>>()?;
        fields.sort_by_key(|field| std::cmp::Reverse(field.1));
        for (name, bytes) in fields {
            println!("details.{name} bytes={bytes}");
        }
    }
    Ok(())
}
