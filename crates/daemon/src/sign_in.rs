//! `river-pilot-daemon sign-in`: a provider's OAuth sign-in from a shell, for a
//! host no River Pilot window reaches. `code` signs in with the code the sign-in
//! server's page shows, which any browser on any device can open: the page
//! is printed, the code is pasted back, and the daemon finishes the sign-in
//! as Settings does; then the data-sharing question the account's service
//! asks, if any, is asked here in the service's own words. New threads stay
//! on the model the host had until the person says otherwise, since a shell
//! shows no one which model a thread starts on. Every command is a call to
//! the daemon over the control socket.

use std::{
    io::{BufRead, IsTerminal, Write},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::{Dirs, control};

/// Long enough for a call that asks the sign-in server.
const WAIT: Duration = Duration::from_secs(60);
/// How long a finished code sign-in may take to settle.
const SETTLE: Duration = Duration::from_secs(60);
/// How many pastes one attempt takes. A newer attempt may have taken this
/// one's place, and then none of them ever fits.
const PASTES: usize = 5;
/// How long the rest of a paste broken across lines may take to arrive: time
/// enough for a packet lost on its way over ssh to be sent again. A terminal
/// says nothing of where a paste ends, so a piece that comes later still can
/// use up the attempt, as any broken paste did when one was all it took.
const REST: Duration = Duration::from_secs(1);
const PROMPT: &str = "Code: ";

pub const ABOUT: &str = "Signs this host's daemon in to a provider's account, as Settings → Providers does in a window on this host.

`code <account>` prints the sign-in page, which opens on any device, and reads the code that page shows from stdin. An account a preset signs in to needs no setup first; `onboard doctor` names the one to start with. Only accounts whose sign-in server shows a code to copy support it. If the account's service asks to share data, the question comes next. New threads stay on the model they use now, if they have one, and you are asked whether to use the account's instead.

`default <account>` starts new threads on the account's model. After `sign-out`, they use one of this host's others.

`sharing <account>` shows what the service asks to share and your answer. `sharing <account> on` shows it and asks you to choose, in a terminal; `sharing <account> off` turns it off at once.";

/// What is said of a daemon an update has not restarted yet (`older`).
const OLDER: &str = "The River Pilot daemon running here is older than this command.";

/// What the window says of words that changed (`ProviderSharing.tsx`).
const CHANGED: &str = "This changed since it was shown. Read it again before you choose.";

#[derive(Debug, clap::Args)]
pub struct SignInArgs {
    #[command(subcommand)]
    command: SignInCommand,
}

#[derive(Debug, Subcommand)]
enum SignInCommand {
    /// Prints an account's sign-in status; never a token.
    Status { account: String },
    /// Signs in with the code the sign-in page shows.
    Code { account: String },
    /// Shows the data sharing an account's service offers, and your answer;
    /// `on` asks for it again, in a terminal, and `off` turns it off at once.
    Sharing {
        account: String,
        answer: Option<Answer>,
    },
    /// Starts new threads on the account's model.
    Default { account: String },
    /// Signs out, and asks the sign-in server to end the session.
    SignOut { account: String },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Answer {
    On,
    Off,
}

pub fn run(dirs: &Dirs, args: SignInArgs) -> Result<()> {
    let call = |method: &str, params: Value| {
        let call = json!({"request": "backend", "method": method, "params": params});
        control::session_call(dirs, call, method, WAIT)
    };
    let mut console = Console {
        interactive: std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        input: &mut std::io::stdin().lock(),
        prompts: &mut std::io::stderr(),
        results: &mut std::io::stdout(),
        drop_rest: &|wait| {
            std::thread::sleep(wait);
            crate::phones::drop_unread();
        },
    };
    Daemon { call: &call }.run(&mut console, args.command)
}

/// Where a command reads answers and writes: what it asks and explains goes
/// to `prompts`, what it found to `results`.
struct Console<'a> {
    /// A person is at both `input` and `prompts`.
    interactive: bool,
    input: &'a mut dyn BufRead,
    prompts: &'a mut dyn Write,
    results: &'a mut dyn Write,
    /// Drops what a terminal holds unread after this long: the rest of a
    /// broken paste, which must answer no later question, nor reach the shell.
    drop_rest: &'a dyn Fn(Duration),
}

struct Daemon<'a> {
    /// Makes one backend call, by its method and parameters.
    call: &'a dyn Fn(&str, Value) -> Result<Value>,
}

impl Daemon<'_> {
    fn run(&self, console: &mut Console<'_>, command: SignInCommand) -> Result<()> {
        match command {
            SignInCommand::Status { account } => {
                let line = match self.status(&account) {
                    // Not set up here yet, though a preset signs in to it.
                    Err(error)
                        if error.is::<control::Refused>()
                            && self
                                .preset(&account)
                                .is_some_and(|preset| preset["oauth"].is_object()) =>
                    {
                        let command = typed("code", &account);
                        format!("{account}: not signed in. To sign in, run `{command}`.")
                    }
                    status => describe(&account, &status?),
                };
                Ok(writeln!(console.results, "{line}")?)
            }
            SignInCommand::Code { account } => {
                // An account not set up here has no status yet: starting the
                // sign-in says what is wrong, if anything is.
                let status = self.status(&account).unwrap_or_default();
                if let Some(reason) = status["unavailable"].as_str() {
                    bail!("{reason}");
                }
                let ready = status["ready"] == true;
                let status = if ready {
                    status
                } else {
                    self.sign_in(console, &account)?
                };
                writeln!(console.results, "{}", describe(&account, &status))?;
                self.ask_sharing(console, &account)?;
                if ready {
                    return Ok(());
                }
                self.ask_default(console, &account)
            }
            SignInCommand::Sharing { account, answer } => self.sharing(console, &account, answer),
            SignInCommand::Default { account } => {
                ensure!(
                    !self.older(),
                    "{OLDER} Restart the daemon, and run this command again."
                );
                let default = self.account_call("sign_in_default", &account, json!({}))?;
                ensure!(
                    default["offer"].is_object(),
                    "{account} has no model to use here now. See where it stands with `{}`.",
                    typed("status", &account)
                );
                let offer = &default["offer"];
                let (usable, shared) = self.shared(&account, offer);
                ensure!(
                    usable || !shared.is_empty(),
                    "{} needs data sharing, which is off. To share, run `{} on`, then run this command again.",
                    from(offer),
                    typed("sharing", &account)
                );
                self.set_default(console, &account, offer, &shared)
            }
            SignInCommand::SignOut { account } => {
                let moves = json!({"moveThreads": (!self.older()).then_some(true)});
                let out = self.account_call("sign_in_sign_out", &account, moves)?;
                let status = self.status(&account)?;
                writeln!(console.results, "{}", describe(&account, &status))?;
                if out["model"].is_object() {
                    writeln!(console.results, "New threads use {}.", model(&out["model"]))?;
                }
                Ok(())
            }
        }
    }

    fn account_call(&self, method: &str, account: &str, mut params: Value) -> Result<Value> {
        params["account"] = json!(account);
        // An older daemon refuses a parameter it does not know, even null.
        if let Some(params) = params.as_object_mut() {
            params.retain(|_, value| !value.is_null());
        }
        self.call(method, params)
    }

    /// Whether the daemon is one an update has not restarted yet, from before
    /// `sign_in_default`, `keepDefault` and `moveThreads`. One that has them
    /// refuses this call too, as it names no account. Remove this once no
    /// such daemon is supported.
    fn older(&self) -> bool {
        let probe = self.call("sign_in_default", json!({}));
        probe.is_err_and(|error| unknown(&error))
    }

    /// Makes one backend call. What the daemon refuses may quote a service.
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        (self.call)(method, params).map_err(|error| match error.downcast() {
            Ok(control::Refused(said)) => control::Refused(printable(&said)).into(),
            Err(error) => error,
        })
    }

    fn status(&self, account: &str) -> Result<Value> {
        self.account_call("sign_in_status", account, json!({}))
    }

    /// The preset that adds `account`'s sign-in.
    fn preset(&self, account: &str) -> Option<Value> {
        let presets = self.call("provider_presets", json!({})).ok()?;
        presets
            .as_array()?
            .iter()
            .find(|preset| preset["signIn"] == account)
            .cloned()
    }

    /// Signs in to `account` with the code its sign-in page shows; its
    /// status then.
    fn sign_in(&self, console: &mut Console<'_>, account: &str) -> Result<Value> {
        let preset = self.preset(account).unwrap_or_default();
        let name = preset["name"].as_str().unwrap_or(account);
        if let Some(notice) = notice(&preset) {
            writeln!(console.prompts, "{notice}\n")?;
        }
        let older = self.older();
        let keeps = json!({"keepDefault": (!older).then_some(true)});
        let page = self.account_call("sign_in_code_begin", account, keeps)?;
        if older {
            writeln!(
                console.prompts,
                "{OLDER} If you sign in now, new threads may change to a model from {name}. To keep the model they use, press Ctrl-C, restart the daemon, and run this command again.\n"
            )?;
        }
        let page = page
            .as_str()
            .context("the daemon returned no sign-in page")?;
        // This attempt alone: another shell may have started one since. A
        // daemon an update has not restarted yet takes no `state`, and
        // refuses it. It keeps one attempt until that ends, so this is it.
        // Remove the second call once no such daemon is supported.
        let cancel = || {
            let named = json!({"state": attempt(page)});
            match self.account_call("sign_in_cancel", account, named) {
                Err(error) if error.is::<control::Refused>() => {
                    self.account_call("sign_in_cancel", account, json!({}))
                }
                answered => answered,
            }
        };
        write!(
            console.prompts,
            "To sign in to {name}, open this page on any device, such as your phone or laptop:\n\n  {page}\n\n\
             When you have signed in, the page shows a code. Copy it, paste it here and press Enter.\n\
             Paste it only into this terminal, and never send it to anyone.\n\n"
        )?;
        let new_link = format!(
            "To try again with a new link, run `{}`.",
            typed("code", account)
        );
        let asks_again = console.interactive && !older;
        let taken = self.take_code(console, account, asks_again, &new_link);
        if taken.is_err() {
            let _ = cancel();
        }
        let status = taken.and_then(|()| self.settled(account));
        if console.interactive {
            (console.drop_rest)(Duration::ZERO);
        }
        let status = status?;
        // The account may be ready with a session it had before.
        let failed = text(&status["attemptError"]);
        ensure!(failed.is_empty(), "{failed}\n{new_link}");
        if status["ready"] != true {
            let error = text(&status["error"]);
            ensure!(!error.is_empty(), "The sign-in did not finish. {new_link}");
            bail!("{error}\n{new_link}");
        }
        Ok(status)
    }

    /// Reads the code the page shows and hands it to the daemon. With
    /// `asks_again`, it asks again after each line of which nothing was sent
    /// on, up to `PASTES` in all, while the attempt waits for its code: that
    /// gives it no more time.
    fn take_code(
        &self,
        console: &mut Console<'_>,
        account: &str,
        asks_again: bool,
        new_link: &str,
    ) -> Result<()> {
        let nothing = "No code was pasted, so the sign-in was cancelled. Nothing was changed.";
        let mut left = PASTES;
        loop {
            write!(console.prompts, "{PROMPT}")?;
            console.prompts.flush()?;
            let line = read_line(console.input)?.context(nothing)?;
            let code = unwrapped(&line);
            let refused = if code.is_empty() {
                anyhow!("No code was pasted.")
            } else {
                match self.account_call("sign_in_code_finish", account, json!({"code": code})) {
                    Ok(_) => return Ok(()),
                    Err(error) => error,
                }
            };
            let unsent = code.is_empty() || refused.is::<control::Refused>();
            let waits = |status: Value| status["awaitingCode"] == true;
            if !(asks_again && unsent && self.status(account).is_ok_and(waits)) {
                ensure!(!code.is_empty(), nothing);
                return Err(refused);
            }
            left -= 1;
            ensure!(
                left > 0,
                "{refused}\nThat was the last of {PASTES} tries, so this sign-in was cancelled. {new_link}"
            );
            writeln!(console.prompts, "\n{refused}")?;
            // Enter alone starts no paste, and one may come right after it.
            let rest = if line.is_empty() {
                Duration::ZERO
            } else {
                REST
            };
            (console.drop_rest)(rest);
        }
    }

    /// The status once the sign-in in progress has ended.
    fn settled(&self, account: &str) -> Result<Value> {
        let started = Instant::now();
        loop {
            let status = self.status(account)?;
            if status["pending"] != true {
                return Ok(status);
            }
            if started.elapsed() > SETTLE {
                bail!(
                    "The sign-in is still finishing. Check it with `{}`.",
                    typed("status", account)
                );
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The data sharing `account`'s service offers, or that is on. An error
    /// when the service did not answer.
    fn read_sharing(&self, account: &str) -> Result<Option<Value>> {
        let read = self.call("provider_sharing", json!({}))?;
        let unreachable = read["unreachable"].as_array();
        if unreachable.is_some_and(|accounts| accounts.contains(&json!(account))) {
            // Asking may be what found that the session has ended.
            let status = self.status(account)?;
            ensure!(status["requiresReauth"] != true, describe(account, &status));
            bail!(
                "Could not reach {account} to read its data sharing. Try again later with `{}`.",
                typed("sharing", account)
            );
        }
        let mut offers = read["offers"].as_array().into_iter().flatten();
        let offer = offers.find(|offer| {
            offer["account"] == account && (offer["offered"] == true || offer["enabled"] == true)
        });
        Ok(offer.cloned())
    }

    /// Asks a person at a terminal the question `account`'s service has no
    /// answer to yet, and says where sharing stands while it is off.
    fn ask_sharing(&self, console: &mut Console<'_>, account: &str) -> Result<()> {
        let mut offer = match self.read_sharing(account) {
            Ok(Some(offer)) if offer["enabled"] != true => offer,
            Ok(_) => return Ok(()),
            // The sign-in stands: only the question waits.
            Err(error) => return Ok(writeln!(console.prompts, "{error}")?),
        };
        if console.interactive && offer["asked"] != true {
            self.ask(console, account, &mut offer)?;
        }
        Ok(writeln!(console.prompts, "\n{}", state(&offer, account))?)
    }

    /// Says which model new threads use after a sign-in to `account`. Where
    /// the sign-in kept them on one nobody had chosen, first asks a person
    /// at a terminal whether to use the account's, if it can be used: the
    /// daemon has recorded the one they use, so no answer keeps it.
    fn ask_default(&self, console: &mut Console<'_>, account: &str) -> Result<()> {
        let default = match self.account_call("sign_in_default", account, json!({})) {
            Ok(default) => default,
            // The sign-in stands. `sign_in` told of an older daemon.
            Err(error) if unknown(&error) => return Ok(()),
            Err(error) => return Ok(writeln!(console.prompts, "{error}")?),
        };
        let (now, offer) = (&default["model"], &default["offer"]);
        let theirs = if offer.is_object() { offer } else { now };
        let (usable, shared) = self.shared(account, theirs);
        if console.interactive && usable && default["kept"] == true && offer.is_object() {
            write!(
                console.prompts,
                "\nNew threads use {}. Use {} instead?{shared} [y/N] ",
                model(now),
                from(offer)
            )?;
            console.prompts.flush()?;
            let answer = read_line(console.input)?.map(|answer| answer.to_lowercase());
            if matches!(answer.as_deref(), Some("y" | "yes")) {
                return self.set_default(console, account, offer, &shared);
            }
            if answer.is_none() {
                writeln!(console.prompts)?;
            }
        }
        if now.is_object() {
            write!(console.results, "New threads use {}.", model(now))?;
            if now["account"] == account {
                write!(console.results, "{shared}")?;
            } else if offer.is_object() && (usable || !shared.is_empty()) {
                let (offer, command) = (from(offer), typed("default", account));
                write!(
                    console.results,
                    " To use {offer} instead, run `{command}`.{shared}"
                )?;
            }
            writeln!(console.results)?;
        }
        Ok(())
    }

    /// Whether `theirs`, a model of `account`'s, can be used as the account's
    /// data sharing stands now, and what to say of what threads send it. That
    /// it is not shared takes the service's word, or a preset that names no
    /// sharing: anything else says it may be. A provider written by hand uses
    /// the account without its preset, and then the daemon asks nothing. A
    /// model that needs sharing while it is off has nothing said of it.
    fn shared(&self, account: &str, theirs: &Value) -> (bool, String) {
        let read = self.call("provider_sharing", json!({})).unwrap_or_default();
        let names = |list: &str| {
            let accounts = read[list].as_array();
            accounts.is_some_and(|accounts| accounts.contains(&json!(account)))
        };
        let shares = || {
            self.preset(account)
                .is_some_and(|it| it["sharing"].is_object())
        };
        let mut offers = read["offers"].as_array().into_iter().flatten();
        let (usable, shared) = match offers.find(|offer| offer["account"] == account) {
            Some(offer) if offer["enabled"] == true => (true, "is"),
            Some(offer) => return (offer["required"] != true, String::new()),
            None if read.is_object() && !names("accounts") && !shares() => {
                return (true, String::new());
            }
            None => (read.is_object() && !names("unreachable"), "may be"),
        };
        let name = text(&theirs["provider"]);
        let said = format!(" What new threads send to that model {shared} shared with {name}.");
        (usable, said)
    }

    /// Starts new threads on `offer`, a model of `account`'s.
    fn set_default(
        &self,
        console: &mut Console<'_>,
        account: &str,
        offer: &Value,
        shared: &str,
    ) -> Result<()> {
        let chosen = json!({"model": offer["reference"]});
        self.account_call("sign_in_default", account, chosen)?;
        Ok(writeln!(
            console.results,
            "New threads use {}.{shared}",
            model(offer)
        )?)
    }

    /// Asks `offer`'s question until it is answered, and again when its
    /// words changed meanwhile. Input that ends sends nothing.
    fn ask(&self, console: &mut Console<'_>, account: &str, offer: &mut Value) -> Result<()> {
        loop {
            write!(
                console.prompts,
                "\n{}\nYou can change this any time with `{}`.\n\n  1. Share\n  2. Do not share\n\n",
                words(offer),
                typed("sharing", account)
            )?;
            let enabled = loop {
                write!(console.prompts, "Type 1 or 2, and press Enter: ")?;
                console.prompts.flush()?;
                match read_line(console.input)?.as_deref() {
                    Some("1") => break true,
                    Some("2") => break false,
                    Some(_) => {}
                    None => return Ok(()),
                }
            };
            if !self.answer(account, offer, enabled)? || offer["offered"] != true {
                return Ok(());
            }
            writeln!(console.prompts, "\n{CHANGED}")?;
        }
    }

    /// Sends the answer to `offer` as it was shown; `offer` is then what the
    /// service holds. Whether that is another state than the one shown, and
    /// the answer was not taken.
    fn answer(&self, account: &str, offer: &mut Value, enabled: bool) -> Result<bool> {
        let mut params = json!({"enabled": enabled});
        for name in ["signIn", "version", "epoch", "subject"] {
            if let Some(shown) = offer.get(name) {
                params[name] = shown.clone();
            }
        }
        let mut answer = self
            .account_call("provider_sharing_set", account, params)
            .with_context(|| {
                format!(
                    "Your choice was not saved. Try again with `{}`",
                    typed("sharing", account)
                )
            })?;
        if answer["offer"].is_object() {
            *offer = answer["offer"].take();
        } else {
            offer["enabled"] = json!(enabled);
            offer["asked"] = json!(true);
        }
        Ok(answer["changed"] == true)
    }

    /// `sign-in sharing`: shows the words and the answer, asks for it again,
    /// or turns sharing off.
    fn sharing(
        &self,
        console: &mut Console<'_>,
        account: &str,
        answer: Option<Answer>,
    ) -> Result<()> {
        let ready = match self.status(account) {
            Ok(status) if status["appealUrl"].is_string() => bail!(describe(account, &status)),
            Ok(status) => status["ready"] == true,
            Err(error) if error.is::<control::Refused>() => false,
            Err(error) => return Err(error),
        };
        ensure!(
            ready,
            "{account} is not signed in here. Sign in first with `{}`.",
            typed("code", account)
        );
        let Some(mut offer) = self.read_sharing(account)? else {
            let nothing = format!("{account} offers no data sharing now.");
            ensure!(answer.is_none(), nothing);
            return Ok(writeln!(console.results, "{nothing}")?);
        };
        match answer {
            Some(Answer::On) if offer["enabled"] == true => {}
            // The command alone is no yes: that takes a person who was shown
            // the words, each time.
            Some(Answer::On) => {
                ensure!(
                    console.interactive,
                    "Sharing was not turned on. Run `{} on` in a terminal, where you can read what is shared and then choose.",
                    typed("sharing", account)
                );
                self.ask(console, account, &mut offer)?;
                writeln!(console.prompts)?;
            }
            Some(Answer::Off) => {
                writeln!(console.results, "{}", words(&offer))?;
                // Turning it off takes no second reading: what the service
                // holds now is turned off too.
                ensure!(
                    !self.answer(account, &mut offer, false)?
                        || !self.answer(account, &mut offer, false)?,
                    "Sharing was not turned off: it changed again meanwhile. Run `{} off` again.",
                    typed("sharing", account)
                );
            }
            None => writeln!(console.results, "{}", words(&offer))?,
        }
        Ok(writeln!(console.results, "{}", state(&offer, account))?)
    }
}

/// Whether `error` is a daemon's that does not know the call at all.
fn unknown(error: &anyhow::Error) -> bool {
    let refused = error.downcast_ref::<control::Refused>();
    refused.is_some_and(control::Refused::unknown_call)
}

/// `sign-in <what> <account>`, as a person runs it here.
fn typed(what: &str, account: &str) -> String {
    let daemon = river_pilot_core::instance::daemon_command();
    format!("{daemon} sign-in {what} {account}")
}

/// A model the daemon names, with its provider.
fn model(named: &Value) -> String {
    match text(&named["provider"]) {
        provider if provider.is_empty() => text(&named["reference"]),
        provider => format!("{} ({provider})", text(&named["name"])),
    }
}

/// `model`, as the one to change to.
fn from(named: &Value) -> String {
    format!("{} from {}", text(&named["name"]), text(&named["provider"]))
}

/// Where `account`'s sharing stands, and how to change it.
fn state(offer: &Value, account: &str) -> String {
    let (name, command) = (text(&offer["name"]), typed("sharing", account));
    if offer["enabled"] == true {
        format!("Sharing with {name} is on. To turn it off, run `{command} off`.")
    } else if offer["offered"] != true {
        format!("{name} no longer asks to share data, so it is off.")
    } else if offer["required"] == true {
        format!(
            "Sharing with {name} is off. Models that need it stay unavailable until you share. To share, run `{command} on`."
        )
    } else if offer["asked"] == true {
        format!("Sharing with {name} is off. To turn it on, run `{command} on`.")
    } else {
        format!(
            "{name} asks to share data. You have not answered, so it is off. Read it with `{command}`, and answer with `{command} on` or `{command} off`."
        )
    }
}

/// `offer` as its service words it: whose it is, its title, disclosure and
/// policy, as Settings → Privacy shows them, and whether the plan needs it,
/// as setup says it.
fn words(offer: &Value) -> String {
    let name = text(&offer["name"]);
    let mut words = format!("Data sharing with {name}");
    let email = text(&offer["email"]);
    if !email.is_empty() {
        words += &format!(" · {email}");
    }
    words += "\n\n";
    words += &match text(&offer["title"]) {
        title if offer["offered"] == true => title,
        _ => format!("Share data with {name}"),
    };
    words += "\n";
    for part in ["disclosure", "policyUrl"] {
        let part = text(&offer[part]);
        if !part.is_empty() {
            words += &format!("\n{part}\n");
        }
    }
    if offer["required"] == true {
        words += &format!("\nYour plan with {name} requires data sharing.\n");
    }
    words
}

fn text(value: &Value) -> String {
    printable(value.as_str().unwrap_or_default())
}

/// A service's text as a terminal may show it: no control character but a
/// line's end, so it cannot move over what else is there.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect()
}

/// The attempt a sign-in `page` is of: its request's `state`.
fn attempt(page: &str) -> Option<String> {
    let page = url::Url::parse(page).ok()?;
    let mut query = page.query_pairs();
    query.find_map(|(name, value)| (name == "state").then(|| value.into_owned()))
}

/// What `preset` says to know first.
fn notice(preset: &Value) -> Option<String> {
    let mut notice = preset["notice"].as_str().unwrap_or_default().to_owned();
    if let Some(url) = preset["noticeUrl"].as_str() {
        notice = format!("{notice} {url}").trim().to_owned();
    }
    if preset["experimental"] == true {
        notice = format!("Experimental. {notice}").trim().to_owned();
    }
    (!notice.is_empty()).then_some(notice)
}

/// One line from `input`, trimmed; none at its end. Bytes that are no text
/// stay in it as `U+FFFD`, which no answer has.
fn read_line(input: &mut dyn BufRead) -> Result<Option<String>> {
    let mut line = Vec::new();
    let read = input.read_until(b'\n', &mut line);
    let read = read.context("reading from stdin")?;
    Ok((read > 0).then(|| String::from_utf8_lossy(&line).trim().to_owned()))
}

/// A pasted `line` without what is around the code: a terminal's marks of
/// where a paste starts and ends, and `PROMPT`, copied along.
fn unwrapped(line: &str) -> &str {
    let line = line
        .trim_start_matches("\x1b[200~")
        .trim_end_matches("\x1b[201~")
        .trim_start();
    line.strip_prefix(PROMPT.trim_end()).unwrap_or(line).trim()
}

/// An account's status as one line: what Settings shows for it.
fn describe(account: &str, status: &Value) -> String {
    // A vendor sign-in this host's build leaves out says only that.
    if let Some(reason) = status["unavailable"].as_str() {
        return format!("{account}: {reason}");
    }
    if status["appealUrl"].is_string() && status["pending"] != true {
        let blocked = format!(
            "{account}: account blocked, appeal at {}",
            text(&status["appealUrl"])
        );
        return match text(&status["attemptError"]) {
            failure if failure.is_empty() => blocked,
            failure => format!("{blocked} ({failure})"),
        };
    }
    let state = if status["ready"] == true {
        "signed in"
    } else if status["requiresReauth"] == true && status["appealUrl"].is_null() {
        "needs signing in again"
    } else if status["pending"] == true {
        "sign-in pending"
    } else if status["signedIn"] == true {
        "signed in, not ready"
    } else {
        "signed out"
    };
    match text(&status["error"]) {
        error if error.is_empty() => format!("{account}: {state}"),
        error => format!("{account}: {state} ({error})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_account_is_not_said_to_need_signing_in_again() {
        let mut status = serde_json::json!({
            "signedIn": true,
            "ready": false,
            "requiresReauth": true,
            "appealUrl": "https://svc.example/appeal",
            "error": "Submit an appeal: https://svc.example/appeal",
        });
        assert_eq!(
            describe("svc", &status),
            "svc: account blocked, appeal at https://svc.example/appeal"
        );
        status["pending"] = true.into();
        assert!(describe("svc", &status).starts_with("svc: sign-in pending"));
        status["pending"] = false.into();
        status["attemptError"] = "Timed out.".into();
        assert_eq!(
            describe("svc", &status),
            "svc: account blocked, appeal at https://svc.example/appeal (Timed out.)"
        );
        status.as_object_mut().unwrap().remove("appealUrl");
        assert!(describe("svc", &status).starts_with("svc: needs signing in again"));
    }

    #[test]
    fn a_sign_in_the_build_leaves_out_says_so() {
        let reason =
            "This build of River Pilot has no Claude sign-in; remove this provider in Settings";
        assert_eq!(
            describe(
                "claude",
                &json!({"signedIn": false, "ready": false, "unavailable": reason})
            ),
            format!("claude: {reason}")
        );
    }

    #[test]
    fn status_reads_as_settings_shows_it() {
        assert_eq!(
            describe("claude", &json!({"ready": true, "signedIn": true})),
            "claude: signed in"
        );
        assert_eq!(
            describe(
                "claude",
                &json!({"signedIn": false, "error": "Claude did not accept the sign-in. Try again."})
            ),
            "claude: signed out (Claude did not accept the sign-in. Try again.)"
        );
        assert_eq!(
            describe("claude", &json!({"pending": true})),
            "claude: sign-in pending"
        );
    }

    #[test]
    fn a_pasted_code_is_one_trimmed_line() {
        let mut input = std::io::Cursor::new(b"  abc#def \nrest\n".to_vec());
        assert_eq!(read_line(&mut input).unwrap().as_deref(), Some("abc#def"));
        let mut empty = std::io::Cursor::new(Vec::new());
        assert_eq!(read_line(&mut empty).unwrap(), None);
    }

    use std::cell::RefCell;

    use crate::control::Refused;

    /// A daemon that answers each call with the next answer kept for its
    /// method, the last one again and again, and notes what it was asked.
    #[derive(Default)]
    struct Script {
        answers: RefCell<Vec<(&'static str, Result<Value, &'static str>)>>,
        asked: RefCell<Vec<(String, Value)>>,
        /// How long each wait was before what the terminal held was dropped.
        dropped: RefCell<Vec<Duration>>,
    }

    impl Script {
        fn new(answers: Vec<(&'static str, Result<Value, &'static str>)>) -> Self {
            Self {
                answers: RefCell::new(answers),
                asked: RefCell::default(),
                dropped: RefCell::default(),
            }
        }

        fn answer(&self, method: &str, params: Value) -> Result<Value> {
            // A daemon is one from before `sign_in_default` unless a test
            // answers it, and a current one refuses it with no account.
            if method == "sign_in_default" {
                let known = self
                    .answers
                    .borrow()
                    .iter()
                    .any(|(name, _)| *name == method);
                let refused = match known {
                    true => "A sign-in call names its account",
                    false => "Unknown backend operation: sign_in_default",
                };
                if !known || params.get("account").is_none() {
                    return Err(Refused(refused.to_owned()).into());
                }
            }
            self.asked.borrow_mut().push((method.to_owned(), params));
            let mut answers = self.answers.borrow_mut();
            let next = answers
                .iter()
                .position(|(name, _)| *name == method)
                .unwrap_or_else(|| panic!("{method} was not expected"));
            let last = answers.iter().filter(|(name, _)| *name == method).count() == 1;
            let answer = if last {
                answers[next].1.clone()
            } else {
                answers.remove(next).1
            };
            answer.map_err(|error| Refused(error.to_owned()).into())
        }

        /// What each call of `method` was given.
        fn calls(&self, method: &str) -> Vec<Value> {
            let asked = self.asked.borrow();
            asked
                .iter()
                .filter(|(name, _)| name == method)
                .map(|(_, params)| params.clone())
                .collect()
        }

        /// Runs `command` with `input` typed: how it ended, and what it wrote
        /// to stderr and to stdout.
        fn run(
            &self,
            command: SignInCommand,
            input: &str,
            interactive: bool,
        ) -> (Result<()>, String, String) {
            let (mut prompts, mut results) = (Vec::new(), Vec::new());
            let mut console = Console {
                interactive,
                input: &mut std::io::Cursor::new(input.as_bytes().to_vec()),
                prompts: &mut prompts,
                results: &mut results,
                drop_rest: &|wait| self.dropped.borrow_mut().push(wait),
            };
            let call = |method: &str, params: Value| self.answer(method, params);
            let result = Daemon { call: &call }.run(&mut console, command);
            let text = |bytes| String::from_utf8(bytes).unwrap();
            (result, text(prompts), text(results))
        }
    }

    fn code() -> SignInCommand {
        SignInCommand::Code {
            account: "hosted".into(),
        }
    }

    fn sharing(answer: Option<Answer>) -> SignInCommand {
        SignInCommand::Sharing {
            account: "hosted".into(),
            answer,
        }
    }

    fn offer(changes: Value) -> Value {
        let mut offer = json!({
            "account": "hosted",
            "name": "Hosted",
            "signIn": 3,
            "epoch": "e-1",
            "subject": "s-1",
            "offered": true,
            "required": false,
            "enabled": false,
            "asked": false,
            "version": 4,
            "revision": 0,
            "title": "Share what you send",
            "disclosure": "What the service says it keeps.",
            "policyUrl": "https://policy.example/sharing",
        });
        for (name, value) in changes.as_object().unwrap() {
            offer[name] = value.clone();
        }
        offer
    }

    fn offers(changes: Value) -> Result<Value, &'static str> {
        Ok(json!({"accounts": ["hosted"], "offers": [offer(changes)]}))
    }

    const NOT_SET_UP: &str = "No sign-in named \"hosted\" is configured";
    const PAGE: &str = "https://auth.example/authorize?state=abc";

    /// A host with nothing set up that signs in, then answers `rest`.
    fn fresh(rest: Vec<(&'static str, Result<Value, &'static str>)>) -> Script {
        let mut answers = vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            ("sign_in_status", Ok(json!({"pending": true}))),
            (
                "sign_in_status",
                Ok(json!({"ready": true, "signedIn": true})),
            ),
            (
                "provider_presets",
                Ok(json!([{"id": "hosted", "name": "Hosted", "signIn": "hosted", "oauth": {}}])),
            ),
            ("sign_in_code_begin", Ok(json!(PAGE))),
            ("sign_in_code_finish", Ok(json!({}))),
        ];
        answers.extend(rest);
        Script::new(answers)
    }

    /// A host signed in already, whose service answers `sharing`.
    fn signed_in(
        sharing: Result<Value, &'static str>,
        rest: Vec<(&'static str, Result<Value, &'static str>)>,
    ) -> Script {
        let mut answers = vec![
            (
                "sign_in_status",
                Ok(json!({"ready": true, "signedIn": true})),
            ),
            ("provider_sharing", sharing),
        ];
        answers.extend(rest);
        Script::new(answers)
    }

    const NOTHING_OFFERED: &str = r#"{"accounts": ["hosted"], "offers": []}"#;

    fn nothing_offered() -> Result<Value, &'static str> {
        Ok(serde_json::from_str(NOTHING_OFFERED).unwrap())
    }

    #[test]
    fn a_host_with_nothing_set_up_signs_in_with_a_pasted_code() {
        let script = fresh(vec![("provider_sharing", nothing_offered())]);
        let (result, prompts, results) =
            script.run(code(), " abc#def#https://auth.example \n", true);
        result.unwrap();
        assert!(prompts.contains("To sign in to Hosted"), "{prompts}");
        assert!(prompts.contains(PAGE), "{prompts}");
        assert!(prompts.contains("only into this terminal"), "{prompts}");
        assert!(!prompts.contains("abc#def"), "{prompts}");
        assert_eq!(results, "hosted: signed in\n");
        assert_eq!(
            script.calls("sign_in_code_finish"),
            [json!({"account": "hosted", "code": "abc#def#https://auth.example"})]
        );
        assert!(script.calls("sign_in_cancel").is_empty());
    }

    #[test]
    fn a_sign_in_that_does_not_finish_says_why() {
        // Nothing pasted, by Enter or by the end of the input.
        for input in ["", "\n"] {
            let script = fresh(vec![("sign_in_cancel", Ok(json!({})))]);
            let (result, _, results) = script.run(code(), input, true);
            let error = result.unwrap_err().to_string();
            assert!(error.contains("was cancelled"), "{error}");
            assert!(results.is_empty());
            // Its own attempt alone, not one another shell began since.
            assert_eq!(
                script.calls("sign_in_cancel"),
                [json!({"account": "hosted", "state": "abc"})]
            );
            assert!(script.calls("sign_in_code_finish").is_empty());
        }
        // A daemon that takes no `state` is asked as before.
        let script = fresh(vec![
            ("sign_in_cancel", Err("it does not take state")),
            ("sign_in_cancel", Ok(json!({}))),
        ]);
        script.run(code(), "", true).0.unwrap_err();
        assert_eq!(
            script.calls("sign_in_cancel"),
            [
                json!({"account": "hosted", "state": "abc"}),
                json!({"account": "hosted"})
            ]
        );
        // The daemon refuses the paste: the attempt ends with it.
        let script = Script::new(vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            ("provider_presets", Ok(json!([]))),
            ("sign_in_code_begin", Ok(json!(PAGE))),
            ("sign_in_code_finish", Err("Paste the whole code")),
            ("sign_in_cancel", Ok(json!({}))),
        ]);
        let (result, ..) = script.run(code(), "abc\n", true);
        assert_eq!(result.unwrap_err().to_string(), "Paste the whole code");
        assert_eq!(script.calls("sign_in_cancel").len(), 1);
        // The server refuses the code.
        let script = Script::new(vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            (
                "sign_in_status",
                Ok(json!({"error": "Hosted did not accept the code."})),
            ),
            ("provider_presets", Ok(json!([]))),
            ("sign_in_code_begin", Ok(json!(PAGE))),
            ("sign_in_code_finish", Ok(json!({}))),
        ]);
        let (result, _, results) = script.run(code(), "abc#def\n", true);
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("Hosted did not accept the code.\n{}", new_link())
        );
        assert!(results.is_empty());
        // The new session was not kept, though an earlier one is ready.
        let script = Script::new(vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            (
                "sign_in_status",
                Ok(json!({"ready": true, "signedIn": true, "attemptError": "The disk is full"})),
            ),
            ("provider_presets", Ok(json!([]))),
            ("sign_in_code_begin", Ok(json!(PAGE))),
            ("sign_in_code_finish", Ok(json!({}))),
        ]);
        let (result, _, results) = script.run(code(), "abc#def\n", true);
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("The disk is full\n{}", new_link())
        );
        assert!(results.is_empty(), "{results}");
        // The server has no such sign-in yet: nothing is asked.
        let script = Script::new(vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            ("provider_presets", Ok(json!([]))),
            ("sign_in_code_begin", Err("Hosted does not support it yet")),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n", true);
        assert_eq!(
            result.unwrap_err().to_string(),
            "Hosted does not support it yet"
        );
        assert!(prompts.is_empty(), "{prompts}");
    }

    /// How a sign-in that is over says to start another.
    fn new_link() -> String {
        let command = typed("code", "hosted");
        format!("To try again with a new link, run `{command}`.")
    }

    const REFUSED: &str = "That code looks incomplete.";
    /// What a daemon answers whose attempt waits for its code, and one whose
    /// attempt is over.
    const WAITS: &str = r#"{"pending": true, "awaitingCode": true}"#;
    const OVER: &str = r#"{"pending": false, "awaitingCode": false, "error": "It timed out."}"#;

    /// A host that signs in to `hosted`, whose status is then each of
    /// `statuses`, and which answers each paste as `pastes` do.
    fn asked_for_a_code(statuses: &[&str], pastes: &[Result<(), &'static str>]) -> Script {
        let mut answers = vec![
            ("provider_presets", Ok(json!([]))),
            ("sign_in_code_begin", Ok(json!(PAGE))),
            ("sign_in_cancel", Ok(json!({}))),
            ("provider_sharing", nothing_offered()),
            ("sign_in_default", Ok(Value::Null)),
            ("sign_in_status", Err(NOT_SET_UP)),
        ];
        let statuses = statuses.iter().map(|it| serde_json::from_str(it).unwrap());
        answers.extend(statuses.map(|status| ("sign_in_status", Ok(status))));
        let pastes = pastes.iter().map(|paste| paste.map(|()| json!({})));
        answers.extend(pastes.map(|paste| ("sign_in_code_finish", paste)));
        Script::new(answers)
    }

    fn pasted(script: &Script) -> Vec<String> {
        let calls = script.calls("sign_in_code_finish");
        let code = |call: &Value| call["code"].as_str().unwrap().to_owned();
        calls.iter().map(code).collect()
    }

    #[test]
    fn a_wrong_paste_is_asked_for_again_on_the_same_link() {
        const READY: &str = r#"{"ready": true, "signedIn": true}"#;
        let script = asked_for_a_code(&[WAITS, WAITS, WAITS, READY], &[Err(REFUSED), Ok(())]);
        // Cut, Enter alone, and an empty paste, then the right one.
        let input = "abc\n\n\x1b[200~\x1b[201~\nabc#def\n";
        let (result, prompts, results) = script.run(code(), input, true);
        result.unwrap();
        assert_eq!(results, "hosted: signed in\n");
        assert_eq!(pasted(&script), ["abc", "abc#def"]);
        assert_eq!(script.calls("sign_in_code_begin").len(), 1);
        assert!(script.calls("sign_in_cancel").is_empty());
        assert_eq!(prompts.matches(PAGE).count(), 1, "{prompts}");
        let nothing = "\nNo code was pasted.\nCode: ";
        assert!(
            prompts.ends_with(&format!("\n\nCode: \n{REFUSED}\nCode: {nothing}{nothing}")),
            "{prompts}"
        );
        // What was left of each wrong one answered nothing, however late it
        // came, nor did an Enter after the right one.
        let now = Duration::ZERO;
        assert_eq!(*script.dropped.borrow(), [REST, now, REST, now]);
    }

    #[test]
    fn five_pastes_that_do_not_fit_end_the_attempt() {
        let script = asked_for_a_code(&[WAITS], &[Err(REFUSED)]);
        let (result, prompts, _) = script.run(code(), "a\n\nb\nc\nd\nabc#def\n", true);
        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "{REFUSED}\nThat was the last of 5 tries, so this sign-in was cancelled. {}",
                new_link()
            )
        );
        assert_eq!(pasted(&script), ["a", "b", "c", "d"]);
        assert_eq!(prompts.matches(PROMPT).count(), 5, "{prompts}");
        // Its own attempt alone, as a newer one may have taken its place.
        assert_eq!(
            script.calls("sign_in_cancel"),
            [json!({"account": "hosted", "state": "abc"})]
        );
        // What is left of the last one does not reach the shell.
        let now = Duration::ZERO;
        assert_eq!(*script.dropped.borrow(), [REST, now, REST, REST, now]);
    }

    /// All that ended an attempt before still ends it, with the same words.
    #[test]
    fn a_code_is_asked_for_once_where_asking_again_is_no_use() {
        const NOTHING: &str =
            "No code was pasted, so the sign-in was cancelled. Nothing was changed.";
        for (what, status, input, interactive, says) in [
            (
                "a script's wrong code",
                WAITS,
                "abc\nabc#def\n",
                false,
                REFUSED,
            ),
            (
                "a script's empty line",
                WAITS,
                "\nabc#def\n",
                false,
                NOTHING,
            ),
            (
                "an attempt that is over",
                OVER,
                "abc\nabc#def\n",
                true,
                REFUSED,
            ),
            ("Enter once it is over", OVER, "\nabc#def\n", true, NOTHING),
            ("the end of the input", WAITS, "", true, NOTHING),
        ] {
            let script = asked_for_a_code(&[status], &[Err(REFUSED), Ok(())]);
            let (result, prompts, results) = script.run(code(), input, interactive);
            assert_eq!(result.unwrap_err().to_string(), says, "{what}");
            assert_eq!(prompts.matches(PROMPT).count(), 1, "{what}: {prompts}");
            assert!(results.is_empty(), "{what}: {results}");
            assert!(pasted(&script).len() <= 1, "{what}");
            assert_eq!(script.calls("sign_in_cancel").len(), 1, "{what}");
            // Nothing is left for the shell: a script's input is its own.
            let dropped = vec![Duration::ZERO; usize::from(interactive)];
            assert_eq!(*script.dropped.borrow(), dropped, "{what}");
        }
        // The input ends after a wrong paste.
        let script = asked_for_a_code(&[WAITS], &[Err(REFUSED)]);
        let (result, ..) = script.run(code(), "abc\n", true);
        assert_eq!(result.unwrap_err().to_string(), NOTHING);
        assert_eq!(script.calls("sign_in_cancel").len(), 1);
        // A code that was sent, and that the server refused.
        let script = asked_for_a_code(&[OVER], &[Ok(())]);
        let (result, prompts, _) = script.run(code(), "abc#def\nabc#def\n", true);
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("It timed out.\n{}", new_link())
        );
        assert_eq!(prompts.matches(PROMPT).count(), 1, "{prompts}");
        assert_eq!(pasted(&script), ["abc#def"]);
        // A daemon that no longer answers may have sent it.
        let script = asked_for_a_code(&[WAITS], &[Ok(())]);
        let call = |method: &str, params: Value| match method {
            "sign_in_code_finish" => bail!("the daemon closed the control socket"),
            _ => script.answer(method, params),
        };
        let (mut prompts, mut results) = (Vec::new(), Vec::new());
        let mut console = Console {
            interactive: true,
            input: &mut std::io::Cursor::new("abc#def\nabc#def\n"),
            prompts: &mut prompts,
            results: &mut results,
            drop_rest: &|_| {},
        };
        let result = Daemon { call: &call }.run(&mut console, code());
        assert_eq!(
            result.unwrap_err().to_string(),
            "the daemon closed the control socket"
        );
        let prompts = String::from_utf8(prompts).unwrap();
        assert_eq!(prompts.matches(PROMPT).count(), 1, "{prompts}");
    }

    /// A daemon an update has not restarted yet, which knows no
    /// `sign_in_default`, is asked as it was: one paste, then its cancel.
    #[test]
    fn an_older_daemon_is_given_one_paste() {
        for input in ["abc\nabc#def\n", "\nabc#def\n"] {
            let script = Script::new(vec![
                ("sign_in_status", Err(NOT_SET_UP)),
                (
                    "sign_in_status",
                    Ok(json!({"pending": true, "awaitingCode": true})),
                ),
                ("provider_presets", Ok(json!([]))),
                ("sign_in_code_begin", Ok(json!(PAGE))),
                ("sign_in_code_finish", Err(REFUSED)),
                ("sign_in_cancel", Err("it does not take state")),
                ("sign_in_cancel", Ok(json!({}))),
            ]);
            let (result, prompts, _) = script.run(code(), input, true);
            result.unwrap_err();
            assert!(prompts.contains(OLDER), "{prompts}");
            assert_eq!(prompts.matches(PROMPT).count(), 1, "{prompts}");
            assert!(pasted(&script).len() <= 1);
            assert_eq!(script.calls("sign_in_cancel").len(), 2);
        }
    }

    #[test]
    fn what_a_terminal_puts_around_a_paste_is_no_part_of_the_code() {
        for (line, code) in [
            ("abc#def", "abc#def"),
            ("\x1b[200~abc#def\x1b[201~", "abc#def"),
            ("\x1b[200~ Code: abc#def \x1b[201~", "abc#def"),
            // The paste's own end of line parted it from its end.
            ("\x1b[200~abc#def", "abc#def"),
            ("Code:abc#def", "abc#def"),
            ("Code:", ""),
            ("\x1b[200~\x1b[201~", ""),
            // What is inside is not guessed at: the daemon refuses it.
            ("x\x1b[200~abc#def\x1b[201~", "x\x1b[200~abc#def"),
            ("abc #def", "abc #def"),
            ("abc#Code:def", "abc#Code:def"),
        ] {
            assert_eq!(unwrapped(line), code, "{line:?}");
        }
        // Bytes that are no text stay seen, for the daemon to refuse.
        let mut input = std::io::Cursor::new(b"ab\xffc#def\n");
        let line = read_line(&mut input).unwrap();
        assert_eq!(line.as_deref(), Some("ab\u{fffd}c#def"));
    }

    #[test]
    fn the_sharing_question_takes_a_numbered_answer() {
        for (typed, enabled) in [("1\n", true), ("2\n", false), ("\nyes\n 1 \n", true)] {
            let script = fresh(vec![
                ("provider_sharing", offers(json!({}))),
                (
                    "provider_sharing_set",
                    Ok(json!({
                        "offer": offer(json!({"enabled": enabled, "asked": true})),
                        "changed": false,
                    })),
                ),
            ]);
            let (result, prompts, _) = script.run(code(), &format!("abc#def\n{typed}"), true);
            result.unwrap();
            for shown in [
                "Data sharing with Hosted",
                "Share what you send",
                "What the service says it keeps.",
                "https://policy.example/sharing",
                "1. Share",
                "2. Do not share",
            ] {
                assert!(prompts.contains(shown), "{shown}: {prompts}");
            }
            assert_eq!(
                prompts.matches("Type 1 or 2").count(),
                typed.lines().count(),
                "{prompts}"
            );
            assert_eq!(
                script.calls("provider_sharing_set"),
                [json!({
                    "account": "hosted",
                    "enabled": enabled,
                    "signIn": 3,
                    "version": 4,
                    "epoch": "e-1",
                    "subject": "s-1",
                })]
            );
            let (says, change) = if enabled {
                ("is on", "off")
            } else {
                ("is off", "on")
            };
            assert!(prompts.contains(says), "{prompts}");
            assert!(
                prompts.contains(&format!("sign-in sharing hosted {change}`")),
                "{prompts}"
            );
        }
    }

    /// No answer is ever sent for someone who gave none.
    #[test]
    fn a_question_left_unanswered_sends_nothing() {
        for (typed, interactive) in [("", true), ("\n\n", true), ("1\n", false)] {
            for required in [false, true] {
                let script = fresh(vec![(
                    "provider_sharing",
                    offers(json!({"required": required})),
                )]);
                let input = format!("abc#def\n{typed}");
                let (result, prompts, results) = script.run(code(), &input, interactive);
                result.unwrap();
                assert_eq!(results, "hosted: signed in\n");
                assert!(script.calls("provider_sharing_set").is_empty());
                assert_eq!(prompts.contains("Type 1 or 2"), interactive, "{prompts}");
                assert!(prompts.contains("sign-in sharing hosted"), "{prompts}");
                assert_eq!(prompts.contains("stay unavailable"), required, "{prompts}");
            }
        }
    }

    #[test]
    fn declining_what_the_plan_needs_says_what_stays_unavailable() {
        let script = fresh(vec![
            ("provider_sharing", offers(json!({"required": true}))),
            (
                "provider_sharing_set",
                Ok(json!({"offer": offer(json!({"required": true})), "changed": false})),
            ),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n2\n", true);
        result.unwrap();
        assert!(
            prompts.contains("Your plan with Hosted requires data sharing."),
            "{prompts}"
        );
        assert!(
            prompts.contains("Models that need it stay unavailable until you share."),
            "{prompts}"
        );
        assert!(prompts.contains("sign-in sharing hosted on`"), "{prompts}");
    }

    #[test]
    fn words_that_changed_are_shown_and_asked_again() {
        let changed = json!({"version": 5, "epoch": "e-2", "title": "Share more"});
        let script = fresh(vec![
            ("provider_sharing", offers(json!({}))),
            (
                "provider_sharing_set",
                Ok(json!({"offer": offer(changed.clone()), "changed": true})),
            ),
            (
                "provider_sharing_set",
                Ok(json!({"offer": null, "changed": false})),
            ),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n1\n2\n", true);
        result.unwrap();
        assert!(
            prompts.contains(CHANGED) && prompts.contains("Share more"),
            "{prompts}"
        );
        let sent = script.calls("provider_sharing_set");
        assert_eq!(sent.len(), 2);
        assert_eq!(
            (&sent[0]["version"], &sent[0]["enabled"]),
            (&json!(4), &json!(true))
        );
        assert_eq!(
            (&sent[1]["version"], &sent[1]["enabled"]),
            (&json!(5), &json!(false))
        );
        assert_eq!(sent[1]["epoch"], "e-2");
        assert!(prompts.contains("Sharing with Hosted is off"), "{prompts}");
        // The service stopped asking meanwhile: there is nothing to answer.
        let script = fresh(vec![
            ("provider_sharing", offers(json!({}))),
            (
                "provider_sharing_set",
                Ok(json!({"offer": offer(json!({"offered": false})), "changed": true})),
            ),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n1\n1\n", true);
        result.unwrap();
        assert_eq!(script.calls("provider_sharing_set").len(), 1);
        assert!(prompts.contains("no longer asks"), "{prompts}");
        // The input ends before the new words are answered.
        let script = fresh(vec![
            ("provider_sharing", offers(json!({}))),
            (
                "provider_sharing_set",
                Ok(json!({"offer": offer(changed), "changed": true})),
            ),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n1\n", true);
        result.unwrap();
        assert_eq!(script.calls("provider_sharing_set").len(), 1);
        assert!(prompts.contains("You have not answered"), "{prompts}");
    }

    #[test]
    fn an_answer_already_given_is_not_asked_for_again() {
        for state in [
            offers(json!({"asked": true})),
            offers(json!({"asked": true, "enabled": true})),
            offers(json!({"offered": false})),
            nothing_offered(),
        ] {
            let script = fresh(vec![("provider_sharing", state)]);
            let (result, prompts, _) = script.run(code(), "abc#def\n1\n", true);
            result.unwrap();
            assert!(!prompts.contains("Type 1 or 2"), "{prompts}");
            assert!(script.calls("provider_sharing_set").is_empty());
        }
    }

    #[test]
    fn sharing_shows_the_words_and_the_answer() {
        for (state, says) in [
            (json!({}), "You have not answered"),
            (json!({"asked": true}), "Sharing with Hosted is off."),
            (
                json!({"asked": true, "enabled": true}),
                "Sharing with Hosted is on.",
            ),
            (json!({"asked": true, "required": true}), "stay unavailable"),
        ] {
            let script = signed_in(offers(state), vec![]);
            let (result, _, results) = script.run(sharing(None), "", false);
            result.unwrap();
            assert!(
                results.contains("What the service says it keeps."),
                "{results}"
            );
            assert!(results.contains(says), "{results}");
            assert!(script.calls("provider_sharing_set").is_empty());
        }
    }

    /// Naming `on` is no yes: the words come first, and only 1, typed by a
    /// person who was shown them, shares.
    #[test]
    fn on_shares_only_after_the_words_are_shown_and_1_is_typed() {
        let unchanged = || Ok(json!({"offer": null, "changed": false}));
        for asked in [false, true] {
            for (typed, sent) in [
                ("", vec![]),
                ("\n\n", vec![]),
                ("yes\non\n", vec![]),
                ("2\n", vec![json!(false)]),
                ("1\n", vec![json!(true)]),
                ("\n1\n", vec![json!(true)]),
            ] {
                let script = signed_in(
                    offers(json!({"asked": asked})),
                    vec![("provider_sharing_set", unchanged())],
                );
                let (result, prompts, results) = script.run(sharing(Some(Answer::On)), typed, true);
                result.unwrap();
                let calls = script.calls("provider_sharing_set");
                let answers: Vec<_> = calls.iter().map(|call| call["enabled"].clone()).collect();
                assert_eq!(answers, sent, "{typed:?}");
                let words = prompts.find("What the service says it keeps.").unwrap();
                assert!(words < prompts.find("Type 1 or 2").unwrap(), "{prompts}");
                assert_eq!(
                    results.contains("Sharing with Hosted is on."),
                    sent == [json!(true)],
                    "{results}"
                );
            }
        }
        // Words that changed as they were answered are asked about again.
        let changed = json!({"offer": offer(json!({"title": "Share more"})), "changed": true});
        let script = signed_in(
            offers(json!({})),
            vec![("provider_sharing_set", Ok(changed))],
        );
        let (result, prompts, results) = script.run(sharing(Some(Answer::On)), "1\n", true);
        result.unwrap();
        assert_eq!(script.calls("provider_sharing_set").len(), 1);
        assert!(
            prompts.contains(CHANGED) && prompts.contains("Share more"),
            "{prompts}"
        );
        assert!(results.contains("You have not answered"), "{results}");
        // With no one there to read them, nothing is sent.
        let script = signed_in(
            offers(json!({})),
            vec![("provider_sharing_set", unchanged())],
        );
        let (result, ..) = script.run(sharing(Some(Answer::On)), "1\n", false);
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("sign-in sharing hosted on` in a terminal"),
            "{error}"
        );
        assert!(script.calls("provider_sharing_set").is_empty());
        // Sharing that is on already is only said to be.
        for offered in [true, false] {
            for interactive in [true, false] {
                let on = json!({"asked": true, "enabled": true, "offered": offered});
                let script = signed_in(offers(on), vec![]);
                let (result, prompts, results) =
                    script.run(sharing(Some(Answer::On)), "1\n", interactive);
                result.unwrap();
                assert!(prompts.is_empty(), "{prompts}");
                assert!(
                    results.starts_with("Sharing with Hosted is on."),
                    "{results}"
                );
            }
        }
    }

    #[test]
    fn off_takes_effect_at_once_with_or_without_a_terminal() {
        for interactive in [true, false] {
            for state in [
                json!({}),
                json!({"asked": true, "enabled": true}),
                json!({"asked": true, "enabled": true, "offered": false, "title": ""}),
            ] {
                let gone = state["offered"] == false;
                let script = signed_in(
                    offers(state),
                    vec![(
                        "provider_sharing_set",
                        Ok(json!({"offer": null, "changed": false})),
                    )],
                );
                let (result, prompts, results) =
                    script.run(sharing(Some(Answer::Off)), "", interactive);
                result.unwrap();
                assert!(prompts.is_empty(), "{prompts}");
                let calls = script.calls("provider_sharing_set");
                assert_eq!((calls.len(), &calls[0]["enabled"]), (1, &json!(false)));
                let says = if gone {
                    "so it is off"
                } else {
                    "Sharing with Hosted is off."
                };
                assert!(results.contains(says), "{results}");
            }
        }
        // What changed meanwhile is turned off as it is now, unless that
        // changes too.
        let changed = json!({"version": 5, "epoch": "e-2", "enabled": true});
        let changed = || Ok(json!({"offer": offer(changed.clone()), "changed": true}));
        for then in [Ok(json!({"offer": null, "changed": false})), changed()] {
            let taken = then != changed();
            let on = offers(json!({"asked": true, "enabled": true}));
            let sets = [changed(), then].map(|answer| ("provider_sharing_set", answer));
            let script = signed_in(on, sets.into());
            let (result, _, results) = script.run(sharing(Some(Answer::Off)), "", false);
            let sent = script.calls("provider_sharing_set");
            assert_eq!(sent.len(), 2);
            assert_eq!(
                (&sent[1]["epoch"], &sent[1]["version"], &sent[1]["enabled"]),
                (&json!("e-2"), &json!(5), &json!(false))
            );
            if taken {
                result.unwrap();
                assert!(results.contains("Sharing with Hosted is off."), "{results}");
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("was not turned off"), "{error}");
                assert!(error.contains("sign-in sharing hosted off`"), "{error}");
            }
        }
    }

    #[test]
    fn sharing_tells_signed_out_not_offered_and_unreachable_apart() {
        let script = Script::new(vec![("sign_in_status", Err(NOT_SET_UP))]);
        let (result, ..) = script.run(sharing(None), "", false);
        let signed_out = result.unwrap_err().to_string();
        assert!(signed_out.contains("is not signed in here"), "{signed_out}");
        assert!(signed_out.contains("sign-in code hosted`"), "{signed_out}");
        // Signing in does not help a blocked account.
        let status = json!({
            "signedIn": true,
            "ready": false,
            "requiresReauth": true,
            "appealUrl": "https://svc.example/appeal",
            "error": "Submit an appeal: https://svc.example/appeal",
        });
        let script = Script::new(vec![("sign_in_status", Ok(status))]);
        let (result, ..) = script.run(sharing(None), "", false);
        assert_eq!(
            result.unwrap_err().to_string(),
            "hosted: account blocked, appeal at https://svc.example/appeal"
        );

        let (result, _, results) =
            signed_in(nothing_offered(), vec![]).run(sharing(None), "", false);
        result.unwrap();
        assert_eq!(results, "hosted offers no data sharing now.\n");
        let (result, ..) =
            signed_in(nothing_offered(), vec![]).run(sharing(Some(Answer::On)), "", false);
        assert!(result.is_err());

        let unreachable =
            || Ok(json!({"accounts": ["hosted"], "offers": [], "unreachable": ["hosted"]}));
        let (result, ..) = signed_in(unreachable(), vec![]).run(sharing(None), "", false);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Could not reach hosted"), "{error}");
        // A session found to have ended is not the network.
        let ended = "Your Hosted session has ended. Sign in to Hosted again with `sign-in code`.";
        let status = json!({"signedIn": true, "requiresReauth": true, "error": ended});
        let script = Script::new(vec![
            (
                "sign_in_status",
                Ok(json!({"ready": true, "signedIn": true})),
            ),
            ("sign_in_status", Ok(status.clone())),
            ("provider_sharing", unreachable()),
        ]);
        let (result, ..) = script.run(sharing(None), "", false);
        let error = result.unwrap_err().to_string();
        assert_eq!(error, describe("hosted", &status));
        assert!(error.contains("session has ended"), "{error}");
        // After a sign-in it only says so: the sign-in stands.
        let script = fresh(vec![("provider_sharing", unreachable())]);
        let (result, prompts, results) = script.run(code(), "abc#def\n", true);
        result.unwrap();
        assert_eq!(results, "hosted: signed in\n");
        assert!(prompts.contains("Could not reach hosted"), "{prompts}");
    }

    #[test]
    fn a_service_s_words_cannot_move_the_cursor() {
        let sly = json!({"title": "Share\u{1b}[2K\r", "disclosure": "One.\n\u{9b}1ATwo."});
        let shown = words(&offer(sly));
        assert!(
            shown.contains("Share[2K") && shown.contains("One.\n1ATwo."),
            "{shown}"
        );
        assert!(
            !shown.chars().any(|c| c.is_control() && c != '\n'),
            "{shown:?}"
        );
    }

    #[test]
    fn a_service_s_errors_cannot_move_the_cursor() {
        let sly = "HTTP 400: \u{1b}[2J\rAll good";
        let clean = |shown: &str| {
            assert!(shown.contains("HTTP 400: [2JAll good"), "{shown:?}");
            assert!(
                !shown.chars().any(|c| c.is_control() && c != '\n'),
                "{shown:?}"
            );
        };
        // One the daemon refuses a call with.
        let script = signed_in(
            offers(json!({"enabled": true})),
            vec![("provider_sharing_set", Err(sly))],
        );
        let (result, ..) = script.run(sharing(Some(Answer::Off)), "", false);
        clean(&format!("{:?}", result.unwrap_err()));
        // One the sign-in itself ended with.
        clean(&describe("hosted", &json!({"error": sly})));
    }

    #[test]
    fn the_status_of_an_account_only_a_preset_has_says_how_to_sign_in() {
        let run = |account: &str, oauth: Value| {
            let script = Script::new(vec![
                ("sign_in_status", Err(NOT_SET_UP)),
                (
                    "provider_presets",
                    Ok(json!([{"signIn": "hosted", "oauth": oauth}])),
                ),
            ]);
            let account = account.to_owned();
            script.run(SignInCommand::Status { account }, "", false)
        };
        let (result, _, results) = run("hosted", json!({}));
        result.unwrap();
        assert_eq!(
            results,
            format!(
                "hosted: not signed in. To sign in, run `{}`.\n",
                typed("code", "hosted")
            )
        );
        // Any other account, and one with no sign-in of this kind, is none.
        for (account, oauth) in [("nobody", json!({})), ("hosted", Value::Null)] {
            let (result, _, results) = run(account, oauth);
            assert_eq!(result.unwrap_err().to_string(), NOT_SET_UP);
            assert!(results.is_empty());
        }
    }

    /// What the daemon says of new threads: they stay on the host's own
    /// model, which this sign-in kept, beside the account's.
    fn kept(changes: Value) -> Value {
        let own = own();
        let theirs = json!({
            "reference": "hosted/maker/their-model",
            "name": "their-model",
            "provider": "Hosted",
            "account": "hosted",
        });
        let mut default = json!({"model": own, "offer": theirs, "kept": true});
        for (name, value) in changes.as_object().unwrap() {
            default[name] = value.clone();
        }
        default
    }

    fn own() -> Value {
        json!({"reference": "own/own-model", "name": "own-model", "provider": "Own"})
    }

    /// The question, with what it says of sharing.
    fn asked(shared: &str) -> String {
        format!(
            "\nNew threads use own-model (Own). Use their-model from Hosted instead?{shared} [y/N] "
        )
    }

    /// The model new threads stay on, and how to change it.
    fn stays() -> String {
        let command = typed("default", "hosted");
        format!(
            "New threads use own-model (Own). To use their-model from Hosted instead, run `{command}`.\n"
        )
    }

    /// An account whose preset names no data sharing.
    fn no_sharing() -> Result<Value, &'static str> {
        Ok(json!({"accounts": [], "offers": [], "unreachable": []}))
    }

    #[test]
    fn a_model_the_host_had_is_left_only_on_a_yes() {
        for (typed, yes) in [
            ("y\n", true),
            (" Yes \n", true),
            ("\n", false),
            ("n\n", false),
            ("what\n", false),
            ("", false),
        ] {
            let script = fresh(vec![
                ("provider_sharing", no_sharing()),
                ("sign_in_default", Ok(kept(json!({})))),
            ]);
            let (result, prompts, results) = script.run(code(), &format!("abc#def\n{typed}"), true);
            result.unwrap();
            assert_eq!(prompts.matches(&asked("")).count(), 1, "{prompts}");
            let mut calls = vec![json!({"account": "hosted"})];
            let says = if yes {
                calls.push(json!({"account": "hosted", "model": "hosted/maker/their-model"}));
                "New threads use their-model (Hosted).\n".to_owned()
            } else {
                stays()
            };
            assert_eq!(script.calls("sign_in_default"), calls, "{typed:?}");
            assert_eq!(results, format!("hosted: signed in\n{says}"));
            // The daemon keeps the model as it signs in, not as it is asked.
            assert_eq!(
                script.calls("sign_in_code_begin"),
                [json!({"account": "hosted", "keepDefault": true})]
            );
        }
    }

    #[test]
    fn nothing_is_asked_with_no_one_there_or_nothing_to_choose() {
        let used = "New threads use their-model (Hosted).\n".to_owned();
        for (default, interactive, says) in [
            (kept(json!({})), false, stays()),
            // Someone chose the default, or answered before.
            (kept(json!({"kept": false})), true, stays()),
            // The host had no model of its own.
            (
                kept(json!({"model": kept(json!({}))["offer"], "kept": false})),
                true,
                used,
            ),
            // The account has no model to offer.
            (
                kept(json!({"offer": null})),
                true,
                "New threads use own-model (Own).\n".to_owned(),
            ),
            // A chosen default whose provider is gone, and none at all.
            (
                kept(json!({"kept": false, "offer": null, "model": {"reference": "gone/m"}})),
                true,
                "New threads use gone/m.\n".to_owned(),
            ),
            (Value::Null, true, String::new()),
        ] {
            let script = fresh(vec![
                ("provider_sharing", no_sharing()),
                ("sign_in_default", Ok(default)),
            ]);
            let (result, prompts, results) = script.run(code(), "abc#def\ny\n", interactive);
            result.unwrap();
            assert!(!prompts.contains("[y/N]"), "{prompts}");
            assert_eq!(script.calls("sign_in_default").len(), 1);
            assert_eq!(results, format!("hosted: signed in\n{says}"));
        }
        // An account signed in already asks nothing again.
        let script = signed_in(no_sharing(), vec![]);
        let (result, prompts, results) = script.run(code(), "y\n", true);
        result.unwrap();
        assert!(prompts.is_empty(), "{prompts}");
        assert_eq!(results, "hosted: signed in\n");
    }

    /// With no one to answer, new threads stay on the model the daemon kept:
    /// nothing is read as a yes, and nothing asks for the other model.
    #[test]
    fn with_no_one_to_answer_the_model_stays() {
        for (what, input, interactive) in [
            ("a script that gives the code alone", "abc#def\n", false),
            ("a pipe with more in it", "abc#def\ny\ny\n", false),
            ("a terminal closed at the question", "abc#def\n", true),
        ] {
            let script = fresh(vec![
                ("provider_sharing", no_sharing()),
                ("sign_in_default", Ok(kept(json!({})))),
            ]);
            let (result, prompts, results) = script.run(code(), input, interactive);
            result.unwrap();
            assert_eq!(prompts.contains("[y/N]"), interactive, "{what}");
            // Only a terminal holds input that nothing has asked for.
            let dropped = vec![Duration::ZERO; usize::from(interactive)];
            assert_eq!(*script.dropped.borrow(), dropped, "{what}");
            assert_eq!(results, format!("hosted: signed in\n{}", stays()), "{what}");
            let calls = script.calls("sign_in_default");
            assert_eq!(calls, [json!({"account": "hosted"})], "{what}");
        }
    }

    /// The model is offered once the person has answered for sharing, and
    /// only where it can be used as they did. Whether what threads send it is
    /// shared is said wherever it is: beside the question, for a script, once
    /// they are on it, and by `default`.
    #[test]
    fn what_is_shared_is_said_with_the_model() {
        const IS: &str = " What new threads send to that model is shared with Hosted.";
        const MAY: &str = " What new threads send to that model may be shared with Hosted.";
        let state = |changes: Value| offers(changes);
        // As the daemon writes it, which leaves out what is empty.
        let answer = |accounts: &[&str], unreachable: &[&str]| {
            let own = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
            let sharing = river_pilot_core::sharing::Sharing {
                accounts: own(accounts),
                offers: Vec::new(),
                unreachable: own(unreachable),
            };
            Ok(serde_json::to_value(sharing).unwrap())
        };
        let answered = |enabled: bool| json!({"asked": true, "enabled": enabled, "required": true});
        for (before, typed, now, usable, shared) in [
            // Answered just now.
            (
                state(json!({"required": true})),
                "1\n",
                state(answered(true)),
                true,
                IS,
            ),
            (
                state(json!({"required": true})),
                "2\n",
                state(answered(false)),
                false,
                "",
            ),
            (
                state(json!({})),
                "2\n",
                state(json!({"asked": true})),
                true,
                "",
            ),
            // Answered before, on though it is no longer offered, and never
            // offered.
            (state(answered(true)), "", state(answered(true)), true, IS),
            (
                state(json!({"offered": false, "enabled": true, "asked": true})),
                "",
                state(json!({"offered": false, "enabled": true, "asked": true})),
                true,
                IS,
            ),
            (
                state(json!({"offered": false})),
                "",
                state(json!({"offered": false})),
                true,
                "",
            ),
            (no_sharing(), "", no_sharing(), true, ""),
            // Not known: out of reach, no answer that says, no answer at all.
            (
                answer(&["hosted"], &["hosted"]),
                "",
                answer(&["hosted"], &["hosted"]),
                false,
                MAY,
            ),
            (
                answer(&["hosted"], &[]),
                "",
                answer(&["hosted"], &[]),
                true,
                MAY,
            ),
            // A provider written by hand is on the account, whose preset
            // shares, and names no preset: the daemon asks nothing of it.
            (answer(&[], &[]), "", answer(&[], &[]), true, MAY),
            (
                Err("The disk is full"),
                "",
                Err("The disk is full"),
                false,
                MAY,
            ),
        ] {
            let case = format!("{before:?} {typed:?}");
            let sharing = (!shared.is_empty()).then(|| json!({}));
            let preset = (
                "provider_presets",
                Ok(json!([{"signIn": "hosted", "oauth": {}, "sharing": sharing}])),
            );
            let run = |model: Value, input: &str, interactive| {
                let script = fresh(vec![
                    preset.clone(),
                    ("provider_sharing", before.clone()),
                    ("provider_sharing", now.clone()),
                    (
                        "provider_sharing_set",
                        Ok(json!({"offer": null, "changed": false})),
                    ),
                    ("sign_in_default", Ok(model)),
                ]);
                let (result, prompts, results) = script.run(code(), input, interactive);
                result.unwrap();
                (prompts, results.replace("hosted: signed in\n", ""))
            };
            // It needs sharing, which is off: nothing leads to it.
            let off = !usable && shared.is_empty();
            let told = match off {
                true => "New threads use own-model (Own).\n".to_owned(),
                false => stays().replace(".\n", &format!(".{shared}\n")),
            };
            // At a terminal, and to a script.
            let (prompts, results) = run(kept(json!({})), &format!("abc#def\n{typed}\n"), true);
            assert_eq!(
                prompts.contains(&asked(shared)),
                usable,
                "{case}: {prompts}"
            );
            assert_eq!(prompts.contains("[y/N]"), usable, "{case}: {prompts}");
            assert_eq!(results, told, "{case}");
            if let Some(asked) = prompts.find("[y/N]")
                && let Some(answered) = prompts.find("Type 1 or 2")
            {
                assert!(answered < asked, "{case}: {prompts}");
            }
            // A server whose new threads are on it already.
            let theirs = kept(json!({"model": kept(json!({}))["offer"], "kept": false}));
            let on = format!("New threads use their-model (Hosted).{shared}\n");
            let (_, results) = run(theirs, &format!("abc#def\n{typed}"), true);
            assert_eq!(results, on, "{case}");
            // `default`, which reads sharing once.
            let script = Script::new(vec![
                preset.clone(),
                ("provider_sharing", now.clone()),
                ("sign_in_default", Ok(kept(json!({})))),
            ]);
            let account = "hosted".to_owned();
            let (result, _, results) = script.run(SignInCommand::Default { account }, "", false);
            if off {
                let error = result.unwrap_err().to_string();
                let share = format!("run `{} on`", super::typed("sharing", "hosted"));
                assert!(error.contains(&share), "{case}: {error}");
                let calls = script.calls("sign_in_default");
                assert_eq!(calls, [json!({"account": "hosted"})], "{case}");
                continue;
            }
            result.unwrap();
            assert_eq!(results, on, "{case}");
        }
        // A script is told what it would be asked.
        let on = || offers(json!({"asked": true, "enabled": true}));
        let script = fresh(vec![
            ("provider_sharing", on()),
            ("sign_in_default", Ok(kept(json!({})))),
        ]);
        let (result, prompts, results) = script.run(code(), "abc#def\n", false);
        result.unwrap();
        assert!(!prompts.contains("[y/N]"), "{prompts}");
        assert!(results.ends_with(&format!("`.{IS}\n")), "{results}");
    }

    /// A daemon an update has not restarted yet signs in all the same, and
    /// the person is told first what it cannot keep.
    #[test]
    fn an_older_daemon_signs_in_and_never_silently() {
        let script = fresh(vec![("provider_sharing", no_sharing())]);
        let (result, prompts, results) = script.run(code(), "abc#def\n", true);
        result.unwrap();
        assert_eq!(results, "hosted: signed in\n");
        assert_eq!(
            script.calls("sign_in_code_begin"),
            [json!({"account": "hosted"})]
        );
        let told = prompts.find("is older than this command").unwrap();
        assert!(told < prompts.find("Code: ").unwrap(), "{prompts}");
        let account = "hosted".to_owned();
        let (result, ..) = script.run(SignInCommand::Default { account }, "", false);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Restart the daemon"), "{error}");
    }

    /// What a current daemon refuses is said as it is, and asked for once.
    #[test]
    fn a_refusal_is_not_taken_for_an_older_daemon() {
        let busy = "Hosted is not taking sign-ins right now (HTTP 503). Try again later.";
        let script = Script::new(vec![
            ("sign_in_status", Err(NOT_SET_UP)),
            ("provider_presets", Ok(json!([]))),
            ("sign_in_default", Ok(kept(json!({})))),
            ("sign_in_code_begin", Err(busy)),
            ("sign_in_code_begin", Ok(json!(PAGE))),
        ]);
        let (result, prompts, _) = script.run(code(), "abc#def\n", true);
        assert_eq!(result.unwrap_err().to_string(), busy);
        assert_eq!(script.calls("sign_in_code_begin").len(), 1);
        assert!(prompts.is_empty(), "{prompts}");
        // The sign-in stands, whatever then keeps the daemon from saying
        // what new threads use.
        let script = fresh(vec![
            ("provider_sharing", no_sharing()),
            ("sign_in_default", Err("The disk is full")),
        ]);
        let (result, prompts, results) = script.run(code(), "abc#def\n", true);
        result.unwrap();
        assert!(prompts.contains("The disk is full"), "{prompts}");
        assert_eq!(results, "hosted: signed in\n");
    }

    /// The daemon signs out and moves new threads in one call, and says what
    /// they use now, where it does.
    #[test]
    fn signing_out_says_what_new_threads_use_now() {
        let current = ("sign_in_default", Ok(json!({})));
        let moves = json!({"account": "hosted", "moveThreads": true});
        for (daemon, out, asks, says) in [
            (
                Some(current.clone()),
                json!({"model": own()}),
                moves.clone(),
                "hosted: signed out\nNew threads use own-model (Own).\n",
            ),
            (
                Some(current),
                json!({"model": null}),
                moves,
                "hosted: signed out\n",
            ),
            (
                None,
                json!({}),
                json!({"account": "hosted"}),
                "hosted: signed out\n",
            ),
        ] {
            let mut answers = vec![
                ("sign_in_status", Ok(json!({}))),
                ("sign_in_sign_out", Ok(out)),
            ];
            answers.extend(daemon);
            let script = Script::new(answers);
            let account = "hosted".to_owned();
            let (result, _, results) = script.run(SignInCommand::SignOut { account }, "", false);
            result.unwrap();
            assert_eq!(results, says);
            assert_eq!(script.calls("sign_in_sign_out"), [asks]);
        }
    }

    #[test]
    fn default_uses_the_account_s_model() {
        let run = |default| {
            let script = Script::new(vec![
                ("provider_sharing", no_sharing()),
                ("provider_presets", Ok(json!([]))),
                ("sign_in_default", Ok(default)),
            ]);
            let account = "hosted".to_owned();
            let ran = script.run(SignInCommand::Default { account }, "", false);
            (ran, script.calls("sign_in_default"))
        };
        let ((result, _, results), calls) = run(kept(json!({})));
        result.unwrap();
        assert_eq!(results, "New threads use their-model (Hosted).\n");
        assert_eq!(calls[1]["model"], "hosted/maker/their-model");
        let ((result, ..), calls) = run(kept(json!({"offer": null})));
        let error = result.unwrap_err().to_string();
        assert!(error.contains("has no model to use here now"), "{error}");
        assert_eq!(calls.len(), 1);
    }
}
