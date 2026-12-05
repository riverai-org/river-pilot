//! Commands run for `river-pilot-daemon cli exec` (`Request::HostRun`): on this
//! host, for its own user or for a host linked to it directly. Their input
//! and output stay in memory (`river_pilot_harness::piped`), never in a
//! transcript, a capture file, or a log.
//!
//! A command's timeout is the hard limit on how long it runs: the host that
//! runs it kills its process group then, on its own clock. As with the
//! agent's bash tool, processes the command detaches on purpose into
//! another group or session (`set -m` jobs, `setsid`, daemons) are not
//! tracked. Stopping it sooner is best effort. It is killed when the asker gives up, and when the link to the
//! host that asked drops: a daemon that sends a command on gives up by
//! sending `Request::HostRunStop` (`forward`), and the asking user's
//! connection closing drops the request here. A reconnect or a restart at
//! the wrong moment can miss these, and then the command runs until it ends
//! or times out. A command and its stop travel on the link's control
//! connection, in order, so a stop never overtakes its command; the limits
//! on input and output keep that connection quick. Nothing is retried: a
//! command whose answer the link lost fails as "may have run", as the link
//! fails any call it cannot answer again.
//!
//! Linked hosts are off by default and run nothing here until explicitly
//! allowed in Settings → Hosts (`config::HostAccess`). Each command a linked
//! host runs is logged with its exit status and size, never its input or output.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::oneshot;
use tracing::info;

use crate::{app::Core, config::Access, peers::Peer, session::Request};

/// The most a command takes in, or keeps of each of its outputs.
pub const RUN_INPUT_MAX: usize = 1024 * 1024;
pub const RUN_OUTPUT_MAX: usize = 1024 * 1024;

/// How long a linked host waits for an answer past the command's timeout.
pub const ANSWER_SLACK: Duration = Duration::from_secs(30);

/// How often a command run for a linked host checks that its link is up.
const LINK_CHECK: Duration = Duration::from_millis(500);

/// How long a stop that came before its command is remembered: the stop
/// and the command can travel on different connections of a link.
const EARLY_STOP: Duration = Duration::from_secs(60);

/// A command to run.
pub struct Run {
    pub command: String,
    pub stdin: Vec<u8>,
    pub timeout: Duration,
}

/// How a command ended, as `host_run` answers: its outputs in base64.
#[derive(Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ran {
    /// Its exit status; `None` when a signal or the timeout ended it.
    pub exit: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default, with = "base64_bytes")]
    pub stdout: Vec<u8>,
    #[serde(default, with = "base64_bytes")]
    pub stderr: Vec<u8>,
}

/// The commands linked hosts run here, by the asking host's id and the id
/// it gave the command, so a stop finds its command.
#[derive(Default)]
pub struct Runs(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    running: HashMap<(String, String), oneshot::Sender<()>>,
    /// Stops that came before their command, and when.
    stopped: HashMap<(String, String), Instant>,
}

impl Runs {
    /// Registers a command; `None` when its stop came first.
    fn start(&self, key: &(String, String)) -> Option<oneshot::Receiver<()>> {
        let mut inner = self.0.lock();
        inner.stopped.retain(|_, at| at.elapsed() < EARLY_STOP);
        if inner.stopped.remove(key).is_some() {
            return None;
        }
        let (stop, stopped) = oneshot::channel();
        inner.running.insert(key.clone(), stop);
        Some(stopped)
    }

    /// Stops the command `id` the linked host `from` runs here, now or as
    /// soon as it arrives.
    pub fn stop(&self, from: &str, id: &str) {
        let key = (from.to_owned(), id.to_owned());
        let mut inner = self.0.lock();
        inner.stopped.retain(|_, at| at.elapsed() < EARLY_STOP);
        match inner.running.remove(&key) {
            Some(stop) => {
                let _ = stop.send(());
            }
            None => {
                inner.stopped.insert(key, Instant::now());
            }
        }
    }
}

#[cfg(test)]
impl Runs {
    /// Makes every early stop `by` older.
    pub(crate) fn age_stops(&self, by: Duration) {
        for at in self.0.lock().stopped.values_mut() {
            *at = at.checked_sub(by).unwrap_or(*at);
        }
    }

    pub(crate) fn early_stops(&self) -> usize {
        self.0.lock().stopped.len()
    }
}

/// Removes a command from `Runs` however it ends.
struct Registered<'a> {
    runs: &'a Runs,
    key: (String, String),
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.runs.0.lock().running.remove(&self.key);
    }
}

/// Runs `run` here, from the home folder: for this computer's user, or,
/// with `from`, for the linked host it names (its host id) under the id
/// that host gave the command.
pub async fn run(core: &Core, from: Option<(&str, &str)>, run: Run) -> Result<Value> {
    ensure!(
        run.stdin.len() <= RUN_INPUT_MAX,
        "the command's input is over {} MiB; send a file instead",
        RUN_INPUT_MAX >> 20
    );
    let home = home();
    let piped = river_pilot_harness::piped::run(
        &run.command,
        run.stdin,
        &home,
        run.timeout,
        RUN_OUTPUT_MAX,
    );
    let ended = match from {
        None => piped.await?,
        Some((host, id)) => {
            let name = peer_name(core, host);
            let own = crate::remote_control::computer_name();
            ensure!(
                core.state.config.lock().host_access.of(host) == Access::Allow,
                "{own} does not run commands for {name}; it is turned off in Settings → Hosts on {own}"
            );
            let link = core
                .state
                .peers
                .get(host)
                .map(|peer| peer.session.connection());
            let runs = &core.state.host_runs;
            let key = (host.to_owned(), id.to_owned());
            let stopped = runs
                .start(&key)
                .ok_or_else(|| anyhow!("{name} stopped the command before it started"))?;
            let _registered = Registered { runs, key };
            let started = Instant::now();
            let ended = tokio::select! {
                ended = piped => ended,
                _ = stopped => Err(anyhow!("{name} stopped the command")),
                () = link_down(core, host, link) => Err(anyhow!("the link to {name} dropped")),
            };
            info!(
                peer = %name,
                command = %run.command,
                exit = ?ended.as_ref().ok().and_then(|ended| ended.exit),
                timed_out = ended.as_ref().is_ok_and(|ended| ended.timed_out),
                error = ended.as_ref().err().map(|error| format!("{error:#}")),
                bytes = ended.as_ref().map_or(0, |ended| ended.stdout.len() + ended.stderr.len()),
                ms = started.elapsed().as_millis() as u64,
                "ran a command for a linked host"
            );
            ended?
        }
    };
    Ok(serde_json::to_value(Ran {
        exit: ended.exit,
        signal: ended.signal,
        timed_out: ended.timed_out,
        stdout: ended.stdout,
        stderr: ended.stderr,
    })?)
}

/// Sends `run` to the linked host `peer`, which runs it. A stop follows
/// unless the host answered: when this request is dropped, or the link
/// lost the answer.
pub async fn forward(peer: &Arc<Peer>, run: Run) -> Result<Value> {
    if peer.is_shared() {
        bail!(
            "{} is a shared daemon; run commands on it directly with `ssh` instead of `river-pilot exec`",
            peer.name
        );
    }
    match peer.capability(crate::link::HOST_RUN) {
        Some(true) => {}
        Some(false) => bail!(
            "{} runs a River Pilot that cannot run commands for another host; update River Pilot there",
            peer.name
        ),
        None => bail!("{}Not connected to {}", crate::link::LINK_ERROR, peer.name),
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut stop = StopUnlessAnswered(Some((peer.clone(), id.clone())));
    let answer = peer
        .call(Request::HostRun {
            host: None,
            id,
            command: run.command,
            stdin: encode(&run.stdin),
            timeout_secs: run.timeout.as_secs(),
        })
        .await;
    match answer {
        // Its answer was lost, not refused: it may have run, or run still.
        Err(error) if format!("{error:#}").contains(crate::link::LINK_ERROR) => {
            Err(error.context(format!(
                "the command may have run on {}; it was not sent again",
                peer.name
            )))
        }
        answered => {
            stop.0 = None;
            answered
        }
    }
}

/// Tells the peer to stop the command it names, once, when dropped armed.
struct StopUnlessAnswered(Option<(Arc<Peer>, String)>);

impl Drop for StopUnlessAnswered {
    fn drop(&mut self) {
        if let Some((peer, id)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = peer.call(Request::HostRunStop { id }).await;
            });
        }
    }
}

/// Resolves once the link to the linked host `host` is down, or is not the
/// connection `link` named when the command started: a link that dropped
/// and opened again between two checks dropped too.
async fn link_down(core: &Core, host: &str, link: Option<u64>) {
    let mut check = tokio::time::interval(LINK_CHECK);
    loop {
        check.tick().await;
        let same = core.state.peers.get(host).is_some_and(|peer| {
            peer.session.connected() && Some(peer.session.connection()) == link
        });
        if !same {
            return;
        }
    }
}

fn peer_name(core: &Core, host: &str) -> String {
    core.state
        .peers
        .get(host)
        .map_or_else(|| host.to_owned(), |peer| peer.name.clone())
}

fn home() -> PathBuf {
    crate::machine::home_dir().map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// `bytes` as `host_run` carries a command's input.
pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// A command's input as `host_run` carries it.
pub fn decode(text: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(text)
        .map_err(|error| anyhow!("the command's input is not base64: {error}"))
}

mod base64_bytes {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)
    }
}
