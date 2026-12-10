use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::{app::Core, credentials::Operation, store::Store};

const LOOKUPS: usize = 4;
static REFRESHES: Semaphore = Semaphore::const_new(LOOKUPS);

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
    /// returns their directories: every local workspace, or only `cwd`.
    /// A workspace is due five minutes after its last lookup; the sweep
    /// doubles that for each consecutive failure, up to 64 times.
    pub(crate) fn claim_stale_repos(&mut self, cwd: Option<&str>) -> Result<Vec<String>> {
        let tx = self.conn.write_transaction()?;
        let mut stale = Vec::new();
        {
            let mut query = tx.prepare(
                "SELECT DISTINCT json_extract(body,'$.cwd') FROM threads WHERE json_extract(body,'$.remote') IS NULL AND (?1 IS NULL OR json_extract(body,'$.cwd')=?1)",
            )?;
            let mut due = tx.prepare(
                "SELECT NOT EXISTS(SELECT 1 FROM repo_urls WHERE id=?1 AND julianday(json_extract(body,'$.checkedAt'))>julianday('now',printf('-%d minutes',5*CASE WHEN ?2 THEN 1<<min(coalesce(json_extract(body,'$.failures'),0),6) ELSE 1 END)))",
            )?;
            let mut claim = tx.prepare(
                "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'))) ON CONFLICT(id) DO UPDATE SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            )?;
            let backoff = cwd.is_none();
            let mut rows = query.query([cwd])?;
            while let Some(row) = rows.next()? {
                let cwd: String = row.get(0)?;
                let key = key(&cwd);
                if due.query_row(params![key, backoff], |r| r.get::<_, bool>(0))? {
                    claim.execute([&key])?;
                    stale.push(cwd);
                }
            }
        }
        tx.commit()?;
        Ok(stale)
    }

    pub(crate) fn record_repo_lookups(
        &mut self,
        lookups: &[(String, Result<String>)],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut resolved = tx.prepare(
                "UPDATE repo_urls SET body=json_remove(json_set(body,'$.url',?2,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now')),'$.error','$.failures') WHERE id=?1",
            )?;
            let mut failed = tx.prepare(
                "UPDATE repo_urls SET body=json_set(body,'$.error',?2,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'$.failures',coalesce(json_extract(body,'$.failures'),0)+1) WHERE id=?1",
            )?;
            for (cwd, result) in lookups {
                match result {
                    Ok(url) => resolved.execute(params![key(cwd), url])?,
                    Err(error) => failed.execute(params![key(cwd), format!("{error:#}")])?,
                };
            }
        }
        tx.commit()?;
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
    let (stale, before) = {
        let mut store = core.state.store.lock();
        (store.claim_stale_repos(None)?, store.repo_urls()?)
    };
    if !stale.is_empty() {
        let core = core.clone();
        core.runtime().spawn(async move {
            if let Err(error) = resolve(&core, stale, before).await {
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
    let (stale, before) = {
        let mut store = core.state.store.lock();
        let thread = store.thread(id)?;
        if thread.remote.is_some() {
            return Ok(());
        }
        (
            store.claim_stale_repos(Some(&thread.cwd))?,
            store.repo_urls()?,
        )
    };
    if stale.is_empty() {
        return publish(core, before);
    }
    resolve(core, stale, before).await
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
async fn resolve(core: &Core, cwds: Vec<String>, before: HashMap<String, String>) -> Result<()> {
    let lookups: Vec<_> = futures_util::stream::iter(cwds)
        .map(|cwd| async move {
            let result = lookup(&cwd).await;
            (cwd, result)
        })
        .buffer_unordered(LOOKUPS)
        .collect()
        .await;
    let urls = {
        let mut store = core.state.store.lock();
        store.record_repo_lookups(&lookups)?;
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

async fn lookup(cwd: &str) -> Result<String> {
    ensure!(
        tokio::fs::try_exists(cwd)
            .await
            .with_context(|| format!("Checking workspace directory {cwd}"))?,
        "Workspace directory {cwd} no longer exists"
    );
    let _permit = tokio::time::timeout(Duration::from_secs(30), REFRESHES.acquire())
        .await
        .context("Waiting for a workspace repository refresh slot timed out")??;
    let operation = Operation::new();
    if let Ok(output) =
        crate::workflow::gh(&operation, cwd, &["repo", "view", "--json", "url"]).await
    {
        return parse_github_repo_url(&output);
    }
    lookup_via_git_remote(&operation, cwd).await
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

pub(crate) async fn lookup_via_git_remote(operation: &Operation, cwd: &str) -> Result<String> {
    let origin = crate::git::run_inspect(
        &crate::machine::Machine,
        operation,
        cwd,
        &["remote", "get-url", "origin"],
    )
    .await
    .context("Reading git origin remote")?;
    let cleaned = crate::credentials::repository(&origin)
        .context("Workspace origin remote is not a repository URL")?;
    crate::github_files::repository(&cleaned)
        .context("Workspace origin remote is not on github.com")
}
