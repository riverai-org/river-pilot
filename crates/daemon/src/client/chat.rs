//! `river-pilot chat`: one thread as a conversation in a terminal. Each line
//! typed is a message, sent as the window's Enter sends it: it starts a
//! turn on an idle thread and joins a running one. While the thread works,
//! its reasoning and tool calls print as the daemon records them and its
//! reply as it is written, and a question or an approval that holds it is
//! asked here. It also says when another thread starts, and when one it
//! reports on changes state, and prints the work of the threads it watches.
//! The chat polls: a `river-pilot` connection carries calls, not events.

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Write},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::{Conn, Place, RiverPilot, alias::Aliases, item_text, questions_of, text};

/// What a typed line is: a message, unless it is one of the chat's own
/// commands.
enum Typed<'a> {
    Nothing,
    /// `/stop`: stop the running turn.
    Stop,
    /// `/threads`: list the live threads.
    Threads,
    /// `/thread <name>`: talk with that thread instead.
    Thread(&'a str),
    /// `/watch <name>`: print that thread's work here too.
    Watch(&'a str),
    /// `/unwatch <name>`: stop printing it.
    Unwatch(&'a str),
    /// `/help`: list these.
    Help,
    /// `/alias` and `/unalias`, as typed: the user's own short lines.
    Alias(&'a str),
    /// `/exit`: leave.
    Exit,
    Message(&'a str),
}

const HELP: &str = "Each line is a message to the thread. The chat's own lines:
  /stop              stop the running turn
  /threads           list the threads, each under the thread it works for
  /thread <thread>   talk with another thread; this one keeps working
  /watch <thread>    print another thread's tool calls and replies here too
  /unwatch <thread>  stop printing them
  /exit              leave; the threads keep working
  /c                 send the message check
  /alias <name> <message>  make /<name> send that message; /alias lists them
  /unalias <name>    make /<name> a message of its own again
  (an empty line)    show what is new
A <thread> is an id, the start of one, or a title. Ctrl-D leaves after the reply, Ctrl-C at once.";

fn typed(line: &str) -> Typed<'_> {
    match line.trim() {
        "" => Typed::Nothing,
        "/stop" => Typed::Stop,
        "/threads" => Typed::Threads,
        "/help" => Typed::Help,
        "/exit" => Typed::Exit,
        line => {
            let named = |command: &str| Some(line.strip_prefix(command)?.trim());
            let first = line.split_whitespace().next();
            if matches!(first, Some("/alias" | "/unalias")) {
                Typed::Alias(line)
            } else if let Some(name) = named("/thread ") {
                Typed::Thread(name)
            } else if let Some(name) = named("/watch ") {
                Typed::Watch(name)
            } else if let Some(name) = named("/unwatch ") {
                Typed::Unwatch(name)
            } else {
                Typed::Message(line)
            }
        }
    }
}

/// How long the chat waits before it looks at a working thread again: at
/// first and after anything new, and at most, so a reply is written out as
/// it comes and a quiet thread is asked twice a second.
const POLL: Duration = Duration::from_millis(100);
const POLL_MAX: Duration = Duration::from_millis(500);

/// How often the chat looks at its thread while it waits for a line, and at
/// the other threads.
pub(super) const LOOK: Duration = Duration::from_secs(1);

/// How long a settled request's reply is waited for in the transcript
/// before it is printed from the request itself.
const SETTLE: Duration = Duration::from_secs(3);

/// What the chat last said of a thread it reports on, and whether that
/// thread was working then.
pub(super) type Said = (String, bool);

/// Lines the user typed, read aside so a working thread is followed and
/// typed to at once. Closed at the end of input.
type Lines = mpsc::Receiver<String>;

/// What a line typed where an answer is asked was.
enum Aside {
    /// The answer.
    Answer,
    /// A command that was obeyed: the answer is asked for again.
    Again,
    /// A command that ends the asking.
    Done(Next),
}

/// Whether the chat goes on, or the input ended.
#[derive(PartialEq)]
enum Next {
    Continue,
    Leave,
}

struct Chat<'a, W> {
    river_pilot: &'a mut RiverPilot,
    out: &'a mut W,
    lines: Lines,
    /// How the thread a first message starts is made.
    place: &'a Place,
    /// The user's own short lines, which the reading of lines shares.
    aliases: Arc<Mutex<Aliases>>,
    /// The thread talked with; empty until one is named or started.
    thread: String,
    /// The last transcript item printed whole.
    seen: i64,
    /// The reply being written, and how much of it is printed: its id and
    /// that text.
    writing: Option<(String, String)>,
    /// Whether the prompt is the last thing printed, so what prints next
    /// starts its line over.
    at_prompt: bool,
    /// The whole replies printed since the last message was sent, and
    /// the items of the replies printed, or shown as the thread was
    /// opened, since the chat is on this thread; with those printed
    /// before it last left this thread (`printed_left`).
    replies: Vec<String>,
    shown: HashSet<String>,
    /// The items of replies printed from their settled request, ahead of
    /// this host's copy of the transcript: they print nothing when they
    /// come.
    ahead: HashSet<String>,
    /// Replies printed from their settled request, ahead of this host's
    /// copy of the transcript, each with its thread: their items print
    /// nothing when they come.
    early: Vec<(String, String)>,
    /// The question or approval the user turned down with `/stop`, which
    /// is not asked again.
    passed: String,
    /// Whether the daemon is from before the `waiting` call, so what waits
    /// is read from the sidebar.
    listed_only: bool,
    /// Every thread seen in the sidebar; `Some` for one the chat reports
    /// on: one that started since, does work the thread talked with handed
    /// out, or was talked with before.
    known: HashMap<String, Option<Said>>,
    /// Of each thread talked with, its requests to other threads that
    /// were seen settled: one that settles is said once. Those settled
    /// before the chat opened the thread are not news, so they are read
    /// as it opens it, before it takes a message; and they are kept while
    /// another thread is talked with, so one that settles meanwhile is
    /// said when the chat is back.
    settled: HashMap<String, HashSet<String>>,
    /// Which thread started each thread, as far as asked.
    origins: Origins,
    /// The threads whose work prints here too, and the last item of each
    /// that did.
    watched: Vec<(String, i64)>,
    /// When the other threads were last looked at.
    looked: Instant,
    /// The request each thread was left with before it settled, which is
    /// followed again once the chat talks with that thread again; and the
    /// last item of each thread the chat had printed when it left it.
    unsettled: HashMap<String, String>,
    left: HashMap<String, i64>,
    /// What the chat had printed of the replies of each thread it left, by
    /// words and by item (`replies`, `shown`): a reply printed before it
    /// left is not owed again when it is back and the request it followed
    /// there settles.
    printed_left: HashMap<String, (Vec<String>, HashSet<String>)>,
}

/// Runs the chat on `thread`, or on a thread `place` describes, created by
/// the first message; until `input` ends.
pub(super) fn chat(
    river_pilot: &mut RiverPilot,
    thread: Option<String>,
    place: &Place,
    aliases: Aliases,
    input: impl BufRead + Send + 'static,
    out: &mut impl Write,
) -> Result<u8> {
    let mut aliases = aliases;
    if let Some(trouble) = aliases.trouble() {
        writeln!(out, "river_pilot: {trouble}")?;
    }
    let aliases = Arc::new(Mutex::new(aliases));
    let (entered, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in input.lines().map_while(Result::ok) {
            if entered.send(line).is_err() {
                break;
            }
        }
    });
    writeln!(
        out,
        "Each line is a message; /help lists the chat's own lines. Ctrl-D leaves after the reply."
    )?;
    let mut chat = Chat {
        river_pilot,
        out,
        lines,
        place,
        aliases,
        thread: String::new(),
        seen: 0,
        writing: None,
        at_prompt: false,
        replies: Vec::new(),
        shown: HashSet::new(),
        ahead: HashSet::new(),
        early: Vec::new(),
        passed: String::new(),
        listed_only: false,
        known: HashMap::new(),
        settled: HashMap::new(),
        origins: Origins::new(),
        watched: Vec::new(),
        looked: Instant::now(),
        unsettled: HashMap::new(),
        left: HashMap::new(),
        printed_left: HashMap::new(),
    };
    if let Some(thread) = thread {
        chat.thread = chat.river_pilot.named(&thread)?;
        chat.open()?;
    }
    chat.survey("")?;
    while let Some(line) = chat.idle()? {
        let next = match typed(&line) {
            Typed::Help => Ok(writeln!(chat.out, "{HELP}").map(|()| Next::Continue)?),
            Typed::Alias(asked) => chat.alias(asked).map(|()| Next::Continue),
            Typed::Threads => chat.threads().map(|()| Next::Continue),
            Typed::Thread(name) => chat.change(name).and_then(|_| chat.resume()),
            Typed::Watch(name) => chat.watch(name).map(|()| Next::Continue),
            Typed::Unwatch(name) => chat.unwatch(name).map(|()| Next::Continue),
            Typed::Message(message) => {
                let message = chat.meant(message);
                chat.send(&message)
            }
            Typed::Nothing => chat.look().map(|()| Next::Continue),
            // No thread yet: nothing to stop.
            Typed::Stop if chat.thread.is_empty() => Ok(Next::Continue),
            Typed::Stop => chat.stop().map(|()| Next::Continue),
            Typed::Exit => Ok(Next::Leave),
        }?;
        if next == Next::Leave {
            break;
        }
    }
    Ok(0)
}

impl<W: Write> Chat<'_, W> {
    fn conn(&mut self) -> Result<&mut Conn> {
        self.river_pilot.thread(&self.thread)
    }

    /// Asks with `prompt` and returns the line typed, without its line
    /// ending; `None` at the end of input.
    fn prompt(&mut self, prompt: &str) -> Result<Option<String>> {
        write!(self.out, "{prompt}")?;
        self.out.flush()?;
        Ok(self.lines.recv().ok().map(|line| line.trim().to_owned()))
    }

    /// Starts a line over when the prompt is on it, before something
    /// prints there.
    fn begin(&mut self) -> Result<()> {
        if std::mem::take(&mut self.at_prompt) {
            write!(self.out, "\r")?;
        }
        Ok(())
    }

    /// Prints what is new: in the thread talked with, and of the others.
    fn look(&mut self) -> Result<()> {
        if !self.thread.is_empty() {
            self.news()?;
        }
        self.tell_others()
    }

    /// Prints what is new of the other threads, between replies and never
    /// inside one that is being written: its text would be cut in two.
    /// What is held back prints once that reply is whole.
    fn tell_others(&mut self) -> Result<()> {
        if self.writing.is_some() {
            return Ok(());
        }
        let lines = self.others()?;
        if !lines.is_empty() {
            self.begin()?;
        }
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        Ok(())
    }

    /// Asks for the next line. While it waits, it looks once a `LOOK`. In
    /// the thread talked with, work another client started prints as it
    /// does after a message from here, and a question or an approval that
    /// holds the thread is asked. What is new of the other threads prints
    /// too.
    fn idle(&mut self) -> Result<Option<String>> {
        loop {
            if !self.at_prompt && self.writing.is_none() {
                write!(self.out, "> ")?;
                self.out.flush()?;
                self.at_prompt = true;
            }
            match self.lines.recv_timeout(LOOK) {
                Ok(line) => {
                    self.at_prompt = false;
                    return Ok(Some(line));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            // The other threads, whether or not one of them was at work:
            // one may have started, or started to work, since.
            self.tell_others()?;
            if self.thread.is_empty() {
                continue;
            }
            self.news()?;
            let asked = self.thread.clone();
            if self.held()? == Next::Leave {
                return Ok(None);
            }
            // `/thread` typed where it asked: a turn the thread changed
            // to was left with is followed again.
            if self.thread != asked && self.resume()? == Next::Leave {
                return Ok(None);
            }
        }
    }

    /// Asks the first question or approval that waits in the thread talked
    /// with, or in work it handed out, as a request's status names it
    /// while a message from here is answered.
    fn held(&mut self) -> Result<Next> {
        if !self.listed_only {
            let thread = self.thread.clone();
            let asked = self
                .conn()?
                .backend_if_known("waiting", json!({"threadId": thread}))?;
            match asked {
                // The daemon follows the work the thread handed out, to
                // its children and to the threads its requests went to,
                // and has an approval's whole text.
                Some(waiting) => {
                    if self.waits(&waiting["question"]) {
                        return self.answer(&waiting["question"], &thread);
                    }
                    if self.waits(&waiting["approval"]) {
                        return self.approve(&waiting["approval"], &thread, true);
                    }
                    return Ok(Next::Continue);
                }
                // A daemon from before that call: the sidebar has what
                // waits in the thread and in the threads under it, but not
                // in a thread a request went to that is no child. That is
                // said, once, rather than left out in silence. A daemon
                // that did not answer is not taken for one: that is an
                // error, and the call is made again at the next look.
                None => {
                    self.listed_only = true;
                    self.begin()?;
                    writeln!(
                        self.out,
                        "This River Pilot is older than this chat: a question or an approval in a thread that got a request from this one shows only while a message from here is answered. Update River Pilot to see it at the prompt too."
                    )?;
                }
            }
        }
        let sidebar = self.river_pilot.sidebar(json!({}))?;
        let threads = sidebar["threads"].as_array().cloned().unwrap_or_default();
        let holds = threads.iter().filter(|thread| {
            thread["id"] == self.thread.as_str() || works_for(&threads, thread, &self.thread)
        });
        for thread in holds {
            let holder = text(&thread["id"]);
            if self.waits(&thread["pendingQuestion"]) {
                return self.answer(&thread["pendingQuestion"], &holder);
            }
            let excerpt = &thread["pendingApproval"];
            if self.waits(excerpt) {
                // The sidebar has only the start of an approval's text,
                // which may leave out what a command would do: the whole
                // of it is read before it can be allowed.
                let whole = approval_of(
                    self.river_pilot.thread(&holder)?,
                    &holder,
                    &text(&excerpt["id"]),
                )?;
                return match whole {
                    Some(approval) => self.approve(&approval, &holder, true),
                    None => self.approve(excerpt, &holder, false),
                };
            }
        }
        Ok(Next::Continue)
    }

    /// Whether `hold`, a question or an approval, is there to ask: one the
    /// user turned down with `/stop` is not asked again.
    fn waits(&self, hold: &Value) -> bool {
        !hold.is_null() && hold["id"] != self.passed.as_str()
    }

    /// The live threads, each with the thread that started it as its
    /// parent when it has none; at most `most` threads are asked where
    /// they came from.
    fn listed(&mut self, most: usize) -> Result<Vec<Value>> {
        let mut sidebar = self.river_pilot.sidebar(json!({}))?;
        let mut threads = match sidebar["threads"].take() {
            Value::Array(threads) => threads,
            _ => Vec::new(),
        };
        adopt(self.river_pilot, &mut threads, &mut self.origins, most);
        Ok(threads)
    }

    /// Notes every thread there is without a word, and takes up reporting
    /// on those that do work the thread talked with handed out, and on
    /// `left`, the thread talked with before.
    fn survey(&mut self, left: &str) -> Result<()> {
        // Only as the chat begins is every thread there nothing new. One
        // found at a later survey, when the chat changes thread, started
        // since: it is left unknown, for the next look to say so.
        let first = self.known.is_empty();
        let threads = self.listed(ADOPT)?;
        for thread in &threads {
            let id = text(&thread["id"]);
            let reports = works_for(&threads, thread, &self.thread);
            // The thread left may have started to work since it was last
            // looked at: its state is read again.
            let known = self.known.get(&id);
            if id == left || (reports && (first || matches!(known, Some(None)))) {
                self.known.insert(id, Some(state_of(thread)));
            } else if first {
                self.known.entry(id).or_insert(None);
            }
        }
        Ok(())
    }

    /// What is new of the other threads, a line each: a thread that
    /// started, a thread the chat reports on that changed state, and the
    /// finished work of each watched thread.
    fn others(&mut self) -> Result<Vec<String>> {
        self.looked = Instant::now();
        let mut lines = Vec::new();
        let threads = self.listed(ADOPT)?;
        // The threads a request of the thread talked with went to, which
        // are no children of it: the daemon names them with what waits. A
        // daemon from before that names none.
        let mut callees: Vec<Value> = Vec::new();
        if !self.thread.is_empty() && !self.listed_only {
            let thread = self.thread.clone();
            match self.conn()?.backend("waiting", json!({"threadId": thread})) {
                Ok(mut waiting) => {
                    if let Value::Array(named) = waiting["threads"].take() {
                        callees = named;
                    }
                    // A request that settled since the last look, in a
                    // thread the chat does not report on: its work began
                    // and ended between two looks, or while a reply was
                    // written, so its end is said from the request.
                    let first = !self.settled.contains_key(&thread);
                    for request in waiting["requests"].as_array().into_iter().flatten() {
                        let (id, callee) = (text(&request["id"]), text(&request["thread"]));
                        let news = request["state"] == "completed"
                            && self.settled.entry(thread.clone()).or_default().insert(id);
                        let unreported = !matches!(self.known.get(&callee), Some(Some(_)));
                        let listed = threads
                            .iter()
                            .find(|listed| listed["id"] == callee.as_str());
                        if let (true, false, true, Some(listed)) = (news, first, unreported, listed)
                        {
                            let said = match request["outcome"].as_str() {
                                Some("replied") => "answered a request".to_owned(),
                                Some(outcome) => format!("ended a request: {outcome}"),
                                None => "ended a request".to_owned(),
                            };
                            lines.push(format!(
                                "  + thread {} {said}: {}",
                                short(&callee),
                                text(&listed["title"])
                            ));
                        }
                    }
                }
                Err(error) if error.is::<super::Unavailable>() => {}
                Err(error) => return Err(error),
            }
        }
        for thread in &threads {
            let id = text(&thread["id"]);
            if id == self.thread {
                continue;
            }
            let (state, busy) = state_of(thread);
            let (label, title) = (short(&id), text(&thread["title"]));
            match self.known.get(&id) {
                None => lines.push(format!(
                    "  + thread {label} started ({}): {title}",
                    model_of(thread)
                )),
                Some(Some((said, _))) if *said != state => {
                    lines.push(format!("  + thread {label} {state}: {title}"));
                }
                Some(Some(_)) => {}
                // Not reported on so far. It is from here on once it does
                // work the thread talked with handed out: where a thread
                // came from is asked a few threads a look, and a thread
                // can be handed to another later.
                Some(None)
                    if works_for(&threads, thread, &self.thread)
                        || callees.iter().any(|callee| *callee == id.as_str()) => {}
                Some(None) => continue,
            }
            self.known.insert(id, Some((state, busy)));
        }
        for index in 0..self.watched.len() {
            let (thread, seen) = self.watched[index].clone();
            let label = short(&thread);
            let read = self
                .river_pilot
                .thread(&thread)
                .and_then(|conn| items_after(conn, &thread, seen));
            let items = match read {
                Ok(items) => finished(items),
                // Its target may be gone while the chat's own is well: it
                // is watched no longer, and the chat goes on.
                Err(error) => {
                    lines.push(format!("  [{label}] no longer watched: {error:#}"));
                    self.watched[index].0.clear();
                    continue;
                }
            };
            for item in &items {
                let body = text(&item["text"]);
                match item["kind"].as_str() {
                    Some("assistant" | "error") => lines.extend(
                        body.lines()
                            .filter(|line| !line.trim().is_empty())
                            .map(|line| format!("  [{label}] {line}")),
                    ),
                    Some("tool") => lines.push(format!("  [{label}] · {}", first_line(&body))),
                    _ => {}
                }
            }
            if let Some(last) = items.last() {
                self.watched[index].1 = seq(last);
            }
        }
        self.watched.retain(|(thread, _)| !thread.is_empty());
        Ok(lines)
    }

    /// Prints the work of the thread `name` names here too, from now on.
    /// A name that fits no thread says why.
    fn watch(&mut self, name: &str) -> Result<()> {
        let found = self.river_pilot.named(name).and_then(|thread| {
            ensure!(thread != self.thread, "This chat already talks with it");
            let page = self
                .river_pilot
                .thread(&thread)?
                .call(json!({"request": "transcript_page", "threadId": thread}))?;
            let items = finished(page["items"].as_array().cloned().unwrap_or_default());
            Ok((thread, items.last().map_or(0, seq)))
        });
        match found {
            Ok((thread, seen)) => {
                let label = short(&thread);
                writeln!(
                    self.out,
                    "Watching thread {label}; /unwatch {label} ends it."
                )?;
                self.watched.retain(|(watched, _)| *watched != thread);
                self.watched.push((thread, seen));
            }
            Err(error) => writeln!(self.out, "{error:#}")?,
        }
        Ok(())
    }

    /// Stops printing the work of the thread `name` names: a watched
    /// thread's id or its start, which still names a thread that retired,
    /// or a title.
    fn unwatch(&mut self, name: &str) -> Result<()> {
        let before = self.watched.len();
        self.watched.retain(|(thread, _)| !thread.starts_with(name));
        if self.watched.len() == before {
            match self.river_pilot.named(name) {
                Ok(named) => self.watched.retain(|(thread, _)| *thread != named),
                Err(error) => writeln!(self.out, "{error:#}")?,
            }
        }
        Ok(())
    }

    /// Prints the live threads, each under the thread that started it or
    /// that it works for, with the one talked with marked `*` and the
    /// watched ones `+`.
    fn threads(&mut self) -> Result<()> {
        let threads = self.listed(usize::MAX)?;
        for (depth, thread) in tree(&threads) {
            let id = text(&thread["id"]);
            let mark = if id == self.thread {
                "*"
            } else if self.watched.iter().any(|(watched, _)| *watched == id) {
                "+"
            } else {
                " "
            };
            writeln!(
                self.out,
                "{mark} {id}  {:<12} {:<28} {}{}",
                text(&thread["status"]),
                model_of(thread),
                under(depth),
                text(&thread["title"]),
            )?;
        }
        Ok(())
    }

    /// Talks with the thread `name` names from here on, and shows where it
    /// is; the one left keeps working. A name that fits no thread, or a
    /// thread that cannot be read, changes nothing and says why. Returns
    /// whether it changed.
    fn change(&mut self, name: &str) -> Result<bool> {
        if self.writing.is_some() {
            writeln!(self.out)?;
        }
        let from = (
            std::mem::take(&mut self.thread),
            std::mem::take(&mut self.seen),
            self.writing.take(),
        );
        // Where the chat was in the thread it leaves, and what it printed
        // of its replies there, for when it is back.
        self.left.insert(from.0.clone(), from.1);
        self.printed_left
            .insert(from.0.clone(), (self.replies.clone(), self.shown.clone()));
        let opened = self.river_pilot.named(name).and_then(|thread| {
            self.thread = thread;
            self.open()
        });
        match &opened {
            Ok(()) => {
                let thread = self.thread.clone();
                self.watched.retain(|(watched, _)| *watched != thread);
                // Another thread may be on another daemon, which may know
                // the `waiting` call when the one left did not.
                self.listed_only = false;
                self.survey(&from.0)?;
            }
            Err(error) => {
                writeln!(self.out, "{error:#}")?;
                (self.thread, self.seen, self.writing) = from;
            }
        }
        Ok(opened.is_ok())
    }

    /// Prints the thread's title and its latest messages.
    /// Notes the requests of the thread talked with that are settled now,
    /// the first time the chat opens that thread: they are its history,
    /// and what settles from here on is news. A daemon from before the
    /// call names none.
    fn settled_so_far(&mut self) -> Result<()> {
        let thread = self.thread.clone();
        if self.settled.contains_key(&thread) {
            return Ok(());
        }
        let waiting = match self.conn()?.backend("waiting", json!({"threadId": thread})) {
            Ok(waiting) => waiting,
            Err(error) if error.is::<super::Unavailable>() => Value::Null,
            Err(error) => return Err(error),
        };
        let seen = waiting["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|request| request["state"] == "completed")
            .map(|request| text(&request["id"]))
            .collect();
        self.settled.insert(thread, seen);
        Ok(())
    }

    fn open(&mut self) -> Result<()> {
        let entry = self.river_pilot.entry(&self.thread).unwrap_or(Value::Null);
        if !entry.is_null() {
            writeln!(
                self.out,
                "{}  ({}, {}, {})",
                text(&entry["title"]),
                text(&entry["status"]),
                text(&entry["hostName"]),
                model_of(&entry)
            )?;
        }
        let thread = self.thread.clone();
        self.settled_so_far()?;
        let page = self
            .conn()?
            .call(json!({"request": "transcript_page", "threadId": thread}))?;
        let items = finished(page["items"].as_array().cloned().unwrap_or_default());
        self.seen = items.last().map_or(0, seq);
        // Opening moves past the thread's history, whatever of it the
        // chat had printed from a request by its words alone: the next
        // reply with the same words is another one.
        let thread = self.thread.clone();
        self.early.retain(|(of, _)| *of != thread);
        let messages: Vec<&Value> = items
            .iter()
            .filter(|item| {
                matches!(
                    item["kind"].as_str(),
                    Some("user" | "assistant" | "question" | "error")
                )
            })
            .collect();
        // The messages shown, and of those the replies: only these count
        // as printed, for a request followed again after the chat was
        // away, with those printed before it left (below). A reply further
        // back than what is shown is still owed.
        let shown = &messages[messages.len().saturating_sub(10)..];
        let replies = || shown.iter().filter(|item| item["kind"] == "assistant");
        self.shown = replies().map(|item| text(&item["id"])).collect();
        // A daemon that names no item for a request's reply leaves only
        // its words: of the replies shown, those that came since the chat
        // left this thread may be the request's; the older ones are not.
        let left = self.left.get(&thread).copied().unwrap_or(i64::MAX);
        self.replies = replies()
            .filter(|item| seq(item) > left)
            .map(|item| text(&item["text"]))
            .collect();
        // What the chat printed before it left counts as printed, as it
        // would had the chat stayed. Only a request it follows reads it
        // (`settle`), and a message sent from here clears it.
        if let Some((words, items)) = self.printed_left.remove(&thread) {
            self.replies.extend(words);
            self.shown.extend(items);
        }
        for item in shown {
            writeln!(
                self.out,
                "\n[{}] {}\n{}",
                text(&item["kind"]),
                text(&item["at"]),
                item_text(item)
            )?;
        }
        Ok(())
    }

    /// Prints what the thread did since the last look, and returns
    /// whether there was anything: each finished item, and a reply as far
    /// as it is written. An item behind an unfinished one waits for it.
    fn news(&mut self) -> Result<bool> {
        let (thread, seen) = (self.thread.clone(), self.seen);
        let mut any = false;
        for item in items_after(self.conn()?, &thread, seen)? {
            let running = item["state"] == "running";
            let body = text(&item["text"]);
            match item["kind"].as_str() {
                Some("assistant") => any |= self.write_reply(&text(&item["id"]), &body, running)?,
                _ if running => break,
                // An item without text prints nothing.
                _ if body.is_empty() => {}
                Some("reasoning") => {
                    self.begin()?;
                    for line in body.lines().filter(|line| !line.trim().is_empty()) {
                        writeln!(self.out, "  ~ {line}")?;
                    }
                }
                Some("error") => {
                    self.begin()?;
                    writeln!(self.out, "\nerror: {body}\n")?;
                }
                // A tool call's text opens with the tool's name.
                Some("tool") => {
                    self.begin()?;
                    writeln!(self.out, "  · {}", first_line(&body))?;
                }
                _ => {}
            }
            if running {
                break;
            }
            any |= !body.is_empty();
            self.seen = seq(&item);
        }
        self.out.flush()?;
        Ok(any)
    }

    /// Prints what reply `id` gained since the last look, and ends its
    /// paragraph once it is whole. Returns whether it printed anything.
    fn write_reply(&mut self, id: &str, body: &str, running: bool) -> Result<bool> {
        let printed = match self.writing.take() {
            Some((writing, printed)) if writing == id => printed,
            _ => String::new(),
        };
        // Printed already, from the request it settled: neither what its
        // item has of it so far nor the whole of it prints again.
        if self.ahead.contains(id) {
            if !running {
                self.ahead.remove(id);
                self.shown.insert(id.to_owned());
            }
            return Ok(false);
        }
        // The same of a reply an older daemon settled, which names no
        // item: it is known by its words.
        let early = |(thread, early): &(String, String)| {
            *thread == self.thread
                && match running {
                    true => early.starts_with(body),
                    false => early == body,
                }
        };
        if printed.is_empty() && self.early.iter().any(early) {
            if !running {
                self.early
                    .retain(|(thread, early)| *thread != self.thread || early != body);
            }
            return Ok(false);
        }
        if body != printed {
            self.begin()?;
        }
        match body.strip_prefix(printed.as_str()) {
            Some("") => {}
            Some(more) if printed.is_empty() => write!(self.out, "\n{more}")?,
            Some(more) => write!(self.out, "{more}")?,
            // The host rewrote what it had shown: the reply, again.
            None => write!(self.out, "\n\n{body}")?,
        }
        if running {
            self.writing = Some((id.to_owned(), body.to_owned()));
        } else if !body.is_empty() {
            writeln!(self.out, "\n")?;
            self.replies.push(body.to_owned());
            self.shown.insert(id.to_owned());
        }
        Ok(body != printed)
    }

    /// What `typed` stands for where it is a message or an answer: the
    /// message of a short line of the user's own, or itself. It is asked
    /// only once the line is known to be no line of the chat's own, and
    /// what it gives is sent as it is: a short line whose message is
    /// `/stop` sends those words, and stops nothing.
    fn meant(&self, typed: &str) -> String {
        self.aliases
            .lock()
            .expand(typed)
            .unwrap_or_else(|| typed.to_owned())
    }

    /// `/alias` and `/unalias`: makes, lists, or drops a short line.
    fn alias(&mut self, asked: &str) -> Result<()> {
        if let Some(said) = self.aliases.lock().command(asked) {
            writeln!(self.out, "{said}")?;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        let thread = self.thread.clone();
        self.conn()?.act(json!({"action": "stop", "id": thread}))?;
        Ok(())
    }

    /// Follows again the request the thread talked with was left with, if
    /// it was left before that settled.
    fn resume(&mut self) -> Result<Next> {
        match self.unsettled.remove(&self.thread) {
            Some(request) => self.follow(request),
            None => Ok(Next::Continue),
        }
    }

    /// Sends `message` and follows its request until it settles.
    fn send(&mut self, message: &str) -> Result<Next> {
        if self.thread.is_empty() {
            self.thread = uuid::Uuid::new_v4().to_string();
            self.place.create(self.river_pilot, &self.thread, message)?;
            let entry = self.river_pilot.entry(&self.thread).unwrap_or(Value::Null);
            writeln!(self.out, "thread {}  ({})", self.thread, model_of(&entry))?;
            self.known.insert(self.thread.clone(), None);
            // A thread made here has sent no request yet.
            self.settled.entry(self.thread.clone()).or_default();
        }
        let (thread, request) = (self.thread.clone(), uuid::Uuid::new_v4().to_string());
        self.conn()?.act(json!({"action": "send", "id": thread, "request": request, "prompt": message, "delivery": "steer"}))?;
        self.replies.clear();
        // The work goes on: what `/stop` turned down is asked again.
        self.passed.clear();
        self.follow(request)
    }

    /// Follows `request` of the thread talked with until it settles: prints
    /// the thread's work, asks what holds it, and sends what is typed
    /// meanwhile. It leaves early only when the input ended and the thread
    /// needs it, and returns early when the chat changes to another thread,
    /// to be resumed when it changes back.
    fn follow(&mut self, mut request: String) -> Result<Next> {
        let thread = self.thread.clone();
        let action = |request: &str, prompt: &str| json!({"action": "send", "id": thread, "request": request, "prompt": prompt, "delivery": "steer"});
        let mut pause = POLL;
        loop {
            let status = self.conn()?.backend(
                "request_status",
                json!({"threadId": thread, "requestId": request}),
            )?;
            if self.news()? {
                pause = POLL;
            }
            if self.looked.elapsed() >= LOOK {
                self.tell_others()?;
            }
            if status["state"] == "completed" {
                if status["outcome"] != "replied" {
                    writeln!(self.out, "({})", text(&status["outcome"]))?;
                    return Ok(Next::Continue);
                }
                self.settle(&status)?;
                return Ok(Next::Continue);
            }
            if self.waits(&status["question"]) {
                if self.answer(&status["question"], &thread)? == Next::Leave {
                    return Ok(Next::Leave);
                }
                // `/thread` typed there: this turn is followed again when
                // the chat is back.
                if self.thread != thread {
                    self.unsettled.insert(thread.clone(), request);
                    return self.resume();
                }
                continue;
            }
            if self.waits(&status["approval"]) {
                if self.approve(&status["approval"], &thread, true)? == Next::Leave {
                    return Ok(Next::Leave);
                }
                if self.thread != thread {
                    self.unsettled.insert(thread.clone(), request);
                    return self.resume();
                }
                continue;
            }
            if status["state"] == "queued" && status["thread"]["queuePaused"] == true {
                writeln!(
                    self.out,
                    "The thread's queue is paused; resume it in River Pilot."
                )?;
                return Ok(Next::Continue);
            }
            match self.lines.recv_timeout(pause) {
                Ok(line) => match typed(&line) {
                    Typed::Nothing => {}
                    Typed::Help => writeln!(self.out, "{HELP}")?,
                    Typed::Alias(asked) => self.alias(asked)?,
                    Typed::Stop => self.stop()?,
                    Typed::Threads => self.threads()?,
                    Typed::Watch(name) => self.watch(name)?,
                    Typed::Unwatch(name) => self.unwatch(name)?,
                    Typed::Exit => return Ok(Next::Leave),
                    Typed::Thread(name) => {
                        if self.change(name)? {
                            self.unsettled.insert(thread.clone(), request);
                            return self.resume();
                        }
                    }
                    Typed::Message(more) => {
                        let more = self.meant(more);
                        request = uuid::Uuid::new_v4().to_string();
                        self.conn()?.act(action(&request, &more))?;
                        self.passed.clear();
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    pause = (pause * 2).min(POLL_MAX);
                }
                // The input ended, as a pipe's does: the reply still prints.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(POLL_MAX);
                }
            }
        }
    }

    /// Makes sure the reply that settled the request `status` is of is
    /// printed before the chat goes on or leaves. The request's status
    /// comes from the host that owns the thread, and the transcript from
    /// this host's copy, which may be behind: the reply is waited for
    /// there a `SETTLE`, then printed from the request, and its item
    /// prints nothing later. The reply is known by its item, so an
    /// earlier one with the same words is not taken for it; a daemon from
    /// before requests named their reply's item leaves only the words.
    fn settle(&mut self, status: &Value) -> Result<()> {
        let (reply, item) = (text(&status["reply"]), status["replyId"].as_str());
        let settled = Instant::now();
        let printed = |chat: &Self| match item {
            Some(item) => chat.shown.contains(item),
            None => chat.replies.contains(&reply),
        };
        while !reply.is_empty() && !printed(self) {
            if settled.elapsed() >= SETTLE {
                if self.writing.take().is_some() {
                    writeln!(self.out)?;
                }
                writeln!(self.out, "\n{reply}\n")?;
                match item {
                    Some(item) => drop(self.ahead.insert(item.to_owned())),
                    None => self.early.push((self.thread.clone(), reply.clone())),
                }
                break;
            }
            std::thread::sleep(POLL);
            self.news()?;
        }
        Ok(())
    }

    /// Obeys `line` when it is one of the chat's commands, typed where
    /// `hold`, a question or an approval, asks for an answer: nothing is
    /// answered. After `/stop`, `hold` is not asked again until the work
    /// goes on. After `/thread`, it stays pending, to be asked when the
    /// chat is back on its thread.
    fn aside(&mut self, line: &str, hold: &Value) -> Result<Aside> {
        Ok(match typed(line) {
            Typed::Stop => {
                self.passed = text(&hold["id"]);
                // The thread that asks may do work the thread talked with
                // handed out: a stop of the one leaves the other waiting,
                // so it is stopped too, first.
                if let Some(holder) = hold["threadId"].as_str()
                    && holder != self.thread
                {
                    self.river_pilot
                        .thread(holder)?
                        .act(json!({"action": "stop", "id": holder}))?;
                }
                Aside::Done(self.stop().map(|()| Next::Continue)?)
            }
            Typed::Exit => Aside::Done(Next::Leave),
            Typed::Thread(name) if self.change(name)? => Aside::Done(Next::Continue),
            Typed::Thread(_) => Aside::Again,
            Typed::Help => {
                writeln!(self.out, "{HELP}")?;
                Aside::Again
            }
            Typed::Alias(asked) => {
                self.alias(asked)?;
                Aside::Again
            }
            Typed::Threads => {
                self.threads()?;
                Aside::Again
            }
            Typed::Watch(name) => {
                self.watch(name)?;
                Aside::Again
            }
            Typed::Unwatch(name) => {
                self.unwatch(name)?;
                Aside::Again
            }
            Typed::Nothing | Typed::Message(_) => Aside::Answer,
        })
    }

    /// Sends an answer or an approval. One the daemon refuses, such as two
    /// options for a question that takes one, says why and stays to be
    /// asked again; it does not end the chat.
    fn respond(&mut self, sent: Result<Value>) -> Result<Next> {
        match sent {
            Err(error)
                if error
                    .chain()
                    .any(|cause| cause.is::<crate::control::Refused>()) =>
            {
                writeln!(self.out, "{error:#}")?;
            }
            sent => drop(sent?),
        }
        Ok(Next::Continue)
    }

    /// Asks each question of the batch `question` and sends the answers to
    /// the thread that asked: the one the batch names, which may do
    /// delegated work, or else `thread`. `/stop` stops the turn instead of
    /// answering.
    fn answer(&mut self, question: &Value, thread: &str) -> Result<Next> {
        self.begin()?;
        let mut answers = serde_json::Map::new();
        for asked in questions_of(question) {
            let options: Vec<String> = asked["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            writeln!(self.out, "\n? {}", text(&asked["question"]))?;
            for (index, option) in options.iter().enumerate() {
                writeln!(self.out, "  {}. {option}", index + 1)?;
            }
            let hint = if options.is_empty() {
                "answer (empty skips)> "
            } else {
                "number or answer (empty skips)> "
            };
            let (line, chosen) = loop {
                let Some(line) = self.prompt(hint)? else {
                    return Ok(Next::Leave);
                };
                match self.aside(&line, question)? {
                    Aside::Done(next) => return Ok(next),
                    Aside::Again => continue,
                    Aside::Answer => {}
                }
                let line = self.meant(&line);
                let chosen = choices(&line, &options);
                // The batch says when a question takes one option only.
                if chosen.len() > 1 && asked["multiple"] == false {
                    writeln!(self.out, "This question takes one option.")?;
                    continue;
                }
                break (line, chosen);
            };
            answers.insert(
                text(&asked["id"]),
                json!({
                    "selected": chosen,
                    "text": if chosen.is_empty() { line.as_str() } else { "" },
                    "skipped": line.is_empty(),
                }),
            );
        }
        let holder = question["threadId"].as_str().unwrap_or(thread).to_owned();
        let sent = self.river_pilot.thread(&holder).and_then(|conn| {
            conn.workflow(
                &holder,
                "answer_question",
                json!({"id": question["id"], "answers": answers}),
            )
        });
        self.respond(sent)
    }

    /// Asks whether to allow `approval` and tells the thread that waits:
    /// the one the approval names, or else `thread`. `/stop` stops the turn
    /// instead. One whose text is not `whole` can only be denied here.
    fn approve(&mut self, approval: &Value, thread: &str, whole: bool) -> Result<Next> {
        self.begin()?;
        writeln!(self.out, "\n! {}", text(&approval["text"]))?;
        if whole {
            writeln!(self.out, "  1. Allow\n  2. Deny")?;
        } else {
            writeln!(
                self.out,
                "  The rest of this approval could not be read here. Allow it in River Pilot.\n  2. Deny"
            )?;
        }
        let allow = loop {
            let Some(line) = self.prompt("number> ")? else {
                return Ok(Next::Leave);
            };
            match self.aside(&line, approval)? {
                Aside::Done(next) => return Ok(next),
                Aside::Again => continue,
                Aside::Answer => {}
            }
            match typed(&line) {
                Typed::Message("1") if whole => break true,
                Typed::Message("2") => break false,
                _ => {}
            }
        };
        let holder = approval["threadId"].as_str().unwrap_or(thread).to_owned();
        let sent = self.river_pilot.thread(&holder).and_then(|conn| {
            conn.act(json!({"action": "approve", "id": holder, "request": approval["id"], "allow": allow}))
        });
        self.respond(sent)
    }
}

/// `river-pilot thread list --watch`: keeps the threads `query` lists on screen,
/// drawn again whenever they change, until the output closes or the
/// process is interrupted.
pub(super) fn sidebar(
    river_pilot: &mut RiverPilot,
    query: &Value,
    out: &mut impl Write,
) -> Result<u8> {
    let (mut shown, mut origins) = (String::new(), Origins::new());
    loop {
        let mut listed = river_pilot.sidebar(query.clone())?;
        let mut threads = match listed["threads"].take() {
            Value::Array(threads) => threads,
            _ => Vec::new(),
        };
        adopt(river_pilot, &mut threads, &mut origins, ADOPT);
        let frame = frame(&threads);
        if frame != shown {
            // Home, then clear the screen.
            let drawn = write!(out, "\x1b[H\x1b[2J{frame}").and_then(|()| out.flush());
            if drawn.is_err() {
                return Ok(0);
            }
            shown = frame;
        }
        std::thread::sleep(LOOK);
    }
}

/// The sidebar's text: how many threads work and how many need the user,
/// then a narrow line a thread, each under the thread that started it or
/// that it works for.
pub(super) fn frame(threads: &[Value]) -> String {
    let working = threads.iter().filter(|thread| state_of(thread).1).count();
    let asking = threads
        .iter()
        .filter(|thread| stuck(thread).is_some_and(|(_, needs)| needs))
        .count();
    let mut frame = format!(
        "{} threads, {working} working, {asking} need you\n\n",
        threads.len()
    );
    for (depth, thread) in tree(threads) {
        frame.push_str(&format!(
            "{:<12} {}  {}{}{}\n",
            text(&thread["status"]),
            short(&text(&thread["id"])),
            under(depth),
            text(&thread["title"]),
            stuck(thread).map_or(String::new(), |(why, _)| format!("  [{why}]")),
        ));
    }
    frame
}

/// What goes before the title of a thread `depth` deep under another.
pub(super) fn under(depth: usize) -> String {
    match depth {
        0 => String::new(),
        depth => format!("{}└ ", "  ".repeat(depth - 1)),
    }
}

/// Why a thread is not getting on, in a word or two, and whether it is the
/// user it waits for; `None` for one that works or rests.
pub(super) fn stuck(thread: &Value) -> Option<(&'static str, bool)> {
    if !thread["pendingQuestion"].is_null() {
        Some(("asks you", true))
    } else if !thread["pendingApproval"].is_null() {
        Some(("waits for approval", true))
    } else if thread["queuePaused"] == true && thread["queued"].as_u64().is_some_and(|n| n > 0) {
        Some(("paused", true))
    } else {
        match thread["status"].as_str() {
            Some("failed") => Some(("failed", false)),
            Some("disconnected") => Some(("disconnected", false)),
            Some("killed") => Some(("killed", false)),
            _ => None,
        }
    }
}

/// The threads that are alive: each that works, and each thread above one
/// that does.
pub(super) fn alive(threads: &[Value]) -> Vec<String> {
    let mut alive = Vec::new();
    for thread in threads.iter().filter(|thread| state_of(thread).1) {
        let mut above = Some(thread);
        // A chain is no longer than the list; a loop in it ends here.
        for _ in threads {
            let Some(thread) = above else { break };
            alive.push(text(&thread["id"]));
            above = threads
                .iter()
                .find(|listed| !listed["id"].is_null() && listed["id"] == thread["parent"]);
        }
    }
    alive
}

/// Which thread started each thread, for those asked.
#[derive(Default)]
pub(super) struct Origins {
    /// `None` for a thread the user started, or whose start is too far
    /// back to read.
    known: HashMap<String, Option<String>>,
    /// How many threads were asked so far, which says where the next call
    /// starts among those still to ask.
    asked: usize,
}

impl Origins {
    pub(super) fn new() -> Self {
        Self::default()
    }
}

/// How many threads a look asks where they came from, and how many pages
/// back a thread's first message is looked for. The rest are asked on
/// later looks; a thread whose first message is further back shows at the
/// top level.
pub(super) const ADOPT: usize = 4;
const ORIGIN_PAGES: usize = 10;

/// Gives each of `threads` that names no parent the thread that started
/// it as its parent: `warp spawn` records that only on the thread's first
/// message. `origins` remembers the answers; at most `most` threads are
/// asked in one call. A thread that cannot be read, or has no first
/// message yet, is asked again later. Each call goes on among the threads
/// still to ask where the last one stopped, so those that stay unanswered
/// do not keep the others from their turn.
pub(super) fn adopt(
    river_pilot: &mut RiverPilot,
    threads: &mut [Value],
    origins: &mut Origins,
    most: usize,
) {
    let pending: Vec<String> = threads
        .iter()
        .filter(|thread| thread["parent"].is_null())
        .map(|thread| text(&thread["id"]))
        .filter(|id| !origins.known.contains_key(id))
        .collect();
    for turn in 0..most.min(pending.len()) {
        let id = &pending[(origins.asked + turn) % pending.len()];
        let from = river_pilot.thread(id).and_then(|conn| origin(conn, id));
        if let Ok(Some(from)) = from {
            origins.known.insert(id.clone(), from);
        }
    }
    origins.asked = origins.asked.wrapping_add(most.min(pending.len()));
    for thread in threads
        .iter_mut()
        .filter(|thread| thread["parent"].is_null())
    {
        if let Some(Some(from)) = origins.known.get(&text(&thread["id"])) {
            thread["parent"] = json!(from);
        }
    }
}

/// The thread whose message started `thread`: `Some(None)` when the user's
/// did, or its start is too far back to read, and `None` while it has no
/// first message. The daemon lists a spawned thread before it sends it one.
fn origin(conn: &mut Conn, thread: &str) -> Result<Option<Option<String>>> {
    let mut before = Value::Null;
    for _ in 0..ORIGIN_PAGES {
        let mut page =
            conn.call(json!({"request": "transcript_page", "threadId": thread, "before": before}))?;
        before = page["before"].take();
        if before.is_null() {
            return Ok(page["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| item["kind"] == "user")
                .map(|first| first["from"].as_str().map(str::to_owned)));
        }
    }
    Ok(Some(None))
}

/// How many transcript pages back a pending approval is looked for.
const APPROVAL_PAGES: usize = 3;

/// The pending approval `id` of `thread` as its transcript has it, with
/// the whole of its text.
pub(super) fn approval_of(conn: &mut Conn, thread: &str, id: &str) -> Result<Option<Value>> {
    let mut before = Value::Null;
    for _ in 0..APPROVAL_PAGES {
        let mut page =
            conn.call(json!({"request": "transcript_page", "threadId": thread, "before": before}))?;
        let found = page["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|item| item["kind"] == "approval" && item["id"] == id);
        if let Some(approval) = found {
            return Ok(Some(approval.clone()));
        }
        before = page["before"].take();
        if before.is_null() {
            break;
        }
    }
    Ok(None)
}

/// Whether `thread` does work that `owner` handed out, itself or through
/// the threads between them.
pub(super) fn works_for(threads: &[Value], thread: &Value, owner: &str) -> bool {
    let mut parent = thread["parent"].as_str();
    // A chain is no longer than the list; a loop in it ends here.
    for _ in threads {
        match parent {
            Some(id) if id == owner => return true,
            Some(id) => {
                parent = threads
                    .iter()
                    .find(|thread| thread["id"] == id)
                    .and_then(|thread| thread["parent"].as_str());
            }
            None => return false,
        }
    }
    false
}

pub(super) fn seq(item: &Value) -> i64 {
    item["seq"].as_i64().unwrap_or_default()
}

/// `items` up to the first one still running, which prints once it ends.
pub(super) fn finished(mut items: Vec<Value>) -> Vec<Value> {
    if let Some(running) = items.iter().position(|item| item["state"] == "running") {
        items.truncate(running);
    }
    items
}

/// `thread`'s items after `seen`, oldest first, read back through
/// as many transcript pages as that takes.
pub(super) fn items_after(conn: &mut Conn, thread: &str, seen: i64) -> Result<Vec<Value>> {
    let (mut found, mut before) = (Vec::new(), Value::Null);
    loop {
        let mut page =
            conn.call(json!({"request": "transcript_page", "threadId": thread, "before": before}))?;
        let mut older = page["items"].as_array().cloned().unwrap_or_default();
        let reached = older.first().is_none_or(|item| seq(item) <= seen);
        older.append(&mut found);
        found = older;
        before = page["before"].take();
        if reached || before.is_null() {
            break;
        }
    }
    found.retain(|item| seq(item) > seen);
    Ok(found)
}

/// The options `line` picks by number, as `1` or `1, 3`, each once; none
/// when it is anything else, which is then the answer's text.
pub(super) fn choices(line: &str, options: &[String]) -> Vec<String> {
    let picked: Option<Vec<String>> = line
        .split(',')
        .map(|number| {
            let index = number.trim().parse::<usize>().ok()?.checked_sub(1)?;
            options.get(index).cloned()
        })
        .collect();
    let mut chosen = Vec::new();
    for option in picked.unwrap_or_default() {
        if !chosen.contains(&option) {
            chosen.push(option);
        }
    }
    chosen
}

/// The start of a thread's id, which names it in the chat's own lines and
/// to its commands.
pub(super) fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// What to say of a thread from its sidebar entry, and whether it works.
pub(super) fn state_of(thread: &Value) -> Said {
    let status = text(&thread["status"]);
    let state = if !thread["pendingQuestion"].is_null() {
        "asks you".to_owned()
    } else if !thread["pendingApproval"].is_null() {
        "waits for approval".to_owned()
    } else if status == "idle" {
        "finished its turn".to_owned()
    } else {
        format!("is {status}")
    };
    let busy = matches!(status.as_str(), "running" | "waiting" | "delegating");
    (state, busy)
}

/// `threads` in the sidebar's order, each followed by the threads that
/// work for it, with how deep under a listed thread each is.
pub(super) fn tree(threads: &[Value]) -> Vec<(usize, &Value)> {
    let listed = |id: &Value| threads.iter().any(|thread| thread["id"] == *id);
    let mut rows = Vec::new();
    let mut open: Vec<(usize, &Value)> = threads
        .iter()
        .rev()
        .filter(|thread| !listed(&thread["parent"]))
        .map(|thread| (0, thread))
        .collect();
    while let Some((depth, thread)) = open.pop() {
        rows.push((depth, thread));
        open.extend(
            threads
                .iter()
                .rev()
                .filter(|under| under["parent"] == thread["id"])
                .map(|under| (depth + 1, under)),
        );
    }
    // Threads in a loop of parents, which nothing above reached.
    for thread in threads {
        if !rows.iter().any(|(_, row)| row["id"] == thread["id"]) {
            rows.push((0, thread));
        }
    }
    rows
}

/// The model and effort of a thread's sidebar entry.
pub(super) fn model_of(entry: &Value) -> String {
    format!("{} {}", text(&entry["model"]), text(&entry["effort"]))
        .trim()
        .to_owned()
}

pub(super) fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}
