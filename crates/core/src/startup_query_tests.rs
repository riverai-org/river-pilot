use anyhow::Result;
use rusqlite::{StatementStatus, params};
use serde_json::json;

use crate::{model::Workspace, store::Store};

#[test]
fn selected_edit_activity_preserves_totals_without_visiting_other_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for id in [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
    ] {
        create(&mut store, id, root.path())?;
    }
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000)
        INSERT INTO events(thread_id,body)
        SELECT '00000000-0000-4000-8000-000000000002',json_object('kind','edit','path','other.rs','added',1,'removed',2) FROM n",
        [],
    )?;
    for (path, added, removed) in [
        (Some("selected.rs"), 3, 1),
        (Some("selected.rs"), 2, 4),
        (None, 1, 0),
    ] {
        store.conn.execute(
            "INSERT INTO events(thread_id,body) VALUES('00000000-0000-4000-8000-000000000001',?1)",
            [json!({"kind":"edit","path":path,"added":added,"removed":removed}).to_string()],
        )?;
    }
    let all = store.edit_activity(None)?;
    let selected = store.edit_activity(Some("00000000-0000-4000-8000-000000000001"))?;
    assert_eq!(selected.len(), 1);
    assert_eq!(
        serde_json::to_value(&selected["00000000-0000-4000-8000-000000000001"])?,
        serde_json::to_value(&all["00000000-0000-4000-8000-000000000001"])?
    );
    assert_eq!(selected["00000000-0000-4000-8000-000000000001"].edits, 3);
    assert_eq!(selected["00000000-0000-4000-8000-000000000001"].added, 6);
    assert_eq!(selected["00000000-0000-4000-8000-000000000001"].removed, 5);
    assert_eq!(
        selected["00000000-0000-4000-8000-000000000001"].files,
        ["selected.rs"]
    );
    assert!(
        store
            .edit_activity(Some("00000000-0000-4000-8000-000000000003"))?
            .is_empty()
    );
    let mut query = store.conn.prepare(
        "SELECT body FROM events WHERE json_extract(body,'$.kind')='edit' AND thread_id=?1",
    )?;
    let result = query
        .query_map(["00000000-0000-4000-8000-000000000001"], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(result.len(), 3);
    assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
    assert!(query.get_status(StatementStatus::VmStep) < 100);
    Ok(())
}

#[test]
fn question_history_and_pending_reads_skip_completed_transcript_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    create(
        &mut store,
        "00000000-0000-4000-8000-000000000001",
        root.path(),
    )?;
    create(
        &mut store,
        "00000000-0000-4000-8000-000000000002",
        root.path(),
    )?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000)
        INSERT INTO items SELECT '00000000-0000-4000-8000-000000000001',cast(x AS TEXT),json_object('id',cast(x AS TEXT),
            'threadId','00000000-0000-4000-8000-000000000001','kind','assistant','state','complete','text',?1),x FROM n",
        ["x".repeat(1024)],
    )?;
    for (id, thread, state, seq) in [
        (
            "answered",
            "00000000-0000-4000-8000-000000000001",
            "resolved",
            10001,
        ),
        (
            "pending",
            "00000000-0000-4000-8000-000000000001",
            "pending",
            10002,
        ),
        (
            "other-question",
            "00000000-0000-4000-8000-000000000002",
            "pending",
            10003,
        ),
    ] {
        store.conn.execute(
            "INSERT INTO items VALUES(?1,?2,?3,?4)",
            params![
                thread,
                id,
                json!({"id":id,"threadId":thread,"kind":"question","state":state,"text":"Choose"})
                    .to_string(),
                seq
            ],
        )?;
    }
    let before = store.details("00000000-0000-4000-8000-000000000001")?["questions"].clone();
    assert_eq!(before.as_array().unwrap().len(), 2);
    assert_eq!(
        store
            .pending_question("00000000-0000-4000-8000-000000000001")?
            .unwrap()
            .id,
        "pending"
    );
    store.conn.execute_batch("DROP INDEX items_questions;")?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(
        store.details("00000000-0000-4000-8000-000000000001")?["questions"],
        before
    );
    let mut query = store.conn.prepare(
        "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' ORDER BY seq",
    )?;
    let rows = query
        .query_map(["00000000-0000-4000-8000-000000000001"], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
    assert_eq!(query.get_status(StatementStatus::Sort), 0);
    assert!(query.get_status(StatementStatus::VmStep) < 100);
    let pending = store.startup_snapshot()?["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|item| item["state"] == "pending"));
    assert_eq!(
        store
            .pending_question("00000000-0000-4000-8000-000000000001")?
            .unwrap()
            .id,
        "pending"
    );
    Ok(())
}

fn create(store: &mut Store, id: &str, root: &std::path::Path) -> Result<()> {
    store.create(
        id,
        "Test",
        Workspace {
            cwd: root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(())
}

/// A store the size of a year of use: 600 threads, most retired with
/// history, 200k items, and 200k events. The launch path must stay
/// sublinear in threads and never scan the event log.
fn populated(root: &std::path::Path) -> Result<()> {
    let mut store = Store::open(root)?;
    create(&mut store, "00000000-0000-4000-8000-000000000000", root)?;
    store.conn.execute_batch(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<600)
        INSERT INTO threads(id,body)
        SELECT printf('00000000-0000-4000-8000-%012d',x),
            json_set(body,'$.id',printf('00000000-0000-4000-8000-%012d',x),'$.position',x,
                '$.placement',CASE WHEN x%10=0 THEN 'active' ELSE 'retired' END)
        FROM threads, n WHERE id='00000000-0000-4000-8000-000000000000';
        WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<200000)
        INSERT INTO items(thread_id,id,body,seq)
        SELECT printf('00000000-0000-4000-8000-%012d',x%601),printf('item-%d',x),
            json_object('kind','reasoning','state','complete','text','step','at','2026-01-01T00:00:00.000Z'),x
        FROM n;
        WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<200000)
        INSERT INTO events(thread_id,body)
        SELECT printf('00000000-0000-4000-8000-%012d',x%601),
            CASE WHEN x%50=0 THEN json_object('kind','edit','path','src/main.rs','added',1,'removed',1)
            ELSE json_object('kind','modelItem','item',json_object('type','message','text','step')) END
        FROM n;",
    )?;
    Ok(())
}

#[test]
fn launch_path_stays_fast_on_a_large_store() -> Result<()> {
    const SAMPLES: usize = 5;
    const PAGE_BUDGET: i32 = 10_000;
    let root = tempfile::tempdir()?;
    populated(root.path())?;
    let mut samples = Vec::new();
    for _ in 0..SAMPLES {
        let started = std::time::Instant::now();
        let store = Store::open(root.path())?;
        let snapshot = store.startup_snapshot()?;
        samples.push(started.elapsed());
        let pages = pages_read(&store.conn);
        assert!(
            pages < PAGE_BUDGET,
            "Store::open + startup_snapshot read {pages} pages; budget {PAGE_BUDGET}, and one scan of the event log reads about 6,700"
        );
        assert_eq!(snapshot["threads"].as_array().unwrap().len(), 601);
        assert!(
            store.restart.as_ref().unwrap().down_secs.is_some(),
            "restart downtime comes from the latest activity"
        );
        let mut query = store.conn.prepare(crate::store::LAST_ACTIVITY)?;
        let latest: Option<String> = query.query_row([], |row| row.get(0))?;
        assert!(latest.is_some());
        assert!(
            query.get_status(StatementStatus::VmStep) < 10_000,
            "last activity visits the threads table, not the event log"
        );
    }
    println!("launch path on a year-sized store: {samples:?}");
    Ok(())
}

struct PrintEvents;

impl tracing::Subscriber for PrintEvents {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Line(String);
        impl tracing::field::Visit for Line {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!(" {}={value:?}", field.name()));
            }
        }
        let mut line = Line(String::new());
        event.record(&mut line);
        eprintln!("{}{}", event.metadata().target(), line.0);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Profiles the launch path against a copy of a real data directory:
/// `RIVER_PILOT_PROFILE_ROOT=/tmp/copy cargo test -p river-pilot-core --release -- --ignored --nocapture profile_startup`.
#[test]
#[ignore]
fn profile_startup_on_copied_root() -> Result<()> {
    let root = std::path::PathBuf::from(
        std::env::var("RIVER_PILOT_PROFILE_ROOT")
            .expect("RIVER_PILOT_PROFILE_ROOT names a copied data dir"),
    );
    tracing::subscriber::set_global_default(PrintEvents).expect("fresh subscriber");
    let store = Store::open(&root)?;
    let snapshot = store.startup_snapshot()?;
    eprintln!(
        "threads={} items={}",
        snapshot["threads"].as_array().map_or(0, Vec::len),
        snapshot["items"].as_array().map_or(0, Vec::len)
    );
    Ok(())
}

#[test]
fn startup_pass_stays_within_budget_on_a_large_store() -> Result<()> {
    const THREADS: usize = 800;
    const EDITS: usize = 300_000;
    const PAGE_BUDGET: i32 = 15_000;
    const SAMPLES: usize = 5;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids: Vec<String> = (0..THREADS)
        .map(|n| format!("00000000-0000-4000-8000-{n:012}"))
        .collect();
    for id in &ids {
        create(&mut store, id, root.path())?;
    }
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<?1)
        INSERT INTO events(thread_id,body)
        SELECT printf('00000000-0000-4000-8000-%012d',x%?2),
            json_object('kind','edit','path',printf('src/file%d.rs',x%97),'added',x%13,'removed',x%7) FROM n",
        params![EDITS as i64 - 1, THREADS as i64],
    )?;
    drop(store);
    let mut samples = Vec::new();
    for _ in 0..SAMPLES {
        let started = std::time::Instant::now();
        let store = Store::open(root.path())?;
        let snapshot = store.startup_snapshot()?;
        samples.push(started.elapsed());
        let pages = pages_read(&store.conn);
        assert!(
            pages < PAGE_BUDGET,
            "Store::open + startup_snapshot read {pages} pages; budget {PAGE_BUDGET}, and one scan of the event log reads about 10,000"
        );
        assert_eq!(snapshot["threads"].as_array().map(Vec::len), Some(THREADS));
    }
    println!("startup pass with {THREADS} threads and {EDITS} edit events: {samples:?}");
    Ok(())
}

fn pages_read(conn: &rusqlite::Connection) -> i32 {
    let mut total = 0;
    for status in [
        rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT,
        rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
    ] {
        let (mut current, mut highest) = (0, 0);
        // SAFETY: `conn` owns a live database handle for this call, and
        // sqlite3_db_status only reads that connection's counters.
        let code = unsafe {
            rusqlite::ffi::sqlite3_db_status(conn.handle(), status, &mut current, &mut highest, 0)
        };
        assert_eq!(code, rusqlite::ffi::SQLITE_OK);
        total += current;
    }
    total
}

/// Resuming the threads a restart interrupted runs before the daemon's
/// control socket serves, and each status event it records holds the
/// store's lock. None of it may read a thread's transcript on the store's
/// writer: on a large store with many interrupted threads holding
/// thousands of items each, a status event that read every item of its
/// thread (`Store::unsettled`) held the lock for up to 4.9 s, and the daemon
/// served after 17-24 s instead of about 4 s. What the writer reads for a
/// resume stays the same whether each transcript holds ten items or 20,000.
#[tokio::test]
async fn resuming_interrupted_threads_reads_no_transcript_on_the_writer() -> Result<()> {
    const THREADS: usize = 3;
    let (short, _) = resume_pages(THREADS, 10).await?;
    let (long, transcript) = resume_pages(THREADS, 20_000).await?;
    println!(
        "resuming {THREADS} interrupted threads read {short} pages on the writer with 10 items each, {long} with 20,000 (one transcript is {transcript} pages)"
    );
    assert!(
        long - short < transcript / 4,
        "resuming {THREADS} interrupted threads read {long} pages on the store's writer with 20,000 items each and {short} with 10; one transcript is {transcript} pages"
    );
    Ok(())
}

/// The pages the store's writer reads from `resume_interrupted` until each
/// of `threads` interrupted threads, with `items` transcript items each, has
/// called the model again; and the pages one such transcript fills.
async fn resume_pages(threads: usize, items: i64) -> Result<(i64, i64)> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let mut store = Store::open(root.path())?;
    for n in 0..threads {
        let id = crate::stop_all_tests::create(&mut store, &format!("Interrupted {n}"))?;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
            INSERT INTO items(thread_id,id,body,seq)
            SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','state','complete','text',?3),x FROM n",
            params![id, items, "x".repeat(1024)],
        )?;
        crate::stop_all_tests::running(&mut store, &id)?;
    }
    let transcript: i64 = store.conn.query_row(
        "SELECT sum(length(body)) / 4096 / ?1 FROM items",
        [threads as i64],
        |row| row.get(0),
    )?;
    drop(store);
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let before = pages_read(&core.state.store.lock().conn);
    crate::sleep::resume_interrupted(&core)?;
    crate::stop_all_tests::until("every interrupted thread to call the model", || {
        Ok(requests.load(std::sync::atomic::Ordering::SeqCst) == threads)
    })
    .await?;
    let pages = i64::from(pages_read(&core.state.store.lock().conn) - before);
    core.state.agent.shutdown();
    Ok((pages, transcript))
}
