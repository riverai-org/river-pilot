use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{Limits, SyncClient};

const SHIP: &str = "11111111-1111-4111-8111-111111111111";
const REVIEW: &str = "22222222-2222-4222-8222-222222222222";
const GENERATION: &str = "5a3d4c8e-b1f2-4d9e-8c7b-6a5f7b2c9e40";

/// A reply `river-pilot-sync`'s fixtures record from a real host.
fn fixture(name: &str) -> Result<String> {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").context("CARGO_MANIFEST_DIR")?);
    let path = dir
        .parent()
        .context("the crate has a parent directory")?
        .join("sync/fixtures")
        .join(format!("{name}.json"));
    Ok(fs_err::read_to_string(path)?)
}

fn client(dir: &tempfile::TempDir) -> Result<std::sync::Arc<SyncClient>> {
    Ok(SyncClient::new(
        dir.path()
            .join("cache.sqlite")
            .to_string_lossy()
            .into_owned(),
        "vm-ada".into(),
        Limits {
            budget_bytes: 1 << 20,
            window_turns: 3,
            wanted_threads: 30,
            first_page_bytes: 6912,
            page_bytes: 16 * 1024,
        },
    )?)
}

/// The next call's name and arguments, or `None` when there is none.
fn next(client: &SyncClient) -> Result<Option<(String, Value)>> {
    let Some(request) = client.next_call()? else {
        return Ok(None);
    };
    Ok(Some((request.call, serde_json::from_str(&request.args)?)))
}

/// Answers the next call, which must be `call` with `args`, with `reply`.
fn answer(client: &SyncClient, call: &str, args: Value, reply: String) -> Result<()> {
    let asked = next(client)?;
    ensure!(
        asked == Some((call.to_owned(), args.clone())),
        "expected `{call}` {args}, the client asked {asked:?}"
    );
    Ok(client.reply(reply)?)
}

fn held(client: &SyncClient, table: &str) -> Result<Vec<(String, i64)>> {
    Ok(client
        .rows(table.into())?
        .into_iter()
        .map(|row| (row.key, row.seq))
        .collect())
}

fn turn(thread: &str, seq: i64) -> String {
    json!([thread, seq]).to_string()
}

#[test]
fn a_caller_pumps_a_cold_start_an_opened_thread_and_a_rebase() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let client = client(&dir)?;
    let sync = |after: i64, want: Value| json!({"generation": GENERATION, "after": after, "want": want, "limitBytes": 16384});
    let first_page = json!({"after": null, "limitBytes": 6912});

    answer(
        &client,
        "directory",
        first_page.clone(),
        fixture("directory-next")?,
    )?;
    answer(
        &client,
        "directory",
        json!({"after": [1, REVIEW], "limitBytes": 16384}),
        fixture("directory-last")?,
    )?;
    // The fixtures' turns pages were read at seq 480, so the log stands still until they are held.
    answer(
        &client,
        "sync",
        sync(480, json!([])),
        json!({"generation": GENERATION, "through": 480, "more": false, "entries": []}).to_string(),
    )?;
    assert_eq!(
        next(&client)?,
        None,
        "a cache that holds what it wants asks nothing"
    );
    assert_eq!(held(&client, "directory")?.len(), 3);

    client.open_thread(SHIP.into(), 1)?;
    answer(
        &client,
        "turns",
        json!({"threadIds": [SHIP], "limitRows": 1, "limitBytes": 16384}),
        fixture("turns-newest")?,
    )?;
    answer(
        &client,
        "turns",
        json!({"threadId": SHIP, "before": 209, "limitRows": 2, "limitBytes": 16384}),
        fixture("turns-before")?,
    )?;
    assert_eq!(
        held(&client, "turns")?,
        [
            (turn(SHIP, 137), 480),
            (turn(SHIP, 145), 480),
            (turn(SHIP, 209), 480)
        ]
    );
    for row in client.rows("turns".into())? {
        let body: Value = serde_json::from_str(&row.body)?;
        ensure!(body.is_object(), "the turn row {} is {body}", row.key);
    }
    assert_eq!(next(&client)?, None);
    let seqs: Vec<Value> = client
        .turns(SHIP.into())?
        .iter()
        .map(|row| Ok(serde_json::from_str::<Value>(row)?["seq"].clone()))
        .collect::<Result<_>>()?;
    assert_eq!(seqs, [137, 145, 209], "a thread's turns, oldest first");
    assert_eq!(client.turns(REVIEW.into())?, Vec::<String>::new());

    client.announced(GENERATION.into(), 480)?;
    assert_eq!(
        next(&client)?,
        None,
        "a head the cache has reached asks nothing"
    );
    client.announced(GENERATION.into(), 481)?;
    answer(
        &client,
        "sync",
        sync(480, json!([SHIP])),
        fixture("sync-more")?,
    )?;
    assert_eq!(
        held(&client, "directory")?,
        [(SHIP.to_owned(), 480), (REVIEW.to_owned(), 633)],
        "the batch deletes one thread and renames another"
    );
    assert_eq!(
        held(&client, "turns")?,
        [
            (turn(SHIP, 145), 480),
            (turn(SHIP, 209), 480),
            (turn(SHIP, 224), 634)
        ],
        "a fourth turn takes the place of the oldest: the file never holds more than the window"
    );
    answer(
        &client,
        "sync",
        sync(634, json!([SHIP])),
        fixture("sync-last")?,
    )?;
    assert_eq!(
        held(&client, "directory")?,
        [(SHIP.to_owned(), 636), (REVIEW.to_owned(), 633)]
    );
    assert_eq!(next(&client)?, None);

    client.open_thread(REVIEW.into(), 2)?;
    assert_eq!(
        next(&client)?,
        Some((
            "turns".to_owned(),
            json!({"threadIds": [REVIEW], "limitRows": 1, "limitBytes": 16384})
        ))
    );
    client.refused()?;
    assert_eq!(
        next(&client)?,
        None,
        "a refused thread waits for the next notice"
    );

    client.announced("a store restored from a backup".into(), 0)?;
    answer(
        &client,
        "sync",
        sync(636, json!([REVIEW, SHIP])),
        fixture("sync-rebase")?,
    )?;
    assert_eq!(held(&client, "directory")?, []);
    assert_eq!(held(&client, "turns")?, []);
    assert_eq!(
        next(&client)?,
        Some(("directory".to_owned(), first_page.clone()))
    );
    Ok(())
}

#[test]
fn a_bad_result_is_an_error_and_the_call_is_asked_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let client = client(&dir)?;
    let first_page = Some((
        "directory".to_owned(),
        json!({"after": null, "limitBytes": 6912}),
    ));

    let unasked = client.reply("{}".into()).unwrap_err().to_string();
    assert_eq!(unasked, "a result arrived with no call in flight");
    let unasked = client.refused().unwrap_err().to_string();
    assert_eq!(unasked, "a refusal arrived with no call in flight");

    assert_eq!(next(&client)?, first_page);
    let undecoded = client.reply("{}".into()).unwrap_err().to_string();
    ensure!(
        undecoded.starts_with(
            "applying the result of `directory`: decoding the result of `directory`: "
        ),
        "{undecoded}"
    );
    assert_eq!(held(&client, "directory")?, []);
    let twice = client
        .reply(fixture("directory-next")?)
        .unwrap_err()
        .to_string();
    assert_eq!(
        twice, "a result arrived with no call in flight",
        "a call takes one result"
    );
    assert_eq!(next(&client)?, first_page);
    Ok(())
}

#[test]
fn a_reopened_cache_file_holds_its_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let client = client(&dir)?;
        assert_eq!(
            next(&client)?.map(|(call, _)| call).as_deref(),
            Some("directory")
        );
        client.reply(fixture("directory-next")?)?;
    }
    let client = client(&dir)?;
    assert_eq!(
        held(&client, "directory")?,
        [(SHIP.to_owned(), 480), (REVIEW.to_owned(), 480)]
    );
    assert_eq!(
        next(&client)?,
        Some((
            "directory".to_owned(),
            json!({"after": [1, REVIEW], "limitBytes": 16384})
        )),
        "a start continues the directory from the page it stopped at"
    );
    Ok(())
}

#[test]
fn a_cleared_cache_holds_nothing_and_pages_the_directory_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let client = client(&dir)?;
    let first_page = Some((
        "directory".to_owned(),
        json!({"after": null, "limitBytes": 6912}),
    ));
    assert_eq!(next(&client)?, first_page);
    client.reply(fixture("directory-next")?)?;
    assert_eq!(held(&client, "directory")?.len(), 2);
    let on_disk = |suffix: &str| -> Result<u64> {
        Ok(fs_err::metadata(dir.path().join(format!("cache.sqlite{suffix}")))?.len())
    };
    let before = on_disk("")? + on_disk("-wal")?;
    assert!(on_disk("-wal")? > 0);

    assert!(next(&client)?.is_some());
    client.clear()?;
    assert_eq!(
        client
            .reply(fixture("directory-last")?)
            .unwrap_err()
            .to_string(),
        "a result arrived with no call in flight",
        "a result of a call made before the clear is not applied"
    );
    assert_eq!(held(&client, "directory")?, []);
    assert_eq!(on_disk("-wal")?, 0, "the write-ahead log is given back");
    assert!(on_disk("")? < before);
    assert_eq!(next(&client)?, first_page);
    client.reply(fixture("directory-next")?)?;
    assert_eq!(held(&client, "directory")?.len(), 2);
    Ok(())
}

#[test]
fn a_smaller_budget_evicts_at_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let client = client(&dir)?;
    assert!(next(&client)?.is_some());
    client.reply(fixture("directory-next")?)?;
    assert_eq!(held(&client, "directory")?.len(), 2);
    client.set_budget(0)?;
    assert_eq!(held(&client, "directory")?, []);
    Ok(())
}

#[test]
fn a_synced_cache_cleared_pages_the_directory_then_syncs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let client = client(&dir)?;
    let boot = |client: &SyncClient| -> Result<()> {
        answer(
            client,
            "directory",
            json!({"after": null, "limitBytes": 6912}),
            fixture("directory-next")?,
        )?;
        answer(
            client,
            "directory",
            json!({"after": [1, REVIEW], "limitBytes": 16384}),
            fixture("directory-last")?,
        )
    };
    let sync = json!({"generation": GENERATION, "after": 480, "want": [], "limitBytes": 16384});
    let current =
        json!({"generation": GENERATION, "through": 480, "more": false, "entries": []}).to_string();
    boot(&client)?;
    answer(&client, "sync", sync.clone(), current.clone())?;
    assert_eq!(next(&client)?, None);

    client.clear()?;
    assert_eq!(held(&client, "directory")?, []);
    boot(&client)?;
    answer(&client, "sync", sync, current)?;
    assert_eq!(next(&client)?, None);
    assert_eq!(held(&client, "directory")?.len(), 3);
    Ok(())
}
