//! `river_pilot_sync::client::Client` as one object a Swift caller pumps: it
//! asks `next_call`, carries the call to the host, and hands back the
//! result or the refusal. The object keeps the call in flight, so the
//! caller holds no call and decides nothing.

use std::{fmt, path::Path, sync::Arc, time::Instant};

use anyhow::Context;
use parking_lot::Mutex;
use river_pilot_sync::{
    cache::Cache,
    client::{Client, Policy},
    wire::Call,
};

/// Why a call on the cache failed, as one line.
#[derive(Debug, uniffi::Error)]
#[uniffi(flat_error)]
pub enum SyncError {
    Failed(String),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let SyncError::Failed(reason) = self;
        f.write_str(reason)
    }
}

impl std::error::Error for SyncError {}

impl From<anyhow::Error> for SyncError {
    fn from(error: anyhow::Error) -> SyncError {
        SyncError::Failed(format!("{error:#}"))
    }
}

/// How much a cache holds and how much it asks for at a time.
#[derive(uniffi::Record)]
pub struct Limits {
    /// The bytes of rows the cache may hold.
    pub budget_bytes: i64,
    /// The turns kept for each wanted thread.
    pub window_turns: i64,
    /// The most threads whose turns are kept current.
    pub wanted_threads: i64,
    /// The bytes of the first directory page, which renders the top of the list.
    pub first_page_bytes: u32,
    /// The bytes of every other page.
    pub page_bytes: u32,
}

/// A call for the host: its name and its arguments as JSON text.
#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct Request {
    pub call: String,
    pub args: String,
}

/// A row the cache holds: its key, the log seq it is current to, and its body as JSON text.
#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct Row {
    pub key: String,
    pub seq: i64,
    pub body: String,
}

struct State {
    client: Client,
    /// The call in flight and when it was asked, which times its reply.
    in_flight: Option<(Call, Instant)>,
}

/// One host's cache file and what to ask that host next. The file never
/// holds more turns of a thread than `Limits::window_turns`.
#[derive(uniffi::Object)]
pub struct SyncClient {
    state: Mutex<State>,
}

#[uniffi::export]
impl SyncClient {
    /// Opens the cache file at `path` for the host `endpoint`, creating it
    /// or replacing one kept for another host.
    #[uniffi::constructor]
    pub fn new(
        path: String,
        endpoint: String,
        limits: Limits,
    ) -> Result<Arc<SyncClient>, SyncError> {
        let mut cache = Cache::open(
            Path::new(&path),
            &endpoint,
            limits.budget_bytes,
            limits.window_turns,
        )
        .with_context(|| format!("opening the sync cache at {path} for {endpoint}"))?;
        cache
            .cap()
            .with_context(|| format!("capping the turns held in the sync cache at {path}"))?;
        let policy = Policy {
            wanted: limits.wanted_threads,
            first_page: usize::try_from(limits.first_page_bytes)
                .context("the first page's bytes as a size")?,
            page: usize::try_from(limits.page_bytes).context("a page's bytes as a size")?,
        };
        Ok(Arc::new(SyncClient {
            state: Mutex::new(State {
                client: Client::new(cache, policy),
                in_flight: None,
            }),
        }))
    }

    /// The call to make next, or nothing when the cache holds what it
    /// wants. Asking again before a result arrives abandons the call in
    /// flight, as when its result was lost.
    pub fn next_call(&self) -> Result<Option<Request>, SyncError> {
        let mut state = self.state.lock();
        let call = state.client.next_call().context("choosing the next call")?;
        state.in_flight = call.map(|call| (call, Instant::now()));
        let Some((call, _)) = &state.in_flight else {
            return Ok(None);
        };
        Ok(Some(Request {
            call: call.name().to_owned(),
            args: serde_json::to_string(call)
                .with_context(|| format!("encoding the arguments of `{}`", call.name()))?,
        }))
    }

    /// The host's `result`, as JSON text, of the call in flight.
    pub fn reply(&self, result: String) -> Result<(), SyncError> {
        let mut state = self.state.lock();
        let (call, asked) = state
            .in_flight
            .take()
            .context("a result arrived with no call in flight")?;
        let now = Instant::now();
        state.client.measured(result.len(), now - asked, now);
        state
            .client
            .reply(&call, &result)
            .with_context(|| format!("applying the result of `{}`", call.name()))?;
        Ok(())
    }

    /// The host refused the call in flight.
    pub fn refused(&self) -> Result<(), SyncError> {
        let mut state = self.state.lock();
        let (call, _) = state
            .in_flight
            .take()
            .context("a refusal arrived with no call in flight")?;
        state
            .client
            .refused(&call)
            .with_context(|| format!("recording that the host refused `{}`", call.name()))?;
        Ok(())
    }

    /// The host may hold newer rows, as after a reconnect or its head announcement.
    pub fn behind(&self) {
        self.state.lock().client.behind();
    }

    /// The host announced its store generation and the log seq of its
    /// newest row: the next call is a `sync` when the cache is behind it.
    pub fn announced(&self, generation: String, head: i64) -> Result<(), SyncError> {
        self.state
            .lock()
            .client
            .announced(&generation, head)
            .with_context(|| format!("comparing the cache with the announced head {head}"))?;
        Ok(())
    }

    /// Events the cache is behind the host's announced head, or 0 when
    /// caught up or no head was announced yet.
    pub fn lag(&self) -> i64 {
        self.state.lock().client.lag().unwrap_or(0)
    }

    /// The system marks the link `constrained` (Low Data Mode), or no
    /// longer does: while it does, only the thread opened last has its
    /// turns fetched.
    pub fn link_constrained(&self, constrained: bool) {
        self.state.lock().client.link_constrained(constrained);
    }

    /// The seconds a slow reply still holds the link back: a caller with
    /// no call left pumps again after them.
    pub fn slow_for_seconds(&self) -> Option<f64> {
        self.state
            .lock()
            .client
            .slow_for(Instant::now())
            .map(|left| left.as_secs_f64())
    }

    /// The user opened `thread` at `now`: its turns are kept current.
    pub fn open_thread(&self, thread: String, now: i64) -> Result<(), SyncError> {
        self.state
            .lock()
            .client
            .open(&thread, now)
            .with_context(|| format!("marking thread {thread} opened"))?;
        Ok(())
    }

    /// The turns rows held for `thread` as JSON text, oldest first.
    pub fn turns(&self, thread: String) -> Result<Vec<String>, SyncError> {
        Ok(self
            .state
            .lock()
            .client
            .cache
            .turns(&thread)
            .with_context(|| format!("reading the cached turns of thread {thread}"))?)
    }

    /// Sets the bytes of rows the cache may hold and evicts down to it at once.
    pub fn set_budget(&self, budget_bytes: i64) -> Result<(), SyncError> {
        self.state
            .lock()
            .client
            .cache
            .set_budget(budget_bytes)
            .with_context(|| format!("setting the cache's budget to {budget_bytes} bytes"))?;
        Ok(())
    }

    /// Drops every row the cache holds and gives the file's pages back, so
    /// the next call pages the directory again and a `sync` follows it. The
    /// call in flight is dropped: its result is no longer awaited.
    pub fn clear(&self) -> Result<(), SyncError> {
        let mut state = self.state.lock();
        state.in_flight = None;
        state.client.cache.clear().context("clearing the cache")?;
        state.client.behind();
        Ok(())
    }

    /// The rows of `table` the cache holds, in the order a client lists them.
    pub fn rows(&self, table: String) -> Result<Vec<Row>, SyncError> {
        let rows = self
            .state
            .lock()
            .client
            .cache
            .rows(&table)
            .with_context(|| format!("reading the cached rows of `{table}`"))?;
        Ok(rows
            .into_iter()
            .map(|(key, seq, body)| Row { key, seq, body })
            .collect())
    }
}
