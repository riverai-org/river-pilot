use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use tracing::warn;

use crate::{credentials::Operation, machine::Machine, workflow::gh_on};

/// Every field River Pilot reads from a pull request. `reviewThreads` pages by 10
/// because GitHub charges one request per thread for its nested comments,
/// which keeps a batch of six PRs within one point.
const PR_FIELDS: &str = "fragment pr on PullRequest{id url title body number state isDraft headRefName headRefOid baseRefName reviewDecision mergeable mergeStateStatus isMergeQueueEnabled mergedAt closedAt additions deletions changedFiles commits(last:1) @include(if:$includeChecks){nodes{commit{statusCheckRollup{contexts(first:100,after:$checksAfter){pageInfo{hasNextPage endCursor} nodes{__typename ... on StatusContext{context state targetUrl createdAt description} ... on CheckRun{name checkSuite{workflowRun{workflow{name}}} status conclusion startedAt completedAt detailsUrl}}}}}}} autoMergeRequest{enabledAt enabledBy{login} mergeMethod} mergeQueueEntry{state position enqueuedAt} timelineItems(last:1,itemTypes:[ADDED_TO_MERGE_QUEUE_EVENT,REMOVED_FROM_MERGE_QUEUE_EVENT]){nodes{__typename ... on RemovedFromMergeQueueEvent{reason createdAt}}} reviews(last:50){nodes{author{login} state submittedAt commit{oid}}} comments(first:100,after:$commentsAfter) @include(if:$includeComments){pageInfo{hasNextPage endCursor} nodes{author{login} body createdAt lastEditedAt url}} reviewThreads(first:10,after:$after) @include(if:$includeThreads){pageInfo{hasNextPage endCursor} nodes{isResolved isOutdated path line comments(last:50){nodes{author{login} body createdAt lastEditedAt url}}}}}";

const PR_VARIABLES: &str = "$after:String,$commentsAfter:String,$checksAfter:String,$includeThreads:Boolean!,$includeComments:Boolean!,$includeChecks:Boolean!";

const RATE_LIMIT_FIELDS: &str = "rateLimit{remaining limit resetAt}";

static PR_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "query($owner:String!,$name:String!,$number:Int!,{PR_VARIABLES}){{{RATE_LIMIT_FIELDS} repository(owner:$owner,name:$name){{pullRequest(number:$number){{...pr}}}}}} {PR_FIELDS}"
    )
});

/// Pull requests one batched query reads.
pub const BATCH: usize = 6;

/// One query for `count` pull requests, aliased `p0`, `p1`, …, with owner,
/// name, and number variables `o0`, `n0`, `k0`, ….
fn batch_query(count: usize) -> String {
    let variables: String = (0..count)
        .map(|i| format!(",$o{i}:String!,$n{i}:String!,$k{i}:Int!"))
        .collect();
    let fields: String = (0..count)
        .map(|i| {
            format!(
                " p{i}:repository(owner:$o{i},name:$n{i}){{pullRequest(number:$k{i}){{...pr}}}}"
            )
        })
        .collect();
    format!("query({PR_VARIABLES}{variables}){{{RATE_LIMIT_FIELDS}{fields}}} {PR_FIELDS}")
}

const RATE_LIMIT_QUERY: &str = "query{rateLimit{remaining limit resetAt}}";

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// Every check has finished (pass or fail).
    ChecksSettled,
    /// Every check that branch protection or rulesets require has finished
    /// (pass or fail), ignoring advisory checks. With no required checks,
    /// every check counts.
    RequiredChecksSettled,
    /// At least one check has failed.
    CheckFailed,
    /// A review was submitted, the review decision changed, or an automated
    /// in-place review comment reached a new verdict.
    ReviewChanged,
    /// An issue or review-thread comment was added or edited.
    NewComments,
    /// `mergeable`, the merge state, or merge-queue membership changed.
    MergeableChanged,
    /// The open PR has merge conflicts with its base branch. Wanted, it holds
    /// while the PR conflicts; unwanted, a watch still reports the PR turning
    /// conflicting between two polls (`watch_events`).
    Conflict,
    /// Someone pushed: the head commit changed.
    HeadMoved,
    /// The PR was merged or closed, or the merge queue removed it without merging.
    Closed,
}

impl Event {
    pub const ALL: [Event; 9] = [
        Event::ChecksSettled,
        Event::RequiredChecksSettled,
        Event::CheckFailed,
        Event::ReviewChanged,
        Event::NewComments,
        Event::MergeableChanged,
        Event::Conflict,
        Event::HeadMoved,
        Event::Closed,
    ];
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    Passed,
    Failed,
    Pending,
    Skipped,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub link: String,
    pub required: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub author: String,
    pub state: String,
    pub commit: String,
    pub at: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub author: String,
    pub body: String,
    pub at: String,
    pub last_edited_at: Option<String>,
    pub url: String,
}

impl Comment {
    fn change_marker(&self, seen: &HashMap<&str, &Comment>) -> &'static str {
        match seen.get(self.url.as_str()) {
            None => " [new]",
            Some(before)
                if self.body != before.body || self.last_edited_at != before.last_edited_at =>
            {
                " [edited]"
            }
            Some(_) => "",
        }
    }
}

/// Verdict of an automated in-place review comment (such as a sticky CI review
/// bot comment), parsed by a registered [`crate::modules::ExtensionModule`].
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Lgtm,
    Blocking,
    Pending,
    FailedRun,
}

impl ReviewVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lgtm => "lgtm",
            Self::Blocking => "blocking",
            Self::Pending => "pending",
            Self::FailedRun => "failed_run",
        }
    }

    /// Whether this verdict blocks merging until addressed or re-run.
    pub fn is_blocking(self) -> bool {
        matches!(self, Self::Blocking | Self::FailedRun)
    }
}

/// Summary of an automated in-place review comment parsed from a PR's issue
/// comments.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommentReview {
    /// Display name of the automated reviewer (e.g. `"CI review"`).
    pub label: String,
    pub reviewed_head: Option<String>,
    pub verdict: ReviewVerdict,
    pub open_count: usize,
}

impl CommentReview {
    /// Whether `reviewed_head` matches `head` (prefix match for short SHAs).
    pub fn reviewed_head_is_current(&self, head: &str) -> bool {
        !head.is_empty()
            && self
                .reviewed_head
                .as_ref()
                .is_some_and(|sha| !sha.is_empty() && head.starts_with(sha))
    }
}

/// The PR's place in GitHub's merge queue.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MergeQueue {
    /// In the queue: GitHub merges it once the queue's checks pass, so it does
    /// not await the user.
    Queued {
        position: Option<u64>,
        entry_state: String,
        enqueued_at: String,
    },
    /// The queue removed the open PR without merging it, for `reason`.
    Ejected { reason: String, at: String },
}

impl MergeQueue {
    /// The queue state of a PR in `state`, from the review-detail query's
    /// `mergeQueueEntry` and latest merge-queue timeline event. A removal
    /// with reason `merged` is no queue state: GitHub can report it before
    /// `state` turns `MERGED`.
    pub fn parse(state: &str, detail: &Value) -> Option<Self> {
        let entry = &detail["mergeQueueEntry"];
        if entry.is_object() {
            return Some(Self::Queued {
                position: entry["position"].as_u64(),
                entry_state: text(&entry["state"]),
                enqueued_at: text(&entry["enqueuedAt"]),
            });
        }
        let last = detail["timelineItems"]["nodes"].as_array()?.last()?;
        (state == "OPEN"
            && last["__typename"] == "RemovedFromMergeQueueEvent"
            && !text(&last["reason"]).eq_ignore_ascii_case("merged"))
        .then(|| Self::Ejected {
            reason: text(&last["reason"]),
            at: text(&last["createdAt"]),
        })
    }

    /// `queued to merge (position 2)` or `removed from merge queue (merge conflict)`.
    pub fn label(&self) -> String {
        match self {
            Self::Queued {
                position: Some(position),
                ..
            } => format!("queued to merge (position {position})"),
            Self::Queued { position: None, .. } => "queued to merge".to_owned(),
            Self::Ejected { reason, .. } if reason.is_empty() => {
                "removed from merge queue".to_owned()
            }
            Self::Ejected { reason, .. } => {
                format!("removed from merge queue ({})", reason.replace('_', " "))
            }
        }
    }
}

/// GitHub auto-merge armed on the PR: GitHub merges it, or adds it to the
/// merge queue, once its required checks and reviews pass.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoMerge {
    pub enabled_at: String,
    pub enabled_by: String,
    pub merge_method: String,
}

impl AutoMerge {
    fn parse(detail: &Value) -> Option<Self> {
        let request = &detail["autoMergeRequest"];
        request.is_object().then(|| Self {
            enabled_at: text(&request["enabledAt"]),
            enabled_by: text(&request["enabledBy"]["login"]),
            merge_method: text(&request["mergeMethod"]),
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub path: String,
    pub line: Option<u64>,
    pub resolved: bool,
    pub outdated: bool,
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub url: String,
    /// GitHub's node id for the pull request, which its mutations take.
    #[serde(skip)]
    pub node_id: String,
    pub number: u64,
    pub title: String,
    /// Pull request description in GitHub Markdown; absent from responses predating body fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub state: String,
    pub draft: bool,
    pub head_branch: String,
    pub head: String,
    pub base: String,
    pub mergeable: String,
    pub merge_state: String,
    pub merge_queue: Option<MergeQueue>,
    /// The base branch merges through a merge queue, which brings a PR
    /// up to date itself.
    pub merge_queue_enabled: bool,
    pub auto_merge: Option<AutoMerge>,
    pub review_decision: String,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    /// Line additions in the PR diff; absent from responses predating diffstat fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    /// Line deletions in the PR diff; absent from responses predating diffstat fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    /// Number of files changed in the PR diff; absent from responses predating diffstat fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<u64>,
    pub checks: Vec<Check>,
    /// Required checks that have not reported on the head commit yet.
    pub expected_checks: Vec<String>,
    pub reviews: Vec<Review>,
    pub comments: Vec<Comment>,
    pub threads: Vec<Thread>,
    /// Automated in-place review comment verdict parsed by a registered
    /// extension module, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_review: Option<CommentReview>,
    /// Whether `comment_review.reviewed_head` matches `head`.
    #[serde(default)]
    pub reviewed_head_is_current: bool,
}

pub struct Repo {
    pub owner: String,
    pub name: String,
    pub number: u64,
}

pub fn parse_url(url: &str) -> Result<Repo> {
    let rest = url
        .strip_prefix("https://github.com/")
        .context("Use the full HTTPS pull request URL")?;
    let mut parts = rest.split('/');
    let (Some(owner), Some(name), Some("pull"), Some(number)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("Use the full HTTPS pull request URL");
    };
    Ok(Repo {
        owner: owner.to_owned(),
        name: name.to_owned(),
        number: number.parse().context("PR number in URL")?,
    })
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn comments(nodes: &Value) -> Vec<Comment> {
    nodes["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|node| Comment {
            author: text(&node["author"]["login"]),
            body: text(&node["body"]),
            at: text(&node["createdAt"]),
            last_edited_at: node["lastEditedAt"].as_str().map(str::to_owned),
            url: text(&node["url"]),
        })
        .collect()
}

pub fn classify(check: &Value) -> Check {
    let conclusion = check["conclusion"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(check["state"].as_str())
        .unwrap_or("PENDING");
    let state = match conclusion {
        "SUCCESS" => CheckState::Passed,
        "NEUTRAL" | "SKIPPED" => CheckState::Skipped,
        "CANCELLED" => CheckState::Cancelled,
        "FAILURE" | "ERROR" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => {
            CheckState::Failed
        }
        _ => CheckState::Pending,
    };
    let name = context(check);
    let workflow = check["workflowName"].as_str().unwrap_or_default();
    Check {
        name: if workflow.is_empty() || workflow == name {
            name.to_owned()
        } else {
            format!("{workflow} / {name}")
        },
        state,
        link: check["detailsUrl"]
            .as_str()
            .or(check["targetUrl"].as_str())
            .unwrap_or_default()
            .to_owned(),
        required: false,
    }
}

/// The name branch protection and rulesets match a check by: a check run's
/// job name or a commit status's context.
fn context(check: &Value) -> &str {
    check["name"]
        .as_str()
        .or(check["context"].as_str())
        .unwrap_or("check")
}

type RequiredChecksCache = HashMap<String, (Instant, Vec<String>)>;

static REQUIRED_CHECKS: LazyLock<Mutex<RequiredChecksCache>> = LazyLock::new(Default::default);

const REQUIRED_CHECKS_TTL: Duration = Duration::from_secs(300);

/// The status-check contexts that branch protection and rulesets require on
/// `base`, cached per repository and branch for five minutes.
pub async fn required_checks(
    machine: &Machine,
    cwd: &str,
    repo: &Repo,
    base: &str,
) -> Result<Vec<String>> {
    let key = format!("{}/{}:{base}", repo.owner, repo.name);
    if let Some((at, checks)) = REQUIRED_CHECKS.lock().get(&key)
        && at.elapsed() < REQUIRED_CHECKS_TTL
    {
        return Ok(checks.clone());
    }
    let path = format!("repos/{}/{}", repo.owner, repo.name);
    let base = branch_path(base);
    // One operation: both reads share one reading.
    let operation = Operation::new();
    let rules = gh_on(
        machine,
        &operation,
        cwd,
        &["api", &format!("{path}/rules/branches/{base}")],
    )
    .await
    .with_context(|| format!("reading the rulesets for {key}"))?;
    let branch = gh_on(
        machine,
        &operation,
        cwd,
        &["api", &format!("{path}/branches/{base}")],
    )
    .await
    .with_context(|| format!("reading the branch protection for {key}"))?;
    let checks = required_contexts(
        &serde_json::from_str(&rules).with_context(|| format!("decoding rulesets for {key}"))?,
        &serde_json::from_str(&branch).with_context(|| format!("decoding branch {key}"))?,
    );
    REQUIRED_CHECKS
        .lock()
        .insert(key, (Instant::now(), checks.clone()));
    Ok(checks)
}

/// `branch` percent-encoded for a REST path, keeping the `/` separators
/// GitHub accepts in branch paths.
pub fn branch_path(branch: &str) -> String {
    branch
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Required contexts from `GET /repos/{repo}/rules/branches/{base}` and the
/// branch protection in `GET /repos/{repo}/branches/{base}`.
pub fn required_contexts(rules: &Value, branch: &Value) -> Vec<String> {
    let from_rules = rules
        .as_array()
        .into_iter()
        .flatten()
        .filter(|rule| rule["type"] == "required_status_checks")
        .flat_map(|rule| {
            rule["parameters"]["required_status_checks"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .map(|check| &check["context"]);
    let from_protection = branch["protection"]["required_status_checks"]["contexts"]
        .as_array()
        .into_iter()
        .flatten();
    from_rules
        .chain(from_protection)
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// GitHub's GraphQL quota after a request, read from its `rateLimit` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    pub remaining: u64,
    pub limit: u64,
    pub reset: Instant,
}

impl Quota {
    /// The quota in a response's `data.rateLimit`, with `resetAt` measured
    /// from `now`.
    pub fn parse(rate: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<Self> {
        let reset_at = chrono::DateTime::parse_from_rfc3339(rate["resetAt"].as_str()?).ok()?;
        let resets_in = (reset_at.with_timezone(&chrono::Utc) - now)
            .to_std()
            .unwrap_or_default();
        Some(Self {
            remaining: rate["remaining"].as_u64()?,
            limit: rate["limit"].as_u64()?,
            reset: Instant::now() + resets_in,
        })
    }

    /// Under a fifth of the hourly points left before the window resets.
    pub fn low(&self, now: Instant) -> bool {
        now < self.reset && self.remaining * 5 < self.limit
    }

    pub fn label(&self, now: Instant) -> String {
        format!(
            "{}/{} GraphQL points left, resetting in {}s",
            self.remaining,
            self.limit,
            self.reset.saturating_duration_since(now).as_secs()
        )
    }
}

/// A snapshot and the GraphQL quota left after reading it.
#[derive(Clone, Debug)]
pub struct Fetched {
    pub snapshot: Snapshot,
    pub quota: Option<Quota>,
}

/// The current state of a pull request from one GraphQL query per page: the
/// PR, its checks, merge-queue state, reviews, every issue comment, and every
/// review thread with its latest comments. Prefer `pr_poller`, which shares
/// one poll among every reader of the same PR.
pub async fn fetch(machine: &Machine, cwd: &str, url: &str) -> Result<Fetched> {
    finish(machine, cwd, url, None).await
}

/// `fetch`, starting from `first` when a batched query already read the
/// first page.
pub async fn finish(
    machine: &Machine,
    cwd: &str,
    url: &str,
    mut first: Option<Value>,
) -> Result<Fetched> {
    let repo = parse_url(url)?;
    let pages = detail_pages(|cursors| {
        let repo = &repo;
        let read = if cursors.is_none() {
            first.take()
        } else {
            None
        };
        async move {
            if let Some(page) = read {
                return Ok(page);
            }
            let first = cursors.is_none();
            let include = |cursor: Option<&String>| first || cursor.is_some();
            let cursors = cursors.unwrap_or_default();
            let mut args = vec![
                "api".to_owned(),
                "graphql".to_owned(),
                "-f".to_owned(),
                format!("query={}", *PR_QUERY),
                "-F".to_owned(),
                format!("owner={}", repo.owner),
                "-F".to_owned(),
                format!("name={}", repo.name),
                "-F".to_owned(),
                format!("number={}", repo.number),
                "-F".to_owned(),
                format!("includeThreads={}", include(cursors.threads.as_ref())),
                "-F".to_owned(),
                format!("includeComments={}", include(cursors.comments.as_ref())),
                "-F".to_owned(),
                format!("includeChecks={}", include(cursors.checks.as_ref())),
            ];
            for (name, cursor) in [
                ("after", &cursors.threads),
                ("commentsAfter", &cursors.comments),
                ("checksAfter", &cursors.checks),
            ] {
                if let Some(cursor) = cursor {
                    args.extend(["-f".to_owned(), format!("{name}={cursor}")]);
                }
            }
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let page = gh_on(machine, &Operation::new(), cwd, &args).await?;
            serde_json::from_str(&page).context("decoding the PR query")
        }
    })
    .await?;
    same_head(&pages)?;
    let view =
        view_from(&pages).with_context(|| format!("GitHub returned no pull request for {url}"))?;
    let required = if view["state"] == "OPEN" {
        required_checks(
            machine,
            cwd,
            &repo,
            view["baseRefName"].as_str().unwrap_or_default(),
        )
        .await?
    } else {
        Vec::new()
    };
    let now = chrono::Utc::now();
    let quota = pages
        .last()
        .and_then(|page| Quota::parse(&page["data"]["rateLimit"], now));
    Ok(Fetched {
        snapshot: from_responses(url, repo.number, &view, &pages, &required),
        quota,
    })
}

/// The GraphQL quota left, from a query that costs no points.
pub async fn quota(machine: &Machine, cwd: &str) -> Result<Quota> {
    let response = gh_on(
        machine,
        &Operation::new(),
        cwd,
        &["api", "graphql", "-f", &format!("query={RATE_LIMIT_QUERY}")],
    )
    .await
    .context("reading the GraphQL quota")?;
    let response: Value = serde_json::from_str(&response).context("decoding the GraphQL quota")?;
    Quota::parse(&response["data"]["rateLimit"], chrono::Utc::now())
        .with_context(|| format!("GitHub returned no rateLimit: {response}"))
}

/// One PR's answer from `fetch_batch`.
pub enum Read {
    /// The first page from the batched query; `finish` turns it into a
    /// snapshot, following any remaining pages on its own.
    Page(Box<Value>),
    /// The batch failed; read the PR alone with `fetch`.
    Alone,
    /// GitHub refused the batch for the rate limit.
    Refused(String),
}

/// Reads `urls`, at most `BATCH` of them, with one aliased query, and
/// answers in `urls` order. Every PR in a successful batch keeps its first
/// page (`Read::Page`) so `finish` only fetches subsequent pages if any
/// connection has more. Every PR of a batch that failed for any reason but
/// the rate limit is `Read::Alone`.
pub async fn fetch_batch(machine: &Machine, cwd: &str, urls: &[String]) -> Vec<Read> {
    let response = match batch_response(machine, cwd, urls).await {
        Ok(response) => response,
        Err(error) if rate_limited(&format!("{error:#}")) => {
            let error = format!("{error:#}");
            return urls.iter().map(|_| Read::Refused(error.clone())).collect();
        }
        Err(error) => {
            let error = format!("{error:#}");
            warn!(%error, "batched PR read failed; reading each PR alone");
            return urls.iter().map(|_| Read::Alone).collect();
        }
    };
    batch_reads(&response, urls.len())
}

/// Splits a successful `batch_response` into one `Read::Page` per PR, keeping
/// page 1 even when a connection has `hasNextPage: true` so `finish` only
/// fetches subsequent pages.
pub fn batch_reads(response: &Value, count: usize) -> Vec<Read> {
    (0..count)
        .map(|i| {
            let page = json!({"data": {
                "rateLimit": response["data"]["rateLimit"],
                "repository": response["data"][format!("p{i}")],
            }});
            Read::Page(Box::new(page))
        })
        .collect()
}

/// Fails when the PR's head moved between pages, so a snapshot never mixes
/// checks from two commits; the next poll reads it again.
pub fn same_head(pages: &[Value]) -> Result<()> {
    let head = |page: &Value| text(&page["data"]["repository"]["pullRequest"]["headRefOid"]);
    let Some(first) = pages.first().map(head) else {
        return Ok(());
    };
    if let Some(moved) = pages.iter().map(head).find(|other| *other != first) {
        bail!(
            "the PR's head moved from {first} to {moved} while River Pilot read its pages; the next poll reads it again"
        );
    }
    Ok(())
}

async fn batch_response(machine: &Machine, cwd: &str, urls: &[String]) -> Result<Value> {
    let mut args = vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "-f".to_owned(),
        format!("query={}", batch_query(urls.len())),
    ];
    for include in ["includeThreads", "includeComments", "includeChecks"] {
        args.extend(["-F".to_owned(), format!("{include}=true")]);
    }
    for (i, url) in urls.iter().enumerate() {
        let repo = parse_url(url)?;
        args.extend([
            "-f".to_owned(),
            format!("o{i}={}", repo.owner),
            "-f".to_owned(),
            format!("n{i}={}", repo.name),
            "-F".to_owned(),
            format!("k{i}={}", repo.number),
        ]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let response = gh_on(machine, &Operation::new(), cwd, &args).await?;
    serde_json::from_str(&response).context("decoding the batched PR query")
}

/// GitHub's primary and secondary rate-limit errors, as `gh` reports them.
pub fn rate_limited(error: &str) -> bool {
    error.to_ascii_lowercase().contains("rate limit")
}

/// The first page's pull request with every page's status-check contexts
/// flattened into `statusCheckRollup`, the shape `gh pr view --json` gives.
pub fn view_from(pages: &[Value]) -> Option<Value> {
    let mut view = pages.first()?["data"]["repository"]["pullRequest"].clone();
    let view_object = view.as_object_mut()?;
    view_object.remove("commits");
    let rollup: Vec<Value> = pages
        .iter()
        .flat_map(|page| {
            page["data"]["repository"]["pullRequest"]["commits"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|node| {
                    node["commit"]["statusCheckRollup"]["contexts"]["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                })
        })
        .map(|context| {
            let mut context = context.clone();
            if let Some(workflow) = context["checkSuite"]["workflowRun"]["workflow"]["name"]
                .as_str()
                .map(str::to_owned)
                && let Some(object) = context.as_object_mut()
            {
                object.insert("workflowName".to_owned(), Value::String(workflow));
            }
            context
        })
        .collect();
    view_object.insert("statusCheckRollup".to_owned(), Value::Array(rollup));
    Some(view)
}

/// Where the next page of each paginated connection starts. A connection
/// without a cursor is complete and left out of later pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursors {
    pub threads: Option<String>,
    pub comments: Option<String>,
    pub checks: Option<String>,
}

/// Every page of the PR query, following the `reviewThreads`, issue
/// `comments`, and status-check `contexts` cursors independently until every
/// connection is complete. The first fetch gets `None` and includes every
/// connection.
pub async fn detail_pages<F, Fut>(mut fetch: F) -> Result<Vec<Value>>
where
    F: FnMut(Option<Cursors>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut pages = Vec::new();
    let mut next = None;
    let mut seen: [HashSet<String>; 3] = Default::default();
    loop {
        let page = fetch(next.take()).await?;
        let detail = &page["data"]["repository"]["pullRequest"];
        let [threads, comments, checks] = &mut seen;
        let cursors = Cursors {
            threads: next_cursor(&detail["reviewThreads"], "review thread", threads)?,
            comments: next_cursor(&detail["comments"], "issue comment", comments)?,
            checks: next_cursor(
                &detail["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"],
                "status check",
                checks,
            )?,
        };
        pages.push(page);
        if cursors == Cursors::default() {
            return Ok(pages);
        }
        next = Some(cursors);
    }
}

fn next_cursor(
    connection: &Value,
    name: &str,
    cursors: &mut HashSet<String>,
) -> Result<Option<String>> {
    let info = &connection["pageInfo"];
    if !info["hasNextPage"].as_bool().unwrap_or(false) {
        return Ok(None);
    }
    let cursor = info["endCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .with_context(|| format!("GitHub reported more {name}s without an end cursor"))?;
    if !cursors.insert(cursor.to_owned()) {
        bail!("GitHub repeated {name} cursor {cursor}");
    }
    Ok(Some(cursor.to_owned()))
}

/// A snapshot from `gh pr view` output, the review-detail pages, and the
/// base branch's required check contexts. Reviews, auto-merge, and
/// merge-queue state come from the first page; issue comments and review
/// threads from all of them.
pub fn from_responses(
    url: &str,
    number: u64,
    view: &Value,
    pages: &[Value],
    required: &[String],
) -> Snapshot {
    let first = pages.first().map_or(
        &Value::Null,
        |page| &page["data"]["repository"]["pullRequest"],
    );
    let issue_comments: Vec<Comment> = pages
        .iter()
        .flat_map(|page| comments(&page["data"]["repository"]["pullRequest"]["comments"]))
        .collect();
    let head = text(&view["headRefOid"]);
    let comment_review = crate::modules::parse_comment_review(&issue_comments);
    let reviewed_head_is_current = comment_review
        .as_ref()
        .is_some_and(|review| review.reviewed_head_is_current(&head));
    let state = text(&view["state"]);
    let rollup: Vec<&Value> = view["statusCheckRollup"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    Snapshot {
        url: url.to_owned(),
        node_id: text(&view["id"]),
        number,
        title: text(&view["title"]),
        body: view.get("body").and_then(Value::as_str).map(clip_body),
        merge_queue: MergeQueue::parse(&state, first),
        merge_queue_enabled: view["isMergeQueueEnabled"].as_bool().unwrap_or(false),
        auto_merge: AutoMerge::parse(first),
        state,
        draft: view["isDraft"].as_bool().unwrap_or(false),
        head_branch: text(&view["headRefName"]),
        head,
        base: text(&view["baseRefName"]),
        mergeable: text(&view["mergeable"]),
        merge_state: text(&view["mergeStateStatus"]),
        review_decision: text(&view["reviewDecision"]),
        merged_at: view["mergedAt"]
            .as_str()
            .filter(|at| !at.is_empty())
            .map(str::to_owned),
        closed_at: view["closedAt"]
            .as_str()
            .filter(|at| !at.is_empty())
            .map(str::to_owned),
        additions: view["additions"].as_u64(),
        deletions: view["deletions"].as_u64(),
        changed_files: view["changedFiles"].as_u64(),
        checks: rollup
            .iter()
            .map(|check| Check {
                required: required.iter().any(|name| name == context(check)),
                ..classify(check)
            })
            .collect(),
        expected_checks: required
            .iter()
            .filter(|name| !rollup.iter().any(|check| context(check) == name.as_str()))
            .cloned()
            .collect(),
        reviews: first["reviews"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|node| Review {
                author: text(&node["author"]["login"]),
                state: text(&node["state"]),
                commit: text(&node["commit"]["oid"]),
                at: text(&node["submittedAt"]),
            })
            .collect(),
        comments: issue_comments,
        threads: pages
            .iter()
            .flat_map(|page| {
                page["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
            })
            .map(|node| Thread {
                path: text(&node["path"]),
                line: node["line"].as_u64(),
                resolved: node["isResolved"].as_bool().unwrap_or(false),
                outdated: node["isOutdated"].as_bool().unwrap_or(false),
                comments: comments(&node["comments"]),
            })
            .collect(),
        comment_review,
        reviewed_head_is_current,
    }
}

/// Upper bound on a persisted PR description body (matches GitHub's 64 KiB limit
/// while bounding pathological payloads in SQLite and sync batches).
const MAX_BODY_BYTES: usize = 64 * 1024;

fn clip_body(raw: &str) -> String {
    if raw.len() <= MAX_BODY_BYTES {
        return raw.to_owned();
    }
    let ellipsis = "…";
    let end = raw.floor_char_boundary(MAX_BODY_BYTES.saturating_sub(ellipsis.len()));
    format!("{}{ellipsis}", &raw[..end])
}

/// A PR row with `checkDetails` trimmed to failing and pending checks on open
/// PRs (and none on closed or merged PRs), keeping `body` for the PRs tab
/// inspector and preview cache.
pub fn lean_with_body(mut pr: Value) -> Value {
    let open = pr.get("state").and_then(Value::as_str) == Some("OPEN");
    if let Some(checks) = pr.get_mut("checkDetails").and_then(Value::as_array_mut) {
        if open {
            checks.retain(|check| matches!(check["state"].as_str(), Some("failed" | "pending")));
        } else {
            checks.clear();
        }
    }
    pr
}

/// A PR row as compact summary surfaces show it (`pr_index`, `header_details`,
/// `needs_human`, `status_board`, `read_thread`): trims `checkDetails` via
/// [`lean_with_body`] and omits `body` so index pages and headers stay small.
pub fn lean(pr: Value) -> Value {
    let mut pr = lean_with_body(pr);
    if let Some(object) = pr.as_object_mut() {
        object.remove("body");
    }
    pr
}

/// Whether two persisted PR observation JSON objects carry the same semantic
/// state, ignoring polling-only timestamps (`lastCheckedAt`).
pub(crate) fn same_observation(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    a.iter()
        .filter(|(k, _)| k.as_str() != "lastCheckedAt")
        .all(|(k, v)| b.get(k) == Some(v))
        && b.iter()
            .filter(|(k, _)| k.as_str() != "lastCheckedAt")
            .all(|(k, v)| a.get(k) == Some(v))
}

pub(crate) fn draft_suffix(draft: bool) -> &'static str {
    if draft { " (draft)" } else { "" }
}

impl Snapshot {
    fn count(&self, state: CheckState) -> usize {
        self.checks
            .iter()
            .filter(|check| check.state == state)
            .count()
    }

    fn has_required_checks(&self) -> bool {
        !self.expected_checks.is_empty() || self.checks.iter().any(|check| check.required)
    }

    /// Whether every check that gates the merge has finished: the required
    /// checks, or every check when the base branch requires none.
    pub fn required_checks_settled(&self) -> bool {
        if !self.has_required_checks() {
            return !self.checks.is_empty()
                && self
                    .checks
                    .iter()
                    .all(|check| check.state != CheckState::Pending);
        }
        self.expected_checks.is_empty()
            && self
                .checks
                .iter()
                .filter(|check| check.required)
                .all(|check| check.state != CheckState::Pending)
    }

    /// The required checks still running on the head commit, those that
    /// have not reported on it yet among them.
    pub fn pending_required_checks(&self) -> Vec<&str> {
        self.checks
            .iter()
            .filter(|check| check.required && check.state == CheckState::Pending)
            .map(|check| check.name.as_str())
            .chain(self.expected_checks.iter().map(String::as_str))
            .collect()
    }

    pub fn failed_required_checks(&self) -> impl Iterator<Item = &Check> {
        self.checks
            .iter()
            .filter(|check| check.required && check.state == CheckState::Failed)
    }

    fn all_comments(&self) -> impl Iterator<Item = &Comment> {
        self.comments
            .iter()
            .chain(self.threads.iter().flat_map(|thread| &thread.comments))
    }

    /// The `checks` word the Record pane shows, over the checks that gate the
    /// merge: the required ones, or every check when the base branch requires
    /// none. An advisory check never changes it.
    pub fn checks_word(&self) -> &'static str {
        let required = self.has_required_checks();
        let count = |state| {
            self.checks
                .iter()
                .filter(|check| (!required || check.required) && check.state == state)
                .count()
        };
        if self.checks.is_empty() && self.expected_checks.is_empty() {
            "none"
        } else if count(CheckState::Failed) > 0 {
            "failed"
        } else if count(CheckState::Pending) > 0 || !self.expected_checks.is_empty() {
            "pending"
        } else if count(CheckState::Cancelled) > 0 {
            "cancelled"
        } else {
            "passed"
        }
    }

    /// The row persisted in the `prs` table.
    pub fn record(&self) -> Value {
        let mut row = json!({
            "id": self.url,
            "url": self.url,
            "number": self.number,
            "title": self.title,
            "state": self.state,
            "isDraft": self.draft,
            "headRefName": self.head_branch,
            "headRefOid": self.head,
            "baseRefName": self.base,
            "reviewDecision": self.review_decision,
            "mergeable": self.mergeable,
            "mergeStateStatus": self.merge_state,
            "mergeQueue": self.merge_queue,
            "mergeQueueEnabled": self.merge_queue_enabled,
            "autoMerge": self.auto_merge,
            "mergedAt": self.merged_at,
            "closedAt": self.closed_at,
            "checks": self.checks_word(),
            "checkDetails": self.checks,
            "unresolvedReviews": self.threads.iter().filter(|thread| !thread.resolved).count(),
        });
        if let Some(object) = row.as_object_mut() {
            if let Some(body) = &self.body {
                object.insert("body".to_owned(), Value::String(body.clone()));
            }
            if let Some(additions) = self.additions {
                object.insert("additions".to_owned(), json!(additions));
            }
            if let Some(deletions) = self.deletions {
                object.insert("deletions".to_owned(), json!(deletions));
            }
            if let Some(changed_files) = self.changed_files {
                object.insert("changedFiles".to_owned(), json!(changed_files));
            }
        }
        row
    }

    /// The automated review comment's finished verdict: what it decided, on
    /// which commit, with how many open issues. `None` while a review is in
    /// progress or absent.
    pub fn comment_review_verdict(&self) -> Option<&CommentReview> {
        self.comment_review
            .as_ref()
            .filter(|review| review.verdict != ReviewVerdict::Pending)
    }

    /// Whether the current head commit already carries a blocking review or
    /// automated comment-review verdict (including a failed automated review run).
    pub fn has_blocking_review_on_head(&self) -> bool {
        if self.head.is_empty() {
            return false;
        }
        if self.comment_review.as_ref().is_some_and(|review| {
            review.verdict.is_blocking() && review.reviewed_head_is_current(&self.head)
        }) {
            return true;
        }
        let mut latest_by_author: HashMap<&str, &str> = HashMap::new();
        for review in &self.reviews {
            if review.commit == self.head && review.state != "COMMENTED" {
                latest_by_author.insert(review.author.as_str(), review.state.as_str());
            }
        }
        latest_by_author
            .values()
            .any(|state| *state == "CHANGES_REQUESTED")
    }

    /// Short description of the current review verdict (automated review comment
    /// and/or latest GitHub review), suitable for compact summaries such as
    /// `merge_pr`'s `armed` note.
    pub fn current_review_verdict_label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(review) = &self.comment_review {
            let head = review.reviewed_head.as_deref().unwrap_or("unknown");
            let current = if review.reviewed_head_is_current(&self.head) {
                "current head"
            } else {
                "not current head"
            };
            let detail = if review.open_count > 0 || review.verdict.is_blocking() {
                format!(", {} open issues", review.open_count)
            } else {
                String::new()
            };
            parts.push(format!(
                "{} {} on {head} ({current}{detail})",
                review.label,
                review.verdict.as_str(),
            ));
        }
        if let Some(latest) = self.reviews.last() {
            let commit = &latest.commit[..latest.commit.floor_char_boundary(8)];
            let scope = if !self.head.is_empty() && latest.commit == self.head {
                "current head"
            } else {
                "older commit"
            };
            parts.push(format!(
                "{} by {} on {commit} ({scope})",
                latest.state, latest.author,
            ));
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join("; ")
        }
    }

    /// Whether the open PR has merge conflicts with its base branch.
    pub fn conflicting(&self) -> bool {
        self.state == "OPEN" && (self.mergeable == "CONFLICTING" || self.merge_state == "DIRTY")
    }

    /// One paragraph the model can act on.
    pub fn summary(&self, since: Option<&Snapshot>) -> String {
        let merge = match &self.merge_queue {
            Some(queue @ MergeQueue::Queued { .. }) => queue.label(),
            Some(queue @ MergeQueue::Ejected { .. }) => format!(
                "mergeable {} ({}) · {}",
                self.mergeable,
                self.merge_state,
                queue.label()
            ),
            None => format!("mergeable {} ({})", self.mergeable, self.merge_state),
        };
        let mut out = format!(
            "PR #{} {} — {}{} · head {} on {} → {} · {merge} · review {}",
            self.number,
            self.title,
            self.state,
            draft_suffix(self.draft),
            &self.head[..self.head.floor_char_boundary(8)],
            self.head_branch,
            self.base,
            if self.review_decision.is_empty() {
                "none"
            } else {
                &self.review_decision
            },
        );
        match &self.merge_queue {
            Some(MergeQueue::Queued { enqueued_at, .. }) => out.push_str(&format!(
                "\nIn GitHub's merge queue since {enqueued_at}: the queue merges it once its checks pass, so it does not await the user's merge."
            )),
            Some(MergeQueue::Ejected { at, .. }) => out.push_str(&format!(
                "\nThe merge queue removed it without merging at {at}; it needs attention before it can merge."
            )),
            None => {}
        }
        if self.conflicting() {
            out.push_str(&format!(
                "\nMerge conflicts with {base}: update the branch from {base} and resolve them; it cannot merge, and GitHub may not run its pull_request checks, until then.",
                base = self.base
            ));
        }
        if self.state == "OPEN" && !matches!(self.merge_queue, Some(MergeQueue::Queued { .. })) {
            match &self.auto_merge {
                Some(auto) => out.push_str(&format!(
                    "\nAuto-merge armed by {} at {} ({}): GitHub merges or queues it once its required checks and reviews pass, so it does not await the user's merge.",
                    auto.enabled_by, auto.enabled_at, auto.merge_method
                )),
                None => out.push_str("\nAuto-merge not armed."),
            }
        }
        out.push_str(&format!(
            "\nChecks: {} passed · {} failed · {} pending · {} skipped · {} cancelled",
            self.count(CheckState::Passed),
            self.count(CheckState::Failed),
            self.count(CheckState::Pending),
            self.count(CheckState::Skipped),
            self.count(CheckState::Cancelled),
        ));
        if self.has_required_checks() {
            let required: Vec<&Check> = self.checks.iter().filter(|check| check.required).collect();
            let finished = required
                .iter()
                .filter(|check| check.state != CheckState::Pending)
                .count();
            out.push_str(&format!(
                "\nRequired checks: {finished} of {} finished{}",
                required.len() + self.expected_checks.len(),
                if self.required_checks_settled() {
                    " (settled)"
                } else {
                    ""
                }
            ));
            for name in &self.expected_checks {
                out.push_str(&format!(
                    "\n  expected: {name} (required, not reported yet)"
                ));
            }
        }
        let required = |check: &Check| if check.required { " (required)" } else { "" };
        for check in &self.checks {
            if check.state == CheckState::Failed {
                out.push_str(&format!(
                    "\n  failed: {}{} {}",
                    check.name,
                    required(check),
                    check.link
                ));
            }
        }
        for check in &self.checks {
            if check.state == CheckState::Cancelled {
                out.push_str(&format!("\n  cancelled: {} {}", check.name, check.link));
            }
        }
        for check in &self.checks {
            if check.state == CheckState::Pending {
                out.push_str(&format!("\n  pending: {}{}", check.name, required(check)));
            }
        }
        if let Some(review) = &self.comment_review {
            let head = review.reviewed_head.as_deref().unwrap_or("unknown");
            let current = if review.reviewed_head_is_current(&self.head) {
                "current head"
            } else {
                "not current head"
            };
            if review.verdict == ReviewVerdict::FailedRun {
                out.push_str(&format!(
                    "\n{} run FAILED on {head} — no verdict ({current}) · {} open issues",
                    review.label, review.open_count,
                ));
            } else {
                out.push_str(&format!(
                    "\n{}: {} on commit {head} ({current}) · {} open issues",
                    review.label,
                    review.verdict.as_str(),
                    review.open_count,
                ));
            }
        }
        let seen: HashMap<&str, &Comment> = since
            .into_iter()
            .flat_map(Self::all_comments)
            .map(|comment| (comment.url.as_str(), comment))
            .collect();
        if let Some(latest) = self.reviews.last() {
            out.push_str(&format!(
                "\nLatest review: {} {} on commit {}{}",
                latest.author,
                latest.state,
                &latest.commit[..latest.commit.floor_char_boundary(8)],
                if latest.commit == self.head {
                    " (current head)"
                } else {
                    " (older commit)"
                },
            ));
        }
        let open: Vec<&Thread> = self
            .threads
            .iter()
            .filter(|thread| !thread.resolved)
            .collect();
        if !open.is_empty() {
            out.push_str(&format!("\nUnresolved review threads: {}", open.len()));
            for thread in open {
                let Some(last) = thread.comments.last() else {
                    continue;
                };
                out.push_str(&format!(
                    "\n  {}{} {} — {}{}: {}",
                    thread.path,
                    thread.line.map(|l| format!(":{l}")).unwrap_or_default(),
                    if thread.outdated { "(outdated)" } else { "" },
                    last.author,
                    last.change_marker(&seen),
                    clip(&last.body, 300),
                ));
            }
        }
        let changed: Vec<&Comment> = self
            .comments
            .iter()
            .chain(
                self.threads
                    .iter()
                    .filter(|_| since.is_some())
                    .flat_map(|thread| &thread.comments),
            )
            .filter(|comment| !comment.change_marker(&seen).is_empty())
            .collect();
        if !changed.is_empty() {
            out.push_str(&format!("\nNew or edited comments: {}", changed.len()));
            for comment in changed {
                out.push_str(&format!(
                    "\n  {}{}: {} {}",
                    comment.author,
                    comment.change_marker(&seen),
                    clip(&comment.body, 300),
                    comment.url
                ));
            }
        }
        out
    }
}

fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    format!("{}…", flat.chars().take(max).collect::<String>())
}

/// Which of the watched events hold between two snapshots.
pub fn transitions(before: &Snapshot, after: &Snapshot, until: &[Event]) -> Vec<Event> {
    let settled = !after.checks.is_empty()
        && after
            .checks
            .iter()
            .all(|check| check.state != CheckState::Pending);
    let wanted: BTreeSet<Event> = until.iter().copied().collect();
    let mut events = Vec::new();
    for event in Event::ALL {
        if !wanted.contains(&event) {
            continue;
        }
        let holds = match event {
            Event::ChecksSettled => settled,
            Event::RequiredChecksSettled => after.required_checks_settled(),
            Event::CheckFailed => after.count(CheckState::Failed) > 0,
            Event::ReviewChanged => {
                before.review_decision != after.review_decision
                    || (after.comment_review_verdict().is_some()
                        && before.comment_review_verdict() != after.comment_review_verdict())
                    || before.reviews.len() != after.reviews.len()
                    || before.reviews.last() != after.reviews.last()
            }
            Event::NewComments => {
                let seen: HashMap<&str, &Comment> = before
                    .all_comments()
                    .map(|comment| (comment.url.as_str(), comment))
                    .collect();
                after
                    .all_comments()
                    .any(|comment| !comment.change_marker(&seen).is_empty())
            }
            Event::MergeableChanged => {
                before.mergeable != after.mergeable
                    || before.merge_state != after.merge_state
                    || match (&before.merge_queue, &after.merge_queue) {
                        (Some(MergeQueue::Queued { .. }), Some(MergeQueue::Queued { .. })) => false,
                        (before, after) => before != after,
                    }
            }
            Event::Conflict => after.conflicting(),
            Event::HeadMoved => before.head != after.head,
            Event::Closed => {
                after.state != "OPEN"
                    || (matches!(after.merge_queue, Some(MergeQueue::Ejected { .. }))
                        && before.merge_queue != after.merge_queue)
            }
        };
        if holds {
            events.push(event);
        }
    }
    events
}

/// What a watch that started at `baseline` reports once it polls `current`
/// after `previous`: the wanted `transitions` since the baseline, a completed
/// automated comment-review verdict that changed since `previous` (such as a
/// same-head retry passing through `Pending` back to the same verdict), plus
/// `conflict` when the PR turned conflicting since the previous poll, which
/// is reported unwanted because a conflict blocks the merge and can stop
/// checks from running.
pub fn watch_events(
    baseline: &Snapshot,
    previous: &Snapshot,
    current: &Snapshot,
    until: &[Event],
) -> Vec<Event> {
    let mut events = transitions(baseline, current, until);
    if until.contains(&Event::ReviewChanged)
        && !events.contains(&Event::ReviewChanged)
        && current.comment_review_verdict().is_some()
        && previous.comment_review_verdict() != current.comment_review_verdict()
    {
        events.push(Event::ReviewChanged);
        events.sort();
    }
    if current.conflicting() && !previous.conflicting() && !events.contains(&Event::Conflict) {
        events.push(Event::Conflict);
        events.sort();
    }
    events
}

/// The failed steps of one check, from the Actions job its link points at.
pub async fn check_log(
    machine: &Machine,
    cwd: &str,
    snapshot: &Snapshot,
    name: &str,
) -> Result<String> {
    let check = snapshot
        .checks
        .iter()
        .find(|check| check.name == name)
        .with_context(|| {
            format!(
                "No check named {name:?}; checks: {}",
                snapshot
                    .checks
                    .iter()
                    .map(|check| check.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    let repo = parse_url(&snapshot.url)?;
    let Some(job) = check
        .link
        .split("/job/")
        .nth(1)
        .and_then(|rest| rest.split(['?', '#', '/']).next())
        .filter(|job| !job.is_empty())
    else {
        bail!(
            "{name} is not a GitHub Actions job; read its log at {}",
            check.link
        );
    };
    let log = gh_on(
        machine,
        &Operation::new(),
        cwd,
        &[
            "run",
            "view",
            "-R",
            &format!("{}/{}", repo.owner, repo.name),
            "--job",
            job,
            "--log-failed",
        ],
    )
    .await?;
    const MAX: usize = 20_000;
    if log.len() <= MAX {
        return Ok(log);
    }
    let start = log.len() - MAX;
    let start = (start..log.len())
        .find(|i| log.is_char_boundary(*i))
        .unwrap_or(start);
    Ok(format!(
        "[first {} characters omitted]\n{}",
        start,
        &log[start..]
    ))
}
