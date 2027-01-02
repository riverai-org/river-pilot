use std::{
    path::PathBuf,
    process::Child,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use tokio::runtime::Handle;
use tracing::{debug, warn};

use crate::{app::Core, store::Store};

/// Recomputes whether River Pilot holds a sleep assertion. Call after agent status
/// or setting changes.
pub fn refresh(core: &Core) {
    if crate::agent::test_mode() {
        return;
    }
    let state = &core.state;
    let enabled = state.config.lock().keep_awake;
    let parked = state.agent.budget_parked_threads();
    let busy = match state.reader.lock().any_agent_working_excluding(&parked) {
        Ok(busy) => busy,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "reading agent activity for keep-awake");
            return;
        }
    };
    core.platform.keep_awake(busy, enabled);
}

impl Store {
    pub fn any_agent_working(&self) -> Result<bool> {
        self.any_agent_working_excluding(&std::collections::HashSet::new())
    }

    pub fn any_agent_working_excluding(
        &self,
        parked: &std::collections::HashSet<String>,
    ) -> Result<bool> {
        if parked.is_empty() {
            return Ok(self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM threads WHERE json_extract(body,'$.status')='running' OR json_array_length(body,'$.runningTools')>0)",
                [],
                |row| row.get(0),
            )?);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, coalesce(json_array_length(body,'$.runningTools'), 0) > 0 FROM threads WHERE json_extract(body,'$.status')='running' OR json_array_length(body,'$.runningTools')>0",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let has_tools: bool = row.get(1)?;
            if has_tools || !parked.contains(&id) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

const LINGER: Duration = Duration::from_secs(30);

/// This process's sleep assertion, made by the first call that holds or
/// releases it, on the runtime that call names (`KeepAwake::new`).
static KEEP_AWAKE: OnceLock<Arc<KeepAwake>> = OnceLock::new();

fn this_process(runtime: &Handle) -> &'static Arc<KeepAwake> {
    KEEP_AWAKE.get_or_init(|| {
        if cfg!(target_os = "macos") {
            KeepAwake::new(
                PathBuf::from("caffeinate"),
                caffeinate_args(),
                LINGER,
                runtime.clone(),
            )
        } else {
            KeepAwake::new(
                PathBuf::from("systemd-inhibit"),
                inhibit_args(),
                LINGER,
                runtime.clone(),
            )
        }
    })
}

/// Holds or releases this process's sleep assertion. The daemon calls it
/// as agents start and stop, so the machine stays awake while they work
/// whether or not a window is open. Only a Mac's daemon holds one: a VM or
/// devbox does not sleep on its own, and a Linux desktop's window holds it
/// instead ([`hold_for_window`]). `runtime` is the daemon's: its release
/// runs there, whichever thread calls (`KeepAwake`).
pub fn set(runtime: &Handle, busy: bool, enabled: bool) {
    if cfg!(target_os = "macos") {
        this_process(runtime).set(busy, enabled);
    }
}

/// Holds or releases the sleep inhibitor of a Linux desktop window, as the
/// daemon it is attached to reports its agents' activity. logind grants an
/// inhibitor to a process in the user's graphical session, which the window
/// is in and a daemon under `systemd --user` is not. On a Mac the daemon
/// holds the assertion itself, so this does nothing there. `runtime` is the
/// window's: its release runs there, whichever thread calls (`KeepAwake`).
pub fn hold_for_window(runtime: &Handle, busy: bool, enabled: bool) {
    if cfg!(target_os = "linux") {
        this_process(runtime).set(busy, enabled);
    }
}

/// `caffeinate -i -w <pid>`: no idle sleep until this process exits.
pub fn caffeinate_args() -> Vec<String> {
    vec!["-i".into(), "-w".into(), std::process::id().to_string()]
}

/// `systemd-inhibit` blocking idle and sleep around a `tail` that exits
/// with this process, so a crash never leaves the inhibitor behind.
pub fn inhibit_args() -> Vec<String> {
    [
        "--what=idle:sleep",
        "--who=River Pilot",
        "--why=Agents are working",
        "--mode=block",
        "tail",
        "--pid",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain([
        std::process::id().to_string(),
        "-f".into(),
        "/dev/null".into(),
    ])
    .collect()
}

/// A sleep-assertion child (`caffeinate` on macOS, `systemd-inhibit` on
/// Linux) held while agents work, released `linger` after the last one
/// stops so back-to-back turns keep one process. A program that cannot
/// start, or exits on its own with a failure, is reported once and not
/// tried again.
///
/// `set` may be called from any thread: the release is spawned on
/// `runtime`, the runtime it was made with, never on the caller's. A
/// settings reload calls it from the config watcher's own thread (the
/// FSEvents callback on macOS), which runs no runtime: a `tokio::spawn`
/// there would panic, and a panic cannot unwind out of that callback, so
/// the daemon would abort.
pub struct KeepAwake {
    program: PathBuf,
    args: Vec<String>,
    linger: Duration,
    runtime: Handle,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    child: Option<Assertion>,
    generation: u64,
    unavailable: bool,
    attempts: u64,
}

struct Assertion(Child);

impl Drop for Assertion {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl KeepAwake {
    pub fn new(
        program: PathBuf,
        args: Vec<String>,
        linger: Duration,
        runtime: Handle,
    ) -> Arc<Self> {
        Arc::new(Self {
            program,
            args,
            linger,
            runtime,
            inner: Mutex::new(Inner::default()),
        })
    }

    pub fn set(self: &Arc<Self>, busy: bool, enabled: bool) {
        let mut inner = self.inner.lock();
        inner.generation += 1;
        let exited = inner
            .child
            .as_mut()
            .and_then(|child| child.0.try_wait().ok().flatten());
        if exited.is_some_and(|status| !status.success()) {
            inner.unavailable = true;
            inner.child = None;
            warn!(program = %self.program.display(), status = ?exited, "the sleep assertion ended with a failure; the machine may sleep while agents work");
        }
        if !enabled {
            if inner.child.take().is_some() {
                debug!("keep-awake turned off; released the sleep assertion");
            }
            return;
        }
        if busy {
            if inner.unavailable {
                return;
            }
            if inner.child.is_none() || exited.is_some() {
                inner.attempts += 1;
                river_pilot_harness::environment::may_spawn();
                #[expect(
                    clippy::disallowed_methods,
                    clippy::disallowed_types,
                    reason = "held: the sleep assertion (caffeinate, which starts nothing; systemd-inhibit on Linux, whose `tail` ends with it), which its owner (`Assertion`) kills and reaps; a group of its own is #448"
                )]
                let started = std::process::Command::new(&self.program)
                    .args(&self.args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .spawn();
                match started {
                    Ok(child) => {
                        debug!(
                            pid = child.id(),
                            "holding a sleep assertion while agents work"
                        );
                        inner.child = Some(Assertion(child));
                    }
                    Err(error) => {
                        inner.unavailable = true;
                        warn!(program = %self.program.display(), %error, "starting the sleep assertion; the machine may sleep while agents work");
                    }
                }
            }
            return;
        }
        if inner.child.is_none() {
            return;
        }
        let generation = inner.generation;
        let this = self.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(this.linger).await;
            let mut inner = this.inner.lock();
            if inner.generation == generation && inner.child.take().is_some() {
                debug!("agents idle; released the sleep assertion");
            }
        });
    }

    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.inner.lock().child.is_some()
    }

    #[cfg(test)]
    pub fn attempts(&self) -> u64 {
        self.inner.lock().attempts
    }
}
