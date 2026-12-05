//! The user's own short lines for `river-pilot chat`: `/c` for a message typed
//! often. They are kept in `chat-aliases.toml` beside `cli.toml`, a file of
//! their own: `chat.toml` is the window's, and takes no other key. They are
//! made in the chat with `/alias`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The chat's own lines, which no short line may take the name of.
const OWN: [&str; 9] = [
    "stop", "threads", "thread", "watch", "unwatch", "help", "exit", "alias", "unalias",
];

/// The short lines every chat has, each with its message. The user's own
/// of the same name takes its place.
const BUILT_IN: [(&str, &str); 1] = [("c", "check")];

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    aliases: BTreeMap<String, String>,
}

/// The short lines, each with the message it stands for.
#[derive(Debug, Default)]
pub struct Aliases {
    /// Where they are kept; nowhere for a chat that keeps none.
    path: Option<PathBuf>,
    named: BTreeMap<String, String>,
    /// Why the kept ones could not be read, for the chat to say once.
    trouble: Option<String>,
}

impl Aliases {
    /// The user's, from `chat-aliases.toml`. A file that cannot be read
    /// does not stop the chat: it starts with the built-in short lines
    /// only, and says why (`trouble`). The file is left as it is: a change
    /// reads it again first, so one is refused, with the reason, until it
    /// reads.
    pub fn load() -> Self {
        Self::read_or_say(river_pilot_core::config::directory().join("chat-aliases.toml"))
    }

    /// Those kept in `path`, or, where they cannot be read, none of the
    /// user's, with why.
    pub fn read_or_say(path: PathBuf) -> Self {
        Self::at(path.clone()).unwrap_or_else(|error| Self {
            path: Some(path),
            named: BTreeMap::new(),
            trouble: Some(format!("{error:#}. Only the built-in short lines work.")),
        })
    }

    /// Why the kept short lines could not be read, once.
    pub fn trouble(&mut self) -> Option<String> {
        self.trouble.take()
    }

    /// Those kept in `path`; none when it does not exist yet.
    pub fn at(path: PathBuf) -> Result<Self> {
        Ok(Self {
            named: kept(&path)?,
            path: Some(path),
            trouble: None,
        })
    }

    /// Changes the short lines with `edit` and keeps them. Several chats
    /// may be open: the change is made to the short lines as they are kept
    /// now, not as this chat read them, while no other chat changes them,
    /// and the file takes their place whole, so none reads half of it.
    fn change<T>(&mut self, edit: impl FnOnce(&mut BTreeMap<String, String>) -> T) -> Result<T> {
        let Some(path) = self.path.clone() else {
            return Ok(edit(&mut self.named));
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lock = std::fs::File::options()
            .create(true)
            .append(true)
            .open(path.with_extension("toml.lock"))
            .with_context(|| format!("locking {}", path.display()))?;
        lock.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        let mut named = kept(&path)?;
        let done = edit(&mut named);
        // Named as River Pilot's other settings' temporaries are, so a full reset
        // that finds one a write left part way removes it with the file.
        let whole = path.with_extension(format!("toml.{}.tmp", uuid::Uuid::new_v4()));
        let file = File {
            aliases: named.clone(),
        };
        let written = std::fs::write(&whole, toml::to_string(&file)?)
            .and_then(|()| std::fs::rename(&whole, &path));
        if written.is_err() {
            std::fs::remove_file(&whole).ok();
        }
        written.with_context(|| format!("writing {}", path.display()))?;
        self.named = named;
        Ok(done)
    }

    /// The message `line` stands for, when it is a short line: `/c`, or
    /// `/c more`, which adds `more` to the message.
    pub fn expand(&self, line: &str) -> Option<String> {
        let typed = line.trim().strip_prefix('/')?;
        let (name, more) = match typed.split_once(char::is_whitespace) {
            Some((name, more)) => (name, more.trim()),
            None => (typed, ""),
        };
        let built_in = BUILT_IN
            .iter()
            .find(|(short, _)| *short == name)
            .map(|(_, message)| *message);
        let message = self.named.get(name).map(String::as_str).or(built_in)?;
        Some(match more {
            "" => message.to_owned(),
            more => format!("{message} {more}"),
        })
    }

    /// Does what `line` asks when it is `/alias` or `/unalias`, and
    /// returns what to say of it; `None` for any other line.
    pub fn command(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        let (command, rest) = match line.split_once(char::is_whitespace) {
            Some((command, rest)) => (command, rest.trim()),
            None => (line, ""),
        };
        match (command, rest) {
            ("/alias", "") => {
                let built_in = BUILT_IN
                    .iter()
                    .filter(|(name, _)| !self.named.contains_key(*name))
                    .map(|(name, message)| format!("/{name}  {message}  (built in)"));
                let own = self
                    .named
                    .iter()
                    .map(|(name, message)| format!("/{name}  {message}"));
                let mut listed: Vec<String> = built_in.chain(own).collect();
                listed.push("/alias <name> <message> makes one, or changes it.".to_owned());
                Some(listed.join("\n"))
            }
            ("/alias", rest) => {
                let (name, message) = match rest.split_once(char::is_whitespace) {
                    Some((name, message)) => (name.trim_start_matches('/'), message.trim()),
                    None => (rest.trim_start_matches('/'), ""),
                };
                Some(
                    self.set(name, message)
                        .unwrap_or_else(|error| format!("{error:#}")),
                )
            }
            ("/unalias", name) => {
                let name = name.trim_start_matches('/');
                let built_in = BUILT_IN.iter().find(|(short, _)| *short == name);
                // Nothing to remove writes nothing, the lock included: the
                // file is read as it is now, as another chat may have made
                // the short line since this one read it.
                let there = match &self.path {
                    Some(path) => kept(path).map(|named| {
                        let there = named.contains_key(name);
                        // This chat's short lines are the file's as it is now.
                        self.named = named;
                        there
                    }),
                    None => Ok(self.named.contains_key(name)),
                };
                let removed = match there {
                    Ok(true) => self.change(|named| named.remove(name).is_some()),
                    Ok(false) => Ok(false),
                    Err(error) => Err(error),
                };
                Some(match (removed, built_in) {
                    (Err(error), _) => format!("{error:#}"),
                    (Ok(true), Some((_, message))) => {
                        format!("/{name} sends its built-in message again: {message}")
                    }
                    (Ok(true), None) => format!("/{name} is a message of its own again."),
                    (Ok(false), Some(_)) => {
                        format!(
                            "/{name} is built in. /alias {name} <message> changes what it sends."
                        )
                    }
                    (Ok(false), None) => format!("No short line /{name}."),
                })
            }
            _ => None,
        }
    }

    fn set(&mut self, name: &str, message: &str) -> Result<String> {
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|typed| typed.is_alphanumeric() || typed == '-' || typed == '_');
        anyhow::ensure!(
            plain,
            "A short line's name is letters, digits, - and _: /alias c check"
        );
        anyhow::ensure!(
            !OWN.contains(&name),
            "/{name} is the chat's own line and stays as it is"
        );
        anyhow::ensure!(
            !message.is_empty(),
            "Give the message /{name} stands for: /alias {name} check"
        );
        self.change(|named| named.insert(name.to_owned(), message.to_owned()))?;
        Ok(format!("/{name} now sends: {message}"))
    }
}

/// The short lines kept in `path`; none when it does not exist yet.
fn kept(path: &Path) -> Result<BTreeMap<String, String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(toml::from_str::<File>(&text)
            .with_context(|| format!("reading {}", path.display()))?
            .aliases),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}
