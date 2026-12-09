//! The repositories GitHub lists for an owner, so a chat's `name #N` can link
//! a repository the thread never attached a PR from (`src/prLinks.ts`).

use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use parking_lot::Mutex;

use crate::credentials::Operation;

/// How long one owner's list answers repeat calls without asking GitHub.
const FRESH: Duration = Duration::from_secs(60 * 60);

/// The most repositories one call asks for. `gh` stops there without saying
/// so, and a cut list could make a name another owner shares look unique.
pub const LIMIT: usize = 1000;

type Cache = HashMap<String, (Instant, Vec<String>)>;

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

/// `value` as a GitHub owner login. Anything else is refused, so the value
/// never reaches `gh` as an option or a path.
pub fn owner(value: &str) -> Result<&str> {
    let valid = (1..=39).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-');
    if !valid {
        bail!("Not a GitHub owner: {value:?}");
    }
    Ok(value)
}

/// `owner`'s repositories that this account can see, as `owner/name`.
pub async fn list(cwd: &str, owner: &str) -> Result<Vec<String>> {
    let key = owner.to_ascii_lowercase();
    if let Some((read, names)) = CACHE.lock().get(&key)
        && read.elapsed() < FRESH
    {
        return Ok(names.clone());
    }
    // The window turns each name into a github.com URL, so an inherited
    // `GH_HOST` must not answer for another host.
    let output = crate::workflow::gh_at(
        &Operation::new(),
        Some("github.com"),
        cwd,
        &[
            "repo",
            "list",
            owner,
            "--limit",
            &LIMIT.to_string(),
            "--json",
            "nameWithOwner",
            "--jq",
            ".[].nameWithOwner",
        ],
    )
    .await?;
    let names = complete(owner, &output)?;
    CACHE.lock().insert(key, (Instant::now(), names.clone()));
    Ok(names)
}

/// `owner`'s repositories as `list` last read them while that read is fresh,
/// as `owner/name`; `None` otherwise. Never asks GitHub.
pub fn cached(owner: &str) -> Option<Vec<String>> {
    let cache = CACHE.lock();
    let (read, names) = cache.get(&owner.to_ascii_lowercase())?;
    (read.elapsed() < FRESH).then(|| names.clone())
}

/// Holds `names` as `owner`'s list, read now, as `list` would.
#[cfg(test)]
pub fn remember(owner: &str, names: Vec<String>) {
    CACHE
        .lock()
        .insert(owner.to_ascii_lowercase(), (Instant::now(), names));
}

/// The names in `gh`'s output, refused when there are `LIMIT` of them: the
/// owner may have more, so the list may not be complete.
pub fn complete(owner: &str, output: &str) -> Result<Vec<String>> {
    let names: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if names.len() >= LIMIT {
        bail!("{owner} has {LIMIT} or more repositories, too many to list completely");
    }
    Ok(names)
}
