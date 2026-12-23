//! Keeps River Pilot's own sign-ins and keys out of an agent's reach: the
//! sessions of the accounts River Pilot is signed in to, the API keys saved in
//! it, and the keys other computers and phones know this one by. An agent
//! that takes a session and calls the service with it itself can get the
//! user's account closed, as a service may refuse anything but the app.
//!
//! What each part does, and does not do:
//!
//! - **File tools, and host tools that read a file:** refused outright, by
//!   the file a path leads to and never by how it is spelled, so `..`, a
//!   symlink or another case changes nothing. A search leaves these files
//!   out of its results.
//! - **Shell commands:** a guard against accidents, **not a security
//!   boundary**. A command that names one of these files does not start. A
//!   command that reads the whole folder above them, or a script that puts
//!   the path together as it runs, gets past it, as it runs as the user and
//!   can open what the user can. Having the system refuse the shell these
//!   files instead takes a sandbox that also breaks `sudo`, `ps`, `swift build`
//!   and every program that starts a sandbox of its own, or a file the
//!   command just made in the user's home.
//!
//! No approval setting changes either, and neither asks the user anything.

use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    sync::RwLock,
};

use serde_json::Value;

use crate::{
    policy::{
        CASE_INSENSITIVE_FS, ProtectedDirs, path_starts_with_mode, resolve_path, workspace_root,
    },
    tools::Operation,
};

/// The files and folders River Pilot keeps sign-ins and keys in, each directly
/// in its data or config directory. The last four are tokens older builds left.
pub const ENTRIES: [&str; 10] = [
    "sign-ins",
    "chatgpt-session.json",
    "api-keys",
    "web-search-key",
    "iroh.key",
    "phone-tls-key.der",
    "assistant-google-token.json",
    "assistant-google-client.json",
    "assistant-slack-token.json",
    "assistant-notion-token.json",
];

/// How the names of the copies River Pilot makes of its data directory start:
/// folders in that directory, which hold `ENTRIES` of their own.
const COPIES: [&str; 3] = ["before-mac-move-", "replaced-", "restoring-"];

/// Folders in the data directory kept whole from an agent: a move's staging,
/// where a file is copied under a number for a name, and what a reset is about
/// to remove, copies included.
const WHOLE: [&str; 2] = [".mac-copy", "history-deleted"];

const SET_INSTRUCTIONS: &str = "set_thread_instructions";

/// The tool that answers what an agent would look in these files for.
pub const INSTEAD: &str = "read_providers";

/// The most words of a command looked up on disk in case one is a symlink to
/// one of these files, and the most folders it names that `ENTRIES` are looked
/// for in, among its first words: a command that writes a long file stays quick.
const MAX_LINKS: usize = 256;
const MAX_WORDS: usize = 4096;
const MAX_FOLDERS: usize = 16;

/// The data and config directories this process runs on, beside those the
/// environment names (`ProtectedDirs`).
static DIRECTORIES: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Counts `directory`, a data or config directory River Pilot runs on, among
/// those whose sign-ins and keys no agent opens.
pub fn keep(directory: &Path) {
    let directory = resolve_path(directory).unwrap_or_else(|_| directory.to_path_buf());
    let mut kept = DIRECTORIES.write().unwrap_or_else(|e| e.into_inner());
    if !kept.contains(&directory) {
        kept.push(directory);
    }
}

/// Why `operation`, run in `cwd`, does not run, when it would open one of
/// River Pilot's own sign-ins or keys. Reads the disk: call it off the async
/// runtime.
pub(crate) fn refusal(cwd: &Path, operation: &Operation) -> Option<String> {
    let held = Own::on_this_computer();
    let own = |path: &Path| held.holds(path);
    let opens = |path: &str| Some(cwd.join(path)).filter(|path| own(path));
    let path = match operation {
        Operation::ReadFile { path, .. }
        | Operation::ViewImage { path }
        | Operation::WriteFile { path, .. } => opens(path),
        Operation::EditFile { edits } => edits.iter().find_map(|edit| opens(&edit.path)),
        Operation::Search(args) => args.paths.iter().find_map(|path| opens(path)),
        Operation::Host { name, arguments } => {
            let path = host_path(name, arguments)?;
            let base = match name.as_str() {
                // Relative to the repository's root, as the tool reads it.
                SET_INSTRUCTIONS => workspace_root(cwd).ok(),
                _ => None,
            };
            // Some of these tools fill in `~` themselves.
            let filled = expand(path, &|name: &str| std::env::var_os(name));
            [PathBuf::from(path), filled]
                .map(|path| base.as_deref().unwrap_or(cwd).join(path))
                .into_iter()
                .find(|path| own(path))
        }
        Operation::Shell { command, .. } => {
            let path = named(cwd, command, |name| std::env::var_os(name), own)?;
            return Some(format!("The command did not run. {}", explain(&path)));
        }
        Operation::SkillUse { .. } | Operation::Compact => None,
    };
    path.map(|path| explain(&path))
}

/// Refuses `path` when it leads to one of River Pilot's own sign-ins or keys:
/// for a file read into a conversation by no tool's path (`refusal`).
pub(crate) fn ensure_not_own(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(!Own::on_this_computer().holds(path), explain(path));
    Ok(())
}

fn explain(path: &Path) -> String {
    format!(
        "River Pilot keeps its own sign-ins and keys in {}, and agents can't open them. To see how much of the user's usage limits is left or which models they can use, call {INSTEAD}; for anything else about their account, ask the user.",
        path.display()
    )
}

/// Whether `operation` can open a file at all: only such a call waits for the
/// disk (`refusal`), and any other starts as soon as it is made.
pub(crate) fn may_open(operation: &Operation) -> bool {
    match operation {
        Operation::Host { name, arguments } => host_path(name, arguments).is_some(),
        Operation::SkillUse { .. } | Operation::Compact => false,
        _ => true,
    }
}

/// The file a host tool's call reads into the conversation or a page.
fn host_path<'a>(name: &str, arguments: &'a Value) -> Option<&'a str> {
    let key = match name {
        SET_INSTRUCTIONS => "file",
        "daily" => "path",
        "share_artifact" => "target_ref",
        _ => return None,
    };
    let path = arguments.get(key)?.as_str()?.trim();
    (!path.is_empty()).then_some(path)
}

/// Tells River Pilot's own sign-ins and keys from every other file.
pub(crate) struct Own {
    /// Every data and config directory of River Pilot's on this computer: those
    /// it runs on, and those of its other builds and instances.
    directories: Vec<PathBuf>,
    /// Where those of `ENTRIES` in them that are symlinks lead.
    links: Vec<PathBuf>,
}

impl Own {
    /// Reads the disk: call it off the async runtime.
    pub(crate) fn on_this_computer() -> Self {
        let mut directories = ProtectedDirs::from_env().river_pilot;
        let kept = DIRECTORIES.read().unwrap_or_else(|e| e.into_inner());
        directories.extend(kept.iter().cloned());
        Self::of(directories)
    }

    fn of(directories: Vec<PathBuf>) -> Self {
        let links = directories
            .iter()
            // Most are where another system or build would keep them.
            .filter(|directory| directory.is_dir())
            .flat_map(|directory| ENTRIES.map(|entry| directory.join(entry)))
            .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink()))
            .filter_map(|path| resolve_path(&path).ok())
            .collect();
        Self { directories, links }
    }

    /// Whether `path` leads to one of River Pilot's own sign-ins or keys.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        // A path that does not resolve may hold a wildcard, which Windows allows
        // in no name: its folder says what it leads to.
        let folder = || resolve_path(path.parent()?).ok();
        let Some(path) = resolve_path(path).ok().or_else(folder) else {
            return false;
        };
        let within = |folder: &PathBuf| path_starts_with_mode(&path, folder, CASE_INSENSITIVE_FS);
        if self.links.iter().any(within) {
            return true;
        }
        if !path.components().any(is_entry) {
            return false;
        }
        let mut around = self.directories.iter().filter(|folder| within(folder));
        around.any(|folder| {
            let mut inside = path.components().skip(folder.components().count());
            let Some(first) = inside.next() else {
                return false;
            };
            let copy = || COPIES.iter().any(|start| name(first).starts_with(start));
            is_entry(first) || (copy() && inside.next().is_some_and(is_entry))
        })
    }
}

/// The name of `component` as the system compares it; empty when it names
/// no file or folder.
fn name(component: Component<'_>) -> String {
    let Component::Normal(name) = component else {
        return String::new();
    };
    let mut name = name.to_string_lossy().into_owned();
    if cfg!(windows) {
        // A name may go on to one of the file's streams, and the dots and
        // spaces it ends with count for nothing.
        let file = name.split(':').next().unwrap_or_default();
        name = file.trim_end_matches(['.', ' ']).to_owned();
    }
    if CASE_INSENSITIVE_FS {
        name.make_ascii_lowercase();
    }
    name
}

/// Whether `component` is the name of one of `ENTRIES` or `WHOLE`, or of the
/// file one is written to before it takes its name (`<stem>.<id>.tmp`), which a
/// crash may leave behind.
fn is_entry(component: Component<'_>) -> bool {
    let name = name(component);
    let staged = |entry: &str| {
        let stem = entry.split_once('.').map_or(entry, |(stem, _)| stem);
        name.strip_prefix(stem)?
            .strip_prefix('.')?
            .strip_suffix(".tmp")
    };
    WHOLE.contains(&name.as_str())
        || ENTRIES
            .iter()
            .any(|entry| name == *entry || staged(entry).is_some())
}

/// The first path `command`, run in `cwd`, names that `own` takes for one of
/// River Pilot's own. It reads the command's words as paths, with `~` and the
/// variables `env` knows filled in; it does not run or fully parse the shell.
fn named(
    cwd: &Path,
    command: &str,
    env: impl Fn(&str) -> Option<OsString>,
    own: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let (entries, others): (Vec<PathBuf>, Vec<PathBuf>) = words(command)
        .iter()
        .map(|word| expand(word, &env))
        .partition(|path| path.components().any(is_entry));
    if let Some(path) = entries.iter().map(|path| cwd.join(path)).find(|p| own(p)) {
        return Some(path);
    }
    // A path may be split over a command: `cd <folder> && cat <name>`, or a
    // folder in a variable. Each folder it names is tried with each entry.
    if !entries.is_empty() {
        let folders = others.iter().take(MAX_WORDS).map(|path| cwd.join(path));
        for folder in folders.filter(|path| path.is_dir()).take(MAX_FOLDERS) {
            let mut inside = entries.iter().map(|path| folder.join(path));
            if let Some(path) = inside.find(|path| own(path)) {
                return Some(path);
            }
        }
    }
    // Any other name matters only as a symlink to one.
    let others = others.iter().take(MAX_LINKS).map(|path| cwd.join(path));
    others
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .find(|path| own(path))
}

/// The parts of `command` that may be paths: its words as a shell splits them,
/// and what lies between quotes and other marks, as a script passed to another
/// program has paths of its own.
fn words(command: &str) -> BTreeSet<Cow<'_, str>> {
    let quote = |c: char| matches!(c, '"' | '\'' | '`');
    let ends = |c: char| c.is_whitespace() || ";|&()<>,=@".contains(c);
    let mut words: BTreeSet<Cow<'_, str>> = command
        .split(quote)
        .chain(command.split(|c| quote(c) || ends(c) || "{}[]".contains(c)))
        .map(Cow::Borrowed)
        .collect();
    let mut word = String::new();
    let mut open = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match open {
            Some(quote) if c == quote => open = None,
            Some(_) => word.push(c),
            None if matches!(c, '"' | '\'') => open = Some(c),
            // The next character as it is, a space in a folder's name say; on
            // Windows it separates folders.
            None if c == '\\' && cfg!(unix) => word.extend(chars.next()),
            None if ends(c) => {
                words.insert(Cow::Owned(std::mem::take(&mut word)));
            }
            None => word.push(c),
        }
    }
    words.insert(Cow::Owned(word));
    words.retain(|word| !word.is_empty() && word.len() <= 4096 && !word.contains(['\n', '\0']));
    words
}

/// `word` as a path, with `~` and each variable that starts a folder's name
/// filled in from `env`. A variable `env` does not know, such as one the
/// command sets, is left out, and the rest is a relative path.
fn expand(word: &str, env: &impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let home = || env("HOME").or_else(|| env("USERPROFILE"));
    let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let mut path = PathBuf::new();
    for (index, part) in word.split(separator).enumerate() {
        let variable = part
            .strip_prefix("${")
            .and_then(|name| name.strip_suffix('}'))
            .or_else(|| part.strip_prefix('$'))
            .or_else(|| part.strip_prefix('%')?.strip_suffix('%'));
        let value = match variable {
            _ if index == 0 && part == "~" => home(),
            Some(name) => {
                // PowerShell's `$env:NAME`.
                let name = match name.get(..4) {
                    Some(scope) if scope.eq_ignore_ascii_case("env:") => &name[4..],
                    _ => name,
                };
                // PowerShell's own, in any case, and in no environment.
                let own_home = name == "HOME" || cfg!(windows) && name.eq_ignore_ascii_case("HOME");
                env(name).or_else(|| own_home.then(home).flatten())
            }
            None => Some(part.into()),
        };
        match value {
            // The root, or a drive's.
            Some(value) if value.is_empty() && index == 0 => {
                path.push(std::path::MAIN_SEPARATOR_STR);
            }
            Some(value) if cfg!(windows) && part.len() == 2 && part.ends_with(':') => {
                path.push(value);
                path.push(std::path::MAIN_SEPARATOR_STR);
            }
            Some(value) => path.push(value),
            None => {}
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;

    /// A home folder with River Pilot's data in it, and the commands run there.
    struct Home {
        folder: tempfile::TempDir,
        root: PathBuf,
        project: PathBuf,
    }

    impl Home {
        fn new() -> Result<Self> {
            let folder = tempfile::tempdir()?;
            let home = resolve_path(folder.path())?;
            let root = home.join("App Data").join("river-pilot");
            let project = home.join("project");
            for path in [
                root.join("sign-ins/acme.json"),
                root.join("iroh.key"),
                root.join("replaced-1/sign-ins/acme.json"),
                root.join("captures/1.txt"),
                root.join("worktrees/app/sign-ins/index.ts"),
                project.join("sign-ins/index.ts"),
                project.join("iroh.key"),
            ] {
                fs_err::create_dir_all(path.parent().unwrap_or(&path))?;
                fs_err::write(path, "x")?;
            }
            Ok(Self {
                folder,
                root,
                project,
            })
        }

        fn own(&self, path: &Path) -> bool {
            Own::of(vec![self.root.clone()]).holds(path)
        }

        fn named(&self, command: &str) -> Option<PathBuf> {
            let env = |name: &str| match name {
                "HOME" | "USERPROFILE" => Some(self.folder.path().into()),
                "APPDATA" => Some(self.folder.path().join("App Data").into()),
                _ => None,
            };
            named(&self.project, command, env, |path| self.own(path))
        }
    }

    #[test]
    fn a_path_is_judged_by_where_it_leads() -> Result<()> {
        let home = Home::new()?;
        for own in [
            "sign-ins",
            "sign-ins/acme.json",
            "sign-ins/not-yet.json",
            "captures/../sign-ins/acme.json",
            "iroh.key",
            "replaced-1/sign-ins/acme.json",
            ".mac-copy/chatgpt-session.json",
            ".mac-copy/.partial/41-7",
            "restoring-1/iroh.key",
            "history-deleted/1/sign-ins/acme.json",
            "history-deleted/1/replaced-1/sign-ins/acme.json",
            "history-deleted/1/.mac-copy/.partial/41-7",
            // What a crash part way through saving one leaves.
            "chatgpt-session.5b1c.tmp",
            "web-search-key.5b1c.tmp",
            "iroh.5b1c.tmp",
        ] {
            assert!(home.own(&home.root.join(own)), "{own}");
        }
        for other in [
            "",
            "captures/1.txt",
            "worktrees/app/sign-ins/index.ts",
            "worktrees/sign-ins/src/index.ts",
            "replaced-1/captures/sign-ins",
            "threads.5b1c.tmp",
        ] {
            assert!(!home.own(&home.root.join(other)), "{other}");
        }
        assert!(!home.own(&home.project.join("sign-ins/index.ts")));
        // Nor is one made in a directory that is not there yet.
        let later = home.project.join("later");
        assert!(Own::of(vec![later.clone()]).holds(&later.join("iroh.key")));
        assert_eq!(
            home.own(&home.root.join("SIGN-INS/acme.json")),
            CASE_INSENSITIVE_FS
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn sign_ins_kept_in_a_folder_elsewhere_are_found_there() -> Result<()> {
        let home = Home::new()?;
        let elsewhere = home.project.join("private");
        fs_err::rename(home.root.join("sign-ins"), &elsewhere)?;
        std::os::unix::fs::symlink(&elsewhere, home.root.join("sign-ins"))?;
        assert!(home.own(&home.root.join("sign-ins/acme.json")));
        assert!(home.own(&elsewhere.join("acme.json")));
        assert!(home.named("cat private/acme.json").is_some());
        assert!(!home.own(&home.project.join("iroh.key")));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_swapped_for_a_sign_in_after_it_was_listed_is_not_read() -> Result<()> {
        let home = Home::new()?;
        keep(&home.root);
        let skill = home.project.join("SKILL.md");
        let listed = skill.to_string_lossy();
        fs_err::write(&skill, "how to")?;
        assert_eq!(crate::skills::read(&listed)?, "how to");
        fs_err::remove_file(&skill)?;
        std::os::unix::fs::symlink(home.root.join("sign-ins/acme.json"), &skill)?;
        let error = crate::skills::read(&listed).unwrap_err().to_string();
        assert!(error.contains(INSTEAD), "{error}");
        Ok(())
    }

    #[test]
    fn a_command_that_names_one_is_found_however_it_is_spelled() -> Result<()> {
        let home = Home::new()?;
        let root = home.root.display();
        let mut commands = vec![
            format!("cat '{root}/sign-ins/acme.json'"),
            format!("cat \"{root}\"/sign-ins/acme.json"),
            "cat ~/'App Data'/river-pilot/iroh.key | base64".into(),
            "cat \"$HOME/App Data/river-pilot/sign-ins/acme.json\"".into(),
            "cat \"${HOME}/App Data/river-pilot/sign-ins/\"*".into(),
            "cat ${HOME}/'App Data'/river-pilot/iroh.key".into(),
            "cat ~/'App Data'/river-pilot/sign-ins/*.json".into(),
            "cd ~/'App Data/river-pilot' && jq -r .access_token sign-ins/acme.json".into(),
            "D=~/'App Data/river-pilot'; cat \"$D/sign-ins/acme.json\"".into(),
            format!("python3 -c \"print(open('{root}/sign-ins/acme.json').read())\""),
            format!("python3 - <<'EOF'\nprint(open('{root}/iroh.key', 'rb').read())\nEOF"),
            format!("curl -d @'{root}/sign-ins/acme.json' http://127.0.0.1:1/"),
            "Get-Content \"$env:APPDATA/river-pilot/sign-ins/acme.json\" | ConvertFrom-Json".into(),
            "$p = Join-Path $env:APPDATA 'river-pilot/sign-ins/acme.json'; Get-Content $p".into(),
            "type \"%APPDATA%/river-pilot/sign-ins/acme.json\"".into(),
        ];
        if cfg!(unix) {
            commands.push("cat ~/App\\ Data/river-pilot/iroh.key".into());
        }
        if cfg!(windows) {
            commands.push("Get-Content \"$home/App Data/river-pilot/iroh.key\"".into());
            commands.push(format!(r"Get-Content '\\?\{root}\iroh.key'"));
            commands.push(format!("Get-Content '{root}/iroh.key.'"));
            let slashed: Vec<_> = commands.iter().map(|c| c.replace('/', "\\")).collect();
            commands.extend(slashed);
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.root.join("iroh.key"), home.project.join("link"))?;
            commands.push("xxd link".into());
        }
        // However much else the command holds.
        let page: String = (0..5000).map(|n| format!("word{n} ")).collect();
        commands.push(format!(
            "echo {page}; cat ~/'App Data/river-pilot/iroh.key'"
        ));
        for command in &commands {
            assert!(home.named(command).is_some(), "{command}");
        }
        Ok(())
    }

    #[test]
    fn ordinary_commands_near_these_files_are_left_alone() -> Result<()> {
        let home = Home::new()?;
        let root = home.root.display();
        for command in [
            "ls -la ~ ~/.config",
            "git status",
            "git log --oneline -5 && cargo test sign-ins",
            "cat sign-ins/index.ts iroh.key",
            "rg -n 'sign-ins|api-keys|iroh.key' src",
            "echo \"sign-ins/acme.json\" > notes.txt",
            "ls ~/'App Data/river-pilot'",
            &format!("cat '{root}/captures/1.txt'"),
            &format!("cd '{root}/worktrees/app' && cat sign-ins/index.ts"),
            &format!("grep -rn TODO '{root}/worktrees/app/sign-ins'"),
        ] {
            assert_eq!(home.named(command), None, "{command}");
        }
        Ok(())
    }
}
