#![cfg(unix)]
//! `river-pilot-daemon sign-in code` at a terminal, a pty here, with a daemon
//! and a sign-in server of the test's own: a paste broken across lines is
//! asked for again, and what is left of it, which could pass for a code, is
//! sent nowhere and answers no other question. Ctrl-C ends the command as it
//! did.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    fs::File,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use river_pilot_daemon::Dirs;
use serde_json::json;

mod common;

const DAEMON: &str = env!("CARGO_BIN_EXE_river-pilot-daemon");
/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(60);

/// A program, stopped when the test ends, however it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until `done` says something.
fn until<T>(what: &str, mut done: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = done()? {
            return Ok(found);
        }
        ensure!(Instant::now() < deadline, "{what} never came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Answers one request of a sign-in server at `issuer`, whose one good code
/// is `right-code`, and notes in `sent` each form that redeems a code. It
/// also lists the one model of any provider under it.
fn answer(mut stream: TcpStream, issuer: &str, sent: &Mutex<Vec<String>>) -> Result<()> {
    stream.set_read_timeout(Some(WAIT))?;
    let mut request = Vec::new();
    let body = loop {
        let mut some = [0; 4096];
        let read = stream.read(&mut some)?;
        ensure!(read > 0, "the request ended early");
        request.extend_from_slice(&some[..read]);
        let text = String::from_utf8_lossy(&request).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let length = name.eq_ignore_ascii_case("content-length");
            length.then(|| value.trim().parse::<usize>().ok())?
        });
        if body.len() >= length.unwrap_or_default() {
            break body.to_owned();
        }
    };
    let (status, answer) = if request.starts_with(b"GET /models/") {
        (
            "200 OK",
            json!({"object": "list", "data": [{"id": "a-model"}]}),
        )
    } else if request.starts_with(b"GET ") {
        let metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true,
            "code_redirect_uri": format!("{issuer}/oauth/code"),
        });
        ("200 OK", metadata)
    } else {
        let right = body.split('&').any(|field| field == "code=right-code");
        sent.lock().push(body);
        match right {
            true => (
                "200 OK",
                json!({"access_token": "a", "token_type": "Bearer", "refresh_token": "r", "expires_in": 3600}),
            ),
            false => ("400 Bad Request", json!({"error": "invalid_grant"})),
        }
    };
    let answer = answer.to_string();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )?;
    Ok(())
}

/// `sign-in code hosted` typed at a terminal of its own.
struct Terminal {
    command: Running,
    keys: File,
    /// All the terminal showed so far.
    shown: Arc<Mutex<String>>,
    /// Kept open, or macOS takes the terminal from the command as it starts.
    _screen: File,
}

impl Terminal {
    fn sign_in() -> Result<Self> {
        use rustix::{
            fs::{Mode, OFlags, open},
            pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
        };
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        rustix::io::fcntl_setfd(&controller, rustix::io::FdFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let name = ptsname(&controller, Vec::new())?;
        let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
        let screen = File::from(open(name.as_c_str(), flags, Mode::empty())?);
        let mut command = Command::new(DAEMON);
        command
            .args(["sign-in", "code", "hosted"])
            .stdin(screen.try_clone()?)
            .stdout(screen.try_clone()?)
            .stderr(screen.try_clone()?);
        river_pilot_process::default_interrupts(&mut command);
        // SAFETY: runs in the child between fork and exec, and calls only
        // setsid(2) and ioctl(2), which are async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                rustix::process::setsid()?;
                rustix::process::ioctl_tiocsctty(std::io::stdin())?;
                Ok(())
            });
        }
        let command = Running(command.spawn()?);
        let shown = Arc::<Mutex<String>>::default();
        let (mut output, seen) = (File::from(controller.try_clone()?), shown.clone());
        std::thread::spawn(move || {
            let mut some = [0; 4096];
            while let Ok(read @ 1..) = output.read(&mut some) {
                seen.lock()
                    .push_str(&String::from_utf8_lossy(&some[..read]));
            }
        });
        Ok(Self {
            command,
            keys: File::from(controller),
            shown,
            _screen: screen,
        })
    }

    fn shown(&self) -> String {
        self.shown.lock().clone()
    }

    /// Waits until the terminal shows `text` for the `count`th time, and what
    /// it shows then.
    fn shows(&self, text: &str, count: usize) -> Result<String> {
        until(&format!("{text:?}"), || {
            let shown = self.shown();
            Ok((shown.matches(text).count() >= count).then_some(shown))
        })
        .with_context(|| self.shown())
    }

    /// The `state` of the sign-in whose link it shows, once it asks for the
    /// code.
    fn state(&self) -> Result<String> {
        let shown = self.shows(PROMPT, 1)?;
        let (_, after) = shown.split_once("&state=").context("no state")?;
        let end = after.find(['&', '\r', '\n']).context("no end")?;
        Ok(after[..end].to_owned())
    }

    fn types(&mut self, keys: &str) -> Result<()> {
        Ok(self.keys.write_all(keys.as_bytes())?)
    }

    fn ends(&mut self) -> Result<ExitStatus> {
        let command = &mut self.command.0;
        until("the command's end", || Ok(command.try_wait()?)).with_context(|| self.shown())
    }
}

const PROMPT: &str = "Code: ";

#[test]
fn a_broken_paste_is_asked_for_again_and_none_of_it_is_sent() -> Result<()> {
    let machine = tempfile::Builder::new().tempdir_in("/tmp")?;
    // SAFETY: this is the only test in this binary, and nothing has read the
    // environment yet.
    unsafe {
        common::seal(machine.path());
        std::env::set_var("HOME", machine.path());
        std::env::set_var("XDG_RUNTIME_DIR", machine.path().join("user-runtime"));
        for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            std::env::remove_var(name);
        }
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, machine.path());

    let server = TcpListener::bind("127.0.0.1:0")?;
    let issuer = format!("http://{}", server.local_addr()?);
    let sent = Arc::<Mutex<Vec<String>>>::default();
    let (at, noted) = (issuer.clone(), sent.clone());
    std::thread::spawn(move || {
        for stream in server.incoming().flatten() {
            if let Err(error) = answer(stream, &at, &noted) {
                eprintln!("the sign-in server: {error:#}");
            }
        }
    });
    fs_err::create_dir_all(dirs.config.parent().context("the settings' folder")?)?;
    fs_err::write(
        &dirs.config,
        format!(
            r#"
keepAwake = false
[signIns.hosted]
issuer = "{issuer}"
clientId = "test"
[[providers]]
id = "own"
name = "Own"
api = "chat"
baseUrl = "{issuer}/models/own"
credential = "none"
[[providers]]
id = "theirs"
name = "Theirs"
api = "chat"
baseUrl = "{issuer}/models/theirs"
credential = "session:hosted"
"#
        ),
    )?;
    let quiet = |args: &[&str]| {
        let mut command = Command::new(DAEMON);
        command.args(args).stdin(Stdio::null());
        command
    };
    let status = || -> Result<String> {
        let output = quiet(&["sign-in", "status", "hosted"]).output()?;
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    let _daemon = Running(
        quiet(&["run"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    until("the daemon", || {
        Ok((status()? == "hosted: signed out").then_some(()))
    })?;

    // The rest of a broken paste can come once the command has said what was
    // wrong with its start. It has the right state and issuer, so it would
    // be sent.
    let mut tries = 0..5;
    let mut left = loop {
        ensure!(tries.next().is_some(), "it never waits for the rest");
        let mut left = Terminal::sign_in()?;
        let state = left.state()?;
        left.types("right-\n")?;
        left.shows("Paste the whole code the sign-in page shows", 1)?;
        left.types(&format!("code#{state}#{issuer}\n"))?;
        left.shows(PROMPT, 2)?;
        left.types("\n")?;
        // Dropped, Enter is the next answer. Sent, it ends the command.
        let dropped = until("the answer to Enter", || {
            if left.shown().contains("No code was pasted.") {
                return Ok(Some(true));
            }
            Ok(left.command.0.try_wait()?.map(|_| false))
        })?;
        if dropped {
            break left;
        }
        // This machine was so busy that the rest came later than any would,
        // once: the attempt is over, and what it sent is not counted.
        sent.lock().clear();
    };
    left.shows(PROMPT, 3)?;
    // Ctrl-C at a later question ends the command and leaves the attempt, as
    // at the first.
    left.types("\x03")?;
    let ended = left.ends()?;
    ensure!(ended.signal() == Some(2), "{ended}: {}", left.shown());
    ensure!(status()? == "hosted: sign-in pending");

    // One that comes all at once: the second line would be sent, and the
    // third has no end yet.
    let mut terminal = Terminal::sign_in()?;
    let state = terminal.state()?;
    let shown = format!("right-code#{state}#{issuer}");
    let (start, end) = shown.split_at("right-".len());
    terminal.types(&format!("{start}\n{end}\n{end}"))?;
    terminal.shows("Paste the whole code the sign-in page shows", 1)?;
    terminal.shows(PROMPT, 2)?;
    // Then the whole one, as a terminal marks a paste. It has its own end of
    // line, so the mark of its end comes after what is read as the code, and
    // is no part of the answer to the next question.
    terminal.types(&format!("\x1b[200~{shown}\n\x1b[201~"))?;
    terminal.shows("New threads use a-model (Own). Use a-model from Theirs", 1)?;
    terminal.shows("[y/N] ", 1)?;
    terminal.types("y\n")?;
    let ended = terminal.ends()?;
    ensure!(ended.success(), "{ended}: {}", terminal.shown());
    let all = terminal.shows("New threads use a-model (Theirs)", 1)?;
    ensure!(all.contains("hosted: signed in"), "{all}");
    ensure!(all.matches("/authorize?").count() == 1, "{all}");
    ensure!(all.matches(PROMPT).count() == 2, "{all}");
    let sent = sent.lock().clone();
    ensure!(sent.len() == 1, "{sent:?}");
    ensure!(sent[0].contains("code=right-code&"), "{sent:?}");
    ensure!(status()? == "hosted: signed in");
    Ok(())
}
