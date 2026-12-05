use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};

use crate::wire::{self, Body, Call, Chunk, DirectoryPage, ItemsPage, Row, Sync, TurnsPage};

const DIRECTORY: Call = Call::Directory {
    after: None,
    limit: 0,
};

fn read(name: &str) -> Result<String> {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").context("CARGO_MANIFEST_DIR")?);
    let path = dir.join("fixtures").join(format!("{name}.json"));
    fs_err::read_to_string(path).context("reading a fixture")
}

fn sync_call() -> Call {
    Call::Sync {
        generation: String::new(),
        after: 0,
        want: Vec::new(),
        limit: 0,
    }
}

fn body_call() -> Call {
    Call::Body {
        body: Body {
            thread: String::new(),
            row: 0,
            item: String::new(),
            part: String::new(),
        },
        offset: 0,
        limit: 0,
    }
}

fn turns_call() -> Call {
    Call::Turns {
        thread: String::new(),
        before: None,
        rows: 0,
        limit: 0,
    }
}

fn rows(entries: &[wire::Entry]) -> Result<Vec<Row>> {
    entries
        .iter()
        .map(|entry| {
            entry
                .parse()?
                .context("an entry of a table the cache holds")
        })
        .collect()
}

fn directory(name: &str) -> Result<(DirectoryPage, Vec<Row>)> {
    let page: DirectoryPage = wire::parse(&DIRECTORY, &read(name)?)?;
    let rows = rows(&page.entries).with_context(|| name.to_owned())?;
    ensure!(
        rows.iter().all(|row| matches!(row, Row::Thread { .. })),
        "{name}: {rows:?}"
    );
    Ok((page, rows))
}

fn batch(name: &str) -> Result<wire::Batch> {
    let Sync::Batch(batch) = Sync::parse(&sync_call(), &read(name)?)? else {
        bail!("{name} is a rebase");
    };
    rows(&batch.entries).with_context(|| name.to_owned())?;
    ensure!(
        batch.entries.iter().all(|entry| entry.seq <= batch.through),
        "{name}: an entry after `through`"
    );
    Ok(batch)
}

/// A page's `before` is the seq of its oldest row, where the next page starts.
fn turns(name: &str) -> Result<(TurnsPage, Vec<(String, i64)>)> {
    let page: TurnsPage = wire::parse(&turns_call(), &read(name)?)?;
    let turns: Vec<(String, i64)> = rows(&page.entries)?
        .into_iter()
        .map(|row| match row {
            Row::Turn { thread, seq } => Ok((thread, seq)),
            row => bail!("{name}: {row:?} in a turns page"),
        })
        .collect::<Result<_>>()?;
    if let Some(before) = page.before {
        let oldest = turns.iter().map(|(_, seq)| *seq).min();
        ensure!(
            oldest == Some(before),
            "{name}: before {before}, oldest row {oldest:?}"
        );
    }
    Ok((page, turns))
}

#[test]
fn every_fixture_parses_as_the_contract_says() -> Result<()> {
    let (page, _) = directory("directory-next")?;
    ensure!(page.next.is_some(), "directory-next has no `next`");
    let (page, _) = directory("directory-last")?;
    ensure!(page.next.is_none(), "directory-last has a `next`");
    let (_, rows) = directory("directory-retired")?;
    ensure!(
        rows.iter()
            .all(|row| matches!(row, Row::Thread { gone: true, .. })),
        "directory-retired lists a thread that is not gone: {rows:?}"
    );

    let more = batch("sync-more")?;
    ensure!(more.more, "sync-more is complete");
    let gone: Vec<&str> = more
        .entries
        .iter()
        .filter(|entry| entry.row.is_none())
        .map(|entry| entry.tbl.as_str())
        .collect();
    ensure!(
        gone.contains(&"directory") && gone.contains(&"turns"),
        "sync-more tombstones: {gone:?}"
    );
    ensure!(!batch("sync-last")?.more, "sync-last is not complete");
    ensure!(
        matches!(
            Sync::parse(&sync_call(), &read("sync-rebase")?)?,
            Sync::Rebase
        ),
        "sync-rebase is not a rebase"
    );

    for name in ["turns-newest", "turns-before", "turns-rows"] {
        let (page, turns) = turns(name)?;
        ensure!(
            page.rest.is_empty() && !turns.is_empty(),
            "{name}: rest {:?}",
            page.rest
        );
    }
    let (page, turns) = turns("turns-threads")?;
    ensure!(!page.rest.is_empty(), "turns-threads reached every thread");
    ensure!(
        turns.iter().all(|(thread, _)| !page.rest.contains(thread)),
        "turns-threads returned rows of a thread it names in `rest`"
    );

    let items: ItemsPage = serde_json::from_str(&read("items-next")?).context("items-next")?;
    ensure!(
        items.next.is_some() && !items.items.is_empty(),
        "items-next has no items or no next page"
    );
    for item in &items.items {
        ensure!(
            item.seq < items.next.unwrap_or(i64::MAX),
            "items-next holds item {} past its next page",
            item.id
        );
        if let Some(tool) = &item.tool {
            ensure!(
                tool.output_bytes.is_none() || item.text.is_none(),
                "the header of call {} ({}) carries text beside its output",
                item.id,
                tool.name
            );
        }
    }
    for name in ["body-next", "body-last", "body-output"] {
        let chunk: Chunk = wire::parse(&body_call(), &read(name)?)?;
        let end = chunk.offset + i64::try_from(chunk.text.len())?;
        ensure!(
            chunk.next == (end < chunk.bytes).then_some(end) && end <= chunk.bytes,
            "{name}: {} bytes from {} of {} does not end at next {:?}",
            chunk.text.len(),
            chunk.offset,
            chunk.bytes,
            chunk.next
        );
        ensure!(
            !chunk.thread.is_empty() && !chunk.item.is_empty(),
            "{name} names no thread or item"
        );
        let hash: String =
            serde_json::from_str(chunk.hash.as_deref().map_or("null", |hash| hash.get()))
                .with_context(|| format!("{name}: `hash` is not a string"))?;
        ensure!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "{name} carries no 64-character hex `hash`: {hash:?}"
        );
    }
    Ok(())
}

#[test]
fn every_fixture_has_a_check() -> Result<()> {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("fixtures");
    let mut names: Vec<String> = fs_err::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    names.sort();
    ensure!(names.len() == 14, "a fixture without a check: {names:?}");
    Ok(())
}

#[test]
fn chunks_of_one_part_carry_one_hash() -> Result<()> {
    let hashes: Vec<Option<String>> = ["body-next", "body-last"]
        .iter()
        .map(|name| {
            let chunk: Chunk = wire::parse(&body_call(), &read(name)?)?;
            Ok(chunk.hash.map(|hash| hash.get().to_owned()))
        })
        .collect::<Result<_>>()?;
    ensure!(
        hashes[0] == hashes[1],
        "two chunks of one part carry {hashes:?}"
    );
    Ok(())
}
