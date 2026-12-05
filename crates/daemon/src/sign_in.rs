//! `river-pilot-daemon sign-in`: a provider's OAuth sign-in from a shell, for a
//! host no River Pilot window reaches. `code` signs in with the code the sign-in
//! server's page shows, which any browser on any device can open: the page
//! is printed, the code is pasted back, and the daemon finishes the sign-in
//! as Settings does. Every command is a call Settings makes, sent over the
//! control socket.

use std::{
    io::{BufRead, Write},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::{Dirs, control};

/// Long enough for a call that asks the sign-in server.
const WAIT: Duration = Duration::from_secs(60);
/// How long a finished code sign-in may take to settle.
const SETTLE: Duration = Duration::from_secs(60);

pub const ABOUT: &str = "Signs this host's daemon in to a provider's account, as Settings → Providers does in a window on this host.

`code <account>` prints the sign-in page, which opens on any device, and reads the code that page shows from stdin. Only accounts whose sign-in server shows a code to copy support it.";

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
    /// Signs out, and asks the sign-in server to end the session.
    SignOut { account: String },
}

pub fn run(dirs: &Dirs, args: SignInArgs) -> Result<()> {
    let daemon = Daemon { dirs };
    match args.command {
        SignInCommand::Status { account } => {
            println!("{}", describe(&account, &daemon.status(&account)?));
            Ok(())
        }
        SignInCommand::Code { account } => {
            let status = daemon.status(&account)?;
            if let Some(reason) = status["unavailable"].as_str() {
                bail!("{reason}");
            }
            if status["ready"] == true {
                println!("{}", describe(&account, &status));
                return Ok(());
            }
            if status["codeSignIn"] != true {
                bail!(
                    "{account} has no sign-in with a code; sign in from a River Pilot window on this host"
                );
            }
            if let Some(notice) = daemon.notice(&account) {
                eprintln!("{notice}\n");
            }
            let page = daemon.call("sign_in_code_begin", &account, json!({}))?;
            let page = page
                .as_str()
                .context("the daemon returned no sign-in page")?;
            eprintln!("Open this page on any device and sign in:\n\n  {page}\n");
            eprint!("Then paste the code the page shows, and press Enter: ");
            std::io::stderr().flush()?;
            let code = read_line(&mut std::io::stdin().lock());
            let code = match code {
                Ok(code) if !code.is_empty() => code,
                result => {
                    let _ = daemon.call("sign_in_cancel", &account, json!({}));
                    result?;
                    bail!("no code was pasted; the sign-in was canceled");
                }
            };
            if let Err(error) = daemon.call("sign_in_code_finish", &account, json!({"code": code}))
            {
                let _ = daemon.call("sign_in_cancel", &account, json!({}));
                return Err(error);
            }
            let status = daemon.settled(&account)?;
            println!("{}", describe(&account, &status));
            if status["ready"] != true {
                bail!(
                    "{}",
                    status["error"]
                        .as_str()
                        .unwrap_or("the sign-in did not finish; try again")
                );
            }
            Ok(())
        }
        SignInCommand::SignOut { account } => {
            daemon.call("sign_in_sign_out", &account, json!({}))?;
            println!("{}", describe(&account, &daemon.status(&account)?));
            Ok(())
        }
    }
}

struct Daemon<'a> {
    dirs: &'a Dirs,
}

impl Daemon<'_> {
    fn call(&self, method: &str, account: &str, mut params: Value) -> Result<Value> {
        params["account"] = json!(account);
        control::session_call(
            self.dirs,
            json!({"request": "backend", "method": method, "params": params}),
            method,
            WAIT,
        )
    }

    fn status(&self, account: &str) -> Result<Value> {
        self.call("sign_in_status", account, json!({}))
    }

    /// What the preset that adds `account`'s sign-in says to know first.
    fn notice(&self, account: &str) -> Option<String> {
        let presets = control::session_call(
            self.dirs,
            json!({"request": "backend", "method": "provider_presets", "params": {}}),
            "provider_presets",
            WAIT,
        )
        .ok()?;
        let preset = presets
            .as_array()?
            .iter()
            .find(|preset| preset["signIn"] == account)?;
        let mut notice = preset["notice"].as_str().unwrap_or_default().to_owned();
        if let Some(url) = preset["noticeUrl"].as_str() {
            notice = format!("{notice} {url}").trim().to_owned();
        }
        if preset["experimental"] == true {
            notice = format!("Experimental. {notice}").trim().to_owned();
        }
        (!notice.is_empty()).then_some(notice)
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
                bail!("the sign-in is still finishing; check it with `sign-in status {account}`");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// One line from `input`, trimmed.
fn read_line(input: &mut impl BufRead) -> Result<String> {
    let mut line = String::new();
    input
        .read_line(&mut line)
        .context("reading the code from stdin")?;
    Ok(line.trim().to_owned())
}

/// An account's status as one line: what Settings shows for it.
fn describe(account: &str, status: &Value) -> String {
    // A vendor sign-in this host's build leaves out says only that.
    if let Some(reason) = status["unavailable"].as_str() {
        return format!("{account}: {reason}");
    }
    let state = if status["ready"] == true {
        "signed in"
    } else if status["requiresReauth"] == true {
        "needs signing in again"
    } else if status["pending"] == true {
        "sign-in pending"
    } else if status["signedIn"] == true {
        "signed in, not ready"
    } else {
        "signed out"
    };
    match status["error"].as_str() {
        Some(error) => format!("{account}: {state} ({error})"),
        None => format!("{account}: {state}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(read_line(&mut input).unwrap(), "abc#def");
        let mut empty = std::io::Cursor::new(Vec::new());
        assert_eq!(read_line(&mut empty).unwrap(), "");
    }
}
