#![cfg(unix)]
//! A daemon's calls to a peer that dialed it, against a real daemon: a
//! peer whose hello names `DATA_CALLS` gets the calls with large replies,
//! such as a catch-up's, on its data connection; a peer from before gets
//! them on control, as it always did.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_core::{
    link::{
        DATA_CALLS, Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, Line, PROTOCOL},
    },
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::Dirs;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);

/// One connection a peer daemon dialed, past the daemon's hello.
struct Connection {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    _writer: OwnedWriteHalf,
}

impl Connection {
    async fn open(
        dirs: &Dirs,
        client: &ClientId,
        host: &str,
        role: Role,
        capabilities: &[&str],
    ) -> Result<Self> {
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
            host: host.into(),
            name: host.into(),
            version: String::new(),
            instance: client.0.clone(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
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
        Ok(Self {
            lines: BufReader::new(reader).lines(),
            _writer: writer,
        })
    }

    /// The name of the first call that arrives within `within`, if any.
    async fn call(&mut self, role: Role, within: Duration) -> Result<Option<String>> {
        let read = timeout(within, async {
            loop {
                let line = self
                    .lines
                    .next_line()
                    .await?
                    .context("the daemon closed the connection")?;
                let request = match role {
                    Role::Control => match serde_json::from_str::<Line<ControlMsg>>(&line) {
                        Ok(Line::Msg(ControlMsg::Call { request, .. })) => Some(request),
                        _ => None,
                    },
                    Role::Data => match serde_json::from_str::<Line<DataMsg>>(&line) {
                        Ok(Line::Msg(DataMsg::Call { request, .. })) => Some(request),
                        _ => None,
                    },
                };
                if let Some(request) = request {
                    return anyhow::Ok(request.name().to_owned());
                }
            }
        })
        .await;
        match read {
            Ok(name) => name.map(Some),
            Err(_) => Ok(None),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_answers_on_data_gets_its_catch_up_there_and_an_older_one_on_control()
-> Result<()> {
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
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };

    // A peer on this build: the catch-up its data connection starts comes
    // on data.
    let newer = ClientId::fresh();
    let capabilities = [HOSTS_CAPABILITY, DATA_CALLS];
    let _control = Connection::open(&dirs, &newer, "laptop", Role::Control, &capabilities).await?;
    let mut data = Connection::open(&dirs, &newer, "laptop", Role::Data, &capabilities).await?;
    let call = data.call(Role::Data, WAIT).await?;
    ensure!(
        call.as_deref()
            .is_some_and(|name| name.starts_with("snapshot")),
        "no catch-up call came on data: {call:?}"
    );

    // A peer from before: every call on control, none on data.
    let older = ClientId::fresh();
    let capabilities = [HOSTS_CAPABILITY];
    let mut control = Connection::open(&dirs, &older, "desk", Role::Control, &capabilities).await?;
    let mut data = Connection::open(&dirs, &older, "desk", Role::Data, &capabilities).await?;
    let call = control.call(Role::Control, WAIT).await?;
    ensure!(
        call.as_deref()
            .is_some_and(|name| name.starts_with("snapshot")),
        "no catch-up call came on control: {call:?}"
    );
    let on_data = data.call(Role::Data, Duration::from_secs(2)).await?;
    ensure!(
        on_data.is_none(),
        "an older peer got a call on data: {on_data:?}"
    );

    daemon.abort();
    Ok(())
}
