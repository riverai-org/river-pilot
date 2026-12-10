use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, sleep_until},
};
use tracing::{debug, warn};

use crate::{
    machine::Machine,
    pr::{self, BATCH, Event, Fetched, Quota, Read, Snapshot},
};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

type FetchFn = dyn Fn(String, Vec<String>) -> BoxFuture<Vec<Read>> + Send + Sync;

type FinishFn = dyn Fn(String, String, Option<Value>) -> BoxFuture<Result<Fetched>> + Send + Sync;

/// Where pollers read up to `BATCH` PRs' first pages at once (`fetch`,
/// answering in order), turn one PR's page, or nothing, into a snapshot
/// (`finish`), and read the GraphQL quota (`quota`). Each takes the
/// directory `gh` runs in first.
pub struct Source {
    pub fetch: Box<FetchFn>,
    pub finish: Box<FinishFn>,
    pub quota: Box<dyn Fn(String) -> BoxFuture<Result<Quota>> + Send + Sync>,
}

impl Source {
    fn gh() -> Self {
        Self {
            fetch: Box::new(|cwd, urls| {
                Box::pin(async move { pr::fetch_batch(&Machine, &cwd, &urls).await })
            }),
            finish: Box::new(|cwd, url, page| {
                Box::pin(async move { pr::finish(&Machine, &cwd, &url, page).await })
            }),
            quota: Box::new(|cwd| Box::pin(async move { pr::quota(&Machine, &cwd).await })),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The interval while the PR changes.
    pub base: Duration,
    /// The longest interval an unchanged PR backs off to.
    pub idle_max: Duration,
    /// The longest interval after failed polls.
    pub error_max: Duration,
    /// The shortest gap a reader's demand for fresh state can force.
    pub min_gap: Duration,
    /// How long a one-shot reader waits for a poll.
    pub read_timeout: Duration,
}

impl Timing {
    fn from_env() -> Self {
        let base = std::env::var("RIVER_PILOT_PR_POLL_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(20));
        Self {
            base,
            idle_max: base * 8,
            error_max: Duration::from_secs(300),
            min_gap: base.min(Duration::from_secs(5)),
            read_timeout: Duration::from_secs(120),
        }
    }

    /// How early a PR joins the batch of a tick, so PRs due close together
    /// share one query.
    fn gather(&self) -> Duration {
        self.base / 4
    }

    /// How long a new PR waits for its first poll, so PRs subscribed
    /// together share one query.
    fn debounce(&self) -> Duration {
        self.min_gap.min(Duration::from_millis(200))
    }
}

/// The latest poll of one PR, published to every subscriber.
#[derive(Clone, Debug)]
pub struct Polled {
    /// The latest snapshot any poll returned.
    pub snapshot: Option<Arc<Snapshot>>,
    /// When the latest poll started.
    pub started: Instant,
    /// When the poll that read `snapshot` started; failed polls leave it.
    pub observed: Option<Instant>,
    /// Why the latest poll failed.
    pub error: Option<String>,
    /// The GraphQL quota the latest read reported.
    pub quota: Option<Quota>,
}

impl Polled {
    /// How old `snapshot` is: the time since the poll that read it started.
    pub fn age(&self, now: Instant) -> Duration {
        self.observed.map_or(Duration::MAX, |observed| {
            now.saturating_duration_since(observed)
        })
    }

    /// Whether `snapshot` came from a poll that started at or after `since`.
    fn observed_since(&self, since: Instant) -> bool {
        self.observed.is_some_and(|observed| observed >= since)
    }

    /// Why readers get a cached snapshot instead of a new poll: the GraphQL
    /// quota is low or exhausted.
    pub fn throttled(&self, now: Instant) -> Option<String> {
        let quota = self.quota.filter(|quota| quota.low(now))?;
        let age = self.snapshot.is_some().then(|| self.age(now).as_secs());
        Some(match age {
            Some(age) => format!("{}, and this state is {age}s old", paused_note(quota, now)),
            None => paused_note(quota, now),
        })
    }
}

fn paused_note(quota: Quota, now: Instant) -> String {
    format!(
        "GitHub GraphQL quota is low ({}); River Pilot paused PR polling until the window resets",
        quota.label(now)
    )
}

/// A snapshot for a one-shot reader, with a note when it is older than asked.
pub struct Current {
    pub snapshot: Arc<Snapshot>,
    pub note: Option<String>,
}

impl Current {
    /// The snapshot, or an error saying how old it is when throttling served
    /// a cached one. Callers that persist a snapshot as newly checked use
    /// this, so stale state never looks fresh.
    pub fn fresh(self) -> Result<Arc<Snapshot>> {
        match self.note {
            Some(note) => Err(anyhow!("{note}")),
            None => Ok(self.snapshot),
        }
    }

    pub fn summary(&self) -> String {
        match &self.note {
            Some(note) => format!("{note}\n{}", self.snapshot.summary(None)),
            None => self.snapshot.summary(None),
        }
    }
}

/// Every PR with a subscriber, read by one ticker task: each tick reads the
/// due PRs together in batched GraphQL queries.
pub struct Pollers {
    source: Arc<Source>,
    timing: Timing,
    shared: Arc<Mutex<Shared>>,
    wake: Arc<Notify>,
}

/// Most recent PR snapshots kept after their last subscriber drops, so
/// one-shot readers (`pr_preview`, `pr_status`, `refresh_prs`) reuse fresh
/// observations instead of hitting GitHub again.
const CACHE_CAP: usize = 512;

#[derive(Clone)]
struct Cached {
    snapshot: Option<Arc<Snapshot>>,
    /// When the poll that read `snapshot` started.
    observed: Option<Instant>,
    /// When the latest settled attempt (success or failure) for this canonical
    /// PR started; older completions never overwrite a newer attempt.
    attempted: Instant,
    /// Set when a poll at or after `observed` failed; cleared on a newer
    /// successful poll or `publish()`. While set, `current()` does not serve
    /// `snapshot` as a fresh (`note: None`) observation.
    error: Option<String>,
}

#[derive(Default)]
struct Shared {
    entries: HashMap<String, Entry>,
    cache: HashMap<String, Cached>,
    ticking: bool,
    quota: Option<Quota>,
    generations: u64,
}

struct Entry {
    /// Distinguishes this entry from an earlier one for the same URL, so a
    /// read started for a dropped entry never settles into its replacement.
    generation: u64,
    cwd: String,
    state: watch::Sender<Option<Arc<Polled>>>,
    snapshot: Option<Arc<Snapshot>>,
    observed: Option<Instant>,
    interval: Duration,
    due: Instant,
    started: Option<Instant>,
    in_flight: bool,
    failures: u32,
    wanted: bool,
}

pub struct Subscription {
    state: watch::Receiver<Option<Arc<Polled>>>,
    url: String,
    shared: Arc<Mutex<Shared>>,
    wake: Arc<Notify>,
}

static POLLERS: LazyLock<Pollers> =
    LazyLock::new(|| Pollers::new(Source::gh(), Timing::from_env()));

/// The process-wide pollers that read PRs with `gh`.
pub fn pollers() -> &'static Pollers {
    &POLLERS
}

impl Pollers {
    pub fn new(source: Source, timing: Timing) -> Self {
        Self {
            source: Arc::new(source),
            timing,
            shared: Arc::default(),
            wake: Arc::new(Notify::new()),
        }
    }

    /// Joins `url`'s poll, run with `gh` in `cwd`. The PR leaves the ticker
    /// once its last subscription drops.
    pub fn subscribe(&self, cwd: &str, url: &str) -> Subscription {
        let mut shared = self.shared.lock();
        let state = match shared.entries.get(url) {
            Some(entry) => entry.state.subscribe(),
            None => {
                let (state, receiver) = watch::channel(None);
                shared.generations += 1;
                let generation = shared.generations;
                shared.entries.insert(
                    url.to_owned(),
                    Entry {
                        generation,
                        cwd: cwd.to_owned(),
                        state,
                        snapshot: None,
                        observed: None,
                        interval: self.timing.base,
                        due: Instant::now() + self.timing.debounce(),
                        started: None,
                        in_flight: false,
                        failures: 0,
                        wanted: false,
                    },
                );
                self.wake.notify_one();
                receiver
            }
        };
        if !shared.ticking {
            shared.ticking = true;
            tokio::spawn(tick(
                self.source.clone(),
                self.timing,
                self.shared.clone(),
                self.wake.clone(),
            ));
        }
        Subscription {
            state,
            url: url.to_owned(),
            shared: self.shared.clone(),
            wake: self.wake.clone(),
        }
    }

    /// Hands every reader of `url` a snapshot the caller read itself, such as
    /// merge_pr's read after merging, so neither a cached snapshot nor a
    /// poll that started before `started` replaces it.
    pub fn publish(&self, url: &str, snapshot: Snapshot, started: Instant) {
        let mut shared = self.shared.lock();
        let quota = shared.quota;
        let snapshot = Arc::new(snapshot);
        cache_insert(&mut shared.cache, url, snapshot.clone(), started);
        let Some(entry) = shared.entries.get_mut(url) else {
            return;
        };
        entry.snapshot = Some(snapshot);
        entry.observed = Some(started);
        entry.state.send_replace(Some(Arc::new(Polled {
            snapshot: entry.snapshot.clone(),
            started,
            observed: entry.observed,
            error: None,
            quota,
        })));
    }

    /// Whether the shared GraphQL quota is currently below its pause floor.
    pub fn quota_paused(&self) -> bool {
        let now = Instant::now();
        self.shared.lock().quota.is_some_and(|quota| quota.low(now))
    }

    /// PRs with a subscriber.
    pub fn len(&self) -> usize {
        self.shared.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A snapshot no older than `max_age`, from the shared poll or retained
    /// cache when one is fresh enough; `Duration::ZERO` forces a new read.
    /// While the GraphQL quota is low, the latest snapshot with a note saying
    /// so.
    pub async fn current(&self, cwd: &str, url: &str, max_age: Duration) -> Result<Current> {
        let asked = Instant::now();
        let key = cache_key(url);
        {
            let shared = self.shared.lock();
            if let Some(cached) = shared.cache.get(&key)
                && let Some(snapshot) = cached.snapshot.as_ref()
                && let Some(observed) = cached.observed
            {
                let snapshot = snapshot_for_url(snapshot, url);
                if cached.error.is_none() && max_age > Duration::ZERO && observed + max_age >= asked
                {
                    return Ok(Current {
                        snapshot,
                        note: None,
                    });
                }
                if let Some(quota) = shared.quota.filter(|quota| quota.low(asked)) {
                    let age = asked.saturating_duration_since(observed).as_secs();
                    return Ok(Current {
                        snapshot,
                        note: Some(format!(
                            "{}, and this state is {age}s old",
                            paused_note(quota, asked)
                        )),
                    });
                }
            }
        }
        self.subscribe(cwd, url)
            .current(max_age, self.timing.read_timeout)
            .await
    }

    /// A snapshot no older than `max_age`, or an error saying how old the
    /// cached one is when throttling or a slow read leaves only that.
    /// Callers that persist a snapshot or act on its check jobs use this.
    pub async fn fresh(&self, cwd: &str, url: &str, max_age: Duration) -> Result<Arc<Snapshot>> {
        self.current(cwd, url, max_age).await?.fresh()
    }

    /// Waits until one of `until` holds or `timeout` passes, and reports the
    /// current state either way. A failed poll never ends the watch: the
    /// poller retries with backoff, and `on_error` and the result report it.
    pub async fn watch(
        &self,
        cwd: &str,
        url: &str,
        until: &[Event],
        timeout: Duration,
        mut on_poll: impl FnMut(&Snapshot),
        mut on_error: impl FnMut(&str),
    ) -> Result<Value> {
        let started = Instant::now();
        let deadline = started + timeout;
        let mut subscription = self.subscribe(cwd, url);
        let first_poll = deadline.max(started + self.timing.read_timeout);
        let (baseline, mut last, mut fresh) = loop {
            let polled = subscription.wait(self.timing.min_gap, first_poll).await;
            if let Some(polled) = &polled
                && let Some(snapshot) = polled.snapshot.clone()
            {
                let fresh = polled.observed_since(started - self.timing.min_gap);
                match &polled.error {
                    Some(error) => on_error(error),
                    None if fresh => on_poll(&snapshot),
                    None => {}
                }
                break (snapshot, Some(polled.clone()), fresh);
            }
            let error = polled
                .and_then(|polled| polled.error.clone())
                .or_else(|| subscription.paused())
                .unwrap_or_else(|| "no poll finished".to_owned());
            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "watching {url}: no PR state before the timeout; last poll: {error}"
                ));
            }
            on_error(&error);
            subscription.changed(deadline).await;
        };
        let mut current = baseline.clone();
        let mut previous = baseline.clone();
        loop {
            let events = if fresh {
                pr::watch_events(&baseline, &previous, &current, until)
            } else {
                Vec::new()
            };
            if !events.is_empty() || Instant::now() >= deadline {
                let now = Instant::now();
                let mut result = json!({
                    "events": events,
                    "timedOut": events.is_empty(),
                    "elapsedSecs": started.elapsed().as_secs(),
                    "summary": current.summary(Some(&baseline)),
                    "pr": current.as_ref(),
                });
                if let Some(polled) = &last {
                    if let Some(error) = &polled.error {
                        result["lastPollError"] = json!(error);
                    }
                    if let Some(note) = polled.throttled(now) {
                        result["throttled"] = json!(note);
                    }
                    if !fresh {
                        result["stale"] = json!(format!(
                            "No PR poll finished during this watch; this state is {}s old and no event was evaluated",
                            polled.age(now).as_secs()
                        ));
                    }
                }
                return Ok(result);
            }
            let Some(polled) = subscription.changed(deadline).await else {
                continue;
            };
            let same_poll = last
                .as_ref()
                .is_some_and(|last| last.started == polled.started);
            if same_poll {
                last = Some(polled);
                continue;
            }
            if let Some(error) = &polled.error {
                on_error(error);
            } else if let Some(snapshot) = &polled.snapshot {
                on_poll(snapshot);
                previous = std::mem::replace(&mut current, snapshot.clone());
                fresh = true;
            }
            last = Some(polled);
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut shared = self.shared.lock();
        if shared
            .entries
            .get(&self.url)
            .is_some_and(|entry| entry.state.receiver_count() <= 1)
        {
            shared.entries.remove(&self.url);
        }
    }
}

impl Subscription {
    /// The next published poll, or `None` at `deadline`.
    async fn changed(&mut self, deadline: Instant) -> Option<Arc<Polled>> {
        tokio::select! {
            changed = self.state.changed() => {
                changed.ok()?;
                self.state.borrow_and_update().clone()
            }
            () = sleep_until(deadline) => None,
        }
    }

    /// The latest poll that started within `max_age`, or the latest poll at
    /// all while the quota pauses polling or once `deadline` passes. During a
    /// pause it returns at once and never waits on a poll.
    async fn wait(&mut self, max_age: Duration, deadline: Instant) -> Option<Arc<Polled>> {
        let asked = Instant::now();
        loop {
            {
                // every publish happens under this lock, so the state read
                // here agrees with the quota and `in_flight` read beside it
                let mut shared = self.shared.lock();
                let latest = self.state.borrow_and_update().clone();
                let now = Instant::now();
                if shared.quota.is_some_and(|quota| quota.low(now)) {
                    return latest;
                }
                if latest
                    .as_ref()
                    .is_some_and(|polled| polled.started + max_age >= asked)
                {
                    return latest;
                }
                if let Some(entry) = shared.entries.get_mut(&self.url) {
                    let answers = entry.in_flight
                        && entry
                            .started
                            .is_some_and(|started| started + max_age >= asked);
                    if !answers {
                        entry.wanted = true;
                    }
                }
            }
            self.wake.notify_one();
            if self.changed(deadline).await.is_none() && Instant::now() >= deadline {
                return self.state.borrow().clone();
            }
        }
    }

    /// Why no poll may start now: the shared GraphQL quota is under its
    /// floor until the window resets.
    fn paused(&self) -> Option<String> {
        let now = Instant::now();
        let quota = self.shared.lock().quota.filter(|quota| quota.low(now))?;
        Some(paused_note(quota, now))
    }

    async fn current(mut self, max_age: Duration, read_timeout: Duration) -> Result<Current> {
        let asked = Instant::now();
        let Some(polled) = self.wait(max_age, asked + read_timeout).await else {
            return Err(match self.paused() {
                Some(note) => anyhow!("{note}; there is no state for this PR yet"),
                None => anyhow!("the PR poller stopped without a result"),
            });
        };
        let now = Instant::now();
        let stale = !polled.observed_since(asked.checked_sub(max_age).unwrap_or(asked));
        let throttled = polled.throttled(now).filter(|_| stale);
        match (&polled.snapshot, &polled.error) {
            (Some(snapshot), _) if throttled.is_some() => Ok(Current {
                snapshot: snapshot.clone(),
                note: throttled,
            }),
            (_, Some(error)) => Err(anyhow!("{error}")),
            (Some(snapshot), None) if stale => Ok(Current {
                snapshot: snapshot.clone(),
                note: Some(format!(
                    "No PR poll finished within {}s; this state is {}s old",
                    read_timeout.as_secs(),
                    polled.age(now).as_secs()
                )),
            }),
            (Some(snapshot), None) => Ok(Current {
                snapshot: snapshot.clone(),
                note: None,
            }),
            (None, None) => Err(anyhow!("the PR poller published no state")),
        }
    }
}

/// One PR a tick polls.
struct Work {
    url: String,
    cwd: String,
    generation: u64,
}

async fn tick(source: Arc<Source>, timing: Timing, shared: Arc<Mutex<Shared>>, wake: Arc<Notify>) {
    loop {
        let (work, next) = due(&shared, timing);
        if work.is_empty() {
            let Some(next) = next else {
                debug!("PR ticker stopped: no subscribers");
                return;
            };
            tokio::select! {
                () = sleep_until(next) => {}
                () = wake.notified() => {}
            }
            continue;
        }
        let started = Instant::now();
        let mut by_cwd: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
        for work in work {
            by_cwd
                .entry(work.cwd)
                .or_default()
                .push((work.url, work.generation));
        }
        for (cwd, urls) in by_cwd {
            for chunk in urls.chunks(BATCH) {
                tokio::spawn(read_batch(
                    source.clone(),
                    timing,
                    shared.clone(),
                    wake.clone(),
                    started,
                    cwd.clone(),
                    chunk.to_vec(),
                ));
            }
        }
    }
}

/// Reads one batch's first pages, then finishes and settles each PR on its
/// own, so a PR with more pages or a slow required-checks lookup holds up
/// nobody else.
async fn read_batch(
    source: Arc<Source>,
    timing: Timing,
    shared: Arc<Mutex<Shared>>,
    wake: Arc<Notify>,
    started: Instant,
    cwd: String,
    prs: Vec<(String, u64)>,
) {
    let urls = prs.iter().map(|(url, _)| url.clone()).collect();
    let answers = (source.fetch)(cwd.clone(), urls).await;
    let refused_quota = if answers
        .iter()
        .any(|answer| matches!(answer, Read::Refused(_)))
    {
        (source.quota)(cwd.clone())
            .await
            .map_err(|error| {
                let error = format!("{error:#}");
                warn!(%error, "reading the GraphQL quota failed");
            })
            .ok()
    } else {
        None
    };
    let reads = prs
        .into_iter()
        .zip(answers)
        .map(|((url, generation), answer)| {
            let (source, shared, wake, cwd) =
                (source.clone(), shared.clone(), wake.clone(), cwd.clone());
            async move {
                let refused = matches!(answer, Read::Refused(_));
                let result = match answer {
                    Read::Page(page) => {
                        (source.finish)(cwd.clone(), url.clone(), Some(*page)).await
                    }
                    Read::Alone => (source.finish)(cwd.clone(), url.clone(), None).await,
                    Read::Refused(error) => Err(anyhow!("{error}")),
                };
                let quota = match &result {
                    Ok(read) => read.quota,
                    Err(_) if refused => refused_quota,
                    Err(error) if pr::rate_limited(&format!("{error:#}")) => (source.quota)(cwd)
                        .await
                        .map_err(|error| {
                            let error = format!("{error:#}");
                            warn!(%error, "reading the GraphQL quota failed");
                        })
                        .ok(),
                    Err(_) => None,
                };
                settle(&shared, timing, started, &url, generation, result, quota);
                wake.notify_one();
            }
        });
    futures_util::future::join_all(reads).await;
}

/// The PRs due this tick, marked started, or else when the next one is due;
/// `None` once no PR has a subscriber.
fn due(shared: &Mutex<Shared>, timing: Timing) -> (Vec<Work>, Option<Instant>) {
    let mut shared = shared.lock();
    shared.entries.retain(|url, entry| {
        let live = entry.state.receiver_count() > 0;
        if !live {
            debug!(%url, "PR poll stopped: no subscribers");
        }
        live
    });
    if shared.entries.is_empty() {
        shared.ticking = false;
        return (Vec::new(), None);
    }
    let now = Instant::now();
    if let Some(quota) = shared.quota.filter(|quota| quota.low(now)) {
        return (Vec::new(), Some(quota.reset + Duration::from_secs(1)));
    }
    let ready_at = |entry: &Entry| {
        let wanted = entry.wanted.then(|| {
            entry
                .started
                .map_or(entry.due, |started| started + timing.min_gap)
        });
        wanted.map_or(entry.due, |wanted| wanted.min(entry.due))
    };
    let next = shared
        .entries
        .values()
        .filter(|entry| !entry.in_flight)
        .map(ready_at)
        .min()
        .unwrap_or(now + timing.idle_max);
    if next > now {
        return (Vec::new(), Some(next));
    }
    let mut work = Vec::new();
    for (url, entry) in &mut shared.entries {
        if entry.in_flight {
            continue;
        }
        let joins = entry.started.is_none() || entry.due <= now + timing.gather();
        if ready_at(entry) > now && !joins {
            continue;
        }
        work.push(Work {
            url: url.clone(),
            cwd: entry.cwd.clone(),
            generation: entry.generation,
        });
        entry.wanted = false;
        entry.started = Some(now);
        entry.in_flight = true;
    }
    (work, None)
}

/// Applies one PR's read, schedules its next poll, and publishes it. A
/// read that started before the PR's latest observation, such as
/// merge_pr's, is dropped.
fn settle(
    shared: &Mutex<Shared>,
    timing: Timing,
    started: Instant,
    url: &str,
    generation: u64,
    result: Result<Fetched>,
    quota: Option<Quota>,
) {
    let mut shared = shared.lock();
    let now = Instant::now();
    let was_low = shared.quota.is_some_and(|known| known.low(now));
    if let Some(quota) = quota
        && shared
            .quota
            .is_none_or(|known| quota.remaining <= known.remaining || now >= known.reset)
    {
        shared.quota = Some(quota);
    }
    let quota = shared.quota;
    if quota.is_some_and(|quota| quota.low(now)) != was_low {
        republish_quota(&mut shared, quota);
    }
    let Some(entry) = shared
        .entries
        .get_mut(url)
        .filter(|entry| entry.generation == generation)
    else {
        return;
    };
    entry.in_flight = false;
    if entry.observed.is_some_and(|observed| observed > started) {
        return;
    }
    let mut cached_snapshot = None;
    let error = match result {
        Ok(read) => {
            let changed = entry.snapshot.as_deref() != Some(&read.snapshot);
            entry.interval = if changed {
                timing.base
            } else {
                (entry.interval * 2).min(timing.idle_max)
            };
            if changed {
                entry.snapshot = Some(Arc::new(read.snapshot));
            }
            entry.observed = Some(started);
            entry.failures = 0;
            cached_snapshot = entry.snapshot.clone();
            None
        }
        Err(error) => {
            entry.failures += 1;
            Some(format!("{error:#}"))
        }
    };
    let delay = match &error {
        None => next_delay(entry.interval, quota, now),
        Some(error) => {
            let backoff = timing
                .base
                .saturating_mul(1 << entry.failures.min(16))
                .min(timing.error_max);
            let delay = if pr::rate_limited(error) {
                backoff.max(next_delay(timing.base, quota, now))
            } else {
                backoff
            };
            warn!(%url, failures = entry.failures, retry_in_secs = delay.as_secs(), %error, "PR poll failed; retrying");
            delay
        }
    };
    entry.due = now + delay;
    entry.state.send_replace(Some(Arc::new(Polled {
        snapshot: entry.snapshot.clone(),
        started,
        observed: entry.observed,
        error: error.clone(),
        quota,
    })));
    if let Some(snapshot) = cached_snapshot {
        cache_insert(&mut shared.cache, url, snapshot, started);
    } else if let Some(error) = error {
        cache_error(&mut shared.cache, url, error, started);
    }
}

/// Canonical cache key for a PR URL so equivalent spellings (such as
/// lowercased decision URLs vs. mixed-case attachment URLs) share retained
/// snapshots and failure invalidation.
fn cache_key(url: &str) -> String {
    crate::needs_human::pr_url(url).unwrap_or_else(|| url.to_ascii_lowercase())
}

/// Returns `snapshot` with `url` preserved as its `url` field so callers that
/// key attachments by `snapshot.url` never see a differently cased ID from a
/// cache hit.
fn snapshot_for_url(snapshot: &Arc<Snapshot>, url: &str) -> Arc<Snapshot> {
    if snapshot.url == url {
        snapshot.clone()
    } else {
        let mut owned = (**snapshot).clone();
        owned.url = url.to_owned();
        Arc::new(owned)
    }
}

fn cache_evict_if_full(cache: &mut HashMap<String, Cached>, key: &str) {
    if cache.len() >= CACHE_CAP
        && !cache.contains_key(key)
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.attempted)
            .map(|(key, _)| key.clone())
    {
        cache.remove(&oldest);
    }
}

fn cache_insert(
    cache: &mut HashMap<String, Cached>,
    url: &str,
    snapshot: Arc<Snapshot>,
    observed: Instant,
) {
    let key = cache_key(url);
    if cache
        .get(&key)
        .is_some_and(|existing| existing.attempted > observed)
    {
        return;
    }
    cache_evict_if_full(cache, &key);
    cache.insert(
        key,
        Cached {
            snapshot: Some(snapshot),
            observed: Some(observed),
            attempted: observed,
            error: None,
        },
    );
}

fn cache_error(cache: &mut HashMap<String, Cached>, url: &str, error: String, started: Instant) {
    let key = cache_key(url);
    if let Some(existing) = cache.get_mut(&key) {
        if existing.attempted > started {
            return;
        }
        existing.attempted = started;
        existing.error = Some(error);
        return;
    }
    cache_evict_if_full(cache, &key);
    cache.insert(
        key,
        Cached {
            snapshot: None,
            observed: None,
            attempted: started,
            error: Some(error),
        },
    );
}

/// Hands every PR's readers the shared quota once it turns low or recovers,
/// including the PR whose read is being settled, since that read may be
/// discarded. A reader waiting on a PR the scheduler now throttles gets its
/// cached state with a note instead of waiting out its timeout.
fn republish_quota(shared: &mut Shared, quota: Option<Quota>) {
    for entry in shared.entries.values() {
        entry.state.send_modify(|polled| {
            if let Some(current) = polled {
                *polled = Some(Arc::new(Polled {
                    quota,
                    ..(**current).clone()
                }));
            }
        });
    }
}

/// How long until the next poll: `interval`, stretched as the hourly GraphQL
/// quota drops below half (2× under 50%, 4× under 33%), or until the window
/// resets once the quota drops below its floor (`Quota::low`, under 20%).
pub fn next_delay(interval: Duration, quota: Option<Quota>, now: Instant) -> Duration {
    let Some(quota) = quota.filter(|quota| now < quota.reset) else {
        return interval;
    };
    if quota.low(now) {
        quota.reset.saturating_duration_since(now) + Duration::from_secs(1)
    } else if quota.remaining * 3 < quota.limit {
        interval.saturating_mul(4)
    } else if quota.remaining * 2 < quota.limit {
        interval.saturating_mul(2)
    } else {
        interval
    }
}
