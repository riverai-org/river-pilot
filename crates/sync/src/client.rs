//! What a client asks a host next and how it applies each result, with no
//! I/O of its own: `next_call` names the call and `reply` commits what came
//! back; a result lost on the way changes nothing. The client pages
//! `directory`, tails `sync` from the head of its first page, then reads the
//! newest turns row of every wanted thread in one list-form `turns` call and
//! backfills each to the window, then fetches the bodies the user opened.
//! A thread is wanted before its turns are paged, so no change falls
//! between a page and the tail. On a constrained link only the thread the
//! user opened last has its turns paged; the other wanted threads wait
//! until the link is not constrained. `sync` still names every wanted
//! thread, so the rows a thread holds stay current: a `sync` carries only
//! the rows that changed, about 6 KB a minute for a thread an agent is
//! running, where leaving a thread out would leave its rows stale with
//! nothing to say so, or drop them and page them all again later.

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

use crate::{
    cache::{Cache, Level},
    wire::{self, Body, Call, Chunk, DirectoryPage, Row, Sync, TurnsPage},
};

pub struct Policy {
    /// The most threads whose turns the cache keeps current.
    pub wanted: i64,
    /// The bytes of the first directory page, which renders the top of the list.
    pub first_page: usize,
    /// The bytes of every other page.
    pub page: usize,
}

/// The smallest reply whose time measures the link: a smaller one is
/// mostly round trip.
const MEASURED: usize = 4 * 1024;
/// A measured reply slower than this marks the link constrained.
const SLOW_BYTES_PER_SEC: f64 = 32.0 * 1024.0;
/// How long a slow reply marks the link constrained.
const SLOW_FOR: Duration = Duration::from_secs(60);

pub struct Client {
    pub cache: Cache,
    policy: Policy,
    /// How many times the host may have moved ahead; the cache is current
    /// through `synced` of them.
    notices: u64,
    synced: u64,
    /// The notices the `sync` in flight answers.
    asked: u64,
    /// Threads whose turns the host refused, and the notice they wait out.
    parked: Vec<(String, u64)>,
    /// The sidebar position the user scrolled past, and when.
    scroll: Option<((i64, String), i64)>,
    /// The thread the user opened last.
    focused: Option<String>,
    /// The system marks the link constrained (Low Data Mode).
    constrained: bool,
    /// Until when a slow reply marks the link constrained.
    slow_until: Option<Instant>,
    /// The last head the host announced, for lag reporting.
    announced_head: Option<i64>,
    /// The generation the host announced with the head.
    announced_generation: Option<String>,
}

impl Client {
    pub fn new(cache: Cache, policy: Policy) -> Client {
        Client {
            cache,
            policy,
            notices: 1,
            synced: 0,
            asked: 0,
            parked: Vec::new(),
            scroll: None,
            focused: None,
            constrained: false,
            slow_until: None,
            announced_head: None,
            announced_generation: None,
        }
    }

    /// The system marks the link `constrained`, or no longer does.
    pub fn link_constrained(&mut self, constrained: bool) {
        self.constrained = constrained;
    }

    /// A reply of `bytes` arrived `elapsed` after its call was asked, at
    /// `now`. A large one sets whether the link is slow.
    pub fn measured(&mut self, bytes: usize, elapsed: Duration, now: Instant) {
        if bytes < MEASURED {
            return;
        }
        let rate = bytes as f64 / elapsed.as_secs_f64().max(f64::EPSILON);
        self.slow_until = (rate < SLOW_BYTES_PER_SEC).then(|| now + SLOW_FOR);
    }

    /// How long a slow reply still holds the link back from `now`: when a
    /// pump that ran out of calls should look again, since nothing else
    /// may wake it.
    pub fn slow_for(&self, now: Instant) -> Option<Duration> {
        self.slow_until
            .and_then(|until| until.checked_duration_since(now))
            .filter(|left| !left.is_zero())
    }

    /// Whether the link is constrained or measured slow, so only the
    /// focused thread's turns are fetched.
    fn holds_back(&self) -> bool {
        self.constrained || self.slow_until.is_some_and(|until| Instant::now() < until)
    }

    /// The host may hold newer rows, as after a reconnect: the next call
    /// is a `sync`, even when one already in flight comes back complete.
    pub fn behind(&mut self) {
        self.notices += 1;
    }

    /// The host announced its store generation and the log seq of its
    /// newest row. The next call is a `sync` when the cache is of another
    /// generation or behind `head`; an announcement repeated to a cache
    /// that is current asks nothing. A cache still paging its directory
    /// syncs when that ends.
    pub fn announced(&mut self, generation: &str, head: i64) -> Result<()> {
        self.announced_head = Some(head);
        self.announced_generation = Some(generation.to_owned());
        let meta = self.cache.meta()?;
        if let Some(cursor) = meta.cursor
            && (meta.generation.as_deref() != Some(generation) || cursor < head)
        {
            self.behind();
        }
        Ok(())
    }

    /// Events the cache is behind the host's announced head, or 0 when
    /// caught up or no head was announced yet.
    pub fn lag(&self) -> Result<i64> {
        let Some(head) = self.announced_head else {
            return Ok(0);
        };
        let meta = self.cache.meta()?;
        if let Some(announced) = &self.announced_generation
            && meta.generation.as_deref() != Some(announced.as_str())
        {
            return Ok(head.max(1));
        }
        Ok(meta.cursor.map_or(head, |c| (head - c).max(0)))
    }

    /// The user scrolled past the row at `(position, id)` at `now`: the
    /// directory page after it is fetched, its rows viewed then.
    pub fn scroll(&mut self, after: (i64, String), now: i64) {
        self.scroll = Some((after, now));
    }

    /// The host refused `call`, perhaps for a moment. A thread whose turns
    /// it refused keeps what it holds and waits for the next notice.
    /// A refused `body` fetch stops, keeping any copy held, and the next
    /// call is a `sync`, which brings the row's change if its item moved.
    pub fn refused(&mut self, call: &Call) -> Result<()> {
        if let Call::Body { body, .. } = call {
            let write = self.cache.write()?;
            write.drop_fetch(body)?;
            write.commit()?;
            self.behind();
            return Ok(());
        }
        let threads = match call {
            Call::Turns { thread, .. } => std::slice::from_ref(thread),
            Call::Newest { threads, .. } => threads.as_slice(),
            _ => &[],
        };
        for thread in threads {
            self.parked.push((thread.clone(), self.notices));
        }
        Ok(())
    }

    /// The user opened an item's `part` in a turns row the cache holds. A
    /// copy held shows at once; the part is fetched again from byte 0, held
    /// at `level`, and the fetched copy replaces it.
    pub fn read(&mut self, body: &Body, level: Level) -> Result<()> {
        let write = self.cache.write()?;
        write.want_body(body, level)?;
        write.commit()
    }

    /// The user opened `thread` at `now`: its turns are kept current.
    pub fn open(&mut self, thread: &str, now: i64) -> Result<()> {
        let most = self.policy.wanted;
        let write = self.cache.write()?;
        write.view(thread, now, most)?;
        write.commit()?;
        self.focused = Some(thread.to_owned());
        Ok(())
    }

    /// The call to make next, or `None` when the cache holds what it wants.
    pub fn next_call(&mut self) -> Result<Option<Call>> {
        let meta = self.cache.meta()?;
        let Some(cursor) = meta.cursor else {
            return Ok(Some(Call::Directory {
                limit: match meta.boot_through {
                    None => self.policy.first_page,
                    Some(_) => self.policy.page,
                },
                after: meta.boot_after,
            }));
        };
        if self.synced < self.notices {
            self.asked = self.notices;
            return Ok(Some(Call::Sync {
                generation: meta.generation.unwrap_or_default(),
                after: cursor,
                want: self
                    .cache
                    .wanted()?
                    .into_iter()
                    .map(|thread| thread.id)
                    .collect(),
                limit: self.policy.page,
            }));
        }
        if let Some((after, _)) = &self.scroll {
            return Ok(Some(Call::Directory {
                after: Some(after.clone()),
                limit: self.policy.page,
            }));
        }
        let held_back = self.holds_back();
        let wanted: Vec<_> = self
            .cache
            .wanted()?
            .into_iter()
            .filter(|thread| !self.parked.contains(&(thread.id.clone(), self.notices)))
            .filter(|thread| !held_back || self.focused.as_ref() == Some(&thread.id))
            .collect();
        let unpaged: Vec<String> = wanted
            .iter()
            .filter(|thread| thread.held_from.is_none())
            .map(|thread| thread.id.clone())
            .collect();
        if !unpaged.is_empty() {
            return Ok(Some(Call::Newest {
                threads: unpaged,
                rows: 1,
                limit: self.policy.page,
            }));
        }
        for thread in wanted {
            let Some(from) = thread.held_from else {
                continue;
            };
            if from > 0 && thread.rows < meta.window {
                return Ok(Some(Call::Turns {
                    thread: thread.id,
                    before: Some(from),
                    rows: meta.window - thread.rows,
                    limit: self.policy.page,
                }));
            }
        }
        Ok(self.cache.pending_body()?.map(|(body, offset)| Call::Body {
            body,
            offset,
            limit: self.policy.page,
        }))
    }

    /// Commits the result of `call` (rows, coverage and cursor) in one transaction.
    pub fn reply(&mut self, call: &Call, text: &str) -> Result<()> {
        match call {
            Call::Directory { after, .. } => {
                self.directory(after.as_ref(), wire::parse(call, text)?)
            }
            Call::Sync { .. } => self.sync(Sync::parse(call, text)?),
            Call::Turns { thread, before, .. } => {
                self.turns(thread, *before, wire::parse(call, text)?)
            }
            Call::Newest { threads, .. } => self.newest(threads, wire::parse(call, text)?),
            Call::Body { body, .. } => {
                let chunk: Chunk = wire::parse(call, text)?;
                let write = self.cache.write()?;
                write.body(body, &chunk)?;
                write.commit()
            }
        }
    }

    fn directory(&mut self, after: Option<&(i64, String)>, page: DirectoryPage) -> Result<()> {
        let write = self.cache.write()?;
        let meta = write.meta()?;
        match meta.generation {
            None => write.begin(&page.generation, page.through)?,
            Some(generation) if generation != page.generation => {
                write.wipe()?;
                write.commit()?;
                self.behind();
                return Ok(());
            }
            Some(_) => {}
        }
        for entry in &page.entries {
            write.put(entry)?;
        }
        let scrolled = match &self.scroll {
            Some((asked, now)) if meta.cursor.is_some() && Some(asked) == after => Some(*now),
            _ => None,
        };
        if meta.cursor.is_none() {
            match &page.next {
                Some(next) => write.paged_to(next)?,
                None => write.booted()?,
            }
        } else if let Some(now) = scrolled {
            for entry in &page.entries {
                write.shown(&entry.key, now)?;
            }
        }
        write.commit()?;
        if scrolled.is_some() {
            self.scroll = None;
        }
        Ok(())
    }

    fn sync(&mut self, reply: Sync) -> Result<()> {
        let write = self.cache.write()?;
        let meta = write.meta()?;
        let batch = match reply {
            Sync::Batch(batch) if meta.generation.as_deref() == Some(batch.generation.as_str()) => {
                batch
            }
            _ => {
                write.wipe()?;
                write.commit()?;
                self.behind();
                return Ok(());
            }
        };
        let cursor = meta.cursor.unwrap_or_default();
        ensure!(
            batch.through >= cursor,
            "a sync reply would move the cursor back from {cursor} to {}",
            batch.through
        );
        for entry in &batch.entries {
            write.put(entry)?;
        }
        write.advance(batch.through)?;
        write.partial(batch.more)?;
        if !batch.more {
            write.reconcile()?;
        }
        write.commit()?;
        if !batch.more {
            self.synced = self.asked;
        }
        Ok(())
    }

    fn turns(&mut self, thread: &str, before: Option<i64>, page: TurnsPage) -> Result<()> {
        let write = self.cache.write()?;
        if write.meta()?.generation.as_deref() != Some(page.generation.as_str()) {
            write.wipe()?;
            write.commit()?;
            self.behind();
            return Ok(());
        }
        if write
            .held_from(thread)?
            .is_none_or(|from| before.is_some() && from != before)
        {
            return Ok(());
        }
        write.cover(thread, page.before.unwrap_or(0))?;
        for entry in &page.entries {
            write.put(entry)?;
        }
        write.commit()
    }

    fn newest(&mut self, threads: &[String], page: TurnsPage) -> Result<()> {
        let write = self.cache.write()?;
        if write.meta()?.generation.as_deref() != Some(page.generation.as_str()) {
            write.wipe()?;
            write.commit()?;
            self.behind();
            return Ok(());
        }
        let mut oldest: Vec<(&str, i64)> = Vec::new();
        for entry in &page.entries {
            if let Some(Row::Turn { thread, seq }) = entry.parse()?
                && let Some(at) = threads.iter().find(|id| **id == thread)
            {
                oldest.push((at, seq));
            }
        }
        for thread in threads.iter().filter(|thread| !page.rest.contains(thread)) {
            if write.held_from(thread)? != Some(None) {
                continue;
            }
            let from = oldest
                .iter()
                .filter(|(id, _)| id == thread)
                .map(|(_, seq)| *seq)
                .min();
            write.cover(thread, from.unwrap_or(0))?;
        }
        for entry in &page.entries {
            write.put(entry)?;
        }
        write.commit()
    }
}
