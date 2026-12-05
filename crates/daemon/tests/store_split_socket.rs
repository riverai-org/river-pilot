#![cfg(unix)]
//! A daemon of this app serving the store on another control socket, as one
//! started with another `XDG_RUNTIME_DIR` does (an SSH session without it,
//! on a host whose runtime directory is not there for it, beside the
//! service's daemon), is not leaving: a second daemon starting on the other
//! socket fails at once, naming it, rather than waiting for it forever. A
//! daemon that stops says so on its lock before its socket stops answering,
//! so a start never finds it gone quiet yet not marked.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use river_pilot_daemon::{Dirs, control, run};

mod common;

const WAIT: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
async fn a_start_beside_a_daemon_on_another_socket_fails_naming_it() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemons must not touch the user's directories,
    // nor reach the user manager over the session bus.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    // Its log, which a stop that never comes prints, with where each thread
    // was: the stop is obeyed or refused in `run` (river_pilot_daemon), and the
    // shutdown after it runs through the core and the harness.
    let log = common::capture_log(
        "river_pilot_daemon=info,river_pilot_core=info,river_pilot_harness=info",
    )?;
    // The service's daemon, on the runtime directory's socket.
    let service = Dirs::from_env()?;
    common::assert_isolated(&service, home.path());
    fs_err::create_dir_all(&service.root)?;
    fs_err::write(&service.config, "keepAwake = false\n")?;
    // The same store as a session without `XDG_RUNTIME_DIR`, on a host
    // where the user's runtime directory is not there for it, resolves it:
    // the socket under the state directory.
    let session = Dirs::resolve(
        |name| {
            (name != "XDG_RUNTIME_DIR")
                .then(|| std::env::var_os(name))
                .flatten()
        },
        &home.path().join("no-runtime-dir"),
        false,
    )?;
    common::assert_isolated(&session, home.path());
    ensure!(session.root == service.root, "one store");
    ensure!(
        session.socket != service.socket,
        "two sockets: {} and {}",
        session.socket.display(),
        service.socket.display()
    );

    let daemon = {
        let dirs = service.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(&service)["running"] != true {
        ensure!(
            Instant::now() < deadline,
            "the service's daemon never started"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The second daemon fails at once, naming the one that holds the store.
    let started = Instant::now();
    let error = tokio::time::timeout(
        WAIT,
        run::run_daemon(
            &session,
            river_pilot_harness::isolation::ToolIsolation::none(),
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the second daemon waited on a daemon that is not leaving"))?
    .err()
    .ok_or_else(|| anyhow::anyhow!("the second daemon started beside the first"))?;
    let said = format!("{error:#}");
    let me = std::process::id();
    ensure!(
        said.contains(&format!("is open by river-pilot-daemon (pid {me})")),
        "{said}"
    );
    ensure!(said.contains(", this app's, and is not stopping"), "{said}");
    ensure!(
        started.elapsed() < Duration::from_secs(5),
        "it took {:?}",
        started.elapsed()
    );
    ensure!(
        run::waiting_for_store(&session.root).is_none(),
        "it never said it waits"
    );
    ensure!(
        control::status(&service)["running"] == true,
        "the service's daemon still serves"
    );

    // A stop from this process itself: from outside the daemon's tools, so
    // obeyed. From the moment its socket stops answering until it lets the
    // store go, its lock says it is stopping.
    let lock = service.root.join("store.lock");
    // Reported to the daemon, not sent with kill(2): on macOS a child of
    // this process exiting before the signal is delivered, as the daemon's
    // programs do, takes its sender's place, and the daemon refuses a stop
    // whose sender it cannot see (`stop_signal::report_from_this_process`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let deadline = Instant::now() + WAIT;
    while !daemon.is_finished() {
        if Instant::now() >= deadline {
            // What held the stop up, or refused it, for whoever reads the
            // failure.
            eprintln!(
                "the stop took over {WAIT:?}; the daemon's log:\n{}",
                log.text()
            );
            eprintln!("{}", common::stack_sample());
            anyhow::bail!("the service's daemon never stopped");
        }
        if control::status(&service)["running"] != true
            && river_pilot_core::store::lock_held(&lock) == Some(true)
        {
            let text = fs_err::read_to_string(&lock)?;
            ensure!(
                river_pilot_core::store::lock_held(&lock) != Some(true)
                    || text.contains(", stopping"),
                "its socket went quiet while its lock said {text:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(daemon.await??, run::Stopped::Done);
    Ok(())
}
