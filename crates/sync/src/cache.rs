//! A client's cache of one host's rows, in a SQLite file of its own:
//! `directory` rows, the `turns` rows of wanted threads, and the item
//! bodies the user opened. Every row
//! carries the log seq it was read at and its byte count. A wanted
//! thread's turns are held from its `held_from` seq to the newest, so
//! dropping its oldest row only moves that bound, and what the cache does
//! not hold is a fetch. A deleted row leaves its seq in `gone`, so no
//! older entry brings it back; `Write::floor` forgets those seqs once the
//! client's cursor passes them.
//!
//! Every write goes through a `Write`, whose commit evicts down to the
//! byte budget in the same transaction: item bodies first, tool output
//! before full text and held copies before fetches under way, then turns outside the window, then the window narrows to one turn, then the least recently viewed
//! threads leave the wanted set, then the directory is paged, needs-you
//! rows last.

use std::{io::ErrorKind, path::Path};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, params};
use sha2::{Digest, Sha256};

use crate::wire::{Body, Chunk, Entry, Row};

/// Bumped when the file's shape changes; a file of another version is recreated.
const VERSION: i64 = 4;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value);
    CREATE TABLE IF NOT EXISTS rows(tbl TEXT NOT NULL, key TEXT NOT NULL, thread TEXT NOT NULL,
        pos INTEGER NOT NULL, seq INTEGER NOT NULL, level INTEGER NOT NULL, viewed INTEGER NOT NULL,
        bytes INTEGER NOT NULL, body TEXT NOT NULL, hash TEXT, PRIMARY KEY(tbl, key));
    CREATE INDEX IF NOT EXISTS rows_by_thread ON rows(thread, tbl, pos);
    CREATE INDEX IF NOT EXISTS rows_by_level ON rows(tbl, level, viewed, pos DESC);
    CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, viewed INTEGER NOT NULL,
        wanted INTEGER NOT NULL, held_from INTEGER, listed INTEGER NOT NULL DEFAULT 1);
    CREATE INDEX IF NOT EXISTS threads_by_view ON threads(wanted, viewed, id);
    CREATE TABLE IF NOT EXISTS gone(tbl TEXT NOT NULL, key TEXT NOT NULL, seq INTEGER NOT NULL,
        PRIMARY KEY(tbl, key));
    CREATE TABLE IF NOT EXISTS held(bytes INTEGER NOT NULL);
    INSERT INTO held SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM held);
    CREATE TRIGGER IF NOT EXISTS rows_added AFTER INSERT ON rows
        BEGIN UPDATE held SET bytes = bytes + NEW.bytes; END;
    CREATE TRIGGER IF NOT EXISTS rows_dropped AFTER DELETE ON rows
        BEGIN UPDATE held SET bytes = bytes - OLD.bytes; END;
    CREATE TRIGGER IF NOT EXISTS rows_changed AFTER UPDATE OF bytes ON rows
        BEGIN UPDATE held SET bytes = bytes + NEW.bytes - OLD.bytes; END;
";

/// The wanted threads, least recently viewed first.
pub(crate) const BY_VIEW: &str = "SELECT id FROM threads WHERE wanted = 1 ORDER BY viewed, id";
/// The position of a thread's `?2`th newest turn: older turns are past the window.
pub(crate) const BOUNDARY: &str = "SELECT pos FROM rows WHERE thread = ?1 AND tbl = 'turns'
    ORDER BY pos DESC LIMIT 1 OFFSET ?2 - 1";
/// A thread's turns older than `?2`, oldest first.
pub(crate) const OLDEST: &str = "SELECT pos, bytes FROM rows WHERE thread = ?1 AND tbl = 'turns'
    AND pos < ?2 ORDER BY pos";
/// The least recently viewed wanted thread that holds turns.
pub(crate) const COLDEST: &str = "SELECT id FROM threads WHERE wanted = 1
    AND EXISTS (SELECT 1 FROM rows WHERE thread = id AND tbl = 'turns') ORDER BY viewed, id LIMIT 1";
/// Directory rows of one level, least recently viewed and lowest in the list first.
/// Held bodies (`body`) or fetches under way (`fetch`) of one level, the
/// thread viewed least recently now first. Only wanted threads hold bodies.
/// `CROSS JOIN` keeps `threads` the outer loop, read in view order through its index.
pub(crate) const BODIES: &str = "SELECT r.key, r.bytes FROM threads t CROSS JOIN rows r
    WHERE t.wanted = 1 AND r.thread = t.id AND r.tbl = ?1 AND r.level = ?2
    ORDER BY t.viewed, t.id LIMIT 64";
pub(crate) const UNSEEN: &str = "SELECT key, bytes FROM rows WHERE tbl = 'directory' AND level = ?1
    ORDER BY viewed, pos DESC LIMIT 64";
/// The free pages reclaimed per write: 8 MiB of 4 KiB pages.
const RECLAIM: i64 = 2048;

const PARTITION: &str = "partition";
const GENERATION: &str = "generation";
const CURSOR: &str = "cursor";
const BOOT_THROUGH: &str = "boot_through";
const BOOT_AFTER: &str = "boot_after";
const PAGED: &str = "directory_paged";
const RECONCILE: &str = "reconcile";
const WINDOW: &str = "window";
const FLOOR: &str = "floor";
const PARTIAL: &str = "partial";

/// The levels of item content, evicted highest first.
#[derive(Clone, Copy, Debug)]
pub enum Level {
    /// The rest of a long entry's text.
    Full = 2,
    /// Tool output and reasoning.
    Body = 4,
}

pub struct Cache {
    conn: Connection,
    budget: i64,
    window: i64,
    capped: bool,
}

/// A wanted thread: how far back its turns are held and how many.
#[derive(Debug, PartialEq, Eq)]
pub struct Wanted {
    pub id: String,
    pub held_from: Option<i64>,
    pub rows: i64,
}

impl Cache {
    /// Opens the cache of `endpoint`, recreating a file kept for another
    /// endpoint or version, with `budget` bytes of rows and `window`
    /// turns per wanted thread.
    pub fn open(path: &Path, endpoint: &str, budget: i64, window: i64) -> Result<Cache> {
        let mut conn = connect(path)?;
        if conn.pragma_query_value(None, "auto_vacuum", |row| row.get::<_, i64>(0))? != 2 {
            drop(conn);
            for suffix in ["", "-wal", "-shm"] {
                let mut file = path.as_os_str().to_owned();
                file.push(suffix);
                match fs_err::remove_file(&file) {
                    Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
                    _ => {}
                }
            }
            conn = connect(path)?;
        }
        let partition = format!("{endpoint} v{VERSION}");
        let tx = conn.transaction()?;
        let tables: Vec<String> = tx
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite%'",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let held: Option<String> = if tables.iter().any(|table| table == "meta") {
            tx.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [PARTITION],
                |row| row.get(0),
            )
            .optional()?
        } else {
            None
        };
        if held.as_deref() != Some(&partition) {
            for table in tables {
                tx.execute(&format!("DROP TABLE \"{table}\""), [])?;
            }
        }
        tx.execute_batch(SCHEMA)
            .with_context(|| format!("creating the cache tables in {}", path.display()))?;
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES(?1, ?2)",
            params![PARTITION, partition],
        )?;
        tx.commit()?;
        let mut cache = Cache {
            conn,
            budget,
            window,
            capped: false,
        };
        cache.shrink()?;
        Ok(cache)
    }

    /// From now on no thread holds more turns than the window, whatever
    /// the budget: every write drops the turns past it before it commits,
    /// this one included. Without the cap a turn outside the window stays
    /// until the rows are over budget.
    pub fn cap(&mut self) -> Result<()> {
        self.capped = true;
        self.write()?.commit()
    }

    /// Sets the budget and evicts down to it at once. The turn window
    /// returns to its setting.
    pub fn set_budget(&mut self, budget: i64) -> Result<()> {
        self.budget = budget;
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", [WINDOW])?;
        self.shrink()
    }

    /// Evicts down to the budget, at most 8 MiB per write, giving the
    /// freed pages back to the file system as it goes.
    fn shrink(&mut self) -> Result<()> {
        let budget = self.budget;
        let mut last = None;
        loop {
            let held = self.held()?;
            let free: i64 = self
                .conn
                .pragma_query_value(None, "freelist_count", |row| row.get(0))?;
            if (held <= budget && free == 0) || last == Some((held, free)) {
                return Ok(());
            }
            last = Some((held, free));
            let write = Write {
                tx: self.conn.transaction()?,
                budget: budget.max(held - RECLAIM * 4096),
                window: self.window,
                capped: self.capped,
            };
            write.commit()?;
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
    }

    /// Drops every row, as `Write::wipe` does, and gives the file's pages
    /// and its write-ahead log back to the file system.
    pub fn clear(&mut self) -> Result<()> {
        let write = self.write()?;
        write.wipe()?;
        write.commit()?;
        self.shrink()?;
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn write(&mut self) -> Result<Write<'_>> {
        Ok(Write {
            tx: self.conn.transaction()?,
            budget: self.budget,
            window: self.window,
            capped: self.capped,
        })
    }

    pub fn budget(&self) -> i64 {
        self.budget
    }

    /// The bytes of every row held.
    pub fn held(&self) -> Result<i64> {
        held(&self.conn)
    }

    pub fn meta(&self) -> Result<Meta> {
        meta(&self.conn, self.window)
    }

    /// The wanted threads, most recently viewed first.
    pub fn wanted(&self) -> Result<Vec<Wanted>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, held_from, (SELECT count(*) FROM rows WHERE thread = id AND tbl = 'turns')
                FROM threads WHERE wanted ORDER BY viewed DESC, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Wanted {
                id: row.get(0)?,
                held_from: row.get(1)?,
                rows: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The fetch asked for first that is under way, and the bytes of it held.
    pub fn pending_body(&self) -> Result<Option<(Body, i64)>> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT key, pos FROM rows WHERE tbl = 'fetch' ORDER BY rowid LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((key, offset)) = row else {
            return Ok(None);
        };
        let (thread, row, item, part) =
            serde_json::from_str(&key).with_context(|| format!("decoding the body key {key}"))?;
        let body = Body {
            thread,
            row,
            item,
            part,
        };
        Ok(Some((body, offset)))
    }

    /// A page of `thread`'s turns before seq `before`, newest first, until
    /// it holds `rows` rows or `bytes` bytes; `None` when the cache does
    /// not hold that range, which is then a fetch.
    pub fn turns_page(
        &self,
        thread: &str,
        before: Option<i64>,
        rows: usize,
        bytes: usize,
    ) -> Result<Option<TurnsHeld>> {
        let from: Option<Option<i64>> = self
            .conn
            .query_row(
                "SELECT held_from FROM threads WHERE id = ?1 AND wanted",
                [thread],
                |row| row.get(0),
            )
            .optional()?;
        let Some(Some(from)) = from else {
            return Ok(None);
        };
        if before.is_some_and(|before| before <= from) {
            return Ok(None);
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT key, seq, body, pos FROM rows WHERE thread = ?1 AND tbl = 'turns' AND pos < ?2
                ORDER BY pos DESC",
        )?;
        let mut found = statement.query(params![thread, before.unwrap_or(i64::MAX)])?;
        let mut page = TurnsHeld {
            entries: Vec::new(),
            before: None,
        };
        let mut held = 0;
        while let Some(row) = found.next()? {
            if page.entries.len() >= rows.max(1) || (held >= bytes && !page.entries.is_empty()) {
                return Ok(Some(page));
            }
            let (key, seq, body): (String, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            held += key.len() + body.len();
            page.before = Some(row.get(3)?);
            page.entries.push((key, seq, body));
        }
        if from == 0 {
            page.before = None;
        } else if page.entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(page))
    }

    /// The rows of `tbl` as `(key, seq, body)`. A body's or fetch's seq is
    /// the part's whole length, or -1 before the first chunk.
    pub fn rows(&self, tbl: &str) -> Result<Vec<(String, i64, String)>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT key, seq, body FROM rows WHERE tbl = ?1 ORDER BY thread, pos",
        )?;
        let rows = statement.query_map([tbl], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The bodies of the turns rows held for `thread`, oldest first.
    pub fn turns(&self, thread: &str) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT body FROM rows WHERE thread = ?1 AND tbl = 'turns' ORDER BY pos",
        )?;
        let rows = statement.query_map([thread], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// A page of a thread's held turns as `(key, seq, body)`, newest first,
/// and the `before` of the older rows when some exist.
#[derive(Debug, PartialEq, Eq)]
pub struct TurnsHeld {
    pub entries: Vec<(String, i64, String)>,
    pub before: Option<i64>,
}

/// Where the cache stands with its host.
#[derive(Debug, Default)]
pub struct Meta {
    pub generation: Option<String>,
    /// The log seq every held row is current to, once bootstrapped.
    pub cursor: Option<i64>,
    /// The log head the first page of a bootstrap under way was read at.
    pub boot_through: Option<i64>,
    /// The `next` of the last directory page a bootstrap committed.
    pub boot_after: Option<(i64, String)>,
    /// Directory rows were evicted, so the rest is fetched on scroll.
    pub paged: bool,
    /// The turns held per wanted thread: the setting, or fewer after the
    /// budget narrowed it.
    pub window: i64,
    /// Rows of one change on the host, such as a fold of a thread, may be
    /// held in part. A cache is servable only after a `Sync` with
    /// `more:false` that follows every other page.
    pub partial: bool,
}

fn connect(path: &Path) -> Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("opening the cache {}", path.display()))?;
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
    conn.pragma_update(None, "journal_size_limit", 16 << 20)?;
    Ok(conn)
}

fn body_key(body: &Body) -> Result<String> {
    Ok(serde_json::to_string(&(
        &body.thread,
        body.row,
        &body.item,
        &body.part,
    ))?)
}

fn held(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT bytes FROM held", [], |row| row.get(0))?)
}

fn meta(conn: &Connection, window: i64) -> Result<Meta> {
    let mut meta = Meta {
        window,
        ..Meta::default()
    };
    let mut statement = conn.prepare_cached("SELECT key, value FROM meta")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        match row.get_ref(0)?.as_str()? {
            GENERATION => meta.generation = Some(row.get(1)?),
            CURSOR => meta.cursor = Some(row.get(1)?),
            BOOT_THROUGH => meta.boot_through = Some(row.get(1)?),
            BOOT_AFTER => meta.boot_after = Some(serde_json::from_str(&row.get::<_, String>(1)?)?),
            PAGED => meta.paged = row.get(1)?,
            WINDOW => meta.window = window.min(row.get(1)?),
            PARTIAL => meta.partial = row.get(1)?,
            _ => {}
        }
    }
    Ok(meta)
}

/// One transaction on the cache. `commit` evicts down to the budget and
/// gives up to 8 MiB of free pages back first.
pub struct Write<'a> {
    tx: Transaction<'a>,
    budget: i64,
    window: i64,
    capped: bool,
}

impl Write<'_> {
    pub fn commit(self) -> Result<()> {
        if self.capped {
            self.keep(self.meta()?.window)?;
        }
        self.evict()?;
        self.reclaim()?;
        Ok(self.tx.commit()?)
    }

    fn reclaim(&self) -> Result<()> {
        let mut statement = self
            .tx
            .prepare_cached(&format!("PRAGMA incremental_vacuum({RECLAIM})"))?;
        let mut pages = statement.query([])?;
        while pages.next()?.is_some() {}
        Ok(())
    }

    pub fn meta(&self) -> Result<Meta> {
        meta(&self.tx, self.window)
    }

    fn set(&self, key: &str, value: impl ToSql) -> Result<()> {
        self.tx.execute(
            "INSERT INTO meta VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Drops every row and position this endpoint's partition holds. The
    /// threads the user wants stay wanted until `reconcile` finds the new
    /// store does not list them.
    pub fn wipe(&self) -> Result<()> {
        self.tx.execute_batch(
            "DELETE FROM rows; DELETE FROM gone; UPDATE threads SET held_from = NULL, listed = 0;
                DELETE FROM meta WHERE key != 'partition';",
        )?;
        Ok(())
    }

    /// Starts a bootstrap of `generation` at the log head `through`.
    pub fn begin(&self, generation: &str, through: i64) -> Result<()> {
        self.set(GENERATION, generation)?;
        self.set(BOOT_THROUGH, through)
    }

    /// Records the `next` of the last directory page committed.
    pub fn paged_to(&self, next: &(i64, String)) -> Result<()> {
        self.set(BOOT_AFTER, serde_json::to_string(next)?)
    }

    /// Ends a bootstrap: the cache tails from the head its first page was read at.
    pub fn booted(&self) -> Result<()> {
        let through = self
            .meta()?
            .boot_through
            .context("ending a bootstrap never begun")?;
        self.set(RECONCILE, true)?;
        self.advance(through)?;
        self.tx.execute(
            "DELETE FROM meta WHERE key IN (?1, ?2)",
            [BOOT_THROUGH, BOOT_AFTER],
        )?;
        Ok(())
    }

    /// After the first complete sync that follows a bootstrap, which has
    /// carried every directory row the bootstrap's pages missed, a wanted
    /// thread no row listed leaves the wanted set.
    pub fn reconcile(&self) -> Result<()> {
        if self
            .tx
            .execute("DELETE FROM meta WHERE key = ?1", [RECONCILE])?
            == 0
        {
            return Ok(());
        }
        self.tx.execute_batch(
            "DELETE FROM rows WHERE tbl IN ('turns', 'body', 'fetch')
                    AND thread IN (SELECT id FROM threads WHERE NOT listed);
                UPDATE threads SET wanted = 0, held_from = NULL WHERE NOT listed;
                UPDATE threads SET listed = 1;",
        )?;
        Ok(())
    }

    /// Marks the cache `partial` (`Meta::partial`), or clears it when `more`
    /// is false.
    pub fn partial(&self, more: bool) -> Result<()> {
        if more {
            return self.set(PARTIAL, true);
        }
        self.tx
            .execute("DELETE FROM meta WHERE key = ?1", [PARTIAL])?;
        Ok(())
    }

    /// Moves the cursor to `cursor`, below which no entry applies.
    pub fn advance(&self, cursor: i64) -> Result<()> {
        self.set(CURSOR, cursor)?;
        self.floor(cursor)
    }

    /// Marks `thread` viewed at `now` and wanted, and drops the least
    /// recently viewed threads past the `most` wanted.
    pub fn view(&self, thread: &str, now: i64, most: i64) -> Result<()> {
        self.tx.execute(
            "INSERT INTO threads(id, viewed, wanted) VALUES(?1, ?2, 1)
                ON CONFLICT(id) DO UPDATE SET viewed = excluded.viewed, wanted = 1",
            params![thread, now],
        )?;
        self.tx.execute(
            "UPDATE rows SET viewed = ?2 WHERE tbl = 'directory' AND key = ?1",
            params![thread, now],
        )?;
        let past: Vec<String> = self
            .tx
            .prepare_cached(
                "SELECT id FROM threads WHERE wanted ORDER BY viewed DESC, id LIMIT -1 OFFSET ?1",
            )?
            .query_map([most], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for thread in past {
            self.unwant(&thread)?;
        }
        Ok(())
    }

    /// Wants the threads the directory holds rows of and the cache has not
    /// wanted before, in sidebar order, until `most` are wanted: a cache
    /// that keeps every listed thread's turns current. A thread eviction
    /// took out of the wanted set stays out until it is viewed.
    pub fn want_listed(&self, most: i64) -> Result<()> {
        self.tx.execute(
            "INSERT INTO threads(id, viewed, wanted)
                SELECT key, 0, 1 FROM rows WHERE tbl = 'directory'
                    AND key NOT IN (SELECT id FROM threads)
                ORDER BY pos, key
                LIMIT max(0, ?1 - (SELECT count(*) FROM threads WHERE wanted))",
            [most],
        )?;
        Ok(())
    }

    /// Drops every row of `thread`, as when its owner deleted it.
    pub fn forget(&self, thread: &str) -> Result<()> {
        self.drop_thread(thread)
    }

    /// Counts a directory row as viewed at `now`.
    pub fn shown(&self, key: &str, now: i64) -> Result<()> {
        self.tx.execute(
            "UPDATE rows SET viewed = max(viewed, ?2) WHERE tbl = 'directory' AND key = ?1",
            params![key, now],
        )?;
        Ok(())
    }

    /// `Some(held_from)` for a wanted thread.
    pub fn held_from(&self, thread: &str) -> Result<Option<Option<i64>>> {
        Ok(self
            .tx
            .query_row(
                "SELECT held_from FROM threads WHERE id = ?1 AND wanted",
                [thread],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Extends a wanted thread's held turns back to seq `from`.
    pub fn cover(&self, thread: &str, from: i64) -> Result<()> {
        self.tx.execute(
            "UPDATE threads SET held_from = min(coalesce(held_from, ?2), ?2) WHERE id = ?1 AND wanted",
            params![thread, from],
        )?;
        Ok(())
    }

    /// Applies one log entry if it is newer than the row held. A turn
    /// outside a wanted thread's held range is not kept.
    pub fn put(&self, entry: &Entry) -> Result<()> {
        let Some(row) = entry.parse()? else {
            return Ok(());
        };
        let newest: Option<i64> = self.tx.query_row(
            "SELECT max(seq) FROM (SELECT seq FROM rows WHERE tbl = ?1 AND key = ?2
                UNION ALL SELECT seq FROM gone WHERE tbl = ?1 AND key = ?2
                UNION ALL SELECT value - 1 FROM meta WHERE key = ?3)",
            params![entry.tbl, entry.key, FLOOR],
            |row| row.get(0),
        )?;
        if newest.is_some_and(|seq| seq >= entry.seq) {
            return Ok(());
        }
        let (thread, pos, level) = match row {
            Row::Thread { id, gone: true, .. } => {
                self.drop_thread(&id)?;
                return self.bury(entry);
            }
            Row::Thread {
                id,
                position,
                needs,
                ..
            } => {
                self.tx
                    .execute("UPDATE threads SET listed = 1 WHERE id = ?1", [&id])?;
                (id, position, i64::from(needs))
            }
            Row::Turn { thread, seq } => {
                if !self
                    .held_from(&thread)?
                    .flatten()
                    .is_some_and(|from| seq >= from)
                {
                    return Ok(());
                }
                if entry.row.is_none() {
                    self.tx.execute(
                        "DELETE FROM rows WHERE tbl IN ('body', 'fetch') AND thread = ?1
                            AND key ->> 1 = ?2",
                        params![thread, seq],
                    )?;
                }
                (thread, seq, 0)
            }
        };
        let Some(body) = &entry.row else {
            self.tx.execute(
                "DELETE FROM rows WHERE tbl = ?1 AND key = ?2",
                [&entry.tbl, &entry.key],
            )?;
            return self.bury(entry);
        };
        let bytes = i64::try_from(entry.key.len() + body.get().len())?;
        self.tx.execute(
            "INSERT INTO rows(tbl, key, thread, pos, seq, level, viewed, bytes, body) SELECT ?1, ?2, ?3, ?4, ?5, ?6,
                    coalesce((SELECT viewed FROM threads WHERE id = ?3), 0), ?7, ?8 WHERE true
                ON CONFLICT(tbl, key) DO UPDATE SET pos = excluded.pos, seq = excluded.seq,
                    level = excluded.level, bytes = excluded.bytes, body = excluded.body",
            params![
                entry.tbl,
                entry.key,
                thread,
                pos,
                entry.seq,
                level,
                bytes,
                body.get()
            ],
        )?;
        Ok(())
    }

    /// Fetches an item's `part` from byte 0, held at `level`, when the
    /// cache holds the turns row at seq `row` the item belongs to. A copy
    /// already held stays as it is until the fetch completes and replaces it.
    pub fn want_body(&self, body: &Body, level: Level) -> Result<()> {
        let key = body_key(body)?;
        self.tx.execute(
            "INSERT INTO rows(tbl, key, thread, pos, seq, level, viewed, bytes, body) SELECT 'fetch', ?1, ?2, 0, -1, ?3,
                    coalesce((SELECT viewed FROM threads WHERE id = ?2), 0), ?4, ''
                WHERE EXISTS (SELECT 1 FROM rows WHERE tbl = 'turns' AND thread = ?2 AND pos = ?5)
                ON CONFLICT(tbl, key) DO UPDATE SET pos = 0, seq = -1, level = excluded.level,
                    bytes = excluded.bytes, body = '', hash = NULL",
            params![
                key,
                body.thread,
                level as i64,
                i64::try_from(key.len())?,
                body.row
            ],
        )?;
        Ok(())
    }

    /// Stops a fetch; a copy already held stays.
    pub fn drop_fetch(&self, body: &Body) -> Result<()> {
        self.tx.execute(
            "DELETE FROM rows WHERE tbl = 'fetch' AND key = ?1",
            [body_key(body)?],
        )?;
        Ok(())
    }

    /// Appends a chunk to a fetch under way. Chunks are stitched only at the
    /// fetch's offset and only when every chunk carries the same `hash`, which
    /// names the part's whole bytes; otherwise the fetch starts over from 0. The
    /// last chunk, once the joined bytes hash to `hash`, replaces the held
    /// copy with the fetched one; joined bytes that do not start over. A chunk
    /// without `hash`, from an older host, is kept only as a first page and
    /// never stitched.
    pub fn body(&self, body: &Body, chunk: &Chunk) -> Result<()> {
        let key = body_key(body)?;
        let held: Option<(i64, Option<String>)> = self
            .tx
            .query_row(
                "SELECT pos, hash FROM rows WHERE tbl = 'fetch' AND key = ?1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((pos, hash)) = held else {
            return Ok(());
        };
        let stitches = pos == chunk.offset
            && match &chunk.hash {
                Some(chunk_hash) => pos == 0 || hash.as_deref() == Some(chunk_hash.get()),
                None => pos == 0,
            };
        if !stitches {
            return self.restart(&key);
        }
        let added = i64::try_from(chunk.text.len())?;
        self.tx.execute(
            "UPDATE rows SET pos = pos + ?2, seq = ?3, body = body || ?4, bytes = bytes + ?2,
                    hash = ?5
                WHERE tbl = 'fetch' AND key = ?1",
            params![
                key,
                added,
                chunk.bytes,
                chunk.text,
                chunk.hash.as_ref().map(|hash| hash.get())
            ],
        )?;
        if let Some(hash) = &chunk.hash {
            if pos + added < chunk.bytes {
                return Ok(());
            }
            let joined: String = self.tx.query_row(
                "SELECT body FROM rows WHERE tbl = 'fetch' AND key = ?1",
                [&key],
                |row| row.get(0),
            )?;
            let named: Option<String> = serde_json::from_str(hash.get()).ok();
            if named.as_deref() != Some(hex::encode(Sha256::digest(joined.as_bytes())).as_str()) {
                return self.restart(&key);
            }
        }
        self.tx
            .execute("DELETE FROM rows WHERE tbl = 'body' AND key = ?1", [&key])?;
        self.tx.execute(
            "INSERT INTO rows(tbl, key, thread, pos, seq, level, viewed, bytes, body, hash) SELECT 'body', key, thread, pos, seq, level, viewed,
                    bytes, body, hash
                FROM rows WHERE tbl = 'fetch' AND key = ?1",
            [&key],
        )?;
        self.drop_fetch(body)
    }

    fn restart(&self, key: &str) -> Result<()> {
        self.tx.execute(
            "UPDATE rows SET pos = 0, seq = -1, body = '', bytes = ?2, hash = NULL
                WHERE tbl = 'fetch' AND key = ?1",
            params![key, i64::try_from(key.len())?],
        )?;
        Ok(())
    }

    fn bury(&self, entry: &Entry) -> Result<()> {
        self.tx.execute(
            "INSERT OR REPLACE INTO gone VALUES(?1, ?2, ?3)",
            params![entry.tbl, entry.key, entry.seq],
        )?;
        Ok(())
    }

    /// No entry older than `seq` applies from now on, as when the client's
    /// cursor reaches it: no reply can carry one. Deletions older than it
    /// are forgotten.
    pub fn floor(&self, seq: i64) -> Result<()> {
        self.tx.execute(
            "INSERT INTO meta VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = max(value, excluded.value)",
            params![FLOOR, seq],
        )?;
        self.tx.execute(
            "DELETE FROM gone WHERE seq < (SELECT value FROM meta WHERE key = ?1)",
            [FLOOR],
        )?;
        Ok(())
    }

    fn drop_thread(&self, thread: &str) -> Result<()> {
        self.tx
            .execute("DELETE FROM rows WHERE thread = ?1", [thread])?;
        self.tx
            .execute("DELETE FROM threads WHERE id = ?1", [thread])?;
        Ok(())
    }

    fn unwant(&self, thread: &str) -> Result<()> {
        self.tx.execute(
            "DELETE FROM rows WHERE thread = ?1 AND tbl IN ('turns', 'body', 'fetch')",
            [thread],
        )?;
        self.tx.execute(
            "UPDATE threads SET wanted = 0, held_from = NULL WHERE id = ?1",
            [thread],
        )?;
        Ok(())
    }

    fn over(&self) -> Result<i64> {
        Ok(held(&self.tx)? - self.budget)
    }

    /// Drops rows until the rows fit the budget: bodies, tool output first,
    /// held copies before fetches under way, of the thread viewed least
    /// recently first; then turns outside the window,
    /// least recently viewed thread first and oldest turn first; then the
    /// window narrows, down to one turn; then the least recently viewed
    /// threads leave the wanted set; then directory rows, least recently
    /// viewed and lowest in the list first, needs-you rows last. Each step
    /// reads only the rows it drops, through an index.
    pub fn evict(&self) -> Result<()> {
        if self.over()? <= 0 {
            return Ok(());
        }
        for level in [Level::Body, Level::Full] {
            for tbl in ["body", "fetch"] {
                while self.over()? > 0 {
                    let victims: Vec<(String, i64)> = self
                        .tx
                        .prepare_cached(BODIES)?
                        .query_map(params![tbl, level as i64], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                    if victims.is_empty() {
                        break;
                    }
                    let mut over = self.over()?;
                    for (key, bytes) in victims {
                        if over <= 0 {
                            break;
                        }
                        self.tx.execute(
                            "DELETE FROM rows WHERE tbl = ?1 AND key = ?2",
                            params![tbl, key],
                        )?;
                        over -= bytes;
                    }
                }
            }
        }
        let window = self.meta()?.window;
        self.trim(window)?;
        let mut narrowed = window;
        while narrowed > 1 && self.over()? > 0 {
            narrowed -= 1;
            if self.trim(narrowed)? {
                self.set(WINDOW, narrowed)?;
            }
        }
        while self.over()? > 0 {
            let Some(thread) = self
                .tx
                .query_row(COLDEST, [], |row| row.get::<_, String>(0))
                .optional()?
            else {
                break;
            };
            self.unwant(&thread)?;
        }
        for level in [0, 1] {
            while self.over()? > 0 {
                let victims: Vec<(String, i64)> = self
                    .tx
                    .prepare_cached(UNSEEN)?
                    .query_map([level], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                if victims.is_empty() {
                    break;
                }
                let mut over = self.over()?;
                for (key, bytes) in victims {
                    if over <= 0 {
                        break;
                    }
                    self.tx.execute(
                        "DELETE FROM rows WHERE tbl = 'directory' AND key = ?1",
                        [key],
                    )?;
                    over -= bytes;
                }
                self.set(PAGED, true)?;
            }
        }
        Ok(())
    }

    /// Drops every turn of a wanted thread past its newest `keep`, with the
    /// bodies of its items, whatever the budget.
    fn keep(&self, keep: i64) -> Result<()> {
        let threads: Vec<String> = self
            .tx
            .prepare_cached(BY_VIEW)?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for thread in threads {
            let Some(boundary) = self
                .tx
                .query_row(BOUNDARY, params![thread, keep], |row| row.get::<_, i64>(0))
                .optional()?
            else {
                continue;
            };
            self.tx.execute(
                "DELETE FROM rows WHERE thread = ?1 AND tbl = 'turns' AND pos < ?2",
                params![thread, boundary],
            )?;
            self.tx.execute(
                "DELETE FROM rows WHERE thread = ?1 AND tbl IN ('body', 'fetch') AND key ->> 1 < ?2",
                params![thread, boundary],
            )?;
            self.tx.execute(
                "UPDATE threads SET held_from = ?2 WHERE id = ?1 AND held_from < ?2",
                params![thread, boundary],
            )?;
        }
        Ok(())
    }

    /// Drops each wanted thread's turns past its newest `keep`, oldest
    /// first, while the rows are over budget. Says whether it dropped any.
    fn trim(&self, keep: i64) -> Result<bool> {
        let threads: Vec<String> = self
            .tx
            .prepare_cached(BY_VIEW)?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut dropped = false;
        for thread in threads {
            let mut over = self.over()?;
            if over <= 0 {
                break;
            }
            let Some(boundary) = self
                .tx
                .query_row(BOUNDARY, params![thread, keep], |row| row.get::<_, i64>(0))
                .optional()?
            else {
                continue;
            };
            let mut last = None;
            {
                let mut statement = self.tx.prepare_cached(OLDEST)?;
                let mut rows = statement.query(params![thread, boundary])?;
                while over > 0 {
                    let Some(row) = rows.next()? else { break };
                    over -= row.get::<_, i64>(1)?;
                    last = Some(row.get::<_, i64>(0)?);
                }
            }
            let Some(last) = last else { continue };
            self.tx.execute(
                "DELETE FROM rows WHERE thread = ?1 AND tbl = 'turns' AND pos <= ?2",
                params![thread, last],
            )?;
            self.tx.execute(
                "DELETE FROM rows WHERE thread = ?1 AND tbl IN ('body', 'fetch') AND key ->> 1 <= ?2",
                params![thread, last],
            )?;
            self.tx.execute(
                "UPDATE threads SET held_from = ?2 WHERE id = ?1",
                params![thread, last + 1],
            )?;
            dropped = true;
        }
        Ok(dropped)
    }
}
