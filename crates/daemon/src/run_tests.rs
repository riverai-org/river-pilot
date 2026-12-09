use std::os::unix::fs::PermissionsExt;

use crate::run::{bind, installed_build, installed_build_timestamp, same_account, tool_slice_key};

/// A test's daemon (`run_daemon`), its tool commands in this process's own
/// cgroup, until it stops.
async fn run(dirs: &crate::Dirs) -> anyhow::Result<()> {
    crate::run::run_daemon(dirs, river_pilot_harness::isolation::ToolIsolation::none())
        .await
        .map(|_| ())
}

/// Not a test: in a process of its own (`lock_holder`), takes the store
/// lock at `RIVER_PILOT_TEST_HOLD_LOCK`, waiting for it, names itself in it as
/// `RIVER_PILOT_TEST_HOLD_AS` with `{pid}` its own pid, says `HELD_MARK`, and
/// holds it until its standard input closes or it is killed.
#[test]
#[ignore = "a helper the lock tests run in a process of their own"]
fn hold_the_store_lock() {
    let (Some(path), Some(name)) = (
        std::env::var_os("RIVER_PILOT_TEST_HOLD_LOCK"),
        std::env::var("RIVER_PILOT_TEST_HOLD_AS").ok(),
    ) else {
        return;
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .expect("opening the lock");
    // A process this user may not inspect: its executable cannot be read.
    #[cfg(target_os = "linux")]
    if std::env::var_os(UNDUMPABLE).is_some() {
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .expect("making this process undumpable");
    }
    file.lock().expect("taking the lock");
    std::fs::write(
        &path,
        format!(
            "{}\n",
            name.replace("{pid}", &std::process::id().to_string())
        ),
    )
    .expect("naming the holder");
    // On a line of its own: the test runner has just printed the test's
    // name, without a line end.
    println!("\n{HELD_MARK}");
    let _ = std::io::stdin().read_line(&mut String::new());
    drop(file);
}

/// Set for `hold_the_store_lock` to make its process one this user may not
/// inspect (`PR_SET_DUMPABLE` off).
#[cfg(target_os = "linux")]
const UNDUMPABLE: &str = "RIVER_PILOT_TEST_HOLD_UNDUMPABLE";

/// What `hold_the_store_lock` says once it holds the lock.
const HELD_MARK: &str = "river-pilot-test-lock-held";

/// A process holding the store lock at `path` as `name` (`{pid}` its pid),
/// once it holds it. Holding the lock in a process of its own, rather than
/// in this one, means it goes the moment that process exits: a process
/// another test spawns holds a copy of each file this one has open from
/// its fork to its exec, a lock's among them.
fn lock_holder(path: &std::path::Path, name: &str) -> anyhow::Result<std::process::Child> {
    lock_holder_with(path, name, &[])
}

/// `lock_holder`, its process given `env` besides.
fn lock_holder_with(
    path: &std::path::Path,
    name: &str,
    env: &[(&str, &str)],
) -> anyhow::Result<std::process::Child> {
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .envs(env.iter().copied())
        .args([
            "--ignored",
            "--exact",
            "run_tests::hold_the_store_lock",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("RIVER_PILOT_TEST_HOLD_LOCK", path)
        .env("RIVER_PILOT_TEST_HOLD_AS", name)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut said = std::io::BufReader::new(child.stdout.take().expect("its output"));
    loop {
        let mut line = String::new();
        anyhow::ensure!(
            std::io::BufRead::read_line(&mut said, &mut line)? > 0,
            "the lock holder ended before it held the lock"
        );
        if line.trim() == HELD_MARK {
            return Ok(child);
        }
    }
}

/// Ends `holder` and waits for it, and with it its lock.
fn release(mut holder: std::process::Child) {
    let _ = holder.kill();
    let _ = holder.wait();
}

#[test]
fn a_released_daemon_names_its_build_and_a_dev_daemon_its_hash() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let hash = "daemon 00c149c2574e3cc2";
    let label = |dir| river_pilot_core::app::named(installed_build(dir).as_deref(), hash);
    assert_eq!(label(dir.path()), hash);
    fs_err::write(dir.path().join("build-id"), "261107-955e3e6d\n")?;
    assert_eq!(label(dir.path()), "daemon 261107-955e3e6d");
    // A file that names no build the installer parses names none: the
    // daemon goes by its hash, and its requests say `river-pilot/dev`.
    for bad in ["", "dev\n", "261107-955E3E6D\n", "261107-955e3e6d\r\nx: y"] {
        fs_err::write(dir.path().join("build-id"), bad)?;
        assert_eq!(label(dir.path()), hash, "{bad:?}");
    }
    assert_eq!(installed_build_timestamp(dir.path()), None);
    fs_err::write(dir.path().join("build-timestamp"), "1795780000\n")?;
    assert_eq!(installed_build_timestamp(dir.path()), Some(1_795_780_000));
    for bad in ["", "0\n", "not-a-number\n", "-1\n"] {
        fs_err::write(dir.path().join("build-timestamp"), bad)?;
        assert_eq!(installed_build_timestamp(dir.path()), None, "{bad:?}");
    }
    Ok(())
}

fn dirs(root: &std::path::Path) -> crate::Dirs {
    crate::Dirs {
        root: root.join("data"),
        config: root.join("config.toml"),
        hosts: root.join("hosts.toml"),
        state: root.join("state"),
        socket: root.join("daemon.sock"),
    }
}

/// A process that is not this app, as another app's daemon is to this
/// one: `sh`, then `sleep`. It says so once it runs, so it is never looked
/// at while it is still this test's own binary, between fork and exec.
fn another_app() -> anyhow::Result<std::process::Child> {
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "echo running; exec /bin/sleep 60"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut said = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().expect("its output")),
        &mut said,
    )?;
    anyhow::ensure!(said == "running\n", "it said {said:?}");
    Ok(child)
}

/// A daemon on `socket` that answers `status` with `status`, until the
/// returned handle is dropped.
fn answering(
    socket: &std::path::Path,
    status: serde_json::Value,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(socket)?;
    Ok(std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut line = String::new();
            let mut reader = std::io::BufReader::new(&stream);
            if reader.read_line(&mut line).is_ok() && line.trim() == "status" {
                let _ = writeln!(&stream, "{status}");
            }
            if line.trim() == "quit" {
                return;
            }
        }
    }))
}

/// Another app's daemon serving the shared store: this one exits cleanly
/// at once, so the agent's `KeepAlive` leaves it down, and neither binds
/// the socket nor opens the store.
#[tokio::test]
async fn a_daemon_stays_down_while_another_apps_daemon_serves_the_store() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    let other = answering(
        &dirs.socket,
        serde_json::json!({"version": "daemon other", "pid": 1, "executable": "/Applications/River Pilot.app/Contents/MacOS/river-pilot"}),
    )?;
    tokio::time::timeout(std::time::Duration::from_secs(30), run(&dirs))
        .await
        .expect("the daemon exits at once")?;
    assert!(
        !dirs.root.join("store.lock").exists(),
        "the store is never opened"
    );
    // The other daemon still has its socket.
    let status = crate::control::call(&dirs.socket, "status")?;
    assert_eq!(status["version"], "daemon other");
    let mut stream = std::os::unix::net::UnixStream::connect(&dirs.socket)?;
    std::io::Write::write_all(&mut stream, b"quit\n")?;
    other.join().unwrap();
    Ok(())
}

/// A daemon of this same app on the socket (an older build an update left
/// running) is not another app's: starting beside it fails as before.
#[tokio::test]
async fn a_daemon_of_this_app_on_the_socket_is_still_refused() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    let own = std::env::current_exe()?;
    let other = answering(
        &dirs.socket,
        serde_json::json!({"version": "daemon older", "pid": 1, "executable": own}),
    )?;
    let error = run(&dirs).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("another river-pilot-daemon answers"),
        "{error:#}"
    );
    let mut stream = std::os::unix::net::UnixStream::connect(&dirs.socket)?;
    std::io::Write::write_all(&mut stream, b"quit\n")?;
    other.join().unwrap();
    Ok(())
}

/// This same build of this app already serving (another launcher started
/// it first): this one exits cleanly at once, so a supervisor leaves it
/// down instead of restarting it against the one that serves, and neither
/// binds the socket nor opens the store.
#[tokio::test]
async fn a_daemon_stands_down_while_this_same_build_serves() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    let own = std::env::current_exe()?;
    let version = format!(
        "daemon {}",
        &crate::ssh::sha256_hex(&fs_err::read(&own)?)[..16]
    );
    let serving = answering(
        &dirs.socket,
        serde_json::json!({"version": version, "pid": 1, "executable": own}),
    )?;
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()),
    )
    .await
    .expect("the daemon exits at once")?;
    assert_eq!(stopped, crate::run::Stopped::Done);
    assert!(
        !dirs.root.join("store.lock").exists(),
        "the store is never opened"
    );
    let status = crate::control::call(&dirs.socket, "status")?;
    assert_eq!(
        status["version"], version,
        "the serving daemon keeps its socket"
    );
    let mut stream = std::os::unix::net::UnixStream::connect(&dirs.socket)?;
    std::io::Write::write_all(&mut stream, b"quit\n")?;
    serving.join().unwrap();
    Ok(())
}

/// A store this daemon cannot take, and whose holder is not another app's:
/// the error says what the look at the holder found, so a holder that
/// cannot be told explains itself.
#[tokio::test]
async fn a_daemon_that_cannot_take_its_store_says_why_it_is_not_another_apps() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let lock = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dirs.root.join("store.lock"))?;
    lock.file().try_lock()?;
    // Held by this app's own process, which does not say it is stopping, as
    // a daemon serving another control socket: it fails at once, saying so,
    // rather than waiting for a holder that is not leaving.
    fs_err::write(
        dirs.root.join("store.lock"),
        format!("river-pilot-daemon (pid {})\n", std::process::id()),
    )?;
    let said = format!(
        "{:#}",
        tokio::time::timeout(std::time::Duration::from_secs(30), run(&dirs))
            .await
            .expect("the start fails at once")
            .unwrap_err()
    );
    assert!(said.contains("is open by river-pilot-daemon"), "{said}");
    assert!(said.contains(", this app's, and is not stopping"), "{said}");
    assert!(
        !dirs.root.join("store-wait.json").exists(),
        "it never said it waits"
    );
    // Naming a process that shows no executable, it says so.
    fs_err::write(
        dirs.root.join("store.lock"),
        "river-pilot-daemon (pid 4294967294)\n",
    )?;
    let said = format!("{:#}", run(&dirs).await.unwrap_err());
    assert!(said.contains("is open by river-pilot-daemon"), "{said}");
    assert!(said.contains("4294967294, shows no executable"), "{said}");
    drop(lock);
    Ok(())
}

/// A lock let go between the try and the look, and taken by another
/// process before the one more try: the start fails at once, named,
/// rather than waiting on a holder it never saw leaving.
#[tokio::test]
async fn a_lock_taken_again_between_the_look_and_the_retry_fails_the_start() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let path = dirs.root.join("store.lock");
    let first = lock_holder(&path, "river-pilot-daemon (pid {pid})")?;
    let second = std::rc::Rc::new(std::cell::RefCell::new(None));
    crate::owner::BEFORE_PROBE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || release(first)));
    });
    let retaking = second.clone();
    crate::run::BEFORE_RETRY.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            *retaking.borrow_mut() =
                Some(lock_holder(&path, "another (pid 1)").expect("taking the lock again"));
        }));
    });
    let own = std::env::current_exe()?;
    let took = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::take_store(&dirs, Some(&own)),
    )
    .await
    .expect("the start fails at once");
    if let Some(holder) = second.borrow_mut().take() {
        release(holder);
    }
    let said = format!("{:#}", took.err().expect("the start fails"));
    assert!(said.contains("is open by another (pid 1)"), "{said}");
    assert!(said.contains("was free again when looked at"), "{said}");
    Ok(())
}

/// Another app holding the store's lock (its daemon starting, before its
/// socket answers): this daemon exits cleanly and gives the socket back.
#[tokio::test]
async fn a_daemon_stays_down_while_another_app_holds_the_store() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    // A process that is not this app holds the lock: `sh`, as the lock's
    // text names it.
    let mut holder = another_app()?;
    let lock = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dirs.root.join("store.lock"))?;
    lock.file().try_lock()?;
    fs_err::write(
        dirs.root.join("store.lock"),
        format!("river-pilot-daemon (pid {})\n", holder.id()),
    )?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), run(&dirs)).await;
    let _ = holder.kill();
    let _ = holder.wait();
    result.expect("the daemon exits at once")?;
    assert!(
        !dirs.socket.exists(),
        "the socket this daemon bound is gone again"
    );
    drop(lock);
    Ok(())
}

/// Another app's daemon that has bound the socket but is still opening the
/// store (it holds the store's lock and answers nothing yet): this daemon
/// exits cleanly too, and leaves that socket where it is.
#[tokio::test]
async fn a_daemon_stays_down_while_another_apps_daemon_is_starting() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let mut holder = another_app()?;
    let lock = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dirs.root.join("store.lock"))?;
    lock.file().try_lock()?;
    fs_err::write(
        dirs.root.join("store.lock"),
        format!("river-pilot-daemon (pid {})\n", holder.id()),
    )?;
    // Accepts and never answers, as a daemon opening a large store does.
    let silent = std::os::unix::net::UnixListener::bind(&dirs.socket)?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(60), run(&dirs)).await;
    let _ = holder.kill();
    let _ = holder.wait();
    result.expect("the daemon exits")?;
    assert!(dirs.socket.exists(), "the other daemon's socket stays");
    drop(silent);
    drop(lock);
    Ok(())
}

/// A daemon that cannot start while a deletion of local history is still to
/// finish, here on a malformed config, says why on the deletion's record,
/// its id and phase kept, for the window to show with Retry, rather than
/// leaving a deletion that seems to go on at every start.
#[tokio::test]
async fn a_start_that_fails_says_so_on_the_deletions_record() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::write(&dirs.config, "telemetry = = not toml\n")?;
    fs_err::write(
        dirs.root.join(river_pilot_core::local_history::MARKER),
        r#"{"id":"5a7c0c6e-0000-4000-8000-000000000001","requestedAt":"","phase":"requested"}"#,
    )?;
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()),
    )
    .await?;
    assert!(stopped.is_err(), "the start fails");
    // A start that fails once it holds the store says on the lock it is
    // stopping before its socket closes, as any stop does: a daemon
    // starting meanwhile waits for it rather than failing.
    let lock = fs_err::read_to_string(dirs.root.join("store.lock"))?;
    assert!(crate::owner::says_stopping(&lock), "the lock says {lock:?}");
    let record = river_pilot_core::local_history::status(&dirs.root)?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(
        record["id"], "5a7c0c6e-0000-4000-8000-000000000001",
        "{record}"
    );
    assert_eq!(record["failure"]["phase"], "requested", "{record}");
    assert!(
        record["failure"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("stopped before it could finish")),
        "{record}"
    );
    Ok(())
}

/// A second daemon refused beside a running one (its socket answers) owns
/// nothing of the data directory, and leaves the deletion's record as the
/// running daemon has it: only the daemon that owns the data directory
/// writes it.
#[tokio::test]
async fn a_daemon_refused_beside_a_running_one_leaves_the_record_alone() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let marker = dirs.root.join(river_pilot_core::local_history::MARKER);
    let record =
        r#"{"id":"5a7c0c6e-0000-4000-8000-000000000002","requestedAt":"","phase":"moved"}"#;
    fs_err::write(&marker, record)?;
    let own = std::env::current_exe()?;
    let other = answering(
        &dirs.socket,
        serde_json::json!({"version": "daemon running", "pid": 1, "executable": own}),
    )?;
    let error =
        crate::run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none())
            .await
            .unwrap_err();
    assert!(
        format!("{error:#}").contains("another river-pilot-daemon answers"),
        "{error:#}"
    );
    assert_eq!(fs_err::read_to_string(&marker)?, record);
    let mut stream = std::os::unix::net::UnixStream::connect(&dirs.socket)?;
    std::io::Write::write_all(&mut stream, b"quit\n")?;
    other.join().unwrap();
    Ok(())
}

/// Only this account's own processes are served: a connection from any
/// other account, root included, or one whose account cannot be read, is
/// refused before anything is read from it. The socket is this account's
/// alone, whatever the umask.
#[test]
fn the_control_socket_serves_this_account_alone() -> anyhow::Result<()> {
    let me = rustix::process::geteuid().as_raw();
    assert!(same_account(Some(me)));
    assert!(!same_account(Some(me.wrapping_add(1))));
    assert!(!same_account(Some(0)) || me == 0);
    assert!(!same_account(None));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let _entered = runtime.enter();
    // A real connection's peer, read as `serve` reads it, is this account.
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    let ours = tokio::net::UnixStream::from_std(ours)?;
    assert!(same_account(ours.peer_cred().ok().map(|cred| cred.uid())));
    // Bound, the socket is private, whatever the umask made it.
    let dir = tempfile::tempdir()?;
    let dirs = dirs(dir.path());
    let listener = bind(&dirs)?;
    let mode = std::fs::metadata(&dirs.socket)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{mode:o}");
    drop(listener);
    Ok(())
}

/// A daemon's key in its tool commands' slices comes from its data
/// directory as resolved: an alias names the same slices, and a relative
/// spelling is that path below the working directory, so two daemons that
/// both name `data` from different directories never share a key.
#[test]
fn a_data_directory_keys_its_tool_slices_however_it_is_spelled() -> anyhow::Result<()> {
    let one = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let links = tempfile::tempdir()?;
    let alias = links.path().join("alias");
    std::os::unix::fs::symlink(one.path(), &alias)?;
    let key = tool_slice_key(one.path());
    assert_eq!(key.len(), 12, "{key}");
    assert!(
        key.bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase()),
        "{key}"
    );
    assert_eq!(
        tool_slice_key(&alias),
        key,
        "an alias names the same slices"
    );
    assert_eq!(tool_slice_key(&one.path().join(".")), key);
    assert_ne!(tool_slice_key(other.path()), key);
    let here = std::env::current_dir()?;
    assert_eq!(
        tool_slice_key(std::path::Path::new("data")),
        tool_slice_key(&here.join("data")),
        "a relative data directory is resolved from the working directory"
    );
    assert_ne!(
        tool_slice_key(std::path::Path::new("data")),
        tool_slice_key(&other.path().join("data")),
        "the same relative name from another directory is another daemon's"
    );
    Ok(())
}

/// What a daemon waiting for the store says, from the lock's text.
#[test]
fn a_daemon_waiting_for_the_store_names_what_it_waits_for() {
    use crate::run::store_wait_text;
    assert_eq!(
        store_wait_text("river-pilot-daemon (pid 4242)"),
        "Waiting for the previous River Pilot daemon (pid 4242) to exit"
    );
    assert_eq!(
        store_wait_text("river-pilot-daemon (pid 4242), deleting local history"),
        "Waiting for the previous River Pilot daemon (pid 4242) to exit"
    );
    assert_eq!(
        store_wait_text("river-pilot restore (pid 7)"),
        "Waiting for river-pilot restore (pid 7) to let the store go"
    );
    assert_eq!(
        store_wait_text(""),
        "Waiting for another River Pilot to let the store go"
    );
}

/// What a daemon waiting for the store said counts only while it still
/// waits: it runs, and the process it named still holds the store.
#[test]
fn what_a_daemon_waiting_for_the_store_said_counts_only_while_it_waits() -> anyhow::Result<()> {
    use crate::run::waiting_for_store;
    let root = tempfile::tempdir()?;
    let note = root.path().join("store-wait.json");
    let text = "Waiting for the previous River Pilot daemon (pid 1) to exit";
    let say = |waiter: u32, holder: u32| {
        fs_err::write(
            &note,
            serde_json::json!({"waiter": waiter, "holder": holder, "text": text}).to_string(),
        )
    };
    let me = std::process::id();
    // Another process holds the store, as the daemon before does.
    let held = lock_holder(
        &root.path().join("store.lock"),
        "river-pilot-daemon (pid {pid})",
    )?;
    let holder = held.id();
    say(me, holder)?;
    assert_eq!(waiting_for_store(root.path()).as_deref(), Some(text));
    // A waiter that is gone, killed while it waited.
    let mut gone = std::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()?;
    let gone_pid = gone.id();
    gone.wait()?;
    say(gone_pid, holder)?;
    assert_eq!(waiting_for_store(root.path()), None);
    // Waiting on a process that no longer holds the store.
    say(me, 4_294_967_294)?;
    assert_eq!(waiting_for_store(root.path()), None);
    // Nothing holds it any more.
    say(me, holder)?;
    release(held);
    assert_eq!(waiting_for_store(root.path()), None);
    Ok(())
}

/// The store's lock goes with the store: a task on the session runtime
/// that still holds the daemon's core, busy in synchronous work as a store
/// write is when that runtime shuts down without waiting for it, keeps the
/// lock held until it ends, whatever became of every other holder.
#[tokio::test(flavor = "multi_thread")]
async fn a_core_on_the_session_runtime_keeps_the_store_locked_until_its_task_ends()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let lock = river_pilot_core::store::Exclusive::acquire(root.path(), "river-pilot-daemon")?;
    let store = river_pilot_core::store::Store::open_locked(
        root.path(),
        river_pilot_core::store::StoreLock::new(lock),
    )?;
    let install = river_pilot_core::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(river_pilot_core::app::State::new(
        install,
        store,
        river_pilot_core::config::Config::default(),
        None,
    )?);
    let broadcast = std::sync::Arc::new(river_pilot_core::link::serve::Broadcast::default());
    let core = river_pilot_core::app::Core::new(state, broadcast.clone(), broadcast);
    let sessions = crate::run::SessionRuntime::start()?;
    let (started, running) = std::sync::mpsc::channel();
    let (finish, gate) = std::sync::mpsc::channel::<()>();
    let held = core.clone();
    sessions.handle().spawn(async move {
        let _ = started.send(());
        // Synchronous, as a store write is: shutting the runtime down
        // cannot cancel it.
        let _ = gate.recv();
        drop(held);
    });
    running.recv()?;
    drop(core);
    drop(sessions);
    let lock = root.path().join("store.lock");
    assert_eq!(
        river_pilot_core::store::lock_held(&lock),
        Some(true),
        "held while the task still holds the store"
    );
    finish.send(())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while river_pilot_core::store::lock_held(&lock) != Some(false) {
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the lock outlived the store's last holder"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Ok(())
}

/// A lock file this daemon cannot write, and nothing holding it: the start
/// fails at once, saying why and where, rather than waiting or retrying.
#[tokio::test]
async fn a_lock_file_the_daemon_cannot_write_fails_its_start_at_once() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let lock = dirs.root.join("store.lock");
    fs_err::write(&lock, "")?;
    fs_err::set_permissions(&lock, std::fs::Permissions::from_mode(0o444))?;
    if std::fs::OpenOptions::new().write(true).open(&lock).is_ok() {
        // An account no permission stops, as root is: nothing to show.
        return Ok(());
    }
    let error = tokio::time::timeout(std::time::Duration::from_secs(30), run(&dirs))
        .await
        .expect("the start fails at once")
        .unwrap_err();
    let said = format!("{error:#}");
    assert!(said.contains("store.lock"), "{said}");
    assert!(said.to_lowercase().contains("permission denied"), "{said}");
    Ok(())
}

/// A holder that finishes exiting, and is reaped, while the start looks at
/// it, between finding the lock held and reading the process it names:
/// the start takes the store it let go rather than failing on a holder it
/// can no longer see.
#[tokio::test]
async fn a_holder_that_exits_while_looked_at_leaves_the_store_to_the_start() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let holder = lock_holder(
        &dirs.root.join("store.lock"),
        "river-pilot-daemon (pid {pid})",
    )?;
    crate::owner::AFTER_PROBE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || release(holder)));
    });
    let own = std::env::current_exe()?;
    let took = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::take_store(&dirs, Some(&own)),
    )
    .await
    .expect("the start goes on at once")?;
    assert!(
        matches!(took, crate::run::Took::Store(_)),
        "the start holds the store"
    );
    Ok(())
}

/// A holder this user may not inspect, its executable unreadable though it
/// runs, is not shown exiting, so it is not waited on: the start fails at
/// once, saying what it found.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_live_holder_that_cannot_be_inspected_fails_the_start_at_once() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let holder = lock_holder_with(
        &dirs.root.join("store.lock"),
        "river-pilot-daemon (pid {pid})",
        &[(UNDUMPABLE, "1")],
    )?;
    let pid = holder.id();
    assert_eq!(
        crate::owner::executable_of(pid),
        None,
        "it cannot be inspected"
    );
    assert!(crate::owner::running(pid), "it runs");
    let own = std::env::current_exe()?;
    let took = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::take_store(&dirs, Some(&own)),
    )
    .await
    .expect("the start fails at once");
    release(holder);
    let said = format!("{:#}", took.err().expect("the start fails"));
    assert!(
        said.contains(&format!("{pid}, shows no executable")),
        "{said}"
    );
    Ok(())
}

/// This process never waits on itself, whatever its lock says: a start that
/// finds its own process holding the store fails, saying so.
#[tokio::test]
async fn a_start_never_waits_on_its_own_process() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dirs = dirs(root.path());
    fs_err::create_dir_all(&dirs.root)?;
    let held = river_pilot_core::store::Exclusive::acquire(&dirs.root, "river-pilot-daemon")?;
    held.describe("river-pilot-daemon", crate::owner::STOPPING)?;
    let own = std::env::current_exe()?;
    let took = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::run::take_store(&dirs, Some(&own)),
    )
    .await
    .expect("the start fails at once");
    let said = format!("{:#}", took.err().expect("the start fails"));
    assert!(said.contains("this process itself holds it"), "{said}");
    drop(held);
    Ok(())
}

/// However the accepting ends, the store's lock says the daemon is stopping
/// by the time its control socket closes: `Serving` marks it before its
/// listener goes.
#[test]
fn a_socket_that_stops_serving_leaves_its_lock_saying_stopping() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let lock = river_pilot_core::store::StoreLock::new(
        river_pilot_core::store::Exclusive::acquire(root.path(), "river-pilot-daemon")?,
    );
    let socket = root.path().join("daemon.sock");
    let serving = crate::run::Serving {
        listener: std::os::unix::net::UnixListener::bind(&socket)?,
        lock: lock.clone(),
    };
    std::os::unix::net::UnixStream::connect(&socket)?;
    let text = fs_err::read_to_string(root.path().join("store.lock"))?;
    assert!(!crate::owner::says_stopping(&text), "{text:?}");
    drop(serving);
    let text = fs_err::read_to_string(root.path().join("store.lock"))?;
    assert!(crate::owner::says_stopping(&text), "{text:?}");
    // The socket closes once the last copy of its descriptor does: a process
    // another test forks holds one until it execs.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the socket still answers"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(lock);
    Ok(())
}

/// Work a control command runs as a task (`as_a_task`) ends with the
/// runtime's shutdown, and the blocking thread waiting for it with it: the
/// daemon's exit, which waits for every blocking thread, never waits for
/// work that waits on another host.
#[test]
fn work_run_as_a_task_ends_with_the_runtime() {
    // The test's own bound on the drop, never a limit of the code.
    const BOUND: std::time::Duration = std::time::Duration::from_secs(20);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (started, running) = std::sync::mpsc::channel();
    let (sender, waited) = std::sync::mpsc::channel();
    let handle = runtime.handle().clone();
    runtime.spawn_blocking(move || {
        let _ = started.send(());
        // Work that never ends by itself, as a request to a host that never
        // answers.
        let result = crate::run::as_a_task(&handle, std::future::pending::<anyhow::Result<()>>());
        let _ = sender.send(result.map_err(|error| format!("{error:#}")));
    });
    running.recv_timeout(BOUND).unwrap();
    let (dropped, gone) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(runtime);
        let _ = dropped.send(());
    });
    gone.recv_timeout(BOUND)
        .expect("the runtime's drop waited for the work");
    let waited = waited.recv_timeout(BOUND).unwrap();
    assert!(
        waited.is_err_and(|error| error.contains("stopped before it finished")),
        "the wait ended without the work"
    );
}

/// Work run as a task (`as_a_task`) that panics says so: only a stop is
/// reported as the daemon stopping before the work finished.
#[test]
fn work_run_as_a_task_that_panics_says_it_panicked() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    let result = runtime
        .block_on(runtime.spawn_blocking(move || {
            crate::run::as_a_task(&handle, async {
                let ran: anyhow::Result<()> = Ok(());
                if ran.is_ok() {
                    panic!("the work fails");
                }
                ran
            })
        }))
        .unwrap();
    let error = format!("{:#}", result.expect_err("a panic is no result"));
    assert!(error.contains("panicked"), "{error}");
    assert!(!error.contains("stopped before it finished"), "{error}");
}
