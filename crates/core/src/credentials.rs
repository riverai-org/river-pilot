//! Keeping the credentials a repository's configuration can carry on the
//! host that has them.
//!
//! A remote URL can hold a token or a password (`https://user:token@host/`,
//! `https://host/repo?access_token=...`), or be a whole command line
//! (`ext::sshpass -p secret ssh ...`), and git prints remote URLs in its
//! messages. What git and gh print is split by purpose:
//!
//! - **Words that leave the process** — stderr, error messages, a setup
//!   detail, a work log entry, a log line, a message to an agent, an answer
//!   to a linked host. Nothing reads git's words for credentials, which
//!   free text can carry in too many ways. Whether they are passed on at
//!   all is decided from the repository's configuration instead: when it
//!   could put a credential in them (`Reason`), they are withheld, and the
//!   message says what kind of thing holds one (a remote, a submodule, a
//!   setting) and why, never its name or URL: a name is the user's own
//!   text, and can hold or be a credential itself. Every
//!   git and gh process River Pilot starts in a repository (`workflow::run_raw`,
//!   `thread_diff`, `migrate`) runs in one of River Pilot's own operations
//!   (`Operation`), which reads the configuration before its first command
//!   there (`reading_before`) and shares that reading with its later ones,
//!   and hands its stderr through `Before::stderr`, which reads git's own
//!   answer for every remote again; either one's reason withholds. A
//!   configuration that cannot be read withholds too.
//!   Where words are kept or sent they are `scrub`bed of any URL's
//!   credentials as well: a setup detail when `Setup` serializes, a work
//!   log entry, the detail a snapshot restore writes as SQL, and an error
//!   logged, answered to a window or a linked host, or posted to an agent
//!   (`errors`). `credentials_tests` refuses a new place that starts git or
//!   gh on its own.
//! - **Data** — stdout, which code parses: refs, paths, patches, a remote's
//!   URL — is read as git printed it, since a replaced string would corrupt
//!   it. A remote URL River Pilot keeps, sends, compares or shows goes through
//!   `repository` first, a parser of the URL and scp-like forms that keeps
//!   only what names the repository; both sides of a comparison are in
//!   that form. Repository content (files, patches, commit messages) is
//!   the user's own, as are an agent's own shell commands.

use std::{collections::TryReserveError, time::Duration};

use river_pilot_harness::environment::Leftovers;

mod operation;

pub use operation::{Before, Operation};

/// The URL schemes whose user name ssh authenticates by key: it names the
/// account the repository is served under, and is kept. Compared without
/// allocating, as `try_scrub_into` must.
fn ssh(scheme: &str) -> bool {
    ["ssh", "git+ssh", "ssh+git"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
}

/// A user name that is a plain account name, not an encoded secret.
fn plain_user(user: &str) -> bool {
    !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

// Text here is cut only where `split_once`, `rsplit_once` or `before` cut
// it, never at an index worked out by arithmetic, so no text, however odd,
// can make a cut fall inside a character and panic.

/// `text` cut before the first of `stops`, or whole and nothing.
fn before<'a>(text: &'a str, stops: &[char]) -> (&'a str, &'a str) {
    // `find` gives the start of a character: a boundary.
    text.find(stops).map_or((text, ""), |at| text.split_at(at))
}

/// An address that goes in brackets, without them.
fn plain_address(address: &str) -> bool {
    !address.is_empty()
        && address
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
}

/// A host name, or an address in brackets.
fn plain_host(host: &str) -> bool {
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(address) => plain_address(address),
        None => plain_user(host),
    }
}

/// `host[:port]`, as a URL's authority holds it after its user part.
fn plain_host_port(authority: &str) -> bool {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (authority, None),
    };
    plain_host(host)
        && port.is_none_or(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// The schemes whose path names the same thing for every account: an
/// `http(s)` server answers a path whoever asks, while an ftp or ssh path
/// can start in the account's home.
fn http(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "git+http" | "git+https"
    )
}

/// The repository `remote` names, in a form that holds no credential, or
/// `None` when `remote` is not a form this can show is free of them. What
/// a fork sends to another host, what that host keeps, and what two
/// remotes are compared by. Nothing else is rewritten, so two remotes git
/// reads as different repositories stay different:
///
/// - `scheme://[user[:password]@]host[:port]/path`: an ssh URL keeps a
///   plain user name. Its whole user part is the account (git hands
///   `alice:pw` to ssh as the user name, `:` and all), so any other is
///   `None`. An `http(s)` URL loses its whole user part, which names no
///   part of the repository. Any other user part could (an ftp path can
///   start in the account's home), so a URL with one is `None`. A URL with
///   a query or fragment is `None`: a query can name the repository
///   (`?repo=alice`) as well as hold a token.
/// - `file://...` and a local path (`/...`, `./...`, `../...`, `~...`) are
///   paths, kept as they are: git reads `?`, `#` and `@` in them literally.
/// - git's scp-like `[user@]host:path` and `[user@][address]:path`, kept as
///   they are when the user is a plain name and the path holds no `:`,
///   `?`, `#` or `\`.
/// - Anything else (`ext::` and `fd::` transports, Windows paths, a remote
///   with whitespace or a malformed authority) is `None`.
pub fn repository(remote: &str) -> Option<String> {
    if remote.is_empty() || remote.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if let Some((scheme, rest)) = remote.split_once("://") {
        let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        if !scheme_ok {
            return None;
        }
        // Git's own transports decode a URL whole before they split it: an
        // escape that becomes a delimiter in the authority moves where its
        // parts end, and the URL names what this cannot tell.
        if !curl(scheme) && moves_a_delimiter(before(rest, &['/']).0) {
            return None;
        }
        if scheme.eq_ignore_ascii_case("file") {
            // A path, kept as it is (git reads `?`, `#` and `@` in it
            // literally), after an authority without a user part: git
            // ignores one there, and it is a credential's place all the same.
            let (authority, path) = before(rest, &['/']);
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            if !(host.is_empty() || plain_host_port(host)) {
                return None;
            }
            return Some(format!("{scheme}://{host}{path}"));
        }
        let (authority, tail) = before(rest, &['/', '?', '#']);
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host_port)) => (Some(user), host_port),
            None => (None, authority),
        };
        if !plain_host_port(host_port) {
            return None;
        }
        let user = match user {
            None => None,
            Some(user) => {
                // ssh is handed the whole user part as the account name,
                // `:` and all: only a plain one is kept, whole.
                if ssh(scheme) && plain_user(user) {
                    Some(user)
                } else if http(scheme) {
                    None
                } else {
                    // Without its user part this URL could name another
                    // account's repository, which `checkout_of` would take.
                    return None;
                }
            }
        };
        // A query can name the repository (`?repo=alice`) as well as hold a
        // token, and nothing tells which: a URL with one, or with a
        // fragment, is not vouched for rather than taken for another.
        if tail.contains(['?', '#']) {
            return None;
        }
        return Some(match user {
            Some(user) => format!("{scheme}://{user}@{host_port}{tail}"),
            None => format!("{scheme}://{host_port}{tail}"),
        });
    }
    if remote.starts_with(['/', '~']) || remote.starts_with("./") || remote.starts_with("../") {
        return Some(remote.to_owned());
    }
    // git's scp-like form: a `:` before any `/`, after an optional plain
    // user and a host or a bracketed address.
    let (user, rest) = match remote.split_once('@') {
        Some((user, rest)) if !user.contains([':', '/', '[']) => (Some(user), rest),
        _ => (None, remote),
    };
    let (host_ok, path) = match rest.strip_prefix('[') {
        Some(bracketed) => {
            let (address, after) = bracketed.split_once(']')?;
            (plain_address(address), after.strip_prefix(':')?)
        }
        None => {
            let (host, path) = rest.split_once(':')?;
            (plain_user(host), path)
        }
    };
    let user_ok = user.is_none_or(plain_user);
    let path_ok = !path.is_empty() && !path.contains([':', '?', '#', '\\']);
    (user_ok && host_ok && path_ok).then(|| remote.to_owned())
}

/// A part of a text that holds a credential. `[redacted]` stands for it,
/// or nothing when it is `drop`: a URL's user part, which leaves no trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Span {
    start: usize,
    end: usize,
    drop: bool,
}

/// The parts of every `scheme://` URL in `text` that hold a credential: its
/// user part with its `@` (an ssh URL keeps a plain user name, and loses
/// only what follows it), and each piece of its query and fragment, name
/// and value alike, as a token can stand in either. A fragment that only
/// names a place on a page (`#L12`, `#issuecomment-1`) is kept. A URL runs
/// from its scheme to the next whitespace, so a quote, parenthesis, colon
/// or any other character inside it never ends it early: when one ends it
/// in fact (`<https://host>,user@host`), what follows is taken for its
/// user part too, rather than a credential left. Every `://` starts one, a
/// URL inside another's run included; it ends where that run does, and
/// shares its query and fragment, whose pieces are taken once. So `text`
/// is read once, however many URLs it holds. Its one allocation, the list
/// of spans, grows fallibly (`try_scrub_into`).
fn url_spans(text: &str) -> Result<Vec<Span>, TryReserveError> {
    let mut spans = Vec::new();
    // The run of the last URL that was not inside another, and where its
    // query or fragment starts, as offsets in `text`.
    let mut outer: Option<(usize, Option<usize>)> = None;
    // Where `rest` starts in `text`: the sum of the lengths of slices cut
    // from it, each at a character's boundary.
    let mut offset = 0;
    let mut rest = text;
    while let Some((head, after)) = rest.split_once("://") {
        // The scheme is the characters a scheme can hold right before
        // `://`; whatever comes before them can be any character.
        // `trim_end_matches` ends at a character's boundary.
        let (_, scheme) = head.split_at(
            head.trim_end_matches(|c: char| {
                c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
            })
            .len(),
        );
        let run_start = offset + head.len() + "://".len();
        // On from just after this `://`, so a URL inside this one's run is
        // read too.
        offset = run_start;
        rest = after;
        let inside = outer.filter(|(run_end, _)| run_start < *run_end);
        if let Some((_, Some(extra_start))) = inside
            && run_start >= extra_start
        {
            // In the query or fragment of the URL it is inside, every piece
            // of which is taken already.
            continue;
        }
        let run_end = match inside {
            Some((run_end, _)) => run_end,
            None => run_start + after.find(char::is_whitespace).unwrap_or(after.len()),
        };
        // `run_start` follows `://` and `run_end` is where whitespace or
        // `text` begins or ends: both are boundaries.
        let run = text.get(run_start..run_end).unwrap_or_default();
        // The user part ends at the last `@` before the path's first `/`.
        let (hostpart_start, hostpart) = match before(run, &['/']).0.rsplit_once('@') {
            Some((user, _)) => {
                let at = run_start + user.len();
                let name = user.split(':').next().unwrap_or_default();
                if ssh(scheme) && plain_user(name) {
                    if user.len() > name.len() {
                        push(
                            &mut spans,
                            Span {
                                start: run_start + name.len(),
                                end: at,
                                drop: true,
                            },
                        )?;
                    }
                } else {
                    push(
                        &mut spans,
                        Span {
                            start: run_start,
                            end: at + '@'.len_utf8(),
                            drop: true,
                        },
                    )?;
                }
                // `user` is where `run` starts, so its length is a boundary.
                let (_, from_at) = run.split_at(user.len());
                (
                    at + '@'.len_utf8(),
                    from_at.strip_prefix('@').unwrap_or(from_at),
                )
            }
            None => (run_start, run),
        };
        if inside.is_some() {
            // Its query and fragment are the outer URL's, taken already.
            continue;
        }
        let (location, extra) = before(hostpart, &['?', '#']);
        let extra_start = hostpart_start + location.len();
        outer = Some((run_end, (!extra.is_empty()).then_some(extra_start)));
        // Each piece of the query and fragment, between `?`, `#`, `&` and
        // `;`, and the separator before it.
        let mut piece_start = 0;
        let mut separator = ' ';
        let mut close = |piece_start: usize,
                         piece_end: usize,
                         separator: char|
         -> Result<(), TryReserveError> {
            let piece = extra.get(piece_start..piece_end).unwrap_or_default();
            if !piece.is_empty() && !(separator == '#' && anchor(piece)) {
                push(
                    &mut spans,
                    Span {
                        start: extra_start + piece_start,
                        end: extra_start + piece_end,
                        drop: false,
                    },
                )?;
            }
            Ok(())
        };
        for (at, c) in extra.char_indices() {
            if matches!(c, '?' | '#' | '&' | ';') {
                close(piece_start, at, separator)?;
                piece_start = at + c.len_utf8();
                separator = c;
            }
        }
        close(piece_start, extra.len(), separator)?;
    }
    Ok(spans)
}

/// Pushes `span` onto `spans`, failing rather than aborting when there is no
/// memory for it.
fn push(spans: &mut Vec<Span>, span: Span) -> Result<(), TryReserveError> {
    spans.try_reserve(1)?;
    spans.push(span);
    Ok(())
}

/// Appends `piece` to `out`, failing rather than aborting when there is no
/// memory for it.
fn push_str(out: &mut String, piece: &str) -> Result<(), TryReserveError> {
    out.try_reserve(piece.len())?;
    out.push_str(piece);
    Ok(())
}

/// `text` with every span taken out in one pass over `text` as it is,
/// appended to `out`. Spans that overlap or touch become one, so no
/// replacement hides part of another and nothing is matched against a
/// replacement. One that only drops (a user part) leaves nothing; any other
/// leaves `[redacted]`. Spans are sorted and merged in place, and `out`
/// grows fallibly (`try_scrub_into`).
fn without_spans(
    text: &str,
    mut spans: Vec<Span>,
    out: &mut String,
) -> Result<(), TryReserveError> {
    spans.sort_unstable();
    // `next` is dropped into `last`, the span kept before it, when they
    // overlap or touch.
    spans.dedup_by(|next, last| {
        let overlaps = next.start <= last.end;
        if overlaps {
            last.end = last.end.max(next.end);
            last.drop &= next.drop;
        }
        overlaps
    });
    // Room for `text` at once, as the scrubbed text is about as long.
    out.try_reserve(text.len())?;
    // Every span starts and ends where a match or a cut of `text` does, at
    // a character's boundary; `get` takes nothing rather than panic if one
    // did not.
    let mut from = 0;
    for span in spans {
        push_str(out, text.get(from..span.start).unwrap_or_default())?;
        if !span.drop {
            push_str(out, "[redacted]")?;
        }
        from = span.end;
    }
    push_str(out, text.get(from..).unwrap_or_default())
}

/// `text` with the credentials of every `scheme://` URL in it taken out
/// (`url_spans`).
pub fn scrub(text: &str) -> String {
    let mut out = String::new();
    if try_scrub_into(text, &mut out).is_err() {
        // As the infallible allocations this stands for would.
        std::alloc::handle_alloc_error(
            std::alloc::Layout::array::<u8>(text.len()).unwrap_or(std::alloc::Layout::new::<u8>()),
        );
    }
    out
}

/// `scrub`, appended to `out`, with every allocation it makes fallible: when
/// one fails, it returns the failure, having appended part of the scrubbed
/// text at most, never any of `text` unscrubbed. It allocates nothing else,
/// and formats nothing. For a panic hook (`river_pilot_daemon::panic_hook`), where
/// an allocation that fails must not abort the process.
pub fn try_scrub_into(text: &str, out: &mut String) -> Result<(), TryReserveError> {
    without_spans(text, url_spans(text)?, out)
}

/// A fragment that names a place on a page: a line (`L12`, `L3-L9`), or
/// lowercase words and digits joined by hyphens (`issuecomment-12`).
fn anchor(piece: &str) -> bool {
    let line = piece.strip_prefix('L').is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '-' | 'L'))
    });
    line || (!piece.is_empty()
        && piece.len() <= 40
        && piece
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && piece.contains('-'))
}

/// Why what git or gh prints in a repository is withheld: something in its
/// configuration or River Pilot's environment that git can print, said by what
/// kind of thing it is, never by a name the user chose or what it holds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reason {
    /// What kind of thing holds it: "a remote", "a submodule", a setting's
    /// fixed key, a variable git defines.
    subject: &'static str,
    why: Why,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Why {
    /// A user name, token or password in a URL.
    UserPart,
    /// A query or fragment in a URL, either of which can hold a token.
    Query,
    /// A line break or other control character in a URL, which git prints
    /// split over lines.
    Control,
    /// An escape git decodes into a delimiter before it splits the URL.
    Escape,
    /// A form that cannot be checked: a transport command (`ext::`), or one
    /// that does not parse.
    Form,
    /// `http.extraHeader`, which can carry an `Authorization` header.
    Header,
    /// A variable that makes git or gh print what it sends.
    Tracing,
    /// A `credential.*` user name, which git prints in the URL it asks a
    /// password for, and which can be a token.
    UserName,
    /// A command git runs through the shell (`core.sshCommand`, an askpass,
    /// a proxy, a credential helper): a shell's error starts with the whole
    /// command, and the command itself can print what it was given.
    Command,
    /// A command ssh's own configuration runs (`ProxyCommand`,
    /// `LocalCommand`, `KnownHostsCommand`): the shell running it can echo
    /// the whole command, and the command can print what it was given.
    SshCommand,
    /// ssh's `LogLevel` at a debug level, at which ssh prints the commands
    /// it runs.
    SshDebug,
    /// `ssh -G` could not read ssh's configuration for a remote's host.
    SshUnread,
    /// ssh's effective `User` is not a plain account name: ssh prints it
    /// in its messages (`user@host: Permission denied`).
    SshUser,
    /// Git could not answer for the repository's remotes.
    Unread,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let subject = &self.subject;
        let (what, fix) = match self.why {
            Why::UserPart => (
                "has a user name, token or password in its URL",
                "move it to a credential helper",
            ),
            Why::Query => (
                "has a query or fragment in its URL, which can hold a token",
                "move any token to a credential helper",
            ),
            Why::Control => (
                "has a line break or other control character in its URL",
                "remove it",
            ),
            Why::Escape => (
                "has an escape in its URL that git decodes into a delimiter",
                "write the URL without it",
            ),
            Why::Form => (
                "is in a form River Pilot cannot check for credentials",
                "use an https or ssh URL",
            ),
            Why::Header => (
                "is set, and can carry an Authorization header",
                "use a credential helper instead",
            ),
            Why::Tracing => (
                "is on, and makes git print what it runs and sends",
                "turn it off for River Pilot",
            ),
            Why::UserName => (
                "is set, and git prints it in the URL it asks a password for",
                "move it to a credential helper",
            ),
            Why::Command => (
                "is set, and git can print the command it runs",
                "keep any secret out of it, in a credential helper or a file it reads",
            ),
            Why::SshCommand => (
                "is set, and ssh or the shell running it can print the command",
                "keep any secret out of it, in a file it reads",
            ),
            Why::SshDebug => (
                "is a debug level, at which ssh prints the commands it runs",
                "set it to `INFO` or lower for River Pilot",
            ),
            Why::SshUnread => ("could not be read with `ssh -G`", "check it with `ssh -G`"),
            Why::SshUser => (
                "is not a plain account name, and ssh prints it in its messages",
                "use a plain account name and keep any secret out of it",
            ),
            Why::Unread => ("could not list the repository's remotes", "try again"),
        };
        // Where to look, since the message names none of them.
        let look = if subject.contains("submodule") {
            "; `git config --get-regexp '^submodule\\..*\\.url$'` lists the submodules"
        } else if subject.contains("remote") {
            "; `git remote -v` lists the remotes"
        } else if subject.starts_with("ssh's") {
            "; `ssh -G` and a remote's host show it"
        } else {
            ""
        };
        write!(f, "{subject} {what}; {fix}{look}")
    }
}

impl Reason {
    fn new(subject: &'static str, why: Why) -> Self {
        Self { subject, why }
    }
}

/// Why git could print a credential from `remote`, a URL as git reads it,
/// or `None` when it holds no credential's place: a local path, or a URL
/// whose only user part is a plain ssh account. A user name over https can
/// be a token, so any is a reason.
fn reason_of(remote: &str) -> Option<Why> {
    if remote.chars().any(char::is_control) {
        return Some(Why::Control);
    }
    if remote.is_empty() {
        return None;
    }
    if local_path(remote) {
        // Git reads a local path whole and quotes it whole, so a URL that
        // lost its scheme's colon (`https//user:pw@host/r`) is one. A path
        // holding where a URL keeps credentials (`@`, `?`, `#`), what
        // parts a user from a password (`:`, past a Windows drive), or an
        // escape that can stand for either (`%40`) is one this cannot
        // check.
        let path = match remote.split_once(':') {
            Some((drive, rest))
                if cfg!(windows)
                    && drive.len() == 1
                    && drive.starts_with(|c: char| c.is_ascii_alphabetic()) =>
            {
                rest
            }
            _ => remote,
        };
        return path
            .contains(['@', '?', '#', ':', '%'])
            .then_some(Why::Form);
    }
    let Some((scheme, rest)) = remote.split_once("://") else {
        // Git's scp-like form `[user@]host:path`, or a transport
        // (`ext::...`, `fd::...`).
        if repository(remote).is_some() {
            return None;
        }
        return Some(if remote.contains(['?', '#']) {
            Why::Query
        } else if remote.contains('@') && !remote.contains("::") {
            Why::UserPart
        } else {
            Why::Form
        });
    };
    let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    if !scheme_ok {
        return Some(Why::Form);
    }
    let authority = before(rest, &['/']).0;
    if !curl(scheme) && moves_a_delimiter(authority) {
        return Some(Why::Escape);
    }
    if scheme.eq_ignore_ascii_case("file") {
        // A path follows, which git reads `?`, `#` and `@` in literally.
        if authority.contains('@') {
            return Some(Why::UserPart);
        }
        return (!(authority.is_empty() || plain_host_port(authority))).then_some(Why::Form);
    }
    let host_port = match authority.rsplit_once('@') {
        Some((user, _)) if !(ssh(scheme) && plain_user(user)) => return Some(Why::UserPart),
        Some((_, host_port)) => host_port,
        None => authority,
    };
    if rest.contains(['?', '#']) {
        return Some(Why::Query);
    }
    // An authority that is not a plain host and port (`user:pw%40host`,
    // whose `@` is escaped) is a form git rejects in a message that quotes
    // it whole.
    if !plain_host_port(host_port) || rest.contains(char::is_whitespace) {
        return Some(Why::Form);
    }
    None
}

/// Whether git reads `remote` as a local path: it has no `:`, a `/` comes
/// before its first `:`, or, on Windows only, it starts with a drive letter
/// (`C:\`). Elsewhere `h:/repo` is the ssh host `h`.
fn local_path(remote: &str) -> bool {
    let drive = cfg!(windows) && {
        let mut chars = remote.chars();
        matches!(
            (chars.next(), chars.next(), chars.next()),
            (Some(letter), Some(':'), Some('\\' | '/')) if letter.is_ascii_alphabetic()
        )
    };
    match remote.find(':') {
        None => true,
        Some(colon) => drive || remote.find('/').is_some_and(|slash| slash < colon),
    }
}

/// Whether git reads URLs of `scheme` through curl (`http`, `https`, `ftp`,
/// `ftps`), which splits a URL before it decodes its parts, rather than its
/// own transports, which decode it whole first.
fn curl(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp" | "ftps" | "git+http" | "git+https"
    )
}

/// Whether decoding `raw`'s escapes adds a character that splits a URL or
/// ends an argument (`/`, `\`, `@`, `:`, `?`, `#`, `[`, `]`, whitespace or a
/// control character).
fn moves_a_delimiter(raw: &str) -> bool {
    let splits = |c: &char| {
        matches!(c, '/' | '\\' | '@' | ':' | '?' | '#' | '[' | ']')
            || c.is_whitespace()
            || c.is_control()
    };
    let decoded = String::from_utf8_lossy(&urlencoding::decode_binary(raw.as_bytes())).into_owned();
    decoded.chars().filter(splits).count() != raw.chars().filter(splits).count()
}

/// Whether `program` is git or gh, whose messages can quote a remote.
fn quotes_remotes(program: &str) -> bool {
    let name = std::path::Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    matches!(name, "git" | "gh")
}

/// The start of what stands for a message withheld (`withheld`).
pub const WITHHELD: &str = "[the message is withheld: ";

/// What stands for `program`'s message, withheld for `reasons`: each named,
/// with what to change to see git's messages here.
fn withheld(program: &str, reasons: &[Reason]) -> String {
    let mut named: Vec<String> = reasons.iter().map(Reason::to_string).collect();
    named.sort();
    named.dedup();
    format!(
        "{WITHHELD}{program} could print a credential here: {}]",
        named.join("; ")
    )
}

/// Whether a switch's value turns it on: anything but nothing, `0` or
/// `false`.
fn on(value: &str) -> bool {
    !matches!(value.to_ascii_lowercase().as_str(), "" | "0" | "false")
}

/// Whether a git trace target can write where git's words are. Only what
/// surely takes the trace elsewhere does not: off (nothing, `0`, `false`),
/// a socket (`af_unix:`), a descriptor from 3 to 9, or an absolute path to
/// a regular file, a directory, or nothing yet (git makes the file). `1`,
/// `2` and `true` are stderr, and so is a path to it (`/dev/stderr`,
/// `/dev/fd/2`, `/proc/self/fd/2`, a symlink or a device). A path under
/// `/dev` or `/proc`, or in a folder that leads there, counts whatever it
/// is here: it names the descriptors of whoever opens it, git's own
/// stderr for git, which River Pilot's own look at it cannot see.
fn reaches_stderr(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    if !on(&lower) || lower.starts_with("af_unix:") {
        return false;
    }
    if matches!(lower.as_str(), "3" | "4" | "5" | "6" | "7" | "8" | "9") {
        return false;
    }
    let path = std::path::Path::new(target);
    if !path.is_absolute() {
        return true;
    }
    let devices = |path: &std::path::Path| path.starts_with("/dev") || path.starts_with("/proc");
    if devices(path)
        || path
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .is_some_and(|parent| devices(&parent))
    {
        return true;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => !(metadata.is_file() || metadata.is_dir()),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The variables that make `program`, git or gh, print what it sends into
/// its words, set in River Pilot's environment or `envs`: git's trace targets
/// (`GIT_TRACE`, `GIT_TRACE_*` but the `_REDACT` switches, `GIT_TRACE2`,
/// `GIT_TRACE2_EVENT`, `GIT_TRACE2_PERF`) that write to stderr,
/// `GIT_CURL_VERBOSE`, gh's `GH_DEBUG`, and for gh its older `DEBUG`.
fn tracing(program: &str, envs: &[(&str, &str)]) -> Vec<Reason> {
    let inherited =
        std::env::vars_os().filter(|(name, _)| !crate::workflow::is_kept_from_git(name));
    env_reasons(program, inherited, envs)
}

/// `tracing`'s reasons in the variables `inherited` (the process's own) and
/// `envs`. A value that is not UTF-8 is judged as one that cannot be read,
/// U+FFFD, which every rule withholds for: git still hands its bytes on.
/// A name git reads is ASCII, so one that is not UTF-8 is none of them.
pub(crate) fn env_reasons(
    program: &str,
    inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    envs: &[(&str, &str)],
) -> Vec<Reason> {
    let gh = std::path::Path::new(program)
        .file_stem()
        .is_some_and(|name| name == "gh");
    // A trace target counts where it writes to stderr; a switch counts on.
    let traces = |name: &str, value: &str| {
        let target = matches!(
            name,
            "GIT_TRACE" | "GIT_TRACE2" | "GIT_TRACE2_EVENT" | "GIT_TRACE2_PERF"
        ) || (name.starts_with("GIT_TRACE_") && !name.ends_with("_REDACT"));
        // Git turns curl's tracing on whenever `GIT_CURL_VERBOSE` is there,
        // whatever it holds.
        let switch = matches!(name, "GH_DEBUG") || (gh && name == "DEBUG");
        (target && reaches_stderr(value))
            || (switch && on(value))
            || name == "GIT_CURL_VERBOSE"
            || (name == "GCM_TRACE" && gcm_reaches_stderr(value))
    };
    let mut found = Vec::new();
    let mut judge = |name: &str, value: &str| {
        if traces(name, value) {
            found.push(Reason::new(variable(name), Why::Tracing));
        }
        found.extend(
            command_variable(name, value).map(|subject| Reason::new(subject, Why::Command)),
        );
    };
    for (name, value) in inherited {
        let Some(name) = name.to_str() else {
            continue;
        };
        judge(name, value.to_str().unwrap_or("\u{fffd}"));
    }
    for (name, value) in envs {
        judge(name, value);
    }
    found
}

/// What names `name`, a variable git takes a command from, when its
/// `value` can put that command in git's words: `GIT_SSH_COMMAND` unless a
/// plain `ssh` (`plain_ssh`), `GIT_SSH` unless `ssh`, `plink` or
/// `tortoiseplink` (which git runs without a shell, but names in its
/// error), an askpass but a known one (`known_askpass`), and any proxy
/// command.
pub(crate) fn command_variable(name: &str, value: &str) -> Option<&'static str> {
    if value.is_empty() {
        return None;
    }
    match name {
        "GIT_SSH_COMMAND" => {
            (!plain_ssh(value) && value.trim() != "false").then_some("`GIT_SSH_COMMAND`")
        }
        "GIT_SSH" => {
            let base = std::path::Path::new(value)
                .file_name()
                .and_then(|base| base.to_str())
                .unwrap_or_default();
            (!matches!(base, "ssh" | "plink" | "tortoiseplink")).then_some("`GIT_SSH`")
        }
        "GIT_ASKPASS" => (!known_askpass(value)).then_some("`GIT_ASKPASS`"),
        "SSH_ASKPASS" => (!known_askpass(value)).then_some("`SSH_ASKPASS`"),
        "GIT_PROXY_COMMAND" => Some("`GIT_PROXY_COMMAND`"),
        _ => None,
    }
}

/// Whether `askpass`, a `core.askPass`, `GIT_ASKPASS` or `SSH_ASKPASS`, is
/// one a desktop or git sets: a bare name or an absolute path, nothing else
/// in it, whose program is `ksshaskpass`, `ssh-askpass`, `x11-ssh-askpass`,
/// `gnome-ssh-askpass`, `ssh-askpass-gnome`, `lxqt-openssh-askpass`,
/// `seahorse-ssh-askpass`, `git-gui--askpass` or `git-credential-manager`.
/// Git hands it only the prompt, so such a value holds no secret; desktops
/// set one for every program, so withholding for it would leave a user no
/// git words at all.
pub(crate) fn known_askpass(askpass: &str) -> bool {
    const KNOWN: [&str; 9] = [
        "ksshaskpass",
        "ssh-askpass",
        "x11-ssh-askpass",
        "gnome-ssh-askpass",
        "ssh-askpass-gnome",
        "lxqt-openssh-askpass",
        "seahorse-ssh-askpass",
        "git-gui--askpass",
        "git-credential-manager",
    ];
    if askpass.is_empty()
        || askpass.chars().any(|c| c.is_whitespace() || c.is_control())
        || askpass.contains(['\'', '"', '\\', '$', '`', ';', '|', '&', '<', '>', '(', ')'])
    {
        return false;
    }
    let base = std::path::Path::new(askpass)
        .file_name()
        .and_then(|base| base.to_str())
        .unwrap_or_default();
    KNOWN.contains(&base) && (askpass == base || askpass.starts_with('/'))
}

/// Whether `command`, a `core.sshCommand` or `GIT_SSH_COMMAND`, is a plain
/// `ssh` git can print without a secret: words split at whitespace, none
/// quoted, escaped or holding a backtick, `;|&<>` or a `$` but a `$HOME/`
/// that starts a path, the first `ssh` or an absolute path to it, then
/// only `-i` or `-F` with a path, `-p` with a port, `-4`, `-6`, `-q`,
/// `-T`, and `-o` options (`ssh_option`), as `-o Key=Value` or
/// `-oKey=Value`. Not `-v`: ssh's debug output prints the commands its
/// config runs (`Executing proxy command: exec ...`), whose words can hold
/// a password. Anything else is a command this cannot vouch for.
pub(crate) fn plain_ssh(command: &str) -> bool {
    // `$HOME/` may start a path, which the checks below then judge as one.
    let command = command.replace(" $HOME/", " ~/").replace("=$HOME/", "=~/");
    if command.contains(['\'', '"', '\\', '$', '`', ';', '|', '&', '<', '>'])
        || command.chars().any(char::is_control)
    {
        return false;
    }
    let mut words = command.split_ascii_whitespace();
    let program = words.next().unwrap_or_default();
    let program_ok = {
        let is_ssh_name =
            |name: &str| name == "ssh" || (cfg!(windows) && name.eq_ignore_ascii_case("ssh.exe"));
        let is_abs = program.starts_with('/')
            || (cfg!(windows) && std::path::Path::new(program).is_absolute());
        is_ssh_name(program)
            || (is_abs
                && std::path::Path::new(program)
                    .file_name()
                    .and_then(|base| base.to_str())
                    .is_some_and(is_ssh_name))
    };
    if !program_ok {
        return false;
    }
    let path = |word: Option<&str>| word.is_some_and(|word| !word.is_empty());
    while let Some(word) = words.next() {
        let ok = match word {
            "-i" | "-F" => path(words.next()),
            "-p" => words
                .next()
                .is_some_and(|port| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())),
            "-4" | "-6" | "-q" | "-T" => true,
            "-o" => words.next().is_some_and(ssh_option),
            _ => word
                .strip_prefix("-o")
                .is_some_and(|option| !option.is_empty() && ssh_option(option)),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Whether `option`, an ssh `Key=Value`, is one whose value is a number,
/// one of its fixed words (any case) or a path, so holds no secret:
/// `IdentitiesOnly`, `BatchMode`, `PasswordAuthentication`,
/// `PubkeyAuthentication`, `StrictHostKeyChecking`, `LogLevel`,
/// `PreferredAuthentications`, `AddKeysToAgent`, `ControlMaster`,
/// `ControlPersist`, `ConnectTimeout`, `ServerAliveInterval`,
/// `ServerAliveCountMax`, `ConnectionAttempts`, and the paths
/// `IdentityFile`, `UserKnownHostsFile`, `IdentityAgent`, `ControlPath`
/// and `CertificateFile`.
fn ssh_option(option: &str) -> bool {
    let Some((key, value)) = option.split_once('=') else {
        return false;
    };
    let word = value.to_ascii_lowercase();
    let yes_no = matches!(word.as_str(), "yes" | "no");
    let number = !value.is_empty() && value.chars().all(|c| c.is_ascii_digit());
    // A time: digits, each run of them maybe followed by s, m, h, d or w.
    let time = value.starts_with(|c: char| c.is_ascii_digit())
        && word
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 's' | 'm' | 'h' | 'd' | 'w'));
    match key.to_ascii_lowercase().as_str() {
        "identitiesonly" | "batchmode" | "passwordauthentication" | "pubkeyauthentication" => {
            yes_no
        }
        "stricthostkeychecking" => matches!(word.as_str(), "yes" | "no" | "accept-new" | "ask"),
        // Not `debug*`, which prints the commands ssh's config runs.
        "loglevel" => matches!(
            word.as_str(),
            "quiet" | "fatal" | "error" | "info" | "verbose"
        ),
        "preferredauthentications" => {
            !value.is_empty()
                && word.split(',').all(|method| {
                    matches!(
                        method,
                        "publickey"
                            | "password"
                            | "keyboard-interactive"
                            | "gssapi-with-mic"
                            | "hostbased"
                    )
                })
        }
        "addkeystoagent" => matches!(word.as_str(), "yes" | "no" | "ask" | "confirm") || time,
        "controlmaster" => matches!(word.as_str(), "yes" | "no" | "ask" | "auto" | "autoask"),
        "controlpersist" => yes_no || time,
        "connecttimeout" | "serveraliveinterval" | "serveralivecountmax" | "connectionattempts" => {
            number
        }
        "identityfile" | "userknownhostsfile" | "identityagent" | "controlpath"
        | "certificatefile" => !value.is_empty(),
        _ => false,
    }
}

/// Whether `helper`, a `credential.helper` value, is one git's and its
/// common helpers' own: `store`, `cache`, `osxkeychain`, `libsecret`,
/// `wincred`, `manager`, `manager-core`, `oauth` or `netrc` by name or by
/// the absolute path of their `git-credential-*` program, with only the
/// options `helper_options` lets it have, or gh's or GitLab's `!gh auth
/// git-credential` with the program by name or absolute path, or River Pilot's
/// own for a gist. Any other helper, a shell one (`!...`) above all, is a
/// command that can hold a secret.
pub(crate) fn known_helper(helper: &str) -> bool {
    if helper == crate::share_github::GIST_LOGIN {
        return true;
    }
    // Git hands every helper to the shell: nothing in one may be a shell's
    // own syntax.
    let plain = |text: &str| {
        text.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    ' ' | '.' | '_' | '-' | '/' | '=' | ':' | '+' | '~' | '@' | ',' | '%'
                )
        })
    };
    if let Some(shell) = helper.strip_prefix('!') {
        if !plain(shell) {
            return false;
        }
        let mut words = shell.split(' ').filter(|word| !word.is_empty());
        // gh's and GitLab's CLI, which `auth setup-git` writes.
        let cli = words.next().is_some_and(|program| {
            let is_abs = program.starts_with('/')
                || (cfg!(windows) && std::path::Path::new(program).is_absolute());
            let file_name = std::path::Path::new(program)
                .file_name()
                .and_then(|base| base.to_str())
                .unwrap_or_default();
            ["gh", "glab"].iter().any(|cli| {
                let exe = format!("{cli}.exe");
                let matches_name =
                    |s: &str| s == *cli || (cfg!(windows) && s.eq_ignore_ascii_case(&exe));
                matches_name(program) || (is_abs && matches_name(file_name))
            })
        });
        return cli && words.collect::<Vec<_>>() == ["auth", "git-credential"];
    }
    if !plain(helper) {
        return false;
    }
    let mut words = helper.split(' ').filter(|word| !word.is_empty());
    let program = words.next().unwrap_or_default();
    let base = std::path::Path::new(program)
        .file_name()
        .and_then(|base| base.to_str())
        .unwrap_or_default();
    let base_stem = if cfg!(windows) {
        base.strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".EXE"))
            .unwrap_or(base)
    } else {
        base
    };
    let name = base_stem
        .strip_prefix("git-credential-")
        .unwrap_or(base_stem);
    let is_abs =
        program.starts_with('/') || (cfg!(windows) && std::path::Path::new(program).is_absolute());
    (program == name || (cfg!(windows) && program.eq_ignore_ascii_case(base)) || is_abs)
        && helper_options(name, words)
}

/// What a helper's option takes after it, as `--option value` or
/// `--option=value`.
#[derive(Clone, Copy)]
enum Takes {
    Nothing,
    Number,
    Path,
}

/// Whether `args` are only options the known helper `name` takes that say
/// where it keeps credentials or for how long: `store --file`, `cache
/// --timeout` or `--socket`, and `netrc -f`, `--file` or `-k`. Any other,
/// a debugging or verbose switch above all, can print them: `netrc -d`
/// writes each password it finds to stderr, which git passes on. A name
/// that is no known helper has none.
fn helper_options<'a>(name: &str, mut args: impl Iterator<Item = &'a str>) -> bool {
    let options: &[(&str, Takes)] = match name {
        "store" => &[("--file", Takes::Path)],
        "cache" => &[("--timeout", Takes::Number), ("--socket", Takes::Path)],
        "netrc" => &[
            ("-f", Takes::Path),
            ("--file", Takes::Path),
            ("-k", Takes::Nothing),
            ("--insecure", Takes::Nothing),
        ],
        "osxkeychain" | "libsecret" | "wincred" | "manager" | "manager-core" | "oauth" => &[],
        _ => return false,
    };
    while let Some(arg) = args.next() {
        let (option, inline) = match arg.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (arg, None),
        };
        let Some(&(_, takes)) = options.iter().find(|(known, _)| *known == option) else {
            return false;
        };
        let value = match (takes, inline) {
            (Takes::Nothing, None) => continue,
            (Takes::Nothing, Some(_)) => return false,
            (_, Some(value)) => value,
            (_, None) => match args.next() {
                Some(value) => value,
                None => return false,
            },
        };
        let fits = match takes {
            Takes::Number => !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
            _ => !value.is_empty() && !value.starts_with('-'),
        };
        if !fits {
            return false;
        }
    }
    true
}

/// Whether Git Credential Manager's trace target `value` (`GCM_TRACE`,
/// `credential.trace`) can write where git's words are, with what GCM
/// sends (and with `GCM_TRACE_SECRETS`, the secrets themselves): GCM writes
/// to stderr for `true` or `1` and to a file at a full path. Anything on
/// counts but an absolute path git's own rule (`reaches_stderr`) sends
/// elsewhere.
fn gcm_reaches_stderr(value: &str) -> bool {
    on(value) && !(value.starts_with('/') && !reaches_stderr(value))
}

/// Whether `command`, a remote's `uploadpack` or `receivepack`, is git's
/// own `program` (`git-upload-pack`, `git-receive-pack`), by name or by an
/// absolute path in plain characters; any other is a command that can hold
/// a secret.
fn stock_pack(command: &str, program: &str) -> bool {
    let plain = command
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    plain
        && (command == program
            || (command.starts_with('/')
                && std::path::Path::new(command)
                    .file_name()
                    .is_some_and(|base| base == program)))
}

/// What names the tracing variable `name`: itself when git or gh defines
/// it, and otherwise what kind it is, so no name a user chose is said.
fn variable(name: &str) -> &'static str {
    const DEFINED: [&str; 18] = [
        "`GIT_TRACE`",
        "`GIT_TRACE2`",
        "`GIT_TRACE2_EVENT`",
        "`GIT_TRACE2_PERF`",
        "`GIT_TRACE_CURL`",
        "`GIT_TRACE_CURL_NO_DATA`",
        "`GIT_TRACE_FSMONITOR`",
        "`GIT_TRACE_PACKET`",
        "`GIT_TRACE_PACKFILE`",
        "`GIT_TRACE_PACK_ACCESS`",
        "`GIT_TRACE_PERFORMANCE`",
        "`GIT_TRACE_REFS`",
        "`GIT_TRACE_SETUP`",
        "`GIT_TRACE_SHALLOW`",
        "`GIT_CURL_VERBOSE`",
        "`GH_DEBUG`",
        "`DEBUG`",
        "`GCM_TRACE`",
    ];
    DEFINED
        .into_iter()
        .find(|defined| defined.trim_matches('`') == name)
        .unwrap_or("a `GIT_TRACE_*` variable")
}

/// A reading of the configuration, `None` when it could not be read.
pub type Found = Option<Reading>;

/// How long the reading before a command may take: past it the command's
/// words are withheld, and the command's own time is untouched.
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-25): the reading takes about 2 ms, and one past 5 s withholds
/// the command's words without delaying the command.
const START_LIMIT: Duration = Duration::from_secs(5);

/// The reasons in the configuration of the repository at `cwd`, read before
/// `program` starts with `envs`, and with the same environment, so it is
/// the configuration git reads: what `git config` lists
/// (`config_reasons`), and git's own URLs for each remote defined the old
/// way, in a file (`legacy_names`), which the listing does not hold.
/// Nothing to read for another program. A credential in the configuration
/// when the command starts and taken out while it runs is caught here, and
/// one put in while it runs by the reading after it (`stderr`); only one
/// put in between this reading and the command's start and taken out
/// again before it fails is in neither. The URLs each config remote uses,
/// rewrites applied, are read too (`USED_ARGS`): a rewrite can put a
/// credential together from parts neither holds. Three git processes, run
/// together (about 2 ms), and one per URL kind of each legacy remote,
/// which most repositories have none of; `None`, which withholds, past
/// `START_LIMIT`.
async fn reading_before(program: &str, cwd: &str, envs: &[(&str, &str)]) -> Found {
    if !quotes_remotes(program) {
        return Some(Reading::default());
    }
    tokio::time::timeout(START_LIMIT, Box::pin(read_at_start(cwd, envs)))
        .await
        .unwrap_or(None)
}

/// A reading of its own, as an `Operation`'s first command in `cwd` takes
/// it (`reading_before`): for the tests, which check one command at a time.
#[cfg(test)]
pub async fn at_start(program: &str, cwd: &str, envs: &[(&str, &str)]) -> Found {
    reading_before(program, cwd, envs).await
}

/// `at_start`'s reading, unbounded.
async fn read_at_start(cwd: &str, envs: &[(&str, &str)]) -> Found {
    let (config, legacy, used) = tokio::join!(
        Box::pin(git_output(cwd, &CONFIG_ARGS, envs)),
        Box::pin(git_output(cwd, &LEGACY_ARGS, envs)),
        Box::pin(git_output(cwd, &USED_ARGS, envs))
    );
    let (status, listing) = config?;
    if !config_read(status) {
        return None;
    }
    let legacy = legacy?;
    let (mut used_lines, mut remotes) = (Vec::new(), Vec::new());
    if legacy.0.success() {
        used_lines = answer(used?)?;
        for name in legacy_names(cwd, &answer(legacy)?)? {
            let mut found = Vec::new();
            for args in url_args(&name) {
                found.extend(urls(Box::pin(git_output(cwd, &args, envs)).await?)?);
            }
            remotes.push((name, found));
        }
    }
    Some(Reading::of(&listing, &used_lines, remotes))
}

/// `at_start` for a caller that cannot await.
#[cfg(test)]
pub fn at_start_blocking(program: &str, cwd: &str, envs: &[(&str, &str)]) -> Found {
    reading_before_blocking(program, cwd, envs)
}

/// `reading_before` for a caller that cannot await.
fn reading_before_blocking(program: &str, cwd: &str, envs: &[(&str, &str)]) -> Found {
    if !quotes_remotes(program) {
        return Some(Reading::default());
    }
    let (status, listing) = git_output_blocking(cwd, &CONFIG_ARGS, envs)?;
    if !config_read(status) {
        return None;
    }
    let legacy = git_output_blocking(cwd, &LEGACY_ARGS, envs)?;
    let (mut used_lines, mut remotes) = (Vec::new(), Vec::new());
    if legacy.0.success() {
        used_lines = answer(git_output_blocking(cwd, &USED_ARGS, envs)?)?;
        for name in legacy_names(cwd, &answer(legacy)?)? {
            let mut found = Vec::new();
            for args in url_args(&name) {
                found.extend(urls(git_output_blocking(cwd, &args, envs)?)?);
            }
            remotes.push((name, found));
        }
    }
    Some(Reading::of(&listing, &used_lines, remotes))
}

/// Every reason in a reading: the config's `listing`, what `git remote -v`
/// printed (`used_lines`) and the URLs git answered for each of `remotes`.
fn all_reasons(
    listing: &[u8],
    used_lines: &[String],
    remotes: &[(String, Vec<String>)],
) -> Vec<Reason> {
    let mut found = entry_reasons(&config_entries(listing));
    found.extend(used_reasons(used_lines));
    for (_, urls) in remotes {
        found.extend(remote_reasons(urls));
    }
    found
}

/// A line of what `git remote -v` printed (`USED_ARGS`): its remote's name
/// and URL, `name<TAB>url (fetch)` or `(push)`, the fetch line of a partial
/// clone's remote followed by its filter (`(fetch) [blob:none]`), or
/// `name<TAB>` alone for a remote with no URL; `None` for a line in another
/// shape. A URL can hold a line break or a tab, which git prints as they
/// are, so a line can be a piece of a URL.
fn used_line(line: &str) -> Option<(&str, Option<&str>)> {
    let (name, rest) = line.split_once('\t')?;
    if rest.trim().is_empty() {
        return Some((name, None));
    }
    if let Some((url, filter)) = rest.rsplit_once(" (fetch) [")
        && filter.ends_with(']')
    {
        return Some((name, Some(url)));
    }
    let url = rest
        .strip_suffix(" (fetch)")
        .or_else(|| rest.strip_suffix(" (push)"))?;
    Some((name, Some(url)))
}

/// The reasons in what `git remote -v` printed (`used_line`). A line in
/// another shape cannot be checked, and counts.
fn used_reasons(lines: &[String]) -> Vec<Reason> {
    const SUBJECT: &str = "a remote's URL as git uses it";
    let mut found = Vec::new();
    for line in lines {
        match used_line(line) {
            Some((_, Some(url))) => found.extend(
                reason_of(url)
                    .into_iter()
                    .map(|why| Reason::new(SUBJECT, why)),
            ),
            Some((_, None)) => {}
            None => found.push(Reason::new(SUBJECT, Why::Form)),
        }
    }
    found
}

/// `stderr`, which `program` wrote running in `cwd` with `envs`, as words
/// that may leave this process. Git's or gh's are withheld when the
/// configuration could put a credential in them, as `at_start` read it or as
/// git answers for it now (`reasons`), or when a variable makes them print
/// what they send, or when ssh's own configuration, read with `ssh -G` for
/// each host the remotes reach over ssh, runs or prints a command
/// (`ssh_config_reasons`); otherwise they pass, `scrub`bed. Another
/// program's are `scrub`bed. Stdout is data and is not touched: see the module
/// documentation.
#[cfg(test)]
pub async fn stderr(
    program: &str,
    cwd: &str,
    stderr: &str,
    envs: &[(&str, &str)],
    at_start: Found,
) -> String {
    stderr_given(program, cwd, stderr, envs, &at_start).await
}

/// `stderr`, checked against `at_start`, the reading before the command
/// (`Operation::before`).
async fn stderr_given(
    program: &str,
    cwd: &str,
    stderr: &str,
    envs: &[(&str, &str)],
    at_start: &Found,
) -> String {
    if stderr.trim().is_empty() {
        return stderr.to_owned();
    }
    if !quotes_remotes(program) {
        return scrub(stderr);
    }
    let after = Box::pin(reading(cwd, envs)).await;
    let mut found = gathered(program, envs, at_start, &after);
    // ssh's own configuration is read only where nothing else withholds,
    // so its cost and side effects come only with words that would go:
    // for the hosts either reading reaches, as a remote changed while git
    // ran still had git reach the first.
    if found.is_empty()
        && let Some(mut walk) = SshWalk::new(envs, [at_start, &after].into_iter().flatten())
    {
        while let Some((program, args)) = walk.next() {
            let printed = Box::pin(ssh_g(cwd, envs, &program, &args)).await;
            walk.read(printed);
        }
        found = walk.found;
    }
    verdict(program, stderr, &found)
}

/// `stderr` for a caller that cannot await.
#[cfg(test)]
pub fn stderr_blocking(
    program: &str,
    cwd: &str,
    stderr: &str,
    envs: &[(&str, &str)],
    at_start: Found,
) -> String {
    stderr_given_blocking(program, cwd, stderr, envs, &at_start)
}

/// `stderr_given` for a caller that cannot await.
fn stderr_given_blocking(
    program: &str,
    cwd: &str,
    stderr: &str,
    envs: &[(&str, &str)],
    at_start: &Found,
) -> String {
    if stderr.trim().is_empty() {
        return stderr.to_owned();
    }
    if !quotes_remotes(program) {
        return scrub(stderr);
    }
    let after = reading_blocking(cwd, envs);
    let mut found = gathered(program, envs, at_start, &after);
    if found.is_empty()
        && let Some(mut walk) = SshWalk::new(envs, [at_start, &after].into_iter().flatten())
    {
        while let Some((program, args)) = walk.next() {
            walk.read(ssh_g_blocking(cwd, envs, &program, &args));
        }
        found = walk.found;
    }
    verdict(program, stderr, &found)
}

/// Every reason the readings before and after the command found, and the
/// variables `program` runs with (`tracing`); a reading that could not be
/// made counts.
fn gathered(program: &str, envs: &[(&str, &str)], at_start: &Found, after: &Found) -> Vec<Reason> {
    let mut found = tracing(program, envs);
    for read in [at_start, after] {
        match read {
            Some(reading) => found.extend(reading.reasons.iter().cloned()),
            None => found.push(Reason::new("git", Why::Unread)),
        }
    }
    found
}

/// Git's or gh's `stderr` passed on, or withheld for the reasons `found`.
fn verdict(program: &str, stderr: &str, found: &[Reason]) -> String {
    if found.is_empty() {
        scrub(stderr)
    } else {
        withheld(program, found)
    }
}

/// Where git reaches `url` over ssh: the user, host and port it hands ssh,
/// for an `ssh://` URL or git's scp-like form; `None` for any other
/// remote. Only a URL no reason holds for (`reason_of`) is read, so its
/// parts are plain.
fn ssh_destination(url: &str) -> Option<(Option<String>, String, Option<String>)> {
    if local_path(url) {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        if !ssh(scheme) {
            return None;
        }
        let authority = before(rest, &['/']).0;
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host_port)) => (Some(user.to_owned()), host_port),
            None => (None, authority),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port.to_owned())),
            _ => (host_port, None),
        };
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        return Some((user, host.to_owned(), port));
    }
    // A transport (`ext::...`, `fd::...`) names no host; `[::1]` in git's
    // scp-like form does.
    if url.split_once("::").is_some_and(|(transport, _)| {
        transport
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    }) {
        return None;
    }
    let (user, rest) = match url.split_once('@') {
        Some((user, rest)) if !user.contains([':', '/', '[']) => (Some(user.to_owned()), rest),
        _ => (None, url),
    };
    let host = match rest.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once(']')?.0,
        None => rest.split_once(':')?.0,
    };
    Some((user, host.to_owned(), None))
}

/// The ssh command git runs for a remote, in words, when it is OpenSSH's
/// `ssh` with only options `plain_ssh` vouches for: `GIT_SSH_COMMAND`
/// (from `envs`, then this process's), else the last `core.sshCommand`,
/// else `GIT_SSH` alone (any path to a program named `ssh`, as
/// `command_variable` lets through), else `ssh`, as git chooses. `$HOME/`
/// and a leading `~/` are expanded as the shell git runs it through does.
/// `None` for `plink` or `tortoiseplink`, which read no ssh configuration,
/// and for any other command, which withholds already (`Why::Command`).
fn ssh_command(envs: &[(&str, &str)], entries: &[(String, String)]) -> Option<Vec<String>> {
    let var = |name: &str| {
        envs.iter()
            .rev()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
            .or_else(|| std::env::var(name).ok())
            .filter(|value| !value.is_empty())
    };
    let command = var("GIT_SSH_COMMAND").or_else(|| {
        entries
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("core.sshcommand"))
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    });
    if let Some(command) = command {
        if !plain_ssh(&command) {
            return None;
        }
        let home = format!(
            "{}/",
            var("HOME")
                .or_else(crate::machine::home_dir)
                .unwrap_or_default()
        );
        return Some(
            command
                .split_ascii_whitespace()
                .map(|word| {
                    let word = word
                        .strip_prefix("~/")
                        .map_or_else(|| word.to_owned(), |rest| format!("{home}{rest}"));
                    word.replace("$HOME/", &home)
                })
                .collect(),
        );
    }
    match var("GIT_SSH") {
        None => Some(vec!["ssh".to_owned()]),
        Some(program) => std::path::Path::new(&program)
            .file_name()
            .and_then(|base| base.to_str())
            .is_some_and(|base| {
                base == "ssh" || (cfg!(windows) && base.eq_ignore_ascii_case("ssh.exe"))
            })
            .then(|| vec![program]),
    }
}

/// A user, host and port ssh is handed.
type SshTarget = (Option<String>, String, Option<String>);

/// A host to read: the ssh program, its options, and the target.
type SshHost = (String, Vec<String>, SshTarget);

/// What one `ssh -G` gave.
enum Printed {
    /// It could not be started, failed, or ran past `SSH_LIMIT`: ssh's
    /// configuration is unread. One that cannot start now may have started
    /// for git a moment ago.
    Failed,
    /// What it printed on stdout and stderr.
    Output(Vec<u8>, Vec<u8>),
}

/// How long one `ssh -G` may take. It runs after any failure, a local one
/// too, where git never started ssh, so a hanging `Match exec` must not
/// hang the operation; past it, the words are withheld. `crate::ssh` reads
/// a destination's `ConnectTimeout` under the same bound; past it, River Pilot
/// passes its default, and the ssh that follows runs that `Match exec` too.
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-25): a hanging `Match exec` adds at most 5 s to a failed command,
/// whose words are then withheld.
const SSH_LIMIT: Duration = Duration::from_secs(5);

/// How many hosts the ssh check reads, jump hosts included; a chain longer
/// than this withholds unread.
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-25): 8 hosts, the remotes' and their jump hosts', bound a long or
/// looping `ProxyJump` chain, which then withholds.
const SSH_HOSTS: usize = 8;

/// The ssh check after a failure where nothing else withholds: ssh's own
/// configuration for each user, host and port the remotes reach over ssh,
/// read with the ssh command git runs, its own options and `ssh -G`, and
/// then for each `ProxyJump` host, as ssh starts it (`ssh -F` with the
/// command's `-F` alone). Each host is read twice: first with `-v`, whose
/// `Executing command` line shows a `Match exec` (a command ssh runs
/// through the shell while it reads its configuration, which `ssh -G`
/// does not list), which withholds on its own, so a `Match exec` runs at
/// most once; then without, for the settings `ssh_config_reasons` reads
/// (`-v` would set the log level it reports). It stops at the first
/// reason. A user or host that begins with `-`, which ssh could take for
/// an option (git refuses such a host), withholds unread.
struct SshWalk {
    /// The reasons found so far.
    found: Vec<Reason>,
    /// The hosts still to read: the program, its options and the target.
    queue: std::collections::VecDeque<SshHost>,
    /// The hosts read or queued.
    seen: std::collections::BTreeSet<SshHost>,
    /// The host being read, and whether its `-v` reading is done.
    current: Option<(SshHost, bool)>,
}

impl SshWalk {
    /// The check for the hosts each of `readings` has git reach over ssh,
    /// with the ssh command `envs` and that reading's entries give
    /// (`ssh_command`); `None` when none is reached over ssh, or not with
    /// OpenSSH's `ssh`.
    fn new<'a>(
        envs: &[(&str, &str)],
        readings: impl IntoIterator<Item = &'a Reading>,
    ) -> Option<Self> {
        let mut walk = Self {
            found: Vec::new(),
            queue: std::collections::VecDeque::new(),
            seen: std::collections::BTreeSet::new(),
            current: None,
        };
        for reading in readings {
            let targets: std::collections::BTreeSet<SshTarget> = reading
                .urls
                .iter()
                .filter_map(|url| ssh_destination(url))
                .collect();
            if targets.is_empty() {
                continue;
            }
            let Some(words) = ssh_command(envs, &reading.entries) else {
                continue;
            };
            let Some((program, options)) = words.split_first() else {
                continue;
            };
            for target in targets {
                walk.add(
                    program.clone(),
                    options.to_vec(),
                    target,
                    "a remote's ssh host",
                );
            }
        }
        (!walk.found.is_empty() || !walk.queue.is_empty()).then_some(walk)
    }

    /// Queues `target` to be read with `program` and `options`, unless it
    /// was already; a user or host that begins with `-` withholds unread,
    /// said by `subject`.
    fn add(
        &mut self,
        program: String,
        options: Vec<String>,
        target: SshTarget,
        subject: &'static str,
    ) {
        let (user, host, _) = &target;
        if host.starts_with('-') || user.as_deref().is_some_and(|user| user.starts_with('-')) {
            self.found.push(Reason::new(subject, Why::Form));
            return;
        }
        let key = (program, options, target);
        if self.seen.insert(key.clone()) {
            self.queue.push_back(key);
        }
    }

    /// The next `ssh -G` to run, as a program and its arguments; `None`
    /// once a reason is found or every host is read.
    fn next(&mut self) -> Option<(String, Vec<String>)> {
        if !self.found.is_empty() {
            return None;
        }
        let (key, verbose) = match self.current.take() {
            Some((key, false)) => (key, true),
            _ => {
                if self.seen.len() > SSH_HOSTS {
                    self.found
                        .push(Reason::new("ssh's `ProxyJump`", Why::SshUnread));
                    return None;
                }
                (self.queue.pop_front()?, false)
            }
        };
        let (program, options, (user, host, port)) = &key;
        let mut args = options.clone();
        if !verbose {
            args.push("-v".to_owned());
        }
        args.push("-G".to_owned());
        if let Some(port) = port {
            args.extend(["-p".to_owned(), port.clone()]);
        }
        args.push("--".to_owned());
        args.push(match user {
            Some(user) => format!("{user}@{host}"),
            None => host.clone(),
        });
        let next = (program.clone(), args);
        // `verbose` here means the `-v` reading is done and this is the
        // settings one.
        self.current = Some((key, verbose));
        Some(next)
    }

    /// Reads what the `ssh -G` `next` gave.
    fn read(&mut self, printed: Printed) {
        let Some(((_, options, _), settings)) = self.current.clone() else {
            return;
        };
        match printed {
            Printed::Failed => self
                .found
                .push(Reason::new("ssh's configuration", Why::SshUnread)),
            Printed::Output(_, stderr) if !settings => {
                if String::from_utf8_lossy(&stderr).contains("Executing command") {
                    self.found
                        .push(Reason::new("ssh's `Match exec`", Why::SshCommand));
                }
            }
            Printed::Output(stdout, _) => {
                self.current = None;
                self.found.extend(ssh_config_reasons(&stdout));
                // ssh starts each jump host with `ssh -F` and the
                // command's `-F` alone: the last, which ssh reads.
                let jump_options = options
                    .windows(2)
                    .rev()
                    .find(|pair| pair[0] == "-F")
                    .map(<[String]>::to_vec)
                    .unwrap_or_default();
                match ssh_jumps(&stdout) {
                    Some(jumps) => {
                        for jump in jumps {
                            self.add(
                                "ssh".to_owned(),
                                jump_options.clone(),
                                jump,
                                "ssh's `ProxyJump`",
                            );
                        }
                    }
                    None => self
                        .found
                        .push(Reason::new("ssh's `ProxyJump`", Why::SshUnread)),
                }
            }
        }
    }
}

/// The jump hosts `ssh -G` printed (`proxyjump`, comma-separated
/// `[user@]host[:port]` or `ssh://` forms): none for none, and `None` for
/// one this cannot read as plain.
fn ssh_jumps(printed: &[u8]) -> Option<Vec<SshTarget>> {
    let printed = String::from_utf8_lossy(printed);
    let Some(value) = printed.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        name.eq_ignore_ascii_case("proxyjump")
            .then(|| value.trim().to_owned())
    }) else {
        return Some(Vec::new());
    };
    if value.is_empty() || value.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    value
        .split(',')
        .map(|jump| {
            let jump = jump.strip_prefix("ssh://").unwrap_or(jump);
            let (user, host_port) = match jump.rsplit_once('@') {
                Some((user, host_port)) => (Some(user), host_port),
                None => (None, jump),
            };
            if !user.is_none_or(plain_user) || !plain_host_port(host_port) {
                return None;
            }
            ssh_destination(&format!(
                "ssh://{}{host_port}/",
                user.map(|user| format!("{user}@")).unwrap_or_default()
            ))
        })
        .collect()
}

/// The reasons in ssh's effective configuration for a host, as `ssh -G`
/// prints it (`key value` lines): a `User` that is not a plain account
/// name, which ssh prints; a debug `LogLevel`, which prints the
/// commands ssh runs, and each command it runs that the shell running it
/// can echo or that can print what it was given: a `ProxyCommand`, a
/// `LocalCommand` where `PermitLocalCommand` lets it run, and a
/// `KnownHostsCommand`. `ProxyJump` names hosts, not a command.
pub(crate) fn ssh_config_reasons(printed: &[u8]) -> Vec<Reason> {
    let printed = String::from_utf8_lossy(printed);
    let setting = |key: &str| ssh_setting(&printed, key);
    let runs = |key: &str| {
        setting(key).is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("none"))
    };
    let mut found = Vec::new();
    // The account ssh logs in as, from the remote's URL, ssh's `User` or
    // the local user: ssh prints it, as git's URLs are held to a plain one.
    if setting("user").is_some_and(|user| !plain_user(user)) {
        found.push(Reason::new("ssh's `User`", Why::SshUser));
    }
    if setting("loglevel").is_some_and(|level| level.to_ascii_uppercase().starts_with("DEBUG")) {
        found.push(Reason::new("ssh's `LogLevel`", Why::SshDebug));
    }
    if runs("proxycommand") {
        found.push(Reason::new("ssh's `ProxyCommand`", Why::SshCommand));
    }
    if runs("localcommand")
        && setting("permitlocalcommand").is_some_and(|value| value.eq_ignore_ascii_case("yes"))
    {
        found.push(Reason::new("ssh's `LocalCommand`", Why::SshCommand));
    }
    if runs("knownhostscommand") {
        found.push(Reason::new("ssh's `KnownHostsCommand`", Why::SshCommand));
    }
    found
}

/// The value of `key` (any case) in ssh's effective configuration as
/// `ssh -G` prints it, one `key value` line each.
pub(crate) fn ssh_setting<'a>(printed: &'a str, key: &str) -> Option<&'a str> {
    printed.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        name.eq_ignore_ascii_case(key).then(|| value.trim())
    })
}

pub(crate) fn ssh_args_reference_shared_workspace(cwd: Option<&str>, args: &[String]) -> bool {
    let check_path = |raw: &str| -> bool {
        let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
        if trimmed.is_empty() {
            return false;
        }
        let expanded = crate::machine::expand_home(trimmed);
        let p = std::path::Path::new(&expanded);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(cwd) = cwd {
            std::path::Path::new(cwd).join(p)
        } else {
            p.to_path_buf()
        };
        river_pilot_harness::environment::is_path_inside_shared_workspace(&resolved).is_some()
    };
    let check_option = |opt: &str| -> bool {
        let trimmed = opt.trim();
        let Some(sep) = trimmed.find(|c: char| c == '=' || c.is_whitespace()) else {
            return false;
        };
        let key = &trimmed[..sep];
        let rest = trimmed[sep..].trim_start();
        let val = rest.strip_prefix('=').unwrap_or(rest).trim_start();
        if key.eq_ignore_ascii_case("IdentityFile")
            || key.eq_ignore_ascii_case("ControlPath")
            || key.eq_ignore_ascii_case("Include")
            || key.eq_ignore_ascii_case("UserKnownHostsFile")
        {
            return check_path(val);
        }
        if key.eq_ignore_ascii_case("ProxyCommand") || key.eq_ignore_ascii_case("LocalCommand") {
            return val.split_whitespace().any(check_path);
        }
        false
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        let Some(rest) = arg.strip_prefix('-') else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        for (idx, ch) in rest.char_indices() {
            let tail = &rest[idx + ch.len_utf8()..];
            match ch {
                'F' | 'i' | 'S' | 'E' => {
                    let val = if !tail.is_empty() {
                        Some(tail)
                    } else {
                        iter.next().map(String::as_str)
                    };
                    if val.is_some_and(check_path) {
                        return true;
                    }
                    break;
                }
                'o' => {
                    let val = if !tail.is_empty() {
                        Some(tail)
                    } else {
                        iter.next().map(String::as_str)
                    };
                    if val.is_some_and(check_option) {
                        return true;
                    }
                    break;
                }
                // Other ssh options taking an operand consume the rest of this
                // token (or the next argv element) so their argument isn't
                // misread as bundled flags.
                'B' | 'b' | 'c' | 'D' | 'I' | 'J' | 'L' | 'l' | 'm' | 'O' | 'P' | 'p' | 'Q'
                | 'R' | 'W' | 'w' => {
                    if tail.is_empty() {
                        let _ = iter.next();
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    false
}

/// What `program` `args` (an `ssh -G`) printed on stdout, run in a process
/// group of its own as `ssh_g` runs it, for at most `SSH_LIMIT`; `None`
/// when it could not start, failed, or ran past the limit.
pub(crate) async fn ssh_g_printed(program: &std::ffi::OsStr, args: &[String]) -> Option<Vec<u8>> {
    if river_pilot_harness::environment::is_path_inside_shared_workspace(std::path::Path::new(
        program,
    ))
    .is_some()
        || ssh_args_reference_shared_workspace(None, args)
    {
        return None;
    }
    let mut command = river_pilot_harness::environment::grouped(program)
        .await
        .ok()?;
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match command.output(Some(SSH_LIMIT), Leftovers::Kill).await {
        Ok(output) if output.status.success() => Some(output.stdout),
        _ => None,
    }
}

/// `ssh_g_printed` for a caller that cannot await.
pub(crate) fn ssh_g_printed_blocking(
    program: &std::ffi::OsStr,
    args: &[String],
) -> Option<Vec<u8>> {
    if river_pilot_harness::environment::is_path_inside_shared_workspace(std::path::Path::new(
        program,
    ))
    .is_some()
        || ssh_args_reference_shared_workspace(None, args)
    {
        return None;
    }
    let mut command = river_pilot_harness::environment::grouped_blocking(program).ok()?;
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match command.output_blocking(Some(SSH_LIMIT), Leftovers::Kill) {
        Ok(output) if output.status.success() => Some(output.stdout),
        _ => None,
    }
}

/// `program` as git runs it from `cwd`: a relative path with a `/` in it
/// is relative to `cwd`.
fn in_dir(cwd: &str, program: &str) -> std::path::PathBuf {
    if program.contains('/') && !program.starts_with('/') {
        std::path::Path::new(cwd).join(program)
    } else {
        program.into()
    }
}

/// Runs one `ssh -G` (`SshWalk`) in `cwd` with `envs`, as git's own ssh
/// runs, in a process group of its own that ends with it (`Grouped`,
/// `Leftovers::Kill`), for at most
/// `SSH_LIMIT` until its pipes close; past it, or when the operation is
/// cancelled first, the group is stopped: ssh and what its `Match exec`
/// started.
async fn ssh_g(cwd: &str, envs: &[(&str, &str)], program: &str, args: &[String]) -> Printed {
    let resolved = in_dir(cwd, program);
    if river_pilot_harness::environment::is_path_inside_shared_workspace(&resolved).is_some()
        || ssh_args_reference_shared_workspace(Some(cwd), args)
    {
        return Printed::Failed;
    }
    let path_override = envs
        .iter()
        .rev()
        .find(|&&(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|&(_, v)| std::ffi::OsStr::new(v));
    let Ok(mut command) =
        river_pilot_harness::environment::grouped_with_env_path(resolved, path_override).await
    else {
        return Printed::Failed;
    };
    command
        .args(args)
        .envs(
            envs.iter()
                .copied()
                .filter(|&(k, _)| !k.eq_ignore_ascii_case("PATH")),
        )
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match command.output(Some(SSH_LIMIT), Leftovers::Kill).await {
        Ok(output) if output.status.success() => Printed::Output(output.stdout, output.stderr),
        _ => Printed::Failed,
    }
}

/// `ssh_g` for a caller that cannot await: stdout and stderr are read
/// while ssh writes them, so neither stalls it, and the limit covers its
/// pipes closing as well as its exit.
fn ssh_g_blocking(cwd: &str, envs: &[(&str, &str)], program: &str, args: &[String]) -> Printed {
    let resolved = in_dir(cwd, program);
    if river_pilot_harness::environment::is_path_inside_shared_workspace(&resolved).is_some()
        || ssh_args_reference_shared_workspace(Some(cwd), args)
    {
        return Printed::Failed;
    }
    let path_override = envs
        .iter()
        .rev()
        .find(|&&(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|&(_, v)| std::ffi::OsStr::new(v));
    let Ok(mut command) =
        river_pilot_harness::environment::grouped_blocking_with_env_path(resolved, path_override)
    else {
        return Printed::Failed;
    };
    command
        .args(args)
        .envs(
            envs.iter()
                .copied()
                .filter(|&(k, _)| !k.eq_ignore_ascii_case("PATH")),
        )
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match command.output_blocking(Some(SSH_LIMIT), Leftovers::Kill) {
        Ok(output) if output.status.success() => Printed::Output(output.stdout, output.stderr),
        _ => Printed::Failed,
    }
}

/// What `git config` lists, in every scope, of what git can print a
/// credential from: the remotes' URLs as they are written, a branch's
/// remote and the default push remote (which can be URLs), the submodule
/// URLs the repository records, the bases of the `insteadOf` and
/// `pushInsteadOf` rewrites, `http.extraHeader`, the URLs of the
/// `credential` sections, and the `trace2` settings. River Pilot never fetches into submodules, whose own remotes this
/// does not read.
const CONFIG_ARGS: [&str; 4] = [
    "config",
    "-z",
    "--get-regexp",
    r"^(remote\..*\.(push)?url|remote\.pushdefault|branch\..*\.(push)?remote|submodule\..*\.url|url\..*\.(push)?insteadof|http\.(.*\.)?extraheader|credential\..*|trace2\..*|core\.(sshcommand|askpass|gitproxy)|remote\..*\.(uploadpack|receivepack|promisor)|extensions\.partialclone)$",
];

/// Whether `cwd` is in a repository, which has remotes to ask git for, and
/// the folders of the remotes defined the old way, in a file each.
const LEGACY_ARGS: [&str; 5] = [
    "rev-parse",
    "--git-path",
    "remotes",
    "--git-path",
    "branches",
];

/// The remotes the repository's config defines.
const REMOTES_ARGS: [&str; 1] = ["remote"];

/// The URL each remote the repository's config defines fetches from and
/// pushes to, as git uses them, with the `insteadOf` and `pushInsteadOf`
/// rewrites applied, all in one git process.
const USED_ARGS: [&str; 2] = ["remote", "-v"];

/// What git answers for each remote `name`: every URL it fetches from and
/// pushes to, as it uses them, the rewrites expanded.
fn url_args(name: &str) -> [Vec<&str>; 3] {
    [
        vec!["remote", "get-url", "--all", name],
        vec!["remote", "get-url", "--push", "--all", name],
        vec!["ls-remote", "--get-url", name],
    ]
}

/// How long each of git's answers may take before a message is withheld:
/// long enough for a machine under load, short of a git that hangs.
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-25): 30 s is long enough for a loaded machine and short of a git
/// that hangs; past it, the words are withheld.
const CONFIG_LIMIT: Duration = Duration::from_secs(30);

/// Whether `git config --get-regexp` read the config: it exits 0 with
/// matches and 1 with none.
fn config_read(status: std::process::ExitStatus) -> bool {
    matches!(status.code(), Some(0 | 1))
}

/// What git printed, and how it exited.
type Output = (std::process::ExitStatus, Vec<u8>);

/// A reading of the repository's configuration, before a command or after
/// it fails: its reasons, and what the ssh check reads (`SshWalk`), the
/// config's entries and every URL git uses.
#[derive(Debug, Default)]
pub struct Reading {
    reasons: Vec<Reason>,
    entries: Vec<(String, String)>,
    urls: Vec<String>,
}

impl Reading {
    /// Whether the repository is a partial clone, any of whose git commands
    /// can fetch a missing object from its promisor remote, and print that
    /// remote's URL failing (`Operation`).
    fn partial_clone(&self) -> bool {
        self.entries.iter().any(|(key, value)| {
            if key == "extensions.partialclone" {
                return !value.trim().is_empty();
            }
            key.starts_with("remote.")
                && key.ends_with(".promisor")
                && !matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "false" | "no" | "off" | "0"
                )
        })
    }

    /// The reading of the config's `listing`, what `git remote -v` printed
    /// (`used_lines`) and the URLs git answered for each of `remotes`.
    fn of(listing: &[u8], used_lines: &[String], remotes: Vec<(String, Vec<String>)>) -> Self {
        let used = used_lines
            .iter()
            .filter_map(|line| used_line(line).and_then(|(_, url)| url))
            .map(str::to_owned);
        Self {
            reasons: all_reasons(listing, used_lines, &remotes),
            entries: config_entries(listing),
            urls: used
                .chain(remotes.into_iter().flat_map(|(_, urls)| urls))
                .collect(),
        }
    }
}

/// The reasons in the repository at `cwd`, as git itself answers for it, so
/// every way git defines or rewrites a remote counts: what its config
/// lists (`CONFIG_ARGS`), and each URL git fetches from or pushes to
/// (`url_args`) for every remote it defines, in its config or a legacy
/// file (`legacy_names`). `None` when git could not be run, failed, or did
/// not answer within `CONFIG_LIMIT`.
async fn reading(cwd: &str, envs: &[(&str, &str)]) -> Option<Reading> {
    // Each git run is boxed: this is awaited inside every git call River Pilot
    // makes, whose futures nest it.
    let config = Box::pin(git_output(cwd, &CONFIG_ARGS, envs)).await?;
    if !config_read(config.0) {
        return None;
    }
    let legacy = Box::pin(git_output(cwd, &LEGACY_ARGS, envs)).await?;
    let mut remotes = Vec::new();
    if legacy.0.success() {
        let mut names = answer(Box::pin(git_output(cwd, &REMOTES_ARGS, envs)).await?)?;
        names.extend(legacy_names(cwd, &answer(legacy)?)?);
        for name in names {
            let mut found = Vec::new();
            for args in url_args(&name) {
                found.extend(urls(Box::pin(git_output(cwd, &args, envs)).await?)?);
            }
            remotes.push((name, found));
        }
    }
    Some(Reading::of(&config.1, &[], remotes))
}

/// `reading` for a caller that cannot await.
fn reading_blocking(cwd: &str, envs: &[(&str, &str)]) -> Option<Reading> {
    let config = git_output_blocking(cwd, &CONFIG_ARGS, envs)?;
    if !config_read(config.0) {
        return None;
    }
    let legacy = git_output_blocking(cwd, &LEGACY_ARGS, envs)?;
    let mut remotes = Vec::new();
    if legacy.0.success() {
        let mut names = answer(git_output_blocking(cwd, &REMOTES_ARGS, envs)?)?;
        names.extend(legacy_names(cwd, &answer(legacy)?)?);
        for name in names {
            let mut found = Vec::new();
            for args in url_args(&name) {
                found.extend(urls(git_output_blocking(cwd, &args, envs)?)?);
            }
            remotes.push((name, found));
        }
    }
    Some(Reading::of(&config.1, &[], remotes))
}

/// The reasons in the URLs git answered for a remote.
fn remote_reasons(urls: &[String]) -> Vec<Reason> {
    urls.iter()
        .filter_map(|url| reason_of(url))
        .map(|why| Reason::new("a remote", why))
        .collect()
}

/// The names of the remotes defined the old way, a file each in `folders`
/// (`remotes/`, `branches/`), which `git remote` does not list though git
/// uses them: git answers for each by name. A symlink counts as git follows
/// it; one that leads nowhere git cannot read either. `None` when a folder
/// cannot be read.
fn legacy_names(cwd: &str, folders: &[String]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for folder in folders {
        let entries = match std::fs::read_dir(std::path::Path::new(cwd).join(folder)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let entry = entry.ok()?;
            match std::fs::metadata(entry.path()) {
                Ok(metadata) if metadata.is_file() => {
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    Some(names)
}

/// The URLs git answered for a remote: none for a name `git remote` lists
/// that has no URL (one only global settings name, `remote.origin.prune`
/// say), for which `remote get-url` exits 2 saying nothing on stdout.
fn urls(output: Output) -> Option<Vec<String>> {
    if output.0.code() == Some(2) && output.1.is_empty() {
        return Some(Vec::new());
    }
    answer(output)
}

/// The lines git printed, or `None` when it failed.
fn answer((status, out): Output) -> Option<Vec<String>> {
    status.success().then(|| {
        String::from_utf8_lossy(&out)
            .lines()
            .map(|line| line.trim_end_matches('\r'))
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// Runs git `args` in `cwd` with `envs` through the harness's environment,
/// in a process group of its own that ends with it (`Grouped`, `Leftovers::Kill`);
/// `None` when git could
/// not be run or did not finish within `CONFIG_LIMIT`. Nothing git starts,
/// or the git it is (`/usr/bin/git` on macOS can be Xcode's shim), may
/// signal its caller's group: in the daemon that group is its restart
/// loop's, and on GitHub's macOS runner a SIGTERM from this reading's git
/// reached it, ending the loop, and later stop attempts timed out.
async fn git_output(cwd: &str, args: &[&str], envs: &[(&str, &str)]) -> Option<Output> {
    let path_override = envs
        .iter()
        .rev()
        .find(|&&(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|&(_, v)| std::ffi::OsStr::new(v));
    let mut command = river_pilot_harness::environment::grouped_with_env_path("git", path_override)
        .await
        .ok()?;
    crate::workflow::drop_outer_git_env(&mut command);
    command
        .args(args)
        .envs(
            envs.iter()
                .copied()
                .filter(|&(k, _)| !k.eq_ignore_ascii_case("PATH")),
        )
        .envs(crate::git::GIT_LOCALE_ENVS.iter().copied())
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = command
        .output(Some(CONFIG_LIMIT), Leftovers::Kill)
        .await
        .ok()?;
    Some((output.status, output.stdout))
}

/// `git_output` for a caller that cannot await: stdout is read while git
/// writes it, so output larger than a pipe holds never stalls it.
fn git_output_blocking(cwd: &str, args: &[&str], envs: &[(&str, &str)]) -> Option<Output> {
    let path_override = envs
        .iter()
        .rev()
        .find(|&&(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|&(_, v)| std::ffi::OsStr::new(v));
    let mut command =
        river_pilot_harness::environment::grouped_blocking_with_env_path("git", path_override)
            .ok()?;
    command
        .args(args)
        .envs(
            envs.iter()
                .copied()
                .filter(|&(k, _)| !k.eq_ignore_ascii_case("PATH")),
        )
        .envs(crate::git::GIT_LOCALE_ENVS.iter().copied())
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = command
        .output_blocking(Some(CONFIG_LIMIT), Leftovers::Kill)
        .ok()?;
    Some((output.status, output.stdout))
}

/// The settings in `git config -z --get-regexp` output (`CONFIG_ARGS`):
/// entries end in NUL, and a key, which can hold spaces, ends at the first
/// newline; a setting with no value is its key alone. A key's section and
/// name are lowercase; its subsection, between them, is as written.
fn config_entries(listing: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(listing)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

/// The reasons in `git config -z --get-regexp` output (`CONFIG_ARGS`)
/// alone (`all_reasons` adds what git answers).
pub fn config_reasons(listing: &[u8]) -> Vec<Reason> {
    all_reasons(listing, &[], &[])
}

/// The reasons in the config's `entries`, each said by what kind of thing
/// holds it or a setting's fixed key, never by a name the user chose (a
/// remote's, submodule's, branch's or rewrite's) or a value.
fn entry_reasons(entries: &[(String, String)]) -> Vec<Reason> {
    let mut found = Vec::new();
    for (key, value) in entries {
        let Some((section, rest)) = key.split_once('.') else {
            continue;
        };
        let (subsection, name) = rest.rsplit_once('.').unwrap_or(("", rest));
        let reason = match (section, name) {
            ("remote", "url" | "pushurl") => reason_of(value).map(|why| ("a remote", why)),
            ("submodule", "url") => reason_of(value).map(|why| ("a submodule", why)),
            // A branch's remote, or the default push remote, names a remote
            // or is a URL itself; a name is a local path to `reason_of`.
            ("branch", "remote" | "pushremote") => {
                reason_of(value).map(|why| ("a branch's remote", why))
            }
            ("remote", "pushdefault") => reason_of(value).map(|why| ("`remote.pushDefault`", why)),
            // A trace target other than off makes git print what it runs
            // and, with `trace2.configParams`, settings' values.
            ("trace2", _) if name.ends_with("target") && reaches_stderr(value) => {
                let subject = match (subsection, name) {
                    ("", "eventtarget") => "`trace2.eventTarget`",
                    ("", "normaltarget") => "`trace2.normalTarget`",
                    ("", "perftarget") => "`trace2.perfTarget`",
                    _ => "a `trace2` target",
                };
                Some((subject, Why::Tracing))
            }
            // The base is what git puts in place of the prefix, the value.
            ("url", "insteadof" | "pushinsteadof") => {
                let subject = if name == "insteadof" {
                    "a `url.*.insteadOf` rewrite"
                } else {
                    "a `url.*.pushInsteadOf` rewrite"
                };
                // Judged by a URL it makes: a base is a prefix
                // (`git@github.com:`, `https://github.com/`).
                reason_of(&format!("{subsection}team/repo.git")).map(|why| (subject, why))
            }
            ("http", "extraheader") => Some(("`http.extraHeader`", Why::Header)),
            // A section's URL; a helper's command names a program, which
            // git does not print (`gh auth setup-git` writes one).
            ("credential", _) => reason_of(subsection).map(|why| ("a `credential.*` section", why)),
            // Commands git runs through the shell.
            ("core", "sshcommand") => (!value.is_empty() && !plain_ssh(value))
                .then_some(("`core.sshCommand`", Why::Command)),
            ("core", "askpass") => (!value.is_empty() && !known_askpass(value))
                .then_some(("`core.askPass`", Why::Command)),
            ("core", "gitproxy") => {
                (!value.is_empty()).then_some(("`core.gitProxy`", Why::Command))
            }
            // The program git runs for a fetch or push, through the shell
            // for a local remote and on the other host for an ssh one.
            ("remote", "uploadpack") => (!value.trim().is_empty()
                && !stock_pack(value.trim(), "git-upload-pack"))
            .then_some(("a remote's `uploadpack`", Why::Command)),
            ("remote", "receivepack") => (!value.trim().is_empty()
                && !stock_pack(value.trim(), "git-receive-pack"))
            .then_some(("a remote's `receivepack`", Why::Command)),
            _ => None,
        };
        found.extend(reason.map(|(subject, why)| Reason::new(subject, why)));
        // A user name git prints when it asks for a password, and an https
        // user can be a token.
        if section == "credential" && name == "username" && !value.trim().is_empty() {
            found.push(Reason::new("a `credential.*` user name", Why::UserName));
        }
        // A helper is a command too, beside its section's URL.
        if section == "credential"
            && name == "helper"
            && !value.trim().is_empty()
            && !known_helper(value.trim())
        {
            found.push(Reason::new("a `credential.*` helper", Why::Command));
        }
        // Git Credential Manager's trace, which holds what it sends.
        if section == "credential" && name == "trace" && gcm_reaches_stderr(value.trim()) {
            found.push(Reason::new("`credential.trace`", Why::Tracing));
        }
    }
    found
}

/// Serializes a setup detail `scrub`bed: every place one is stored, sent to
/// a window or phone, or synced to a linked host serializes it.
pub(crate) fn serialize_scrubbed<S: serde::Serializer>(
    text: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&scrub(text))
}
