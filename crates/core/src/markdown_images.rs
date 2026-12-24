//! Snapshots local images referenced in agent-authored Markdown (`![alt](path)`)
//! into `<root>/captures/<thread_id>/` and serves them back on `Request::ReadImage`
//! when the original file is outside bound thread workspaces (peer confinement)
//! or has since disappeared (for example after a retired thread's `$TMPDIR` or
//! merged worktree was cleaned up).
//!
//! Security invariants preserved:
//! - Files inside protected River Pilot directories (`strict_denied` or
//!   non-worktree `data_denied`) are never captured or served through this path.
//! - Source files are opened with [`crate::files::open_canonical_file`] and
//!   validated with [`crate::files::image_type`] and [`crate::files::MAX_IMAGE_BYTES`].
//! - Reads from `<root>/captures/` go through [`crate::session::open_verified_subdir`]
//!   and [`crate::files::read_image_anchored`] (`O_NOFOLLOW` on every component).
//! - Peer reads filter out any capture belonging to a withheld thread
//!   ([`crate::session::peer_withheld_threads`]) and recheck privacy flags after
//!   disk I/O if any thread flag changed concurrently.

use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use pulldown_cmark::{Event, LinkType, Parser, RefDefs, Tag};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::{
    action::Actor,
    app::Core,
    files::{self, ImageDocument, MAX_IMAGE_BYTES},
    session::{
        CallPolicy, confinement_starts_with_mode, confinement_strictly_under_mode,
        confinement_strip_prefix_mode, join_document_path, managed_worktree_root,
        open_verified_subdir, peer_withheld_threads, resolve_for_confinement,
        river_pilot_protected_roots,
    },
};

/// Maximum distinct local image references captured from one Markdown payload.
const MAX_CAPTURED_PER_CALL: usize = 32;
/// `maintenance.task` recording the frozen pre-upgrade `items.rowid` cutoff
/// eligible for lazy backfill of historical assistant-cited images.
pub(crate) const IMAGE_CAPTURES_CUTOFF_TASK: &str = "image_captures_cutoff";

/// Cheap pre-filter before parsing Markdown for `![...]` image syntax.
pub(crate) fn has_candidate(text: &str) -> bool {
    text.contains("![")
}

/// Collects Markdown fields from a `notify_user` tool argument payload that may
/// contain inline images (`message`, `needs[*].context`, `needs[*].question`).
pub(crate) fn notify_markdown_texts(input: &Value) -> Vec<String> {
    let mut texts = Vec::new();
    let mut push = |value: Option<&str>| {
        if let Some(text) = value
            && has_candidate(text)
        {
            texts.push(text.to_owned());
        }
    };
    push(input["message"].as_str());
    if let Some(needs) = input["needs"].as_array() {
        for need in needs {
            push(need["context"].as_str());
            push(need["question"].as_str());
        }
    }
    texts
}

/// Extracts distinct local file path references from Markdown images (inline
/// and reference-style), skipping code blocks and inline code via CommonMark
/// parsing, and ignoring remote URLs (`http:`, `https:`, `data:`, and other
/// non-file URI schemes).
pub fn extract_local_image_refs(markdown: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    visit_local_image_refs(markdown, |local, _| {
        if seen.insert(local.clone()) {
            out.push(local);
        }
        out.len() < MAX_CAPTURED_PER_CALL
    });
    out
}

/// Extracts distinct local image references newly introduced or edited in
/// `after` relative to `before` whose destination byte span overlaps at least
/// one non-empty written edit span in `touched` (which must be sorted,
/// disjoint, and non-empty). Unchanged, untouched, or boundary-deleted
/// peer-supplied image references are never returned.
pub(crate) fn extract_touched_local_image_refs(
    before: &str,
    after: &str,
    touched: &[std::ops::Range<usize>],
) -> Vec<String> {
    if !has_candidate(after) || touched.is_empty() {
        return Vec::new();
    }
    let mut before_refs = HashSet::new();
    visit_local_image_refs(before, |local, _| {
        before_refs.insert(local);
        true
    });
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    visit_local_image_refs(after, |local, dest_span| {
        if !before_refs.contains(&local)
            && dest_span.is_some_and(|dest| any_range_overlaps(touched, &dest))
            && seen.insert(local.clone())
        {
            out.push(local);
        }
        out.len() < MAX_CAPTURED_PER_CALL
    });
    out
}

fn any_range_overlaps(
    sorted_disjoint: &[std::ops::Range<usize>],
    dest: &std::ops::Range<usize>,
) -> bool {
    if dest.start >= dest.end {
        return false;
    }
    let idx = sorted_disjoint.partition_point(|edit| edit.end <= dest.start);
    sorted_disjoint
        .get(idx)
        .is_some_and(|edit| edit.start < edit.end && edit.start < dest.end)
}

fn visit_local_image_refs(
    markdown: &str,
    mut on_ref: impl FnMut(String, Option<std::ops::Range<usize>>) -> bool,
) {
    if !has_candidate(markdown) {
        return;
    }
    let mut parser = Parser::new(markdown).into_offset_iter();
    while let Some((event, range)) = parser.next() {
        if let Event::Start(Tag::Image {
            link_type,
            dest_url,
            id,
            ..
        }) = event
        {
            let refdefs = parser.reference_definitions();
            let slice = markdown.get(range.clone());
            let inline_at = slice.and_then(inline_dest_start).map(|at| range.start + at);
            let extracted = image_dest(markdown, inline_at, link_type, &dest_url, &id, refdefs);
            let (restored, dest_span) = match extracted {
                Some((restored, span)) => (restored, Some(span)),
                None => (None, None),
            };
            let candidate = restored.as_deref().unwrap_or(dest_url.as_ref());
            if let Some(local) = normalize_local_image_ref(candidate)
                && !on_ref(local, dest_span)
            {
                break;
            }
        }
    }
}

/// Where `markdown` writes an image's address, and that address where the parser
/// took the separators of a Windows path for escapes. `inline_at` is where an inline
/// address starts, after `](`.
///
/// Aligns single-backslash Windows paths (`C:\...`, `.\...`, `..\...`, `~\...`) with
/// the desktop's `remarkWindowsPaths` plugin so CommonMark backslash unescaping does
/// not strip separators before punctuation while preserving delimiter escapes
/// (`\(`, `\)`, `\<`, `\>`) and reference-style definitions.
pub(crate) fn image_dest(
    markdown: &str,
    inline_at: Option<usize>,
    link_type: LinkType,
    dest_url: &str,
    id: &str,
    refdefs: &RefDefs<'_>,
) -> Option<(Option<String>, std::ops::Range<usize>)> {
    let (at, dest) = match link_type {
        LinkType::Inline => (0, extract_destination_at(markdown, inline_at?)?),
        LinkType::Reference
        | LinkType::ReferenceUnknown
        | LinkType::Collapsed
        | LinkType::CollapsedUnknown
        | LinkType::Shortcut
        | LinkType::ShortcutUnknown => {
            let normalized = normalize_ref_label(id);
            let def = refdefs.get(id).or_else(|| refdefs.get(&normalized))?;
            let slice = markdown.get(def.span.clone())?;
            (def.span.start, extract_definition_dest(slice)?)
        }
        LinkType::Autolink | LinkType::Email | LinkType::WikiLink { .. } => return None,
    };
    let span = at + dest.span.start..at + dest.span.end;
    Some((restore_windows_dest(&dest, dest_url), span))
}

struct ExtractedDestination<'a> {
    raw: &'a str,
    angled: bool,
    span: std::ops::Range<usize>,
}

/// Mirrors `SINGLE_BACKSLASH_WINDOWS_PATH` from
/// `apps/desktop/src/remarkWindowsPaths.ts`.
fn is_single_backslash_windows_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    let after_prefix = if (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || bytes.starts_with(b"..")
    {
        &bytes[2..]
    } else if bytes.starts_with(b".") || bytes.starts_with(b"~") {
        &bytes[1..]
    } else if let Some(name) = river_pilot_harness::tmpdir::NAMES.iter().find(|name| {
        let first = bytes.get(..name.len());
        first.is_some_and(|first| first.eq_ignore_ascii_case(name.as_bytes()))
    }) {
        &bytes[name.len()..]
    } else {
        return false;
    };
    after_prefix.first() == Some(&b'\\') && after_prefix.get(1) != Some(&b'\\')
}

fn unescape_commonmark(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

fn unescape_delimiters(raw: &str, angled: bool) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && ((angled && matches!(next, '<' | '>')) || (!angled && matches!(next, '(' | ')')))
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// Restores literal backslashes in a single-backslash Windows path only when
/// CommonMark-unescaping `dest.raw` reproduces `parsed_url`, matching
/// `remarkWindowsPaths.ts`.
fn restore_windows_dest(dest: &ExtractedDestination<'_>, parsed_url: &str) -> Option<String> {
    if !is_single_backslash_windows_path(dest.raw) {
        return None;
    }
    if unescape_commonmark(dest.raw) != parsed_url {
        return None;
    }
    Some(unescape_delimiters(dest.raw, dest.angled))
}

fn extract_destination_at(source: &str, start: usize) -> Option<ExtractedDestination<'_>> {
    let bytes = source.as_bytes();
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'<' {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if matches!(bytes[j], b'\n' | b'\r' | b'<') {
                return None;
            }
            if bytes[j] == b'>' {
                return Some(ExtractedDestination {
                    raw: &source[i + 1..j],
                    angled: true,
                    span: (i + 1)..j,
                });
            }
            j += 1;
        }
        return None;
    }
    let mut j = i;
    let mut parens = 0usize;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] <= 0x20 || bytes[j] == 0x7f {
            break;
        }
        match bytes[j] {
            b'(' => {
                parens += 1;
                j += 1;
            }
            b')' => {
                if parens == 0 {
                    break;
                }
                parens -= 1;
                j += 1;
            }
            _ => j += 1,
        }
    }
    (j > i).then_some(ExtractedDestination {
        raw: &source[i..j],
        angled: false,
        span: i..j,
    })
}

/// Finds the closing `]` of a CommonMark inline image label starting after `![`.
fn find_label_end(slice: &str, start: usize) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut i = start;
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let mut ticks = 0usize;
            while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            let mut j = i + ticks;
            let mut closed = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let mut run = 0usize;
                    while j + run < bytes.len() && bytes[j + run] == b'`' {
                        run += 1;
                    }
                    if run == ticks {
                        closed = Some(j + run);
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            i = closed.unwrap_or(i + ticks);
            continue;
        }
        match bytes[i] {
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Where the address starts in `slice`, an inline image.
fn inline_dest_start(slice: &str) -> Option<usize> {
    if !slice.starts_with("![") {
        return None;
    }
    let label_end = find_label_end(slice, 2)?;
    (slice.as_bytes().get(label_end + 1) == Some(&b'(')).then_some(label_end + 2)
}

fn normalize_ref_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Extracts the raw destination from a CommonMark reference definition span
/// (`[label]: dest` or multiline `[label]:\n  dest`), mirroring
/// `remarkWindowsPaths.ts:128-140`.
fn extract_definition_dest(slice: &str) -> Option<ExtractedDestination<'_>> {
    let trimmed = slice.trim_start_matches(' ');
    let lead = slice.len() - trimmed.len();
    if !trimmed.starts_with('[') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b']' {
            break;
        }
        i += 1;
    }
    if i >= bytes.len() || bytes.get(i + 1) != Some(&b':') {
        return None;
    }
    extract_destination_at(trimmed, i + 2).map(|dest| ExtractedDestination {
        raw: dest.raw,
        angled: dest.angled,
        span: (lead + dest.span.start)..(lead + dest.span.end),
    })
}

/// Converts a raw Markdown image destination into a local file path (matching
/// `fileReference()` in the desktop frontend), returning `None` for remote URLs
/// and non-file URI schemes.
pub(crate) fn normalize_local_image_ref(href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let mut is_file_url = false;
    let mut path = href;
    if let Some(rest) = strip_ascii_prefix(path, "file://") {
        is_file_url = true;
        if rest.starts_with('/') {
            path = rest;
        } else {
            let after_localhost = strip_ascii_prefix(rest, "localhost/")?;
            path = &rest[rest.len() - after_localhost.len() - 1..];
        }
    } else if !is_windows_drive_path(path) && has_uri_scheme(path) {
        return None;
    }

    if let Some((before_hash, _)) = path.split_once('#') {
        path = before_hash;
    }
    if path.is_empty() {
        return None;
    }

    let mut decoded = percent_decode_or_raw(path);
    if is_file_url && decoded.len() >= 3 {
        let bytes = decoded.as_bytes();
        if bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && matches!(bytes.get(3), Some(b'/' | b'\\'))
        {
            decoded.remove(0);
        }
    }
    (!decoded.is_empty()).then_some(decoded)
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn is_windows_drive_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return false;
    }
    bytes[2] == b'/'
        || bytes[2] == b'\\'
        || (bytes.len() >= 5
            && bytes[2] == b'%'
            && bytes[3] == b'5'
            && matches!(bytes[4], b'c' | b'C'))
}

fn has_uri_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn percent_decode_or_raw(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2)) else {
                return s.to_owned();
            };
            let (Some(hi), Some(lo)) = (hex_val(hi), hex_val(lo)) else {
                return s.to_owned();
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn mime_extension(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        _ => "png",
    }
}

fn is_single_normal_component(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

/// Expands a leading `$TMPDIR` against `thread_tmpdir`, as the file tools do
/// (`tmpdir::expand`), then resolves `~/` and relative paths against `cwd`.
pub(crate) fn resolve_ref_path(ref_path: &str, cwd: &str, thread_tmpdir: Option<&Path>) -> PathBuf {
    thread_tmpdir
        .and_then(|dir| river_pilot_harness::tmpdir::expand(ref_path, dir))
        .map_or_else(|| join_document_path(ref_path, cwd), PathBuf::from)
}

enum ProtectedClass {
    /// Allowed to capture from disk.
    Allowed,
    /// Already stored inside this daemon's own verified `captures/` or
    /// `attachments/` root; durable and readable over peer links as-is.
    AlreadyCaptured,
    /// Inside `strict_denied` or non-worktree `data_denied`; never capture or
    /// serve through the capture fallback.
    Denied,
}

/// Mirrors `check_peer_image_path_confinement` (`session.rs`) for protected
/// River Pilot directories and verified `captures/` / `attachments/` subtrees.
fn classify_protected(
    resolved: &Path,
    canon_root: Option<&Path>,
    strict_denied: &[PathBuf],
    data_denied: &[PathBuf],
) -> ProtectedClass {
    let deny_ci = cfg!(target_os = "windows");
    if let Some(root) = canon_root {
        for sub in ["captures", "attachments"] {
            let verified_dir = root.join(sub);
            if let Some(relative) = confinement_strip_prefix_mode(resolved, &verified_dir, false)
                && relative.components().next().is_some()
                && !strict_denied.iter().any(|denied| {
                    confinement_starts_with_mode(resolved, denied, deny_ci)
                        && !confinement_strictly_under_mode(&verified_dir, denied, false)
                })
                && !data_denied.iter().any(|denied| {
                    confinement_starts_with_mode(resolved, denied, deny_ci)
                        && !confinement_strictly_under_mode(&verified_dir, denied, false)
                })
            {
                return ProtectedClass::AlreadyCaptured;
            }
        }
    }
    if strict_denied
        .iter()
        .any(|denied| confinement_starts_with_mode(resolved, denied, deny_ci))
    {
        return ProtectedClass::Denied;
    }
    for data_dir in data_denied {
        if confinement_starts_with_mode(resolved, data_dir, deny_ci)
            && managed_worktree_root(resolved, data_dir).is_none()
        {
            return ProtectedClass::Denied;
        }
    }
    ProtectedClass::Allowed
}

/// Captures local images referenced in `texts` for `thread_id` asynchronously on
/// a blocking worker thread. Best-effort: failures are logged and never abort
/// message or artifact persistence.
pub(crate) async fn capture(core: &Core, thread_id: &str, texts: Vec<String>) {
    if !texts.iter().any(|text| has_candidate(text)) {
        return;
    }
    let core = core.clone();
    let thread_id = thread_id.to_owned();
    let joined =
        tokio::task::spawn_blocking(move || capture_blocking(&core, &thread_id, &texts)).await;
    if let Err(error) = joined {
        warn!(%error, "joining markdown image capture task");
    }
}

/// Captures pre-extracted local image references for `thread_id` asynchronously
/// on a blocking worker thread. Best-effort: failures are logged and never abort
/// message or artifact persistence.
pub(crate) async fn capture_refs(core: &Core, thread_id: &str, refs: Vec<String>) {
    if refs.is_empty() {
        return;
    }
    let core = core.clone();
    let thread_id = thread_id.to_owned();
    let joined =
        tokio::task::spawn_blocking(move || capture_refs_blocking(&core, &thread_id, refs)).await;
    if let Err(error) = joined {
        warn!(%error, "joining markdown image capture task");
    }
}

fn capture_blocking(core: &Core, thread_id: &str, texts: &[String]) {
    if !is_single_normal_component(thread_id) || !texts.iter().any(|text| has_candidate(text)) {
        return;
    }
    let mut refs = Vec::new();
    let mut seen = HashSet::new();
    for text in texts {
        for candidate in extract_local_image_refs(text) {
            if seen.insert(candidate.clone()) {
                refs.push(candidate);
                if refs.len() >= MAX_CAPTURED_PER_CALL {
                    break;
                }
            }
        }
        if refs.len() >= MAX_CAPTURED_PER_CALL {
            break;
        }
    }
    capture_refs_blocking(core, thread_id, refs);
}

fn capture_refs_blocking(core: &Core, thread_id: &str, refs: Vec<String>) {
    if !is_single_normal_component(thread_id) || refs.is_empty() {
        return;
    }

    let (cwd, target_flags) = {
        let reader = core.state.reader.lock();
        let Ok(Some(thread)) = reader.find_thread(thread_id) else {
            return;
        };
        if thread.deleted || thread.host != core.state.host {
            return;
        }
        (thread.cwd, thread.flags)
    };

    let tmpdir_parent = crate::agent::tmpdir_parent(core);
    let tmpdir_record = crate::agent::tmpdir_record(core);
    let thread_tmpdir = river_pilot_harness::tmpdir::existing_root(&tmpdir_parent, &tmpdir_record)
        .map(|root| root.join(river_pilot_harness::tmpdir::key(thread_id)));

    let root = core.state.root.clone();
    let canon_root = resolve_for_confinement(&root).ok();
    let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
    let capture_dir = root.join("captures").join(thread_id);
    let mut recorded: Vec<(String, String, String)> = Vec::new();

    for ref_path in refs {
        let joined = resolve_ref_path(&ref_path, &cwd, thread_tmpdir.as_deref());
        if crate::session::has_git_metadata_component(&joined) {
            continue;
        }
        let Ok(resolved) = resolve_for_confinement(&joined) else {
            continue;
        };
        if crate::session::has_git_metadata_component(&resolved) {
            continue;
        }
        match classify_protected(
            &resolved,
            canon_root.as_deref(),
            &strict_denied,
            &data_denied,
        ) {
            ProtectedClass::Denied | ProtectedClass::AlreadyCaptured => continue,
            ProtectedClass::Allowed => {}
        }

        let canonical_str = resolved.to_string_lossy().into_owned();
        let bytes_and_mime = read_valid_image_bytes(&resolved).or_else(|| {
            // If the original file already disappeared (e.g. a child thread
            // retired and swept its `$TMPDIR` before the parent embedded the
            // same path), reuse an existing capture with the exact same
            // canonical path from another owned non-deleted thread whose flags
            // are a subset of ours.
            reuse_existing_capture(core, canon_root.as_deref()?, &canonical_str, &target_flags)
        });
        let Some((bytes, mime)) = bytes_and_mime else {
            continue;
        };

        let capture_name = capture_filename(&bytes, mime);
        let dest = capture_dir.join(&capture_name);
        if dest.parent() != Some(capture_dir.as_path()) {
            continue;
        }
        if !dest.exists()
            && let Err(error) = crate::records::ensure_dir(&capture_dir)
                .and_then(|()| crate::records::atomic_write_bytes(&dest, &bytes))
        {
            debug!(
                %thread_id,
                path = %resolved.display(),
                error = %format!("{error:#}"),
                "writing captured markdown image"
            );
            continue;
        }
        recorded.push((ref_path, canonical_str, capture_name));
    }

    if recorded.is_empty() {
        return;
    }

    commit_capture_rows(core, thread_id, &cwd, &recorded);
}

enum CommitState {
    Committed,
    Deleted,
    Skipped,
}

/// Atomically verifies under one `store` write transaction that `thread_id` is
/// still live and records `rows` in `image_captures`. If the thread was deleted
/// concurrently while files were written, removes its capture directory and
/// records nothing; transient SQLite errors never delete a live thread's
/// captures.
fn commit_capture_rows(
    core: &Core,
    thread_id: &str,
    cwd: &str,
    rows: &[(String, String, String)],
) -> bool {
    let now = Utc::now().to_rfc3339();
    let outcome: Result<CommitState> = {
        let mut store = core.state.store.lock();
        (|| -> Result<CommitState> {
            match store.find_thread(thread_id)? {
                None => Ok(CommitState::Deleted),
                Some(thread) if thread.deleted => Ok(CommitState::Deleted),
                Some(thread) if thread.host != core.state.host => Ok(CommitState::Skipped),
                Some(_) => {
                    let tx = store.conn.write_transaction()?;
                    for (ref_path, canonical_path, capture_name) in rows {
                        tx.execute(
                            "INSERT INTO image_captures(thread_id, ref_path, cwd, canonical_path, capture_name, captured_at) \
                             VALUES(?1, ?2, ?3, ?4, ?5, ?6) \
                             ON CONFLICT(thread_id, ref_path, cwd) DO UPDATE SET \
                               canonical_path = excluded.canonical_path, \
                               capture_name = excluded.capture_name, \
                               captured_at = excluded.captured_at",
                            params![thread_id, ref_path, cwd, canonical_path, capture_name, now],
                        )?;
                    }
                    tx.commit()?;
                    Ok(CommitState::Committed)
                }
            }
        })()
    };
    match outcome {
        Ok(CommitState::Committed) => true,
        Ok(CommitState::Deleted) => {
            if let Err(error) = crate::purge::remove_captures(core, thread_id) {
                debug!(
                    %thread_id,
                    error = %format!("{error:#}"),
                    "removing captures for concurrently deleted thread"
                );
            }
            false
        }
        Ok(CommitState::Skipped) => false,
        Err(error) => {
            debug!(
                %thread_id,
                error = %format!("{error:#}"),
                "recording image_captures rows"
            );
            false
        }
    }
}

/// Opens `path` without following symlinks or blocking on FIFOs and validates
/// that its contents are a supported image within [`MAX_IMAGE_BYTES`].
fn read_valid_image_bytes(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    let (file, metadata) = files::open_canonical_file(path, "Image").ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_IMAGE_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mime = files::image_type(&bytes).or_else(|| files::video_type(&bytes))?;
    Some((bytes, mime))
}

fn capture_filename(bytes: &[u8], mime: &str) -> String {
    let digest = Sha256::digest(bytes);
    format!("md-{}.{}", hex::encode(&digest[..16]), mime_extension(mime))
}

fn reuse_existing_capture(
    core: &Core,
    canon_root: &Path,
    canonical_path: &str,
    target_flags: &BTreeSet<String>,
) -> Option<(Vec<u8>, &'static str)> {
    let candidates: Vec<(String, String, Option<String>)> = {
        let reader = core.state.reader.lock();
        let mut stmt = reader
            .conn
            .prepare(
                "SELECT ic.thread_id, ic.capture_name, \
                        CASE \
                            WHEN json_type(t.body, '$.flags') IS NULL THEN '[]' \
                            WHEN json_type(t.body, '$.flags') = 'array' THEN json_extract(t.body, '$.flags') \
                            ELSE NULL \
                        END \
                 FROM image_captures ic \
                 CROSS JOIN threads t ON t.id = ic.thread_id \
                 WHERE ic.canonical_path = ?1 \
                   AND json_extract(t.body, '$.host') = ?2 \
                   AND coalesce(json_extract(t.body, '$.deleted'), 0) = 0 \
                 ORDER BY ic.captured_at DESC \
                 LIMIT 10",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![canonical_path, core.state.host], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .ok()?;
        rows.flatten().collect()
    };

    for (src_thread_id, capture_name, flags_json) in candidates {
        // Fail closed if `$.flags` is malformed or not a JSON array of strings.
        let Some(flags_json) = flags_json else {
            continue;
        };
        let Ok(src_flags) = serde_json::from_str::<Vec<String>>(&flags_json) else {
            continue;
        };
        // Never copy a flagged (e.g. private) thread's capture into a thread
        // that does not carry all of those flags.
        if !src_flags.iter().all(|f| target_flags.contains(f)) {
            continue;
        }
        if !is_single_normal_component(&src_thread_id) || !is_single_normal_component(&capture_name)
        {
            continue;
        }
        let captures_dir = open_verified_subdir(canon_root, std::ffi::OsStr::new("captures"))?;
        let relative = PathBuf::from(&src_thread_id).join(&capture_name);
        let display = canon_root.join("captures").join(&relative);
        let Ok((file, metadata)) =
            files::open_regular_anchored(&captures_dir, &relative, &display, "Image")
        else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_IMAGE_BYTES as u64 {
            continue;
        }
        let mut bytes = Vec::new();
        if file
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            continue;
        }
        if let Some(mime) = files::image_type(&bytes).or_else(|| files::video_type(&bytes)) {
            return Some((bytes, mime));
        }
    }
    None
}

/// `read_captured_image_at` for `path`, or else for the Windows path it is
/// what is left of (`written_windows_path`).
pub(crate) async fn read_captured_image(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    path: &str,
    cwd: &str,
) -> Result<Option<ImageDocument>> {
    let found = read_captured_image_at(core, actor, policy, path, cwd).await?;
    if found.is_some() {
        return Ok(found);
    }
    match written_windows_path(core, path, cwd).await? {
        Some(written) => read_captured_image_at(core, actor, policy, &written, cwd).await,
        None => Ok(None),
    }
}

/// `read_captured_image`, for a part of an image or a video.
pub(crate) async fn read_captured_media_slice(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    path: &str,
    cwd: &str,
    offset: u64,
    length: usize,
) -> Result<Option<files::MediaSlice>> {
    let found =
        read_captured_media_slice_at(core, actor, policy, path, cwd, offset, length).await?;
    if found.is_some() {
        return Ok(found);
    }
    match written_windows_path(core, path, cwd).await? {
        Some(written) => {
            read_captured_media_slice_at(core, actor, policy, &written, cwd, offset, length).await
        }
        None => Ok(None),
    }
}

/// The path of a captured image that CommonMark leaves `path` of: the phones
/// ask for that, as they lack `restore_windows_dest`. The latest, if several;
/// none if an image was captured by `path` itself. It is only a path to look
/// at: whoever asks for it is held to what holds for that path.
async fn written_windows_path(core: &Core, path: &str, cwd: &str) -> Result<Option<String>> {
    // Only agents on this host wrote the paths of its captures.
    if !cfg!(any(windows, test)) {
        return Ok(None);
    }
    let (core, path, cwd) = (core.clone(), path.to_owned(), cwd.to_owned());
    tokio::task::spawn_blocking(move || {
        let reader = core.state.reader.lock();
        // The two differ in backslashes only.
        let mut stmt = reader.conn.prepare(
            "SELECT ref_path, captured_at FROM image_captures \
             WHERE (cwd = ?1 OR ?1 = '') \
               AND replace(ref_path, '\\', '') = replace(?2, '\\', '')",
        )?;
        let mut rows = stmt.query(params![cwd, path])?;
        let mut latest = None;
        while let Some(row) = rows.next()? {
            let (written, at): (String, String) = (row.get(0)?, row.get(1)?);
            if written == path {
                return Ok(None);
            }
            if is_single_backslash_windows_path(&written) && unescape_commonmark(&written) == path {
                latest = latest.max(Some((at, written)));
            }
        }
        Ok(latest.map(|(_, written)| written))
    })
    .await?
}

/// Serves a previously captured (or safely lazy-backfilled assistant-cited)
/// image from `<root>/captures/<thread_id>/` using an `O_NOFOLLOW`-anchored
/// handle.
///
/// Returns `Ok(None)` when the requested path cannot be resolved, lies inside a
/// protected River Pilot directory, or has no authorized capture.
async fn read_captured_image_at(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    path: &str,
    cwd: &str,
) -> Result<Option<ImageDocument>> {
    let joined = join_document_path(path, cwd);
    if crate::session::has_git_metadata_component(&joined) {
        return Ok(None);
    }
    let root = core.state.root.clone();
    let joined_for_check = joined.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let canon_root = resolve_for_confinement(&root).ok()?;
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        // Fail closed when the requested path cannot be resolved for confinement.
        let canonical = resolve_for_confinement(&joined_for_check).ok()?;
        if crate::session::has_git_metadata_component(&canonical) {
            return None;
        }
        let allowed = !matches!(
            classify_protected(&canonical, Some(&canon_root), &strict_denied, &data_denied,),
            ProtectedClass::Denied
        );
        allowed.then_some((canon_root, canonical))
    })
    .await?;

    let Some((canon_root, canonical)) = checked else {
        return Ok(None);
    };

    let joined_str = joined.to_string_lossy().into_owned();
    let canonical_str = canonical.to_string_lossy().into_owned();

    if let Some(doc) = read_from_capture_table(
        core,
        actor,
        policy,
        &canon_root,
        path,
        cwd,
        &joined_str,
        &canonical_str,
    )
    .await?
    {
        return Ok(Some(doc));
    }

    // Pre-upgrade threads: if the file still exists on disk outside workspaces
    // and is explicitly cited as a Markdown image `![...]` in an
    // assistant-authored transcript item (`kind = 'assistant'`) of an owned,
    // non-deleted, non-withheld thread, snapshot it into `captures/` once and
    // serve it via the anchored handle.
    let core_clone = core.clone();
    let actor_clone = actor.clone();
    let policy_clone = policy.clone();
    let canon_root_clone = canon_root.clone();
    let path_owned = path.to_owned();
    let cwd_owned = cwd.to_owned();
    let backfilled = tokio::task::spawn_blocking(move || {
        lazy_backfill_assistant_cited(
            &core_clone,
            &actor_clone,
            &policy_clone,
            &canon_root_clone,
            &canonical,
        )
    })
    .await??;

    if backfilled {
        return read_from_capture_table(
            core,
            actor,
            policy,
            &canon_root,
            &path_owned,
            &cwd_owned,
            &joined_str,
            &canonical_str,
        )
        .await;
    }

    Ok(None)
}

async fn find_matching_captures(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    path: &str,
    cwd: &str,
    canonical_str: &str,
    joined_str: &str,
) -> Result<Vec<(String, String)>> {
    let core_query = core.clone();
    let actor_query = actor.clone();
    let policy_query = policy.clone();
    let path_owned = path.to_owned();
    let cwd_owned = cwd.to_owned();
    let canonical_owned = canonical_str.to_owned();
    let joined_owned = joined_str.to_owned();

    tokio::task::spawn_blocking(move || -> Result<_> {
        let reader = core_query.state.reader.lock();
        let (withheld, _) = peer_withheld_threads(&reader, &actor_query, &policy_query)?;
        let mut stmt = reader.conn.prepare(
            "SELECT ic.thread_id, ic.capture_name, ic.canonical_path \
             FROM image_captures ic \
             CROSS JOIN threads t ON t.id = ic.thread_id \
             WHERE json_extract(t.body, '$.host') = ?1 \
               AND coalesce(json_extract(t.body, '$.deleted'), 0) = 0 \
               AND ((ic.ref_path = ?2 AND (ic.cwd = ?3 OR ?3 = '')) \
                    OR ic.canonical_path IN (?4, ?5)) \
             ORDER BY ic.captured_at DESC",
        )?;
        let rows = stmt.query_map(
            params![
                core_query.state.host,
                path_owned,
                cwd_owned,
                canonical_owned,
                joined_owned
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (tid, name, recorded_canonical) = row?;
            if crate::session::has_git_metadata_component(Path::new(&recorded_canonical)) {
                continue;
            }
            if !withheld.contains(&tid) {
                out.push((tid, name));
                if out.len() >= 10 {
                    break;
                }
            }
        }
        Ok(out)
    })
    .await?
}

async fn read_captured_media_slice_at(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    path: &str,
    cwd: &str,
    offset: u64,
    length: usize,
) -> Result<Option<files::MediaSlice>> {
    let joined = join_document_path(path, cwd);
    if crate::session::has_git_metadata_component(&joined) {
        return Ok(None);
    }
    let root = core.state.root.clone();
    let joined_for_check = joined.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let canon_root = resolve_for_confinement(&root).ok()?;
        let (strict_denied, data_denied) = river_pilot_protected_roots(&root);
        let canonical = resolve_for_confinement(&joined_for_check).ok()?;
        if crate::session::has_git_metadata_component(&canonical) {
            return None;
        }
        let allowed = !matches!(
            classify_protected(&canonical, Some(&canon_root), &strict_denied, &data_denied),
            ProtectedClass::Denied
        );
        allowed.then_some((canon_root, canonical))
    })
    .await?;

    let Some((canon_root, canonical)) = checked else {
        return Ok(None);
    };

    let joined_str = joined.to_string_lossy().into_owned();
    let canonical_str = canonical.to_string_lossy().into_owned();
    let flag_seq_before = crate::store::current_flag_enable_seq();
    let matches =
        find_matching_captures(core, actor, policy, path, cwd, &canonical_str, &joined_str).await?;

    for (cap_thread_id, capture_name) in matches {
        if !is_single_normal_component(&cap_thread_id) || !is_single_normal_component(&capture_name)
        {
            continue;
        }
        let canon_root_owned = canon_root.clone();
        let Some(captures_dir) = tokio::task::spawn_blocking(move || {
            open_verified_subdir(&canon_root_owned, std::ffi::OsStr::new("captures"))
        })
        .await?
        else {
            return Ok(None);
        };
        let relative = PathBuf::from(&cap_thread_id).join(&capture_name);
        let resolved = canon_root.join("captures").join(&relative);
        if let Ok(slice) =
            files::read_media_slice_anchored(captures_dir, relative, resolved, offset, length).await
        {
            if !thread_still_visible_to_actor(core, actor, policy, &cap_thread_id, flag_seq_before)
                .await?
            {
                continue;
            }
            return Ok(Some(slice));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn read_from_capture_table(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    canon_root: &Path,
    path: &str,
    cwd: &str,
    joined_str: &str,
    canonical_str: &str,
) -> Result<Option<ImageDocument>> {
    let flag_seq_before = crate::store::current_flag_enable_seq();
    let matches =
        find_matching_captures(core, actor, policy, path, cwd, canonical_str, joined_str).await?;

    for (cap_thread_id, capture_name) in matches {
        if !is_single_normal_component(&cap_thread_id) || !is_single_normal_component(&capture_name)
        {
            continue;
        }
        let canon_root_owned = canon_root.to_path_buf();
        let Some(captures_dir) = tokio::task::spawn_blocking(move || {
            open_verified_subdir(&canon_root_owned, std::ffi::OsStr::new("captures"))
        })
        .await?
        else {
            return Ok(None);
        };
        let relative = PathBuf::from(&cap_thread_id).join(&capture_name);
        let resolved = canon_root.join("captures").join(&relative);
        match files::read_image_anchored(captures_dir, relative, resolved).await {
            Ok(doc) => {
                if !thread_still_visible_to_actor(
                    core,
                    actor,
                    policy,
                    &cap_thread_id,
                    flag_seq_before,
                )
                .await?
                {
                    continue;
                }
                return Ok(Some(doc));
            }
            Err(error) => {
                debug!(
                    thread_id = %cap_thread_id,
                    %capture_name,
                    error = %format!("{error:#}"),
                    "reading captured markdown image failed"
                );
            }
        }
    }
    Ok(None)
}

/// Re-verifies that `thread_id` did not become withheld (e.g. marked `private`)
/// while the captured image was being read from disk.
async fn thread_still_visible_to_actor(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    thread_id: &str,
    flag_seq_before: u64,
) -> Result<bool> {
    if !matches!(actor, Actor::Peer(_)) {
        return Ok(true);
    }
    if crate::store::current_flag_enable_seq() == flag_seq_before {
        return Ok(true);
    }
    let core = core.clone();
    let actor = actor.clone();
    let policy = policy.clone();
    let thread_id = thread_id.to_owned();
    tokio::task::spawn_blocking(move || -> Result<bool> {
        let flagged_since =
            crate::store::threads_flagged_since(&core.state.host, flag_seq_before, |flags| {
                !policy.allows_thread_flags(&actor, flags)
            });
        if flagged_since.contains(&thread_id) {
            return Ok(false);
        }
        let reader = core.state.reader.lock();
        let (withheld, _) = peer_withheld_threads(&reader, &actor, &policy)?;
        Ok(!withheld.contains(&thread_id))
    })
    .await?
}

/// Checks whether `canonical_target` exists as a valid regular image on disk
/// and is explicitly cited as a Markdown image `![...]` in an
/// assistant-authored transcript item (`items.body.kind = 'assistant'`, which
/// only the host's own agent loop writes — never peer-writable workflow tables
/// or `question`/`user` items) of an owned, non-deleted, non-withheld thread.
/// If so, snapshots it into that thread's `captures/<thread_id>/` and records
/// it in `image_captures`.
fn lazy_backfill_assistant_cited(
    core: &Core,
    actor: &Actor,
    policy: &CallPolicy,
    canon_root: &Path,
    canonical_target: &Path,
) -> Result<bool> {
    if crate::session::has_git_metadata_component(canonical_target) {
        return Ok(false);
    }
    let (strict_denied, data_denied) = river_pilot_protected_roots(&core.state.root);
    if !matches!(
        classify_protected(
            canonical_target,
            Some(canon_root),
            &strict_denied,
            &data_denied,
        ),
        ProtectedClass::Allowed
    ) {
        return Ok(false);
    }
    let Some(file_name) = canonical_target.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    let Some(fts_query) = fts_phrase_for_filename(file_name) else {
        return Ok(false);
    };

    let candidates: Vec<(String, String, String)> = {
        let reader = core.state.reader.lock();
        let cutoff: i64 = reader
            .conn
            .query_row(
                "SELECT through FROM maintenance WHERE task = ?1",
                [IMAGE_CAPTURES_CUTOFF_TASK],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if cutoff <= 0 {
            return Ok(false);
        }
        let (withheld, _) = peer_withheld_threads(&reader, actor, policy)?;
        let mut stmt = reader.conn.prepare(
            "SELECT s.thread_id, coalesce(json_extract(t.body, '$.cwd'), ''), s.text \
             FROM item_search s \
             JOIN items i ON i.thread_id = s.thread_id AND i.id = s.item_id \
             JOIN threads t ON t.id = s.thread_id \
             WHERE item_search MATCH ?1 \
               AND s.kind = 'agent' \
               AND i.rowid <= ?2 \
               AND json_extract(i.body, '$.kind') = 'assistant' \
               AND json_extract(t.body, '$.host') = ?3 \
               AND coalesce(json_extract(t.body, '$.deleted'), 0) = 0 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM journal j \
                   WHERE j.thread_id = s.thread_id \
                     AND j.kind IN ('imported', 'moved', 'forked') \
               ) \
             LIMIT 25",
        )?;
        let rows = stmt.query_map(params![fts_query, cutoff, core.state.host], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (tid, cwd, text) = row?;
            if !withheld.contains(&tid) && has_candidate(&text) {
                found.push((tid, cwd, text));
            }
        }
        found
    };

    let tmpdir_parent = crate::agent::tmpdir_parent(core);
    let tmpdir_record = crate::agent::tmpdir_record(core);
    let tmpdir_root = river_pilot_harness::tmpdir::existing_root(&tmpdir_parent, &tmpdir_record);

    for (cand_thread_id, cand_cwd, text) in candidates {
        if !is_single_normal_component(&cand_thread_id) {
            continue;
        }
        let thread_tmpdir = tmpdir_root
            .as_ref()
            .map(|r| r.join(river_pilot_harness::tmpdir::key(&cand_thread_id)));
        for ref_path in extract_local_image_refs(&text) {
            let joined = resolve_ref_path(&ref_path, &cand_cwd, thread_tmpdir.as_deref());
            let Ok(resolved) = resolve_for_confinement(&joined) else {
                continue;
            };
            if resolved != canonical_target {
                continue;
            }
            let Some((bytes, mime)) = read_valid_image_bytes(canonical_target) else {
                return Ok(false);
            };
            let capture_dir = core.state.root.join("captures").join(&cand_thread_id);
            let capture_name = capture_filename(&bytes, mime);
            let dest = capture_dir.join(&capture_name);
            if dest.parent() != Some(capture_dir.as_path()) {
                return Ok(false);
            }
            if !dest.exists() {
                crate::records::ensure_dir(&capture_dir)?;
                crate::records::atomic_write_bytes(&dest, &bytes)?;
            }
            let canonical_str = canonical_target.to_string_lossy().into_owned();
            return Ok(commit_capture_rows(
                core,
                &cand_thread_id,
                &cand_cwd,
                &[(ref_path, canonical_str, capture_name)],
            ));
        }
    }

    Ok(false)
}

/// Builds an FTS5 `text : (...)` query from the unicode61 tokens of `file_name`.
fn fts_phrase_for_filename(file_name: &str) -> Option<String> {
    let tokens: Vec<&str> = file_name
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|tok| !tok.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let quoted = tokens
        .into_iter()
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!("text : ({quoted})"))
}
