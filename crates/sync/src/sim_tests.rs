use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    cache::Level,
    client::Client,
    sim::{Delivery, FakeHost, Link, Rng, Seen, client, converged, holds_opened, settle},
    wire::{Body, Call},
};

const GB: i64 = 1 << 30;

/// The tool output of the item that opens `thread`'s newest turns row.
fn newest(host: &FakeHost, thread: &str) -> Body {
    let row = host.threads[thread]
        .turns
        .keys()
        .next_back()
        .copied()
        .unwrap_or(1);
    Body {
        thread: thread.to_owned(),
        row,
        item: format!("{thread}-{row}"),
        part: "output".to_owned(),
    }
}

#[test]
fn cold_start_and_warm_resume_meet_the_plan_budgets() -> Result<()> {
    let mut host = FakeHost::new(1, 65, 20);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let opened: Vec<String> = host.listed().into_iter().take(29).collect();
    for (now, thread) in opened.iter().enumerate() {
        client.open(thread, i64::try_from(now)?)?;
    }
    let (mut link, mut seen) = (Link::slow(1, 0.0), Seen::default());
    let first = client.next_call()?.context("a first call")?;
    let reply = link.carry(&mut host, &first)?.reply()?;
    client.reply(&first, &reply)?;
    ensure!(
        link.largest_reply <= 8 * 1024,
        "the first reply took {} bytes",
        link.largest_reply
    );
    println!("first reply: {} bytes", link.largest_reply);
    while client.cache.wanted()?.iter().any(|thread| thread.rows == 0) {
        let call = client
            .next_call()?
            .context("a call before every thread shows a row")?;
        client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
        seen.check(&client)?;
    }
    println!(
        "cold start, a row for every thread: {} round trips, {} bytes, {:.0} s at 100 kbit/s and 2 s",
        link.calls,
        link.bytes,
        link.clock_ms / 1000.0
    );
    ensure!(
        link.bytes < 100 * 1024,
        "a cold start took {} bytes to show a row of every thread",
        link.bytes
    );
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &opened, 30, 3)?;
    println!(
        "cold start, backfilled to 3 rows: {} round trips, {} bytes, {:.0} s",
        link.calls,
        link.bytes,
        link.clock_ms / 1000.0
    );
    let directory = client.cache.rows("directory")?;
    let turns = client.cache.rows("turns")?;
    let average = |rows: &[(String, i64, String)]| {
        rows.iter().map(|(_, _, body)| body.len()).sum::<usize>() / rows.len()
    };
    println!(
        "{} directory rows of {} bytes, {} turns rows of {} bytes on average",
        directory.len(),
        average(&directory),
        turns.len(),
        average(&turns)
    );

    for thread in host.listed().iter().take(3) {
        host.append(thread);
        host.rename(thread);
    }
    drop(client);
    let mut client = crate::sim::client(&dir, GB, 3)?;
    let mut link = Link::slow(2, 0.0);
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &opened, 30, 3)?;
    println!(
        "warm resume: {} calls, {} bytes, {:.1} s",
        link.calls,
        link.bytes,
        link.clock_ms / 1000.0
    );
    ensure!(
        link.calls == 1,
        "a warm resume took {} round trips",
        link.calls
    );
    ensure!(
        link.bytes < 10 * 1024,
        "a warm resume took {} bytes",
        link.bytes
    );
    Ok(())
}

/// A store far larger than the budget, read over a lossy link while it
/// changes, with the working set alone over the budget.
fn bounded(seed: u64, budget: i64) -> Result<Seen> {
    let mut host = FakeHost::new(seed, 400, 30);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, budget, 3)?;
    let (mut link, mut seen, mut rng) = (Link::slow(seed, 0.1), Seen::default(), Rng::new(seed));
    for round in 0..40 {
        let listed = host.listed();
        let thread = &listed[rng.below(listed.len())];
        client.open(thread, round)?;
        settle(&mut client, &mut host, &mut link, &mut seen, 0.2)?;
        if round % 4 == 0 {
            client.read(&newest(&host, thread), Level::Body)?;
        }
        client.behind();
    }
    link.drop = 0.0;
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    println!(
        "budget {budget}: most held {}, wanted {}, window {}, directory paged {}, {} calls",
        seen.most_held,
        client.cache.wanted()?.len(),
        client.cache.meta()?.window,
        client.cache.meta()?.paged,
        link.calls
    );
    Ok(seen)
}

#[test]
fn the_cache_never_passes_its_budget_when_the_working_set_does() -> Result<()> {
    for seed in 0..4 {
        bounded(seed, 256 * 1024)?;
    }
    Ok(())
}

#[test]
fn a_budget_under_the_directory_pages_it_and_keeps_syncing() -> Result<()> {
    for seed in 0..4 {
        bounded(seed, 48 * 1024)?;
    }
    Ok(())
}

#[test]
fn drops_disconnects_and_restores_converge() -> Result<()> {
    for seed in 0..16 {
        let mut host = FakeHost::new(seed, 40, 10);
        let dir = tempfile::tempdir()?;
        let mut client = client(&dir, GB, 3)?;
        let (mut link, mut seen, mut rng) =
            (Link::slow(seed, 0.2), Seen::default(), Rng::new(seed));
        let mut opened = Vec::new();
        for round in 0..30 {
            let listed = host.listed();
            let thread = &listed[rng.below(listed.len())];
            client.open(thread, round)?;
            opened.push(thread.clone());
            if rng.chance(0.1) {
                host.restore(rng.chance(0.5));
            }
            if round % 5 == 4 {
                client = crate::sim::client(&dir, GB, 3)?;
            }
            settle(&mut client, &mut host, &mut link, &mut seen, 0.3)?;
            if round % 3 == 0 {
                client.read(&newest(&host, thread), Level::Body)?;
            }
            client.behind();
        }
        link.drop = 0.0;
        settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
        converged(&client, &host).with_context(|| format!("seed {seed}"))?;
        holds_opened(&client, &host, &opened, 30, 3).with_context(|| format!("seed {seed}"))?;
    }
    Ok(())
}

#[test]
fn lowering_the_budget_evicts_at_once_and_keeps_syncing() -> Result<()> {
    let mut host = FakeHost::new(7, 60, 20);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    for (now, thread) in host.listed().iter().take(30).enumerate() {
        client.open(thread, i64::try_from(now)?)?;
    }
    let (mut link, mut seen) = (Link::slow(7, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let before = client.cache.held()?;
    client.cache.set_budget(before / 3)?;
    ensure!(
        client.cache.held()? <= before / 3,
        "a lowered budget did not evict"
    );
    for _ in 0..20 {
        settle(&mut client, &mut host, &mut link, &mut seen, 0.5)?;
        client.behind();
    }
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)
}

#[test]
fn a_notice_during_a_sync_asks_for_another() -> Result<()> {
    let mut host = FakeHost::new(3, 5, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(3, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    client.behind();
    let call = client.next_call()?.context("a sync")?;
    ensure!(matches!(call, Call::Sync { .. }), "{call:?} is not a sync");
    let reply = link.carry(&mut host, &call)?.reply()?;
    let thread = host.listed()[0].clone();
    host.rename(&thread);
    client.behind();
    client.reply(&call, &reply)?;
    ensure!(
        matches!(client.next_call()?, Some(Call::Sync { .. })),
        "a notice that arrived during a sync was lost"
    );
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)
}

#[test]
fn a_host_that_ignores_limit_rows_still_converges() -> Result<()> {
    let mut host = FakeHost::new(1, 26, 20);
    host.ignores_rows = true;
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    for (now, thread) in host.listed().iter().enumerate() {
        client.open(thread, i64::try_from(now)?)?;
    }
    let (mut link, mut seen) = (Link::slow(1, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    println!(
        "cold start without limitRows: {} calls, {} bytes",
        link.calls, link.bytes
    );
    Ok(())
}

#[test]
fn an_unchanged_needs_you_row_past_the_first_page_is_held_on_a_tight_budget() -> Result<()> {
    let mut host = FakeHost::new(11, 400, 3);
    let last = host.listed().last().cloned().context("a thread")?;
    host.set_needs(&last, true);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, 48 * 1024, 3)?;
    let (mut link, mut seen) = (Link::slow(11, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(client.cache.meta()?.paged, "the directory fit the budget");
    let held: Vec<String> = client
        .cache
        .rows("directory")?
        .into_iter()
        .map(|(key, _, _)| key)
        .collect();
    ensure!(
        held.contains(&last),
        "the needs-you row of {last} was never fetched"
    );
    converged(&client, &host)
}

#[test]
fn a_scrolled_directory_page_keeps_the_cursor() -> Result<()> {
    let mut host = FakeHost::new(12, 40, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(12, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let cursor = client.cache.meta()?.cursor;
    let tenth = host.listed()[9].clone();
    host.rename(&tenth);
    client.scroll((host.threads[&tenth].position - 1, String::new()), 1);
    let call = client.next_call()?.context("a scroll call")?;
    ensure!(
        matches!(call, Call::Directory { after: Some(_), .. }),
        "{call:?}"
    );
    client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
    ensure!(
        client.cache.meta()?.cursor == cursor,
        "a scrolled page moved the cursor"
    );
    let renamed = client
        .cache
        .rows("directory")?
        .into_iter()
        .find(|(key, _, _)| *key == tenth)
        .map(|(_, _, body)| body);
    ensure!(
        renamed.as_deref() == host.directory_row(&tenth),
        "the scrolled page was not admitted"
    );
    ensure!(client.next_call()?.is_none(), "a scroll asked twice");
    client.behind();
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)
}

#[test]
fn an_incomplete_or_backward_sync_reply_changes_nothing() -> Result<()> {
    let mut host = FakeHost::new(13, 5, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(13, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let meta = client.cache.meta()?;
    let (cursor, generation) = (
        meta.cursor.context("a cursor")?,
        meta.generation.context("a generation")?,
    );
    let held = client.cache.held()?;
    client.behind();
    let call = client.next_call()?.context("a sync")?;
    let complete = link.carry(&mut host, &call)?.reply()?;
    let g = serde_json::to_string(&generation)?;
    let bad = [
        format!(r#"{{"generation":{g},"through":{}}}"#, cursor + 500),
        format!(r#"{{"entries":[],"generation":{g},"more":false}}"#),
        format!(
            r#"{{"entries":[],"through":{},"generation":{g},"more":false}}"#,
            cursor - 1
        ),
        complete[..complete.len() / 2].to_owned(),
        String::new(),
    ];
    for reply in bad {
        ensure!(client.reply(&call, &reply).is_err(), "took {reply}");
        ensure!(
            client.cache.meta()?.cursor == Some(cursor),
            "{reply} moved the cursor"
        );
        ensure!(client.cache.held()? == held, "{reply} changed the rows");
    }
    client.reply(&call, &complete)?;
    converged(&client, &host)
}

#[test]
fn the_first_reply_fits_8_kb_with_rows_at_the_1_kb_cap() -> Result<()> {
    let mut host = FakeHost::new(14, 40, 3);
    host.pad = 520;
    for thread in host.listed() {
        host.rename(&thread);
    }
    let largest = host
        .listed()
        .iter()
        .filter_map(|id| host.directory_row(id).map(str::len))
        .max()
        .context("a row")?;
    ensure!((1000..=1024).contains(&largest), "rows of {largest} bytes");
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let mut link = Link::slow(14, 0.0);
    let first = client.next_call()?.context("a first call")?;
    let reply = link.carry(&mut host, &first)?.reply()?;
    client.reply(&first, &reply)?;
    ensure!(
        link.largest_reply <= 8 * 1024,
        "the first reply took {} bytes",
        link.largest_reply
    );
    println!("first reply with 1 KB rows: {} bytes", link.largest_reply);
    Ok(())
}

#[test]
fn a_scrolled_page_survives_a_budget_smaller_than_the_directory() -> Result<()> {
    let mut host = FakeHost::new(15, 400, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, 48 * 1024, 3)?;
    let (mut link, mut seen) = (Link::slow(15, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(client.cache.meta()?.paged, "the directory fit the budget");
    let middle = host.listed()[200].clone();
    client.scroll((host.threads[&middle].position - 1, String::new()), 1);
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let held: Vec<String> = client
        .cache
        .rows("directory")?
        .into_iter()
        .map(|(key, _, _)| key)
        .collect();
    ensure!(
        held.contains(&middle),
        "the scrolled page was evicted as it arrived"
    );
    converged(&client, &host)
}

#[test]
fn a_newer_scroll_outlives_the_page_in_flight() -> Result<()> {
    let mut host = FakeHost::new(16, 40, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(16, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let listed = host.listed();
    let (a, b) = (&listed[5], &listed[20]);
    client.scroll((host.threads[a].position, a.clone()), 1);
    let first = client.next_call()?.context("a scroll call")?;
    client.scroll((host.threads[b].position, b.clone()), 2);
    client.reply(&first, &link.carry(&mut host, &first)?.reply()?)?;
    let next = client.next_call()?.context("the newer scroll")?;
    ensure!(
        matches!(&next, Call::Directory { after: Some((_, id)), .. } if id == b),
        "{next:?}"
    );
    Ok(())
}

#[test]
fn a_reset_by_a_scrolled_page_syncs_after_the_new_bootstrap() -> Result<()> {
    let mut host = FakeHost::new(17, 60, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(17, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    host.restore(false);
    let top = host.listed()[0].clone();
    client.scroll((host.threads[&top].position, top.clone()), 1);
    let call = client.next_call()?.context("a scroll call")?;
    client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
    ensure!(
        client.cache.meta()?.cursor.is_none(),
        "another store's page did not reset the cache"
    );
    let mut pages = 0;
    while let Some(call @ Call::Directory { .. }) = client.next_call()? {
        client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
        host.rename(&top);
        pages += 1;
    }
    ensure!(pages > 1, "the directory took one page");
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)
}

#[test]
fn a_refused_turns_call_keeps_the_thread_and_retries_on_the_next_notice() -> Result<()> {
    let mut host = FakeHost::new(19, 20, 5);
    let thread = host.listed()[3].clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(19, 0.0), Seen::default());
    client.open(&thread, 1)?;
    host.refuse_turns = 1;
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(host.refuse_turns == 0, "no turns call was refused");
    ensure!(
        client
            .cache
            .wanted()?
            .iter()
            .any(|wanted| wanted.id == thread && wanted.rows == 0),
        "a refused thread left the wanted set or holds turns"
    );
    ensure!(
        client.next_call()?.is_none(),
        "a refused thread was retried before a notice"
    );
    client.behind();
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &[thread], 30, 3)
}

#[test]
fn a_wanted_thread_an_older_snapshot_lacks_leaves_the_wanted_set() -> Result<()> {
    let mut host = FakeHost::new(18, 20, 3);
    let newest = host.listed()[0].clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    client.open(&newest, 1)?;
    let (mut link, mut seen) = (Link::slow(18, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    host.restore(true);
    client.behind();
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        !client
            .cache
            .wanted()?
            .iter()
            .any(|thread| thread.id == newest),
        "a thread the store no longer has stayed wanted"
    );
    converged(&client, &host)
}

#[test]
fn a_wanted_thread_raised_into_a_page_already_read_keeps_its_turns() -> Result<()> {
    let mut host = FakeHost::new(20, 60, 3);
    let moved = host.listed()[50].clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    client.open(&moved, 1)?;
    let (mut link, mut seen) = (Link::slow(20, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    host.restore(false);
    client.behind();
    for _ in 0..2 {
        let call = client.next_call()?.context("a call")?;
        client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
    }
    ensure!(
        client.cache.meta()?.cursor.is_none(),
        "the bootstrap ended in one page"
    );
    ensure!(
        !client
            .cache
            .rows("directory")?
            .iter()
            .any(|(key, _, _)| *key == moved),
        "the first page listed the thread"
    );
    host.raise(&moved);
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &[moved], 30, 3)
}

#[test]
fn a_scroll_whose_commit_fails_is_asked_again_and_kept() -> Result<()> {
    let mut host = FakeHost::new(21, 400, 3);
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, 48 * 1024, 3)?;
    let (mut link, mut seen) = (Link::slow(21, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let middle = host.listed()[200].clone();
    client.scroll((host.threads[&middle].position - 1, String::new()), 1);
    let call = client.next_call()?.context("a scroll call")?;
    let other = rusqlite::Connection::open(dir.path().join("cache.sqlite"))?;
    other.execute_batch(
        "CREATE TRIGGER fail BEFORE DELETE ON rows BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )?;
    let reply = link.carry(&mut host, &call)?.reply()?;
    ensure!(
        client.reply(&call, &reply).is_err(),
        "eviction did not fail the commit"
    );
    other.execute_batch("DROP TRIGGER fail;")?;
    ensure!(
        client.next_call()? == Some(call.clone()),
        "a failed scroll was not asked again"
    );
    client.reply(&call, &link.carry(&mut host, &call)?.reply()?)?;
    let held: Vec<String> = client
        .cache
        .rows("directory")?
        .into_iter()
        .map(|(key, _, _)| key)
        .collect();
    ensure!(
        held.contains(&middle),
        "the retried page was evicted as it arrived"
    );
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)
}

#[test]
fn a_newest_row_larger_than_the_page_still_arrives() -> Result<()> {
    let mut host = FakeHost::new(22, 12, 5);
    let listed = host.listed();
    let big = listed
        .iter()
        .find(|id| {
            host.threads[*id]
                .turns
                .values()
                .next_back()
                .is_some_and(|row| row.len() > 1100)
        })
        .context("a thread whose newest row passes 1 KiB")?
        .clone();
    let other = listed
        .iter()
        .find(|id| **id != big)
        .context("another thread")?
        .clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(22, 0.0), Seen::default());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    client.open(&other, 1)?;
    client.open(&big, 2)?;
    let call = Call::Newest {
        threads: vec![big.clone(), other.clone()],
        rows: 1,
        limit: 1024,
    };
    let reply = link.carry(&mut host, &call)?.reply()?;
    let page: crate::wire::TurnsPage = serde_json::from_str(&reply)?;
    ensure!(
        page.entries.len() == 1,
        "{} rows on a page of 1 KiB",
        page.entries.len()
    );
    ensure!(page.rest == [other.clone()], "rest {:?}", page.rest);
    client.reply(&call, &reply)?;
    let wanted = client.cache.wanted()?;
    let held = |id: &str| {
        wanted
            .iter()
            .find(|thread| thread.id == id)
            .map(|thread| (thread.rows, thread.held_from))
    };
    ensure!(
        held(&big).is_some_and(|(rows, from)| rows == 1 && from.is_some()),
        "{:?}",
        held(&big)
    );
    ensure!(held(&other) == Some((0, None)), "{:?}", held(&other));
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &[other, big], 30, 3)
}

#[test]
fn warm_resume_takes_one_round_trip_with_p95_under_10_kb_and_bounded_overhead() -> Result<()> {
    let mut runs = Vec::new();
    for seed in 0..16 {
        for threads in [65, 130] {
            let mut host = FakeHost::new(100 + seed, threads, 20);
            let dir = tempfile::tempdir()?;
            let mut client = client(&dir, GB, 3)?;
            for (now, thread) in host.listed().iter().take(29).enumerate() {
                client.open(thread, i64::try_from(now)?)?;
            }
            let (mut link, mut seen) = (Link::slow(seed, 0.0), Seen::default());
            settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
            for thread in host.listed().iter().take(3) {
                host.append(thread);
                host.rename(thread);
            }
            drop(client);
            let mut client = crate::sim::client(&dir, GB, 3)?;
            let mut link = Link::slow(seed, 0.0);
            let call = client.next_call()?.context("a warm sync")?;
            let reply = link.carry(&mut host, &call)?.reply()?;
            client.reply(&call, &reply)?;
            let batch: serde_json::Value = serde_json::from_str(&reply)?;
            let mut by_table = [0usize; 2];
            for entry in batch["entries"].as_array().context("entries")? {
                let at = usize::from(entry["tbl"] == "turns");
                by_table[at] += entry.to_string().len();
            }
            ensure!(
                client.next_call()?.is_none(),
                "seed {seed}, {threads} threads: more than one round trip"
            );
            converged(&client, &host)?;
            runs.push((
                link.bytes,
                seed,
                threads,
                link.bytes - reply.len(),
                by_table,
            ));
        }
    }
    runs.sort();
    let at = |q: f64| runs[((runs.len() - 1) as f64 * q).round() as usize].0;
    println!(
        "warm resume over {} runs: median {} B, p95 {} B, max {} B",
        runs.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    );
    for (bytes, seed, threads, framing, [directory, turns]) in runs.iter().rev().take(3) {
        println!(
            "  {bytes} B (seed {seed}, {threads} threads): request and framing {framing}, directory {directory}, turns {turns}"
        );
    }
    let overhead = runs.iter().map(|run| run.3).max().unwrap_or(0);
    println!("warm resume overhead: at most {overhead} B of request, framing and `want`");
    ensure!(
        at(0.95) <= 10 * 1024,
        "a warm resume's p95 is {} B",
        at(0.95)
    );
    ensure!(
        overhead <= 1536,
        "a warm resume spent {overhead} B on request, framing and `want` for 29 threads"
    );
    Ok(())
}

#[test]
fn a_body_rewritten_mid_fetch_restarts_or_stops_and_syncs() -> Result<()> {
    let (mut restarted, mut stopped) = (0, 0);
    for seed in 0..24 {
        let mut host = FakeHost::new(seed, 3, 4);
        let thread = host.listed()[0].clone();
        let dir = tempfile::tempdir()?;
        let mut client = client(&dir, GB, 3)?;
        let (mut link, mut seen) = (Link::slow(seed, 0.0), Seen::default());
        client.open(&thread, 0)?;
        settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
        client.read(&newest(&host, &thread), Level::Body)?;
        let first = client.next_call()?.context("a body call")?;
        client.reply(&first, &link.carry(&mut host, &first)?.reply()?)?;
        host.rewrite(&thread);
        let Some(call @ Call::Body { .. }) = client.next_call()? else {
            client.read(&newest(&host, &thread), Level::Body)?;
            settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
            converged(&client, &host).with_context(|| format!("seed {seed}"))?;
            continue;
        };
        match link.carry(&mut host, &call)? {
            Delivery::Reply(reply) => {
                client.reply(&call, &reply)?;
                restarted += 1;
            }
            Delivery::Refused => {
                client.refused(&call)?;
                let next = client.next_call()?;
                ensure!(
                    matches!(next, Some(Call::Sync { .. })),
                    "a refused body was followed by {next:?}, not a sync"
                );
                stopped += 1;
                client.read(&newest(&host, &thread), Level::Body)?;
            }
            Delivery::Cut(_) => bail!("a clean link cut a reply"),
        }
        settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
        converged(&client, &host).with_context(|| format!("seed {seed}"))?;
    }
    println!("a body rewritten mid-fetch: {restarted} continued or restarted, {stopped} refused");
    ensure!(stopped > 0, "no rewrite left an offset the host refuses");
    Ok(())
}

#[test]
fn a_body_rewritten_without_a_turns_update_is_fetched_again_on_open() -> Result<()> {
    let mut host = FakeHost::new(7, 3, 4);
    let thread = host.listed()[0].clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(7, 0.0), Seen::default());
    client.open(&thread, 0)?;
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let body = newest(&host, &thread);
    client.read(&body, Level::Body)?;
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let before = host.output(&body.item, &body.part);
    let held = |client: &crate::client::Client| -> Result<String> {
        let rows = client.cache.rows("body")?;
        Ok(rows.into_iter().next().context("a held body")?.2)
    };
    ensure!(
        held(&client)? == before,
        "the first fetch is not the host's"
    );

    host.rewrite(&thread);
    client.behind();
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        held(&client)? == before,
        "a rewrite with no turns update changed the held copy"
    );

    client.read(&body, Level::Body)?;
    ensure!(
        held(&client)? == before,
        "reopening hid the held copy before the refetch"
    );
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        held(&client)? == host.output(&body.item, &body.part) && held(&client)? != before,
        "reopening did not replace the copy with the rewritten body"
    );
    converged(&client, &host)
}

#[test]
fn a_host_without_rev_gives_a_first_page_that_is_never_stitched() -> Result<()> {
    let mut host = FakeHost::new(3, 3, 4);
    host.omits_hash = true;
    let thread = host.listed()[0].clone();
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(3, 0.0), Seen::default());
    client.open(&thread, 0)?;
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    let body = newest(&host, &thread);
    let whole = host.output(&body.item, &body.part);
    ensure!(whole.len() > 16 * 1024, "the body fits one page");
    client.read(&body, Level::Body)?;
    let calls = settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        calls == 1,
        "{calls} calls fetched a body from a host without `hash`"
    );
    let held = client.cache.rows("body")?;
    ensure!(
        held.len() == 1 && held[0].2.len() <= 16 * 1024 && whole.starts_with(&held[0].2),
        "the held copy is not the first page"
    );
    converged(&client, &host)
}

/// How many turns rows the cache holds for `thread`, if it is wanted.
fn rows(client: &Client, thread: &str) -> Result<i64> {
    client
        .cache
        .wanted()?
        .into_iter()
        .find(|wanted| wanted.id == thread)
        .map(|wanted| wanted.rows)
        .with_context(|| format!("thread {thread} is not wanted"))
}

#[test]
fn a_constrained_link_pages_the_focused_threads_turns_alone_and_keeps_held_rows_current()
-> Result<()> {
    let mut host = FakeHost::new(21, 20, 5);
    let listed = host.listed();
    let (earlier, focused) = (listed[2].clone(), listed[5].clone());
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(21, 0.0), Seen::default());
    client.open(&earlier, 1)?;
    client.open(&focused, 2)?;
    client.link_constrained(true);
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        rows(&client, &focused)? == 3,
        "the focused thread did not get its window on a constrained link"
    );
    ensure!(
        rows(&client, &earlier)? == 0,
        "a thread opened earlier had its turns fetched on a constrained link"
    );
    client.link_constrained(false);
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    client.link_constrained(true);
    host.append(&earlier);
    client.behind();
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &[earlier, focused], 30, 3)
}

#[test]
fn a_slow_reply_holds_back_other_threads_for_a_minute_and_a_fast_one_releases_them() -> Result<()> {
    let mut host = FakeHost::new(22, 20, 5);
    let listed = host.listed();
    let (earlier, focused) = (listed[1].clone(), listed[4].clone());
    let dir = tempfile::tempdir()?;
    let mut client = client(&dir, GB, 3)?;
    let (mut link, mut seen) = (Link::slow(22, 0.0), Seen::default());
    client.open(&earlier, 1)?;
    client.open(&focused, 2)?;
    let page = 16 * 1024;
    client.measured(page, Duration::from_secs(2), Instant::now());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    ensure!(
        rows(&client, &focused)? == 3 && rows(&client, &earlier)? == 0,
        "a slow link fetched more than the focused thread's turns"
    );
    let now = Instant::now();
    ensure!(
        client
            .slow_for(now)
            .is_some_and(|left| left > Duration::from_secs(50)),
        "a pump out of calls was not told when the slow link clears"
    );
    ensure!(
        client.slow_for(now + Duration::from_secs(61)).is_none(),
        "a slow link outlived its minute"
    );
    client.measured(1024, Duration::from_secs(1), Instant::now());
    ensure!(
        client.next_call()?.is_none(),
        "a small reply, mostly round trip, measured the link"
    );
    let minute_ago = Instant::now()
        .checked_sub(Duration::from_secs(61))
        .context("the clock is under a minute old")?;
    client.measured(page, Duration::from_secs(2), minute_ago);
    ensure!(
        client.next_call()?.is_some(),
        "a slow reply over a minute old still held the link back"
    );
    client.measured(page, Duration::from_secs(2), Instant::now());
    client.measured(page, Duration::from_millis(100), Instant::now());
    settle(&mut client, &mut host, &mut link, &mut seen, 0.0)?;
    converged(&client, &host)?;
    holds_opened(&client, &host, &[earlier, focused], 30, 3)
}
