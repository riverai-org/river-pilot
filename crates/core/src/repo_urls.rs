use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::{app::Core, credentials::Operation, store::Store};

const LOOKUPS: usize = 4;
static REFRESHES: Semaphore = Semaphore::const_new(LOOKUPS);

const REPO_REFRESH_MINUTES: i64 = 5;
const REPO_MAX_BACKOFF_SHIFT: u32 = 6;

/// In-memory poll cadence for `repo_urls`, so routine no-op claims and
/// unchanged lookups do not write `checkedAt`-only rows to the replicated
/// `repo_urls` table and its change `log`.
#[derive(Clone, Debug)]
struct RepoPollState {
    checked_at: DateTime<Utc>,
    /// The `$.checkedAt` string persisted in `repo_urls` when `checked_at`
    /// was recorded. If the database row's `$.checkedAt` changes out-of-band
    /// (for example in a test or after another write), the database timestamp
    /// takes precedence.
    db_checked_at: Option<String>,
}

static REPO_POLLS: LazyLock<parking_lot::Mutex<HashMap<(String, String), RepoPollState>>> =
    LazyLock::new(Default::default);

fn repo_backoff(failures: i64, backoff: bool) -> TimeDelta {
    let shift = if backoff {
        failures.clamp(0, i64::from(REPO_MAX_BACKOFF_SHIFT)) as u32
    } else {
        0
    };
    TimeDelta::minutes(REPO_REFRESH_MINUTES * (1_i64 << shift))
}

fn parse_utc(at: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(at)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[derive(Clone, Debug)]
struct StoredRepoRow {
    url: Option<String>,
    remote_url: Option<String>,
    checked_at: Option<String>,
    error: Option<String>,
    failures: Option<i64>,
}

#[cfg(test)]
pub(crate) fn clear_poll_cache_for_host(host: &str) {
    REPO_POLLS.lock().retain(|(h, _), _| h != host);
}

/// How long a `remote_url -> canonical_url` answer from `gh repo view` stays
/// fresh in memory before re-checking GitHub for a repository rename or transfer.
const CANONICAL_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// How long a failed canonicalization attempt backs off per distinct remote URL
/// so offline or unauthenticated hosts do not re-invoke `gh` for every worktree.
const CANONICAL_FAILURE_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug)]
enum CanonicalEntry {
    Resolved { url: String, checked_at: Instant },
    Failed { checked_at: Instant },
}

#[derive(Default)]
pub(crate) struct CanonicalCache {
    entries: parking_lot::Mutex<HashMap<String, CanonicalEntry>>,
    in_flight: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

static CANONICAL_REPOS: LazyLock<CanonicalCache> = LazyLock::new(CanonicalCache::default);

/// Cached repository state read from `repo_urls` before refreshing a workspace,
/// used to preserve an already-canonicalized URL when `gh` is unavailable or
/// paused for low quota.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CachedRepo {
    pub(crate) url: Option<String>,
    pub(crate) remote_url: Option<String>,
}

/// The result of resolving one workspace's GitHub repository URL.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedRepo {
    url: String,
    remote_url: Option<String>,
}

enum Canonical {
    Resolved(String),
    Skipped,
}

impl CanonicalCache {
    fn fresh_entry(&self, remote_url: &str) -> Option<Canonical> {
        let entries = self.entries.lock();
        match entries.get(remote_url)? {
            CanonicalEntry::Resolved { url, checked_at }
                if checked_at.elapsed() < CANONICAL_TTL =>
            {
                Some(Canonical::Resolved(url.clone()))
            }
            CanonicalEntry::Failed { checked_at }
                if checked_at.elapsed() < CANONICAL_FAILURE_TTL =>
            {
                Some(Canonical::Skipped)
            }
            _ => None,
        }
    }

    async fn canonicalize<'a, Q, F, Fut>(
        &self,
        operation: &'a Operation,
        cwd: &'a str,
        remote_url: &str,
        quota_paused: Q,
        gh_view: F,
    ) -> Canonical
    where
        Q: Fn() -> bool,
        F: FnOnce(&'a Operation, &'a str, Option<String>) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        if let Some(cached) = self.fresh_entry(remote_url) {
            return cached;
        }
        let Some(slug) = remote_url.strip_prefix("https://github.com/") else {
            return Canonical::Skipped;
        };
        let lock = {
            let mut in_flight = self.in_flight.lock();
            in_flight
                .entry(remote_url.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let guard = lock.lock().await;
        let outcome = if let Some(cached) = self.fresh_entry(remote_url) {
            cached
        } else if quota_paused() {
            // Do not record a failure when paused so canonicalization resumes
            // as soon as the quota window resets.
            Canonical::Skipped
        } else {
            match gh_view(operation, cwd, Some(slug.to_owned()))
                .await
                .and_then(|output| parse_github_repo_url(&output))
            {
                Ok(canonical) => {
                    self.entries.lock().insert(
                        remote_url.to_owned(),
                        CanonicalEntry::Resolved {
                            url: canonical.clone(),
                            checked_at: Instant::now(),
                        },
                    );
                    Canonical::Resolved(canonical)
                }
                Err(_) => {
                    self.entries.lock().insert(
                        remote_url.to_owned(),
                        CanonicalEntry::Failed {
                            checked_at: Instant::now(),
                        },
                    );
                    Canonical::Skipped
                }
            }
        };
        drop(guard);
        let mut in_flight = self.in_flight.lock();
        if in_flight
            .get(remote_url)
            .is_some_and(|entry| Arc::strong_count(entry) == 2)
        {
            in_flight.remove(remote_url);
        }
        outcome
    }
}

/// The cache row for a workspace. A thread an earlier build ran over ssh
/// keeps that build's `[remote, cwd]` key, so it only ever sees the URL
/// that build resolved on the remote, never a local repository that shares
/// the path.
fn key_for(remote: Option<&str>, cwd: &str) -> String {
    json!([remote, cwd]).to_string()
}

fn key(cwd: &str) -> String {
    key_for(None, cwd)
}

impl Store {
    /// The repository URL of each thread this daemon owns, as it resolved
    /// it. A replica's URL is its owner's to send: the path of a thread on
    /// another host can be a different repository here, or none.
    pub fn repo_urls(&self) -> Result<HashMap<String, String>> {
        let known: HashMap<String, String> = self
            .conn
            .prepare("SELECT id, json_extract(body,'$.url') FROM repo_urls WHERE json_extract(body,'$.url') IS NOT NULL")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut query = self.conn.prepare(
            "SELECT id, json_extract(body,'$.cwd'), json_extract(body,'$.remote') FROM threads WHERE json_extract(body,'$.host')=?1",
        )?;
        let mut rows = query.query([&self.host])?;
        let mut urls = HashMap::new();
        while let Some(row) = rows.next()? {
            let cwd: String = row.get(1)?;
            let remote: Option<String> = row.get(2)?;
            if let Some(url) = known.get(&key_for(remote.as_deref(), &cwd)) {
                urls.insert(row.get(0)?, url.clone());
            }
        }
        Ok(urls)
    }

    /// The host that owns each thread this store holds.
    fn thread_hosts(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .conn
            .prepare("SELECT id, coalesce(json_extract(body,'$.host'),'') FROM threads")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The GitHub repository URL of `id`'s workspace, once resolved.
    pub fn repo_url(&self, id: &str) -> Result<Option<String>> {
        let thread = self.thread(id)?;
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.url') FROM repo_urls WHERE id=?1",
                [key_for(thread.remote.as_deref(), &thread.cwd)],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Marks the workspaces due a repository lookup as checked now and
    /// returns their directories: every local workspace owned by this host, or
    /// only `cwd`. A workspace with a non-retired thread is due five minutes
    /// after its last lookup; the sweep doubles that for each consecutive
    /// failure, up to 64 times. A workspace used only by retired threads stops
    /// periodic re-sweeps once it has a cached URL, while unresolved or
    /// interrupted rows keep retrying with the normal TTL and backoff.
    ///
    /// Poll timestamps for already-known rows are tracked in memory rather than
    /// rewritten to `repo_urls`, keeping routine sweeps out of the replicated
    /// change `log`.
    pub(crate) fn claim_stale_repos(&mut self, cwd: Option<&str>) -> Result<Vec<String>> {
        let now = Utc::now();
        let backoff = cwd.is_none();
        let mut stale = Vec::new();
        let mut new_rows = Vec::new();
        let mut memory_claims = Vec::new();
        {
            let mut query = self.conn.prepare(
                "SELECT json_extract(body,'$.cwd'), \
                 MAX(CASE WHEN coalesce(json_extract(body,'$.placement'),'')!='retired' THEN 1 ELSE 0 END) \
                 FROM threads \
                 WHERE json_extract(body,'$.remote') IS NULL \
                   AND json_extract(body,'$.deleted') IS NOT 1 \
                   AND coalesce(json_extract(body,'$.host'),'') IN ('', ?2) \
                   AND json_extract(body,'$.cwd') IS NOT NULL \
                   AND (?1 IS NULL OR json_extract(body,'$.cwd')=?1) \
                 GROUP BY json_extract(body,'$.cwd')",
            )?;
            let mut lookup_row = self.conn.prepare(
                "SELECT json_extract(body,'$.url'), json_extract(body,'$.checkedAt'), json_extract(body,'$.failures') FROM repo_urls WHERE id=?1",
            )?;
            let polls = REPO_POLLS.lock();
            let mut rows = query.query(params![cwd, &self.host])?;
            while let Some(row) = rows.next()? {
                let cwd: String = row.get(0)?;
                let has_live: i64 = row.get(1)?;
                let key = key(&cwd);
                let existing: Option<(Option<String>, Option<String>, Option<i64>)> = lookup_row
                    .query_row([&key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?;
                let skip_retired = backoff
                    && has_live == 0
                    && existing.as_ref().is_some_and(|(url, _, _)| url.is_some());
                if skip_retired {
                    continue;
                }
                let db_checked_at = existing
                    .as_ref()
                    .and_then(|(_, checked_at, _)| checked_at.clone());
                let failures = existing
                    .as_ref()
                    .and_then(|(_, _, failures)| *failures)
                    .unwrap_or(0);
                let db_dt = db_checked_at.as_deref().and_then(parse_utc);
                let effective = match polls.get(&(self.host.clone(), key.clone())) {
                    Some(entry) if entry.db_checked_at == db_checked_at => {
                        Some(db_dt.map_or(entry.checked_at, |db| db.max(entry.checked_at)))
                    }
                    _ => db_dt,
                };
                let wait = repo_backoff(failures, backoff);
                if effective.is_none_or(|at| now.signed_duration_since(at) >= wait) {
                    if existing.is_none() {
                        new_rows.push(key);
                    } else {
                        memory_claims.push((key, db_checked_at));
                    }
                    stale.push(cwd);
                }
            }
        }
        if !new_rows.is_empty() {
            let now_str = self.now()?;
            let now_dt = parse_utc(&now_str).unwrap_or(now);
            let tx = self.conn.write_transaction()?;
            {
                let mut insert = tx.prepare(
                    "INSERT OR IGNORE INTO repo_urls VALUES(?1,json_object('checkedAt',?2))",
                )?;
                for key in &new_rows {
                    insert.execute(params![key, &now_str])?;
                }
            }
            tx.commit()?;
            let mut polls = REPO_POLLS.lock();
            for key in new_rows {
                polls.insert(
                    (self.host.clone(), key),
                    RepoPollState {
                        checked_at: now_dt,
                        db_checked_at: Some(now_str.clone()),
                    },
                );
            }
        }
        if !memory_claims.is_empty() {
            let mut polls = REPO_POLLS.lock();
            for (key, db_checked_at) in memory_claims {
                polls.insert(
                    (self.host.clone(), key),
                    RepoPollState {
                        checked_at: now,
                        db_checked_at,
                    },
                );
            }
        }
        Ok(stale)
    }

    pub(crate) fn cached_repos(&self, cwds: &[String]) -> Result<HashMap<String, CachedRepo>> {
        let mut query = self.conn.prepare(
            "SELECT json_extract(body,'$.url'), json_extract(body,'$.remoteUrl') FROM repo_urls WHERE id=?1",
        )?;
        let mut out = HashMap::new();
        for cwd in cwds {
            if let Some((url, remote_url)) = query
                .query_row([key(cwd)], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                })
                .optional()?
            {
                out.insert(cwd.clone(), CachedRepo { url, remote_url });
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn record_repo_lookups(
        &mut self,
        lookups: &[(String, Result<String>)],
    ) -> Result<()> {
        let resolved: Vec<(String, Result<ResolvedRepo>)> = lookups
            .iter()
            .map(|(cwd, result)| {
                let mapped = match result {
                    Ok(url) => Ok(ResolvedRepo {
                        url: url.clone(),
                        remote_url: None,
                    }),
                    Err(error) => Err(anyhow::anyhow!("{error:#}")),
                };
                (cwd.clone(), mapped)
            })
            .collect();
        self.record_resolved_lookups(&resolved)
    }

    fn record_resolved_lookups(
        &mut self,
        lookups: &[(String, Result<ResolvedRepo>)],
    ) -> Result<()> {
        if lookups.is_empty() {
            return Ok(());
        }
        enum RepoWrite<'a> {
            Resolved {
                key: String,
                url: &'a str,
                remote_url: Option<&'a str>,
            },
            Failed {
                key: String,
                error: String,
                failures: i64,
            },
        }
        let now_str = self.now()?;
        let now = parse_utc(&now_str).unwrap_or_else(Utc::now);
        let mut writes = Vec::new();
        let mut poll_updates: Vec<(String, Option<String>)> = Vec::with_capacity(lookups.len());
        {
            let mut existing_stmt = self.conn.prepare(
                "SELECT json_extract(body,'$.url'), json_extract(body,'$.remoteUrl'), json_extract(body,'$.checkedAt'), json_extract(body,'$.error'), json_extract(body,'$.failures') FROM repo_urls WHERE id=?1",
            )?;
            for (cwd, result) in lookups {
                let key = key(cwd);
                let existing: Option<StoredRepoRow> = existing_stmt
                    .query_row([&key], |row| {
                        Ok(StoredRepoRow {
                            url: row.get(0)?,
                            remote_url: row.get(1)?,
                            checked_at: row.get(2)?,
                            error: row.get(3)?,
                            failures: row.get(4)?,
                        })
                    })
                    .optional()?;
                match result {
                    Ok(ResolvedRepo { url, remote_url }) => {
                        let unchanged = existing.as_ref().is_some_and(|row| {
                            row.url.as_deref() == Some(url.as_str())
                                && row.remote_url.as_deref() == remote_url.as_deref()
                                && row.error.is_none()
                                && row.failures.is_none()
                                && row.checked_at.is_some()
                        });
                        if unchanged {
                            poll_updates.push((key, existing.and_then(|row| row.checked_at)));
                        } else {
                            poll_updates.push((key.clone(), Some(now_str.clone())));
                            writes.push(RepoWrite::Resolved {
                                key,
                                url: url.as_str(),
                                remote_url: remote_url.as_deref(),
                            });
                        }
                    }
                    Err(error) => {
                        let error_text = format!("{error:#}");
                        let prev_failures =
                            existing.as_ref().and_then(|row| row.failures).unwrap_or(0);
                        let max_failures = i64::from(REPO_MAX_BACKOFF_SHIFT);
                        let max_backoff = repo_backoff(max_failures, true);
                        let db_fresh = existing
                            .as_ref()
                            .and_then(|row| row.checked_at.as_deref())
                            .and_then(parse_utc)
                            .is_some_and(|at| now.signed_duration_since(at) < max_backoff);
                        let unchanged = prev_failures >= max_failures
                            && db_fresh
                            && existing.as_ref().is_some_and(|row| {
                                row.error.as_deref() == Some(error_text.as_str())
                            });
                        if unchanged {
                            poll_updates.push((key, existing.and_then(|row| row.checked_at)));
                        } else {
                            let failures = prev_failures.saturating_add(1).min(max_failures);
                            poll_updates.push((key.clone(), Some(now_str.clone())));
                            writes.push(RepoWrite::Failed {
                                key,
                                error: error_text,
                                failures,
                            });
                        }
                    }
                }
            }
        }
        if !writes.is_empty() {
            let tx = self.conn.write_transaction()?;
            {
                let mut resolved_with_remote = tx.prepare(
                    "INSERT INTO repo_urls VALUES(?1,json_object('url',?2,'remoteUrl',?3,'checkedAt',?4)) \
                     ON CONFLICT(id) DO UPDATE SET body=json_remove(json_set(body,'$.url',?2,'$.remoteUrl',?3,'$.checkedAt',?4),'$.error','$.failures')",
                )?;
                let mut resolved_without_remote = tx.prepare(
                    "INSERT INTO repo_urls VALUES(?1,json_object('url',?2,'checkedAt',?3)) \
                     ON CONFLICT(id) DO UPDATE SET body=json_remove(json_set(body,'$.url',?2,'$.checkedAt',?3),'$.remoteUrl','$.error','$.failures')",
                )?;
                let mut failed = tx.prepare(
                    "INSERT INTO repo_urls VALUES(?1,json_object('error',?2,'checkedAt',?3,'failures',?4)) \
                     ON CONFLICT(id) DO UPDATE SET body=json_set(body,'$.error',?2,'$.checkedAt',?3,'$.failures',?4)",
                )?;
                for write in writes {
                    match write {
                        RepoWrite::Resolved {
                            key,
                            url,
                            remote_url: Some(remote_url),
                        } => {
                            resolved_with_remote
                                .execute(params![key, url, remote_url, &now_str])?;
                        }
                        RepoWrite::Resolved {
                            key,
                            url,
                            remote_url: None,
                        } => {
                            resolved_without_remote.execute(params![key, url, &now_str])?;
                        }
                        RepoWrite::Failed {
                            key,
                            error,
                            failures,
                        } => {
                            failed.execute(params![key, error, &now_str, failures])?;
                        }
                    }
                }
            }
            tx.commit()?;
        }
        let mut polls = REPO_POLLS.lock();
        for (key, db_checked_at) in poll_updates {
            polls.insert(
                (self.host.clone(), key),
                RepoPollState {
                    checked_at: now,
                    db_checked_at,
                },
            );
        }
        Ok(())
    }
}

pub fn schedule(core: &Core, id: &str) {
    let core = core.clone();
    let id = id.to_owned();
    core.runtime().spawn(async move {
        if let Err(error) = refresh(&core, &id).await {
            tracing::warn!(thread = %id, error = format!("{error:#}"), "resolving workspace GitHub repository");
        }
    });
}

/// Starts lookups for every workspace due one; see `claim_stale_repos`.
pub async fn refresh_all(core: &Core) -> Result<()> {
    let (stale, existing, before) = {
        let mut store = core.state.store.lock();
        let stale = store.claim_stale_repos(None)?;
        let existing = store.cached_repos(&stale)?;
        (stale, existing, store.repo_urls()?)
    };
    if !stale.is_empty() {
        let core = core.clone();
        core.runtime().spawn(async move {
            if let Err(error) = resolve(&core, stale, existing, before).await {
                tracing::error!(
                    error = format!("{error:#}"),
                    "recording workspace GitHub repositories"
                );
            }
        });
    }
    Ok(())
}

async fn refresh(core: &Core, id: &str) -> Result<()> {
    let (stale, existing, before) = {
        let mut store = core.state.store.lock();
        let thread = store.thread(id)?;
        if thread.remote.is_some() {
            return Ok(());
        }
        let stale = store.claim_stale_repos(Some(&thread.cwd))?;
        let existing = store.cached_repos(&stale)?;
        (stale, existing, store.repo_urls()?)
    };
    if stale.is_empty() {
        return publish(core, before);
    }
    resolve(core, stale, existing, before).await
}

/// Sends `river-pilot-repo-urls` unless `urls`, this daemon's map, is the one last
/// sent.
///
/// Peers get `urls` alone, the threads this daemon owns, so no copy of a
/// peer's own threads goes back to it; an older peer would lay that copy
/// over its own newer URLs. Windows get `merged` (`to_windows`): a window
/// replaces the map it holds with each one, so this daemon's threads alone
/// would unlink every peer's.
///
/// The phones' copy is read from the store and queued under the same lock,
/// so concurrent refreshes queue their maps in order and the last one a
/// phone receives is the store's latest.
pub(crate) fn publish(core: &Core, urls: HashMap<String, String>) -> Result<()> {
    {
        let mut published = core.state.repo_urls_published.lock();
        if published.as_ref() == Some(&urls) {
            return Ok(());
        }
        core.emit(EVENT, &urls)?;
        *published = Some(urls);
        #[cfg(test)]
        let forward_phones = crate::phones::phone_test_owns(core);
        #[cfg(not(test))]
        let forward_phones = true;
        if forward_phones {
            core.state
                .phone_feed
                .forward_repo_urls(&core.state.reader.lock())?;
        }
    }
    to_windows(core)
}

/// Held by `to_windows` from reading the maps to sending what they make.
static WINDOWS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Sends windows `merged`, as from this host whatever changed: a link that
/// keeps only the newest copy of each event from each host then keeps one
/// map, the newest, and never sends it to a peer. Calls take turns, so a
/// map made before a peer's newer one arrived never goes out after the map
/// made from it.
pub(crate) fn to_windows(core: &Core) -> Result<()> {
    let turn = WINDOWS.lock();
    let reader = core.state.reader.lock();
    core.emit_from(&reader.host, EVENT, merged(core, &reader)?)?;
    drop(turn);
    Ok(())
}

/// The event that carries repository URLs. Of its frames, the one without a
/// `from` is `publish`'s map for peers, which windows never take.
pub(crate) const EVENT: &str = "river-pilot-repo-urls";

/// The repository URL of every thread a window shows, each from the daemon
/// that owns it as `store`'s rows name that owner: this daemon's own, and a
/// linked peer's from the map that peer sent. An older peer's map also holds
/// its lookups for the paths of the threads it holds replicas of and, in a
/// snapshot, copies of every map it merged, which can be stale. A peer's
/// entry counts for a thread that peer owns, or one this store does not
/// hold yet, whose row can arrive after its URL.
pub fn merged(core: &Core, store: &Store) -> Result<Value> {
    let theirs: Vec<(String, Value)> = core
        .state
        .peers
        .all()
        .into_iter()
        .map(|peer| (peer.host.clone(), peer.repo_urls.lock().clone()))
        .collect();
    let owners = store.thread_hosts()?;
    let mut all = serde_json::Map::new();
    for (host, urls) in theirs {
        let Value::Object(urls) = urls else {
            continue;
        };
        all.extend(
            urls.into_iter()
                .filter(|(id, _)| owners.get(id).is_none_or(|owner| *owner == host)),
        );
    }
    all.extend(
        store
            .repo_urls()?
            .into_iter()
            .map(|(id, url)| (id, Value::String(url))),
    );
    Ok(Value::Object(all))
}

/// The repository URL of `id`'s workspace from the host that owns `id`: this
/// daemon's local cache when `id` is local, or the owning peer's advertised
/// map when `id` is a replica. Returns `None` when a peer-owned thread's owner
/// is offline or has not advertised a URL for `id`, never falling back to a
/// local filesystem-path cache lookup.
pub fn for_thread(core: &Core, store: &Store, id: &str) -> Result<Option<String>> {
    let thread = store.thread(id)?;
    if thread.host.is_empty() || thread.host == store.host {
        return store.repo_url(id);
    }
    Ok(core.state.peers.get(&thread.host).and_then(|peer| {
        peer.repo_urls
            .lock()
            .get(id)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    }))
}

/// Looks up each workspace's repository without the store lock, then records
/// every result in one transaction and publishes the URLs once.
async fn resolve(
    core: &Core,
    cwds: Vec<String>,
    existing: HashMap<String, CachedRepo>,
    before: HashMap<String, String>,
) -> Result<()> {
    let lookups: Vec<_> = futures_util::stream::iter(cwds)
        .map(|cwd| {
            let prior = existing.get(&cwd).cloned();
            async move {
                let result = lookup(&cwd, prior.as_ref()).await;
                (cwd, result)
            }
        })
        .buffer_unordered(LOOKUPS)
        .collect()
        .await;
    let urls = {
        let mut store = core.state.store.lock();
        store.record_resolved_lookups(&lookups)?;
        Some(store.repo_urls()?).filter(|urls| *urls != before)
    };
    if let Some(urls) = urls {
        publish(core, urls)?;
    }
    for (cwd, result) in &lookups {
        if let Err(error) = result {
            tracing::debug!(%cwd, error = format!("{error:#}"), "resolving workspace GitHub repository");
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn lookup_for_test(cwd: &str) -> Result<String> {
    lookup(cwd, None).await.map(|resolved| resolved.url)
}

#[cfg(test)]
pub(crate) async fn lookup_with_for_test<Q, F, Fut>(
    cwd: &str,
    existing: Option<&CachedRepo>,
    cache: &CanonicalCache,
    quota_paused: Q,
    gh_view: F,
) -> Result<String>
where
    Q: Fn() -> bool,
    F: FnOnce(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    let operation = Operation::new();
    lookup_with(
        &operation,
        cwd,
        existing,
        cache,
        quota_paused,
        |_, dir, repo| gh_view(dir.to_owned(), repo),
    )
    .await
    .map(|resolved| resolved.url)
}

async fn lookup(cwd: &str, existing: Option<&CachedRepo>) -> Result<ResolvedRepo> {
    let operation = Operation::new();
    lookup_with(
        &operation,
        cwd,
        existing,
        &CANONICAL_REPOS,
        || crate::pr_poller::pollers().quota_paused(),
        |operation, dir, repo| async move {
            match repo {
                Some(slug) => {
                    crate::workflow::gh(operation, dir, &["repo", "view", &slug, "--json", "url"])
                        .await
                }
                None => {
                    crate::workflow::gh(operation, dir, &["repo", "view", "--json", "url"]).await
                }
            }
        },
    )
    .await
}

async fn lookup_with<'a, Q, F, Fut>(
    operation: &'a Operation,
    cwd: &'a str,
    existing: Option<&CachedRepo>,
    cache: &CanonicalCache,
    quota_paused: Q,
    gh_view: F,
) -> Result<ResolvedRepo>
where
    Q: Fn() -> bool,
    F: FnOnce(&'a Operation, &'a str, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    ensure!(
        tokio::fs::try_exists(cwd)
            .await
            .with_context(|| format!("Checking workspace directory {cwd}"))?,
        "Workspace directory {cwd} no longer exists"
    );
    let _permit = tokio::time::timeout(Duration::from_secs(30), REFRESHES.acquire())
        .await
        .context("Waiting for a workspace repository refresh slot timed out")??;
    if let Some(reason) = crate::git::checkout_risky_git_config_reason(Path::new(cwd), false).await
    {
        bail!("{reason}");
    }
    match lookup_via_git_remote(operation, cwd).await {
        Ok(remote_url) => {
            match cache
                .canonicalize(operation, cwd, &remote_url, &quota_paused, gh_view)
                .await
            {
                Canonical::Resolved(url) => Ok(ResolvedRepo {
                    url,
                    remote_url: Some(remote_url),
                }),
                Canonical::Skipped => {
                    // Preserve an already-cached canonical URL (for example after a
                    // repository transfer) unless the workspace's local remote changed.
                    if let Some(cached) = existing
                        && let Some(url) = &cached.url
                        && cached
                            .remote_url
                            .as_deref()
                            .is_none_or(|prev| prev == remote_url)
                    {
                        return Ok(ResolvedRepo {
                            url: url.clone(),
                            remote_url: cached.remote_url.clone(),
                        });
                    }
                    Ok(ResolvedRepo {
                        url: remote_url.clone(),
                        remote_url: Some(remote_url),
                    })
                }
            }
        }
        Err(remote_err) => {
            // Recheck quota right before invoking `gh` (after semaphore wait and git inspection).
            if quota_paused() {
                return Err(remote_err)
                    .context("GitHub GraphQL quota is low; skipped gh repo view fallback");
            }
            let output = gh_view(operation, cwd, None).await.with_context(|| {
                format!("Falling back to gh after local remote lookup failed ({remote_err:#})")
            })?;
            Ok(ResolvedRepo {
                url: parse_github_repo_url(&output)?,
                remote_url: None,
            })
        }
    }
}

fn parse_github_repo_url(output: &str) -> Result<String> {
    let repo: Value =
        serde_json::from_str(output).context("Decoding workspace GitHub repository")?;
    let url = repo["url"]
        .as_str()
        .context("GitHub repository URL missing")?
        .trim_end_matches('/');
    let path = url
        .strip_prefix("https://github.com/")
        .context("Workspace repository is not on github.com")?;
    ensure!(
        path.split('/').count() == 2
            && path.split('/').all(|part| !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))),
        "Invalid GitHub repository URL: {url}"
    );
    Ok(url.to_owned())
}

/// Reads any `remote.<name>.gh-resolved` selection written by `gh repo set-default`.
/// Returns `Ok(None)` when no `gh-resolved` config exists, `Ok(Some(remote))` when
/// exactly one remote is marked `base` (with any other remotes marked `other`), or
/// `Err` when the config uses a form that `gh` must interpret.
async fn gh_default_remote(operation: &Operation, cwd: &str) -> Result<Option<String>> {
    let Ok(raw) = crate::git::run_inspect(
        &crate::machine::Machine,
        operation,
        cwd,
        &[
            "config",
            "--null",
            "--get-regexp",
            r"^remote\..*\.gh-resolved$",
        ],
    )
    .await
    else {
        return Ok(None);
    };
    parse_gh_resolved(&raw)
}

fn parse_gh_resolved(raw: &str) -> Result<Option<String>> {
    let mut entries = HashMap::new();
    for record in raw.split('\0').filter(|entry| !entry.is_empty()) {
        let Some((key, value)) = record.split_once('\n') else {
            bail!("Malformed git gh-resolved entry");
        };
        let Some(remote) = key
            .strip_prefix("remote.")
            .and_then(|rest| rest.strip_suffix(".gh-resolved"))
            .filter(|name| !name.is_empty())
        else {
            bail!("Unexpected git gh-resolved key: {key}");
        };
        entries.insert(remote.to_owned(), value.trim().to_owned());
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let mut base = None;
    for (remote, value) in entries {
        if value == "other" {
            continue;
        }
        if value != "base" {
            bail!("Non-base gh-resolved setting on remote {remote}: {value}");
        }
        if base.replace(remote).is_some() {
            bail!("Multiple remotes marked gh-resolved=base");
        }
    }
    match base {
        Some(remote) => Ok(Some(remote)),
        None => bail!("gh-resolved configured without a base remote"),
    }
}

async fn resolve_remote(operation: &Operation, cwd: &str, remote_name: &str) -> Result<String> {
    let remote = crate::git::run_inspect(
        &crate::machine::Machine,
        operation,
        cwd,
        &["remote", "get-url", "--", remote_name],
    )
    .await
    .with_context(|| format!("Reading git {remote_name} remote"))?;
    let cleaned = crate::credentials::repository(&remote)
        .with_context(|| format!("Workspace {remote_name} remote is not a repository URL"))?;
    crate::github_files::repository(&cleaned)
        .with_context(|| format!("Workspace {remote_name} remote is not on github.com"))
}

pub(crate) async fn lookup_via_git_remote(operation: &Operation, cwd: &str) -> Result<String> {
    if let Some(remote_name) = gh_default_remote(operation, cwd).await? {
        return resolve_remote(operation, cwd, &remote_name).await;
    }
    let remotes_raw =
        crate::git::run_inspect(&crate::machine::Machine, operation, cwd, &["remote"])
            .await
            .context("Listing git remotes")?;
    let remotes: std::collections::HashSet<&str> = remotes_raw
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    for candidate in ["upstream", "github", "origin"] {
        if remotes.contains(candidate) {
            return resolve_remote(operation, cwd, candidate).await;
        }
    }
    bail!("No GitHub git remote found")
}
