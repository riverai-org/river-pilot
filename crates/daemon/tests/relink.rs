#![cfg(unix)]
//! A peer daemon that restarts dials again as a new client while the link
//! its old process opened is still held open here: ssh can keep the bridge
//! to this daemon's socket running after its client is gone. The daemon
//! must take the new link and close the old one, and must still refuse a
//! second link from a host whose first is live, for the right reason.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_core::{
    link::{
        Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, Line, PROTOCOL},
    },
    peers::STALE_AFTER,
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::{Dirs, control};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

mod common;

const WAIT: Duration = STALE_AFTER.saturating_add(Duration::from_secs(15));
const LAPTOP: &str = "laptop-host";

/// One connection of a link a peer daemon dialed, after the daemon's
/// answer to its hello.
struct Connection {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    /// The daemon's first line: its hello, or why it refused.
    answer: Value,
}

impl Connection {
    async fn open(dirs: &Dirs, client: &ClientId, role: Role) -> Result<Self> {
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
        let hello = Hello {
            role,
            client: client.clone(),
            protocol: PROTOCOL,
            host: LAPTOP.into(),
            name: "laptop".into(),
            version: String::new(),
            instance: client.0.clone(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let line = match role {
            Role::Control => serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?,
            Role::Data => serde_json::to_string(&Line::<DataMsg>::Hello(hello))?,
        };
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut lines = BufReader::new(reader).lines();
        // A call the daemon makes on a link's control connection can come
        // ahead of its hello there.
        let answer = timeout(WAIT, async {
            loop {
                let line = lines
                    .next_line()
                    .await?
                    .context("the daemon closed the connection without answering")?;
                let line: Value = serde_json::from_str(&line)?;
                if line.get("hello").is_some() || line.get("refused").is_some() {
                    return anyhow::Ok(line);
                }
            }
        })
        .await
        .with_context(|| format!("no answer to a {role:?} hello in {WAIT:?}"))??;
        Ok(Self {
            lines,
            writer,
            answer,
        })
    }

    fn linked(&self) -> bool {
        self.answer.get("hello").is_some()
    }

    /// Reads until the daemon closes the connection.
    async fn closed(mut self) -> Result<()> {
        timeout(WAIT, async {
            while self.lines.next_line().await?.is_some() {}
            anyhow::Ok(())
        })
        .await
        .context("the daemon never closed the connection")?
    }

    /// Pings every second and reads what the daemon sends, as a live peer
    /// does, until aborted.
    fn keep_alive(mut self) -> tokio::task::JoinHandle<Result<()>> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            let mut seq = 0u64;
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        seq += 1;
                        let ping = serde_json::to_string(&Line::<ControlMsg>::Ping { seq })?;
                        self.writer.write_all(format!("{ping}\n").as_bytes()).await?;
                    }
                    line = self.lines.next_line() => {
                        line?.context("the daemon closed a live link")?;
                    }
                }
            }
        })
    }
}

/// The laptop's entries in the daemon's host list.
fn laptops(dirs: &Dirs) -> Vec<Value> {
    control::status(dirs)["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| host["id"] == LAPTOP)
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_peer_relinks_past_the_link_its_old_process_left_open() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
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
    // The daemon logs each hello it takes, and each it refuses and why.
    let log = common::capture_log("river_pilot_daemon=info,river_pilot_core=info")?;
    let started = Instant::now();
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let relinked = relink(&dirs).await;
    if relinked.is_err() {
        // What held an answer up, for whoever reads the failure.
        eprintln!(
            "failed {:?} after the daemon started; its log:\n{}",
            started.elapsed(),
            log.text()
        );
        eprintln!("{}", common::stack_sample());
    }
    daemon.abort();
    relinked
}

async fn relink(dirs: &Dirs) -> Result<()> {
    // The laptop's daemon links, then dies without its connections closing:
    // they stay open and say nothing more.
    let old = ClientId::fresh();
    let old_control = Connection::open(dirs, &old, Role::Control)
        .await
        .context("linking as the old process")?;
    let old_data = Connection::open(dirs, &old, Role::Data)
        .await
        .context("linking as the old process")?;
    ensure!(
        old_control.linked() && old_data.linked(),
        "the first link was not taken: {} {}",
        old_control.answer,
        old_data.answer
    );

    // Its next process dials as a new client. The daemon answers once the
    // old link has been silent long enough to be dead.
    let new = ClientId::fresh();
    let dialed = Instant::now();
    let (control, data) = tokio::try_join!(
        Connection::open(dirs, &new, Role::Control),
        Connection::open(dirs, &new, Role::Data),
    )
    .context("linking again as the restarted process")?;
    ensure!(
        control.linked() && data.linked(),
        "the restarted peer was refused: {} {}",
        control.answer,
        data.answer
    );
    ensure!(
        dialed.elapsed() < STALE_AFTER + Duration::from_secs(3),
        "relinking took {:?}",
        dialed.elapsed()
    );
    old_control.closed().await?;
    old_data.closed().await?;
    let listed = laptops(dirs);
    ensure!(
        listed.len() == 1 && listed[0]["state"] == "connected",
        "the laptop is not linked once, over the new link: {listed:?}"
    );

    // While that link pings, another daemon with the laptop's host id is
    // refused, and not for a cycle in hosts.toml: this daemon dials nothing.
    let live = control.keep_alive();
    let second = Connection::open(dirs, &ClientId::fresh(), Role::Control)
        .await
        .context("linking as a second daemon beside the live link")?;
    let reason = second.answer["refused"]["reason"]
        .as_str()
        .with_context(|| format!("a second live link was not refused: {}", second.answer))?;
    ensure!(
        reason.contains("still live") && !reason.contains("both ends name each other"),
        "the refusal names the wrong cause: {reason}"
    );
    ensure!(!live.is_finished(), "the live link was closed");
    let listed = laptops(dirs);
    ensure!(
        listed.len() == 1 && listed[0]["state"] == "connected",
        "the live link is no longer listed: {listed:?}"
    );
    live.abort();
    drop(data);
    Ok(())
}
