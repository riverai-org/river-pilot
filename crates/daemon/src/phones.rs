//! `river-pilot-daemon pair` and `river-pilot-daemon phones`: Settings → Phones from a
//! shell, for a host whose daemon no window reaches. Every command is a
//! call Settings makes, sent over the control socket, which runs it as this
//! machine's user.

use std::{
    io::{IsTerminal as _, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};

#[cfg(unix)]
struct Interrupt(Signal);

#[cfg(unix)]
impl Interrupt {
    fn listen() -> Result<Self> {
        Ok(Self(
            signal(SignalKind::interrupt()).context("listening for Ctrl-C")?,
        ))
    }

    async fn recv(&mut self) -> Option<()> {
        self.0.recv().await
    }
}

#[cfg(windows)]
struct Interrupt(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Interrupt {
    fn listen() -> Result<Self> {
        Ok(Self(
            tokio::signal::windows::ctrl_c().context("listening for Ctrl-C")?,
        ))
    }

    async fn recv(&mut self) -> Option<()> {
        self.0.recv().await
    }
}

use crate::{
    Dirs,
    control::{self, Refused},
};

/// Long enough for `phone_addresses`, which waits up to 3 s on Tailscale.
const WAIT: Duration = Duration::from_secs(30);
/// How often `pair` asks whether its code was used.
const POLL: Duration = Duration::from_secs(1);

pub const PAIR_ABOUT: &str = "Shows a one-time QR code that pairs a phone with this host, as Settings → Phones → Pair a phone does, and waits until a phone uses it or it expires (10 minutes).

When a phone presents the code, it asks you to allow it: check that the phone shows the same six digits, then answer y. The code works once; anyone who scans it before your phone does still needs your Allow. Pressing Ctrl-C closes it.

Phones must be allowed first: `river-pilot-daemon phones enable`. With --json, prints the offer and then each change of the code's state as one JSON object per line, the attempt and its digits among them, and takes `allow` or `deny` on standard input for each attempt; end of input denies.";

pub const PHONES_ABOUT: &str = "Shows and changes which phones may connect to this host, as Settings → Phones does.

Off by default. `enable` lets phones connect over Iroh: directly when they can reach this machine, otherwise through relays (n0.computer's public ones unless you choose your own, or none). Relays see addresses and timing, never content. `revoke` removes a paired phone and closes its connections at once; no key changes, and every other phone stays.";

#[derive(Debug, clap::Args)]
pub struct PairArgs {
    /// Prints the offer and each change of its state as JSON lines, and
    /// takes `allow` or `deny` on standard input, for scripts and tests. An
    /// answer counts for the attempt waiting for Allow once that attempt's
    /// state line is printed; one written before that counts only if it
    /// names the attempt: `allow <attempt>` or `deny <attempt>`. Without
    /// `--json`, `pair` asks y/N in a terminal and refuses a script.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, clap::Args)]
pub struct PhonesArgs {
    /// Prints the status as JSON.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    command: Option<PhonesCommand>,
}

#[derive(Debug, Subcommand)]
enum PhonesCommand {
    /// Prints whether phones may connect, how, and the paired phones.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Lists the addresses this machine has that phones might reach.
    Addresses {
        #[arg(long)]
        json: bool,
    },
    /// Lets phones connect. Without options, with the settings chosen
    /// before; a fresh install uses n0.computer's public relays.
    Enable {
        /// `public`, `none`, or relay URLs separated by commas.
        #[arg(long)]
        relays: Option<String>,
        /// `public`, `none`, or a pkarr URL.
        #[arg(long)]
        lookup: Option<String>,
        /// `all`, or this machine's addresses separated by commas, such as
        /// its Tailscale address.
        #[arg(long)]
        listen: Option<String>,
        /// The UDP port; 0 picks one the first time and keeps it.
        #[arg(long)]
        port: Option<u16>,
        /// Whether to ask the router to forward the port while listening on
        /// every interface: `on` or `off` (off by default on both fresh and
        /// migrated installs).
        #[arg(long, value_parser = ["on", "off"])]
        port_mapping: Option<String>,
    },
    /// Stops phones connecting and closes every phone's connection;
    /// pairings stay.
    Disable,
    /// Removes a paired phone, by its id or the start of it, and closes its
    /// connections.
    Revoke { id: String },
    /// Renames a paired phone, by its id or the start of it.
    Rename { id: String, name: String },
    /// Dismisses the one-time relay migration notice shown after upgrading
    /// from the older phones.toml setup.
    DismissNotice,
}

pub fn pair(dirs: &Dirs, args: PairArgs) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the tokio runtime")?;
    let result = runtime.block_on(pair_async(dirs.clone(), args));
    // A call to the daemon that Ctrl-C left hanging must not hold the exit.
    runtime.shutdown_background();
    result
}

async fn pair_async(dirs: Dirs, args: PairArgs) -> Result<()> {
    // The y/N prompt is for a person at a terminal: piped input (`yes |`)
    // never answers it, and no code is made for one.
    if !args.json && !std::io::stdin().is_terminal() {
        bail!("Use --json to answer from a script: the y/N prompt needs a terminal");
    }
    // Before the code exists, so no Ctrl-C leaves one open.
    let mut interrupt = Interrupt::listen()?;
    let daemon = Daemon { dirs };
    let creating = daemon.blocking("phone_pair", json!({}));
    tokio::pin!(creating);
    let offer = tokio::select! {
        biased;
        offer = &mut creating => offer?,
        _ = interrupt.recv() => {
            // The code may exist by now: close it once it does.
            if let Ok(offer) = creating.await
                && let Some(id) = offer["offer"].as_str()
                && let Err(error) = daemon.cancel(id).await
            {
                bail!("{}", unconfirmed("Cancelled before the code was shown", &offer, &error));
            }
            bail!("Cancelled; no code was shown");
        }
    };
    let id = offer["offer"]
        .as_str()
        .context("the daemon's pairing offer has no id")?
        .to_owned();
    let shown = if args.json {
        println!(
            "{}",
            json!({"offer": offer["offer"], "link": offer["link"], "expiresAt": offer["expiresAt"]})
        );
        let _ = std::io::stdout().flush();
        Ok(())
    } else {
        show(&offer)
    };
    let answers = Answers::start();
    let ended = match shown {
        Ok(()) => wait_for_phone(&daemon, &id, &mut interrupt, &answers, args.json).await,
        Err(error) => Ended::Failed(error),
    };
    let why = match ended {
        Ended::Paired => return Ok(()),
        Ended::Closed(why) => bail!("{why}; run `river-pilot-daemon pair` again"),
        Ended::Interrupted => "Cancelled".to_owned(),
        Ended::Failed(error) => format!("{error:#}"),
    };
    // However the wait ended, the code stops working, and the command says
    // so only once the daemon confirms it.
    match daemon.cancel(&id).await {
        Ok(()) => bail!("{why}; the code no longer works"),
        Err(error) => bail!("{}", unconfirmed(&why, &offer, &error)),
    }
}

/// What the command says when it could not confirm that the daemon closed
/// the code it showed.
fn unconfirmed(why: &str, offer: &Value, error: &anyhow::Error) -> String {
    format!(
        "{why}. The daemon did not confirm that it closed the code ({error:#}), so a phone may still present it for {}; it cannot pair without your Allow, but check `river-pilot-daemon phones`",
        remaining(offer["expiresAt"].as_u64())
    )
}

/// How a wait for a phone ended.
enum Ended {
    Paired,
    /// The code closed without a pairing: why, to tell the user.
    Closed(String),
    Interrupted,
    Failed(anyhow::Error),
}

/// Prints the terminal QR code, the link and how long it works.
fn show(offer: &Value) -> Result<()> {
    let link = offer["link"]
        .as_str()
        .context("the daemon's pairing offer has no link")?;
    let qr = offer["text"]
        .as_str()
        .context("the daemon's pairing offer has no QR code for a terminal")?;
    println!("{qr}");
    println!("Scan this with the River Pilot app on your phone, or open this link on it:\n");
    println!("{link}\n");
    println!(
        "The code works once, for {}. Ctrl-C closes it.",
        remaining(offer["expiresAt"].as_u64())
    );
    let _ = std::io::stdout().flush();
    Ok(())
}

/// The lines typed on standard input, each with when it was read, read on
/// a thread of their own so the wait still hears Ctrl-C; `None` once input
/// ends.
struct Answers {
    lines: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Option<(Instant, String)>>>,
}

impl Answers {
    fn start() -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            loop {
                let mut line = String::new();
                let read = stdin.read_line(&mut line);
                // When the line came, before it waits for a place: a line
                // typed before a question stays older than it however long
                // it waits here.
                let at = Instant::now();
                let ended = !matches!(read, Ok(n) if n > 0);
                if tx.blocking_send((!ended).then_some((at, line))).is_err() || ended {
                    return;
                }
            }
        });
        Self {
            lines: tokio::sync::Mutex::new(rx),
        }
    }

    /// A question shows now, its prompt or (`--json`) its state line,
    /// printed after this returns: drops what the terminal holds unread,
    /// and says the moment no line read before answers it.
    fn question_shows(&self) -> Instant {
        let shown = Instant::now();
        drop_unread();
        shown
    }

    /// The answer to `attempt`'s question, shown at `shown`: its first
    /// word, from the next line read since, or with `--json` one that names
    /// the attempt (`allow <attempt>`) whenever it was read. A line read
    /// before the question, or naming another attempt, is passed over.
    /// `None` once input ended.
    async fn next(&self, shown: Instant, attempt: &str, json: bool) -> Option<String> {
        let mut lines = self.lines.lock().await;
        loop {
            let (read, line) = lines.recv().await.flatten()?;
            let mut words = line.split_whitespace();
            let answer = words.next().unwrap_or_default().to_owned();
            match words.next().filter(|_| json) {
                Some(named) if named == attempt => return Some(answer),
                Some(_) => {}
                None if read >= shown => return Some(answer),
                None => {}
            }
        }
    }
}

/// Drops what the terminal on standard input holds unread. Not a terminal (a
/// pipe, `--json`'s input): nothing to drop there.
pub(crate) fn drop_unread() {
    #[cfg(unix)]
    let _ = rustix::termios::tcflush(std::io::stdin(), rustix::termios::QueueSelector::IFlush);
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            System::Console::{FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE},
        };
        // SAFETY: returns a standard handle or INVALID_HANDLE_VALUE;
        // `FlushConsoleInputBuffer` is a no-op returning 0 on non-console handles.
        let stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if !stdin.is_null() && stdin != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = FlushConsoleInputBuffer(stdin);
            }
        }
    }
}

/// "418 207".
fn spaced(digits: &str) -> String {
    if digits.len() == 6 && digits.is_ascii() {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        digits.to_owned()
    }
}

/// What a phone waiting for Allow calls itself, and its model.
fn who(state: &Value) -> String {
    let name = state["name"].as_str().unwrap_or("a phone");
    let model = state["model"]
        .as_str()
        .filter(|model| !model.is_empty())
        .or_else(|| state["platform"].as_str())
        .unwrap_or("phone");
    format!("\"{name}\" ({model})")
}

/// Waits until a phone uses the offer `id` or it closes, asking about each
/// phone that waits for Allow. Ctrl-C, or any failure, ends the wait; the
/// caller then closes the code.
async fn wait_for_phone(
    daemon: &Daemon,
    id: &str,
    interrupt: &mut Interrupt,
    answers: &Answers,
    json_lines: bool,
) -> Ended {
    let mut answered: Option<String> = None;
    // The attempt whose prompt is on screen, so each is asked once.
    let mut prompted: Option<String> = None;
    // When that attempt's question showed.
    let mut shown = Instant::now();
    let mut last: Option<Value> = None;
    // Whether the poll's wait has just passed, while a prompt waited.
    let mut waited = false;
    loop {
        // One poll's wait before each read: a Ctrl-C that came with the
        // code is heard before anything else is asked.
        if !waited {
            tokio::select! {
                biased;
                _ = interrupt.recv() => return Ended::Interrupted,
                () = tokio::time::sleep(POLL) => {}
            }
        }
        waited = false;
        let state = tokio::select! {
            biased;
            _ = interrupt.recv() => return Ended::Interrupted,
            state = daemon.blocking("phone_pair_state", json!({"offer": id})) => match state {
                Ok(state) => state,
                Err(error) => return Ended::Failed(error),
            },
        };
        let waiting_on = (state["state"] == "awaitingApproval")
            .then(|| state["attempt"].as_str().unwrap_or_default().to_owned());
        // A new attempt's question shows from here: taken before its state
        // line is printed, so an answer a script writes on reading that
        // line is never older than the question.
        if let Some(attempt) = &waiting_on
            && prompted.as_ref() != Some(attempt)
            && answered.as_ref() != Some(attempt)
        {
            shown = answers.question_shows();
        }
        if json_lines && last.as_ref() != Some(&state) {
            println!("{state}");
            let _ = std::io::stdout().flush();
        }
        last = Some(state.clone());
        if !json_lines && prompted.is_some() && prompted != answered && prompted != waiting_on {
            // The prompt on screen no longer stands: its line ends here.
            println!();
            prompted = None;
        }
        match state["state"].as_str() {
            Some("open" | "pairing") => {}
            Some("awaitingApproval") => {
                let attempt = state["attempt"].as_str().unwrap_or_default().to_owned();
                if answered.as_deref() != Some(attempt.as_str()) {
                    if !json_lines && prompted.as_deref() != Some(attempt.as_str()) {
                        print!(
                            "A phone that calls itself {} wants to connect; it shows {}. Allow? [y/N] ",
                            who(&state),
                            spaced(state["digits"].as_str().unwrap_or_default())
                        );
                        let _ = std::io::stdout().flush();
                    }
                    prompted = Some(attempt.clone());
                    // While the prompt waits, the offer is still read as
                    // before, so an attempt that ends meanwhile (the phone
                    // cancelled, the code leaked or expired) is said at
                    // once, and a phone back with new digits is asked anew.
                    let answer = tokio::select! {
                        biased;
                        _ = interrupt.recv() => return Ended::Interrupted,
                        answer = answers.next(shown, &attempt, json_lines) => answer,
                        () = tokio::time::sleep(POLL) => {
                            waited = true;
                            continue;
                        }
                    };
                    let allow = answer.as_deref().is_some_and(|answer| {
                        if json_lines {
                            answer.eq_ignore_ascii_case("allow")
                        } else {
                            matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes")
                        }
                    });
                    let method = if allow { "phone_allow" } else { "phone_deny" };
                    let done = tokio::select! {
                        biased;
                        _ = interrupt.recv() => return Ended::Interrupted,
                        done = daemon.blocking(method, json!({"attempt": attempt})) => done,
                    };
                    answered = Some(attempt);
                    if let Err(error) = done {
                        // A phone that came back with the same code is a new
                        // attempt, with new digits: it is asked about anew.
                        if json_lines {
                            println!("{}", json!({"error": format!("{error:#}")}));
                        } else {
                            println!("{error:#}");
                        }
                        let _ = std::io::stdout().flush();
                    }
                    continue;
                }
            }
            Some("paired") => {
                if !json_lines {
                    println!(
                        "Paired with {} ({}).",
                        state["name"].as_str().unwrap_or("a phone"),
                        state["device"].as_str().unwrap_or_default()
                    );
                }
                return Ended::Paired;
            }
            Some("leaked") => {
                return Ended::Closed(
                    "Two phones used this code. It may have been seen by someone else. Make a new code".into(),
                );
            }
            Some("cancelled") => {
                return Ended::Closed("The phone cancelled before it was allowed".into());
            }
            Some("denied") => return Ended::Closed("The phone was refused".into()),
            Some("expired") => return Ended::Closed("The code expired".into()),
            Some("replaced") => {
                return Ended::Closed("A newer code replaced this one".into());
            }
            _ => {
                return Ended::Closed("The code was closed before a phone used it".into());
            }
        }
    }
}

pub fn phones(dirs: &Dirs, args: PhonesArgs) -> Result<()> {
    let daemon = Daemon { dirs: dirs.clone() };
    match args
        .command
        .unwrap_or(PhonesCommand::Status { json: args.json })
    {
        PhonesCommand::Status { json } => {
            let status = daemon.backend("phones", json!({}))?;
            if json || args.json {
                println!("{status}");
            } else {
                print!("{}", describe(&status));
            }
            Ok(())
        }
        PhonesCommand::Addresses { json } => {
            let addresses = daemon.backend("phone_addresses", json!({}))?;
            if json || args.json {
                println!("{addresses}");
            } else {
                for candidate in addresses["addresses"].as_array().into_iter().flatten() {
                    println!(
                        "{:<40} {}{}",
                        candidate["address"].as_str().unwrap_or_default(),
                        kind(candidate["kind"].as_str().unwrap_or_default()),
                        if candidate["private"] == false {
                            "  (the internet may reach it)"
                        } else {
                            ""
                        }
                    );
                }
            }
            Ok(())
        }
        PhonesCommand::Enable {
            relays,
            lookup,
            listen,
            port,
            port_mapping,
        } => {
            let chose = relays.is_some()
                || lookup.is_some()
                || listen.is_some()
                || port.is_some()
                || port_mapping.is_some();
            // Before the move to connections.toml has run (`phones.toml` exists
            // and awaits migration, shown by `moving`), phones are turned on
            // where they were turned off, in phones.toml: the older path runs
            // again, and the move once its address resolves. A choice of the
            // new settings is the daemon's to refuse until then. On a fresh
            // install (`moving` is null), bare `enable` writes `connections.toml`
            // directly.
            if !chose && !daemon.backend("phones", json!({}))?["moving"].is_null() {
                daemon.call(
                    json!({"request": "act", "action": {"action": "set_config", "patch": {"phones": {"enabled": true}}}}),
                    "phones",
                )?;
                return match daemon.settle(|status| {
                    matches!(
                        status["listener"]["state"].as_str(),
                        Some("listening" | "waiting")
                    ) || (!status["connections"].is_null()
                        && endpoint_settled(status)
                        && matches!(
                            status["endpoint"]["state"].as_str(),
                            Some("ready" | "failed")
                        ))
                })? {
                    Some(status) => {
                        print!("{}", describe(&status));
                        Ok(())
                    }
                    None => bail!(
                        "Phones are allowed in the settings, but the daemon did not confirm within {} seconds that they can connect. `river-pilot-daemon phones` shows when they can.",
                        SETTLE.as_secs()
                    ),
                };
            }
            let mut connections = json!({"phones": true});
            let chose_relays = relays.is_some();
            if let Some(relays) = relays {
                connections["relays"] = list_or_word(&relays, &["public", "none"]);
            }
            if let Some(lookup) = lookup {
                connections["lookup"] = json!(lookup.trim());
            }
            if let Some(listen) = listen {
                connections["listen"] = list_or_word(&listen, &["all"]);
            }
            if let Some(port) = port {
                connections["port"] = json!(port);
            }
            if let Some(mapping) = port_mapping {
                connections["portMapping"] = json!(mapping == "on");
            }
            daemon.set(connections)?;
            // Settled once the endpoint has started or said why it cannot for
            // the settings just written (never matching an older endpoint's
            // stale `ready`/`failed` state while a restart is pending).
            match daemon.settle(|status| {
                status["connections"]["phones"] == true
                    && endpoint_settled(status)
                    && matches!(
                        status["endpoint"]["state"].as_str(),
                        Some("ready" | "failed")
                    )
            })? {
                Some(mut status) => {
                    if chose_relays && status["notice"].as_str() == Some("relays") {
                        let _ = daemon.backend("phone_notice_dismiss", json!({}));
                        status["notice"] = Value::Null;
                    }
                    print!("{}", describe(&status));
                    Ok(())
                }
                None => bail!(
                    "Phones are allowed in the settings, but the daemon did not confirm within {} seconds that they can connect. `river-pilot-daemon phones` shows when they can.",
                    SETTLE.as_secs()
                ),
            }
        }
        PhonesCommand::Disable => {
            // Before the move to connections.toml has run (`moving` is set),
            // phones are turned off where they were turned on, in phones.toml;
            // the move then runs with phones off. Otherwise — including on a
            // fresh install where `connections.toml` does not exist yet — write
            // explicit `phones = false` so a linked computer will not enable
            // phones on demand.
            let status = daemon.backend("phones", json!({}))?;
            if !status["moving"].is_null() {
                daemon.call(
                    json!({"request": "act", "action": {"action": "set_config", "patch": {"phones": {"enabled": false}}}}),
                    "phones",
                )?;
            } else {
                daemon.set(json!({"phones": false}))?;
            }
            match daemon.settle(|status| {
                status["endpoint"]["state"] == "off"
                    && status["listener"]["state"] == "off"
                    && endpoint_settled(status)
            })? {
                Some(_) => {
                    println!("Phones may no longer connect to this host. Pairings are kept.");
                    Ok(())
                }
                None => bail!(
                    "Phones are turned off in the settings, but the daemon did not confirm within {} seconds that they stopped, so phones may still connect. `river-pilot-daemon phones` shows when they stop.",
                    SETTLE.as_secs()
                ),
            }
        }
        PhonesCommand::Revoke { id } => {
            let phone = daemon.find(&id)?;
            let full = phone["id"].as_str().unwrap_or_default();
            daemon.backend("phone_revoke", json!({"id": full}))?;
            println!(
                "Removed {} ({full}). Its connections are closed; it must pair again to reconnect.",
                phone["name"].as_str().unwrap_or("the phone")
            );
            Ok(())
        }
        PhonesCommand::Rename { id, name } => {
            let phone = daemon.find(&id)?;
            let full = phone["id"].as_str().unwrap_or_default();
            let renamed = daemon.backend("phone_rename", json!({"id": full, "name": name}))?;
            println!(
                "Renamed {} ({full}) to {}.",
                phone["name"].as_str().unwrap_or("the phone"),
                renamed["name"].as_str().unwrap_or_default()
            );
            Ok(())
        }
        PhonesCommand::DismissNotice => {
            daemon.backend("phone_notice_dismiss", json!({}))?;
            println!("Dismissed the relay migration notice.");
            Ok(())
        }
    }
}

/// Whether the daemon's published endpoint state belongs to its latest wanted
/// settings revision. Daemons without revision fields omit both keys, which
/// compare equal (`Null == Null`) so older daemons and fake-daemon fixtures
/// keep settling normally.
pub(crate) fn endpoint_settled(status: &Value) -> bool {
    status["endpointRevision"] == status["wantedRevision"]
}

/// `word` when the text is one of `words`, else a list of what the commas
/// separate.
fn list_or_word(text: &str, words: &[&str]) -> Value {
    let text = text.trim();
    if words.contains(&text) {
        return json!(text);
    }
    json!(
        text.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
    )
}

/// How long `enable` and `disable` wait for the listener to say how the
/// change went.
const SETTLE: Duration = Duration::from_secs(10);

struct Daemon {
    dirs: Dirs,
}

impl Daemon {
    fn call(&self, call: Value, what: &str) -> Result<Value> {
        self.call_within(call, what, WAIT)
    }

    /// `call`, waiting at most `wait` for the daemon's answer.
    fn call_within(&self, call: Value, what: &str, wait: Duration) -> Result<Value> {
        control::session_call(&self.dirs, call, what, wait).map_err(|error| {
            match error.downcast_ref::<Refused>() {
                Some(refused) if refused.unknown_call() => anyhow::anyhow!(
                    "the river-pilot-daemon running here is too old for phone commands ({}); update it and run this again",
                    refused.0
                ),
                _ => error,
            }
        })
    }

    fn backend(&self, method: &str, params: Value) -> Result<Value> {
        self.call(
            json!({"request": "backend", "method": method, "params": params}),
            method,
        )
    }

    /// `backend` on a blocking thread, so Ctrl-C is heard while it waits.
    async fn blocking(&self, method: &'static str, params: Value) -> Result<Value> {
        let daemon = Daemon {
            dirs: self.dirs.clone(),
        };
        tokio::task::spawn_blocking(move || daemon.backend(method, params))
            .await
            .context("joining a call to the daemon")?
    }

    /// Closes the offer `id`. An error means the daemon did not confirm it.
    async fn cancel(&self, id: &str) -> Result<()> {
        self.blocking("phone_pair_cancel", json!({"offer": id}))
            .await
            .map(drop)
    }

    /// Saves `connections` in `connections.toml`.
    fn set(&self, connections: Value) -> Result<()> {
        self.call(
            json!({"request": "act", "action": {"action": "set_config", "patch": {"connections": connections}}}),
            "phones",
        )?;
        Ok(())
    }

    /// The paired phone whose id is `id` or starts with it.
    fn find(&self, id: &str) -> Result<Value> {
        let id = id.trim();
        if id.is_empty() {
            bail!(
                "Give the id of the phone, or the start of it; `river-pilot-daemon phones` lists them"
            );
        }
        let status = self.backend("phones", json!({}))?;
        let matches: Vec<Value> = status["phones"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|phone| {
                phone["id"]
                    .as_str()
                    .is_some_and(|known| known.starts_with(id))
            })
            .cloned()
            .collect();
        match matches.as_slice() {
            [phone] => Ok(phone.clone()),
            [] => bail!(
                "No paired phone's id starts with {id}; `river-pilot-daemon phones` lists them"
            ),
            _ => bail!("More than one paired phone's id starts with {id}; give more of it"),
        }
    }

    /// Reads the status until `done` says it shows the change: the status
    /// that does, or `None` when `SETTLE` passes first. The deadline is
    /// absolute: each read runs on its own thread and is abandoned at the
    /// deadline, however the daemon dribbles its answer, and an answer that
    /// comes later is not taken.
    fn settle(&self, done: impl Fn(&Value) -> bool) -> Result<Option<Value>> {
        let deadline = std::time::Instant::now() + SETTLE;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left < Duration::from_millis(1) {
                return Ok(None);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let daemon = Daemon {
                dirs: self.dirs.clone(),
            };
            std::thread::spawn(move || {
                let status = json!({"request": "backend", "method": "phones", "params": {}});
                let _ = tx.send(daemon.call_within(status, "phones", left));
            });
            match rx.recv_timeout(left) {
                Ok(Ok(status)) if done(&status) => return Ok(Some(status)),
                Ok(Ok(_)) => {}
                Ok(Err(_)) if std::time::Instant::now() >= deadline => return Ok(None),
                Ok(Err(error)) => return Err(error),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("the status call to the daemon ended without an answer")
                }
            }
            std::thread::sleep(
                Duration::from_millis(100)
                    .min(deadline.saturating_duration_since(std::time::Instant::now())),
            );
        }
    }
}

fn kind(kind: &str) -> &'static str {
    match kind {
        "magicDns" => "Tailscale MagicDNS name",
        "tailscale" => "Tailscale",
        "vpn" => "VPN",
        "lan" => "local network",
        "public" => "public",
        _ => "",
    }
}

/// The label every reported address carries, wherever it is shown: the
/// phone's own word, never checked.
pub(crate) const REPORTED: &str = "reported by the phone";

/// What `phones status` prints: how phones connect, and the paired phones
/// as a table.
pub(crate) fn describe(status: &Value) -> String {
    let mut out = String::new();
    let connections = &status["connections"];
    let endpoint = &status["endpoint"];
    match endpoint["state"].as_str() {
        Some("ready") => {
            out.push_str(&format!(
                "Phones may connect over Iroh: endpoint {}, UDP port {}.\n",
                endpoint["id"].as_str().unwrap_or_default(),
                endpoint["port"]
            ));
            let relays = match &connections["relays"] {
                Value::String(word) if word == "public" => "n0.computer's public relays".to_owned(),
                Value::String(word) if word == "none" => {
                    "none: phones reach it directly only (same network or VPN)".to_owned()
                }
                Value::Array(urls) => urls
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => "n0.computer's public relays".to_owned(),
            };
            out.push_str(&format!(
                "Relays: {relays}. Relays see addresses and timing, never content.\n"
            ));
            match endpoint["homeRelay"].as_str() {
                Some(relay) => out.push_str(&format!("Connected to relay {relay}.\n")),
                None if connections["relays"] != "none" => {
                    out.push_str("Not connected to a relay yet.\n");
                }
                None => {}
            }
            let missing: Vec<&str> = endpoint["missing"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !missing.is_empty() {
                out.push_str(&format!(
                    "Warning: could not listen on {}; another program may hold the port there.\n",
                    missing.join(", ")
                ));
            }
        }
        Some("starting") => out.push_str("Phones are allowed; the endpoint is starting.\n"),
        Some("failed") => {
            if endpoint["portInUse"] == true {
                out.push_str(&format!(
                    "Phones are allowed, but UDP port {} is in use by another program. Choose another: `river-pilot-daemon phones enable --port <port>`.\n",
                    endpoint["port"]
                ));
            } else {
                out.push_str(&format!(
                    "Phones are allowed, but they cannot connect: {}.\n",
                    endpoint["error"].as_str().unwrap_or("unknown error")
                ));
            }
        }
        _ => out.push_str(
            "Phones may not connect to this host. `river-pilot-daemon phones enable` allows them.\n",
        ),
    }
    if status["duplicateKey"] == true {
        out.push_str("Warning: another computer is using this computer's connection key. If you did not copy this machine, reset the key in Settings → Phones.\n");
    }
    if status["notice"].as_str() == Some("relays") {
        out.push_str(
            "Notice: phones moved to Iroh using n0.computer's public relays (relays see addresses and timing, never content). To turn relays off: `river-pilot-daemon phones enable --relays none`. To dismiss this notice: `river-pilot-daemon phones dismiss-notice`.\n",
        );
    }
    let listener = &status["listener"];
    if listener["state"] == "listening" {
        out.push_str(&format!(
            "Phones paired with an older app still connect at {} port {} (wss://).\n",
            listener["address"].as_str().unwrap_or_default(),
            listener["port"]
        ));
        if listener["private"] == false {
            out.push_str("Warning: the internet may reach that address. Pairing and TLS keep strangers out, but prefer a Tailscale or LAN address.\n");
        }
    } else if listener["state"] == "waiting" {
        out.push_str(&format!(
            "The older path (wss://) cannot listen yet: {}. It keeps trying.\n",
            listener["error"].as_str().unwrap_or("unknown error")
        ));
    }
    let phones = status["phones"].as_array().cloned().unwrap_or_default();
    if phones.is_empty() {
        out.push_str("No phones are paired.\n");
        return out;
    }
    let rows: Vec<[String; 6]> = phones
        .iter()
        .map(|phone| row(phone).map(|cell| truncate_cell(&cell, MAX_CELL_CHARS)))
        .collect();
    let header = ["ID", "NAME", "TYPE", "CONNECTION", "IP", "LAST ACTIVE"].map(str::to_owned);
    let mut widths = header.clone().map(|cell| cell.chars().count());
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in std::iter::once(&header).chain(&rows) {
        let mut line = String::new();
        for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
            if index + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(cell);
                line.push_str(&" ".repeat(width - cell.chars().count() + 2));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Maximum displayed width of any table cell in `river-pilot-daemon phones`, so
/// an oversized phone name or metadata string cannot flood terminal output
/// with megabytes of padding whitespace.
const MAX_CELL_CHARS: usize = 128;

fn truncate_cell(cell: &str, max_chars: usize) -> String {
    let mut chars = cell.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut out: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        prefix
    }
}

/// One phone's row in the table.
fn row(phone: &Value) -> [String; 6] {
    let text = |key: &str| phone[key].as_str().unwrap_or_default().to_owned();
    let id = text("id");
    let short = id.get(..8).unwrap_or(&id).to_owned();
    let mut kind: Vec<String> = Vec::new();
    match (phone["model"].as_str(), phone["platform"].as_str()) {
        (Some(model), _) => kind.push(model.to_owned()),
        (None, Some("ios")) => kind.push("iPhone".into()),
        (None, Some("android")) => kind.push("Android".into()),
        _ => {}
    }
    if let Some(os) = phone["os"].as_str() {
        kind.push(os.to_owned());
    }
    match phone["appVersion"].as_str() {
        Some(version) => kind.push(format!("River Pilot {version}")),
        None => kind.push("older River Pilot app".into()),
    }
    let connection = match phone["path"].as_str() {
        Some("direct") => "Iroh, direct".to_owned(),
        Some("relayed") => match phone["relay"].as_str() {
            Some(relay) => format!("Iroh, relayed via {relay}"),
            None => "Iroh, relayed".to_owned(),
        },
        Some("wss") => "older app (wss://)".to_owned(),
        _ => "-".to_owned(),
    };
    let mut ip: Vec<String> = Vec::new();
    if let Some(seen) = phone["ip"].as_str() {
        match phone["ipKind"].as_str() {
            Some("tailscale") => ip.push(format!("{seen} (Tailscale)")),
            Some("lan") => ip.push(format!("{seen} (local network)")),
            Some("public") => ip.push(format!("{seen} (internet)")),
            _ => ip.push(seen.to_owned()),
        }
    }
    if let Some(reported) = phone["reportedIp"].as_str() {
        ip.push(format!("{reported} ({REPORTED})"));
    }
    let active = if phone["connected"] == true {
        "connected now".to_owned()
    } else {
        phone["lastActiveAt"]
            .as_str()
            .or(phone["lastSeenAt"].as_str())
            .unwrap_or("never")
            .to_owned()
    };
    [
        short,
        text("name"),
        kind.join(" · "),
        connection,
        if ip.is_empty() {
            "-".into()
        } else {
            ip.join(", ")
        },
        active,
    ]
}

/// "9 minutes", from an expiry in Unix milliseconds.
fn remaining(expires_at: Option<u64>) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| u64::try_from(now.as_millis()).unwrap_or(u64::MAX));
    let minutes = expires_at
        .map_or(10, |at| at.saturating_sub(now).div_ceil(60_000))
        .max(1);
    if minutes == 1 {
        "1 minute".to_owned()
    } else {
        format!("{minutes} minutes")
    }
}
