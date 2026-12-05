//! Settings → Hosts checks a host it is about to add and, when the person
//! asks, installs or updates River Pilot there. The installer is the daemon's own
//! (`river_pilot_daemon::install`), the one `river-pilot daemon install <host>` runs:
//! core cannot name it, so the daemon registers it at start (`register`)
//! and this module runs it for the window. One operation runs on a host at
//! a time; while it runs, each change to its numbered steps goes out as
//! `EVENT`, and its answer carries the steps as they ended. Nothing here
//! adds the host: the window does, once River Pilot runs there, so a host whose
//! check or install failed is never added half-way.

use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::app::Core;

/// The event a window follows an operation's steps on:
/// `{id, host, steps}`, `steps` being the installer's step views.
pub const EVENT: &str = "river-pilot-host-install";

/// The backend operations this module answers, all the user's own.
pub const METHODS: &[&str] = &["host_check", "host_install", "host_install_cancel"];

/// Takes an operation's steps each time they change.
pub type Show = Arc<dyn Fn(Value) + Send + Sync>;

/// An operation the installer runs.
pub type Work = Pin<Box<dyn Future<Output = Result<Value>> + Send>>;

/// Whether an install may be stopped now: the installer opens it while it
/// uploads, when the host is untouched until the upload's verified rename,
/// and closes it before anything changes the host. A stop and the close
/// each claim it, so only one of them wins: a stopped install goes no
/// further even when the abort that follows lands late.
#[derive(Default)]
pub struct Stoppable(std::sync::atomic::AtomicU8);

impl Stoppable {
    const HELD: u8 = 0;
    const OPEN: u8 = 1;
    const STOPPED: u8 = 2;

    /// From here a cancel may stop the install.
    pub fn open(&self) {
        let _ = self.claim(Self::HELD, Self::OPEN);
    }

    /// From here a cancel stops nothing; `false` when one stopped the
    /// install first, which must then go no further.
    pub fn close(&self) -> bool {
        self.claim(Self::OPEN, Self::HELD)
            || self.0.load(std::sync::atomic::Ordering::SeqCst) != Self::STOPPED
    }

    /// Stops the install, if it may be stopped now.
    pub(crate) fn stop(&self) -> bool {
        self.claim(Self::OPEN, Self::STOPPED)
    }

    fn claim(&self, from: u8, to: u8) -> bool {
        self.0
            .compare_exchange(
                from,
                to,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    }
}

/// The daemon's installer.
pub trait Installer: Send + Sync {
    /// What `host` has of River Pilot, changing nothing there:
    /// `{riverPilot: "missing" | "old" | "current", platform, build, installed}`.
    fn check(&self, host: &str, show: Show) -> Work;
    /// Installs or updates River Pilot on `host` and starts it, seeding a new
    /// host's settings from `config`, as `river-pilot daemon install` does,
    /// opening `stoppable` while it uploads.
    fn install(
        &self,
        host: &str,
        config: crate::config::Config,
        show: Show,
        stoppable: Arc<Stoppable>,
    ) -> Work;
}

/// The registered installer and the operation under way on each host.
#[derive(Default)]
pub struct HostInstalls {
    installer: Mutex<Option<Arc<dyn Installer>>>,
    /// By host name.
    running: Mutex<HashMap<String, Running>>,
}

struct Running {
    /// The window's id for the operation.
    id: String,
    install: bool,
    /// For an install, whether it may be stopped now.
    stoppable: Arc<Stoppable>,
    task: tokio::task::AbortHandle,
}

/// Makes `installer` the one this daemon runs for Settings.
pub fn register(core: &Core, installer: Arc<dyn Installer>) {
    *core.state.host_installs.installer.lock() = Some(installer);
}

/// Answers `METHODS`, each naming the host and the window's id for the
/// operation. `host_check` and `host_install` answer once it ends, and its
/// events carry the id; `host_install_cancel` stops the check of that id,
/// if it is still under way, or the install while it uploads.
pub async fn backend(core: &Core, method: &str, params: &Value) -> Result<Value> {
    let host = params["host"]
        .as_str()
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .context("A host is required")?
        .to_owned();
    let id = params["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("An operation id is required")?
        .to_owned();
    if method == "host_install_cancel" {
        return cancel(core, &host, &id);
    }
    crate::config::validate_ssh_destination(&host)?;
    let installer = core
        .state
        .host_installs
        .installer
        .lock()
        .clone()
        .context("This daemon cannot install River Pilot on other hosts")?;
    let install = match method {
        "host_check" => false,
        "host_install" => true,
        other => bail!("Unknown backend operation: {other}"),
    };
    run(core, installer.as_ref(), host, id, install).await
}

async fn run(
    core: &Core,
    installer: &dyn Installer,
    host: String,
    id: String,
    install: bool,
) -> Result<Value> {
    // The steps as they last stood, for the answer: an event the window
    // missed leaves it nothing out of date.
    let last = Arc::new(Mutex::new(Value::Null));
    let show: Show = {
        let (core, last) = (core.clone(), last.clone());
        let (id, host) = (id.clone(), host.clone());
        Arc::new(move |steps: Value| {
            *last.lock() = steps.clone();
            if let Err(error) = core.emit(EVENT, json!({"id": id, "host": host, "steps": steps})) {
                tracing::debug!(%host, error = %format!("{error:#}"), "sending an install's steps");
            }
        })
    };
    // Made before the host is claimed: nothing runs until it is spawned.
    let stoppable = Arc::new(Stoppable::default());
    let work = if install {
        let config = core.state.config.lock().clone();
        installer.install(&host, config, show, stoppable.clone())
    } else {
        installer.check(&host, show)
    };
    let handle = {
        let mut running = core.state.host_installs.running.lock();
        if let Some(other) = running.get(&host) {
            bail!(
                "{} {host} already; wait for it to finish",
                if other.install {
                    "River Pilot is being installed on"
                } else {
                    "River Pilot is checking"
                }
            );
        }
        // Its own task, so the operation finishes, and the host is free
        // again, also when the window that asked goes away.
        let finished = core.clone();
        let (name, own) = (host.clone(), id.clone());
        let handle = core.runtime().spawn(async move {
            let result = work.await;
            release(&finished, &name, &own);
            result
        });
        running.insert(
            host.clone(),
            Running {
                id,
                install,
                stoppable,
                task: handle.abort_handle(),
            },
        );
        handle
    };
    let mut answer = match handle.await {
        Ok(result) => result?,
        Err(error) if error.is_cancelled() && install => {
            bail!("Installing River Pilot on {host} was canceled")
        }
        Err(error) if error.is_cancelled() => bail!("Checking {host} was canceled"),
        Err(error) => return Err(error).context("the install task failed"),
    };
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("steps".to_owned(), last.lock().clone());
    }
    Ok(answer)
}

/// Frees `host` for the next operation, if `id` still holds it.
fn release(core: &Core, host: &str, id: &str) {
    let mut running = core.state.host_installs.running.lock();
    if running.get(host).is_some_and(|op| op.id == id) {
        running.remove(host);
    }
}

/// Stops operation `id` on `host` if it is the one under way there: a
/// check, which changes nothing there, or an install while it uploads,
/// which leaves the host untouched until the upload's verified rename. An
/// install past its upload, which changes the host, runs to its end; one
/// stopped here is stopped before its next step starts. A late cancel of
/// an operation that has ended stops nothing that followed.
fn cancel(core: &Core, host: &str, id: &str) -> Result<Value> {
    let mut running = core.state.host_installs.running.lock();
    match running.get(host) {
        Some(op) if op.id != id => Ok(json!({})),
        None => Ok(json!({})),
        Some(op) if op.install && !op.stoppable.stop() => {
            bail!(
                "River Pilot is being installed on {host}; past its upload an install runs to its end"
            )
        }
        Some(_) => {
            if let Some(op) = running.remove(host) {
                op.task.abort();
            }
            Ok(json!({}))
        }
    }
}
