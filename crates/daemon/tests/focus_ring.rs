#![cfg(unix)]
//! This daemon in a ring of hosts: it dials host B, and host C dials it.
//! The window attached here tells B each time it gains or loses focus, so B
//! holds the alerts of the thread on screen. The focus C relays here goes
//! no further and never stands in for the window's. Relayed on, it would
//! come back around the ring, take the focus from the window it started
//! at, and leave B holding alerts after the window lost focus.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use common::run;
use river_pilot_core::{
    link::{
        Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, LINK_LEVEL, Line, PROTOCOL},
    },
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::{Dirs, control};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream, unix::OwnedWriteHalf},
    sync::mpsc,
    time::timeout,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);
const B: &str = "b-host";
const C: &str = "c-host";

/// What a focus line says: whether the window is focused, and which of the
/// receiving host's threads it shows.
type Focus = (bool, Option<String>);

fn hello(role: Role, client: ClientId, host: &str) -> Hello {
    Hello {
        role,
        client,
        protocol: PROTOCOL,
        host: host.into(),
        name: host.into(),
        version: String::new(),
        instance: format!("{host}-instance"),
        capabilities: vec![HOSTS_CAPABILITY.to_owned()],
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    }
}

fn hello_line(hello: Hello) -> Result<String> {
    Ok(match hello.role {
        Role::Control => serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?,
        Role::Data => serde_json::to_string(&Line::<DataMsg>::Hello(hello))?,
    })
}

/// Host B's daemon: answers the link this daemon dials to it, pongs its
/// pings, and reports every focus line it hears.
async fn host_b(listener: UnixListener, heard: mpsc::UnboundedSender<Focus>) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let heard = heard.clone();
        tokio::spawn(async move {
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let Some(first) = lines.next_line().await? else {
                return Ok(());
            };
            let first: Value = serde_json::from_str(&first)?;
            let theirs: Hello = serde_json::from_value(first["hello"].clone())
                .with_context(|| format!("the dialing daemon sent no hello: {first}"))?;
            let role = theirs.role;
            let answer = hello_line(hello(role, theirs.client, B))?;
            writer.write_all(format!("{answer}\n").as_bytes()).await?;
            while let Some(line) = lines.next_line().await? {
                let pong = match role {
                    Role::Control => match serde_json::from_str::<Line<ControlMsg>>(&line) {
                        Ok(Line::Ping { seq }) => Some(seq),
                        Ok(Line::Msg(ControlMsg::Focus { focused, thread })) => {
                            let _ = heard.send((focused, thread));
                            None
                        }
                        _ => None,
                    },
                    Role::Data => match serde_json::from_str::<Line<DataMsg>>(&line) {
                        Ok(Line::Ping { seq }) => Some(seq),
                        _ => None,
                    },
                };
                if let Some(seq) = pong {
                    let pong = serde_json::to_string(&Line::<ControlMsg>::Pong { seq })?;
                    writer.write_all(format!("{pong}\n").as_bytes()).await?;
                }
            }
            anyhow::Ok(())
        });
    }
}

/// A control connection to this daemon: the window's (`host` empty) or a
/// linked host's.
struct Session {
    writer: OwnedWriteHalf,
    pongs: mpsc::UnboundedReceiver<u64>,
    sent: u64,
}

impl Session {
    async fn open(dirs: &Dirs, host: &str) -> Result<Self> {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match UnixStream::connect(&dirs.socket).await {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error).context("the daemon never answered"),
            }
        };
        let (reader, mut writer) = stream.into_split();
        let line = hello_line(hello(Role::Control, ClientId::fresh(), host))?;
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut lines = BufReader::new(reader).lines();
        timeout(WAIT, async {
            loop {
                let line = lines
                    .next_line()
                    .await?
                    .context("the daemon closed the connection without answering")?;
                let line: Value = serde_json::from_str(&line)?;
                if line.get("refused").is_some() {
                    bail!("the daemon refused {host:?}: {line}");
                }
                if line.get("hello").is_some() {
                    return anyhow::Ok(());
                }
            }
        })
        .await
        .context("waiting for the daemon's answer to a hello")??;
        let (pong, pongs) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(line) = lines.next_line().await? {
                if let Ok(Line::<ControlMsg>::Pong { seq }) = serde_json::from_str(&line) {
                    let _ = pong.send(seq);
                }
            }
            anyhow::Ok(())
        });
        Ok(Self {
            writer,
            pongs,
            sent: 0,
        })
    }

    async fn send(&mut self, line: &Line<ControlMsg>) -> Result<()> {
        let line = serde_json::to_string(line)?;
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await?;
        Ok(())
    }

    /// Says the window gained or lost focus, and waits until the daemon has
    /// read it.
    async fn focus(&mut self, focused: bool) -> Result<()> {
        self.send(&Line::Msg(ControlMsg::Focus {
            focused,
            thread: None,
        }))
        .await?;
        self.sent += 1;
        let seq = self.sent;
        self.send(&Line::Ping { seq }).await?;
        timeout(WAIT, async {
            while let Some(pong) = self.pongs.recv().await {
                if pong == seq {
                    return Ok(());
                }
            }
            bail!("the daemon closed the connection")
        })
        .await
        .context("waiting for the daemon to read a focus line")?
    }
}

/// Reads what B hears until it hears `want`.
async fn heard(lines: &mut mpsc::UnboundedReceiver<Focus>, want: Focus) -> Result<()> {
    timeout(WAIT, async {
        while let Some(line) = lines.recv().await {
            if line == want {
                return Ok(());
            }
        }
        bail!("host B stopped listening")
    })
    .await
    .with_context(|| format!("host B never heard {want:?}"))?
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_hosts_focus_goes_no_further_so_a_ring_never_takes_the_windows() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let b_runtime = home.path().join("b");
    fs_err::create_dir_all(&b_runtime)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon must not touch the user's directories.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::write(&dirs.config, "keepAwake = false\n")?;

    // B's daemon socket, reached the way a host is: `river-pilot-daemon link`
    // bridges the link's stdio to it.
    let folder = river_pilot_core::config::folder(river_pilot_core::config::dev_build());
    let listener = UnixListener::bind(b_runtime.join(format!("{folder}-daemon.sock")))?;
    let (to_test, mut b_heard) = mpsc::unbounded_channel();
    let b = tokio::spawn(host_b(listener, to_test));
    // Under Bazel the binary's path is relative to the test's runfiles.
    let bridge = fs_err::canonicalize(env!("CARGO_BIN_EXE_river-pilot-daemon"))?;
    let command = [
        "env".to_owned(),
        format!("XDG_RUNTIME_DIR={}", b_runtime.display()),
        bridge.display().to_string(),
        "link".to_owned(),
    ];
    fs_err::write(
        &dirs.hosts,
        format!("[[hosts]]\nname = \"b\"\ncommand = {command:?}\n"),
    )?;

    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let linked = Instant::now() + WAIT;
    while !control::status(&dirs)["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|host| host["id"] == B && host["state"] == "connected")
    {
        ensure!(Instant::now() < linked, "this daemon never linked to B");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The window's focus reaches B both ways.
    let mut window = Session::open(&dirs, "").await?;
    window.focus(true).await?;
    heard(&mut b_heard, (true, None)).await?;
    window.focus(false).await?;
    heard(&mut b_heard, (false, None)).await?;

    // C relays a focus here while the window is blurred. It takes this
    // daemon's focus, as a linked host's focus does, but B never hears it.
    // Nothing can prove that a line will never come, so B is given a while:
    // a relayed line takes microseconds.
    let mut c = Session::open(&dirs, C).await?;
    c.focus(true).await?;
    let relayed = timeout(Duration::from_millis(500), async {
        while let Some(line) = b_heard.recv().await {
            if line.0 {
                return Some(line);
            }
        }
        None
    })
    .await;
    ensure!(relayed.is_err(), "B heard the focus C relayed: {relayed:?}");

    // The window gains focus, C's focus lands after it, and the window
    // loses focus: B hears that, though C's focus is the newer here.
    window.focus(true).await?;
    heard(&mut b_heard, (true, None)).await?;
    c.focus(true).await?;
    window.focus(false).await?;
    heard(&mut b_heard, (false, None)).await?;

    // The same when the window's connection ends instead of blurring.
    window.focus(true).await?;
    heard(&mut b_heard, (true, None)).await?;
    c.focus(true).await?;
    drop(window);
    heard(&mut b_heard, (false, None)).await?;

    daemon.abort();
    b.abort();
    Ok(())
}
