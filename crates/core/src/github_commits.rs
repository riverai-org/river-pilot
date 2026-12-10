//! Which SHAs in a chat name commits of a GitHub repository, so the window
//! links a commit a reply names by its SHA (`src/prLinks.ts`) and leaves any
//! other hex word plain.

use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use tracing::debug;

use crate::credentials::Operation;

/// The most SHAs one call resolves; GitHub answers them in one query.
pub const MAX_SHAS: usize = 50;

/// How long GitHub's "no such commit" answers a repeat call: the commit may
/// be pushed later.
const MISSING_FRESH: Duration = Duration::from_secs(10 * 60);

/// Answers kept; a commit never changes, so a found one stays until the
/// cache fills.
const KEPT: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Commit {
    /// The full SHA.
    pub oid: String,
    /// The first line of the commit message.
    pub headline: String,
}

enum Known {
    Found(Commit),
    Missing(Instant),
}

static CACHE: LazyLock<Mutex<HashMap<String, Known>>> = LazyLock::new(Default::default);

/// `value`, `owner/name`, as a GitHub repository. Anything else is refused.
pub fn repository(value: &str) -> Result<(&str, &str)> {
    let Some((owner, name)) = value.split_once('/') else {
        bail!("Not a GitHub repository: {value:?}");
    };
    crate::github_repositories::owner(owner)?;
    let valid = (1..=100).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && name != "."
        && name != "..";
    if !valid {
        bail!("Not a GitHub repository: {value:?}");
    }
    Ok((owner, name))
}

/// `value` as an abbreviated or full commit SHA: 7 to 40 lower-case hex
/// digits. Anything else is refused, so only a SHA reaches GitHub.
pub fn sha(value: &str) -> Result<&str> {
    let valid = (7..=40).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid {
        bail!("Not a commit SHA: {value:?}");
    }
    Ok(value)
}

/// The commits of `repository` that `shas` name, each `None` when GitHub
/// has no commit by that SHA or the SHA is ambiguous.
pub async fn resolve(
    cwd: &str,
    repository: &str,
    shas: &[String],
) -> Result<HashMap<String, Option<Commit>>> {
    let (owner, name) = self::repository(repository)?;
    if shas.len() > MAX_SHAS {
        bail!("At most {MAX_SHAS} SHAs per call, not {}", shas.len());
    }
    let shas = shas
        .iter()
        .map(|value| sha(value))
        .collect::<Result<Vec<_>>>()?;
    let key = |sha: &str| format!("{}/{} {sha}", owner, name).to_ascii_lowercase();
    let mut answers = HashMap::new();
    let mut wanted = Vec::new();
    {
        let cache = CACHE.lock();
        for sha in shas {
            match cache.get(&key(sha)) {
                Some(Known::Found(commit)) => {
                    answers.insert(sha.to_owned(), Some(commit.clone()));
                }
                Some(Known::Missing(at)) if at.elapsed() < MISSING_FRESH => {
                    answers.insert(sha.to_owned(), None);
                }
                _ if !wanted.contains(&sha) => wanted.push(sha),
                _ => {}
            }
        }
    }
    if wanted.is_empty() {
        return Ok(answers);
    }
    if crate::pr_poller::pollers().quota_paused() {
        bail!(
            "GitHub GraphQL quota is low; River Pilot paused commit lookups until the window resets"
        );
    }
    let mut args = vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "-f".to_owned(),
        format!("query={}", query(wanted.len())),
        "-f".to_owned(),
        format!("owner={owner}"),
        "-f".to_owned(),
        format!("name={name}"),
    ];
    for (index, sha) in wanted.iter().enumerate() {
        args.extend(["-f".to_owned(), format!("c{index}={sha}")]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // The window links each SHA on github.com, so an inherited `GH_HOST`
    // must not answer for another host.
    let found =
        match crate::workflow::gh_at(&Operation::new(), Some("github.com"), cwd, &args).await {
            Ok(output) => commits(&output, &wanted)?,
            Err(error) if crate::workflow::command_says(&error, is_missing_repository) => {
                debug!(
                    repository,
                    error = format!("{error:#}"),
                    "GitHub repository not found during commit lookup"
                );
                vec![None; wanted.len()]
            }
            Err(error) => return Err(error),
        };
    let mut cache = CACHE.lock();
    if cache.len() + wanted.len() > KEPT {
        cache.clear();
    }
    for (sha, commit) in wanted.into_iter().zip(found) {
        cache.insert(
            key(sha),
            match &commit {
                Some(commit) => Known::Found(commit.clone()),
                None => Known::Missing(Instant::now()),
            },
        );
        answers.insert(sha.to_owned(), commit);
    }
    Ok(answers)
}

/// A GraphQL query that looks up `count` revisions, `$c0` and on, in one
/// repository.
pub fn query(count: usize) -> String {
    let variables: String = (0..count).map(|i| format!(",$c{i}:String!")).collect();
    let objects: String = (0..count)
        .map(|i| format!(" c{i}:object(expression:$c{i}){{...on Commit{{oid messageHeadline}}}}"))
        .collect();
    format!(
        "query($owner:String!,$name:String!{variables}){{repository(owner:$owner,name:$name){{{objects}}}}}"
    )
}

/// Whether `gh`'s output reports an unknown GitHub repository.
pub(crate) fn is_missing_repository(said: &str) -> bool {
    said.contains("Could not resolve to a Repository")
}

/// The commit each of `shas` names in GitHub's answer to `query`. A
/// revision that is no commit, or one whose SHA does not start with the
/// one asked for, such as a branch named like a SHA, names none.
pub fn commits(output: &str, shas: &[&str]) -> Result<Vec<Option<Commit>>> {
    let answer: Value = serde_json::from_str(output).context("GitHub's commit lookup")?;
    let Some(repository) = answer.get("data").and_then(|data| data.get("repository")) else {
        bail!("GitHub's commit lookup returned no repository");
    };
    if repository.is_null() {
        let only_not_found = answer
            .get("errors")
            .and_then(Value::as_array)
            .is_none_or(|errors| {
                errors
                    .iter()
                    .all(|error| error.get("type").and_then(Value::as_str) == Some("NOT_FOUND"))
            });
        if only_not_found {
            debug!("GitHub's commit lookup returned null repository");
            return Ok(vec![None; shas.len()]);
        }
        bail!("GitHub's commit lookup returned no repository");
    }
    if !repository.is_object() {
        bail!("GitHub's commit lookup returned no repository");
    }
    Ok(shas
        .iter()
        .enumerate()
        .map(|(index, sha)| {
            let object = &repository[format!("c{index}")];
            let oid = object["oid"].as_str()?;
            oid.starts_with(sha).then(|| Commit {
                oid: oid.to_owned(),
                headline: object["messageHeadline"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect())
}
