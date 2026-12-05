//! `river-pilot chat` on a terminal: the whole screen, with the threads in a
//! sidebar, each under the thread it works for, and the conversation with
//! the chosen one beside it. A worker thread makes every call to the
//! daemon, so a key is answered on the next frame however slow a call is;
//! the screen sends it `Command`s and draws the `Update`s it sends back.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use parking_lot::Mutex;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use serde_json::{Map, Value, json};
use unicode_width::UnicodeWidthChar;

use super::{
    Conn, Place, RiverPilot,
    alias::Aliases,
    chat::{
        ADOPT, LOOK, Origins, adopt, alive, approval_of, choices, finished, first_line,
        items_after, seq, short, state_of, stuck, tree, works_for,
    },
    item_text, questions_of, text,
};

/// How long the worker waits for a command before it looks at the daemon
/// again, and the screen for a key before it draws again.
const TICK: Duration = Duration::from_millis(100);
const FRAME: Duration = Duration::from_millis(50);

/// How often a working thread is asked how many tokens it holds.
const MEASURE: Duration = Duration::from_secs(5);

/// How many of a thread's items the screen keeps: the page it opens with.
/// Older ones leave the screen; they stay in the thread.
const KEPT: usize = 100;

/// How many items after a question that still waits are read again at
/// each look, to see the question answered, before the worker moves on.
/// Past it the question shows as it was until the thread is opened again.
const HELD_BACK: usize = 50;

/// The frames of the mark of a thread that works, one a `TICK`.
const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// What the screen asks of the worker.
#[derive(Debug, PartialEq)]
pub(super) enum Command {
    /// Talk with this thread; empty for one the next message starts.
    Select(String),
    /// A message for `thread`, the one the screen showed when it was
    /// entered. With `starts`, the message starts that thread, under the
    /// id the screen gave it: what is entered next is for the same thread,
    /// whether or not it is made yet. The files go with it.
    Send {
        thread: String,
        message: String,
        starts: bool,
        attachments: Vec<Value>,
    },
    /// Keep the picture on the clipboard, or this file, for the message
    /// being written to `thread`, the `draft`th this chat wrote. `starts`
    /// says that the thread is not known to be made yet.
    Attach {
        thread: String,
        starts: bool,
        draft: u64,
        file: Option<PathBuf>,
    },
    /// Keep these bytes, under this name, for that message: what `Attach`
    /// asks for once the picture or the file is read. The screen reads it
    /// when the key is pressed, so what is kept is what was there then,
    /// whatever the clipboard holds by the time the worker is free.
    Keep {
        thread: String,
        starts: bool,
        draft: u64,
        name: String,
        bytes: Vec<u8>,
    },
    /// Keep these files for that message, each a mark, a name, and the
    /// bytes read as the message was sent: files typed as paths, which
    /// nothing reads or keeps before. The message goes once each is kept,
    /// and stays in the box if one is not.
    KeepLater {
        thread: String,
        starts: bool,
        draft: u64,
        files: Vec<(String, String, Vec<u8>)>,
    },
    /// Stop the running turn of this thread.
    /// The threads to stop, in that order.
    Stop(Vec<String>),
    /// List the machines a thread can start on.
    Hosts,
    /// Open a thread the next message starts, on this machine by id or
    /// name; `None` for where the command was started for.
    New(Option<String>),
    Answer {
        thread: String,
        id: String,
        answers: Value,
    },
    Approve {
        thread: String,
        id: String,
        allow: bool,
    },
    /// The model and effort of the thread the next message starts; `None`
    /// for what the command was started with, or else River Pilot's default.
    Model(Option<(String, String)>),
    /// Read the models offered where `thread` runs; empty for where a new
    /// thread would start.
    Models(String),
    /// Give `thread` this model and effort.
    SetModel {
        thread: String,
        model: String,
        effort: String,
    },
}

/// What the worker tells the screen.
#[derive(Debug, PartialEq)]
pub(super) enum Update {
    /// The sidebar's threads, each with the thread that started it or
    /// that it works for as its parent.
    Threads(Vec<Value>),
    /// The thread talked with from here on, and its latest items.
    Opened { thread: String, items: Vec<Value> },
    /// Items of `thread` that are new or changed.
    Items { thread: String, items: Vec<Value> },
    /// What holds `thread`, the thread talked with, for the user, if
    /// anything.
    Hold { thread: String, hold: Option<Hold> },
    /// The questions `thread` put on Needs you without waiting for them.
    Needs { thread: String, needs: Vec<Hold> },
    /// Whether a message sent to `thread` from here is still being
    /// answered.
    Working { thread: String, working: bool },
    /// The models offered where `thread` runs, or would start when it is
    /// empty, as far as they are read. For a thread not started yet,
    /// `host` is the machine that was chosen for it when they were asked
    /// for, as `Command::New` named it.
    Models {
        thread: String,
        host: Option<String>,
        catalog: Catalog,
    },
    /// The machines a thread can start on, each target's own first: of
    /// each what the choice shows (`shown`), what names it to River Pilot
    /// (`host`, its id where it has one), its `name`, and whether it is a
    /// target's own (`here`). And the targets that could not be asked,
    /// each with why.
    Hosts {
        rows: Vec<Value>,
        failed: Vec<String>,
    },
    /// A file River Pilot keeps for the next message to `thread`: its path
    /// there, name, and media type. `None` for one it could not keep.
    /// `mark` is that of a file typed as a path (`KeepLater`), whose mark
    /// is in the message already.
    Attached {
        thread: String,
        draft: u64,
        file: Option<Value>,
        mark: Option<String>,
    },
    /// A call failed.
    Error(String),
}

/// The models a daemon offers, as far as they are read.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Catalog {
    #[default]
    Reading,
    /// As the daemon's listing has them; none when it offers none.
    Listed(Vec<Value>),
    /// Why the listing could not be read, or no provider answered.
    Failed(String),
}

impl Catalog {
    /// From a daemon's answer to `models`, which carries the providers
    /// that did not answer beside the models of those that did.
    fn of(listed: Result<Value>) -> Self {
        let mut listed = match listed {
            Ok(listed) => listed,
            Err(error) => return Self::Failed(format!("{error:#}")),
        };
        let errors: Vec<String> = listed["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        match listed["models"].take() {
            Value::Array(models) if !models.is_empty() || errors.is_empty() => Self::Listed(models),
            _ if errors.is_empty() => Self::Listed(Vec::new()),
            _ => Self::Failed(errors.join("; ")),
        }
    }
}

/// The host `params` names, if `conn`'s daemon is linked to it over ssh:
/// its name, which is its ssh destination, and its id. `None` for the
/// daemon's own host, for one linked by a command of its own, and for one
/// the daemon has no id of yet.
fn linked_by_ssh(conn: &mut Conn, params: &Value) -> Result<Option<(String, String)>> {
    let wanted = match (params["host"].as_str(), params["threadId"].as_str()) {
        (Some(host), _) => host.to_owned(),
        (None, Some(thread)) => text(&conn.backend("thread_host", json!({"threadId": thread}))?),
        (None, None) => return Ok(None),
    };
    let hosts = conn.hosts()?;
    let listed = |under: &Value| under.as_array().cloned().unwrap_or_default();
    let linked = listed(&hosts["hosts"])
        .iter()
        .find(|host| host["id"] == wanted.as_str() || host["name"] == wanted.as_str())
        .and_then(|host| {
            Some((
                host["name"].as_str()?.to_owned(),
                host["id"].as_str()?.to_owned(),
            ))
        });
    Ok(linked.filter(|(name, _)| {
        listed(&hosts["config"]["hosts"]).iter().any(|host| {
            host["name"] == name.as_str() && host["command"].as_array().is_none_or(Vec::is_empty)
        })
    }))
}

/// The models `conn`'s daemon offers for what `params` names: the thread
/// in `threadId`, or the host in `host` a new thread would start on. When
/// that is another host than the daemon's own, the daemon must be one
/// that answers `models` for it: an older one would answer with its own
/// models, which that host may not offer, so its answer is not shown.
/// That host is then asked itself, over ssh as the daemon's link to it
/// is, where `reach` has a way to it: a daemon answers for its own models
/// whatever its age. What answers there must be that host, by its id.
pub(super) fn offered(
    mut conn: Conn,
    mut params: Value,
    reach: impl FnOnce(&str) -> Option<Conn>,
) -> Catalog {
    let elsewhere = (|| -> Result<bool> {
        if !params["host"].is_null() {
            return Ok(true);
        }
        let Some(thread) = params["threadId"].as_str() else {
            return Ok(false);
        };
        let own = conn.hosts()?["self"]["id"].clone();
        Ok(conn.backend("thread_host", json!({"threadId": thread}))? != own)
    })();
    let name = conn.target.name.clone();
    let older = || {
        Catalog::Failed(format!(
            "{name} runs a River Pilot that cannot list the models of another host; update it, or give the model with --model"
        ))
    };
    let unrouted = elsewhere.and_then(|elsewhere| {
        Ok((
            elsewhere,
            elsewhere && !conn.can(river_pilot_core::session::MODELS_ROUTED)?,
        ))
    });
    match unrouted {
        Ok((elsewhere, false)) => {
            // A thread the daemon asked runs itself has that daemon's
            // models, so the call does not name it: a daemon from before
            // `models` took a thread refuses one it is given.
            if !elsewhere && let Some(params) = params.as_object_mut() {
                params.remove("threadId");
            }
            Catalog::of(conn.backend("models", params))
        }
        Ok((_, true)) => match linked_by_ssh(&mut conn, &params) {
            Ok(Some((host, id))) => match reach(&host) {
                // A host that does not answer in time (`REACH`), or not at
                // all, leaves the model to be given.
                Some(mut direct) => match direct.hosts() {
                    Ok(hosts) if hosts["self"]["id"] == id.as_str() => {
                        Catalog::of(direct.backend("models", json!({})).map_err(|error| {
                            anyhow::anyhow!("{error:#}; give the model with --model")
                        }))
                    }
                    Ok(_) => Catalog::Failed(format!(
                        "ssh reaches another machine as {host} than the host River Pilot links by that name; give the model with --model"
                    )),
                    Err(error) => {
                        Catalog::Failed(format!("{error:#}; give the model with --model"))
                    }
                },
                None => older(),
            },
            Ok(None) => older(),
            Err(error) => Catalog::Failed(format!("{error:#}")),
        },
        Err(error) => Catalog::Failed(format!("{error:#}")),
    }
}

/// The models Ctrl-O offers for `thread`, asked of the daemon at `socket`
/// through the screen's own calls (`Worker::catalog`): the end-to-end test
/// of `river-pilot chat` reads them from a running daemon with it.
pub(super) fn models_for(socket: &std::path::Path, thread: &str) -> Result<Vec<Value>> {
    let target = super::Target {
        name: "local".into(),
        ssh: None,
        socket: Some(socket.to_owned()),
    };
    let place = Place {
        host: None,
        cwd: None,
        title: None,
        model: None,
        effort: None,
        worktree: false,
        branch: None,
        flags: Vec::new(),
    };
    let (updates, news) = mpsc::channel();
    let mut worker = Worker::new(
        RiverPilot {
            conns: vec![Conn::new(target)],
        },
        place,
        updates,
    );
    worker.obey(Command::Models(thread.to_owned()))?;
    loop {
        match news.recv_timeout(Duration::from_secs(60)) {
            Ok(Update::Models { catalog, .. }) => {
                return match catalog {
                    Catalog::Listed(models) => Ok(models),
                    Catalog::Failed(why) => Err(anyhow::anyhow!(why)),
                    Catalog::Reading => Err(anyhow::anyhow!("the models were not read")),
                };
            }
            Ok(_) => continue,
            Err(error) => return Err(error).context("waiting for the models"),
        }
    }
}

/// How long a host asked over ssh for its models is waited for. Past it,
/// the call ends, its ssh is asked to stop, and the choice says why, with
/// `--model` to give the model; the chat goes on.
const REACH: Duration = Duration::from_secs(60);

/// A connection to the daemon of `host` over ssh, as a link is.
fn over_ssh(host: &str) -> Conn {
    let mut conn = Conn::new(super::Target {
        name: host.to_owned(),
        ssh: Some(host.to_owned()),
        socket: None,
    });
    conn.deadline = Some(Instant::now() + REACH);
    conn.quiet = true;
    conn
}

/// A question batch or an approval that waits for the user, in the thread
/// talked with or in one doing work it handed out.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hold {
    thread: String,
    id: String,
    /// The batch's questions; none for an approval.
    questions: Vec<Value>,
    /// The approval's text.
    text: String,
    /// Whether that is the whole of it. The sidebar has only the start of
    /// an approval's text, which may leave out what a command would do, so
    /// one that is not whole can only be denied here.
    whole: bool,
}

impl Hold {
    /// From a question item or a sidebar entry's pending question, asked
    /// in `thread` unless the item names another.
    fn question(question: &Value, thread: &str) -> Option<Self> {
        (!question.is_null()).then(|| Self {
            thread: question["threadId"].as_str().unwrap_or(thread).to_owned(),
            id: text(&question["id"]),
            questions: questions_of(question),
            text: String::new(),
            whole: true,
        })
    }

    /// From an approval item, whose text is `whole`, or else from a
    /// sidebar entry's pending approval.
    fn approval(approval: &Value, thread: &str, whole: bool) -> Option<Self> {
        (!approval.is_null()).then(|| Self {
            thread: approval["threadId"].as_str().unwrap_or(thread).to_owned(),
            id: text(&approval["id"]),
            questions: Vec::new(),
            text: text(&approval["text"]),
            whole,
        })
    }
}

/// The side that talks to the daemon.
pub(super) struct Worker {
    river_pilot: RiverPilot,
    place: Place,
    updates: mpsc::Sender<Update>,
    thread: String,
    /// The last item of the run of finished items sent.
    seen: i64,
    /// The unfinished items last sent, so they go again only when changed.
    sent: Vec<Value>,
    /// The request of the last message sent from here, until it settles.
    request: Option<String>,
    /// The thread's sidebar entry, as of the last look.
    entry: Value,
    hold: Option<Hold>,
    /// What waits in the thread talked with, or in work it handed out, as
    /// of the last look at the sidebar: what holds it, and the questions on
    /// Needs you that do not.
    waiting: (Option<Hold>, Vec<Hold>),
    needs: Vec<Hold>,
    looked: Option<Instant>,
    /// Whether the daemon is from before the `waiting` call.
    listed_only: bool,
    origins: Origins,
    /// The model and effort the command was started with.
    flags: (Option<String>, Option<String>),
    /// The host the command was started for, if any.
    flagged: Option<String>,
    /// The machine the screen chose for the thread the next message
    /// starts, as it named it; `None` for where the command was started
    /// for.
    chosen: Option<String>,
    /// How many times the models were asked for. A listing runs aside,
    /// and one that ends after a later one was asked for is not told: it
    /// may be of another machine than the one chosen since.
    listings: Arc<Mutex<u64>>,
    /// Reads the picture on the clipboard, as PNG.
    pub(super) clipboard: fn() -> Result<Vec<u8>>,
    /// Each thread's usage as last asked: when the thread was last used
    /// then, when it was asked, and the answer.
    measured: HashMap<String, (String, Instant, Value)>,
}

impl Worker {
    pub(super) fn new(
        river_pilot: RiverPilot,
        place: Place,
        updates: mpsc::Sender<Update>,
    ) -> Self {
        Self {
            flags: (place.model.clone(), place.effort.clone()),
            flagged: place.host.clone(),
            chosen: None,
            listings: Arc::default(),
            clipboard: clipboard_image,
            river_pilot,
            place,
            updates,
            thread: String::new(),
            seen: 0,
            sent: Vec::new(),
            request: None,
            entry: Value::Null,
            hold: None,
            waiting: (None, Vec::new()),
            needs: Vec::new(),
            looked: None,
            listed_only: false,
            origins: Origins::new(),
            measured: HashMap::new(),
        }
    }

    /// Serves commands and looks at the daemon between them, until the
    /// screen is gone.
    fn run(mut self, commands: mpsc::Receiver<Command>) {
        loop {
            let done = match commands.recv_timeout(TICK) {
                Ok(command) => self.obey(command),
                Err(mpsc::RecvTimeoutError::Timeout) => self.look(),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            if let Err(error) = done
                && self.tell(Update::Error(format!("{error:#}"))).is_err()
            {
                return;
            }
        }
    }

    fn tell(&self, update: Update) -> Result<()> {
        self.updates.send(update).ok().context("the screen is gone")
    }

    pub(super) fn obey(&mut self, command: Command) -> Result<()> {
        // An answer that fails leaves its question waiting: the next look
        // shows it again.
        if matches!(command, Command::Answer { .. } | Command::Approve { .. }) {
            let answered = self.answer(command);
            if answered.is_err() {
                self.hold = None;
            }
            return answered;
        }
        self.answer(command)
    }

    /// Keeps a file for a message to `thread` on the host of that thread,
    /// and returns what the daemon says of it.
    fn keep(&mut self, thread: &str, starts: bool, name: &str, bytes: &[u8]) -> Result<Value> {
        let mut call = json!({
            "request": "save_attachment",
            "name": name,
            "mediaType": media_type(name),
            "bytesBase64": river_pilot_core::host_exec::encode(bytes),
        });
        // Saved on the host of the thread it is for: where that
        // thread runs, or where a thread not made yet will start,
        // as creating it picks its host. A thread whose start
        // failed is not made yet: its file goes where the next
        // try makes it.
        let conn = match (starts, self.place.host.clone()) {
            (false, _) => {
                // Asked of the daemon, not read from the sidebar,
                // which may not have been read since the thread
                // was chosen. Only a daemon from before the call,
                // which has no thread of another host, leaves the
                // host out: a host not found is an error, not a
                // file kept here that the thread cannot read.
                let conn = self.river_pilot.thread(thread)?;
                let host = conn.backend_if_known("thread_host", json!({"threadId": thread}))?;
                if let Some(host) = host {
                    call["host"] = host;
                }
                conn
            }
            (true, Some(host)) => self.river_pilot.host(&host, &mut call),
            (true, None) => self.river_pilot.first(),
        };
        conn.call(call)
    }

    fn answer(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Select(thread) => self.open(thread),
            // Read here only when the screen did not: it reads at the
            // key, and sends `Keep`.
            Command::Attach {
                thread,
                starts,
                draft,
                file,
            } => match taken(file.as_deref(), self.clipboard) {
                Ok((name, bytes)) => self.answer(Command::Keep {
                    thread,
                    starts,
                    draft,
                    name,
                    bytes,
                }),
                Err(error) => {
                    self.tell(Update::Attached {
                        thread,
                        draft,
                        file: None,
                        mark: None,
                    })?;
                    Err(error)
                }
            },
            Command::Keep {
                thread,
                starts,
                draft,
                name,
                bytes,
            } => {
                let kept = self.keep(&thread, starts, &name, &bytes);
                // Told when it failed too: the screen holds the message
                // back until its file is kept or is known not to be.
                self.tell(Update::Attached {
                    thread,
                    draft,
                    file: kept.as_ref().ok().cloned(),
                    mark: None,
                })?;
                kept.map(|_| ())
            }
            Command::KeepLater {
                thread,
                starts,
                draft,
                files,
            } => {
                // Each is told, kept or not, so the screen waits for none
                // of them longer. After the first one not kept, the rest
                // are not sent at all: the message will not go now, and
                // they stay on this machine until it is sent again.
                let mut failed = None;
                for (mark, name, bytes) in files {
                    let kept = match failed {
                        Some(_) => None,
                        None => match self.keep(&thread, starts, &name, &bytes) {
                            Ok(kept) => Some(kept),
                            Err(error) => {
                                failed =
                                    Some(error.context(format!(
                                        "keeping {name}; the message was not sent"
                                    )));
                                None
                            }
                        },
                    };
                    self.tell(Update::Attached {
                        thread: thread.clone(),
                        draft,
                        file: kept,
                        mark: Some(mark),
                    })?;
                }
                failed.map_or(Ok(()), Err)
            }
            Command::Send {
                thread,
                message,
                starts,
                attachments,
            } => {
                // The daemon makes a thread once for an id, so a message
                // entered again for a thread that failed to start does
                // not start a second one.
                if starts {
                    self.place
                        .create(&mut self.river_pilot, &thread, &message)?;
                    self.looked = None;
                }
                // The message goes to the thread it was typed to, whatever
                // the worker has opened since.
                if thread != self.thread {
                    self.open(thread.clone())?;
                }
                let request = uuid::Uuid::new_v4().to_string();
                self.river_pilot.thread(&thread)?.act(json!({"action": "send", "id": thread, "request": request, "prompt": message, "attachments": attachments, "delivery": "steer"}))?;
                self.request = Some(request);
                // The work goes on: what still holds it is told again,
                // for a screen that had set it aside at a stop.
                self.hold = None;
                self.tell(Update::Working {
                    thread,
                    working: true,
                })
            }
            Command::Stop(threads) => {
                for thread in threads {
                    self.river_pilot
                        .thread(&thread)?
                        .act(json!({"action": "stop", "id": thread}))?;
                }
                Ok(())
            }
            Command::Answer {
                thread,
                id,
                answers,
            } => {
                self.river_pilot.thread(&thread)?.workflow(
                    &thread,
                    "answer_question",
                    json!({"id": id, "answers": answers}),
                )?;
                Ok(())
            }
            Command::Approve { thread, id, allow } => {
                self.river_pilot.thread(&thread)?.act(
                    json!({"action": "approve", "id": thread, "request": id, "allow": allow}),
                )?;
                Ok(())
            }
            Command::Hosts => {
                // Read now, not as they were when the chat started: a
                // host linked or lost since shows as it is. A target that
                // cannot be asked is said, and the others still show.
                let (mut own, mut linked, mut failed) = (Vec::new(), Vec::new(), Vec::new());
                for conn in &mut self.river_pilot.conns {
                    let hosts = match conn.hosts_now() {
                        Ok(hosts) => hosts,
                        Err(error) => {
                            failed.push(format!("{}: {error:#}", conn.target.name));
                            continue;
                        }
                    };
                    let place = match &conn.target.ssh {
                        None => "this machine".to_owned(),
                        Some(_) => format!("target {}", conn.target.name),
                    };
                    own.push(json!({"name": hosts["self"]["name"], "host": hosts["self"]["id"], "here": true, "state": place}));
                    for host in hosts["hosts"].as_array().into_iter().flatten() {
                        // By its id: two machines may have one name. One
                        // still being reached has a name only.
                        let named = if host["id"].is_null() {
                            &host["name"]
                        } else {
                            &host["id"]
                        };
                        let state = host["state"].as_str().unwrap_or("linked");
                        linked.push(json!({"name": host["name"], "host": named, "here": false, "state": state}));
                    }
                }
                // A machine shows once: as a target's own, which reaches
                // it without a link, before as one linked.
                let mut rows: Vec<Value> = Vec::new();
                for row in own.into_iter().chain(linked) {
                    if !rows.iter().any(|listed| listed["host"] == row["host"]) {
                        rows.push(row);
                    }
                }
                // Machines of one name are told apart by their ids.
                let names: Vec<Value> = rows.iter().map(|row| row["name"].clone()).collect();
                for row in &mut rows {
                    let twice = names.iter().filter(|name| **name == row["name"]).count() > 1;
                    let id = match twice {
                        true => format!(" {}", short(&text(&row["host"]))),
                        false => String::new(),
                    };
                    row["shown"] = json!(format!(
                        "{}{id} ({})",
                        text(&row["name"]),
                        text(&row["state"])
                    ));
                }
                self.tell(Update::Hosts { rows, failed })
            }
            // The models offered are those of the host the thread starts
            // on, so it is set before the thread is opened.
            Command::New(host) => {
                self.chosen = host.clone();
                self.place.host = host.or_else(|| self.flagged.clone());
                self.open(String::new())
            }
            Command::Models(thread) => self.catalog(thread),
            Command::Model(chosen) => {
                (self.place.model, self.place.effort) = match chosen {
                    // A model that takes no effort keeps the command's.
                    Some((model, effort)) if effort.is_empty() => {
                        (Some(model), self.flags.1.clone())
                    }
                    Some((model, effort)) => (Some(model), Some(effort)),
                    None => self.flags.clone(),
                };
                Ok(())
            }
            Command::SetModel {
                thread,
                model,
                effort,
            } => {
                self.river_pilot.thread(&thread)?.act(
                    json!({"action": "set_model", "id": thread, "model": model, "effort": effort}),
                )?;
                // The sidebar shows it at the next look.
                self.looked = None;
                self.measured.remove(&thread);
                Ok(())
            }
        }
    }

    /// Reads the models offered where `thread` runs, or where a new thread
    /// would start when it is empty, and tells the screen. Listing asks
    /// every provider, which can take as long as the slowest lets it, so
    /// it runs on a thread and a connection of its own: the worker goes on
    /// opening, sending, and stopping meanwhile.
    fn catalog(&mut self, thread: String) -> Result<()> {
        // The daemon asked may only forward to the host the thread runs
        // on, or would start on: it is told which, and answers with that
        // host's models. `RiverPilot::host` names the host for a new thread
        // when the target it picks is linked to it.
        let asked = {
            let mut listings = self.listings.lock();
            *listings += 1;
            *listings
        };
        // Told with the models, so the screen takes them only for the
        // machine it has chosen by then.
        let host = match thread.is_empty() {
            true => self.chosen.clone(),
            false => None,
        };
        let mut params = json!({});
        let conn = match (thread.is_empty(), self.place.host.clone()) {
            (false, _) => {
                params["threadId"] = json!(thread);
                self.river_pilot.thread(&thread)
            }
            (true, Some(host)) => {
                let conn = self.river_pilot.host(&host, &mut params);
                // The daemon finds the host of a `models` call by its id
                // alone, where it finds the host of a new thread by its
                // name too: a host the command named is asked for by the
                // id its link has.
                if let (Some(named), Ok(hosts)) = (params["host"].as_str(), conn.hosts()) {
                    let id = hosts["hosts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|linked| linked["id"] == named || linked["name"] == named)
                        .and_then(|linked| linked["id"].as_str().map(str::to_owned));
                    if let Some(id) = id {
                        params["host"] = json!(id);
                    }
                }
                Ok(conn)
            }
            (true, None) => Ok(self.river_pilot.first()),
        };
        let target = match conn {
            Ok(conn) => conn.target.clone(),
            // No target reaches it: the choice says so, where the error
            // line of the conversation is hidden.
            Err(error) => {
                return self.tell(Update::Models {
                    thread,
                    host,
                    catalog: Catalog::Failed(format!("{error:#}")),
                });
            }
        };
        // The host itself is asked only from the machine its link is
        // made on: there its name is the destination the link uses.
        let local = target.ssh.is_none() && target.socket.is_none();
        let (updates, listings) = (self.updates.clone(), self.listings.clone());
        std::thread::spawn(move || {
            let catalog = offered(Conn::new(target), params, |host| {
                local.then(|| over_ssh(host))
            });
            // Held while it is told, so a later listing is told after it.
            let latest = listings.lock();
            if *latest == asked {
                let _ = updates.send(Update::Models {
                    thread,
                    host,
                    catalog,
                });
            }
        });
        Ok(())
    }

    /// Talks with `thread` from here on and sends its latest items.
    fn open(&mut self, thread: String) -> Result<()> {
        self.thread = thread.clone();
        (self.seen, self.sent, self.request) = (0, Vec::new(), None);
        (self.entry, self.hold) = (Value::Null, None);
        (self.waiting, self.needs) = ((None, Vec::new()), Vec::new());
        // The sidebar is read for what waits in it at the next look.
        self.looked = None;
        // Another thread may be on another daemon, which may know the
        // `waiting` call when the one left did not.
        self.listed_only = false;
        // A new thread asks for its model: the models are read for it.
        if thread.is_empty() {
            self.catalog(String::new())?;
        }
        let mut items = Vec::new();
        if !thread.is_empty() {
            let page = self
                .river_pilot
                .thread(&thread)?
                .call(json!({"request": "transcript_page", "threadId": thread}))?;
            items = page["items"].as_array().cloned().unwrap_or_default();
            // Items before the page are not asked for again.
            self.seen = items.first().map_or(0, |first| seq(first) - 1);
            if let Some(last) = settled(&items).checked_sub(1) {
                self.seen = seq(&items[last]);
            }
        }
        self.tell(Update::Opened {
            thread: thread.clone(),
            items,
        })?;
        self.tell(Update::Working {
            thread: thread.clone(),
            working: false,
        })?;
        self.tell(Update::Needs {
            thread: thread.clone(),
            needs: Vec::new(),
        })?;
        self.tell(Update::Hold { thread, hold: None })
    }

    /// What waits for the user in the thread talked with or in work it
    /// handed out, from the sidebar's `threads` and Needs you: what holds
    /// it, with an approval's whole text read from its transcript, and the
    /// questions that do not hold it, which a persistent thread or one that
    /// acts for the user puts on Needs you and goes on.
    fn waits(&mut self, threads: &[Value], needs: &Value) -> Result<(Option<Hold>, Vec<Hold>)> {
        let mut hold = None;
        // The daemon follows the work the thread handed out, to its
        // children and to the threads its requests went to, and has an
        // approval's whole text. One from before that call does not: the
        // sidebar has what waits in the thread and in those under it.
        if !self.listed_only {
            let thread = self.thread.clone();
            let asked = self
                .river_pilot
                .thread(&thread)?
                .backend_if_known("waiting", json!({"threadId": thread}))?;
            match asked {
                Some(waiting) => {
                    hold = Hold::question(&waiting["question"], &thread)
                        .or_else(|| Hold::approval(&waiting["approval"], &thread, true));
                }
                // Only a daemon that answered that it does not know the
                // call: one that did not answer is an error, and is asked
                // again at the next look.
                None => self.listed_only = true,
            }
        }
        let listed: &[Value] = if self.listed_only { threads } else { &[] };
        for thread in listed.iter().filter(|thread| {
            thread["id"] == self.thread.as_str() || works_for(threads, thread, &self.thread)
        }) {
            let holder = text(&thread["id"]);
            let excerpt = &thread["pendingApproval"];
            hold = Hold::question(&thread["pendingQuestion"], &holder);
            if hold.is_none() && !excerpt.is_null() {
                let whole = approval_of(
                    self.river_pilot.thread(&holder)?,
                    &holder,
                    &text(&excerpt["id"]),
                )?;
                hold = match whole {
                    Some(approval) => Hold::approval(&approval, &holder, true),
                    None => Hold::approval(excerpt, &holder, false),
                };
            }
            if hold.is_some() {
                break;
            }
        }
        let open: Vec<Hold> = needs
            .as_array()
            .into_iter()
            .flatten()
            .filter(|need| need["threadId"] == self.thread.as_str() && need["dismissed"] != true)
            .filter_map(|need| Hold::question(&need["question"], &self.thread))
            .filter(|need| hold.as_ref().is_none_or(|hold| hold.id != need.id))
            .collect();
        Ok((hold, open))
    }

    /// Makes the next look read the sidebar, however recent the last.
    #[cfg(all(test, unix))]
    pub(super) fn forget_look(&mut self) {
        self.looked = None;
    }

    /// Gives each of `threads` its `usage`, the tokens its context holds
    /// and the window they are in, as last asked. A thread is asked again
    /// once it was used since, and every `MEASURE` while it works; at most
    /// `ADOPT` threads a call. One that cannot be read keeps what it had.
    fn measure(&mut self, threads: &mut [Value]) {
        let mut asked = 0;
        for thread in threads.iter_mut() {
            let (id, used_at) = (text(&thread["id"]), text(&thread["lastUsedAt"]));
            let stale = match self.measured.get(&id) {
                Some((at, when, _)) => {
                    *at != used_at || (state_of(thread).1 && when.elapsed() >= MEASURE)
                }
                None => true,
            };
            if stale && asked < ADOPT {
                asked += 1;
                let details = self
                    .river_pilot
                    .thread(&id)
                    .and_then(|conn| conn.workflow(&id, "details", json!({})));
                if let Ok(mut details) = details {
                    let usage = details["stats"]["usage"].take();
                    self.measured
                        .insert(id.clone(), (used_at, Instant::now(), usage));
                }
            }
            if let Some((_, _, usage)) = self.measured.get(&id) {
                thread["usage"] = usage.clone();
            }
        }
    }

    /// One look at the daemon: the sidebar once a `LOOK`, and what the
    /// thread talked with did and waits for.
    pub(super) fn look(&mut self) -> Result<()> {
        if self.looked.is_none_or(|looked| looked.elapsed() >= LOOK) {
            self.looked = Some(Instant::now());
            let mut sidebar = self.river_pilot.sidebar(json!({}))?;
            let mut threads = match sidebar["threads"].take() {
                Value::Array(threads) => threads,
                _ => Vec::new(),
            };
            adopt(
                &mut self.river_pilot,
                &mut threads,
                &mut self.origins,
                ADOPT,
            );
            self.measure(&mut threads);
            self.entry = threads
                .iter()
                .find(|entry| entry["id"] == self.thread.as_str())
                .cloned()
                .unwrap_or(Value::Null);
            // The list first: it shows whatever comes of asking what waits.
            self.tell(Update::Threads(threads.clone()))?;
            // A thread no message started yet waits for nothing.
            self.waiting = match self.thread.is_empty() {
                true => (None, Vec::new()),
                false => self.waits(&threads, &sidebar["needsHuman"])?,
            };
        }
        if self.thread.is_empty() {
            return Ok(());
        }
        let thread = self.thread.clone();
        let items = items_after(self.river_pilot.thread(&thread)?, &thread, self.seen)?;
        // A question that still waits is read again until it is settled,
        // as an item still running is: its answer changes it in place.
        // One that waits long is not waited for without end: past
        // `HELD_BACK` items after it, the items go on, and that question
        // shows as it was until the thread is opened again.
        let whole = match settled(&items) {
            held if items.len() - held > HELD_BACK => finished(items.clone()).len(),
            held => held,
        };
        if let Some(last) = whole.checked_sub(1) {
            self.seen = seq(&items[last]);
        }
        if whole > 0 || items[whole..] != self.sent[..] {
            self.sent = items[whole..].to_vec();
            self.tell(Update::Items {
                thread: thread.clone(),
                items,
            })?;
        }
        // A request's status also names what holds work it handed out.
        let hold = match self.request.clone() {
            Some(request) => {
                let status = self.river_pilot.thread(&thread)?.backend(
                    "request_status",
                    json!({"threadId": thread, "requestId": request}),
                )?;
                if status["state"] == "completed" {
                    self.request = None;
                    self.tell(Update::Working {
                        thread: thread.clone(),
                        working: false,
                    })?;
                }
                // A request's approval is its item, with its whole text.
                Hold::question(&status["question"], &thread)
                    .or_else(|| Hold::approval(&status["approval"], &thread, true))
            }
            None => self.waiting.0.clone(),
        };
        if self.waiting.1 != self.needs {
            self.needs = self.waiting.1.clone();
            self.tell(Update::Needs {
                thread: thread.clone(),
                needs: self.needs.clone(),
            })?;
        }
        if hold != self.hold {
            self.hold = hold.clone();
            self.tell(Update::Hold { thread, hold })?;
        }
        Ok(())
    }
}

/// The choice of a model, then of its effort, in place of the
/// conversation: what is typed narrows the models.
#[derive(Debug)]
struct Picker {
    /// The thread whose model changes; `None` for the thread the next
    /// message starts.
    thread: Option<String>,
    /// The model taken, and the efforts it has, once one is.
    model: Option<(String, Vec<String>)>,
    /// What is typed to narrow the models. The message being written is
    /// left as it is.
    filter: String,
    /// The row the choice is on.
    at: usize,
}

/// The choice of the machine a new thread starts on.
#[derive(Default)]
struct Machines {
    /// The machines, once they are read.
    rows: Option<Vec<Value>>,
    /// The targets that could not be asked, each with why.
    failed: Vec<String>,
    /// The row the choice is on.
    at: usize,
}

/// What the screen shows and what is typed.
/// A message as it was entered: its thread, the draft it was, whether it
/// starts its thread, the message (`line`, a short line's words in place
/// of it), what was typed (`typed`, the short line as it was), and its
/// files under their marks.
#[derive(Clone, Debug)]
struct Entered {
    thread: String,
    draft: u64,
    starts: bool,
    line: String,
    typed: String,
    attached: Vec<(String, Attachment)>,
}

/// A file for the message being written, under its mark.
#[derive(Clone, Debug)]
enum Attachment {
    /// Kept by River Pilot: its path there, name, and media type.
    Kept(Value),
    /// A file typed or pasted as its path: read and kept only as the
    /// message is sent, and only while its mark is in it. A terminal types
    /// a file dropped on it as its path, so a path pasted as text looks
    /// the same, and nothing leaves this machine for a mark deleted first.
    Later(PathBuf),
}

#[derive(Default)]
pub(super) struct App {
    threads: Vec<Value>,
    /// The thread talked with; empty for one the next message starts.
    thread: String,
    items: BTreeMap<i64, Value>,
    hold: Option<Hold>,
    /// The user's own short lines: `/c` for a message typed often.
    pub(super) aliases: Aliases,
    /// Why the user's short lines could not be read, until the next line
    /// is entered: an error that opening a thread does not clear.
    unread: String,
    /// What `/alias` or `/unalias` last said, until the next line is
    /// entered.
    said: String,
    /// The choice of the machine a new thread starts on, in place of the
    /// conversation: its rows, once they are read, and the row chosen.
    hosts: Option<Machines>,
    /// The machine chosen for the thread the next message starts, by
    /// name; `None` for where the command was started for.
    host: Option<String>,
    /// That machine as `Command::New` named it to the worker.
    placed: Option<String>,
    /// How many characters of what is typed are after the cursor: none
    /// while it is at the end.
    back: usize,
    /// The question or approval Esc stopped the work at: it holds nothing
    /// until a message sends the work on, so what is typed is a message.
    passed: String,
    /// The questions the thread put on Needs you without waiting for them,
    /// and whether `hold` is one of them, taken up with Ctrl-A: it is then
    /// given up with Esc, which stops nothing.
    needs: Vec<Hold>,
    optional: bool,
    /// The thread a message here started, under the id the screen gave it,
    /// until the worker says it is made.
    starting: Option<String>,
    /// The answers typed so far to the held batch's questions.
    answers: Map<String, Value>,
    input: String,
    /// How many lines up from the newest the conversation is scrolled.
    scroll: usize,
    working: bool,
    error: String,
    /// Which frame of the mark of a working thread to draw.
    pub(super) spin: usize,
    /// The models offered for the choice being made.
    catalog: Catalog,
    /// The model being chosen, while one is.
    picker: Option<Picker>,
    /// The model and effort chosen for the thread the next message starts.
    chosen: Option<(String, String)>,
    /// The files for the next message, each under the mark that stands
    /// for it in what is typed, as `[Image #1]`.
    attached: Vec<(String, Attachment)>,
    /// A message entered whose files typed as paths are being kept, as
    /// it was entered: it goes, as it was entered, once the last of them
    /// is (`sending`). What is typed meanwhile is another message.
    sending: Option<Entered>,
    /// What the screen says of what it does, below the conversation.
    note: String,
    /// Whether a picture is being read from the clipboard.
    pub(super) reading: bool,
    /// The files asked to be kept and not answered for yet, each as the
    /// thread and the message it is for: that message waits for them.
    keeping: Vec<(String, u64)>,
    /// How many files this chat was given, which numbers the next.
    files: usize,
    /// Which message is being written, counted from the chat's start: a
    /// file is kept for the message that was being written when it was
    /// attached, and one that comes back for an earlier message, sent or
    /// left since, is not this one's.
    draft: u64,
    pub(super) quit: bool,
}

impl App {
    /// On `thread`, or on a new one when it is empty; `ask` asks for the
    /// new one's model first.
    pub(super) fn new(thread: String, ask: bool) -> Self {
        let picker = (thread.is_empty() && ask).then_some(Picker {
            thread: None,
            model: None,
            filter: String::new(),
            at: 0,
        });
        Self {
            thread,
            picker,
            ..Self::default()
        }
    }

    /// The rows of the choice being made: the models that hold what is
    /// typed, whatever its case, or the taken model's efforts.
    fn choices(&self) -> Vec<String> {
        let Some(picker) = &self.picker else {
            return Vec::new();
        };
        match (&picker.model, &self.catalog) {
            (Some((_, efforts)), _) => efforts.clone(),
            (None, Catalog::Listed(models)) => {
                let typed = picker.filter.trim().to_lowercase();
                models
                    .iter()
                    .map(|model| text(&model["id"]))
                    .filter(|id| id.to_lowercase().contains(&typed))
                    .collect()
            }
            (None, _) => Vec::new(),
        }
    }

    /// A key while a model is chosen.
    fn pick(&mut self, key: KeyEvent) -> Option<Command> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let rows = self.choices();
        let picker = self.picker.as_mut()?;
        // The choice stays on a row, however the rows narrowed.
        picker.at = picker.at.min(rows.len().saturating_sub(1));
        match key.code {
            KeyCode::Up => picker.at = picker.at.saturating_sub(1),
            KeyCode::Down => picker.at = (picker.at + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Backspace if picker.model.is_none() => {
                picker.filter.pop();
                picker.at = 0;
            }
            KeyCode::Char('u') if control => {
                picker.filter.clear();
                picker.at = 0;
            }
            // Reads the models again, after a listing that failed.
            KeyCode::Char('r') if control && picker.model.is_none() => {
                self.catalog = Catalog::Reading;
                return Some(Command::Models(picker.thread.clone().unwrap_or_default()));
            }
            KeyCode::Char(typed) if !control && picker.model.is_none() => {
                picker.filter.push(typed);
                picker.at = 0;
            }
            // Leaves the model as it is: for a new thread, the one the
            // command was started with.
            KeyCode::Esc => {
                let new = self.picker.take()?.thread.is_none();
                self.chosen = None;
                return new.then_some(Command::Model(None));
            }
            KeyCode::Enter => {
                let taken = rows.get(picker.at)?.clone();
                let Some((model, _)) = picker.model.clone() else {
                    // The efforts the model list gives the model, as the
                    // window's model picker offers them: the common four
                    // for a list from before it gave efforts, and none for
                    // a model it lists without any.
                    let listed = match &self.catalog {
                        Catalog::Listed(models) => models
                            .iter()
                            .find(|listed| listed["id"] == taken.as_str())
                            .map(|listed| listed["efforts"].clone()),
                        _ => None,
                    };
                    let efforts: Vec<String> =
                        match listed.as_ref().map(|efforts| efforts.as_array()) {
                            Some(Some(efforts)) => efforts.iter().map(text).collect(),
                            _ => ["low", "medium", "high", "xhigh"]
                                .map(String::from)
                                .to_vec(),
                        };
                    // A model that takes no effort is taken as it is, as
                    // the window does: an open thread keeps its effort,
                    // and a new one the command's.
                    if efforts.is_empty() {
                        let thread = self.picker.take()?.thread;
                        return Some(match thread {
                            Some(thread) => {
                                let effort = self
                                    .threads
                                    .iter()
                                    .find(|entry| entry["id"] == thread.as_str())
                                    .map(|entry| text(&entry["effort"]))
                                    .unwrap_or_default();
                                Command::SetModel {
                                    thread,
                                    model: taken,
                                    effort,
                                }
                            }
                            None => {
                                self.chosen = Some((taken.clone(), String::new()));
                                Command::Model(Some((taken, String::new())))
                            }
                        });
                    }
                    picker.at = efforts
                        .iter()
                        .position(|effort| *effort == "high")
                        .unwrap_or(0);
                    picker.model = Some((taken, efforts));
                    picker.filter.clear();
                    return None;
                };
                let thread = self.picker.take()?.thread;
                return Some(match thread {
                    Some(thread) => Command::SetModel {
                        thread,
                        model,
                        effort: taken,
                    },
                    None => {
                        self.chosen = Some((model.clone(), taken.clone()));
                        Command::Model(Some((model, taken)))
                    }
                });
            }
            _ => {}
        }
        None
    }

    pub(super) fn apply(&mut self, update: Update) {
        match update {
            Update::Hosts { rows, failed } => {
                if let Some(machines) = &mut self.hosts {
                    machines.at = machines.at.min(rows.len().saturating_sub(1));
                    (machines.rows, machines.failed) = (Some(rows), failed);
                }
            }
            Update::Threads(threads) => self.threads = threads,
            // The thread chosen, or the one a first message started. A
            // thread left while it was being read stays left.
            Update::Opened { thread, items } if thread == self.thread => {
                // The thread a message here started is made.
                if self.starting.as_ref() == Some(&thread) {
                    self.starting = None;
                }
                self.thread = thread;
                self.items = items.into_iter().map(|item| (seq(&item), item)).collect();
                (self.scroll, self.error) = (0, String::new());
                self.note.clear();
                self.chosen = None;
            }
            Update::Items { thread, items } if thread == self.thread => {
                self.items
                    .extend(items.into_iter().map(|item| (seq(&item), item)));
                while self.items.len() > KEPT {
                    self.items.pop_first();
                }
            }
            Update::Hold { thread, hold } if thread == self.thread => {
                let hold = hold.filter(|hold| hold.id != self.passed);
                // A question taken up from Needs you stays until what holds
                // the thread takes its place.
                if hold.is_some() || !self.optional {
                    self.answers.clear();
                    self.hold = hold;
                    self.optional = false;
                }
            }
            Update::Needs { thread, needs } if thread == self.thread => self.needs = needs,
            Update::Working { thread, working } if thread == self.thread => self.working = working,
            // Of a thread left since.
            // For the choice being made; one for a choice left is late.
            Update::Models {
                thread,
                host,
                catalog,
            } => {
                let chosen_for = self
                    .picker
                    .as_ref()
                    .map(|picker| picker.thread.clone().unwrap_or_default());
                // For a thread not started yet, those of the machine
                // chosen for it now: models asked for before another
                // machine was chosen may come after that choice.
                let of_this_machine = !thread.is_empty() || host == self.placed;
                if chosen_for == Some(thread) && of_this_machine {
                    self.catalog = catalog;
                }
            }
            // A file for the message being written to this thread; one
            // for another message, or one not kept, is only waited for no
            // longer.
            Update::Attached {
                thread,
                draft,
                file,
                mark,
            } => {
                let asked = (thread, draft);
                if let Some(at) = self.keeping.iter().position(|kept| *kept == asked) {
                    self.keeping.swap_remove(at);
                }
                // A file typed as a path, kept as its message was sent: its
                // mark is in the message already. One not kept leaves the
                // message unsent, and the error says why.
                if let Some(mark) = mark {
                    let Some(entered) = self
                        .sending
                        .as_mut()
                        .filter(|entered| (entered.thread.clone(), entered.draft) == asked)
                    else {
                        return;
                    };
                    match file {
                        Some(file) => {
                            if let Some((_, kept)) =
                                entered.attached.iter_mut().find(|(at, _)| *at == mark)
                            {
                                *kept = Attachment::Kept(file);
                            }
                        }
                        None => self.unsent(),
                    }
                    return;
                }
                let Some(file) = file.filter(|_| asked == (self.thread.clone(), self.draft)) else {
                    return;
                };
                // Asked for before a question or an approval came: what is
                // typed is its answer now, which takes no file.
                if self.answering() {
                    return;
                }
                self.files += 1;
                let kind = if text(&file["mediaType"]).starts_with("image/") {
                    "Image"
                } else {
                    "File"
                };
                let mark = format!("[{kind} #{}]", self.files);
                self.insert(&format!("{mark} "));
                self.attached.push((mark, Attachment::Kept(file)));
            }
            Update::Opened { .. }
            | Update::Items { .. }
            | Update::Hold { .. }
            | Update::Needs { .. }
            | Update::Working { .. } => {}
            Update::Error(error) => self.error = error,
        }
    }

    /// Whether what is typed is an answer to a question or an approval,
    /// and says, when it is, that a file goes with a message: an answer
    /// takes none, and a file's mark in it would be sent as its words.
    fn answering(&mut self) -> bool {
        let answering = self.hold.is_some();
        if answering {
            self.error = "A file goes with a message. Answer first, then attach it.".into();
        }
        answering
    }

    /// Puts a file typed as its path in the message being written, under
    /// a mark: it is read and kept only as the message is sent (`enter`).
    fn later(&mut self, file: PathBuf) {
        self.files += 1;
        let name = file.file_name().map_or_else(
            || "The file".into(),
            |name| name.to_string_lossy().into_owned(),
        );
        let kind = if media_type(&name).starts_with("image/") {
            "Image"
        } else {
            "File"
        };
        let mark = format!("[{kind} #{}]", self.files);
        self.insert(&format!("{mark} "));
        self.note = format!("{name} will be attached when you send");
        self.attached.push((mark, Attachment::Later(file)));
    }

    /// The message entered whose files typed as paths are all kept: it
    /// goes now, exactly as it was entered, whatever was typed since.
    /// `None` while one is still being kept, and while a question that
    /// came meanwhile waits for its answer, after which it goes.
    pub(super) fn sending(&mut self) -> Option<Command> {
        let entered = self.sending.as_ref()?;
        if self
            .keeping
            .contains(&(entered.thread.clone(), entered.draft))
        {
            return None;
        }
        if self.hold.is_some() {
            self.note = "The message goes once the question is answered.".into();
            return None;
        }
        let entered = self.sending.take()?;
        self.note.clear();
        self.working = true;
        // The work goes on: what Esc turned down is asked again.
        self.passed.clear();
        let (message, attachments) = linked(entered.line, entered.attached);
        Some(Command::Send {
            thread: entered.thread,
            message,
            starts: entered.starts,
            attachments,
        })
    }

    /// A file of the message entered was not kept: the message is not
    /// sent, and is back in the box as it was entered, with its files,
    /// above what was typed since, which is kept too.
    fn unsent(&mut self) {
        let Some(entered) = self.sending.take() else {
            return;
        };
        let typed = std::mem::take(&mut self.input);
        // The cursor stays where it was in what was typed since, which
        // stays at the end; with nothing typed, it is at the end.
        self.input = if typed.trim().is_empty() {
            self.back = 0;
            format!("{} ", entered.typed)
        } else {
            format!("{}\n{typed}", entered.typed)
        };
        let mut attached = entered.attached;
        attached.append(&mut self.attached);
        self.attached = attached;
        self.note.clear();
    }

    /// Asks for the clipboard's picture, or `file`, to be kept for the
    /// message being written, which waits for it.
    fn attach(&mut self, file: Option<PathBuf>) -> Command {
        self.keeping.push((self.thread.clone(), self.draft));
        Command::Attach {
            thread: self.thread.clone(),
            starts: self.unmade(),
            draft: self.draft,
            file,
        }
    }

    /// Where the cursor is in what is typed, in bytes.
    fn spot(&self) -> usize {
        self.input
            .char_indices()
            .rev()
            .take(self.back)
            .last()
            .map_or(self.input.len(), |(at, _)| at)
    }

    /// Puts `typed` in at the cursor, which is after it then.
    fn insert(&mut self, typed: &str) {
        let at = self.spot();
        self.input.insert_str(at, typed);
    }

    /// Where the word before the cursor starts, in bytes: back to the
    /// space before it, of any width.
    fn word_before(&self) -> usize {
        self.input[..self.spot()]
            .trim_end()
            .char_indices()
            .rev()
            .find(|(_, space)| space.is_whitespace())
            .map_or(0, |(at, space)| at + space.len_utf8())
    }

    /// Whether the thread talked with is not known to be made: none yet,
    /// or one whose first message did not open it yet.
    fn unmade(&self) -> bool {
        self.thread.is_empty() || self.starting.as_ref() == Some(&self.thread)
    }

    /// The sidebar's rows: the threads in order, each followed by the
    /// threads it started or that work for it, with how deep each is.
    fn rows(&self) -> Vec<(usize, &Value)> {
        tree(&self.threads)
    }

    /// The thread `step` rows from the one talked with, around the ends;
    /// the row before the first is a new thread.
    fn beside(&self, step: isize) -> String {
        let ids: Vec<String> = std::iter::once(String::new())
            .chain(self.rows().iter().map(|(_, thread)| text(&thread["id"])))
            .collect();
        let at = ids.iter().position(|id| *id == self.thread).unwrap_or(0) as isize;
        ids[(at + step).rem_euclid(ids.len() as isize) as usize].clone()
    }

    /// The question of the held batch that is asked next.
    fn asked(&self) -> Option<&Value> {
        self.hold.as_ref()?.questions.get(self.answers.len())
    }

    /// Takes the user's short lines, and says why, until the next line is
    /// entered, if they could not be read.
    pub(super) fn use_aliases(&mut self, mut aliases: Aliases) {
        if let Some(trouble) = aliases.trouble() {
            self.unread = trouble;
        }
        self.aliases = aliases;
    }

    /// Whether a message entered still waits for its files: it goes to
    /// its thread, where the command started it, once they are kept, so
    /// changing threads, or starting one elsewhere, would leave it behind.
    /// The screen says so.
    fn held_by_sending(&mut self) -> bool {
        if self.sending.is_some() {
            self.error = "A message is still being sent with its files. Change threads once it is, or press Esc to take it back.".into();
        }
        self.sending.is_some()
    }

    fn select(&mut self, thread: String) -> Option<Command> {
        if self.held_by_sending() {
            return None;
        }
        self.thread = thread.clone();
        self.items.clear();
        self.hold = None;
        self.optional = false;
        self.needs.clear();
        self.answers.clear();
        (self.scroll, self.working) = (0, false);
        self.attached.clear();
        // What is written from here is another message.
        self.draft += 1;
        self.input.clear();
        self.back = 0;
        // A choice of a machine is for the thread it was asked on.
        self.hosts = None;
        self.catalog = Catalog::Reading;
        // A new thread asks for its model first.
        self.picker = thread.is_empty().then_some(Picker {
            thread: None,
            model: None,
            filter: String::new(),
            at: 0,
        });
        Some(Command::Select(thread))
    }

    /// Takes what the terminal pasted. While a model is chosen, it narrows
    /// the models. Else a file's path, as a terminal types one for a file
    /// dropped on it, is that file for the next message, and anything else
    /// is text.
    pub(super) fn paste(&mut self, pasted: &str) -> Option<Command> {
        if self.hosts.is_some() {
            return None;
        }
        match &mut self.picker {
            Some(picker) if picker.model.is_none() => {
                picker.filter.push_str(pasted.trim());
                picker.at = 0;
                return None;
            }
            Some(_) => return None,
            None => {}
        }
        let file = PathBuf::from(dropped(pasted));
        if file.is_absolute() && file.is_file() {
            if !self.answering() {
                self.later(file);
            }
            return None;
        }
        self.insert(pasted);
        None
    }

    /// A key while the machine of a new thread is chosen.
    fn place(&mut self, key: KeyEvent) -> Option<Command> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let machines = self.hosts.as_mut()?;
        let last = machines.rows.as_ref().map_or(0, Vec::len).saturating_sub(1);
        match key.code {
            KeyCode::Up => machines.at = machines.at.saturating_sub(1),
            KeyCode::Down => machines.at = (machines.at + 1).min(last),
            KeyCode::Esc => self.hosts = None,
            // Reads the machines again, after one that could not be.
            KeyCode::Char('r') if control => {
                (machines.rows, machines.failed) = (None, Vec::new());
                return Some(Command::Hosts);
            }
            KeyCode::Enter => {
                let row = machines.rows.as_ref()?.get(machines.at)?.clone();
                // The thread asks for its model next, of that machine's.
                if self.select(String::new()).is_none() {
                    self.hosts = None;
                    return None;
                }
                self.host = (row["here"] != true).then(|| text(&row["name"]));
                self.placed = Some(text(&row["host"]));
                return Some(Command::New(self.placed.clone()));
            }
            _ => {}
        }
        None
    }

    /// Takes a key, and returns what it asks of the worker.
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<Command> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let leaves = matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
            || (control && matches!(key.code, KeyCode::Char('c' | 'd' | 'n' | 't')));
        if self.hosts.is_some() && !leaves {
            return self.place(key);
        }
        if self.picker.is_some() && !leaves {
            return self.pick(key);
        }
        // What is typed may have been sent or cleared since.
        self.back = self.back.min(self.input.chars().count());
        let by_word = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c') if control => self.quit = true,
            KeyCode::Char('d') if control && self.input.is_empty() => self.quit = true,
            // A new thread where the command was started for: on this
            // machine, unless it named another.
            KeyCode::Char('n') if control => {
                self.select(String::new())?;
                (self.hosts, self.host, self.placed) = (None, None, None);
                return Some(Command::New(None));
            }
            // A new thread on a machine chosen from those linked.
            // A choice of a model that was open stays as it is under the
            // machines: Esc there is back at it, so a thread is not left
            // with the model chosen for the machine before.
            KeyCode::Char('t') if control => {
                if self.held_by_sending() {
                    return None;
                }
                self.hosts = Some(Machines::default());
                return Some(Command::Hosts);
            }
            // A new line in the message: Ctrl-J, or Enter with Alt or Shift
            // where the terminal tells them from Enter.
            KeyCode::Char('j') if control => self.insert("\n"),
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert("\n");
            }
            // The terminal pastes text itself; a picture is asked for.
            KeyCode::Char('v') if control => {
                if self.answering() {
                    return None;
                }
                return Some(self.attach(None));
            }
            // The message being written stays as it is.
            KeyCode::Char('o') if control && !self.thread.is_empty() => {
                self.catalog = Catalog::Reading;
                self.picker = Some(Picker {
                    thread: Some(self.thread.clone()),
                    model: None,
                    filter: String::new(),
                    at: 0,
                });
                return Some(Command::Models(self.thread.clone()));
            }
            KeyCode::Char('u') if control => {
                self.input.clear();
                self.back = 0;
            }
            // The word before the cursor.
            KeyCode::Char('w') if control => {
                let (word, at) = (self.word_before(), self.spot());
                self.input.replace_range(word..at, "");
            }
            // The cursor moves in what is typed: by a character, by a word
            // with Ctrl or Alt, and to the ends of its line.
            KeyCode::Left if by_word => {
                let (word, at) = (self.word_before(), self.spot());
                self.back += self.input[word..at].chars().count();
            }
            KeyCode::Right if by_word => {
                let after = &self.input[self.spot()..];
                let word = after.trim_start();
                let end = word.find(char::is_whitespace).unwrap_or(word.len());
                let passed = after.len() - word.len() + end;
                self.back -= after[..passed].chars().count();
            }
            KeyCode::Left => self.back = (self.back + 1).min(self.input.chars().count()),
            KeyCode::Right => self.back = self.back.saturating_sub(1),
            KeyCode::Home => {
                let before = &self.input[..self.spot()];
                let line = before.rfind('\n').map_or(0, |end| end + 1);
                self.back += before[line..].chars().count();
            }
            KeyCode::Delete if self.back > 0 => {
                let at = self.spot();
                self.input.remove(at);
                self.back -= 1;
            }
            KeyCode::Tab => return self.select(self.beside(1)),
            KeyCode::BackTab => return self.select(self.beside(-1)),
            // A question from Needs you, which holds nothing, is taken up
            // and given up.
            KeyCode::Char('a') if control && self.hold.is_none() => {
                self.hold = self.needs.first().cloned();
                self.optional = self.hold.is_some();
                self.answers.clear();
            }
            KeyCode::Esc if self.optional => {
                (self.hold, self.optional) = (None, false);
                self.answers.clear();
            }
            // A message waiting for its files comes back to the box,
            // unsent: a host that never answers for a file must not hold
            // the chat. A file kept for it later is not this message's.
            KeyCode::Esc if self.sending.is_some() && self.hold.is_none() => {
                self.unsent();
                self.note = "The message was not sent. It is back in the box.".into();
            }
            KeyCode::Esc if !self.thread.is_empty() => {
                // The thread that asks may do work the thread talked with
                // handed out: a stop of the one leaves the other waiting,
                // so it is stopped too, first.
                let mut stopped = Vec::new();
                if let Some(hold) = self.hold.take() {
                    // What is typed next is a message, not an answer that
                    // would send the stopped work on.
                    self.answers.clear();
                    self.passed = hold.id;
                    if hold.thread != self.thread {
                        stopped.push(hold.thread);
                    }
                }
                stopped.push(self.thread.clone());
                // A message waiting for its files would send the stopped
                // work on as soon as they are kept: it comes back to the
                // box, unsent, as Esc takes it back when nothing asks.
                if self.sending.is_some() {
                    self.unsent();
                    self.note = "The message was not sent. It is back in the box.".into();
                }
                return Some(Command::Stop(stopped));
            }
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            // To the end of the cursor's line, and of the conversation.
            KeyCode::End => {
                self.scroll = 0;
                let after = &self.input[self.spot()..];
                let line = after.find('\n').unwrap_or(after.len());
                self.back -= after[..line].chars().count();
            }
            KeyCode::Backspace => {
                let at = self.spot();
                if let Some((before, _)) = self.input[..at].char_indices().next_back() {
                    self.input.remove(before);
                }
            }
            KeyCode::Char(typed) if !control => self.insert(typed.encode_utf8(&mut [0; 4])),
            KeyCode::Enter => return self.enter(),
            _ => {}
        }
        None
    }

    /// Sends `line`, the message entered: each mark of a kept file still
    /// in it becomes the link River Pilot reads the file by.
    fn send_line(&mut self, line: String, typed: String) -> Command {
        let entered = self.enter_message(line, typed);
        self.note.clear();
        self.working = true;
        // The work goes on: what Esc turned down is asked again.
        self.passed.clear();
        let (message, attachments) = linked(entered.line, entered.attached);
        Command::Send {
            thread: entered.thread,
            message,
            starts: entered.starts,
            attachments,
        }
    }

    /// Takes `line` as the message entered, with the files whose marks are
    /// in it, and starts the next message.
    fn enter_message(&mut self, line: String, typed: String) -> Entered {
        // A new thread gets its id here, so the screen is on it at
        // once: what is entered next goes to the same thread, and
        // nothing read late for another takes its place.
        if self.thread.is_empty() {
            self.thread = uuid::Uuid::new_v4().to_string();
            self.starting = Some(self.thread.clone());
        }
        let entered = Entered {
            thread: self.thread.clone(),
            draft: self.draft,
            // Until the thread is known to be made, each message asks
            // for it to be: the daemon makes a thread once for an id,
            // so a start that failed is tried again and one that did
            // not is left as it is.
            starts: self.unmade(),
            line,
            typed,
            attached: std::mem::take(&mut self.attached),
        };
        // What is written next is another message: a file still
        // being kept for this one is not its. What Esc turned down stays
        // so until the message goes (`sending`, `send_line`): one waiting
        // for its files sends nothing on yet.
        self.draft += 1;
        entered
    }

    /// Enter: an answer when something waits for one, else a message.
    fn enter(&mut self) -> Option<Command> {
        let line = std::mem::take(&mut self.input).trim().to_owned();
        self.back = 0;
        if line == "/exit" {
            self.quit = true;
            return None;
        }
        self.said.clear();
        self.unread.clear();
        // The user's own short lines: made, listed and dropped here, and
        // one typed goes on as the message it stands for.
        if let Some(said) = self.aliases.command(&line) {
            self.said = said;
            return None;
        }
        // What was typed is kept as it was: a line that has to wait is
        // put back as typed, so Enter reads it again as the same short
        // line, and never as the words it stands for, which may be those
        // of a line of the chat's own.
        let entered = line.clone();
        let line = self.aliases.expand(&line).unwrap_or(line);
        let Some(hold) = self.hold.clone() else {
            self.scroll = 0;
            // Messages go in the order they were entered: this one after
            // the one waiting for its files.
            if !line.is_empty() && self.sending.is_some() {
                self.input = format!("{entered} ");
                self.error = "The message before is still being sent with its files. Press Enter again once it is, or Esc to take it back.".into();
                return None;
            }
            // A file still being kept is part of this message: sent now,
            // the message would go without it.
            let waited = (self.thread.clone(), self.draft);
            if !line.is_empty() && self.keeping.contains(&waited) {
                self.input = format!("{entered} ");
                self.error =
                    "A file is still being kept. Press Enter again when its mark shows.".into();
                return None;
            }
            // A file typed as its path is read and kept only now, as its
            // message is sent, and only while its mark is in it; the
            // message goes once each is kept (`sending`). One that cannot
            // be read leaves the message in the box: never half of it.
            let later: Vec<(String, PathBuf)> = self
                .attached
                .iter()
                .filter_map(|(mark, file)| match file {
                    Attachment::Later(path) if line.contains(mark.as_str()) => {
                        Some((mark.clone(), path.clone()))
                    }
                    _ => None,
                })
                .collect();
            if !line.is_empty() && !later.is_empty() {
                let mut files = Vec::new();
                for (mark, path) in later {
                    match read_file(&path) {
                        Ok((name, bytes)) => files.push((mark, name, bytes)),
                        Err(error) => {
                            self.input = format!("{entered} ");
                            self.note.clear();
                            self.error = format!(
                                "{error:#}. The message was not sent: delete its mark to send it without the file."
                            );
                            return None;
                        }
                    }
                }
                // The message is taken as it is now: what is typed while
                // its files are kept is the next message.
                let entered = self.enter_message(line, entered);
                let keep = Command::KeepLater {
                    thread: entered.thread.clone(),
                    starts: entered.starts,
                    draft: entered.draft,
                    files,
                };
                self.keeping.extend(std::iter::repeat_n(
                    (entered.thread.clone(), entered.draft),
                    match &keep {
                        Command::KeepLater { files, .. } => files.len(),
                        _ => 0,
                    },
                ));
                self.note = match &keep {
                    Command::KeepLater { files, .. } if files.len() > 1 => format!(
                        "Sending the message with its {} files… Esc takes it back.",
                        files.len()
                    ),
                    _ => "Sending the message with its file… Esc takes it back.".into(),
                };
                self.sending = Some(entered);
                return Some(keep);
            }
            return (!line.is_empty()).then(|| self.send_line(line, entered));
        };
        // A file attached before the question or the approval came has its
        // mark in what is typed: that is no answer.
        if self.attached.iter().any(|(mark, _)| line.contains(mark)) {
            self.input = format!("{entered} ");
            self.error =
                "A file's mark is no answer. Delete the mark; the file can go with a message after.".into();
            return None;
        }
        if hold.questions.is_empty() {
            let allow = match line.as_str() {
                "1" if hold.whole => true,
                "2" => false,
                _ => return None,
            };
            self.hold = None;
            return Some(Command::Approve {
                thread: hold.thread,
                id: hold.id,
                allow,
            });
        }
        let asked = self.asked()?.clone();
        let options: Vec<String> = asked["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        let chosen = choices(&line, &options);
        // The batch says when a question takes one option only.
        if chosen.len() > 1 && asked["multiple"] == false {
            self.error = "This question takes one option.".into();
            return None;
        }
        self.error.clear();
        let answer = json!({
            "selected": chosen,
            "text": if chosen.is_empty() { line.as_str() } else { "" },
            "skipped": line.is_empty(),
        });
        self.answers.insert(text(&asked["id"]), answer);
        if self.answers.len() < hold.questions.len() {
            return None;
        }
        (self.hold, self.optional) = (None, false);
        Some(Command::Answer {
            thread: hold.thread,
            id: hold.id,
            answers: Value::Object(std::mem::take(&mut self.answers)),
        })
    }

    pub(super) fn draw(&self, frame: &mut Frame) {
        let side = (frame.area().width / 3).clamp(20, 44);
        let [sidebar, chat] =
            Layout::horizontal([Constraint::Length(side), Constraint::Min(0)]).areas(frame.area());
        // The message box grows with the lines typed, to six of them. An
        // empty line under them keeps them clear of the line below.
        let typed = self.input.split('\n').count().clamp(1, 6) as u16;
        let [talk, typing] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(typed + 3)]).areas(chat);
        self.draw_sidebar(frame, sidebar);
        match (&self.hosts, &self.picker) {
            (Some(machines), _) => Self::draw_hosts(frame, talk, machines),
            (None, Some(picker)) => self.draw_picker(frame, talk, picker),
            (None, None) => self.draw_talk(frame, talk),
        }
        self.draw_typing(frame, typing);
    }

    fn draw_hosts(frame: &mut Frame, area: Rect, machines: &Machines) {
        let block = Block::new()
            .borders(Borders::TOP)
            .title(" New thread on which machine? ");
        let inner = block.inner(area);
        // The targets that could not be asked, under the machines.
        let mut failed: Vec<Line> = Vec::new();
        for why in &machines.failed {
            failed.extend(
                wrap(&format!("Not read: {why}"), inner.width.max(1) as usize)
                    .into_iter()
                    .map(|line| Line::styled(line, Style::new().fg(Color::Red))),
            );
        }
        if !machines.failed.is_empty() {
            failed.push(Line::raw("Ctrl-R reads the machines again."));
        }
        let mut lines: Vec<Line> = match &machines.rows {
            None => vec![Line::raw("Reading the machines…")],
            Some(rows) => {
                // The rows around the chosen one, as many as fit.
                let height = (inner.height as usize).saturating_sub(failed.len()).max(1);
                let first = machines
                    .at
                    .saturating_sub(height / 2)
                    .min(rows.len().saturating_sub(height));
                rows.iter()
                    .enumerate()
                    .skip(first)
                    .take(height)
                    .map(|(index, row)| {
                        let shown = text(&row["shown"]);
                        if index == machines.at {
                            Line::styled(
                                format!("> {shown}"),
                                Style::new().add_modifier(Modifier::REVERSED),
                            )
                        } else {
                            Line::raw(format!("  {shown}"))
                        }
                    })
                    .collect()
            }
        };
        lines.extend(failed);
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_picker(&self, frame: &mut Frame, area: Rect, picker: &Picker) {
        let whose = match &picker.thread {
            Some(_) => self
                .entry()
                .map_or(String::new(), |entry| text(&entry["title"])),
            None => "the new thread".to_owned(),
        };
        let title = match &picker.model {
            Some((model, _)) => format!(" Effort of {model} for {whose} "),
            None if picker.filter.is_empty() => format!(" Model for {whose} "),
            None => format!(" Model for {whose}: {} ", picker.filter),
        };
        let block = Block::new().borders(Borders::TOP).title(title);
        let inner = block.inner(area);
        let rows = self.choices();
        let reading = picker.model.is_none();
        let lines: Vec<Line> = if let (true, Catalog::Reading) = (reading, &self.catalog) {
            vec![Line::raw("Reading the models…")]
        } else if let (true, Catalog::Failed(why)) = (reading, &self.catalog) {
            wrap(
                &format!(
                    "The models could not be read: {why}\nCtrl-R reads them again.{}",
                    // A new thread needs no choice to start.
                    match &picker.thread {
                        None => " Esc starts the thread with the default model of its machine.",
                        Some(_) => "",
                    }
                ),
                inner.width.max(1) as usize,
            )
            .into_iter()
            .map(Line::raw)
            .collect()
        } else if reading && self.catalog == Catalog::Listed(Vec::new()) {
            vec![Line::raw(
                "River Pilot offers no model here. Ctrl-R reads them again.",
            )]
        } else if rows.is_empty() {
            vec![Line::raw("No model has that in its name.")]
        } else {
            // The choice stays on a row, however the rows narrowed.
            let at = picker.at.min(rows.len() - 1);
            // The rows around the chosen one, as many as fit.
            let height = (inner.height as usize).max(1);
            let first = at
                .saturating_sub(height / 2)
                .min(rows.len().saturating_sub(height));
            rows.iter()
                .enumerate()
                .skip(first)
                .take(height)
                .map(|(index, row)| {
                    if index == at {
                        Line::styled(
                            format!("> {row}"),
                            Style::new().add_modifier(Modifier::REVERSED),
                        )
                    } else {
                        Line::raw(format!("  {row}"))
                    }
                })
                .collect()
        };
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_sidebar(&self, frame: &mut Frame, area: Rect) {
        let chosen = |id: &str, style: Style| {
            if id == self.thread {
                style.add_modifier(Modifier::REVERSED)
            } else {
                style
            }
        };
        let mut lines = vec![Line::styled(
            " + new thread",
            chosen("", Style::new().fg(Color::Cyan)),
        )];
        let alive = alive(&self.threads);
        // The line the chosen thread's name is on; the new thread's is 0.
        let mut chosen_line = 0;
        for (depth, thread) in self.rows() {
            let id = text(&thread["id"]);
            if id == self.thread {
                chosen_line = lines.len();
            }
            let why = stuck(thread);
            // The mark moves while the thread, or one under it, works.
            let (mark, color) = match why {
                Some((_, true)) => ("?", Color::Yellow),
                Some((_, false)) => ("✗", Color::Red),
                None if alive.contains(&id) => (SPIN[self.spin % SPIN.len()], Color::Green),
                None => ("○", Color::DarkGray),
            };
            let name = match why {
                Some((why, _)) => format!("{} ({why})", text(&thread["title"])),
                None => text(&thread["title"]),
            };
            // A name takes its mark's color; one at rest is plain for a
            // thread of the user's and cyan for one another thread started,
            // and bold while it has something unread.
            let rests = why.is_none() && !alive.contains(&id);
            let mut named = match (rests, depth) {
                (false, _) => Style::new().fg(color),
                (true, 0) => Style::new(),
                (true, _) => Style::new().fg(Color::Cyan),
            };
            if thread["unread"] == true {
                named = named.add_modifier(Modifier::BOLD);
            }
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {}{mark} ", "  ".repeat(depth)),
                    Style::new().fg(color),
                ),
                Span::styled(name, chosen(&id, named)),
            ]));
            // Under the name: the model, its effort, and its tokens.
            lines.push(Line::styled(
                format!(" {}  {}", "  ".repeat(depth), stats(thread)),
                Style::new().fg(Color::DarkGray),
            ));
        }
        // The app's name over the threads, in a color of its own.
        let [name, threads] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        let edge = || {
            Block::new()
                .borders(Borders::RIGHT)
                .border_style(Style::new().fg(Color::DarkGray))
        };
        let river_pilot = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " River Pilot ",
                Style::new()
                    .fg(Color::Black)
                    .bg(Color::LightYellow)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        frame.render_widget(Paragraph::new(river_pilot).block(edge()), name);
        let block = edge().title(" Threads (Tab, Shift-Tab)");
        // The list scrolls so the chosen thread, both its lines, shows.
        let high = block.inner(threads).height as usize;
        let down = (chosen_line + 2).saturating_sub(high) as u16;
        frame.render_widget(
            Paragraph::new(lines).block(block).scroll((down, 0)),
            threads,
        );
    }

    /// The thread talked with: its sidebar entry.
    fn entry(&self) -> Option<&Value> {
        self.threads
            .iter()
            .find(|thread| thread["id"] == self.thread.as_str())
    }

    fn draw_talk(&self, frame: &mut Frame, area: Rect) {
        let title = match self.entry() {
            Some(entry) => format!(
                " {} ({}, {}) ",
                text(&entry["title"]),
                text(&entry["status"]),
                stats(entry)
            ),
            None if self.thread.is_empty() => {
                let on = self
                    .host
                    .as_ref()
                    .map_or(String::new(), |host| format!(" on {host}"));
                match &self.chosen {
                    Some((model, effort)) if effort.is_empty() => {
                        format!(" New thread{on} ({model}): the first message starts it ")
                    }
                    Some((model, effort)) => format!(
                        " New thread{on} ({model} · {effort}): the first message starts it "
                    ),
                    None => format!(" New thread{on}: the first message starts it "),
                }
            }
            None => format!(" {} ", self.thread),
        };
        let block = Block::new().borders(Borders::TOP).title(title);
        let inner = block.inner(area);
        let lines = self.lines(inner.width.max(1) as usize);
        let height = inner.height as usize;
        // The newest lines, `scroll` up from the end at most to the start.
        let end = lines
            .len()
            .saturating_sub(self.scroll)
            .max(height.min(lines.len()));
        let shown = lines[end.saturating_sub(height)..end].to_vec();
        frame.render_widget(Paragraph::new(shown).block(block), area);
    }

    /// The conversation as lines no wider than `width`: each item, then
    /// what waits for the user.
    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let dim = Style::new().add_modifier(Modifier::DIM);
        let mut lines = Vec::new();
        let mut say = |first: &str, body: &str, style: Style, gap: bool| {
            for (index, line) in wrap(body, width.saturating_sub(first.chars().count()))
                .into_iter()
                .enumerate()
            {
                let lead = if index == 0 {
                    first.to_owned()
                } else {
                    " ".repeat(first.chars().count())
                };
                lines.push(Line::styled(format!("{lead}{line}"), style));
            }
            if gap {
                lines.push(Line::default());
            }
        };
        for item in self.items.values() {
            let body = text(&item["text"]);
            match item["kind"].as_str() {
                _ if body.is_empty() && item["kind"] != "question" => {}
                // What the user wrote, between two lines: it is told from
                // the reply at a glance.
                Some("user") => {
                    let rule = "─".repeat(width);
                    let ruled = Style::new().fg(Color::Cyan).add_modifier(Modifier::DIM);
                    say("", &rule, ruled, false);
                    say(
                        "> ",
                        &body,
                        Style::new().add_modifier(Modifier::BOLD),
                        false,
                    );
                    say("", &rule, ruled, true);
                }
                Some("assistant") => say("", &body, Style::new(), true),
                Some("reasoning") => say("~ ", &body, dim, false),
                Some("tool") => say("· ", &first_line(&body), dim, false),
                Some("error") => say("error: ", &body, Style::new().fg(Color::Red), true),
                // The one being asked is below.
                Some("question")
                    if self
                        .hold
                        .as_ref()
                        .is_some_and(|hold| item["id"] == hold.id.as_str()) => {}
                // One that waits without holding the thread shows as it is.
                Some("question") if item["state"] == "pending" => {
                    say("? ", &item_text(item), Style::new().fg(Color::Yellow), true);
                }
                Some("question") => say("? ", &item_text(item), dim, true),
                _ => {}
            }
        }
        let asks = Style::new().fg(Color::Yellow);
        if let Some(asked) = self.asked() {
            say("? ", &text(&asked["question"]), asks, false);
            for (index, option) in asked["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                say(&format!("  {}. ", index + 1), &text(option), asks, false);
            }
        } else if let Some(hold) = &self.hold {
            say("! ", &hold.text, asks, false);
            if hold.whole {
                say("  ", "1. Allow   2. Deny", asks, false);
            } else {
                let unread =
                    "The rest of this approval could not be read here. Allow it in River Pilot.";
                say("  ", unread, asks, false);
                say("  ", "2. Deny", asks, false);
            }
        }
        if !self.note.is_empty() {
            say(
                "river_pilot: ",
                &self.note,
                Style::new().fg(Color::DarkGray),
                false,
            );
        }
        if !self.unread.is_empty() {
            say(
                "river_pilot: ",
                &self.unread,
                Style::new().fg(Color::Red),
                false,
            );
        }
        if !self.said.is_empty() {
            say("", &self.said, Style::new().fg(Color::Green), false);
        }
        if !self.error.is_empty() {
            say(
                "river_pilot: ",
                &self.error,
                Style::new().fg(Color::Red),
                false,
            );
        }
        lines
    }

    fn draw_typing(&self, frame: &mut Frame, area: Rect) {
        let hint = match (&self.hold, self.asked()) {
            _ if self.reading => " Reading the clipboard. Esc or Ctrl-C cancels ",
            _ if self.hosts.is_some() => {
                " Up and Down choose, Enter takes it, Ctrl-R reads again, Esc leaves "
            }
            _ if self
                .picker
                .as_ref()
                .is_some_and(|picker| picker.model.is_some()) =>
            {
                " Up and Down choose, Enter takes it, Esc leaves the model as it is "
            }
            _ if self.picker.is_some() => {
                " Type to narrow, Up and Down choose, Enter takes it, Ctrl-R reads again, Esc leaves it "
            }
            (_, Some(asked))
                if asked["options"]
                    .as_array()
                    .is_some_and(|options| !options.is_empty()) =>
            {
                " Answer: a number, several as 1, 3, or text; empty skips "
            }
            (_, Some(_)) => " Answer; empty skips ",
            (Some(_), None) => " 1 allows, 2 denies ",
            (None, None) if !self.needs.is_empty() => {
                " Enter sends, Ctrl-A answers the question above, Ctrl-C leaves "
            }
            (None, None) if self.working => " Working. Enter sends more, Esc stops, Ctrl-C leaves ",
            (None, None) => {
                " Enter sends, ^J line, ^V picture, ^N new, ^T new on a machine, ^O model, /exit leaves "
            }
        };
        // The prompt and the box's edge take the color of what Enter does
        // now: yellow for an answer or a choice, green while the thread
        // works, cyan for a message.
        let color = if self.hold.is_some() || self.picker.is_some() || self.hosts.is_some() {
            Color::Yellow
        } else if self.working {
            Color::Green
        } else {
            Color::Cyan
        };
        // A line above and a line below set what is typed apart from the
        // conversation.
        let block = Block::new()
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(Style::new().fg(color))
            .title(Span::styled(hint, Style::new().fg(color)))
            // How text is copied: the terminal selects it, and with the
            // sidebar beside the conversation that takes its block
            // selection.
            .title_bottom(Span::styled(
                if cfg!(target_os = "macos") {
                    " Select and copy: Option+mouse, PgUp PgDn scroll, Tab changes thread "
                } else {
                    " Select and copy: the terminal's block selection, PgUp PgDn scroll, Tab changes thread "
                },
                Style::new().add_modifier(Modifier::DIM),
            ));
        let inner = block.inner(area);
        // Where the cursor is: its line, and what of that line is before
        // it.
        let at = self.spot();
        let line_start = self.input[..at].rfind('\n').map_or(0, |end| end + 1);
        let (cursor_line, before) = (
            self.input[..at].matches('\n').count(),
            &self.input[line_start..at],
        );
        let wide =
            |typed: &str| -> usize { typed.chars().filter_map(UnicodeWidthChar::width).sum() };
        let room = (inner.width as usize).saturating_sub(3);
        // As many lines as fit, the cursor's among them; of each line its
        // start, as far as that fits, and of the cursor's line the part
        // that has the cursor in it.
        let typed: Vec<&str> = self.input.split('\n').collect();
        let height = (inner.height as usize).saturating_sub(1).clamp(1, 6);
        let first = typed.len().saturating_sub(height).min(cursor_line);
        let from = |line: &str, skipped: usize| -> String {
            let mut room = room;
            line.chars()
                .skip(skipped)
                .take_while(|typed| {
                    let fits = typed.width().unwrap_or(0) <= room;
                    room = room.saturating_sub(typed.width().unwrap_or(0));
                    fits
                })
                .collect()
        };
        // The characters of the cursor's line left out at its start, so
        // that what is before the cursor ends in view.
        let mut skipped = 0;
        let mut ahead = wide(before);
        for typed in before.chars() {
            if ahead <= room {
                break;
            }
            ahead -= typed.width().unwrap_or(0);
            skipped += 1;
        }
        let shown: Vec<String> = typed
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(index, line)| from(line, if index == cursor_line { skipped } else { 0 }))
            .collect();
        let lines: Vec<Line> = shown
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let lead = if first + index == 0 { "❯ " } else { "┆ " };
                Line::from(vec![
                    Span::styled(lead, Style::new().fg(color).add_modifier(Modifier::BOLD)),
                    Span::raw(line.clone()),
                ])
            })
            .collect();
        let (column, row) = (ahead, (cursor_line - first) as u16);
        frame.render_widget(Paragraph::new(lines).block(block), area);
        frame.set_cursor_position(Position::new(inner.x + 2 + column as u16, inner.y + row));
    }
}

/// The path a terminal typed for a file dropped on it, as the shell would
/// read it: a terminal quotes the path, or escapes each character of it
/// that a shell takes for its own, a space, a parenthesis or a quote
/// among them. Text that is no such path comes out as some other text,
/// which names no file.
fn dropped(pasted: &str) -> String {
    let mut path = String::new();
    // The quote the text is in, if any.
    let mut quote = None;
    let mut typed = pasted.trim().chars();
    while let Some(next) = typed.next() {
        match (quote, next) {
            // In single quotes every character is itself.
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), other) => path.push(other),
            // In double quotes a backslash escapes only these.
            (Some('"'), '\\') => match typed.next() {
                Some(escaped @ ('"' | '\\' | '$' | '`')) => path.push(escaped),
                Some(other) => path.extend(['\\', other]),
                None => path.push('\\'),
            },
            (None, '\'' | '"') => quote = Some(next),
            // Outside quotes it escapes any character.
            (None, '\\') => path.extend(typed.next()),
            (_, other) => path.push(other),
        }
    }
    path
}

/// The picture on the clipboard, or `file`, as a name and its bytes.
fn taken(file: Option<&Path>, clipboard: fn() -> Result<Vec<u8>>) -> Result<(String, Vec<u8>)> {
    match file {
        Some(file) => read_file(file),
        None => {
            let bytes = clipboard()?;
            within_limit("The picture on the clipboard", bytes.len() as u64)?;
            Ok(("pasted.png".to_owned(), bytes))
        }
    }
}

/// `file`'s name and bytes. One larger than an attachment can be is
/// refused by its size, before it is read.
fn read_file(file: &Path) -> Result<(String, Vec<u8>)> {
    let name = file
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
    let reading = || format!("reading {}", file.display());
    let metadata = std::fs::metadata(file).with_context(reading)?;
    regular(file, &metadata)?;
    within_limit(&name, metadata.len())?;
    let opened = opened(file)?;
    // Read no more than one byte past the limit: one that grew since is
    // refused without being read whole.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(
            opened,
            river_pilot_core::session::ATTACHMENT_LIMIT as u64 + 1,
        ),
        &mut bytes,
    )
    .with_context(reading)?;
    within_limit(&name, bytes.len() as u64)?;
    Ok((name, bytes))
}

/// `file` opened to read, if it is still a file, as when it was pasted: a
/// pipe would never end. It is opened without waiting, so a pipe swapped
/// in since it was last looked at cannot hold the open itself until
/// something writes to it; what was opened is then checked. A regular
/// file reads the same either way.
pub(super) fn opened(file: &Path) -> Result<std::fs::File> {
    let reading = || format!("reading {}", file.display());
    #[cfg(unix)]
    let opened = std::fs::File::from(
        rustix::fs::open(
            file,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(std::io::Error::from)
        .with_context(reading)?,
    );
    #[cfg(windows)]
    let opened = {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};
        // Open attributes-only first (`access_mode(0)`) so a pasted Named Pipe
        // or console device (`CON`) cannot block or connect before we confirm
        // `FILE_TYPE_DISK`.
        use std::os::windows::fs::OpenOptionsExt as _;
        let probe = std::fs::OpenOptions::new()
            .access_mode(0)
            .open(file)
            .with_context(reading)?;
        // SAFETY: querying the file type of a freshly opened handle.
        if unsafe { GetFileType(probe.as_raw_handle() as _) } != FILE_TYPE_DISK {
            anyhow::bail!("{} is not a regular disk file", file.display());
        }
        drop(probe);
        let opened = std::fs::File::open(file).with_context(reading)?;
        if unsafe { GetFileType(opened.as_raw_handle() as _) } != FILE_TYPE_DISK {
            anyhow::bail!("{} is not a regular disk file", file.display());
        }
        opened
    };
    #[cfg(not(any(unix, windows)))]
    let opened = std::fs::File::open(file).with_context(reading)?;
    regular(file, &opened.metadata().with_context(reading)?)?;
    Ok(opened)
}

/// Refuses `file` unless `metadata` is a regular file's.
fn regular(file: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    if metadata.is_file() {
        Ok(())
    } else {
        Err(anyhow::anyhow!("{} is not a file", file.display()))
    }
}

/// Refuses what is larger than an attachment can be: the daemon's own
/// limit (`ATTACHMENT_LIMIT`), checked here before a file is read or a
/// picture is sent.
fn within_limit(what: &str, size: u64) -> Result<()> {
    if size > river_pilot_core::session::ATTACHMENT_LIMIT as u64 {
        anyhow::bail!("{what} is larger than the 20 MiB an attachment can be");
    }
    Ok(())
}

/// The `Keep` for the picture a Ctrl-V read: the clipboard is read as
/// the key is pressed (`Pasting`), so what is kept is what was there
/// then. A picture that could not be read, or is larger than an
/// attachment can be, comes back as what to tell the screen.
pub(super) fn picked(attach: Command, read: Result<Vec<u8>>) -> Result<Command, Vec<Update>> {
    let Command::Attach {
        thread,
        starts,
        draft,
        ..
    } = attach
    else {
        return Ok(attach);
    };
    let read = read.and_then(|bytes| {
        within_limit("The picture on the clipboard", bytes.len() as u64)?;
        Ok(bytes)
    });
    match read {
        Ok(bytes) => Ok(Command::Keep {
            thread,
            starts,
            draft,
            name: "pasted.png".to_owned(),
            bytes,
        }),
        Err(error) => Err(vec![
            Update::Attached {
                thread,
                draft,
                file: None,
                mark: None,
            },
            Update::Error(format!("{error:#}")),
        ]),
    }
}

/// What a cancelled read of the clipboard says.
const CANCELLED: &str = "The paste was cancelled: the clipboard did not answer";

/// The program a read of the clipboard runs now, by its process group's
/// handle, and whether the read was cancelled.
#[derive(Default)]
struct Running {
    cancelled: bool,
    group: Option<river_pilot_harness::environment::GroupSignal>,
}

/// Runs the programs of a read of the clipboard, so that cancelling the
/// read ends the one running then, through its group's handle, and starts
/// no other.
#[derive(Clone, Default)]
pub(super) struct Started(std::sync::Arc<std::sync::Mutex<Running>>);

impl Started {
    fn running(&self) -> std::sync::MutexGuard<'_, Running> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn cancelled(&self) -> bool {
        self.running().cancelled
    }

    /// Runs `program` to its end, in a process group of its own, with no
    /// time limit: unless the read was cancelled before, and for as long
    /// as it is not cancelled meanwhile.
    fn run(
        &self,
        program: &mut river_pilot_harness::environment::Grouped,
    ) -> Result<std::process::Output> {
        if self.cancelled() {
            anyhow::bail!(CANCELLED);
        }
        let shared = self.clone();
        let output = program.output_blocking_started(
            None,
            river_pilot_harness::environment::Leftovers::Kill,
            move |group| {
                let mut running = shared.running();
                if running.cancelled {
                    group.send(river_pilot_harness::environment::SIGKILL);
                } else {
                    running.group = Some(group);
                }
            },
        );
        self.running().group = None;
        Ok(output?)
    }

    /// Ends the read: kills the program it runs now, and starts no other.
    fn cancel(&self) {
        let mut running = self.running();
        running.cancelled = true;
        if let Some(group) = running.group.take() {
            group.send(river_pilot_harness::environment::SIGKILL);
        }
    }
}

/// A read of the clipboard on a thread of its own, from the key that asked
/// for it: the screen goes on meanwhile, and Esc or Ctrl-C ends a read that
/// does not come back. There is no time limit.
pub(super) struct Reading {
    done: mpsc::Receiver<Result<Vec<u8>>>,
    started: Started,
}

impl Reading {
    pub(super) fn start(read: impl FnOnce(&Started) -> Result<Vec<u8>> + Send + 'static) -> Self {
        let started = Started::default();
        let (tell, done) = mpsc::channel();
        let reading = started.clone();
        std::thread::spawn(move || {
            let _ = tell.send(read(&reading));
        });
        Self { done, started }
    }

    /// What the read gave, once it ended.
    pub(super) fn done(&self) -> Option<Result<Vec<u8>>> {
        match self.done.try_recv() {
            Ok(read) => Some(read),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(anyhow::anyhow!("the clipboard's reader ended")))
            }
        }
    }

    pub(super) fn cancel(&self) {
        self.started.cancel();
    }
}

/// A Ctrl-V whose picture is being read, and what was typed meanwhile,
/// which takes effect after it, in its order.
pub(super) struct Pasting {
    attach: Command,
    reading: Reading,
    typed: Vec<Event>,
}

impl Pasting {
    pub(super) fn new(attach: Command, reading: Reading) -> Self {
        Self {
            attach,
            reading,
            typed: Vec::new(),
        }
    }

    /// What the read gave, once it ended.
    pub(super) fn read(&self) -> Option<Result<Vec<u8>>> {
        self.reading.done()
    }

    /// Takes `event` while the picture is read. Esc or Ctrl-C cancels the
    /// read, which ends its program, tells the screen, and gives back what
    /// was typed meanwhile; any other event waits for the read. `None`
    /// while the read goes on.
    pub(super) fn event(&mut self, event: Event, app: &mut App) -> Option<Vec<Event>> {
        let cancels = matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release
            && (key.code == KeyCode::Esc
                || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))));
        if !cancels {
            self.typed.push(event);
            return None;
        }
        self.reading.cancel();
        if let Command::Attach { thread, draft, .. } = &self.attach {
            app.apply(Update::Attached {
                thread: thread.clone(),
                draft: *draft,
                file: None,
                mark: None,
            });
        }
        app.apply(Update::Error(format!("{CANCELLED}.")));
        Some(std::mem::take(&mut self.typed))
    }

    /// Ends the paste with what the read gave: the `Keep` for its picture,
    /// or nothing when it was not read, which the screen is told; and what
    /// was typed meanwhile.
    pub(super) fn end(self, read: Result<Vec<u8>>, app: &mut App) -> (Option<Command>, Vec<Event>) {
        match picked(self.attach, read) {
            Ok(keep) => (Some(keep), self.typed),
            Err(unread) => {
                unread.into_iter().for_each(|update| app.apply(update));
                (None, self.typed)
            }
        }
    }
}

/// `line` with each mark of a kept file still in it made the link River Pilot
/// reads that file by, and those files. A file whose mark was deleted
/// stays out, and one typed as a path whose mark was deleted was never
/// read.
fn linked(line: String, attached: Vec<(String, Attachment)>) -> (String, Vec<Value>) {
    let (mut message, mut files) = (line, Vec::new());
    for (mark, file) in attached {
        if let Attachment::Kept(file) = file
            && message.contains(&mark)
        {
            let link = format!(
                "[{}](<{}>)",
                link_label(&text(&file["name"])),
                text(&file["path"])
            );
            message = message.replace(&mark, &link);
            files.push(file);
        }
    }
    (message, files)
}

/// A file's name as the label of its link in a message, by the rules the
/// window writes one with (`attachmentLink` in `src/attachmentReferences.ts`;
/// keep the two in step): brackets and white space become one space each
/// run, since a label with a bracket in it is no link to what reads the
/// message.
fn link_label(name: &str) -> String {
    let shown = name
        .split(|typed: char| typed == '[' || typed == ']' || typed.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match shown.is_empty() {
        true => "file".to_owned(),
        false => shown,
    }
}

/// The media type a file's name says it has.
fn media_type(name: &str) -> &'static str {
    let extension = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// The picture on this machine's clipboard, as PNG: read with the
/// system's own tools, since a terminal passes on text alone.
fn clipboard_image() -> Result<Vec<u8>> {
    read_clipboard(&Started::default())
}

/// The picture on this machine's clipboard, as PNG: read with `osascript`
/// on a Mac and with `wl-paste`, then `xclip`, elsewhere, each run through
/// `started`.
fn read_clipboard(started: &Started) -> Result<Vec<u8>> {
    use river_pilot_harness::environment::Grouped as Program;
    let none = "The clipboard holds no picture";
    if cfg!(target_os = "macos") {
        let file =
            std::env::temp_dir().join(format!("river-pilot-paste-{}.png", uuid::Uuid::new_v4()));
        // The path is an argument, never part of the script. `picture`
        // and `target` are AppleScript's own words, so neither is a name.
        let wrote = started.run(
            Program::new("osascript")
                .args([
                    "-e", "on run arguments",
                    "-e", "set clip to (the clipboard as «class PNGf»)",
                    "-e", "set handle to open for access POSIX file (item 1 of arguments) with write permission",
                    "-e", "write clip to handle",
                    "-e", "close access handle",
                    "-e", "end run",
                ])
                .arg(&file),
        );
        // Read and removed before anything else is looked at, so no way
        // out of here leaves the file behind.
        let bytes = std::fs::read(&file);
        let _ = std::fs::remove_file(&file);
        let wrote = wrote.context("running osascript")?;
        return match bytes {
            Ok(bytes) if wrote.status.success() && !bytes.is_empty() => Ok(bytes),
            _ => anyhow::bail!(none),
        };
    }
    // Wayland's clipboard, then X's.
    let programs: [(&str, &[&str]); 2] = [
        ("wl-paste", &["--type", "image/png"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ];
    first_output(started, &programs)?.context(none)
}

/// What the first of `programs` that gives something prints, each run in
/// turn through `started`; `None` when none does. A read cancelled while
/// one runs starts no other.
pub(super) fn first_output(
    started: &Started,
    programs: &[(&str, &[&str])],
) -> Result<Option<Vec<u8>>> {
    for (program, arguments) in programs {
        match started.run(river_pilot_harness::environment::Grouped::new(program).args(*arguments))
        {
            Ok(read) if read.status.success() && !read.stdout.is_empty() => {
                return Ok(Some(read.stdout));
            }
            _ if started.cancelled() => anyhow::bail!(CANCELLED),
            _ => {}
        }
    }
    Ok(None)
}

/// How many of `items`, from the first, are settled: up to the first one
/// that still runs or still waits for an answer, which is read again
/// until it does not, as its text or its answer changes it in place.
fn settled(items: &[Value]) -> usize {
    items
        .iter()
        .position(|item| matches!(item["state"].as_str(), Some("running" | "pending")))
        .unwrap_or(items.len())
}

/// A thread's model without its vendor, its effort, and the tokens its
/// context holds of its window, as far as each is known: `Kimi-K3.1-Pro ·
/// high · 39.5k/1M`.
fn stats(thread: &Value) -> String {
    let model = text(&thread["model"]);
    let model = model.rsplit('/').next().unwrap_or_default().to_owned();
    let usage = &thread["usage"];
    let tokens = match (usage["used"].as_u64(), usage["window"].as_u64()) {
        (Some(used), Some(window)) if window > 0 => {
            format!("{}/{}", compact(used), compact(window))
        }
        (Some(used), _) => compact(used),
        (None, _) => String::new(),
    };
    [model, text(&thread["effort"]), tokens]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A count in at most four digits: `950`, `39.5k`, `780k`, `1M`, `1.2M`.
pub(super) fn compact(count: u64) -> String {
    let (scaled, unit) = match count {
        0..1_000 => return count.to_string(),
        1_000..1_000_000 => (count as f64 / 1e3, "k"),
        _ => (count as f64 / 1e6, "M"),
    };
    // One decimal below a hundred, none when it is zero.
    let digits = if scaled < 99.95 {
        format!("{scaled:.1}")
    } else {
        format!("{scaled:.0}")
    };
    format!("{}{unit}", digits.trim_end_matches(".0"))
}

/// `text` as lines at most `width` columns wide, broken at spaces where a
/// line has one and inside a word where it has none.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let (mut line, mut used) = (String::new(), 0);
        for word in paragraph.split_inclusive(' ') {
            let wide: usize = word
                .trim_end()
                .chars()
                .filter_map(UnicodeWidthChar::width)
                .sum();
            if used > 0 && used + wide > width {
                lines.push(std::mem::take(&mut line).trim_end().to_owned());
                used = 0;
            }
            for letter in word.chars() {
                let wide = letter.width().unwrap_or(0);
                if used + wide > width && !letter.is_whitespace() {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push(letter);
                used += wide;
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines
}

/// Puts the terminal back as the chat found it when dropped: on the way
/// out, and on a panic, which skips everything after the loop. Ratatui's
/// own panic hook leaves the alternate screen and raw mode, but not the
/// bracketed paste the chat turned on.
pub(super) struct Restore<W: std::io::Write> {
    pub(super) out: W,
    /// Whether to leave the alternate screen and raw mode too: only for
    /// the real terminal, not a test's writer.
    pub(super) screen: bool,
}

impl<W: std::io::Write> Drop for Restore<W> {
    fn drop(&mut self) {
        let _ = crossterm::execute!(self.out, event::DisableBracketedPaste);
        // On a panic ratatui's hook has restored the terminal already, and
        // leaving the alternate screen again would move the cursor back
        // above the panic's message.
        if self.screen && !std::thread::panicking() {
            ratatui::restore();
        }
    }
}

/// Applies every update the worker has sent. The worker only ends once the
/// screen is gone, so its end while the screen still runs (a panic in it)
/// is an error that leaves the chat, not a screen that stops changing.
pub(super) fn take_news(news: &mpsc::Receiver<Update>, app: &mut App) -> Result<()> {
    loop {
        match news.try_recv() {
            Ok(update) => app.apply(update),
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!("the chat's worker ended")
            }
        }
    }
}

/// Runs the chat on the whole terminal until the user leaves: on `thread`,
/// or on one `place` describes that the first message starts.
pub(super) fn run(
    mut river_pilot: RiverPilot,
    thread: Option<String>,
    place: Place,
    aliases: Aliases,
) -> Result<u8> {
    let thread = match thread {
        Some(named) => river_pilot.named(&named)?,
        None => String::new(),
    };
    let (commands, received) = mpsc::channel();
    let (updates, news) = mpsc::channel();
    // A new thread asks for its model unless the command named one.
    let ask = place.model.is_none();
    let worker = Worker::new(river_pilot, place, updates);
    std::thread::spawn(move || worker.run(received));
    let mut app = App::new(thread.clone(), ask);
    app.use_aliases(aliases);
    let _ = commands.send(Command::Select(thread));
    let mut terminal = ratatui::init();
    let _ = crossterm::execute!(std::io::stdout(), event::EnableBracketedPaste);
    let _restore = Restore {
        out: std::io::stdout(),
        screen: true,
    };
    let shown = (|| -> Result<()> {
        let send = |command: Command| {
            commands
                .send(command)
                .ok()
                .context("the chat's worker ended")
        };
        let started = Instant::now();
        // The picture a Ctrl-V reads, while it is read, and the events to
        // take before the terminal's: those typed while one was read.
        let mut pasting: Option<Pasting> = None;
        let mut typed = std::collections::VecDeque::new();
        while !app.quit {
            take_news(&news, &mut app)?;
            if let Some(read) = pasting.as_ref().and_then(Pasting::read) {
                let ended = pasting.take().context("a paste being read")?;
                let (keep, meanwhile) = ended.end(read, &mut app);
                meanwhile
                    .into_iter()
                    .rev()
                    .for_each(|event| typed.push_front(event));
                if let Some(keep) = keep {
                    send(keep)?;
                }
            }
            // A message whose files typed as paths are all kept goes.
            if let Some(message) = app.sending() {
                send(message)?;
            }
            app.reading = pasting.is_some();
            app.spin = (started.elapsed().as_millis() / TICK.as_millis()) as usize;
            terminal.draw(|frame| app.draw(frame))?;
            let event = match typed.pop_front() {
                Some(event) => event,
                None if event::poll(FRAME)? => event::read()?,
                None => continue,
            };
            if let Some(paste) = &mut pasting {
                if let Some(meanwhile) = paste.event(event, &mut app) {
                    pasting = None;
                    meanwhile
                        .into_iter()
                        .rev()
                        .for_each(|event| typed.push_front(event));
                }
                continue;
            }
            let command = match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
                Event::Paste(pasted) => app.paste(&pasted),
                _ => None,
            };
            match command {
                // The picture is read here, from the key: the worker may
                // be busy, and the clipboard may hold another by then. A
                // clipboard that does not answer is waited for until Esc.
                Some(attach @ Command::Attach { file: None, .. }) => {
                    pasting = Some(Pasting::new(attach, Reading::start(read_clipboard)));
                }
                Some(command) => send(command)?,
                None => {}
            }
        }
        Ok(())
    })();
    shown.map(|()| 0)
}
