//! Launch agents another app left behind on a Mac that would run this one.
//!
//! An older River Pilot under another bundle identifier, replaced in Finder by
//! this one at the same path (`/Applications/River Pilot.app`), leaves its launch
//! agents loaded under its own labels: a daemon agent that keeps
//! `<app>/Contents/MacOS/river-pilot daemon run` alive, which is now this app's
//! daemon run a second time and racing this app's agent for the socket and
//! the store, and an hourly self-healing installer that takes this bundle
//! for a damaged copy of its own app and reinstalls that app over it
//! (`install::retire_replaced`). So this app removes, from the user's own
//! `~/Library/LaunchAgents`, every agent under a label it does not use that
//! runs exactly its daemon, or that replaced installer's heal ([`ours`]).
//!
//! An agent is matched by the program and arguments it runs, never by its
//! label ([`stale`]), from its property list as the system's own parser
//! reads it (`plutil`), and booted out only when launchd loaded it from
//! that file running that command (`agent::bootout`). Whatever this cannot
//! establish for certain stays: a symbolic link or a file one leads to, a
//! property list that does not read, or anything that runs something else.
//! An app at another path (a renamed copy taking turns with this one)
//! runs another daemon and keeps its agents.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tracing::{info, warn};

use crate::{agent, daemon_agent, state::Paths};

/// A program an agent starts: its executable and the arguments after
/// `argv[0]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Command {
    pub fn new(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.program.display())?;
        self.args.iter().try_for_each(|arg| write!(f, " {arg}"))
    }
}

/// This build's launch agents: their labels, which are never removed, and
/// the commands they run, which no agent of another label may.
#[derive(Clone, Debug)]
pub struct Ours {
    pub labels: Vec<String>,
    pub commands: Vec<Command>,
}

impl Ours {
    fn labelled(&self, label: &str) -> bool {
        self.labels.iter().any(|own| own == label)
    }
}

/// This app's labels, and `commands`, which no agent of another label may
/// run, in the order their agents are removed.
pub fn ours(commands: Vec<Command>) -> Ours {
    Ours {
        labels: vec![agent::label().to_owned(), daemon_agent::label().to_owned()],
        commands,
    }
}

/// The heal of the installer of the app this one replaced: `Paths::new`'s,
/// `~/.local/bin/river-pilot-installer heal` under `home`. Its agent is this
/// app's to remove only while that app's state would heal this app's path
/// (`install::retire_replaced`).
pub fn replaced_heal(home: &Path) -> Command {
    Command::new(Paths::new(home.to_owned()).installer(), &["heal"])
}

/// The daemon of the app at `app`, as a launch agent runs it.
pub fn daemon(app: &Path) -> Command {
    Command::new(
        app.join(format!(
            "Contents/MacOS/{}",
            crate::flavor::current().executable_name
        )),
        &["daemon", "run"],
    )
}

/// launchd, behind the installer's test seam (`Platform`).
pub trait Manager {
    /// The property list at `file` as JSON, read by the system's own parser
    /// (`agent::plist`).
    fn plist(&self, file: &Path) -> Result<serde_json::Value>;
    /// Boots out `label`, when launchd has it loaded, only if it was loaded
    /// from `file` and runs `command` (`agent::bootout`); a label launchd
    /// does not have is no error.
    fn unload(&self, label: &str, file: &Path, command: &Command) -> Result<()>;
}

/// A file in `~/Library/LaunchAgents`, with what [`stale`] needs of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Its name in the directory.
    pub name: String,
    /// Whether it is a symbolic link.
    pub link: bool,
    /// Where it is, symbolic links resolved.
    pub path: PathBuf,
    /// Its property list as `plutil` reads it; none when it was not read.
    pub plist: Option<serde_json::Value>,
}

impl File {
    /// Whether this might be another build's agent, before reading it: a
    /// regular, visible property list not named after one of ours.
    fn candidate(&self, ours: &Ours) -> bool {
        !self.link
            && !self.name.starts_with('.')
            && self
                .name
                .strip_suffix(".plist")
                .is_some_and(|stem| !ours.labelled(stem))
    }
}

/// An agent another build left: its file, its label, and what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stale {
    pub file: String,
    pub label: String,
    pub command: Command,
}

/// The agents among `files` another build left: a regular file, not linked
/// to from the directory, whose label is not one of ours, and that runs
/// exactly one of our commands. In the order of `ours.commands`.
pub fn stale(files: &[File], ours: &Ours) -> Vec<Stale> {
    let linked = |file: &File| {
        files
            .iter()
            .any(|other| other.link && other.path == file.path)
    };
    let mut found: Vec<(usize, Stale)> = files
        .iter()
        .filter(|file| file.candidate(ours) && !linked(file))
        .filter_map(|file| {
            let (label, command) = launch_agent(file.plist.as_ref()?)?;
            if ours.labelled(&label) {
                return None;
            }
            let rank = ours.commands.iter().position(|ours| *ours == command)?;
            Some((
                rank,
                Stale {
                    file: file.name.clone(),
                    label,
                    command,
                },
            ))
        })
        .collect();
    found.sort_by(|a, b| (a.0, &a.1.file).cmp(&(b.0, &b.1.file)));
    found.into_iter().map(|(_, stale)| stale).collect()
}

/// A launch agent's label and what it runs: `Program`, or else the first
/// of `ProgramArguments`, with the rest of `ProgramArguments` as its
/// arguments. None unless each of them is there and a string.
fn launch_agent(plist: &serde_json::Value) -> Option<(String, Command)> {
    let label = plist.get("Label")?.as_str()?.to_owned();
    let arguments = match plist.get("ProgramArguments") {
        None => Vec::new(),
        Some(arguments) => arguments
            .as_array()?
            .iter()
            .map(|argument| argument.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?,
    };
    let program = match plist.get("Program") {
        Some(program) => program.as_str()?.to_owned(),
        None => arguments.first()?.clone(),
    };
    let args = arguments.into_iter().skip(1).collect();
    Some((
        label,
        Command {
            program: program.into(),
            args,
        },
    ))
}

/// Removes the stale agents in `directory` (`stale`): boots each out
/// through `manager` and deletes its file once it is out. A failure is a
/// warning: a leftover agent is worth a log line, not a failed install. One
/// that would not boot out keeps its file, so the next sweep finds it
/// again. Returns the labels removed.
pub fn sweep(directory: &Path, ours: &Ours, manager: &dyn Manager) -> Vec<String> {
    let files = match read(directory, ours, manager) {
        Ok(files) => files,
        Err(error) => {
            warn!(
                error = format!("{error:#}"),
                directory = %directory.display(),
                "reading the launch agents other River Pilot builds may have left"
            );
            return Vec::new();
        }
    };
    let mut removed = Vec::new();
    for agent in stale(&files, ours) {
        let path = directory.join(&agent.file);
        if let Err(error) = manager.unload(&agent.label, &path, &agent.command) {
            warn!(
                error = format!("{error:#}"),
                agent = %agent.label,
                "could not boot out a launch agent another River Pilot build left; it stays for the next install"
            );
            continue;
        }
        match fs_err::remove_file(&path) {
            Ok(()) => {
                info!(
                    agent = %agent.label,
                    file = %path.display(),
                    command = %agent.command,
                    "removed a launch agent another River Pilot build left, which ran this River Pilot's daemon or installer"
                );
                removed.push(agent.label);
            }
            Err(error) => warn!(
                error = format!("{error:#}"),
                agent = %agent.label,
                "could not delete a launch agent another River Pilot build left"
            ),
        }
    }
    removed
}

/// The files and symbolic links in `directory`, each candidate read
/// through `manager`; none when the directory does not exist. A link is
/// listed whatever it leads to, so the file it leads to is known.
fn read(directory: &Path, ours: &Ours, manager: &dyn Manager) -> Result<Vec<File>> {
    let entries = match fs_err::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            continue;
        }
        let Ok(path) = fs_err::canonicalize(entry.path()) else {
            continue;
        };
        let mut file = File {
            name,
            link: kind.is_symlink(),
            path,
            plist: None,
        };
        if file.candidate(ours) && kind.is_file() && mentions(&entry.path(), ours) {
            match manager.plist(&entry.path()) {
                Ok(plist) => file.plist = Some(plist),
                Err(error) => warn!(
                    error = format!("{error:#}"),
                    file = %entry.path().display(),
                    "reading a launch agent; it stays"
                ),
            }
        }
        files.push(file);
    }
    Ok(files)
}

/// Whether the file at `path` names the executable of one of `ours`'s
/// commands anywhere in it, as text (an XML property list's, or a binary
/// one's ASCII strings) or as UTF-16 (a binary one's other strings): a
/// cheap look before asking `plutil`, which runs once per file it reads,
/// on the window's way to its daemon. One that cannot be read is looked at
/// as `plutil` would.
fn mentions(path: &Path, ours: &Ours) -> bool {
    let Ok(bytes) = fs_err::read(path) else {
        return true;
    };
    ours.commands.iter().any(|command| {
        let Some(name) = command.program.file_name().and_then(|name| name.to_str()) else {
            return true;
        };
        let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        [name.as_bytes(), &utf16]
            .iter()
            .any(|needle| bytes.windows(needle.len()).any(|window| window == *needle))
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap};

    use anyhow::{Context, bail};
    use serde_json::{Value, json};

    use super::*;

    const HOME: &str = "/Users/ada";
    const APP: &str = "/Applications/River Pilot.app";
    const RIVER_PILOT: &str = "/Applications/River Pilot.app/Contents/MacOS/river-pilot";
    const INSTALLER: &str = "/Users/ada/.local/bin/river-pilot-installer";

    fn mac() -> Ours {
        ours(vec![replaced_heal(Path::new(HOME)), daemon(Path::new(APP))])
    }

    /// A launch agent as `plutil -convert json` reads one.
    fn agent(label: &str, arguments: &[&str]) -> Value {
        json!({
            "Label": label,
            "ProgramArguments": arguments,
            "RunAtLoad": true,
            "KeepAlive": true,
        })
    }

    fn own(label: &str) -> String {
        format!("{label}.plist")
    }

    /// A regular file in `/agents`.
    fn file(name: &str, plist: Option<Value>) -> File {
        File {
            name: name.to_owned(),
            link: false,
            path: Path::new("/agents").join(name),
            plist,
        }
    }

    fn labels(files: &[File]) -> Vec<String> {
        stale(files, &mac())
            .into_iter()
            .map(|stale| stale.label)
            .collect()
    }

    #[test]
    fn an_agent_is_stale_only_when_another_label_runs_exactly_this_daemon_or_installer() {
        let daemon = [RIVER_PILOT, "daemon", "run"];
        let heal = [INSTALLER, "heal"];
        let cases: Vec<(&str, File, Option<&str>)> = vec![
            (
                "this build's daemon agent",
                file(
                    &own(daemon_agent::LABEL),
                    Some(agent(daemon_agent::LABEL, &daemon)),
                ),
                None,
            ),
            (
                "this build's installer agent",
                file(&own(agent::LABEL), Some(agent(agent::LABEL, &heal))),
                None,
            ),
            (
                "this build's label in a file of another name",
                file("copy.plist", Some(agent(daemon_agent::LABEL, &daemon))),
                None,
            ),
            (
                "another label in a file of this build's name",
                file(
                    &own(daemon_agent::LABEL),
                    Some(agent("org.example.river-pilot.daemon", &daemon)),
                ),
                None,
            ),
            (
                "another label running this daemon",
                file(
                    "org.example.river-pilot.daemon.plist",
                    Some(agent("org.example.river-pilot.daemon", &daemon)),
                ),
                Some("org.example.river-pilot.daemon"),
            ),
            (
                "another label running this installer's heal",
                file(
                    "org.example.river-pilot.installer.plist",
                    Some(agent("org.example.river-pilot.installer", &heal)),
                ),
                Some("org.example.river-pilot.installer"),
            ),
            (
                "the daemon as `Program`, `ProgramArguments` its argv",
                file(
                    "org.example.program.plist",
                    Some(json!({
                        "Label": "org.example.program",
                        "Program": RIVER_PILOT,
                        "ProgramArguments": ["river-pilot", "daemon", "run"],
                    })),
                ),
                Some("org.example.program"),
            ),
            (
                "the heal with more arguments",
                file(
                    "org.example.heal.plist",
                    Some(agent("org.example.heal", &[INSTALLER, "heal", "--verbose"])),
                ),
                None,
            ),
            (
                "an unrelated agent",
                file(
                    "org.example.sync.plist",
                    Some(agent(
                        "org.example.sync",
                        &["/usr/local/bin/sync", "--watch"],
                    )),
                ),
                None,
            ),
            (
                "an unrelated program with the same arguments",
                file(
                    "org.example.helper.plist",
                    Some(agent(
                        "org.example.helper",
                        &["/usr/local/bin/helper", "daemon", "run"],
                    )),
                ),
                None,
            ),
            (
                "the daemon of an app at another path",
                file(
                    "org.example.old.plist",
                    Some(agent(
                        "org.example.old",
                        &[
                            "/Applications/River Pilot Old.app/Contents/MacOS/river-pilot",
                            "daemon",
                            "run",
                        ],
                    )),
                ),
                None,
            ),
            (
                "the daemon of a source build",
                file(
                    "org.example.dev.plist",
                    Some(agent(
                        "org.example.dev",
                        &[
                            "/Users/ada/code/river-pilot/target/release/bundle/macos/River Pilot.app/Contents/MacOS/river-pilot",
                            "daemon",
                            "run",
                        ],
                    )),
                ),
                None,
            ),
            (
                "an installer at another path",
                file(
                    "org.example.other.plist",
                    Some(agent(
                        "org.example.other",
                        &["/usr/local/bin/river-pilot-installer", "heal"],
                    )),
                ),
                None,
            ),
            (
                "this app's window at login",
                file(
                    "org.example.login.plist",
                    Some(agent("org.example.login", &[RIVER_PILOT])),
                ),
                None,
            ),
            (
                "another daemon command",
                file(
                    "org.example.status.plist",
                    Some(agent(
                        "org.example.status",
                        &[RIVER_PILOT, "daemon", "status"],
                    )),
                ),
                None,
            ),
            (
                "another installer command",
                file(
                    "org.example.stage.plist",
                    Some(agent("org.example.stage", &[INSTALLER, "stage"])),
                ),
                None,
            ),
            (
                "another `Program`, whatever `ProgramArguments` says",
                file(
                    "org.example.wrapper.plist",
                    Some(json!({
                        "Label": "org.example.wrapper",
                        "Program": "/usr/local/bin/wrapper",
                        "ProgramArguments": daemon,
                    })),
                ),
                None,
            ),
            (
                "the installer as `Program` with no arguments",
                file(
                    "org.example.bare.plist",
                    Some(json!({"Label": "org.example.bare", "Program": INSTALLER})),
                ),
                None,
            ),
            (
                "a property list that did not read",
                file("org.example.broken.plist", None),
                None,
            ),
            (
                "no label",
                file(
                    "org.example.unlabelled.plist",
                    Some(json!({"ProgramArguments": daemon})),
                ),
                None,
            ),
            (
                "an argument that is not a string",
                file(
                    "org.example.number.plist",
                    Some(json!({
                        "Label": "org.example.number",
                        "ProgramArguments": [RIVER_PILOT, "daemon", "run", 1],
                    })),
                ),
                None,
            ),
            (
                "a property list that is not a dictionary",
                file("org.example.array.plist", Some(json!(daemon))),
                None,
            ),
            (
                "a file that is not a property list's",
                file(
                    "org.example.river-pilot.daemon.plist.bak",
                    Some(agent("org.example.river-pilot.daemon", &daemon)),
                ),
                None,
            ),
            (
                "a hidden file",
                file(
                    ".org.example.river-pilot.daemon.plist",
                    Some(agent("org.example.river-pilot.daemon", &daemon)),
                ),
                None,
            ),
            (
                "a symbolic link",
                File {
                    link: true,
                    ..file(
                        "org.example.river-pilot.daemon.plist",
                        Some(agent("org.example.river-pilot.daemon", &daemon)),
                    )
                },
                None,
            ),
        ];
        for (why, file, expected) in &cases {
            let expected: Vec<String> = expected.iter().map(|label| (*label).to_owned()).collect();
            assert_eq!(labels(std::slice::from_ref(file)), expected, "{why}");
        }
        // Together: the installer's twin first, then the daemons.
        let files: Vec<File> = cases
            .into_iter()
            .map(|(_, file, _)| file)
            .filter(|file| file.name != own(daemon_agent::LABEL) && !file.link)
            .collect();
        assert_eq!(
            labels(&files),
            [
                "org.example.river-pilot.installer",
                "org.example.program",
                "org.example.river-pilot.daemon",
            ]
        );
        let first = &stale(&files, &mac())[0];
        assert_eq!(first.file, "org.example.river-pilot.installer.plist");
        assert_eq!(first.command, Command::new(INSTALLER, &["heal"]));
    }

    /// Unless the replaced app's state would heal this app's path, its
    /// installer's agent is that app's business, and only this app's
    /// daemon is looked for.
    #[test]
    fn the_shared_heal_is_stale_only_while_it_would_heal_this_app() {
        let heal = file(
            "org.example.river-pilot.installer.plist",
            Some(agent(
                "org.example.river-pilot.installer",
                &[INSTALLER, "heal"],
            )),
        );
        let second = file(
            "org.example.river-pilot.daemon.plist",
            Some(agent(
                "org.example.river-pilot.daemon",
                &[RIVER_PILOT, "daemon", "run"],
            )),
        );
        let files = [heal, second];
        let found = |commands| -> Vec<String> {
            stale(&files, &ours(commands))
                .into_iter()
                .map(|stale| stale.label)
                .collect()
        };
        assert_eq!(
            found(vec![replaced_heal(Path::new(HOME)), daemon(Path::new(APP))]),
            [
                "org.example.river-pilot.installer",
                "org.example.river-pilot.daemon"
            ]
        );
        assert_eq!(
            found(vec![daemon(Path::new(APP))]),
            ["org.example.river-pilot.daemon"]
        );
        assert_eq!(
            found(vec![replaced_heal(Path::new(HOME))]),
            ["org.example.river-pilot.installer"]
        );
    }

    /// The look before `plutil` finds a program's name as text and as a
    /// binary property list's UTF-16, and passes a file it cannot read.
    #[test]
    fn only_a_file_naming_one_of_the_programs_is_read() {
        let root = tempfile::tempdir().unwrap();
        let ours = mac();
        let write = |name: &str, bytes: &[u8]| {
            let path = root.path().join(name);
            fs_err::write(&path, bytes).unwrap();
            path
        };
        assert!(mentions(
            &write(
                "xml.plist",
                b"<string>/Applications/River Pilot.app/Contents/MacOS/river-pilot</string>"
            ),
            &ours
        ));
        let utf16: Vec<u8> = "/Users/\u{e9}/.local/bin/river-pilot-installer"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        assert!(mentions(&write("binary.plist", &utf16), &ours));
        assert!(!mentions(
            &write("other.plist", b"<string>/usr/local/bin/sync</string>"),
            &ours
        ));
        assert!(mentions(&root.path().join("missing.plist"), &ours));
    }

    #[test]
    fn a_file_a_link_in_the_directory_leads_to_stays() {
        let daemon = agent(
            "org.example.river-pilot.daemon",
            &[RIVER_PILOT, "daemon", "run"],
        );
        let target = file("org.example.river-pilot.daemon.plist", Some(daemon));
        let link = File {
            link: true,
            path: target.path.clone(),
            ..file("org.example.alias.plist", None)
        };
        assert!(labels(&[target.clone(), link]).is_empty());
        let elsewhere = File {
            link: true,
            path: "/agents/org.example.sync.plist".into(),
            ..file("org.example.other.plist", None)
        };
        assert_eq!(
            labels(&[target, elsewhere]),
            ["org.example.river-pilot.daemon"]
        );
    }

    /// launchd, recorded: the property lists it reads are `plists`, by
    /// file name.
    #[derive(Default)]
    struct Launchd {
        plists: BTreeMap<String, Value>,
        failing: Vec<&'static str>,
        read: RefCell<Vec<String>>,
        unloaded: RefCell<Vec<(String, PathBuf, Command)>>,
    }

    impl Manager for Launchd {
        fn plist(&self, file: &Path) -> Result<Value> {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            self.read.borrow_mut().push(name.clone());
            self.plists
                .get(&name)
                .cloned()
                .with_context(|| format!("{name}: Property List error"))
        }

        fn unload(&self, label: &str, file: &Path, command: &Command) -> Result<()> {
            self.unloaded
                .borrow_mut()
                .push((label.to_owned(), file.to_owned(), command.clone()));
            if self.failing.contains(&label) {
                bail!("launchctl bootout failed: 5: Input/output error");
            }
            Ok(())
        }
    }

    #[cfg(unix)]
    fn listing(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs_err::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn a_sweep_boots_out_and_deletes_only_the_stale_agents() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let paths = Paths::new(home.clone());
        let app = root.path().join("Applications/River Pilot.app");
        let ours = ours(vec![replaced_heal(&home), daemon(&app)]);
        let agents = home.join("Library/LaunchAgents");
        fs_err::create_dir_all(&agents).unwrap();
        let river_pilot = app.join("Contents/MacOS/river-pilot");
        let river_pilot = river_pilot.to_str().unwrap();
        let installer = paths.installer();
        let installer = installer.to_str().unwrap();
        let mut launchd = Launchd {
            failing: vec!["org.example.river-pilot.installer"],
            ..Launchd::default()
        };
        let mut plant = |name: &str, plist: Option<Value>| {
            // The file holds its property list's text, which is all the
            // look before `plutil` reads.
            let text = plist.as_ref().map(Value::to_string).unwrap_or_default();
            fs_err::write(agents.join(name), text).unwrap();
            if let Some(plist) = plist {
                launchd.plists.insert(name.to_owned(), plist);
            }
        };
        plant(
            &own(daemon_agent::LABEL),
            Some(agent(daemon_agent::LABEL, &[river_pilot, "daemon", "run"])),
        );
        plant(
            &own(agent::LABEL),
            Some(agent(agent::LABEL, &[installer, "heal"])),
        );
        plant(
            "org.example.river-pilot.daemon.plist",
            Some(agent(
                "org.example.river-pilot.daemon",
                &[river_pilot, "daemon", "run"],
            )),
        );
        plant(
            "org.example.river-pilot.installer.plist",
            Some(agent(
                "org.example.river-pilot.installer",
                &[installer, "heal"],
            )),
        );
        plant(
            "org.example.sync.plist",
            Some(agent("org.example.sync", &["/usr/local/bin/sync"])),
        );
        plant("org.example.broken.plist", None);
        plant(
            "org.example.linked.plist",
            Some(agent("org.example.linked", &[river_pilot, "daemon", "run"])),
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "org.example.linked.plist",
            agents.join("org.example.link.plist"),
        )
        .unwrap();
        fs_err::create_dir_all(agents.join("org.example.directory.plist")).unwrap();

        let removed = sweep(&agents, &ours, &launchd);
        assert_eq!(removed, ["org.example.river-pilot.daemon"]);
        assert_eq!(
            *launchd.unloaded.borrow(),
            [
                (
                    "org.example.river-pilot.installer".to_owned(),
                    agents.join("org.example.river-pilot.installer.plist"),
                    Command::new(installer, &["heal"]),
                ),
                (
                    "org.example.river-pilot.daemon".to_owned(),
                    agents.join("org.example.river-pilot.daemon.plist"),
                    Command::new(river_pilot, &["daemon", "run"]),
                ),
            ],
            "each from its own file, with the command it runs"
        );
        let mut read = launchd.read.borrow().clone();
        read.sort();
        assert_eq!(
            read,
            [
                "org.example.linked.plist",
                "org.example.river-pilot.daemon.plist",
                "org.example.river-pilot.installer.plist",
            ],
            "neither this build's own files, nor links, nor directories, nor files that never name this app's programs are read"
        );
        let mut kept = vec![
            own(agent::LABEL),
            own(daemon_agent::LABEL),
            "org.example.river-pilot.installer.plist".to_owned(),
            "org.example.broken.plist".to_owned(),
            "org.example.directory.plist".to_owned(),
            "org.example.link.plist".to_owned(),
            "org.example.linked.plist".to_owned(),
            "org.example.sync.plist".to_owned(),
        ];
        kept.sort();
        assert_eq!(
            listing(&agents),
            kept,
            "an agent that would not boot out keeps its file for the next sweep"
        );

        launchd.failing.clear();
        assert_eq!(
            sweep(&agents, &ours, &launchd),
            ["org.example.river-pilot.installer"],
            "retried"
        );
        launchd.unloaded.borrow_mut().clear();
        assert!(sweep(&agents, &ours, &launchd).is_empty());
        assert!(
            launchd.unloaded.borrow().is_empty(),
            "nothing left to boot out"
        );
    }

    #[test]
    fn a_sweep_of_a_missing_directory_does_nothing() {
        let root = tempfile::tempdir().unwrap();
        let launchd = Launchd::default();
        assert!(sweep(&root.path().join("missing"), &mac(), &launchd).is_empty());
        assert!(launchd.read.borrow().is_empty());
        assert!(launchd.unloaded.borrow().is_empty());
    }
}
