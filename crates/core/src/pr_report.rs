use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;
use serde_json::Value;
use tokio::time::Instant;
use tracing::debug;

use crate::{
    app::Core,
    delegation::{Caller, RequestState},
    pr::MergeQueue,
    store::{Store, rows},
};

pub const MAX_PRS: usize = 5;
pub const HEADER: &str = "PR status from River Pilot, read from GitHub (not the sender's words):";
const FRESH: TimeDelta = TimeDelta::minutes(3);
const FETCH_TIMEOUT: Duration = Duration::from_secs(4);
const KEEP: TimeDelta = TimeDelta::minutes(10);
const FAILED_NAMES: usize = 60;
const ERROR_CHARS: usize = 200;
/// The stored status of PR `?1`, whatever the case of its URL: the row
/// spelled exactly so first. `prs_lower_id` answers it.
pub(crate) const FRESHEST: &str =
    "SELECT body FROM prs WHERE lower(id)=lower(?1) ORDER BY id=?1 DESC LIMIT 1";

static PR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/pull/(\d+)")
        .expect("PR URL pattern")
});
/// Any github.com repository URL, a repository the text names.
static REPO_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://github\.com/([A-Za-z0-9-]+)/([A-Za-z0-9_.-]*[A-Za-z0-9_-])")
        .expect("repository URL pattern")
});
/// `#N`, with whatever precedes it read separately (`reference`).
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#([1-9]\d*)").expect("PR number pattern"));

static FETCHED: LazyLock<Mutex<HashMap<String, Checked>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How long an owner whose repositories could not be listed waits before
/// `prefetch` asks GitHub again.
const LISTING_RETRY: Duration = Duration::from_secs(5 * 60);

/// The longest `prefetch` waits for owners' lists, half its whole wait.
const LISTING_TIMEOUT: Duration = Duration::from_secs(2);

/// When `prefetch` last failed to list each owner's repositories.
static LISTING_FAILED: LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
struct Checked {
    at: DateTime<Utc>,
    record: Result<Value, String>,
}

/// A thread's PRs as River Pilot knows them. `Known` only from the host that
/// owns the thread, which holds every PR it attached (open, merged and
/// closed, and those its top-level ancestor holds as `via`); anything else
/// is `Unknown`, and against it a bare `#N` names no PR rather than the
/// workspace's. The window holds the same value (`PrContext` in
/// `src/githubRepositories.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PrContext {
    /// The thread's PRs, as canonical PR URLs.
    Known(Vec<String>),
    #[default]
    Unknown,
}

impl PrContext {
    fn urls(&self) -> &[String] {
        match self {
            Self::Known(urls) => urls,
            Self::Unknown => &[],
        }
    }

    /// As the `details` reply carries it: the URLs, or `null` when unknown.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Known(urls) => serde_json::json!(urls),
            Self::Unknown => Value::Null,
        }
    }
}

/// What the PR references in one thread's text resolve against.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// The thread's workspace repository, `https://github.com/owner/name`.
    pub workspace: Option<String>,
    /// The PRs attached to the thread.
    pub prs: PrContext,
    /// The repositories GitHub lists for the owners of the others, as
    /// `owner/name`; `None` unless every owner's list has been read, since
    /// with one missing a name another owner also uses would look unique.
    pub listed: Option<Vec<String>>,
}

/// A GitHub repository as `owner/name`, compared without case.
#[derive(Clone, Debug)]
struct Repo(String);

impl Repo {
    fn parse(path: &str) -> Option<Self> {
        let (owner, name) = path.split_once('/')?;
        let owner_ok = !owner.is_empty()
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !owner.starts_with('-')
            && !owner.ends_with('-');
        let name_ok = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && name != "."
            && name != "..";
        (owner_ok && name_ok).then(|| Self(path.to_owned()))
    }

    fn of_url(url: &str) -> Option<Self> {
        let path = url
            .trim_end_matches('/')
            .strip_prefix("https://github.com/")?;
        let mut parts = path.splitn(3, '/');
        Self::parse(&format!("{}/{}", parts.next()?, parts.next()?))
    }

    fn key(&self) -> String {
        self.0.to_ascii_lowercase()
    }

    fn name(&self) -> String {
        self.key()
            .split_once('/')
            .map(|(_, name)| name.to_owned())
            .unwrap_or_default()
    }

    fn pull(&self, number: &str) -> String {
        format!("https://github.com/{}/pull/{number}", self.0)
    }
}

/// The pull requests `text` names, as canonical URLs in order of first
/// mention, read as the sender's chat links them (`src/prLinks.ts`), in prose
/// only (`prose`). A URL, and `owner/repo#N`, name their repository. `name#N`
/// names the one repository of that name `known` holds or the text names, or
/// else the one GitHub lists under it, and nothing when there is none or
/// several. A bare `#N` (or `word #N` whose word is no repository name) is
/// the thread's PR with that number, nothing when several repositories have
/// one; with none, it is the workspace's, unless the text names another
/// repository anywhere. A reference that does not resolve names no PR: no
/// repository is guessed.
pub fn mentions(text: &str, known: &Known) -> Vec<String> {
    let parsed = prose(text);
    let prose = parsed.text.as_str();
    let workspace = known.workspace.as_deref().and_then(Repo::of_url);
    let attached: Vec<(Repo, String)> = known
        .prs
        .urls()
        .iter()
        .filter_map(|url| {
            let caps = PR_URL.captures(url)?;
            Some((Repo::of_url(url)?, caps[3].to_owned()))
        })
        .collect();
    let mut found: Vec<(usize, String)> = PR_URL
        .captures_iter(prose)
        .filter_map(|caps| {
            let number: u64 = caps[3].parse().ok()?;
            Some((
                caps.get(0)?.start(),
                format!("https://github.com/{}/{}/pull/{number}", &caps[1], &caps[2]),
            ))
        })
        .collect();
    let references: Vec<(usize, Option<Reference>, String)> = NUMBER
        .captures_iter(prose)
        .filter_map(|caps| {
            let whole = caps.get(0)?;
            let after = prose[whole.end()..].chars().next();
            if after.is_some_and(|c| c.is_alphanumeric() || "_/-".contains(c)) {
                return None;
            }
            Some((
                whole.start(),
                reference(prose, whole.start())?,
                caps[1].to_owned(),
            ))
        })
        .collect();
    // The repositories a reference can name: the workspace's, those of the
    // thread's PRs, and those the text names by URL or as `owner/repo#N`.
    let named_by_url: Vec<Repo> = REPO_URL
        .captures_iter(prose)
        .filter_map(|caps| Repo::parse(&format!("{}/{}", &caps[1], &caps[2])))
        .collect();
    let qualified: Vec<Repo> = references
        .iter()
        .filter_map(|(_, reference, _)| match reference {
            Some(Reference::Qualified(repo)) => Some(repo.clone()),
            _ => None,
        })
        .collect();
    let mut targets: Vec<Repo> = workspace.iter().cloned().collect();
    targets.extend(attached.iter().map(|(repo, _)| repo.clone()));
    targets.extend(named_by_url.iter().cloned());
    targets.extend(qualified.iter().cloned());
    // Every repository a name could mean: a plain `owner/repo` may be a path,
    // so it is never a target, but it makes its name ambiguous.
    let mentioned = plain_mentions(prose);
    let mut names = targets.clone();
    names.extend(mentioned.iter().cloned());
    let listed: Vec<Repo> = known
        .listed
        .iter()
        .flatten()
        .filter_map(|path| Repo::parse(path))
        .collect();
    let paths = |name: &str| -> BTreeSet<String> {
        names
            .iter()
            .filter(|repo| repo.name() == name)
            .map(Repo::key)
            .collect()
    };
    let listed_as =
        |name: &str| -> Vec<&Repo> { listed.iter().filter(|repo| repo.name() == name).collect() };
    let resolve = |name: &str| -> Option<Repo> {
        // Without the thread's complete PRs, another owner's repository with the
        // same short name could be attached, so short names cannot be resolved uniquely.
        if known.prs == PrContext::Unknown {
            return None;
        }
        let name = name.to_ascii_lowercase();
        match paths(&name).len() {
            0 => match listed_as(&name)[..] {
                [repo] => Some(repo.clone()),
                _ => None,
            },
            1 => targets.iter().find(|repo| repo.name() == name).cloned(),
            _ => None,
        }
    };
    let workspace_key = workspace.as_ref().map(Repo::key);
    let other = |repo: &Repo| workspace_key.as_deref() != Some(repo.key().as_str());
    let names_other = named_by_url.iter().any(other)
        || qualified.iter().any(other)
        || mentioned.iter().any(other)
        || references.iter().any(|(_, reference, _)| match reference {
            Some(Reference::Short(name) | Reference::Word(name)) => {
                let name = name.to_ascii_lowercase();
                if paths(&name).is_empty() {
                    listed_as(&name).into_iter().any(other)
                } else {
                    resolve(&name).is_some_and(|repo| other(&repo))
                }
            }
            _ => false,
        })
        || targets
            .iter()
            .any(|repo| other(repo) && names_word(prose, &repo.name()));
    // A heading names repositories, but the chat links no number in it.
    for (at, reference, number) in references
        .into_iter()
        .filter(|(at, _, _)| !parsed.in_heading(*at))
    {
        let bare = || {
            let owners: BTreeSet<String> = attached
                .iter()
                .filter(|(_, attached)| *attached == number)
                .map(|(repo, _)| repo.key())
                .collect();
            match owners.len() {
                0 if names_other || known.prs == PrContext::Unknown => None,
                0 => workspace.clone(),
                1 => attached
                    .iter()
                    .find(|(_, attached)| *attached == number)
                    .map(|(repo, _)| repo.clone()),
                _ => None,
            }
        };
        let target = match &reference {
            Some(Reference::Qualified(repo)) => Some(repo.clone()),
            Some(Reference::Short(name)) => resolve(name),
            Some(Reference::Word(name)) => match resolve(name) {
                Some(repo) => Some(repo),
                // A name the thread knows, or GitHub lists, but cannot tell
                // apart names no PR. Any other word is prose before a bare
                // number, once GitHub's list shows it is no repository; until
                // then it may be one, and the number names no PR.
                None if !paths(&name.to_ascii_lowercase()).is_empty()
                    || !listed_as(&name.to_ascii_lowercase()).is_empty()
                    || known.listed.is_none() =>
                {
                    None
                }
                None => bare(),
            },
            None => bare(),
        };
        if let Some(repo) = target {
            found.push((at, repo.pull(&number)));
        }
    }
    found.sort_by_key(|(at, _)| *at);
    let mut urls: Vec<String> = Vec::new();
    for (_, url) in found {
        if !urls.iter().any(|seen| seen.eq_ignore_ascii_case(&url)) {
            urls.push(url);
        }
    }
    urls
}

/// What the text just before a `#N` at `hash` makes of it.
#[derive(Clone, Debug)]
enum Reference {
    /// `owner/repo#N` or `owner/repo #N`.
    Qualified(Repo),
    /// `name#N`.
    Short(String),
    /// `word #N`: a repository's name, or prose before a bare number.
    Word(String),
}

/// A character of a GitHub owner or repository name, or the `/` between them.
fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_.-/".contains(c)
}

/// A message's prose as the chat's Markdown reads it (`proseOf` in
/// `src/prLinks.ts`).
struct Prose {
    /// Its text outside code, math, HTML, images and links' words, as
    /// written (escapes and entities kept), one piece per line where
    /// Markdown parts it, with each GitHub link's target.
    text: String,
    /// The ranges of `text` that are headings', which name repositories but
    /// hold no reference the chat links.
    headings: Vec<std::ops::Range<usize>>,
    /// Where the run of touching text taken last starts in `text`.
    run: usize,
    /// That run holds an entity.
    entity: bool,
}

impl Prose {
    /// Adds `piece`, from `from` in `text` when it is text there (`cooked`,
    /// as Markdown decodes it). A piece keeps the backslash that escapes its
    /// first character, so `\\#12` stays no reference. One that touches the
    /// last piece taken (`joined`) joins its run of text as written; any
    /// other starts a new line, and a new run.
    fn take(
        &mut self,
        text: &str,
        joined: &mut Option<usize>,
        piece: &str,
        from: Option<(std::ops::Range<usize>, &str)>,
    ) {
        let Some((mut from, cooked)) = from else {
            self.end_run();
            self.text.push('\n');
            self.text.push_str(piece);
            *joined = None;
            return;
        };
        if text[..from.start].ends_with('\\') {
            from.start -= 1;
        }
        if *joined != Some(from.start) {
            self.end_run();
            if !self.text.is_empty() {
                self.text.push('\n');
            }
        }
        let raw = &text[from.clone()];
        // An entity, such as `&#35;`, decodes to other text than it is.
        self.entity |= raw.trim_start_matches('\\') != cooked;
        self.text.push_str(raw);
        *joined = Some(from.end);
    }

    /// Ends the run of touching text taken last. As the chat links nothing
    /// in a text with an entity, its numbers are no references.
    fn end_run(&mut self) {
        if std::mem::take(&mut self.entity) {
            let run = self.text.split_off(self.run);
            self.text.push_str(&run.replace('#', " "));
        }
        self.run = self.text.len();
    }

    /// Whether byte `at` of `text` is in a heading.
    fn in_heading(&self, at: usize) -> bool {
        self.headings.iter().any(|heading| heading.contains(&at))
    }
}

/// `text`'s prose, read with a CommonMark parser, so code in any container
/// (fenced, indented, in a quotation or a list item), HTML and the rest are
/// told apart as the chat's Markdown does.
fn prose(text: &str) -> Prose {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let mut prose = Prose {
        text: String::new(),
        headings: Vec::new(),
        run: 0,
        entity: false,
    };
    // Inside code, an image, HTML or a link's words: nothing there is prose.
    let mut hidden = 0usize;
    let mut heading: Option<usize> = None;
    // Where the last piece taken ended in `text`, so pieces that touch there
    // join as written and others start a new line.
    let mut joined: Option<usize> = None;
    let mut parser = Parser::new_ext(text, options).into_offset_iter();
    for (event, range) in parser.by_ref() {
        match event {
            Event::Start(
                Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Image { .. } | Tag::MetadataBlock(_),
            ) => {
                hidden += 1;
            }
            Event::End(
                TagEnd::CodeBlock | TagEnd::HtmlBlock | TagEnd::Image | TagEnd::MetadataBlock(_),
            ) => {
                hidden = hidden.saturating_sub(1);
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if hidden == 0 && dest_url.starts_with("https://github.com/") {
                    prose.take(text, &mut joined, &dest_url, None);
                }
                hidden += 1;
            }
            Event::End(TagEnd::Link) => hidden = hidden.saturating_sub(1),
            Event::Start(Tag::Heading { .. }) => {
                joined = None;
                heading = Some(prose.text.len());
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(start) = heading.take() {
                    prose.headings.push(start..prose.text.len());
                }
                joined = None;
            }
            Event::Text(cooked) if hidden == 0 => {
                prose.take(text, &mut joined, "", Some((range, &cooked)));
            }
            Event::SoftBreak | Event::HardBreak => joined = None,
            _ => {}
        }
    }
    // A definition names its repository wherever, or whether, it is used.
    for (_, definition) in parser.reference_definitions().iter() {
        if definition.dest.starts_with("https://github.com/") {
            prose.take(text, &mut joined, &definition.dest, None);
        }
    }
    prose.end_run();
    prose
}

/// The repositories `text` mentions as a plain `owner/repo`, which may also
/// be a path: whole words of exactly two parts.
fn plain_mentions(text: &str) -> Vec<Repo> {
    let mut found = Vec::new();
    let mut rest = text;
    let mut offset = 0;
    while let Some(slash) = rest.find('/') {
        let at = offset + slash;
        let start = text[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| !name_char(*c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let end = text[at + 1..]
            .char_indices()
            .find(|(_, c)| !name_char(*c))
            .map_or(text.len(), |(i, _)| at + 1 + i);
        let token = text[start..end].trim_end_matches('.');
        let before = text[..start].chars().next_back();
        let after = text[start + token.len()..].chars().next();
        if before.is_none_or(|c| !c.is_alphanumeric())
            && after.is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            && let Some(repo) = Repo::parse(token)
        {
            found.push(repo);
        }
        offset = end.max(at + 1);
        rest = &text[offset..];
    }
    found
}

/// Whether `name`, lower case, is a whole word of `text`: not part of a
/// longer name, a path or a sentence's other words.
fn names_word(text: &str, name: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.match_indices(name).any(|(at, _)| {
        let before = lower[..at].chars().next_back();
        let after = lower[at + name.len()..].chars().next();
        before.is_none_or(|c| !(c.is_alphanumeric() || "_/.-".contains(c)))
            && after.is_none_or(|c| !(c.is_alphanumeric() || "_/-".contains(c)))
    })
}

/// The reference a `#N` at byte `hash` of `text` makes: `Some(None)` for a
/// bare number, `None` for no reference at all (part of a word, a path, an
/// entity or a URL).
fn reference(text: &str, hash: usize) -> Option<Option<Reference>> {
    let before = &text[..hash];
    // The run of name characters that ends at byte `end`, and the character
    // before it, which may be any, of any width.
    let token = |end: usize| {
        let start = before[..end]
            .char_indices()
            .rev()
            .find(|(_, c)| !name_char(*c))
            .map_or(0, |(at, c)| at + c.len_utf8());
        (&before[start..end], before[..start].chars().next_back())
    };
    let (prefix, lead) = token(hash);
    if !prefix.is_empty() && !prefix.ends_with('.') {
        // Joined to the number: `owner/repo#N` or `name#N`, never part of a
        // longer word, an entity, an escape or a query.
        if lead.is_some_and(|c| c.is_alphanumeric() || "#\\&@=?%+~".contains(c)) {
            return None;
        }
        return match prefix.matches('/').count() {
            0 => Some(Some(Reference::Short(prefix.to_owned()))),
            1 => Repo::parse(prefix).map(|repo| Some(Reference::Qualified(repo))),
            _ => None,
        };
    }
    let lead = before.chars().next_back();
    if lead.is_some_and(|c| c.is_alphanumeric() || "_/#\\&".contains(c)) {
        return None;
    }
    if lead == Some(' ') {
        let (word, lead) = token(hash - 1);
        // A word that ends a sentence, or is part of a longer one or of a
        // reference such as `#1 #2`, is prose.
        if !word.is_empty()
            && !word.ends_with('.')
            && !lead.is_some_and(|c| c.is_alphanumeric() || "_/#\\".contains(c))
        {
            if !word.contains('/') {
                return Some(Some(Reference::Word(word.to_owned())));
            }
            if let Some(repo) = Repo::parse(word) {
                return Some(Some(Reference::Qualified(repo)));
            }
        }
    }
    Some(None)
}

/// The owners, lower case, of the workspace repository and the PRs.
fn owners(workspace: Option<&str>, prs: &[String]) -> BTreeSet<String> {
    workspace
        .into_iter()
        .chain(prs.iter().map(String::as_str))
        .filter_map(Repo::of_url)
        .filter_map(|repo| {
            repo.key()
                .split_once('/')
                .map(|(owner, _)| owner.to_owned())
        })
        .collect()
}

fn may_name_prs(text: &str) -> bool {
    text.contains("github.com/") || text.contains('#')
}

impl Store {
    /// What `sender`'s PR references resolve against (`mentions`): its
    /// workspace repository, its attached PRs, and the repositories GitHub
    /// lists for their owners as River Pilot last read them. Never touches
    /// the network.
    pub fn known_prs(&self, sender: &str) -> Known {
        let workspace = match self.repo_url(sender) {
            Ok(repo) => repo,
            Err(error) => {
                debug!(%sender, error = format!("{error:#}"), "PR references without the sender's repository");
                None
            }
        };
        let prs = match self.pr_context(sender) {
            Ok(prs) => prs,
            Err(error) => {
                debug!(%sender, error = format!("{error:#}"), "PR references without the sender's PRs");
                PrContext::Unknown
            }
        };
        let listed = owners(workspace.as_deref(), prs.urls())
            .iter()
            .map(|owner| crate::github_repositories::cached(owner))
            .collect::<Option<Vec<_>>>()
            .map(|lists| lists.concat());
        Known {
            workspace,
            prs,
            listed,
        }
    }

    /// `id`'s PRs (`PrContext`): those it holds, and those it attached as a
    /// delegated child that its top-level ancestor holds (`via`), whatever
    /// its parent is now. `Unknown` for a thread another host owns: this
    /// store holds a replica of it, not its PRs.
    pub fn pr_context(&self, id: &str) -> anyhow::Result<PrContext> {
        let thread = self.thread(id)?;
        if !self.owns(&thread) {
            return Ok(PrContext::Unknown);
        }
        let mut stmt = self.conn.prepare(
            "SELECT CASE WHEN json_type(body,'$.url')='text' THEN json_extract(body,'$.url') END \
             FROM prs \
             WHERE thread_id=?1 OR (json_extract(body,'$.via')=?1 AND json_extract(body,'$.via') IS NOT NULL) \
             ORDER BY rowid DESC",
        )?;
        let urls = stmt
            .query_map([id], |row| row.get::<_, Option<String>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        Ok(PrContext::Known(urls))
    }

    /// The owners of `sender`'s repositories whose GitHub list River Pilot
    /// holds no fresh copy of, and has not failed to read lately.
    pub(crate) fn unlisted_owners(&self, sender: &str) -> Vec<String> {
        let known = self.known_prs(sender);
        if known.listed.is_some() {
            return Vec::new();
        }
        let failed = LISTING_FAILED.lock();
        owners(known.workspace.as_deref(), known.prs.urls())
            .into_iter()
            .filter(|owner| crate::github_repositories::cached(owner).is_none())
            .filter(|owner| {
                failed
                    .get(owner)
                    .is_none_or(|at| at.elapsed() >= LISTING_RETRY)
            })
            .collect()
    }

    /// The status block from River Pilot for the PRs `text` names, resolved
    /// as in `sender`'s chat (`known_prs`, `mentions`). Reads the freshest of
    /// the `prs` table and `prefetch`'s results; never touches the network.
    pub fn pr_report(&self, sender: &str, text: &str) -> Option<String> {
        if !may_name_prs(text) {
            return None;
        }
        let urls = mentions(text, &self.known_prs(sender));
        if urls.is_empty() {
            return None;
        }
        let now = Utc::now();
        let mut lines = vec![HEADER.to_owned()];
        for url in urls.iter().take(MAX_PRS) {
            let label = label(url);
            let line = match self.freshest(url) {
                Ok(Some(checked)) => match &checked.record {
                    Ok(record) => status_line(&label, record, now - checked.at),
                    Err(error) => format!("{label} · status unavailable: {error}"),
                },
                Ok(None) => format!("{label} · status unavailable: not read from GitHub yet"),
                Err(error) => format!(
                    "{label} · status unavailable: {}",
                    clip_error(&format!("{error:#}"))
                ),
            };
            lines.push(line);
        }
        if urls.len() > MAX_PRS {
            lines.push(format!("+{} more PRs not checked", urls.len() - MAX_PRS));
        }
        Some(lines.join("\n"))
    }

    /// The first `MAX_PRS` PRs `text` names whose freshest status is older
    /// than `FRESH` at `now`, or missing.
    pub fn stale_mentions(&self, sender: &str, text: &str, now: DateTime<Utc>) -> Vec<String> {
        if !may_name_prs(text) {
            return Vec::new();
        }
        mentions(text, &self.known_prs(sender))
            .into_iter()
            .take(MAX_PRS)
            .filter(
                |url| !matches!(self.freshest(url), Ok(Some(checked)) if now - checked.at <= FRESH),
            )
            .collect()
    }

    fn freshest(&self, url: &str) -> anyhow::Result<Option<Checked>> {
        let stored = rows(&self.conn, FRESHEST, [url])?.pop().and_then(|record| {
            let at = DateTime::parse_from_rfc3339(record["lastCheckedAt"].as_str()?).ok()?;
            Some(Checked {
                at: at.with_timezone(&Utc),
                record: Ok(record),
            })
        });
        let fetched = FETCHED.lock().get(&url.to_ascii_lowercase()).cloned();
        Ok(match (stored, fetched) {
            (Some(stored), Some(fetched)) if fetched.at > stored.at => Some(fetched),
            (Some(stored), _) => Some(stored),
            (None, fetched) => fetched,
        })
    }
}

/// Reads the status of the PRs `text` names whose cached status is stale,
/// waiting at most `FETCH_TIMEOUT` in total, so a following `pr_report`
/// reports fresh statuses or the reason they are missing.
pub async fn prefetch(core: &Core, sender: &str, text: &str) {
    if !may_name_prs(text) {
        return;
    }
    let (mut stale, unlisted) = {
        let store = core.state.store.lock();
        (
            store.stale_mentions(sender, text, Utc::now()),
            store.unlisted_owners(sender),
        )
    };
    if stale.is_empty() && unlisted.is_empty() {
        return;
    }
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let place = tokio::time::timeout_at(deadline, crate::workflow::gh_place(core, sender)).await;
    let (_, cwd) = match place {
        Ok(Ok(place)) => place,
        Ok(Err(error)) => {
            remember(stale, Err(clip_error(&format!("{error:#}"))));
            return;
        }
        Err(_) => {
            remember(stale, Err(timed_out()));
            return;
        }
    };
    // Until GitHub's list of an owner's repositories is read, `name #N` may
    // name one of them, and names no PR; read it first, so it can.
    if !unlisted.is_empty() {
        // Half the wait at most, so the statuses still have time to arrive.
        let listed_by = deadline.min(Instant::now() + LISTING_TIMEOUT);
        read_listings(unlisted, listed_by, |owner| {
            let cwd = &cwd;
            async move { crate::github_repositories::list(cwd, &owner).await }
        })
        .await;
        stale = core
            .state
            .store
            .lock()
            .stale_mentions(sender, text, Utc::now());
    }
    fetch(stale, deadline, |url| {
        let cwd = &cwd;
        async move {
            Ok(crate::pr_poller::pollers()
                .fresh(cwd, &url, Duration::from_secs(30))
                .await?
                .record())
        }
    })
    .await;
}

/// `prefetch` for `id`'s latest reply when a thread will receive it: a
/// thread caller's active request or a watcher.
pub async fn prefetch_reply(core: &Core, id: &str) {
    let reply = {
        let store = core.state.store.lock();
        let reported = store
            .watchers(id)
            .is_ok_and(|watchers| !watchers.is_empty())
            || store
                .requests(id, RequestState::Active)
                .is_ok_and(|requests| {
                    requests
                        .iter()
                        .any(|request| matches!(request.caller, Caller::Thread { .. }))
                });
        if !reported {
            return;
        }
        match store.latest_text(id, &["assistant"]) {
            Ok(reply) => reply,
            Err(error) => {
                debug!(thread = %id, error = format!("{error:#}"), "reading the reply to report PR status");
                None
            }
        }
    };
    if let Some(reply) = reply {
        prefetch(core, id, &reply).await;
    }
}

/// Reads the GitHub list of every owner in `owners` with `read`
/// concurrently until `deadline`. An owner whose read fails or does not
/// finish by then waits `LISTING_RETRY` before `prefetch` asks again, so
/// messages that follow never wait on the same stalled list.
pub async fn read_listings<F, Fut>(owners: Vec<String>, deadline: Instant, read: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Vec<String>>>,
{
    let reads = owners.into_iter().map(|owner| {
        let read = read(owner.clone());
        async move {
            let read = match tokio::time::timeout_at(deadline, read).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(_) => Err(timed_out()),
            };
            (owner, read)
        }
    });
    let read = futures_util::future::join_all(reads).await;
    let mut failed = LISTING_FAILED.lock();
    for (owner, read) in read {
        match read {
            Ok(()) => failed.remove(&owner),
            Err(error) => {
                debug!(%owner, %error, "reading an owner's repositories for PR references");
                failed.insert(owner, std::time::Instant::now())
            }
        };
    }
}

/// Reads every URL with `read` concurrently until `deadline` and remembers
/// each record or error for `pr_report`.
pub async fn fetch<F, Fut>(urls: Vec<String>, deadline: Instant, read: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    let reads = urls.into_iter().map(|url| {
        let read = read(url.clone());
        async move {
            let record = match tokio::time::timeout_at(deadline, read).await {
                Ok(Ok(record)) => Ok(record),
                Ok(Err(error)) => Err(clip_error(&format!("{error:#}"))),
                Err(_) => Err(timed_out()),
            };
            (url, record)
        }
    });
    let read = futures_util::future::join_all(reads).await;
    let now = Utc::now();
    let mut fetched = FETCHED.lock();
    fetched.retain(|_, checked| now - checked.at < KEEP);
    for (url, record) in read {
        fetched.insert(url.to_ascii_lowercase(), Checked { at: now, record });
    }
}

fn remember(urls: Vec<String>, record: Result<Value, String>) {
    let now = Utc::now();
    let mut fetched = FETCHED.lock();
    for url in urls {
        fetched.insert(
            url.to_ascii_lowercase(),
            Checked {
                at: now,
                record: record.clone(),
            },
        );
    }
}

fn timed_out() -> String {
    format!("GitHub did not answer within {}s", FETCH_TIMEOUT.as_secs())
}

fn clip_error(error: &str) -> String {
    let line = error
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(error)
        .trim();
    clip(line, ERROR_CHARS)
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// `PR owner/repo#N`: the repository is always named, so a PR of another
/// repository than the reader expects shows at a glance.
fn label(url: &str) -> String {
    let (base, number) = url.rsplit_once("/pull/").unwrap_or((url, ""));
    let path = base.strip_prefix("https://github.com/").unwrap_or(base);
    format!("PR {path}#{number}")
}

/// One PR's line from a `pr::Snapshot::record`, such as
/// `PR acme/widgets#185 · 21 passed · 1 failed (River Pilot / macOS build) · 0 pending ·
/// review required · CONFLICTING · head 7b92a94`.
/// A queued PR shows `in merge queue (position N)` in place of `mergeable`.
pub fn status_line(label: &str, record: &Value, age: TimeDelta) -> String {
    let text = |key: &str| record[key].as_str().unwrap_or_default();
    let mut parts = vec![label.to_owned()];
    let state = text("state");
    if !state.is_empty() && state != "OPEN" {
        parts.push(state.to_owned());
    }
    if record["isDraft"].as_bool().unwrap_or(false) {
        parts.push("draft".to_owned());
    }
    if state.is_empty() || state == "OPEN" {
        let checks = record["checkDetails"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let count =
            |wanted: &'static str| checks.iter().filter(move |check| check["state"] == wanted);
        parts.push(format!("{} passed", count("passed").count()));
        let failed: Vec<&str> = count("failed")
            .map(|check| check["name"].as_str().unwrap_or("check"))
            .collect();
        parts.push(if failed.is_empty() {
            "0 failed".to_owned()
        } else {
            format!(
                "{} failed ({})",
                failed.len(),
                clip(&failed.join(", "), FAILED_NAMES)
            )
        });
        parts.push(format!("{} pending", count("pending").count()));
        let decision = text("reviewDecision");
        if !decision.is_empty() {
            parts.push(decision.to_lowercase().replace('_', " "));
        }
        let queue = serde_json::from_value::<MergeQueue>(record["mergeQueue"].clone()).ok();
        let mergeable = text("mergeable");
        match queue {
            Some(MergeQueue::Queued { position, .. }) => parts.push(match position {
                Some(position) => format!("in merge queue (position {position})"),
                None => "in merge queue".to_owned(),
            }),
            ejected => {
                if !mergeable.is_empty() {
                    parts.push(mergeable.to_owned());
                }
                if let Some(ejected) = ejected {
                    parts.push(ejected.label());
                }
                if record["autoMerge"].is_object() {
                    parts.push("auto-merge armed".to_owned());
                }
            }
        }
    }
    let head = text("headRefOid");
    if !head.is_empty() {
        parts.push(format!("head {}", head.get(..7).unwrap_or(head)));
    }
    if age > FRESH {
        parts.push(format!("checked {} ago", ago(age)));
    }
    parts.join(" · ")
}

fn ago(age: TimeDelta) -> String {
    match age.num_seconds() {
        seconds if seconds < 120 => format!("{seconds}s"),
        seconds if seconds < 7200 => format!("{}m", seconds / 60),
        seconds => format!("{}h", seconds / 3600),
    }
}
