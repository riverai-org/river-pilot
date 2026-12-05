//! Holds every test to `stop_all_tests::reopen_with` when it reopens a store
//! a core had open. A core's tasks share the test's runtime and can still be
//! writing as they end, so a store opened while they hold the old one races
//! them for the database, and fails as "database is locked" under load.
//! `reopen_with` shuts the old core down and opens the store only once the
//! old store's last connection has closed and given its lock back; these
//! tests check that it does, and find, in the source of every test file, a
//! reopen that does not go through it.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use tokio::{sync::oneshot, time::timeout};

use crate::stop_all_tests::{core_with_model, reopen_with, until};

/// What opens a store, or a core over one, in the test files.
const OPENERS: &[&str] = &[
    "core_with_model",
    "core_at",
    "core_with",
    "core_in",
    "core",
    "launch",
    "restart",
    "reopen",
    "Store::open",
    "Store::open_locked",
];

/// The openers whose first argument is the store's directory.
const CORE_OPENERS: &[&str] = &[
    "core_with_model",
    "core_at",
    "core_with",
    "core_in",
    "core",
    "launch",
];

/// The helpers that open a store only once the core they are given has let
/// it go: what is opened inside their arguments waits for that.
const HELPERS: &[&str] = &["reopen", "reopen_with", "restart"];

/// What ends the runtime a test's core ran on, and with it every task that
/// could hold the core.
const RUNTIME_ENDS: &[&str] = &["drop(runtime)", "shutdown_timeout("];

/// `source` with every comment, string and character literal blanked to
/// spaces, newlines kept, so what is left is code at the same offsets.
fn code_of(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let blank = |code: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut code[from..to.min(bytes.len())] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        if rest.starts_with(b"//") {
            let end = rest
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(bytes.len(), |end| at + end);
            blank(&mut code, at, end);
            at = end;
        } else if rest.starts_with(b"/*") {
            let (mut depth, mut end) = (0, at);
            while end < bytes.len() {
                if bytes[end..].starts_with(b"/*") {
                    depth += 1;
                    end += 2;
                } else if bytes[end..].starts_with(b"*/") {
                    depth -= 1;
                    end += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    end += 1;
                }
            }
            blank(&mut code, at, end);
            at = end;
        } else if let Some((open, hashes)) =
            raw_string_open(rest).filter(|_| at == 0 || !ident(bytes[at - 1]))
        {
            // r"…", r#"…"#, br"…": closed by the quote and as many hashes.
            let mut close = vec![b'"'];
            close.extend(std::iter::repeat_n(b'#', hashes));
            let start = at + open;
            let end = bytes[start..]
                .windows(close.len())
                .position(|window| window == close.as_slice())
                .map_or(bytes.len(), |end| start + end);
            blank(&mut code, start, end);
            at = end + close.len();
        } else if rest[0] == b'"' {
            let mut end = at + 1;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            blank(&mut code, at + 1, end);
            at = end + 1;
        } else if rest[0] == b'\'' && rest.get(1) == Some(&b'\\') {
            // '\n', '\'', '\u{…}'
            let end = bytes[at + 3..]
                .iter()
                .position(|&byte| byte == b'\'')
                .map_or(bytes.len(), |end| at + 3 + end);
            blank(&mut code, at + 1, end);
            at = end + 1;
        } else if rest[0] == b'\'' && rest.get(2) == Some(&b'\'') {
            blank(&mut code, at + 1, at + 2);
            at += 3;
        } else {
            // Anything else, a lifetime's quote among it, is code.
            at += 1;
        }
    }
    code
}

/// The length of a raw string's opening (`r"`, `r#"`, `br##"`) at the start
/// of `rest`, and its number of hashes, if one starts there.
fn raw_string_open(rest: &[u8]) -> Option<(usize, usize)> {
    let r = usize::from(rest.first() == Some(&b'b'));
    if rest.get(r) != Some(&b'r') {
        return None;
    }
    let hashes = rest[r + 1..]
        .iter()
        .take_while(|&&byte| byte == b'#')
        .count();
    let quote = r + 1 + hashes;
    (rest.get(quote) == Some(&b'"')).then_some((quote + 1, hashes))
}

/// The offset of the bracket closing the one at `open`.
fn closing(code: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    for (at, &byte) in code.iter().enumerate().skip(open) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    code.len()
}

/// Every function body in `code`, as the offsets of its braces.
fn bodies(code: &[u8]) -> Vec<(usize, usize)> {
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut bodies = Vec::new();
    for at in 0..code.len().saturating_sub(3) {
        if &code[at..at + 2] != b"fn"
            || (at > 0 && ident(code[at - 1]))
            || !code[at + 2].is_ascii_whitespace()
        {
            continue;
        }
        let Some(end) = code[at..]
            .iter()
            .position(|&byte| byte == b'{' || byte == b';')
        else {
            continue;
        };
        if code[at + end] == b'{' {
            bodies.push((at + end, closing(code, at + end)));
        }
    }
    bodies
}

/// The calls of `names` in `code[from..to]`, as (offset, name), in order.
/// A name's definition (`fn core(`) is no call.
fn calls<'a>(code: &[u8], names: &[&'a str], from: usize, to: usize) -> Vec<(usize, &'a str)> {
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut found = Vec::new();
    for &name in names {
        let call = format!("{name}(");
        let mut at = from;
        while let Some(next) = code[at..to]
            .windows(call.len())
            .position(|window| window == call.as_bytes())
        {
            let start = at + next;
            if (start == 0 || !ident(code[start - 1])) && !code[..start].ends_with(b"fn ") {
                found.push((start, name));
            }
            at = start + 1;
        }
    }
    found.sort_unstable();
    found
}

/// Where, in `code[from..to]`, the runtime a test's core ran on ends.
fn runtime_ends(code: &[u8], from: usize, to: usize) -> Vec<usize> {
    let mut ends: Vec<usize> = RUNTIME_ENDS
        .iter()
        .flat_map(|marker| {
            code[from..to]
                .windows(marker.len())
                .enumerate()
                .filter(|(_, window)| *window == marker.as_bytes())
                .map(|(at, _)| from + at)
                .collect::<Vec<_>>()
        })
        .collect();
    ends.sort_unstable();
    ends
}

fn line(code: &[u8], at: usize) -> usize {
    code[..at].iter().filter(|&&byte| byte == b'\n').count() + 1
}

/// The reopens in one test file's `source` that do not wait for the old
/// core to let the store go, one line each:
/// - a `drop(core)` followed, in the same function, by anything that opens
///   a store, before the runtime the core ran on ends;
/// - a second core opened over a store directory a function opened one over
///   already, since the runtime it ran on last ended, but for inside
///   `reopen`, `reopen_with` or `restart`, as when the first went at the end
///   of a block.
fn raw_reopens(file: &str, source: &str) -> Vec<String> {
    let code = code_of(source);
    let bodies = bodies(&code);
    let innermost = |at: usize| {
        bodies
            .iter()
            .filter(|(open, close)| *open < at && at < *close)
            .min_by_key(|(open, close)| close - open)
            .copied()
    };
    let mut found = Vec::new();
    for (drop, _) in calls(&code, &["drop"], 0, code.len()) {
        if drop > 0 && code[drop - 1] == b'.' {
            continue;
        }
        let close = closing(&code, drop + 4);
        let dropped = String::from_utf8_lossy(&code[drop + 5..close]).into_owned();
        let core = dropped.split(',').any(|part| {
            part.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace()) == "core"
        });
        if !core {
            continue;
        }
        let Some((_, end)) = innermost(drop) else {
            continue;
        };
        let until = runtime_ends(&code, close, end)
            .first()
            .copied()
            .unwrap_or(end);
        if let Some((open, name)) = calls(&code, OPENERS, close, until).first() {
            found.push(format!(
                "{file}:{}: drop(core) then {name}( at line {} opens the store before the old core lets it go",
                line(&code, drop),
                line(&code, *open)
            ));
        }
    }
    for &(open, close) in &bodies {
        let waiting: Vec<(usize, usize)> = calls(&code, HELPERS, open, close)
            .into_iter()
            .map(|(at, name)| (at, closing(&code, at + name.len())))
            .collect();
        let ends = runtime_ends(&code, open, close);
        // Each directory opened, the line, and the offset it was opened at.
        let mut opened: Vec<(String, usize, usize)> = Vec::new();
        for (at, name) in calls(&code, CORE_OPENERS, open, close) {
            if innermost(at) != Some((open, close))
                || waiting.iter().any(|(from, to)| *from < at && at < *to)
            {
                continue;
            }
            // What was opened before the runtime it ran on ended has gone
            // with it.
            opened.retain(|(_, _, from)| !ends.iter().any(|end| from < end && *end < at));
            let arguments = at + name.len();
            let end = closing(&code, arguments);
            let mut depth = 0usize;
            let first: String = code[arguments + 1..end]
                .iter()
                .take_while(|&&byte| {
                    match byte {
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                        b',' if depth == 0 => return false,
                        _ => {}
                    }
                    true
                })
                .map(|&byte| char::from(byte))
                .collect();
            let directory = first.split_whitespace().collect::<String>();
            // A directory: `root.path()`, `mac_root`. A config or a store
            // as the first argument opens no store by its directory.
            if !directory.contains("root") && !directory.ends_with(".path()") {
                continue;
            }
            match opened.iter().find(|(seen, _, _)| *seen == directory) {
                Some((_, first, _)) => found.push(format!(
                    "{file}:{}: {name}({directory}) reopens the store line {first} opened, \
                     without waiting for that core to let it go",
                    line(&code, at)
                )),
                None => opened.push((directory, line(&code, at), at)),
            }
        }
    }
    found
}

fn test_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs_err::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            test_files(&path, files)?;
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("_tests.rs"))
        {
            files.push(path);
        }
    }
    Ok(())
}

#[test]
fn no_test_reopens_a_store_before_its_old_core_lets_it_go() -> Result<()> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    test_files(&source, &mut files)?;
    files.sort();
    assert!(files.len() > 50, "the test files: {files:?}");
    let mut found = Vec::new();
    for path in &files {
        let file = path.strip_prefix(&source)?.display().to_string();
        found.extend(raw_reopens(&file, &fs_err::read_to_string(path)?));
    }
    assert!(
        found.is_empty(),
        "reopen these through `stop_all_tests::reopen_with` (or `reopen`, \
         `restart`), which wait for the old core to let the store go:\n{}",
        found.join("\n")
    );
    Ok(())
}

#[test]
fn the_guard_finds_a_reopen_that_does_not_wait() {
    let found = |source: &str| raw_reopens("sample_tests.rs", source);
    // Raw: dropped, then opened again at once, by every kind of opener.
    for open in [
        "let core = core_with_model(root.path(), url)?;",
        "let core = core_at(root.path())?;",
        "let core = restart(root.path(), url).await?;",
        "let store = Store::open(root.path())?;",
    ] {
        let raw = format!(
            "async fn reopens() -> Result<()> {{\n    let core = make()?;\n    drop(core);\n    {open}\n    Ok(())\n}}\n"
        );
        let lines = found(&raw);
        assert_eq!(lines.len(), 1, "{raw}: {lines:?}");
        assert!(
            lines[0].starts_with("sample_tests.rs:3: drop(core) then"),
            "{lines:?}"
        );
    }
    // Raw: the first core goes at the end of its block.
    let scoped = "async fn reopens() -> Result<()> {
    let id = {
        let core = core_with_model(root.path(), url)?;
        work(&core)?
    };
    let core = core_with_model(root.path(), url)?;
    Ok(())
}";
    assert_eq!(found(scoped).len(), 1, "{:?}", found(scoped));
    // Raw: two cores dropped together, then opened again.
    let pair = "async fn reopens() -> Result<()> {
    let mac = core_at(mac_root.path())?;
    let vm = core_at(vm_root.path())?;
    drop((mac, vm));
    let mac = core_at(mac_root.path())?;
    let vm = core_at(vm_root.path())?;
    Ok(())
}";
    assert_eq!(found(pair).len(), 2, "{:?}", found(pair));

    // Waiting: through the helpers.
    let waits = "async fn reopens() -> Result<()> {
    let core = core_with_model(root.path(), url)?;
    let core = reopen(core, root.path(), url).await?;
    let core = reopen_with(core, || core_with_model(root.path(), url)).await?;
    let core = restart(core, root.path(), url).await?;
    let store = reopen_with(core, || Store::open(root.path())).await?;
    Ok(())
}";
    assert_eq!(found(waits), Vec::<String>::new());
    // The helper itself drops the core and waits, opening nothing.
    let helper = "pub(crate) async fn reopen_with<T>(core: Core, open: impl FnOnce() -> Result<T>) -> Result<T> {
    core.state.agent.shutdown();
    let old = Arc::downgrade(&core.state);
    drop(core);
    until(\"the old core to release its store\", || Ok(old.strong_count() == 0)).await?;
    open()
}";
    assert_eq!(found(helper), Vec::<String>::new());
    // Waiting: the runtime the core ran on ends first.
    let runtime = "fn reopens() -> Result<()> {
    let (core, runtime) = reopen(root.path())?;
    drop(core);
    drop(runtime);
    let (core, runtime) = reopen(root.path())?;
    Ok(())
}";
    assert_eq!(found(runtime), Vec::<String>::new());
    // A drop with no reopen after it in its function, and a reopen that is
    // only words in a comment or a string.
    let words = "fn ends() {
    drop(core);
}
fn other() -> Result<()> {
    // drop(core); let core = core_at(root.path())?;
    let text = \"drop(core); let core = core_at(root.path())?;\";
    let raw = r#\"drop(core); core_with_model(root.path(), url)\"#;
    let core = core_at(root.path())?;
    Ok(())
}";
    assert_eq!(found(words), Vec::<String>::new());
    // Different stores, and a first argument that is no directory.
    let different = "async fn two() -> Result<()> {
    let a = core(a_root.path())?;
    let b = core(b_root.path())?;
    let (_root, first) = core_with(config, None);
    let (_root, second) = core_with(config, None);
    Ok(())
}";
    assert_eq!(found(different), Vec::<String>::new());
}

/// A runtime that ends between two opens of one store ends what the first
/// opened, whatever opens the second.
#[test]
fn the_guard_takes_a_runtime_that_ended_for_the_old_cores_end() {
    let sample = "fn reopens() -> Result<()> {
    let core = core_at(root.path())?;
    drop(core);
    drop(runtime);
    let core = core_at(root.path())?;
    Ok(())
}";
    assert_eq!(raw_reopens("sample_tests.rs", sample), Vec::<String>::new());
}

/// Interleaving where `reopen_with` lets its core go
/// while another holder keeps the old store, and that holder, the last,
/// drops it on another thread, where the store's connection is slow to
/// close. Until it has closed and given the store's lock back, the helper
/// opens nothing: no open over a store still held, so no "database is
/// locked".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopen_opens_nothing_until_the_old_store_has_closed() -> Result<()> {
    /// Held by the old store's connection: dropped as the connection
    /// closes, and holding that up until the test lets it go on.
    struct SlowClose {
        closing: Option<oneshot::Sender<()>>,
        go_on: std::sync::mpsc::Receiver<()>,
    }
    impl Drop for SlowClose {
        fn drop(&mut self) {
            if let Some(closing) = self.closing.take() {
                let _ = closing.send(());
            }
            let _ = self.go_on.recv();
        }
    }
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let (closing, closed) = oneshot::channel();
    let (go_on, held_up) = std::sync::mpsc::channel();
    let slow = SlowClose {
        closing: Some(closing),
        go_on: held_up,
    };
    core.state.store.lock().conn.update_hook(Some(
        move |_: rusqlite::hooks::Action, _: &str, _: &str, _: i64| {
            let _ = &slow;
        },
    ))?;
    let lock = root.path().join("store.lock");
    let old = std::sync::Arc::downgrade(&core.state);
    let holder = core.clone();
    let mut reopening =
        tokio::spawn(
            async move { reopen_with(core, move || Ok(crate::store::lock_held(&lock))).await },
        );
    until("the helper to let its core go", || {
        Ok(old.strong_count() == 1)
    })
    .await?;
    let dropping = tokio::task::spawn_blocking(move || drop(holder));
    timeout(Duration::from_secs(10), closed).await??;
    // The old store's connection is closing, and holds the lock: a helper
    // that opens now opens over it.
    let early = timeout(Duration::from_secs(1), &mut reopening).await;
    drop(go_on);
    dropping.await?;
    let (opened_early, held) = match early {
        Ok(reopened) => (true, reopened??),
        Err(_) => (false, reopening.await??),
    };
    assert!(
        !opened_early,
        "reopen_with opened while the old store's connection was still closing (lock held: {held:?})"
    );
    assert_eq!(held, Some(false), "the old store gave its lock back first");
    Ok(())
}
