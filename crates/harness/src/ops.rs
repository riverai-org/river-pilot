#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
#[cfg(target_os = "macos")]
use nix::libc;
#[cfg(unix)]
use nix::{sys::signal::Signal, unistd::Pid};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tracing::debug;
use tracing::warn;

use crate::{
    disk::{Space, ensure_room},
    isolation::Isolation,
    skills::{InvalidSkill, Skill},
    tools::{BoxFuture, Edit, Effect, MAX_OUTPUT, Operation, Outcome, bound_output},
};

/// What the model learns about a workspace at session start: its project
/// documents and skills, read on the machine that holds the workspace.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Discovery {
    pub docs: Vec<(PathBuf, String)>,
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub invalid_skills: Vec<InvalidSkill>,
}

/// Runs built-in tool operations against a workspace. `LocalExecutor` runs
/// them in this process; other implementations run them on another machine.
/// `Operation::Host`, `Operation::SkillUse`, and `Operation::Compact` never reach an executor.
pub trait Executor: Send + Sync {
    fn execute<'a>(
        &'a self,
        cwd: &'a Path,
        call_id: &'a str,
        operation: Operation,
    ) -> BoxFuture<'a, Outcome>;
    fn discover<'a>(&'a self, cwd: &'a Path) -> BoxFuture<'a, Result<Discovery>>;
    fn read_skill<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String>>;
    /// Saves a full tool result on the executor's machine and returns its readable path.
    fn capture_output<'a>(&'a self, output: &'a str) -> BoxFuture<'a, Result<PathBuf>>;
    /// Whether `path` names a full tool result `capture_output` saved (a
    /// regular `.txt` file in this executor's captures directory, not a
    /// shell's raw `.out`/`.err`), which a read-only thread may read back
    /// after a compaction dropped its mention.
    fn saved_capture(&self, _path: &Path) -> bool {
        false
    }
    /// This session's own private temporary directory (`TMPDIR`), made when
    /// it does not exist yet, so the file tools can use it before any command
    /// has. Touches the filesystem: call it off the async runtime.
    fn thread_tmpdir(&self) -> Option<PathBuf> {
        None
    }
    /// Makes a file attached on this machine readable by the executor's tools
    /// and returns its path there.
    fn stage_attachment<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<PathBuf>>;
    /// Resolves once the work of `call_id` that outlives its canceled
    /// future, such as an edit's writes, has ended; `None` when there is none.
    fn settled(&self, _call_id: &str) -> Option<BoxFuture<'static, ()>> {
        None
    }
    /// Resolves once no edit or write, also of a canceled call or an earlier
    /// session, is changing files, so a tool that reads or changes the
    /// workspace outside the executor can start.
    fn fence(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn kill(&self, call_id: &str);
    fn kill_all(&self);
    fn interrupt_all(&self);
}

pub struct LocalExecutor {
    pub captures: PathBuf,
    /// User skill directories, searched before the workspace's own.
    pub skill_roots: Vec<PathBuf>,
    /// Extra environment for every process this executor starts.
    pub env: Vec<(String, String)>,
    /// Reads the free space `capture_output` checks before it writes.
    free_space: fn(&Path) -> Result<Space>,
    /// Makes the `TMPDIR` every process this executor starts gets, before
    /// each start (`with_thread_tmpdir`).
    tmpdir: Option<Arc<dyn Fn() -> Result<PathBuf> + Send + Sync>>,
    /// Looks up the thread's existing private `TMPDIR` without creating it;
    /// `thread_tmpdir` falls back to `tmpdir` when it finds none.
    tmpdir_lookup: Option<Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>>,
    isolation: Option<Arc<Isolation>>,
    groups: Mutex<HashMap<String, river_pilot_process::GroupSignal>>,
    /// Every process this executor starts is started inside it, and its
    /// group registered there, so `close` kills every group a spawn under
    /// way when it was called started.
    spawns: SpawnFence,
    activity: Arc<Activity>,
    /// Held by each `edit_file` call until its files are written or
    /// restored, and by each `write_file` call until its write ends, so no
    /// edit or write reads or writes a file while another one changes files.
    /// Shared with the earlier sessions of a thread by `sharing_edits`.
    edits: Arc<tokio::sync::Mutex<()>>,
}

/// The executor's operations in flight, the signal that none is left, and
/// the calls whose work outlives their canceled future, until it ends.
#[derive(Default)]
struct Activity {
    calls: Mutex<Calls>,
    idle: tokio::sync::Notify,
    detached: Mutex<HashMap<String, tokio::sync::watch::Receiver<()>>>,
}

/// The executor's operations in flight, and whether it still starts new ones.
#[derive(Default)]
struct Calls {
    closed: bool,
    running: usize,
}

/// Counts one operation as running until it is dropped: when the operation
/// finishes, its future is dropped, or a task it started ends.
struct Running(Arc<Activity>);

impl Drop for Running {
    fn drop(&mut self) {
        let mut calls = self.0.calls.lock();
        calls.running -= 1;
        if calls.running == 0 {
            self.0.idle.notify_waiters();
        }
    }
}

/// Work a call hands to another task: counted as running, and reported by
/// `settled` for the call, until it is dropped.
struct Detached {
    running: Running,
    call_id: String,
    done: tokio::sync::watch::Sender<()>,
}

impl Drop for Detached {
    fn drop(&mut self) {
        let mut detached = self.running.0.detached.lock();
        if detached
            .get(&self.call_id)
            .is_some_and(|settled| settled.same_channel(&self.done.subscribe()))
        {
            detached.remove(&self.call_id);
        }
    }
}

/// Fences the starting of tool processes. Each spawn runs inside the fence
/// while it is open. `close` refuses every later spawn and returns once the
/// spawns under way have returned, so what runs after `close` (a kill, a
/// sweep for marked processes) sees every process they started. A spawn is
/// only the start of a process, never its run, so `close` waits briefly.
#[derive(Default)]
pub struct SpawnFence {
    state: Mutex<FenceState>,
    spawned: parking_lot::Condvar,
}

#[derive(Default)]
struct FenceState {
    closed: bool,
    /// Spawns under way.
    spawning: usize,
    /// `close` calls waiting for them.
    closing: usize,
}

impl SpawnFence {
    /// Runs `spawn` unless the fence is closed.
    pub fn spawn<T>(&self, spawn: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        {
            let mut state = self.state.lock();
            if state.closed {
                return Err(std::io::Error::other(
                    "tools are stopping; the process did not start",
                ));
            }
            state.spawning += 1;
        }
        struct Spawning<'a>(&'a SpawnFence);
        impl Drop for Spawning<'_> {
            fn drop(&mut self) {
                let mut state = self.0.state.lock();
                state.spawning -= 1;
                if state.spawning == 0 {
                    self.0.spawned.notify_all();
                }
            }
        }
        let _spawning = Spawning(self);
        spawn()
    }

    /// Refuses every later spawn and waits for the spawns under way.
    pub fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.closing += 1;
        while state.spawning > 0 {
            self.spawned.wait(&mut state);
        }
        state.closing -= 1;
    }

    /// Whether a `close` waits on a spawn under way.
    pub fn close_waits(&self) -> bool {
        let state = self.state.lock();
        state.closing > 0 && state.spawning > 0
    }
}

impl LocalExecutor {
    pub fn new(captures: PathBuf, skill_roots: Vec<PathBuf>, env: Vec<(String, String)>) -> Self {
        Self {
            captures,
            skill_roots,
            env,
            free_space: Space::of,
            tmpdir: None,
            tmpdir_lookup: None,
            isolation: None,
            groups: Mutex::new(HashMap::new()),
            spawns: SpawnFence::default(),
            activity: Arc::default(),
            edits: Arc::default(),
        }
    }

    /// Refuses every later operation and kills the running ones' process
    /// groups. A process being started when it is called is waited for and
    /// killed with the rest, so nothing it started outlives `close`'s
    /// return in its group. Operations already past their start finish or
    /// are dropped by their caller; `idle` resolves once none is left.
    pub fn close(&self) {
        self.activity.calls.lock().closed = true;
        self.spawns.close();
        self.kill_all();
    }

    /// Whether `close` has run.
    pub fn is_closed(&self) -> bool {
        self.activity.calls.lock().closed
    }

    /// Whether no operation is running.
    pub fn is_idle(&self) -> bool {
        self.activity.calls.lock().running == 0
    }

    /// Resolves once no operation is running.
    pub async fn idle(&self) {
        loop {
            let notified = self.activity.idle.notified();
            if self.activity.calls.lock().running == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Shares `earlier`'s edit lock, so this executor's edits and writes wait
    /// for the ones `earlier` still runs, such as a stopped session's.
    pub fn sharing_edits(mut self, earlier: &LocalExecutor) -> Self {
        self.edits = earlier.edits.clone();
        self
    }

    /// Whether this executor's edits and writes wait for `other`'s.
    pub fn shares_edits_with(&self, other: &LocalExecutor) -> bool {
        Arc::ptr_eq(&self.edits, &other.edits)
    }

    /// Reads free space with `free_space` instead of from the filesystem.
    pub fn with_free_space(mut self, free_space: fn(&Path) -> Result<Space>) -> Self {
        self.free_space = free_space;
        self
    }

    /// Gives every process this executor starts the directory `make`
    /// returns as `TMPDIR`. `make` runs before each start, so a directory
    /// that vanished meanwhile is made again (`tmpdir::thread_dir`); when it
    /// fails, the process keeps the `TMPDIR` it inherits.
    pub fn with_thread_tmpdir(
        mut self,
        make: impl Fn() -> Result<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        self.tmpdir = Some(Arc::new(make));
        self
    }

    /// Registers a side-effect-free lookup for this thread's existing private
    /// `TMPDIR`, tried before `with_thread_tmpdir`'s `make` (`Executor::thread_tmpdir`).
    pub fn with_existing_thread_tmpdir(
        mut self,
        lookup: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        self.tmpdir_lookup = Some(Arc::new(lookup));
        self
    }

    /// Runs `f` while no operation runs, and starts none until it returns;
    /// `None` without running it when one is running.
    pub fn while_idle<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let calls = self.activity.calls.lock();
        (calls.running == 0).then(f)
    }

    /// Runs each shell command in its own systemd scope under `isolation`'s
    /// slice; `None` runs them in this process's own cgroup.
    pub fn isolated(mut self, isolation: Option<Arc<Isolation>>) -> Self {
        self.isolation = isolation;
        self
    }

    pub async fn run(&self, cwd: &Path, call_id: &str, operation: Operation) -> Outcome {
        let running = {
            let mut calls = self.activity.calls.lock();
            (!calls.closed).then(|| {
                calls.running += 1;
                Running(self.activity.clone())
            })
        };
        let Some(_running) = running else {
            return Outcome {
                output: "Error: the agent session ended before this tool started".to_owned(),
                is_error: true,
                image: None,
                effects: Vec::new(),
            };
        };
        match run(self, cwd, call_id, operation).await {
            Ok(outcome) => outcome,
            Err(error) => Outcome {
                output: format!("Error: {error:#}"),
                is_error: true,
                image: None,
                effects: Vec::new(),
            },
        }
    }

    /// Counts the work `call_id` hands to another task as running, so `idle`
    /// and `settled` wait for it.
    fn detach(&self, call_id: &str) -> Detached {
        let (done, settled) = tokio::sync::watch::channel(());
        self.activity
            .detached
            .lock()
            .insert(call_id.to_owned(), settled);
        self.activity.calls.lock().running += 1;
        Detached {
            running: Running(self.activity.clone()),
            call_id: call_id.to_owned(),
            done,
        }
    }

    pub fn discover_sync(&self, cwd: &Path) -> Result<Discovery> {
        discover_in_roots(&self.skill_roots, cwd)
    }
}

fn discover_in_roots(skill_roots: &[PathBuf], cwd: &Path) -> Result<Discovery> {
    let (skills, invalid_skills) = crate::skills::discover(skill_roots, cwd)?;
    for invalid in &invalid_skills {
        warn!(path = %invalid.path, err = %invalid.error, "skipping invalid skill");
    }
    Ok(Discovery {
        docs: crate::context::project_docs(cwd, None),
        skills,
        invalid_skills,
    })
}

impl Executor for LocalExecutor {
    fn execute<'a>(
        &'a self,
        cwd: &'a Path,
        call_id: &'a str,
        operation: Operation,
    ) -> BoxFuture<'a, Outcome> {
        Box::pin(self.run(cwd, call_id, operation))
    }

    fn discover<'a>(&'a self, cwd: &'a Path) -> BoxFuture<'a, Result<Discovery>> {
        let skill_roots = self.skill_roots.clone();
        let cwd = cwd.to_path_buf();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || discover_in_roots(&skill_roots, &cwd))
                .await
                .map_err(|err| anyhow::anyhow!("workspace discovery task failed: {err}"))?
        })
    }

    fn read_skill<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move { crate::skills::read(path) })
    }

    fn capture_output<'a>(&'a self, output: &'a str) -> BoxFuture<'a, Result<PathBuf>> {
        Box::pin(async move {
            ensure_room(
                (self.free_space)(&self.captures)?,
                &self.captures,
                "the full tool output",
            )?;
            let path = self.captures.join(format!("{}.txt", uuid::Uuid::new_v4()));
            fs_err::tokio::create_dir_all(&self.captures).await?;
            if let Err(error) = fs_err::tokio::write(&path, output).await {
                fs_err::tokio::remove_file(&path).await.ok();
                return Err(error)
                    .with_context(|| format!("saving full tool output to {}", path.display()));
            }
            Ok(path)
        })
    }

    fn saved_capture(&self, path: &Path) -> bool {
        // A saved capture's path is always absolute. A relative one would be
        // checked here from this process's folder but read from the
        // thread's, which may hold a link out of it.
        if !path.is_absolute() {
            return false;
        }
        // Where the path really leads, not how it is spelled: a link in the
        // captures folder to a file elsewhere, a path that ends in `..`, or
        // a folder inside it is not a saved capture.
        let (Ok(captures), Ok(real)) = (
            std::fs::canonicalize(&self.captures),
            std::fs::canonicalize(path),
        ) else {
            return false;
        };
        // The captures folder also holds each shell's raw `.out` and `.err`:
        // only the `.txt` files `capture_output` writes are saved results.
        real.parent() == Some(captures.as_path())
            && real.extension().is_some_and(|extension| extension == "txt")
            && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
    }

    fn thread_tmpdir(&self) -> Option<PathBuf> {
        self.tmpdir_lookup
            .as_ref()
            .and_then(|lookup| lookup())
            .or_else(|| self.tmpdir.as_ref().and_then(|make| make().ok()))
    }

    fn stage_attachment<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<PathBuf>> {
        Box::pin(async move { Ok(path.to_owned()) })
    }

    fn fence(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            drop(self.edits.lock().await);
        })
    }

    fn settled(&self, call_id: &str) -> Option<BoxFuture<'static, ()>> {
        let mut settled = self.activity.detached.lock().get(call_id)?.clone();
        Some(Box::pin(async move {
            // Nothing is sent: the channel closes when the work ends.
            while settled.changed().await.is_ok() {}
        }))
    }

    /// Each through its handle (`GroupSignal`), which reaches a group only
    /// while its leader is unreaped: the command's own end
    /// (`GroupChild::end`) kills it until it is empty, then reaps it.
    fn kill_all(&self) {
        for (_, group) in self.groups.lock().drain() {
            group.send(river_pilot_process::SIGKILL);
        }
    }

    /// As `kill_all`, for one call.
    fn kill(&self, call_id: &str) {
        if let Some(group) = self.groups.lock().remove(call_id) {
            group.send(river_pilot_process::SIGKILL);
        }
    }

    fn interrupt_all(&self) {
        for group in self.groups.lock().values() {
            group.send(river_pilot_process::SIGINT);
        }
    }
}

/// Every process a thread's tools start carries `THREAD_ENV=<thread id>`,
/// and its descendants inherit it, so `kill_thread_processes` finds them even
/// after they leave the tool's process group. On macOS they also inherit an
/// open descriptor of the thread's mark file (`mark_tool`): macOS 27 shows
/// no process another's environment, but shows its owner what files a
/// process holds open.
pub const THREAD_ENV: &str = "RIVER_PILOT_THREAD_ID";

/// Marks `command` as one of thread `thread_id`'s tools, so that
/// `kill_thread_processes` finds it and every process it starts: it sets
/// `THREAD_ENV`, and on macOS the process opens the thread's mark file in
/// `dir` before it runs, without close-on-exec, so that its descendants hold
/// it open too. Only the process opens it, never this one, so no other child
/// this process forks meanwhile carries the mark. A descendant that closes
/// the descriptors it inherited, as some daemonizers and process launchers
/// do, drops the mark there.
pub fn mark_tool(command: &mut std::process::Command, thread_id: &str, dir: &Path) -> Result<()> {
    crate::stop_signal::record_mark(thread_id);
    command.env(THREAD_ENV, thread_id);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::{ffi::OsStrExt as _, process::CommandExt as _};

        fs_err::create_dir_all(dir)?;
        let path = dir.join(mark_file_name(thread_id));
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .with_context(|| format!("the mark file path {} holds a NUL", path.display()))?;
        // SAFETY: the closure runs in the child between fork and exec and
        // calls only open(2), which is async-signal-safe; `path` was
        // allocated before the fork.
        unsafe {
            command.pre_exec(move || {
                let flags = libc::O_RDONLY | libc::O_CREAT;
                if libc::open(path.as_ptr(), flags, 0o600 as libc::c_uint) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = dir;
    Ok(())
}

/// The name of thread `thread_id`'s mark file (`mark_tool`).
#[cfg(target_os = "macos")]
fn mark_file_name(thread_id: &str) -> String {
    format!("river-pilot-tools-{thread_id}")
}

/// Bounds the rescans for children forked before their parent was killed.
#[cfg(unix)]
const KILL_ROUNDS: usize = 10;

/// Sends SIGKILL to every process except this one that carries thread
/// `thread_id`'s mark (`mark_tool`), rescanning until none is left. Returns
/// how many processes it killed.
#[cfg(unix)]
pub fn kill_thread_processes(thread_id: &str) -> Result<usize> {
    let own = std::process::id();
    let mut killed = std::collections::HashSet::new();
    for _ in 0..KILL_ROUNDS {
        let found: Vec<u32> = marked_processes(thread_id)?
            .into_iter()
            .filter(|pid| *pid != own && !killed.contains(pid))
            .collect();
        if found.is_empty() {
            break;
        }
        for pid in found {
            killed.insert(pid);
            #[expect(
                clippy::disallowed_methods,
                reason = "tool machinery: one process by its own pid, a thread's tool process found by its mark, which may have left its tool's group"
            )]
            let sent = nix::sys::signal::kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
            if let Err(err) = sent {
                debug!(%err, pid, thread_id, "killing a tool process");
            }
        }
    }
    debug!(
        thread_id,
        killed = killed.len(),
        "killed the thread's tool processes"
    );
    Ok(killed.len())
}

/// On Windows, every tool command's process tree runs inside a Win32 Job Object
/// owned by `LocalExecutor::groups` (`river-pilot-process`), which terminates all
/// descendants atomically on cancel/stop/drop.
#[cfg(windows)]
pub fn kill_thread_processes(_thread_id: &str) -> Result<usize> {
    Ok(0)
}

/// Every process whose environment holds `THREAD_ENV=thread_id` as one
/// variable.
#[cfg(target_os = "linux")]
fn marked_processes(thread_id: &str) -> Result<Vec<u32>> {
    let marker = format!("{THREAD_ENV}={thread_id}");
    let mut marked = Vec::new();
    for entry in fs_err::read_dir("/proc")? {
        let Some(pid) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(environ) = fs_err::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        if environ
            .split(|byte| *byte == 0)
            .any(|var| var == marker.as_bytes())
        {
            marked.push(pid);
        }
    }
    Ok(marked)
}

/// Every process that holds thread `thread_id`'s mark file open, or whose
/// environment holds `THREAD_ENV=thread_id` as one variable, read with
/// `sysctl(KERN_PROCARGS2)`. macOS 27 returns no environment there, but
/// earlier versions do, and a tool started before the mark file existed
/// carries only the variable.
#[cfg(target_os = "macos")]
fn marked_processes(thread_id: &str) -> Result<Vec<u32>> {
    let marker = format!("{THREAD_ENV}={thread_id}");
    let file = mark_file_name(thread_id);
    Ok(all_pids()?
        .into_iter()
        .filter(|pid| {
            holds_file(*pid, &file)
                || environment(*pid)
                    .is_some_and(|vars| vars.iter().any(|var| var == marker.as_bytes()))
        })
        .collect())
}

/// The pid of every process, as the kernel lists them
/// (`proc_listallpids`), read in this process: no program is started to
/// find them. Never pid 0, which `kill` takes for this process's own
/// group. This process is always in the list, so an empty one is an error,
/// never taken for no processes.
#[cfg(target_os = "macos")]
fn all_pids() -> Result<Vec<u32>> {
    // SAFETY: with no buffer the call writes nothing; it returns how many
    // pids the list holds now, with room to spare.
    let mut room = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    loop {
        let capacity = usize::try_from(room)
            .ok()
            .filter(|room| *room > 0)
            .ok_or_else(std::io::Error::last_os_error)
            .context("sizing the list of processes")?;
        let mut pids: Vec<libc::pid_t> = vec![0; capacity];
        let bytes = libc::c_int::try_from(capacity * std::mem::size_of::<libc::pid_t>())
            .context("sizing the list of processes")?;
        // SAFETY: `pids` has `bytes` writable bytes; the call writes at most
        // that many and returns how many pids it wrote.
        let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let listed = usize::try_from(listed)
            .ok()
            .filter(|listed| *listed > 0)
            .ok_or_else(std::io::Error::last_os_error)
            .context("listing processes")?;
        if listed < capacity {
            pids.truncate(listed);
            return Ok(pids
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid != 0)
                .collect());
        }
        // The list filled the buffer: processes started meanwhile.
        room = libc::c_int::try_from(capacity * 2).context("sizing the list of processes")?;
    }
}

/// `PROC_PIDFDVNODEPATHINFO` of `<sys/proc_info.h>`, which libc does not
/// declare.
#[cfg(target_os = "macos")]
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;

/// `struct vnode_fdinfowithpath` of `<sys/proc_info.h>`, what
/// `PROC_PIDFDVNODEPATHINFO` writes: a `struct proc_fileinfo`, which libc
/// does not declare and nothing here reads, then the vnode and its path.
#[cfg(target_os = "macos")]
#[repr(C)]
struct VnodeFdInfoWithPath {
    _file: [u64; 3],
    vnode: libc::vnode_info_path,
}

#[cfg(target_os = "macos")]
const _: () = assert!(std::mem::size_of::<VnodeFdInfoWithPath>() == 1200);

/// Whether `pid` holds open a file named `name`, as its owner may read with
/// `proc_pidinfo(PROC_PIDLISTFDS)` and `proc_pidfdinfo`. `false` when it may
/// not, or the process has exited.
#[cfg(target_os = "macos")]
fn holds_file(pid: u32, name: &str) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    let Ok(pid) = libc::c_int::try_from(pid) else {
        return false;
    };
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    let empty = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    // SAFETY: with no buffer the call writes nothing and returns the size
    // the list needs.
    let mut needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let fds = loop {
        let Ok(bytes) = usize::try_from(needed) else {
            return false;
        };
        if bytes == 0 {
            return false;
        }
        let mut fds = vec![empty; bytes / entry + 1];
        let Ok(room) = libc::c_int::try_from(fds.len() * entry) else {
            return false;
        };
        // SAFETY: `fds` has `room` writable bytes; the call writes at most
        // that many and returns how many it wrote.
        let written = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), room)
        };
        if written <= 0 {
            return false;
        }
        if written < room {
            fds.truncate(written as usize / entry);
            break fds;
        }
        // The list filled the buffer: the process opened more meanwhile.
        needed = room.saturating_mul(2);
    };
    fds.iter()
        .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
        .any(|fd| {
            let size = std::mem::size_of::<VnodeFdInfoWithPath>() as libc::c_int;
            // SAFETY: every field is an integer or an array of them, for
            // which zero is a valid value.
            let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
            // SAFETY: `info` has `size` writable bytes, all the call writes.
            let written = unsafe {
                libc::proc_pidfdinfo(
                    pid,
                    fd.proc_fd,
                    PROC_PIDFDVNODEPATHINFO,
                    (&raw mut info).cast(),
                    size,
                )
            };
            if written != size {
                return false;
            }
            let path: Vec<u8> = info
                .vnode
                .vip_path
                .as_flattened()
                .iter()
                .take_while(|byte| **byte != 0)
                .map(|byte| *byte as u8)
                .collect();
            Path::new(std::ffi::OsStr::from_bytes(&path)).file_name()
                == Some(std::ffi::OsStr::new(name))
        })
}

/// Only macOS needs the mark file.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn holds_file(_pid: u32, _name: &str) -> bool {
    false
}

/// The environment of `pid`, or `None` when this user may not read it or
/// the process has exited. `KERN_PROCARGS2` lays out `argc`, the executable
/// path, NUL padding, `argc` arguments, then the environment, each entry
/// NUL-terminated and the environment ended by an empty entry.
#[cfg(target_os = "macos")]
fn environment(pid: u32) -> Option<Vec<Vec<u8>>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `mib` names two valid levels, `argmax` is a writable c_int, and
    // `size` holds its size; nothing is written to the kernel.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut argmax).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || argmax <= 0 {
        return None;
    }
    let mut buffer = vec![0u8; argmax as usize];
    let mut size = buffer.len();
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        libc::c_int::try_from(pid).ok()?,
    ];
    // SAFETY: `buffer` has `size` writable bytes; sysctl writes at most that
    // many and stores the length it wrote back into `size`.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?);
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let strings_start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let mut entries = rest[strings_start..].split(|byte| *byte == 0);
    for _ in 0..argc {
        entries.next()?;
    }
    Some(
        entries
            .take_while(|entry| !entry.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
    )
}

fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    }
}

async fn run(
    executor: &LocalExecutor,
    cwd: &Path,
    call_id: &str,
    operation: Operation,
) -> Result<Outcome> {
    // Edits and writes hold the edit lock while they change files, also
    // after their call is canceled or their session stopped. Every other
    // tool waits for them before it starts, then runs alongside the others.
    if !matches!(
        operation,
        Operation::EditFile { .. } | Operation::WriteFile { .. }
    ) {
        executor.fence().await;
    }
    match operation {
        Operation::Shell {
            command,
            max_output,
            timeout_secs,
        } => shell(executor, cwd, call_id, command, max_output, timeout_secs).await,
        Operation::Search(args) => Ok(Outcome {
            output: crate::search::search(cwd, args).await?,
            ..Outcome::default()
        }),
        Operation::ReadFile {
            path,
            offset,
            byte_offset,
            limit,
            max_output,
        } => {
            let resolved = resolve(cwd, &path);
            let output = tokio::task::spawn_blocking(move || {
                let mut file = fs_err::File::open(&resolved)?;
                if let Some(position) = byte_offset {
                    file.seek(SeekFrom::Start(position)).with_context(|| {
                        format!("seeking {} to byte {position}", resolved.display())
                    })?;
                }
                read_lines(
                    &mut BufReader::new(file),
                    offset,
                    byte_offset,
                    limit,
                    max_output,
                )
                .with_context(|| {
                    format!(
                        "reading {} from line {offset}, byte_offset {byte_offset:?}",
                        resolved.display()
                    )
                })
            })
            .await
            .context("File reader task failed")??;
            Ok(Outcome {
                output,
                ..Outcome::default()
            })
        }
        Operation::EditFile { edits } => {
            edit_files(executor, Arc::new(LocalFiles), call_id, cwd, &edits).await
        }
        Operation::WriteFile { path, content } => {
            let held = executor.edits.clone().lock_owned().await;
            let detached = executor.detach(call_id);
            let resolved = crate::policy::resolve_path(&resolve(cwd, &path))
                .with_context(|| format!("resolving {path}"))?;
            let existed = resolved.exists();
            let removed = if existed {
                fs_err::tokio::read_to_string(&resolved)
                    .await
                    .map(|c| c.lines().count() as u32)
                    .unwrap_or(0)
            } else {
                0
            };
            if let Some(parent) = resolved.parent() {
                fs_err::tokio::create_dir_all(parent).await?;
            }
            let lines = content.lines().count();
            let target = resolved.clone();
            outlive(held, detached, async move {
                fs_err::tokio::write(&target, content).await
            })
            .await?
            .with_context(|| format!("writing {}", resolved.display()))?;
            Ok(Outcome {
                output: format!(
                    "{} {} ({} lines)",
                    if existed { "Overwrote" } else { "Created" },
                    resolved.display(),
                    lines
                ),
                image: None,
                is_error: false,
                effects: vec![Effect::Edit {
                    path: resolved.to_string_lossy().into_owned(),
                    added: lines as u32,
                    removed,
                }],
            })
        }
        Operation::ViewImage { path } => {
            let resolved = resolve(cwd, &path);
            let bytes = fs_err::tokio::read(&resolved)
                .await
                .with_context(|| format!("reading {}", resolved.display()))?;
            if bytes.len() > 20 * 1024 * 1024 {
                bail!("image exceeds 20 MiB");
            }
            let mime = crate::messages::sniffed_media_type(&bytes).with_context(|| {
                format!(
                    "{} is not a PNG, JPEG, GIF or WebP image",
                    resolved.display()
                )
            })?;
            Ok(Outcome {
                output: format!("Image {} attached to the next message.", resolved.display()),
                image: Some((mime.to_owned(), bytes)),
                is_error: false,
                effects: Vec::new(),
            })
        }
        Operation::Compact | Operation::SkillUse { .. } | Operation::Host { .. } => {
            bail!("compact, skill_use, and host tools are run by the coordinator, not an executor")
        }
    }
}

/// The file access `edit_files` needs, so a test can replace it.
trait EditFiles: Send + Sync + 'static {
    /// The identity of the file at `path`, such as its device and inode:
    /// the same for every path that names it, through symlinks or links.
    fn identify<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>>;
    fn read<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>>;
    fn write<'a>(&'a self, path: &'a Path, content: &'a str) -> BoxFuture<'a, Result<()>>;
}

/// Returns the Windows shell program (`pwsh.exe` if found on `PATH`, else
/// built-in Windows `powershell.exe`) and its command-execution flags.
#[cfg(windows)]
pub(crate) fn windows_shell() -> (std::ffi::OsString, &'static [&'static str]) {
    let program = std::env::var_os("PATH")
        .and_then(|path| river_pilot_process::program::find(std::ffi::OsStr::new("pwsh"), &path))
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|| std::ffi::OsString::from("powershell.exe"));
    (program, &["-NoProfile", "-NonInteractive", "-Command"])
}

#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let file = fs_err::File::open(path)?;
    // SAFETY: POD Win32 struct populated by `GetFileInformationByHandle`.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("identifying {}", path.display()));
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(format!("{}:{index}", info.dwVolumeSerialNumber))
}

struct LocalFiles;

impl EditFiles for LocalFiles {
    fn identify<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            #[cfg(unix)]
            {
                let metadata = fs_err::tokio::metadata(path).await?;
                Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
            }
            #[cfg(windows)]
            {
                let path = path.to_owned();
                tokio::task::spawn_blocking(move || windows_file_identity(&path))
                    .await
                    .context("identifying file")?
            }
        })
    }

    fn read<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move { Ok(fs_err::tokio::read_to_string(path).await?) })
    }

    fn write<'a>(&'a self, path: &'a Path, content: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(fs_err::tokio::write(path, content).await?) })
    }
}

/// A file `edit_files` changes: where it was first named, its identity when
/// the edits name several paths, and its content before and after.
struct Staged {
    path: PathBuf,
    identity: Option<String>,
    original: String,
    content: String,
    replacements: u32,
    added: u32,
    removed: u32,
}

/// Applies `edits` in order, edits to one file in sequence, and writes the
/// changed files only once every edit has succeeded. A failing edit is named
/// in the error. When several edits fail to write, every file they may
/// have changed is restored.
/// The executor's edit lock is held, the executor busy and the call
/// `call_id` unsettled until the files are written or restored.
async fn edit_files(
    executor: &LocalExecutor,
    files: Arc<dyn EditFiles>,
    call_id: &str,
    cwd: &Path,
    edits: &[Edit],
) -> Result<Outcome> {
    let held = executor.edits.clone().lock_owned().await;
    let detached = executor.detach(call_id);
    let first = edits.first().map(|edit| resolve(cwd, &edit.path));
    let several_paths = edits
        .iter()
        .any(|edit| Some(resolve(cwd, &edit.path)) != first);
    let mut staged: Vec<Staged> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let applied = stage(&*files, cwd, edit, several_paths, &mut staged).await;
        if edits.len() == 1 {
            applied?;
        } else {
            applied.with_context(|| {
                format!(
                    "edit {} of {} failed, so no file was changed",
                    index + 1,
                    edits.len()
                )
            })?;
        }
    }
    // The files are always left all written or all restored.
    let single = edits.len() == 1;
    let staged = outlive(held, detached, commit(files, staged, single)).await??;
    let output = staged
        .iter()
        .map(|file| {
            format!(
                "Edited {} ({} replacement{})",
                file.path.display(),
                file.replacements,
                if file.replacements == 1 { "" } else { "s" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let effects = staged
        .into_iter()
        .map(|file| Effect::Edit {
            path: file.path.display().to_string(),
            added: file.added,
            removed: file.removed,
        })
        .collect();
    Ok(Outcome {
        output,
        image: None,
        is_error: false,
        effects,
    })
}

/// Runs `work`, which changes files, to its end in a task of its own, even
/// when the call is canceled and drops this future. The edit lock stays
/// `held`, and the call `detached`, until the work ends.
async fn outlive<T: Send + 'static>(
    held: tokio::sync::OwnedMutexGuard<()>,
    detached: Detached,
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    tokio::spawn(async move {
        let result = work.await;
        drop(held);
        drop(detached);
        result
    })
    .await
    .context("changing files")
}

/// Writes every staged file. When a write fails, restores the files in
/// reverse order, from the failed one, which may have changed too, so each
/// restore can use the space the later files gave back. A `single` edit
/// fails as it always has, with no restore.
async fn commit(
    files: Arc<dyn EditFiles>,
    staged: Vec<Staged>,
    single: bool,
) -> Result<Vec<Staged>> {
    for (index, file) in staged.iter().enumerate() {
        let Err(error) = files.write(&file.path, &file.content).await else {
            continue;
        };
        if single {
            return Err(error.context(format!("writing {}", file.path.display())));
        }
        let mut unrestored = Vec::new();
        for written in staged[..=index].iter().rev() {
            if files.write(&written.path, &written.original).await.is_err() {
                unrestored.push(written.path.display().to_string());
            }
        }
        let display = file.path.display();
        return Err(error.context(if unrestored.is_empty() {
            format!("writing {display}; every file was restored")
        } else {
            format!(
                "writing {display}; could not restore {}",
                unrestored.join(", ")
            )
        }));
    }
    Ok(staged)
}

/// Applies `edit` to its file in `staged`, reading the file on its first
/// edit. When the edits name several paths, paths are matched by the file's
/// real path, so every alias of one file edits one copy.
async fn stage(
    files: &dyn EditFiles,
    cwd: &Path,
    edit: &Edit,
    several_paths: bool,
    staged: &mut Vec<Staged>,
) -> Result<()> {
    let path = resolve(cwd, &edit.path);
    let index = match staged.iter().position(|file| file.path == path) {
        Some(index) => index,
        None => {
            let identity = if several_paths {
                Some(
                    files
                        .identify(&path)
                        .await
                        .with_context(|| format!("resolving {}", path.display()))?,
                )
            } else {
                None
            };
            let alias = identity.as_ref().and_then(|identity| {
                staged
                    .iter()
                    .position(|file| file.identity.as_ref() == Some(identity))
            });
            match alias {
                Some(index) => index,
                None => {
                    let original = files
                        .read(&path)
                        .await
                        .with_context(|| format!("reading {}", path.display()))?;
                    staged.push(Staged {
                        path,
                        identity,
                        content: original.clone(),
                        original,
                        replacements: 0,
                        added: 0,
                        removed: 0,
                    });
                    staged.len() - 1
                }
            }
        }
    };
    let file = &mut staged[index];
    let (updated, count) = replace(&file.path.display().to_string(), &file.content, edit)?;
    file.content = updated;
    file.replacements += count;
    file.added += edit.new.lines().count() as u32 * count;
    file.removed += edit.old.lines().count() as u32 * count;
    Ok(())
}

/// `content`, the file at `display`, with `edit` applied, and the number of
/// replacements.
fn replace(display: &str, content: &str, edit: &Edit) -> Result<(String, u32)> {
    let matches = content.matches(edit.old.as_str()).count();
    if matches == 0 {
        bail!("old_string not found in {display}");
    }
    if matches > 1 && !edit.replace_all {
        bail!(
            "old_string matches {matches} times in {display}; include more context or set replace_all"
        );
    }
    Ok(if edit.replace_all {
        (content.replace(&edit.old, &edit.new), matches as u32)
    } else {
        (content.replacen(&edit.old, &edit.new, 1), 1)
    })
}

#[cfg(test)]
thread_local! {
    /// Runs once in `shell`, after it registers the process group and
    /// before it checks whether the executor closed.
    static AFTER_SPAWN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `shell`, inside the spawn fence, before the spawn.
    static BEFORE_SPAWN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `shell`, inside the spawn fence, once the group is
    /// registered.
    static SPAWNED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

async fn shell(
    executor: &LocalExecutor,
    cwd: &Path,
    call_id: &str,
    command: String,
    max_output: usize,
    timeout_secs: u64,
) -> Result<Outcome> {
    let out_path = executor.captures.join(format!("{call_id}.out"));
    let err_path = executor.captures.join(format!("{call_id}.err"));
    // Under the floor nothing is written: the output goes to pipes, and the
    // first and last bytes an excerpt shows are kept in memory (`Kept`).
    let refused = ensure_room(
        (executor.free_space)(&executor.captures)?,
        &executor.captures,
        "this command's full output",
    )
    .err();
    let (stdout_to, stderr_to) = match refused {
        Some(_) => (Stdio::piped(), Stdio::piped()),
        None => {
            fs_err::tokio::create_dir_all(&executor.captures).await?;
            let out_file = fs_err::File::create(&out_path)?;
            let err_file = fs_err::File::create(&err_path)?;
            (
                Stdio::from(out_file.into_parts().0),
                Stdio::from(err_file.into_parts().0),
            )
        }
    };
    // The thread's own TMPDIR, made again if it vanished. When it cannot be
    // made (/tmp is full or read-only), the command runs with the TMPDIR it
    // inherits, as it did before thread TMPDIRs existed, rather than failing,
    // and its output says so: the agent sees why its TMPDIR is not private.
    let (tmpdir, tmpdir_note) = match &executor.tmpdir {
        Some(make) => match make() {
            Ok(dir) => (Some(dir), None),
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "a thread's TMPDIR could not be made; its tool runs with the inherited TMPDIR"
                );
                (
                    None,
                    Some(format!(
                        "Note: this thread's private TMPDIR could not be made ({error:#}); \
                         the command ran with the TMPDIR River Pilot inherited."
                    )),
                )
            }
        },
        None => (None, None),
    };
    // The shell runs under a tool parent of its own when this process has
    // one, so the command never has this process as its parent.
    let parent = crate::tool_parent::program();
    #[cfg(unix)]
    let (shell_program, shell_flags): (std::ffi::OsString, &'static [&'static str]) =
        (std::ffi::OsString::from("bash"), &["-lc"]);
    #[cfg(windows)]
    let (shell_program, shell_flags) = windows_shell();
    let program = parent.map_or(shell_program.as_os_str(), Path::as_os_str);
    let (mut launcher, scope) = match &executor.isolation {
        Some(isolation) => {
            let (launcher, unit) = isolation.command(program).await?;
            // Cleans up after the scope should this future be dropped, as a
            // canceled call's is, before `oom_killed` below does.
            let guard = crate::isolation::ScopeGuard::new(isolation.clone(), unit.clone());
            (launcher, Some((isolation, unit, guard)))
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: the agent's tool command, under its tool parent and scope, in a group `GroupChild::adopt` owns and ends"
        )]
        None => (crate::environment::command(program).await?, None),
    };
    if let Some((_, thread)) = executor.env.iter().find(|(key, _)| key == THREAD_ENV) {
        mark_tool(launcher.as_std_mut(), thread, &executor.captures)?;
    }
    if parent.is_some() {
        let mut argv: Vec<&std::ffi::OsStr> = Vec::with_capacity(shell_flags.len() + 2);
        argv.push(shell_program.as_os_str());
        for flag in shell_flags {
            argv.push(std::ffi::OsStr::new(flag));
        }
        argv.push(command.as_ref());
        crate::tool_parent::wrap(&mut launcher, &argv);
    } else {
        launcher.args(shell_flags).arg(&command);
    }
    #[cfg(unix)]
    if parent.is_none() {
        // A tool parent leads a session, and with it a process group, of its
        // own (`tool_parent::wrap`).
        launcher.process_group(0);
    }
    launcher
        .current_dir(cwd)
        .env_remove("RIVER_PILOT_INSTANCE_ID")
        .env_remove("RIVER_PILOT_INSTANCE_NAME")
        .env_remove("RIVER_PILOT_INSTANCE_HOME")
        .envs(executor.env.iter().map(|(key, value)| (key, value)))
        .envs(tmpdir.iter().map(|dir| ("TMPDIR", dir)))
        .stdin(Stdio::null())
        .stdout(stdout_to)
        .stderr(stderr_to);
    #[cfg(windows)]
    if let Some(dir) = &tmpdir {
        launcher.env("TEMP", dir).env("TMP", dir);
    }
    let (mut child, signal) = executor
        .spawns
        .spawn(|| {
            #[cfg(test)]
            BEFORE_SPAWN.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            // Its group owned by `river_pilot_process`, which ends it, the shell
            // and all it started, before it reaps the shell: dropped, as a
            // cancelled call's is, too.
            let child = river_pilot_process::GroupChild::adopt(
                launcher.into_std(),
                river_pilot_process::Leftovers::Kill,
            )?;
            if parent.is_some()
                && let Some(pid) = child.id()
            {
                crate::tool_parent::record(pid);
            }
            let signal = child.signaller();
            executor.groups.lock().insert(call_id.to_owned(), signal);
            #[cfg(test)]
            SPAWNED.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            Ok((child, signal))
        })
        .with_context(|| format!("starting bash for {command}"))?;
    let kept = [
        child
            .take_stdout()
            .map(|pipe| Kept::start(pipe, max_output)),
        child
            .take_stderr()
            .map(|pipe| Kept::start(pipe, max_output)),
    ];
    #[cfg(test)]
    AFTER_SPAWN.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // `close` marks the executor closed before it kills the registered
    // groups, so a group registered after that kill sees `closed` here.
    if executor.is_closed() {
        signal.send(river_pilot_process::SIGKILL);
    }
    // Its exit; then the group, what the command left behind with it, is
    // killed until it is empty and the shell reaped (`Leftovers::Kill`).
    // Past the timeout the command is ended the same way.
    let waited = tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await;
    executor.groups.lock().remove(call_id);
    let (status, timed_out) = match waited {
        Ok(status) => (Some(status?), false),
        Err(_) => {
            child.end().await?;
            (None, true)
        }
    };
    let oom = match scope {
        Some((isolation, unit, guard)) => {
            let killed = isolation.oom_killed(&unit).await;
            // `oom_killed` cleans up after the scope from here.
            guard.disarm();
            match killed {
                Ok(true) => Some(isolation.oom_message()),
                Ok(false) => None,
                Err(error) => {
                    warn!(error = format!("{error:#}"), %unit, "reading why a tool scope ended");
                    None
                }
            }
        }
        None => None,
    };
    let [stdout, stderr] = match kept {
        [Some(out), Some(err)] => [out.text(max_output).await, err.text(max_output).await],
        _ => [
            read_capture(&out_path, max_output).await?,
            read_capture(&err_path, max_output).await?,
        ],
    };
    let exit_code = status.and_then(|s| s.code());
    let is_error = oom.is_some() || timed_out || exit_code != Some(0);
    let mut parts = Vec::new();
    if !stdout.trim().is_empty() {
        parts.push(stdout);
    }
    if !stderr.trim().is_empty() {
        parts.push(format!("Stderr:\n{stderr}"));
    }
    if let Some(oom) = oom {
        parts.push(oom);
    } else if timed_out {
        parts.push(format!("Error: command killed after {timeout_secs}s"));
    } else if let Some(code) = exit_code
        && code != 0
    {
        parts.push(format!("Exit code: {code}"));
    } else if status.is_some_and(|s| s.code().is_none()) {
        parts.push("Error: command terminated by signal".to_owned());
    }
    if parts.is_empty() {
        parts.push("(no output)".to_owned());
    }
    parts.extend(tmpdir_note);
    if let Some(refused) = refused {
        parts.push(format!("[{refused}]"));
    }
    Ok(Outcome {
        output: parts.join("\n"),
        is_error,
        image: None,
        effects: vec![Effect::Command {
            text: command,
            exit_code,
        }],
    })
}

/// A command's first and last output bytes, kept in memory when its disk is
/// under the floor. Dropping it stops its reader.
struct Kept {
    bytes: Arc<Mutex<KeptBytes>>,
    reader: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct KeptBytes {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: bool,
}

impl Kept {
    fn start(
        mut pipe: impl tokio::io::AsyncRead + Unpin + Send + 'static,
        max_output: usize,
    ) -> Self {
        let end = max_output.min(MAX_OUTPUT) * 4;
        let bytes = Arc::new(Mutex::new(KeptBytes::default()));
        let kept = bytes.clone();
        let reader = tokio::spawn(async move {
            let mut buffer = [0u8; 8192];
            while let Ok(read @ 1..) = tokio::io::AsyncReadExt::read(&mut pipe, &mut buffer).await {
                let kept = &mut *kept.lock();
                for &byte in &buffer[..read] {
                    if kept.head.len() < end {
                        kept.head.push(byte);
                        continue;
                    }
                    if kept.tail.len() == end {
                        kept.tail.pop_front();
                        kept.dropped = true;
                    }
                    kept.tail.push_back(byte);
                }
            }
        });
        Self { bytes, reader }
    }

    /// The excerpt, once the pipe closes or, when a process that left the
    /// command's group holds it open, a second after the command ended.
    async fn text(mut self, max_output: usize) -> String {
        // Under the floor only: the longest the call waits, once the command
        // has ended, for a pipe a process that left its group still holds;
        // then the excerpt read so far is taken and the reader stopped, so a
        // stray process cannot keep the call open.
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        let kept = &*self.bytes.lock();
        let tail: Vec<u8> = kept.tail.iter().copied().collect();
        let text = if kept.dropped {
            let head_end = match std::str::from_utf8(&kept.head) {
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                _ => kept.head.len(),
            };
            let tail_start = tail
                .iter()
                .position(|byte| byte & 0xc0 != 0x80)
                .unwrap_or(tail.len());
            format!(
                "{}\n[... output truncated ...]\n{}",
                String::from_utf8_lossy(&kept.head[..head_end]),
                String::from_utf8_lossy(&tail[tail_start..]).trim_end()
            )
        } else {
            String::from_utf8_lossy(&[kept.head.as_slice(), &tail].concat())
                .trim_end()
                .to_owned()
        };
        bound_output(&text, max_output.min(MAX_OUTPUT), None)
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn read_capture(path: &Path, max_output: usize) -> Result<String> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut file = fs_err::File::open(&path)?;
        capture_excerpt(&mut file, max_output, &path)
            .with_context(|| format!("reading command capture {}", path.display()))
    })
    .await
    .context("Command capture reader task failed")?
}

fn capture_excerpt(
    reader: &mut (impl Read + Seek),
    max_output: usize,
    path: &Path,
) -> Result<String> {
    let max_output = max_output.min(MAX_OUTPUT);
    let length = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut head = Vec::new();
    if length <= (max_output * 4) as u64 {
        reader.by_ref().take(length).read_to_end(&mut head)?;
        return Ok(bound_output(
            String::from_utf8_lossy(&head).trim_end(),
            max_output,
            Some(&path.to_string_lossy()),
        ));
    }
    let head_chars = max_output / 2;
    let tail_chars = max_output - head_chars;
    reader
        .take((head_chars * 4) as u64)
        .read_to_end(&mut head)?;
    let tail_bytes = ((tail_chars * 4 + 3) as u64).min(length) as usize;
    reader.seek(SeekFrom::End(-(tail_bytes as i64)))?;
    let mut tail = Vec::new();
    reader
        .by_ref()
        .take(tail_bytes as u64)
        .read_to_end(&mut tail)?;
    let boundary = tail
        .iter()
        .position(|byte| byte & 0xc0 != 0x80)
        .unwrap_or(tail.len());
    let head: String = String::from_utf8_lossy(&head)
        .chars()
        .take(head_chars)
        .collect();
    let tail: String = String::from_utf8_lossy(&tail[boundary..])
        .chars()
        .rev()
        .take(tail_chars)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Ok(format!(
        "{head}\n[... output truncated; full output at {} ...]\n{tail}",
        path.display()
    ))
}

fn read_lines(
    reader: &mut impl BufRead,
    offset: usize,
    byte_offset: Option<u64>,
    limit: usize,
    max_output: usize,
) -> Result<String> {
    let max_output = max_output.min(MAX_OUTPUT);
    let mut number = 1usize;
    let mut position = byte_offset.unwrap_or(0);
    let start = if byte_offset.is_some() {
        1
    } else {
        offset.max(1)
    };
    while number < start {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(String::new());
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(buffer.len(), |index| index + 1);
        reader.consume(consumed);
        position += consumed as u64;
        if newline.is_some() {
            number += 1;
        }
    }
    let mut remaining = max_output;
    let mut body = String::new();
    let mut note = String::new();
    for _ in 0..limit {
        if reader.fill_buf()?.is_empty() {
            break;
        }
        let prefix = if byte_offset.is_some() {
            format!("byte {position}|")
        } else {
            format!("{number}|")
        };
        let prefix_chars = prefix.len() + usize::from(!body.is_empty());
        if remaining <= prefix_chars {
            note = if byte_offset.is_some() {
                format!("\n[... output truncated; continue with byte_offset {position} ...]")
            } else {
                format!(
                    "\n[... output truncated; continue with offset {number} or byte_offset {position} ...]"
                )
            };
            break;
        }
        let text_limit = remaining - prefix_chars;
        let mut bytes = Vec::new();
        let capacity = text_limit * 4 + 2;
        let mut terminated = false;
        while bytes.len() < capacity {
            let buffer = reader.fill_buf()?;
            if buffer.is_empty() {
                break;
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let consumed = newline
                .map_or(buffer.len(), |index| index + 1)
                .min(capacity - bytes.len());
            bytes.extend_from_slice(&buffer[..consumed]);
            reader.consume(consumed);
            if bytes.last() == Some(&b'\n') {
                terminated = true;
                break;
            }
        }
        let consumed = bytes.len();
        let partial = !terminated && !reader.fill_buf()?.is_empty();
        if terminated {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) if partial && error.error_len().is_none() => {
                std::str::from_utf8(&bytes[..error.valid_up_to()])?
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Line {number} is not valid UTF-8 at byte {position}; byte_offset must start at a UTF-8 boundary")
                });
            }
        };
        let truncated = partial || text.chars().count() > text_limit;
        remaining -= text.chars().take(text_limit).count() + prefix_chars;
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&prefix);
        let displayed_start = body.len();
        body.extend(text.chars().take(text_limit));
        if truncated {
            position += (body.len() - displayed_start) as u64;
            note = format!(
                "\n[... line {number} truncated at output limit; continue with byte_offset {position} ...]"
            );
            break;
        }
        position += consumed as u64;
        number = number.saturating_add(1);
    }
    if note.is_empty() && !reader.fill_buf()?.is_empty() {
        note = if byte_offset.is_some() {
            format!("\n[... more lines; continue with byte_offset {position} ...]")
        } else {
            format!(
                "\n[... more lines; continue with offset {number} or byte_offset {position} ...]"
            )
        };
    }
    body.push_str(&note);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::io::{self, Cursor, Write};

    fn context(dir: &Path) -> LocalExecutor {
        LocalExecutor::new(dir.join("captures"), Vec::new(), Vec::new())
    }

    async fn execute(executor: &LocalExecutor, call_id: &str, operation: Operation) -> Outcome {
        executor
            .run(executor.captures.parent().unwrap(), call_id, operation)
            .await
    }

    /// A read-only thread may read back a file the executor saved, and
    /// nothing a path only seems to name in its captures folder.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_file_the_executor_saved_is_a_saved_capture() {
        let dir = tempfile::tempdir().unwrap();
        let executor = context(dir.path());
        let saved = executor.capture_output("the full result").await.unwrap();
        assert!(executor.saved_capture(&saved));
        // The same file, spelled through a link to the captures folder.
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&executor.captures, &alias).unwrap();
        assert!(executor.saved_capture(&alias.join(saved.file_name().unwrap())));

        let secret = dir.path().join("secret.txt");
        fs_err::write(&secret, "not a capture").unwrap();
        let linked = executor.captures.join("linked.txt");
        std::os::unix::fs::symlink(&secret, &linked).unwrap();
        let raw_out = executor.captures.join("call.out");
        fs_err::write(&raw_out, "raw stdout").unwrap();
        let raw_err = executor.captures.join("call.err");
        fs_err::write(&raw_err, "raw stderr").unwrap();
        let folder = executor.captures.join("folder");
        fs_err::create_dir(&folder).unwrap();
        fs_err::write(folder.join("inner.txt"), "deeper").unwrap();
        for path in [
            // A link in the captures folder to a file elsewhere.
            linked,
            // The folder above it.
            executor.captures.join(".."),
            // A file outside it, by way of `..`.
            executor.captures.join("../secret.txt"),
            // A folder in it, and a file in that folder.
            folder.clone(),
            folder.join("inner.txt"),
            // One that is not there.
            executor.captures.join("missing.txt"),
            secret,
            // A shell's raw output, which the captures folder holds too.
            raw_out,
            raw_err,
        ] {
            assert!(!executor.saved_capture(&path), "{}", path.display());
        }
        // A relative path names a saved capture from this process's folder,
        // but a read opens it from the thread's: it is refused wherever the
        // process runs.
        let here = std::env::current_dir().unwrap();
        let relative = PathBuf::from("../".repeat(here.components().count()))
            .join(saved.strip_prefix("/").unwrap());
        assert!(relative.is_relative());
        assert!(here.join(&relative).exists());
        for path in [relative, saved.file_name().unwrap().into()] {
            assert!(!executor.saved_capture(&path), "{}", path.display());
        }
    }

    #[tokio::test]
    async fn view_image_labels_an_image_by_its_bytes_not_its_extension() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(4, 3)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        fs_err::write(dir.path().join("figure.jpg"), png.into_inner()).unwrap();
        let outcome = execute(
            &ctx,
            "c1",
            Operation::ViewImage {
                path: "figure.jpg".into(),
            },
        )
        .await;
        assert!(!outcome.is_error, "{}", outcome.output);
        assert_eq!(outcome.image.unwrap().0, "image/png");
    }

    #[cfg(unix)]
    fn printed_tmpdir(outcome: &Outcome) -> String {
        outcome
            .output
            .lines()
            .find_map(|line| line.strip_prefix("tmpdir="))
            .unwrap_or_default()
            .to_owned()
    }

    /// Each run makes the thread's TMPDIR before it starts, so one that
    /// vanished between two runs (as `systemd-tmpfiles` ages `/tmp`) is
    /// there again; when it cannot be made the tool runs with the TMPDIR it
    /// inherits instead of failing, and its output tells the agent why.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_run_gets_its_thread_tmpdir_made_again_or_the_inherited_one() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().to_owned();
        let record = dir.path().join("tmpdir-root");
        let ctx = context(dir.path()).with_thread_tmpdir({
            let (parent, record) = (parent.clone(), record.clone());
            move || crate::tmpdir::thread_dir(&parent, &record, "f3be0cd3-5707-4454")
        });
        let print = || Operation::Shell {
            command: r#"printf 'tmpdir=%s\n' "$TMPDIR"; test -d "$TMPDIR""#.into(),
            max_output: 1000,
            timeout_secs: 10,
        };
        let first = execute(&ctx, "c1", print()).await;
        let made = printed_tmpdir(&first);
        assert!(made.ends_with("/f3be0cd3-5707"), "{}", first.output);
        assert!(!first.output.contains("Exit code"), "{}", first.output);
        assert!(
            !first.output.contains("TMPDIR could not"),
            "{}",
            first.output
        );
        fs_err::remove_dir_all(Path::new(&made).parent().unwrap()).unwrap();
        let second = execute(&ctx, "c2", print()).await;
        assert_eq!(printed_tmpdir(&second), made, "{}", second.output);
        assert!(!second.output.contains("Exit code"), "{}", second.output);

        let failing =
            context(dir.path()).with_thread_tmpdir(|| anyhow::bail!("no room for a TMPDIR"));
        let inherited = execute(&failing, "c3", print()).await;
        assert!(inherited.output.contains("tmpdir="), "{}", inherited.output);
        assert!(!printed_tmpdir(&inherited).ends_with("/f3be0cd3-5707"));
        assert!(
            inherited.output.ends_with(
                "Note: this thread's private TMPDIR could not be made (no room for a TMPDIR); \
                 the command ran with the TMPDIR River Pilot inherited."
            ),
            "{}",
            inherited.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_captures_output_exit_code_and_effect() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let outcome = execute(
            &ctx,
            "c1",
            Operation::Shell {
                command: "echo hello; echo oops >&2; exit 3".into(),
                max_output: 1000,
                timeout_secs: 10,
            },
        )
        .await;
        assert!(outcome.output.contains("hello"));
        assert!(outcome.output.contains("Stderr:\noops"));
        assert!(outcome.output.contains("Exit code: 3"));
        assert_eq!(
            outcome.effects,
            vec![Effect::Command {
                text: "echo hello; echo oops >&2; exit 3".into(),
                exit_code: Some(3)
            }]
        );
        assert!(ctx.groups.lock().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_on_a_disk_at_its_floor_writes_nothing_and_keeps_its_head_and_tail() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path()).with_free_space(|_| {
            Ok(crate::disk::Space {
                free: 1 << 20,
                total: 2 << 40,
            })
        });
        let outcome = execute(
            &ctx,
            "c1",
            Operation::Shell {
                command: "echo first; seq 1 200000; echo last; echo oops >&2; exit 3".into(),
                max_output: 1000,
                timeout_secs: 10,
            },
        )
        .await;
        let output = &outcome.output;
        assert!(output.starts_with("first\n"), "{output}");
        assert!(output.contains("last"), "{output}");
        assert!(output.contains("Stderr:\noops"), "{output}");
        assert!(output.contains("Exit code: 3"), "{output}");
        assert!(
            output.contains("did not save this command's full output"),
            "{output}"
        );
        assert!(
            output.chars().count() < 3000,
            "{} chars",
            output.chars().count()
        );
        assert!(
            !ctx.captures.exists(),
            "nothing was written under the floor"
        );
    }

    #[tokio::test]
    async fn output_kept_in_memory_splits_no_character_and_stops_its_reader_when_dropped() {
        let wide = "界".repeat(800);
        let (mut writer, reader) = tokio::io::duplex(1 << 16);
        let kept = Kept::start(reader, 1000);
        tokio::io::AsyncWriteExt::write_all(&mut writer, wide.as_bytes())
            .await
            .unwrap();
        drop(writer);
        assert_eq!(
            kept.text(1000).await,
            wide,
            "nothing dropped, nothing marked"
        );

        let long = format!("{}end", "é".repeat(5000));
        let (mut writer, reader) = tokio::io::duplex(1 << 16);
        let kept = Kept::start(reader, 1000);
        tokio::io::AsyncWriteExt::write_all(&mut writer, long.as_bytes())
            .await
            .unwrap();
        drop(writer);
        let text = kept.text(1000).await;
        assert!(!text.contains('\u{fffd}'), "{text}");
        assert!(text.ends_with("end"), "{text}");

        let (writer, reader) = tokio::io::duplex(64);
        let kept = Kept::start(reader, 1000);
        let bytes = Arc::downgrade(&kept.bytes);
        drop(kept);
        tokio::task::yield_now().await;
        assert!(
            bytes.upgrade().is_none(),
            "the reader stopped with its pipe still open"
        );
        drop(writer);
    }

    #[tokio::test]
    async fn a_closed_executor_starts_nothing_and_is_idle_once_its_calls_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = std::sync::Arc::new(context(dir.path()));
        let running = tokio::spawn({
            let ctx = ctx.clone();
            async move {
                execute(
                    &ctx,
                    "long",
                    Operation::Shell {
                        command: "sleep 30".into(),
                        max_output: 1000,
                        timeout_secs: 60,
                    },
                )
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while ctx.groups.lock().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the long call started its process");
        ctx.close();
        let refused = execute(
            &ctx,
            "late",
            Operation::Shell {
                command: format!("touch {}", dir.path().join("late").display()),
                max_output: 1000,
                timeout_secs: 10,
            },
        )
        .await;
        assert!(refused.is_error, "{}", refused.output);
        assert!(!dir.path().join("late").exists());
        running.abort();
        tokio::time::timeout(Duration::from_secs(5), ctx.idle())
            .await
            .expect("dropping the running call leaves the executor idle");
    }

    #[tokio::test]
    async fn a_call_that_registers_its_process_after_close_kills_it() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = std::sync::Arc::new(context(dir.path()));
        let closing = ctx.clone();
        AFTER_SPAWN.with(|hook| {
            hook.borrow_mut().replace(Box::new(move || {
                closing.activity.calls.lock().closed = true;
            }));
        });
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            execute(
                &ctx,
                "late",
                Operation::Shell {
                    command: "sleep 30".into(),
                    max_output: 1000,
                    timeout_secs: 60,
                },
            ),
        )
        .await
        .expect("the call's process was killed once it saw the executor closed");
        assert!(outcome.is_error, "{}", outcome.output);
    }

    /// `close` waits for a spawn under way and kills its group with the
    /// rest, so a sweep for the thread's marked processes after `close` finds
    /// even a child that left the tool's group before the spawn returned.
    #[cfg(unix)]
    #[test]
    fn close_waits_for_a_spawn_under_way_so_the_sweep_after_it_finds_an_escaped_child() {
        // Alive and not a zombie waiting to be reaped.
        fn alive(pid: u32) -> bool {
            std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .is_ok_and(|output| {
                    let stat = String::from_utf8_lossy(&output.stdout);
                    !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
                })
        }
        // The child perl started once it has called setsid and run `sleep`.
        fn escaped(path: &Path) -> Option<u32> {
            let pid: u32 = fs_err::read_to_string(path).ok()?.trim().parse().ok()?;
            let output = std::process::Command::new("ps")
                .args(["-o", "comm=", "-p", &pid.to_string()])
                .output()
                .ok()?;
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .ends_with("sleep")
                .then_some(pid)
        }
        let dir = tempfile::tempdir().unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let executor = Arc::new(LocalExecutor::new(
            dir.path().join("captures"),
            Vec::new(),
            vec![(THREAD_ENV.to_owned(), thread.clone())],
        ));
        let escaped_file = dir.path().join("escaped.pid");
        let (admitted, admitted_rx) = std::sync::mpsc::channel::<()>();
        let (go, go_rx) = std::sync::mpsc::channel::<()>();
        let call = std::thread::spawn({
            let executor = executor.clone();
            let escaped_file = escaped_file.clone();
            let cwd = dir.path().to_owned();
            move || {
                BEFORE_SPAWN.with(|hook| {
                    hook.borrow_mut().replace(Box::new(move || {
                        admitted.send(()).unwrap();
                        go_rx.recv().unwrap();
                    }));
                });
                // The tool's child leaves its group before the spawn returns,
                // as a slow return lets it.
                let waited = escaped_file.clone();
                SPAWNED.with(|hook| {
                    hook.borrow_mut().replace(Box::new(move || {
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        while escaped(&waited).is_none() && std::time::Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }));
                });
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(executor.run(
                    &cwd,
                    "held",
                    Operation::Shell {
                        command: format!(
                            "perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 300 \
                             > /dev/null 2>&1 < /dev/null & echo $! > {}; wait",
                            escaped_file.display()
                        ),
                        max_output: 1000,
                        timeout_secs: 600,
                    },
                ))
            }
        });
        admitted_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the call reached its spawn");
        let closing = std::thread::spawn({
            let executor = executor.clone();
            let thread = thread.clone();
            move || {
                executor.close();
                kill_thread_processes(&thread).unwrap()
            }
        });
        // The spawn goes on once `close` waits for it, or once `close`
        // returned without waiting.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !executor.spawns.close_waits() && !closing.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "close neither waited nor returned"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        go.send(()).unwrap();
        closing.join().unwrap();
        call.join().unwrap();
        let child = escaped(&escaped_file).or_else(|| {
            fs_err::read_to_string(&escaped_file)
                .ok()
                .and_then(|pid| pid.trim().parse().ok())
        });
        let Some(child) = child else {
            panic!("the tool never started its escaping child");
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive(child) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let survived = alive(child);
        if survived {
            let _ = nix::sys::signal::kill(Pid::from_raw(child as i32), Signal::SIGKILL);
        }
        assert!(!survived, "the escaped child survived close and the sweep");
    }

    /// The kernel's list of processes holds this process, its parent and a
    /// child it started, and never pid 0.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_process_list_holds_this_process_its_parent_and_its_child() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let listed = all_pids();
        let child_pid = child.id();
        // Ended before the asserts, so a failure leaves no sleep behind.
        let _ = child.kill();
        let _ = child.wait();
        let listed = listed.unwrap();
        assert!(listed.contains(&std::process::id()), "{listed:?}");
        assert!(
            listed.contains(&std::os::unix::process::parent_id()),
            "{listed:?}"
        );
        assert!(listed.contains(&child_pid), "{listed:?}");
        assert!(!listed.contains(&0), "{listed:?}");
    }

    /// The sweep kills a process that carries the thread's mark, and not one
    /// that names it only in its arguments or another variable's value. Both
    /// run in process groups of their own the test owns (`Owned`,
    /// `Leftovers::Kill`): dropped, each is ended with all it started, its
    /// `sleep` included, however the test ends, and a read of the named
    /// one's output, which its shell and `sleep` hold, to its end shows that
    /// nothing of it outlives the test.
    #[cfg(unix)]
    #[test]
    fn kill_thread_processes_matches_the_tool_mark_not_arguments_or_values() {
        use std::io::Read as _;
        let dir = tempfile::tempdir().unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let marker = format!("{THREAD_ENV}={thread}");
        let mut tagged = std::process::Command::new("sleep");
        tagged.arg("30");
        mark_tool(&mut tagged, &thread, dir.path()).unwrap();
        let tagged =
            river_pilot_process::Owned::spawn(&mut tagged, river_pilot_process::Leftovers::Kill)
                .unwrap();
        let mut named = std::process::Command::new("sh");
        named
            .args(["-c", "sleep 30; true", &marker])
            .env_remove(THREAD_ENV)
            .env("NOTE", format!("diagnostic {marker} text"))
            .stdout(std::process::Stdio::piped());
        let mut named =
            river_pilot_process::Owned::spawn(&mut named, river_pilot_process::Leftovers::Kill)
                .unwrap();
        let mut held = named.take_stdout().expect("its stdout is piped");
        let started = std::time::Instant::now();
        while !marked_processes(&thread).unwrap().contains(&tagged.id()) {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the tagged process never showed its mark"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(kill_thread_processes(&thread).unwrap(), 1);
        tagged.wait_exited().unwrap();
        assert!(!tagged.reap().unwrap().success());
        assert!(
            !named.exited().unwrap(),
            "a process with the marker only in its arguments survives"
        );
        // Ended with its group, its `sleep` included, and reaped: the end of
        // its output, which only that comes to, is read within the test's
        // own bound.
        drop(named);
        let (sender, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let _ = sender.send(held.read_to_end(&mut rest));
        });
        assert!(
            matches!(ended.recv_timeout(Duration::from_secs(10)), Ok(Ok(_))),
            "something the named process started outlived the test"
        );
    }

    /// A shell tool's process that left the tool's process group carries
    /// the thread's mark, so killing the thread's tools finds and kills it:
    /// on macOS 27, which shows no other process's environment, too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_tools_escaped_process_is_killed_with_its_thread() {
        let dir = tempfile::tempdir().unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let executor = LocalExecutor::new(
            dir.path().join("captures"),
            Vec::new(),
            vec![(THREAD_ENV.to_owned(), thread.clone())],
        );
        // The escaped process writes its pid once it is in a session of its
        // own, and the tool waits for that: the tool's group is killed when
        // it ends, and the process must have left it by then.
        let pid_file = dir.path().join("escaped.pid");
        let escape =
            r#"POSIX::setsid(); open(my $f, ">", shift) or die; print $f $$; close $f; exec @ARGV"#;
        let outcome = execute(
            &executor,
            "c1",
            Operation::Shell {
                command: format!(
                    "perl -MPOSIX -e '{escape}' {pid} sleep 600 >/dev/null 2>&1 &\n\
                     until [ -s {pid} ]; do sleep 0.01; done",
                    pid = pid_file.display()
                ),
                max_output: 1000,
                timeout_secs: 30,
            },
        )
        .await;
        assert!(!outcome.is_error, "{}", outcome.output);
        let escaped: u32 = fs_err::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // A killed process stays a zombie until its new parent reaps it,
        // which a subreaper may not do at once: ps tells the two apart.
        let running = |pid: u32| {
            std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .is_ok_and(|output| {
                    let stat = String::from_utf8_lossy(&output.stdout);
                    !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
                })
        };
        assert!(running(escaped), "the escaped process outlived its tool");

        assert!(kill_thread_processes(&thread).unwrap() >= 1);
        let started = std::time::Instant::now();
        while running(escaped) {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the escaped process survived killing its thread's tools"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn shell_timeout_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let outcome = execute(
            &ctx,
            "c2",
            Operation::Shell {
                command: "sleep 30".into(),
                max_output: 1000,
                timeout_secs: 1,
            },
        )
        .await;
        assert!(
            outcome.output.contains("killed after 1s"),
            "{}",
            outcome.output
        );
    }

    #[tokio::test]
    async fn search_dispatches_in_the_bound_workspace_without_edit_effects() {
        let dir = tempfile::tempdir().unwrap();
        fs_err::write(dir.path().join("sample.rs"), "fn searchable() {}\n").unwrap();
        let (operation, class) = crate::tools::translate(
            &crate::tools::builtin_specs(),
            "search",
            r#"{"query":"searchable","context":0}"#,
        )
        .unwrap();
        assert_eq!(class, crate::policy::Class::Read);
        let outcome = execute(&context(dir.path()), "search", operation).await;
        assert!(!outcome.is_error, "{}", outcome.output);
        let found: Value = serde_json::from_str(&outcome.output).unwrap();
        assert_eq!(found["results"][0]["path"], "sample.rs");
        assert!(outcome.effects.is_empty());
    }

    #[tokio::test]
    async fn edit_and_write_report_line_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let created = execute(
            &ctx,
            "w",
            Operation::WriteFile {
                path: "a/b.txt".into(),
                content: "one\ntwo\nthree\n".into(),
            },
        )
        .await;
        assert!(matches!(
            created.effects[0],
            Effect::Edit {
                added: 3,
                removed: 0,
                ..
            }
        ));
        let edited = execute(
            &ctx,
            "e",
            Operation::EditFile {
                edits: vec![Edit {
                    path: "a/b.txt".into(),
                    old: "two\n".into(),
                    new: "2\n2b\n".into(),
                    replace_all: false,
                }],
            },
        )
        .await;
        assert!(matches!(
            edited.effects[0],
            Effect::Edit {
                added: 2,
                removed: 1,
                ..
            }
        ));
        assert_eq!(
            fs_err::read_to_string(dir.path().join("a/b.txt")).unwrap(),
            "one\n2\n2b\nthree\n"
        );
        // Unnormalized `../` paths are normalized before `create_dir_all`, so non-existent
        // sibling folders traversed before `..` are never created on disk.
        let repo = dir.path().join("repo");
        fs_err::create_dir_all(&repo).unwrap();
        let norm_ctx = context(&repo);
        let outcome = execute(
            &norm_ctx,
            "norm-write",
            Operation::WriteFile {
                path: "../ghost_dir/../repo/ok.txt".into(),
                content: "clean\n".into(),
            },
        )
        .await;
        assert!(!outcome.is_error, "{}", outcome.output);
        assert!(!dir.path().join("ghost_dir").exists());
        assert_eq!(
            fs_err::read_to_string(repo.join("ok.txt")).unwrap(),
            "clean\n"
        );
        let missing = execute(
            &ctx,
            "m",
            Operation::EditFile {
                edits: vec![Edit {
                    path: "a/b.txt".into(),
                    old: "zzz".into(),
                    new: "y".into(),
                    replace_all: false,
                }],
            },
        )
        .await;
        assert!(missing.output.starts_with("Error: old_string not found"));
        let read = execute(
            &ctx,
            "r",
            Operation::ReadFile {
                path: "a/b.txt".into(),
                offset: 2,
                byte_offset: None,
                limit: 2,
                max_output: 1000,
            },
        )
        .await;
        assert_eq!(
            read.output,
            "2|2\n3|2b\n[... more lines; continue with offset 4 or byte_offset 9 ...]"
        );
    }

    fn edit(path: &str, old: &str, new: &str, replace_all: bool) -> Edit {
        Edit {
            path: path.into(),
            old: old.into(),
            new: new.into(),
            replace_all,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_edit_call_changes_several_files_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        fs_err::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        fs_err::write(dir.path().join("b.txt"), "x x\n").unwrap();
        fs_err::create_dir(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink("a.txt", dir.path().join("link.txt")).unwrap();
        fs_err::hard_link(dir.path().join("a.txt"), dir.path().join("hard.txt")).unwrap();
        let read = |name: &str| fs_err::read_to_string(dir.path().join(name)).unwrap();
        let edited = execute(
            &ctx,
            "e",
            Operation::EditFile {
                edits: vec![
                    edit("a.txt", "one\n", "1\n1b\n", false),
                    edit("b.txt", "x", "y", true),
                    // Other names for a.txt edit the same copy.
                    edit("sub/../a.txt", "1b", "2b", false),
                    edit("link.txt", "two", "2", false),
                    edit("hard.txt", "2b", "2c", false),
                ],
            },
        )
        .await;
        let root = dir.path().display();
        assert_eq!(
            edited.output,
            format!("Edited {root}/a.txt (4 replacements)\nEdited {root}/b.txt (2 replacements)")
        );
        assert_eq!(
            edited.effects,
            vec![
                Effect::Edit {
                    path: format!("{root}/a.txt"),
                    added: 5,
                    removed: 4,
                },
                Effect::Edit {
                    path: format!("{root}/b.txt"),
                    added: 2,
                    removed: 2,
                },
            ]
        );
        assert_eq!(read("a.txt"), "1\n2c\n2\n");
        assert_eq!(read("b.txt"), "y y\n");

        // The first failing edit is named, though a later edit names a
        // missing file, and no file changes.
        let failed = execute(
            &ctx,
            "f",
            Operation::EditFile {
                edits: vec![
                    edit("a.txt", "2c", "three", false),
                    edit("b.txt", "y", "z", false),
                    edit("missing.txt", "x", "y", false),
                ],
            },
        )
        .await;
        assert!(failed.is_error);
        assert_eq!(
            failed.output,
            format!(
                "Error: edit 2 of 3 failed, so no file was changed: old_string matches 2 times in {root}/b.txt; include more context or set replace_all"
            )
        );
        let missing = execute(
            &ctx,
            "m",
            Operation::EditFile {
                edits: vec![
                    edit("a.txt", "2c", "three", false),
                    edit("missing.txt", "x", "y", false),
                ],
            },
        )
        .await;
        assert!(
            missing
                .output
                .starts_with("Error: edit 2 of 2 failed, so no file was changed: resolving "),
            "{}",
            missing.output
        );
        assert_eq!(read("a.txt"), "1\n2c\n2\n");
        assert_eq!(read("b.txt"), "y y\n");
    }

    /// Files in memory on a disk of `capacity` bytes. A write truncates its
    /// file, then writes what fits, and fails if the content does not fit.
    /// With `permits`, each write first takes one, so a test can hold a
    /// batch between writes; `writes` counts the writes that finished.
    struct MemoryFiles {
        files: Mutex<Vec<(PathBuf, String)>>,
        capacity: usize,
        permits: Option<tokio::sync::Semaphore>,
        writes: tokio::sync::watch::Sender<usize>,
    }

    impl MemoryFiles {
        fn new(files: &[(&str, &str)], capacity: usize, permits: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                files: Mutex::new(
                    files
                        .iter()
                        .map(|(path, content)| (PathBuf::from(path), (*content).to_owned()))
                        .collect(),
                ),
                capacity,
                permits: permits.map(tokio::sync::Semaphore::new),
                writes: tokio::sync::watch::channel(0).0,
            })
        }

        fn contents(&self) -> Vec<String> {
            self.files.lock().iter().map(|(_, c)| c.clone()).collect()
        }
    }

    impl EditFiles for MemoryFiles {
        fn identify<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move { Ok(path.display().to_string()) })
        }

        fn read<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move {
                let files = self.files.lock();
                let file = files.iter().find(|(name, _)| name == path);
                Ok(file.context("no such file")?.1.clone())
            })
        }

        fn write<'a>(&'a self, path: &'a Path, content: &'a str) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                if let Some(permits) = &self.permits {
                    permits.acquire().await?.forget();
                }
                let mut files = self.files.lock();
                let used: usize = files
                    .iter()
                    .filter(|(name, _)| name != path)
                    .map(|(_, c)| c.len())
                    .sum();
                let file = files.iter_mut().find(|(name, _)| name == path);
                let file = &mut file.context("no such file")?.1;
                let room = self.capacity.saturating_sub(used);
                *file = content[..content.len().min(room)].to_owned();
                drop(files);
                self.writes.send_modify(|count| *count += 1);
                if content.len() > room {
                    bail!("disk full");
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn a_failed_write_restores_every_file_from_the_last_one_written() {
        // Writing b fills the disk and fails. Restoring b first gives the
        // space back that restoring a needs.
        let files = MemoryFiles::new(&[("/w/a", "aaaa"), ("/w/b", "b")], 5, None);
        let error = edit_files(
            &executor(),
            files.clone(),
            "test",
            Path::new("/w"),
            &[
                edit("a", "aaaa", "a", false),
                edit("b", "b", "bbbbbbbb", false),
            ],
        )
        .await
        .unwrap_err();
        assert_eq!(
            format!("{error:#}").replace('\\', "/"),
            "writing /w/b; every file was restored: disk full"
        );
        assert_eq!(files.contents(), ["aaaa", "b"]);

        // A single edit fails as it always has.
        let error = edit_files(
            &executor(),
            files.clone(),
            "test",
            Path::new("/w"),
            &[edit("b", "b", "bb", false)],
        )
        .await
        .unwrap_err();
        assert_eq!(
            format!("{error:#}").replace('\\', "/"),
            "writing /w/b: disk full"
        );
    }

    /// An executor for edits of files in memory.
    fn executor() -> LocalExecutor {
        LocalExecutor::new(PathBuf::new(), Vec::new(), Vec::new())
    }

    /// Runs `edits` on `files`, whose writes wait for permits, as one call of
    /// an executor. Cancels the call after `held` writes, then lets the rest
    /// go on, and checks that the call stays unsettled and the executor busy
    /// until the last of `total` writes.
    async fn cancel_after(files: &Arc<MemoryFiles>, edits: Vec<Edit>, held: usize, total: usize) {
        let executor = Arc::new(executor());
        let mut writes = files.writes.subscribe();
        let call = tokio::spawn({
            let (files, executor) = (files.clone(), executor.clone());
            async move { edit_files(&executor, files, "e", Path::new("/w"), &edits).await }
        });
        writes.wait_for(|count| *count == held).await.unwrap();
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert!(!executor.is_idle());
        let settled = executor.settled("e").expect("the call's writes outlive it");
        files.permits.as_ref().unwrap().add_permits(total - held);
        tokio::time::timeout(Duration::from_secs(10), async {
            settled.await;
            assert_eq!(
                *writes.borrow(),
                total,
                "the call settles after its last write"
            );
            executor.idle().await;
        })
        .await
        .expect("the call settles and the executor is idle once the writes end");
        assert!(executor.settled("e").is_none());
    }

    #[tokio::test]
    async fn a_canceled_edit_call_writes_or_restores_every_file_before_idle() {
        // Canceled between writes: every file is written.
        let files = MemoryFiles::new(&[("/w/a", "a"), ("/w/b", "b")], 100, Some(1));
        let edits = vec![edit("a", "a", "A", false), edit("b", "b", "B", false)];
        cancel_after(&files, edits, 1, 2).await;
        assert_eq!(files.contents(), ["A", "B"]);

        // Canceled after the failed write, before the restore: every file
        // is restored.
        let files = MemoryFiles::new(&[("/w/a", "aaaa"), ("/w/b", "b")], 5, Some(2));
        let edits = vec![
            edit("a", "aaaa", "a", false),
            edit("b", "b", "bbbbbbbb", false),
        ];
        cancel_after(&files, edits, 2, 4).await;
        assert_eq!(files.contents(), ["aaaa", "b"]);
    }

    #[tokio::test]
    async fn a_later_sessions_edit_waits_until_a_stopped_batch_is_restored() {
        // The batch writes a, then is stopped while it waits to write b,
        // which fails, so it restores a. The later edit runs on the executor
        // of a later session, which shares the edit lock.
        let files = MemoryFiles::new(&[("/w/a", "aaaa"), ("/w/b", "b")], 5, Some(1));
        let executor = Arc::new(executor());
        let mut writes = files.writes.subscribe();
        let batch = tokio::spawn({
            let (files, executor) = (files.clone(), executor.clone());
            async move {
                let edits = [
                    edit("a", "aaaa", "a", false),
                    edit("b", "b", "bbbbbbbb", false),
                ];
                edit_files(&executor, files, "batch", Path::new("/w"), &edits).await
            }
        });
        writes.wait_for(|count| *count == 1).await.unwrap();
        batch.abort();
        assert!(batch.await.unwrap_err().is_cancelled());
        // Before the batch restores a, this edit would not find "aaaa".
        let later = tokio::spawn({
            let files = files.clone();
            let executor = self::executor().sharing_edits(&executor);
            async move {
                let edits = [edit("a", "aaaa", "z", false)];
                edit_files(&executor, files, "later", Path::new("/w"), &edits).await
            }
        });
        files.permits.as_ref().unwrap().add_permits(10);
        let outcome = tokio::time::timeout(Duration::from_secs(10), later)
            .await
            .expect("the later edit runs once the batch is restored")
            .unwrap()
            .unwrap();
        assert_eq!(
            outcome.output.replace('\\', "/"),
            "Edited /w/a (1 replacement)"
        );
        assert_eq!(files.contents(), ["z", "b"]);
    }

    #[tokio::test]
    async fn a_later_sessions_command_waits_until_a_stopped_batch_ends() {
        let dir = tempfile::tempdir().unwrap();
        fs_err::write(dir.path().join("probe.txt"), "fence-probe\n").unwrap();
        let files = MemoryFiles::new(&[("/w/a", "a"), ("/w/b", "b")], 100, Some(1));
        let first = Arc::new(executor());
        let mut writes = files.writes.subscribe();
        let batch = tokio::spawn({
            let (files, first) = (files.clone(), first.clone());
            async move {
                let edits = [edit("a", "a", "A", false), edit("b", "b", "B", false)];
                edit_files(&first, files, "batch", Path::new("/w"), &edits).await
            }
        });
        writes.wait_for(|count| *count == 1).await.unwrap();
        batch.abort();
        assert!(batch.await.unwrap_err().is_cancelled());
        let later = context(dir.path()).sharing_edits(&first);
        let mut command = tokio::spawn(async move {
            execute(
                &later,
                "c",
                // `execute()` runs `executor.fence().await` identically for
                // every non-edit/write operation before dispatch; `ReadFile`
                // exercises the exact same fence without spawning `pwsh.exe`.
                Operation::ReadFile {
                    path: "probe.txt".into(),
                    offset: 1,
                    byte_offset: None,
                    limit: 10,
                    max_output: 1000,
                },
            )
            .await
        });
        let early = tokio::time::timeout(Duration::from_millis(300), &mut command).await;
        assert!(early.is_err(), "the command waits for the stopped batch");
        files.permits.as_ref().unwrap().add_permits(1);
        let outcome = tokio::time::timeout(Duration::from_secs(10), command)
            .await
            .expect("the command runs once the batch ends")
            .unwrap();
        assert!(!outcome.is_error, "{}", outcome.output);
        assert!(outcome.output.contains("fence-probe"), "{}", outcome.output);
        assert_eq!(files.contents(), ["A", "B"]);
    }

    struct CountReads<R> {
        inner: R,
        bytes: usize,
        largest_read: usize,
    }

    impl<R> CountReads<R> {
        fn new(inner: R) -> Self {
            Self {
                inner,
                bytes: 0,
                largest_read: 0,
            }
        }
    }

    impl<R: Read> Read for CountReads<R> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.largest_read = self.largest_read.max(buffer.len());
            let read = self.inner.read(buffer)?;
            self.bytes += read;
            Ok(read)
        }
    }

    impl<R: Seek> Seek for CountReads<R> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.inner.seek(position)
        }
    }

    #[cfg(windows)]
    fn mark_windows_sparse(file: &fs_err::File) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::ERROR_INVALID_FUNCTION,
            System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE},
        };

        let mut returned: u32 = 0;
        // SAFETY: `file.as_raw_handle()` is an open file handle; `FSCTL_SET_SPARSE`
        // takes no input/output buffers and writes the byte count to `returned`.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &raw mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_INVALID_FUNCTION as i32) {
                // Filesystem does not support sparse files (e.g. FAT32/exFAT); carry on.
                return Ok(());
            }
            return Err(err).context("marking capture file sparse");
        }
        Ok(())
    }

    #[test]
    fn sparse_capture_reads_only_bounded_head_and_tail() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("large.out");
        let mut file = fs_err::File::create(&path)?;
        // On NTFS, `set_len` + writing near EOF physically zero-fills all 4 GiB
        // unless the file handle is explicitly marked sparse.
        #[cfg(windows)]
        mark_windows_sparse(&file)?;
        let size = 4 * 1024 * 1024 * 1024u64;
        file.set_len(size)?;
        file.write_all(b"capture-start")?;
        file.seek(SeekFrom::End(-11))?;
        file.write_all(b"capture-end")?;
        drop(file);
        let mut reader = CountReads::new(fs_err::File::open(&path)?);
        let excerpt = capture_excerpt(&mut reader, 1000, &path)?;
        assert!(excerpt.starts_with("capture-start"));
        assert!(excerpt.ends_with("capture-end"));
        assert!(excerpt.contains("output truncated"));
        assert!(excerpt.contains(path.to_str().unwrap()));
        assert!(reader.bytes <= 4003, "read {} bytes", reader.bytes);
        assert!(reader.largest_read <= 2003);
        assert_eq!(fs_err::metadata(path)?.len(), size);
        Ok(())
    }

    #[test]
    fn capture_windows_preserve_unicode_boundaries_and_zero_limit() -> Result<()> {
        let text = "aé日🦀".repeat(1000);
        for limit in [0, 1, 7, 13, 1000, usize::MAX] {
            let mut reader = CountReads::new(Cursor::new(text.as_bytes()));
            let excerpt = capture_excerpt(&mut reader, limit, Path::new("unicode.out"))?;
            assert!(!excerpt.contains('�'));
            if limit < text.chars().count() {
                let head: String = text.chars().take(limit / 2).collect();
                let tail: String = text
                    .chars()
                    .rev()
                    .take(limit - limit / 2)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                assert!(excerpt.starts_with(&head));
                assert!(excerpt.ends_with(&tail));
                assert!(excerpt.contains("unicode.out"));
            } else {
                assert_eq!(excerpt, text);
            }
            assert!(reader.bytes <= limit.min(MAX_OUTPUT) * 4 + 3);
        }
        Ok(())
    }

    #[tokio::test]
    async fn missing_capture_returns_a_contextual_error() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing.out");
        let error = read_capture(&missing, 1000).await.unwrap_err();
        assert!(format!("{error:#}").contains("missing.out"));
    }

    #[test]
    fn enormous_line_is_read_and_buffered_in_bounded_chunks() -> Result<()> {
        let source = CountReads::new(io::repeat(b'a').take(4 * 1024 * 1024 * 1024));
        let mut reader = BufReader::with_capacity(128, source);
        let output = read_lines(&mut reader, 1, None, usize::MAX, 1000)?;
        assert!(output.starts_with("1|aaaa"));
        assert!(output.contains("line 1 truncated at output limit"));
        assert!(!output.contains("continue with offset"));
        assert!(output.len() < 1200);
        assert!(reader.get_ref().bytes <= 1000 * 4 + 128);
        assert_eq!(reader.get_ref().largest_read, 128);
        Ok(())
    }

    #[test]
    fn enormous_selected_range_stops_at_output_budget() -> Result<()> {
        let source = CountReads::new(io::repeat(b'\n').take(4 * 1024 * 1024 * 1024));
        let mut reader = BufReader::with_capacity(128, source);
        let output = read_lines(&mut reader, 1, None, usize::MAX, 1000)?;
        assert!(output.starts_with("1|\n2|\n3|"));
        assert!(output.contains("output truncated; continue with offset"));
        assert!(output.len() < 1200);
        assert!(reader.get_ref().bytes <= 1128);
        Ok(())
    }

    #[tokio::test]
    async fn byte_offsets_recover_every_character_of_a_long_unicode_line() -> Result<()> {
        let root = tempfile::tempdir()?;
        let executor = context(root.path());
        let header = "header\r\n";
        let text = format!("{{\"text\":\"{}\"}}", "é日🦀abc".repeat(1000));
        fs_err::write(root.path().join("capture.json"), format!("{header}{text}"))?;
        let mut byte_offset = None;
        let mut recovered = String::new();
        for _ in 0..100 {
            let outcome = execute(
                &executor,
                "page",
                Operation::ReadFile {
                    path: "capture.json".into(),
                    offset: 2,
                    byte_offset,
                    limit: 1,
                    max_output: 101,
                },
            )
            .await;
            assert!(!outcome.is_error, "{}", outcome.output);
            assert!(outcome.effects.is_empty());
            let (line, note) = outcome
                .output
                .split_once('\n')
                .unwrap_or((&outcome.output, ""));
            recovered.push_str(line.split_once('|').unwrap().1);
            assert!(text.starts_with(&recovered));
            assert!(outcome.output.chars().count() < 250);
            if note.is_empty() {
                break;
            }
            let next = note
                .split_once("byte_offset ")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()?;
            assert_eq!(next as usize, header.len() + recovered.len());
            assert!(next > byte_offset.unwrap_or(0));
            byte_offset = Some(next);
        }
        assert_eq!(recovered, text);
        let outcome = execute(
            &executor,
            "invalid-boundary",
            Operation::ReadFile {
                path: "capture.json".into(),
                offset: 1,
                byte_offset: Some((header.len() + "{\"text\":\"".len() + 1) as u64),
                limit: 1,
                max_output: 101,
            },
        )
        .await;
        assert!(outcome.is_error);
        assert!(outcome.output.contains("UTF-8 boundary"));
        assert!(outcome.effects.is_empty());
        Ok(())
    }

    #[test]
    fn line_ranges_handle_extreme_offsets_limits_crlf_and_unicode() -> Result<()> {
        let text = "first\r\né日🦀\r\nthird\nlast\r";
        let read = |offset, limit, max_output| {
            read_lines(
                &mut BufReader::with_capacity(1, Cursor::new(text)),
                offset,
                None,
                limit,
                max_output,
            )
        };
        assert_eq!(
            read(2, 1, 1000)?,
            "2|é日🦀\n[... more lines; continue with offset 3 or byte_offset 18 ...]"
        );
        assert_eq!(read(3, usize::MAX, 1000)?, "3|third\n4|last\r");
        assert_eq!(
            read(0, 1, 1000)?,
            "1|first\n[... more lines; continue with offset 2 or byte_offset 7 ...]"
        );
        assert_eq!(read(usize::MAX, usize::MAX, 1000)?, "");
        assert!(read(1, 0, 1000)?.contains("continue with offset 1"));
        assert!(read(1, usize::MAX, 0)?.contains("output truncated"));
        let long = "🦀".repeat(1000);
        let output = read_lines(
            &mut BufReader::with_capacity(7, Cursor::new(long)),
            1,
            None,
            usize::MAX,
            17,
        )?;
        assert!(output.starts_with(&format!("1|{}", "🦀".repeat(15))));
        assert!(output.contains("line 1 truncated"));
        assert!(!output.contains('�'));
        let error = read_lines(&mut Cursor::new(b"okay\n\xff\n"), 2, None, 1, 1000).unwrap_err();
        assert!(format!("{error:#}").contains("Line 2 is not valid UTF-8"));
        Ok(())
    }
}
