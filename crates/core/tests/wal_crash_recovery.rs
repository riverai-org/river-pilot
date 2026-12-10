#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "integration crash test spawns and hard-kills its own worker process directly"
)]

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use river_pilot_core::{
    model::Workspace,
    store::{BOOT_STATE_FILE, SHUTDOWN_CHECKPOINT_TIMEOUT, Store},
};
use serde_json::json;

const WORKER_ENV: &str = "RIVER_PILOT_WAL_CRASH_WORKER";
const DIR_ENV: &str = "RIVER_PILOT_WAL_CRASH_DIR";
const ROUND_ENV: &str = "RIVER_PILOT_WAL_CRASH_ROUND";
const THREAD_ENV: &str = "RIVER_PILOT_WAL_CRASH_THREAD";

fn test_workspace(root: &Path) -> Workspace {
    Workspace {
        cwd: root.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn check_integrity(db_path: &Path) -> Result<()> {
    let conn = rusqlite::Connection::open(db_path)?;
    let integrity: Vec<String> = conn
        .prepare("PRAGMA integrity_check")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ensure!(
        integrity == vec!["ok".to_owned()],
        "PRAGMA integrity_check failed: {integrity:?}"
    );
    let fk_violations: Vec<(String, i64, String, i64)> = conn
        .prepare("PRAGMA foreign_key_check")?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    ensure!(
        fk_violations.is_empty(),
        "PRAGMA foreign_key_check reported violations: {fk_violations:?}"
    );
    Ok(())
}

fn query_string_set(conn: &rusqlite::Connection, sql: &str) -> Result<BTreeSet<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    Ok(rows)
}

/// Child worker spawned by [`wal_normal_survives_repeated_hard_kills_mid_write_burst`].
/// Does nothing when invoked normally by the test harness without [`WORKER_ENV`].
#[test]
fn wal_crash_worker() -> Result<()> {
    if std::env::var_os(WORKER_ENV).is_none() {
        return Ok(());
    }
    let dir = Path::new(&std::env::var_os(DIR_ENV).context("missing RIVER_PILOT_WAL_CRASH_DIR")?)
        .to_path_buf();
    let round: u32 = std::env::var(ROUND_ENV)
        .context("missing RIVER_PILOT_WAL_CRASH_ROUND")?
        .parse()?;
    let thread_id = std::env::var(THREAD_ENV).context("missing RIVER_PILOT_WAL_CRASH_THREAD")?;

    let mut store = Store::open(&dir)?;
    // Write a round checkpoint marker and flush it to the main database file so
    // the parent knows this exact committed-and-checkpointed watermark.
    let marker_id = format!("ckpt-{round}");
    store.event(&json!({
        "threadId": thread_id,
        "kind": "item",
        "item": {
            "id": marker_id,
            "threadId": thread_id,
            "kind": "assistant",
            "state": "complete",
            "text": format!("checkpointed-round-{round}"),
        }
    }))?;
    ensure!(
        store.checkpoint_wal_passive(Duration::from_secs(2))?,
        "round {round} marker checkpoint returned partial"
    );
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "CHECKPOINTED:{round}")?;
    writeln!(stdout, "BURST_STARTED")?;
    stdout.flush()?;
    drop(stdout);

    // Hammer nonstop multi-table atomic transactions until the parent delivers
    // SIGKILL (Unix) / TerminateProcess (Windows). Each `store.event` with an
    // item atomically writes `items`, `events`, and `log` in one transaction.
    // Flush an `ACK:` line after every committed transaction so the parent can
    // assert 100% survival of acknowledged uncheckpointed commits across hard
    // kills.
    let mut stdout = std::io::stdout().lock();
    for seq in 0u64..100_000 {
        let item_id = format!("burst-{round}-{seq}");
        let payload = format!("round={round} seq={seq} {}", "x".repeat(512));
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": item_id,
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": payload,
            }
        }))?;
        writeln!(stdout, "ACK:{round}:{seq}")?;
        stdout.flush()?;
    }
    Ok(())
}

/// Real multi-process crash test: repeatedly hard-kills (`SIGKILL` on Unix,
/// `TerminateProcess` on Windows) a child process in the middle of a continuous
/// `WAL + synchronous=NORMAL` write burst and verifies that every reopen passes
/// `PRAGMA integrity_check` + `PRAGMA foreign_key_check`, preserves 100% of
/// committed-and-checkpointed rows, contains zero partial transactions across
/// `items` and `events`, and keeps `log_self.generation` stable on the same boot.
#[test]
fn wal_normal_survives_repeated_hard_kills_mid_write_burst() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db_path = root.path().join("threads.sqlite");
    let thread_id = uuid::Uuid::new_v4().to_string();
    let initial_generation = {
        let mut store = Store::open(root.path())?;
        store.create(&thread_id, "Crash test", test_workspace(root.path()))?;
        store.checkpoint_for_shutdown();
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.query_row("SELECT generation FROM log_self", [], |row| {
            row.get::<_, String>(0)
        })?
    };

    let exe = std::env::current_exe()?;
    const ROUNDS: u32 = 20;
    let mut total_burst_rows_observed = 0usize;

    for round in 0..ROUNDS {
        let mut child = Command::new(&exe)
            .args(["--exact", "wal_crash_worker", "--nocapture"])
            .env(WORKER_ENV, "1")
            .env(DIR_ENV, root.path())
            .env(ROUND_ENV, round.to_string())
            .env(THREAD_ENV, &thread_id)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("spawning crash worker for round {round}"))?;

        let stdout = child.stdout.take().context("child stdout")?;
        let mut reader = BufReader::new(stdout);
        let mut saw_checkpoint = false;
        let mut saw_burst = false;
        let mut line = String::new();
        while !saw_burst {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                let output = child.wait_with_output()?;
                bail!(
                    "worker exited early on round {round}: status={} stderr={}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            let trimmed = line.trim();
            if trimmed == format!("CHECKPOINTED:{round}") {
                saw_checkpoint = true;
            } else if trimmed == "BURST_STARTED" {
                saw_burst = true;
            }
        }
        ensure!(saw_checkpoint, "round {round} never reported checkpoint");

        // Read `ACK:{round}:{seq}` lines concurrently during the jitter window
        // so we capture the highest uncheckpointed burst transaction acknowledged
        // by the worker before `SIGKILL`/`TerminateProcess`.
        let ack_prefix = format!("ACK:{round}:");
        let last_acked = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(-1));
        let ack_target = last_acked.clone();
        let ack_reader = std::thread::spawn(move || {
            let mut ack_line = String::new();
            while let Ok(n) = reader.read_line(&mut ack_line) {
                if n == 0 {
                    break;
                }
                if let Some(rest) = ack_line.trim().strip_prefix(&ack_prefix)
                    && let Ok(seq) = rest.parse::<i64>()
                {
                    ack_target.store(seq, std::sync::atomic::Ordering::SeqCst);
                }
                ack_line.clear();
            }
        });

        // Vary kill jitter across rounds (5..=40 ms) to strike mid-commit,
        // mid-WAL append, and mid-background-checkpoint windows.
        let jitter_ms = 5 + u64::from((round * 7) % 36);
        std::thread::sleep(Duration::from_millis(jitter_ms));

        // Hard kill: SIGKILL on Linux/macOS, TerminateProcess on Windows.
        let _ = child.kill();
        let _ = child.wait();
        let _ = ack_reader.join();
        let acked_seq = last_acked.load(std::sync::atomic::Ordering::SeqCst);

        // Reopen with production Store::open (WAL + synchronous=NORMAL) and
        // verify integrity, durability of checkpointed markers, and atomicity.
        {
            let store = Store::open(root.path())
                .with_context(|| format!("reopening store after hard kill on round {round}"))?;
            let thread = store.thread(&thread_id)?;
            ensure!(thread.id == thread_id);
        }
        check_integrity(&db_path)?;

        let conn = rusqlite::Connection::open(&db_path)?;
        let generation: String =
            conn.query_row("SELECT generation FROM log_self", [], |row| row.get(0))?;
        ensure!(
            generation == initial_generation,
            "same-boot SIGKILL/TerminateProcess on round {round} must not rotate log_self.generation"
        );

        // Every checkpointed marker from rounds 0..=round must survive intact.
        for prior in 0..=round {
            let marker = format!("ckpt-{prior}");
            let exists: i64 = conn.query_row(
                "SELECT count(*) FROM items WHERE thread_id=?1 AND id=?2",
                rusqlite::params![&thread_id, &marker],
                |row| row.get(0),
            )?;
            ensure!(
                exists == 1,
                "committed-and-checkpointed marker {marker} missing after kill on round {round}"
            );
        }

        // Atomicity check: every burst item committed in `items` must have a
        // matching `events` row and vice versa — zero partial transactions.
        let item_ids = query_string_set(&conn, "SELECT id FROM items WHERE id LIKE 'burst-%'")?;
        let event_item_ids = query_string_set(
            &conn,
            "SELECT json_extract(body, '$.item.id') FROM events WHERE json_extract(body, '$.item.id') LIKE 'burst-%'",
        )?;
        ensure!(
            item_ids == event_item_ids,
            "partial transaction detected after kill on round {round}: items={} events={}",
            item_ids.len(),
            event_item_ids.len()
        );
        // App-crash zero-loss check: every uncheckpointed burst transaction
        // acknowledged by the child before hard kill MUST survive in SQLite.
        if acked_seq >= 0 {
            for seq in 0..=acked_seq {
                let expected = format!("burst-{round}-{seq}");
                ensure!(
                    item_ids.contains(&expected),
                    "acknowledged uncheckpointed burst commit {expected} (last_acked={acked_seq}) lost after hard kill on round {round}"
                );
            }
        }
        total_burst_rows_observed = item_ids.len();
    }

    ensure!(
        total_burst_rows_observed > 0,
        "expected burst commits to land across {ROUNDS} rounds before hard kill"
    );
    Ok(())
}

/// Simulates a torn trailing WAL frame (e.g. abrupt power loss mid-WAL write)
/// and verifies SQLite WAL checksum recovery discards only the torn tail while
/// preserving every prior committed transaction with clean `integrity_check`.
#[test]
fn torn_wal_tail_frame_recovers_cleanly_without_corruption() -> Result<()> {
    let source = tempfile::tempdir()?;
    let recovered_dir = tempfile::tempdir()?;
    let thread_id = uuid::Uuid::new_v4().to_string();

    // Hold a read snapshot so our 5 valid commits remain in the WAL file while
    // we snapshot the database + WAL (without `-shm`, forcing full WAL recovery).
    let mut store = Store::open(source.path())?;
    store.create(&thread_id, "Torn WAL test", test_workspace(source.path()))?;
    store.checkpoint_wal_passive(Duration::from_secs(2))?;

    let reader = rusqlite::Connection::open_with_flags(
        source.path().join("threads.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    reader.execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;

    for i in 0..5 {
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": format!("valid-{i}"),
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": format!("committed-before-power-loss-{i}"),
            }
        }))?;
    }

    std::fs::copy(
        source.path().join("threads.sqlite"),
        recovered_dir.path().join("threads.sqlite"),
    )?;
    std::fs::copy(
        source.path().join("remote-control-host-id"),
        recovered_dir.path().join("remote-control-host-id"),
    )?;
    let wal_src = source.path().join("threads.sqlite-wal");
    ensure!(wal_src.exists(), "expected uncheckpointed WAL file");
    let mut wal_bytes = std::fs::read(&wal_src)?;
    ensure!(wal_bytes.len() > 32, "expected committed WAL frames");
    // Append a torn half-frame with bogus header/payload bytes.
    wal_bytes.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00, 0x00, 0x99]);
    wal_bytes.extend(std::iter::repeat_n(0x5Au8, 517));
    std::fs::write(recovered_dir.path().join("threads.sqlite-wal"), &wal_bytes)?;

    reader.execute_batch("COMMIT;")?;
    drop(reader);
    drop(store);

    {
        let recovered = Store::open(recovered_dir.path())?;
        let thread = recovered.thread(&thread_id)?;
        ensure!(thread.id == thread_id);
    }
    let recovered_db = recovered_dir.path().join("threads.sqlite");
    check_integrity(&recovered_db)?;
    let conn = rusqlite::Connection::open(&recovered_db)?;
    for i in 0..5 {
        let id = format!("valid-{i}");
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM items WHERE thread_id=?1 AND id=?2",
            rusqlite::params![&thread_id, &id],
            |row| row.get(0),
        )?;
        ensure!(
            count == 1,
            "valid pre-torn commit {id} must survive recovery"
        );
    }
    Ok(())
}

/// Verifies mixed-version and rollback compatibility with zero on-disk SQLite
/// schema changes:
/// - Opening an older DB (no `store-boot-state` sidecar, written under
///   `synchronous=FULL`) preserves all data and does not rotate generation.
/// - Rolling back to an older `synchronous=FULL` build that ignores
///   `store-boot-state` opens cleanly with `integrity_check == ok` and all rows
///   readable.
#[test]
fn mixed_version_and_rollback_compatibility() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db_path = root.path().join("threads.sqlite");
    let boot_file = root.path().join(BOOT_STATE_FILE);
    let thread_id = uuid::Uuid::new_v4().to_string();

    // Seed a database, capture its SQLite schema, then remove `store-boot-state`
    // and write a row using a plain `synchronous=FULL` connection (simulating
    // a database last opened by an older build).
    let (gen_before, schema_before) = {
        let mut store = Store::open(root.path())?;
        store.create(&thread_id, "Mixed version", test_workspace(root.path()))?;
        store.checkpoint_for_shutdown();
        drop(store);

        let _ = std::fs::remove_file(&boot_file);
        let legacy = rusqlite::Connection::open(&db_path)?;
        legacy.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        let generation: String =
            legacy.query_row("SELECT generation FROM log_self", [], |row| row.get(0))?;
        let tables = query_string_set(
            &legacy,
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?;
        (generation, tables)
    };

    // New build opens the legacy DB (no sidecar): preserves generation & data.
    {
        let mut store = Store::open(root.path())?;
        ensure!(
            boot_file.exists(),
            "new build should write store-boot-state sidecar"
        );
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": "new-build-item",
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": "written under synchronous=NORMAL",
            }
        }))?;
        store.checkpoint_for_shutdown();
    }

    // Rollback to an older `synchronous=FULL` reader/writer ignoring sidecar:
    check_integrity(&db_path)?;
    let rolled_back = rusqlite::Connection::open(&db_path)?;
    rolled_back.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
    let gen_after: String =
        rolled_back.query_row("SELECT generation FROM log_self", [], |row| row.get(0))?;
    ensure!(
        gen_after == gen_before,
        "upgrading from a legacy store without store-boot-state must not rotate generation"
    );
    let schema_after = query_string_set(
        &rolled_back,
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
    )?;
    ensure!(
        schema_after == schema_before,
        "synchronous=NORMAL change must not alter SQLite on-disk schema"
    );
    let item_text: String = rolled_back.query_row(
        "SELECT json_extract(body, '$.text') FROM items WHERE thread_id=?1 AND id='new-build-item'",
        [&thread_id],
        |row| row.get(0),
    )?;
    ensure!(item_text == "written under synchronous=NORMAL");
    Ok(())
}

/// Verifies that both the upgrade-drain passive checkpoint and clean-shutdown
/// checkpoint flush WAL frames promptly (without delaying quit noticeably) and
/// record the `clean` boot state.
#[test]
fn clean_shutdown_and_drain_checkpoint_wal_promptly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    store.create(&thread_id, "Shutdown speed", test_workspace(root.path()))?;
    for i in 0..40 {
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": format!("msg-{i}"),
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": "x".repeat(2048),
            }
        }))?;
    }

    let drain_started = Instant::now();
    let drained = store.checkpoint_wal_passive(SHUTDOWN_CHECKPOINT_TIMEOUT)?;
    let drain_elapsed = drain_started.elapsed();
    ensure!(
        drained,
        "upgrade drain passive checkpoint should complete cleanly"
    );
    ensure!(
        drain_elapsed < Duration::from_secs(2),
        "upgrade drain checkpoint took unexpectedly long: {drain_elapsed:?}"
    );

    // Write one final stop-record-like event and run clean-shutdown checkpoint.
    store.event(&json!({
        "threadId": thread_id,
        "kind": "item",
        "item": {
            "id": "final-stop-item",
            "threadId": thread_id,
            "kind": "assistant",
            "state": "complete",
            "text": "final",
        }
    }))?;
    let shutdown_started = Instant::now();
    store.checkpoint_for_shutdown();
    let shutdown_elapsed = shutdown_started.elapsed();
    ensure!(
        shutdown_elapsed < Duration::from_secs(2),
        "clean-shutdown checkpoint should not noticeably delay quit: {shutdown_elapsed:?}"
    );
    let boot_text = std::fs::read_to_string(root.path().join(BOOT_STATE_FILE))?;
    ensure!(
        boot_text.lines().nth(2) == Some("clean"),
        "expected clean boot marker after fenced checkpoint_for_shutdown, got: {boot_text:?}"
    );
    // Primary connection is fenced read-only by PRAGMA query_only = ON.
    ensure!(
        store
            .event(&json!({
                "threadId": thread_id,
                "kind": "item",
                "item": {
                    "id": "rejected-after-shutdown",
                    "threadId": thread_id,
                    "kind": "assistant",
                    "state": "complete",
                    "text": "must fail",
                }
            }))
            .is_err(),
        "store must reject writes after checkpoint_for_shutdown fences it read-only"
    );
    drop(store);
    check_integrity(&root.path().join("threads.sqlite"))?;
    Ok(())
}

/// Simulates abrupt power loss discarding committed-but-unsynced WAL frames
/// written after a synced WAL prefix (for example, a pinned-reader background
/// WAL sync): truncates the WAL file back to the synced prefix length, reopens,
/// and verifies clean `integrity_check`, 100% survival of synced rows, and
/// clean atomic rollback of the discarded unsynced tail.
#[test]
fn power_loss_discarding_unsynced_wal_tail_preserves_synced_prefix_without_corruption() -> Result<()>
{
    let source = tempfile::tempdir()?;
    let recovered_dir = tempfile::tempdir()?;
    let thread_id = uuid::Uuid::new_v4().to_string();

    let mut store = Store::open(source.path())?;
    store.create(
        &thread_id,
        "Unsynced tail loss",
        test_workspace(source.path()),
    )?;
    // Truncate the WAL to 0 bytes before opening the pinning reader so the
    // physical WAL file size tracks newly appended frames directly.
    let helper = rusqlite::Connection::open(source.path().join("threads.sqlite"))?;
    helper.busy_timeout(Duration::from_secs(5))?;
    helper.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(helper);

    // Pin WAL with a reader so both the synced prefix and the subsequent
    // unsynced tail stay in `threads.sqlite-wal` (not checkpointed to main DB).
    let reader = rusqlite::Connection::open_with_flags(
        source.path().join("threads.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    reader.execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;

    for i in 0..3 {
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": format!("synced-{i}"),
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": format!("synced-prefix-{i}"),
            }
        }))?;
    }
    // Flush the synced WAL prefix before recording its length (modeling the
    // pinned-reader background WAL sync that survives abrupt power loss).
    let wal_src = source.path().join("threads.sqlite-wal");
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&wal_src)?
        .sync_data()?;
    let synced_wal_len = std::fs::metadata(&wal_src)?.len();
    ensure!(synced_wal_len > 32, "expected non-empty synced WAL prefix");

    // Write 5 additional transactions after the sync point (modeling <= 10 s of
    // unsynced commits lost on abrupt power loss).
    for i in 0..5 {
        store.event(&json!({
            "threadId": thread_id,
            "kind": "item",
            "item": {
                "id": format!("unsynced-{i}"),
                "threadId": thread_id,
                "kind": "assistant",
                "state": "complete",
                "text": format!("lost-on-power-loss-{i}"),
            }
        }))?;
    }
    let full_wal_len = std::fs::metadata(&wal_src)?.len();
    ensure!(
        full_wal_len > synced_wal_len,
        "expected unsynced tail to grow WAL beyond synced prefix"
    );

    // Snapshot DB + truncated WAL (discarding unsynced tail) into recovered_dir.
    std::fs::copy(
        source.path().join("threads.sqlite"),
        recovered_dir.path().join("threads.sqlite"),
    )?;
    std::fs::copy(
        source.path().join("remote-control-host-id"),
        recovered_dir.path().join("remote-control-host-id"),
    )?;
    let full_bytes = std::fs::read(&wal_src)?;
    std::fs::write(
        recovered_dir.path().join("threads.sqlite-wal"),
        &full_bytes[..usize::try_from(synced_wal_len)?],
    )?;

    reader.execute_batch("COMMIT;")?;
    drop(reader);
    drop(store);

    {
        let recovered = Store::open(recovered_dir.path())?;
        ensure!(recovered.thread(&thread_id)?.id == thread_id);
    }
    let recovered_db = recovered_dir.path().join("threads.sqlite");
    check_integrity(&recovered_db)?;
    let conn = rusqlite::Connection::open(&recovered_db)?;
    for i in 0..3 {
        let id = format!("synced-{i}");
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM items WHERE thread_id=?1 AND id=?2",
            rusqlite::params![&thread_id, &id],
            |row| row.get(0),
        )?;
        ensure!(
            count == 1,
            "synced prefix item {id} must survive power loss"
        );
    }
    let lost_items: i64 = conn.query_row(
        "SELECT count(*) FROM items WHERE id LIKE 'unsynced-%'",
        [],
        |row| row.get(0),
    )?;
    let lost_events: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE json_extract(body, '$.item.id') LIKE 'unsynced-%'",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        lost_items == 0 && lost_events == 0,
        "discarded unsynced tail must roll back atomically (items={lost_items}, events={lost_events})"
    );
    Ok(())
}
