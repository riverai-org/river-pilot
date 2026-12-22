use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use tracing::{error, info};

use crate::{
    bundle::{Platform, System},
    daemon,
    install::{self, Event},
    ipc::LocalStream,
    state::{self, BuildId, Channel, Paths, Target},
};

const USAGE: &str = "\
Usage: river-pilot-installer <command>

  install [--channel release|main] [--bundle PATH]
                      Install River Pilot and its self-healing agent
  heal                Repair or update River Pilot; run hourly by launchd, or
                      on Linux by river-pilot-desktop-heal.timer
  stage [--channel C] [--back BUILD]
                      Check the channel and stage its build if it is newer
                      than the installed one (JSON lines); --back BUILD
                      stages the channel's older BUILD, a go-back the user
                      confirmed
  apply --pid PID --build ID [--drain SOCKET] [--interrupt]
                      Restart River Pilot into the staged build; --drain holds
                      new turns on the daemon at SOCKET until it restarts, and
                      --interrupt skips waiting for turns already running
  adopt --app PATH --version V [--channel C] [--updates off]
                      Record a running River Pilot and schedule the agent;
                      --updates off disables updates first
  status              Print the installer state
  stage --daemon --version V [--archive A --signature S]
                      Stage river-pilot-daemon V; stdin: signature line, archive
  status --daemon     The daemon's builds and health as JSON
  build-id --archive PATH
                      Print the build a river-pilot-daemon archive carries
  fetch --channel C --out DIR
                      Download and verify the channel's river-pilot-daemon into
                      DIR and print its path, for upgrade tests
  disable | enable    Turn automatic updates off or on; a pin by hand
  follow on|off       Follow Settings → Privacy's automatic-update switch,
                      leaving a pin set by hand as it is
  licenses            Print the licenses and notices of the third-party
                      software this build carries
  cdn-pointer reconcile [--channel release|main ...] [--updater-pub PATH]
                      Publish or reconcile signed static CDN channel pointers
                      from GitHub Releases (no-op when CDN bucket env is unset)

  --instance-home PROFILE --app PATH
                      With adopt, stage, apply, or status on macOS: keep to
                      the renamed copy at PATH, whose profile is PROFILE,
                      leaving the main app and its agents alone
  --daemon            With install, heal, disable, enable, or follow: manage the
                      Linux river-pilot-daemon as a systemd --user service
                      instead of the macOS app, from the channel's
                      GitHub release";

pub fn main() -> i32 {
    main_with(std::env::args().skip(1).collect())
}

/// `main`, given its arguments: what a test that runs this installer from
/// its own binary calls.
pub fn main_with(args: Vec<String>) -> i32 {
    rustls_provider::install_default();
    // A subscriber its caller set already stays.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
    // Optional child tools (such as `plutil` or the private-repo `gh` fallback)
    // run in a process group of their own (`process::finish_grouped`), which a
    // terminal's Ctrl-C or the service manager's stop no longer reaches: they
    // are forwarded to them.
    // Held for the whole command: interrupted, it ends by the signal
    // however the command returns.
    let _forwarding = match river_pilot_process::forward_interrupts() {
        Ok(forwarding) => forwarding,
        Err(error) => {
            error!(error = %error, "forwarding interrupts to child processes failed");
            eprintln!("river-pilot-installer: forwarding interrupts to child processes: {error}");
            return 1;
        }
    };
    match run(&args) {
        Ok(()) => 0,
        Err(error) => {
            error!(error = format!("{error:#}"), command = ?args, "river-pilot-installer failed");
            eprintln!("river-pilot-installer: {error:#}");
            1
        }
    }
}

fn run(args: &[String]) -> Result<()> {
    let platform = System;
    let Some((command, flags)) = args.split_first() else {
        bail!("{USAGE}");
    };
    if command == "--version" {
        println!("river-pilot-installer {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // What this installer can do, for a caller that must not ask an older
    // one: `follow`, `direct-https`, `instance-home`.
    if command == "supports" {
        return match flags {
            [feature]
                if matches!(
                    feature.as_str(),
                    "follow" | "direct-https" | "instance-home"
                ) =>
            {
                Ok(())
            }
            _ => bail!("this installer does not support {flags:?}"),
        };
    }
    if command == "licenses" {
        ensure!(flags.is_empty(), "licenses takes no flags\n\n{USAGE}");
        print!("{}", crate::notices::text());
        return Ok(());
    }
    if command == "cdn-pointer" {
        return run_cdn_pointer(flags);
    }
    // `follow on|off`: the automatic-update setting's one operation.
    let (follow, flags) = match (command.as_str(), flags) {
        ("follow", [setting, rest @ ..]) => match setting.as_str() {
            "on" => (Some(true), rest),
            "off" => (Some(false), rest),
            other => bail!("follow takes on or off, not {other:?}\n\n{USAGE}"),
        },
        ("follow", []) => bail!("follow takes on or off\n\n{USAGE}"),
        _ => (None, flags),
    };
    let flags = Flags::parse(flags)?;
    let target = flags.target;
    let paths = match (target, flags.path("--instance-home")) {
        (Target::App, Some(profile)) => {
            ensure!(
                cfg!(target_os = "macos")
                    && matches!(command.as_str(), "adopt" | "stage" | "apply" | "status"),
                "--instance-home applies to adopt, stage, apply, and status on macOS\n\n{USAGE}"
            );
            let app = flags
                .path("--app")
                .context("--instance-home needs the copy's --app")?;
            Paths::instance_from_env(profile, app)?
        }
        (Target::Daemon, Some(_)) => bail!("--instance-home does not apply to --daemon"),
        (Target::App, None) => Paths::from_env()?,
        (Target::Daemon, None) => Paths::daemon_from_env()?,
    };
    if target == Target::Daemon && cfg!(not(target_os = "linux")) {
        bail!(
            "--daemon installs river-pilot-daemon as a systemd --user service, which needs Linux"
        );
    }
    match (command.as_str(), target) {
        ("install", Target::App) => {
            let channel = flags.channel()?.unwrap_or_default();
            let build = install::install(&paths, &platform, channel, flags.path("--bundle"))?;
            eprintln!("Installed River Pilot {build}; it now updates and repairs itself.");
            Ok(())
        }
        ("install", Target::Daemon) => {
            ensure!(
                flags.get("--bundle").is_none(),
                "--bundle applies to the macOS app; river-pilot-daemon is always downloaded"
            );
            let build = daemon::install(
                &paths,
                &daemon::System,
                flags.channel()?.unwrap_or_default(),
            )?;
            eprintln!(
                "Installed river-pilot-daemon {build}; it now updates and repairs itself hourly."
            );
            Ok(())
        }
        ("heal", Target::App) => install::heal(&paths, &platform),
        ("fetch", Target::App) => {
            let channel = flags.channel()?.context("--channel is required")?;
            let out = flags.path("--out").context("--out is required")?;
            println!("{}", daemon::fetch(channel, out)?.display());
            Ok(())
        }
        ("heal", Target::Daemon) => daemon::heal(&paths, &daemon::System),
        ("disable", _) => install::set_disabled(&paths, &platform, target, true),
        ("enable", _) => install::set_disabled(&paths, &platform, target, false),
        ("follow", _) => install::follow(
            &paths,
            &platform,
            target,
            follow.context("follow takes on or off")?,
        ),
        ("stage", Target::Daemon) => {
            let build = state::Build::from_version(flags.required("--version")?)?;
            let (archive, signature) = match (flags.path("--archive"), flags.path("--signature")) {
                (Some(archive), Some(signature)) => {
                    (fs_err::read(archive)?, fs_err::read_to_string(signature)?)
                }
                (None, None) => stdin_archive()?,
                _ => bail!("--archive and --signature go together"),
            };
            let staged = daemon::stage(&paths, &daemon::System, &build, &archive, &signature)?;
            println!("{}", serde_json::to_string(&staged)?);
            Ok(())
        }
        ("status", Target::Daemon) => {
            println!("{}", daemon::status(&paths, &daemon::System)?);
            Ok(())
        }
        ("build-id", Target::App) => {
            let archive = fs_err::read(flags.required("--archive")?)?;
            println!("{}", daemon::archive_build_id(&archive)?);
            Ok(())
        }
        (_, Target::Daemon) => {
            bail!(
                "--daemon applies to install, heal, stage, status, disable, and enable\n\n{USAGE}"
            )
        }
        ("stage", _) => {
            let mut stdout = std::io::stdout().lock();
            let mut report = |event: Event| {
                let _ = serde_json::to_writer(&mut stdout, &event);
                let _ = stdout.write_all(b"\n");
                let _ = stdout.flush();
            };
            let mode = match flags.get("--back") {
                Some(build) => install::Mode::Back(BuildId::parse(build)?),
                None => install::Mode::Update,
            };
            match install::stage(&paths, &platform, flags.channel()?, mode, &mut report) {
                Ok(_) => install::promote(&paths, &std::env::current_exe()?),
                Err(error) => {
                    report(Event::Failed {
                        error: format!("{error:#}"),
                        rate_limited: error.downcast_ref::<crate::release::AccessError>()
                            == Some(&crate::release::AccessError::RateLimited),
                    });
                    Err(error)
                }
            }
        }
        ("apply", _) => {
            let pid = flags
                .required("--pid")?
                .parse()
                .context("--pid must be a process ID")?;
            let build = BuildId::parse(flags.required("--build")?)?;
            let mut announced = false;
            let result = apply(
                &paths,
                &platform,
                pid,
                &build,
                flags.path("--drain"),
                flags.interrupt,
                &mut || {
                    println!("ready");
                    let _ = std::io::stdout().flush();
                    announced = true;
                },
            );
            if result.is_err() && announced {
                install::relaunch(&paths, &platform);
            }
            result.map(|_| ())
        }
        ("adopt", _) => {
            let app = flags.path("--app").context("--app is required")?;
            let disable = match flags.get("--updates") {
                None | Some("keep") => false,
                Some("off") => true,
                Some(other) => bail!("--updates takes off or keep, not {other:?}"),
            };
            install::adopt(
                &paths,
                &platform,
                app,
                flags.channel()?,
                flags.required("--version")?,
                disable,
            )
        }
        ("status", _) => {
            println!("{}", serde_json::to_string_pretty(&state::read(&paths)?)?);
            Ok(())
        }
        (other, _) => bail!("Unknown command {other:?}\n\n{USAGE}"),
    }
}

fn stdin_archive() -> Result<(Vec<u8>, String)> {
    let mut stdin = std::io::stdin().lock();
    let mut signature = String::new();
    std::io::BufRead::read_line(&mut stdin, &mut signature)?;
    let mut archive = Vec::new();
    std::io::Read::read_to_end(&mut stdin, &mut archive)?;
    Ok((archive, signature))
}

fn run_cdn_pointer(args: &[String]) -> Result<()> {
    let Some((subcommand, rest)) = args.split_first() else {
        bail!("cdn-pointer requires a subcommand (reconcile)\n\n{USAGE}");
    };
    ensure!(
        subcommand == "reconcile",
        "Unknown cdn-pointer subcommand {subcommand:?}; expected \"reconcile\"\n\n{USAGE}"
    );
    let mut channels = Vec::new();
    let mut updater_pub = std::path::PathBuf::from("crates/installer/src/updater.pub");
    let mut ttl_secs = crate::cdn_publish::DEFAULT_TTL_SECS;
    let mut refresh_window_secs = crate::cdn_publish::REFRESH_WINDOW_SECS;
    let mut iter = rest.iter();
    while let Some(flag) = iter.next() {
        let value = iter
            .next()
            .with_context(|| format!("{flag} takes a value\n\n{USAGE}"))?;
        match flag.as_str() {
            "--channel" => channels.push(Channel::parse(value)?),
            "--updater-pub" => updater_pub = std::path::PathBuf::from(value),
            "--ttl-secs" => {
                ttl_secs = value
                    .parse()
                    .with_context(|| format!("Invalid --ttl-secs {value:?}"))?;
            }
            "--refresh-window-secs" => {
                refresh_window_secs = value
                    .parse()
                    .with_context(|| format!("Invalid --refresh-window-secs {value:?}"))?;
            }
            other => bail!("Unknown flag {other:?} for cdn-pointer reconcile\n\n{USAGE}"),
        }
    }
    if channels.is_empty() {
        channels.push(Channel::Release);
        channels.push(Channel::Main);
    }
    crate::cdn_publish::run_reconcile_cli(&channels, &updater_pub, ttl_secs, refresh_window_secs)
}

/// `install::apply`, holding the drain of the daemon at `drain` throughout:
/// taken first, before the window is told to quit (`ready`), so its own
/// drain hands over to this one, and held until the daemon exits for the
/// restart or the update settles. Unless `interrupt` is set (Restart now),
/// a turn running under the drain restarts nothing.
fn apply(
    paths: &Paths,
    platform: &dyn Platform,
    pid: u32,
    build: &BuildId,
    drain: Option<&Path>,
    interrupt: bool,
    ready: &mut dyn FnMut(),
) -> Result<crate::Decision> {
    let _drain = match drain {
        Some(socket) => {
            let held = hold_drain(socket)?;
            if !interrupt {
                let turns = turns_under_drain(socket)?;
                ensure!(
                    turns == 0,
                    "{turns} turns run on river-pilot-daemon; the restart waits for them"
                );
            }
            Some(held)
        }
        None => None,
    };
    install::apply(paths, platform, pid, build, ready)
}

/// The turns running on the daemon at `socket`, from its status, which
/// must say it holds a drain.
fn turns_under_drain(socket: &Path) -> Result<u64> {
    let counted = (|| {
        let mut stream = LocalStream::connect(socket)
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.set_read_timeout(Some(DRAIN_ANSWER))?;
        stream.set_write_timeout(Some(DRAIN_ANSWER))?;
        stream.write_all(b"status\n")?;
        let mut answer = String::new();
        BufReader::new(&stream)
            .read_line(&mut answer)
            .context("reading the status")?;
        let status: serde_json::Value =
            serde_json::from_str(answer.trim()).context("decoding the status")?;
        let threads = &status["threads"];
        ensure!(
            threads["draining"] == true,
            "river-pilot-daemon holds no drain: {status}"
        );
        threads["turns"].as_u64().with_context(|| {
            format!("river-pilot-daemon's status names no running turns: {status}")
        })
    })();
    counted.context("Counting the turns running on river-pilot-daemon for the restart")
}

/// How long the daemon gets to answer the drain.
const DRAIN_ANSWER: Duration = Duration::from_secs(10);

/// Drains the window's daemon (its `drain` control line) for the restart:
/// no new turn starts on it while the returned connection stays open, so
/// none starts between the window's last count of running turns and the
/// daemon's restart. The daemon closes it when it exits.
fn hold_drain(socket: &Path) -> Result<LocalStream> {
    let drained = (|| {
        let mut stream = LocalStream::connect(socket)
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.set_read_timeout(Some(DRAIN_ANSWER))?;
        stream.set_write_timeout(Some(DRAIN_ANSWER))?;
        stream.write_all(b"drain\n")?;
        let mut answer = String::new();
        BufReader::new(&stream)
            .read_line(&mut answer)
            .context("reading the drain's answer")?;
        let answer: serde_json::Value =
            serde_json::from_str(answer.trim()).context("decoding the drain's answer")?;
        ensure!(
            answer["draining"] == true,
            "river-pilot-daemon drain: {answer}"
        );
        anyhow::Ok(stream)
    })()
    .context("Holding new turns on river-pilot-daemon for the restart")?;
    info!(socket = %socket.display(), "holding new turns on river-pilot-daemon for the restart");
    Ok(drained)
}

struct Flags {
    values: Vec<(String, String)>,
    target: Target,
    interrupt: bool,
}

impl Flags {
    fn parse(args: &[String]) -> Result<Self> {
        let mut values = Vec::new();
        let mut target = Target::App;
        let mut interrupt = false;
        let mut args = args.iter();
        while let Some(name) = args.next() {
            if name == "--daemon" {
                target = Target::Daemon;
                continue;
            }
            if name == "--interrupt" {
                interrupt = true;
                continue;
            }
            if !name.starts_with("--") {
                bail!("Unexpected argument {name:?}\n\n{USAGE}");
            }
            let value = args
                .next()
                .with_context(|| format!("{name} needs a value"))?;
            values.push((name.clone(), value.clone()));
        }
        Ok(Self {
            values,
            target,
            interrupt,
        })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(flag, _)| flag == name)
            .map(|(_, value)| value.as_str())
    }

    fn required(&self, name: &str) -> Result<&str> {
        self.get(name)
            .with_context(|| format!("{name} is required"))
    }

    fn path(&self, name: &str) -> Option<&std::path::Path> {
        self.get(name).map(std::path::Path::new)
    }

    fn channel(&self) -> Result<Option<Channel>> {
        self.get("--channel").map(Channel::parse).transpose()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        sync::mpsc,
        time::Duration,
    };

    use super::{apply, hold_drain, run};
    use crate::{
        bundle::System,
        ipc::LocalListener,
        state::{BuildId, Paths},
    };

    /// A daemon on `socket` that answers `drain` with `answer` and `status`
    /// with `turns` running under a drain, and tells `ended` when a
    /// connection that asked to drain closes.
    fn daemon(socket: &std::path::Path, answer: &'static str) -> mpsc::Receiver<String> {
        counting(socket, answer, 0)
    }

    fn counting(
        socket: &std::path::Path,
        answer: &'static str,
        turns: u64,
    ) -> mpsc::Receiver<String> {
        let listener = LocalListener::bind(socket).unwrap();
        let (end, ended) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut stream) = listener.accept() {
                let end = end.clone();
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let Some(Ok(asked)) = lines.next() else {
                        return;
                    };
                    if asked == "status" {
                        let status =
                            format!("{{\"threads\":{{\"turns\":{turns},\"draining\":true}}}}\n");
                        stream.write_all(status.as_bytes()).unwrap();
                        return;
                    }
                    stream.write_all(format!("{answer}\n").as_bytes()).unwrap();
                    for _ in lines.by_ref() {}
                    let _ = end.send(asked);
                });
            }
        });
        ended
    }

    /// `apply --drain` holds the daemon's drain until it lets go, and fails,
    /// restarting nothing, when the daemon cannot drain or is not there.
    #[test]
    fn apply_holds_the_daemons_drain_until_it_lets_go() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("daemon.sock");
        assert!(hold_drain(&socket).is_err(), "no daemon");
        let ended = daemon(&socket, r#"{"draining":true}"#);
        let drain = hold_drain(&socket).expect("the daemon drains");
        assert!(
            ended.recv_timeout(Duration::from_millis(200)).is_err(),
            "the drain holds"
        );
        drop(drain);
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(5)).unwrap(),
            "drain",
            "the drain ends when let go"
        );
        let refusing = root.path().join("old.sock");
        let _ended = daemon(
            &refusing,
            r#"{"error":"unknown control command \"drain\""}"#,
        );
        assert!(hold_drain(&refusing).is_err(), "a daemon too old to drain");
    }

    /// An `apply` asked to drain a daemon it cannot drain fails before it
    /// tells the window to quit or touches the app.
    #[test]
    fn apply_fails_before_taking_over_when_it_cannot_drain() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_owned());
        let build = BuildId::parse("261124-3f9c2a1e").unwrap();
        let refusing = root.path().join("old.sock");
        let _ended = daemon(
            &refusing,
            r#"{"error":"unknown control command \"drain\""}"#,
        );
        for socket in [root.path().join("daemon.sock"), refusing] {
            let mut ready = false;
            let error = apply(
                &paths,
                &System,
                1,
                &build,
                Some(&socket),
                false,
                &mut || ready = true,
            )
            .unwrap_err();
            assert!(!ready, "the window is never told to quit");
            assert!(
                format!("{error:#}").contains("Holding new turns on river-pilot-daemon"),
                "{error:#}"
            );
            assert!(!paths.state().exists(), "the installer state is untouched");
        }
    }

    /// A turn running under the installer's own drain, as on a daemon that
    /// replaced the one the window drained, fails the restart before the
    /// window is told to quit, and lets the drain go.
    #[test]
    fn apply_restarts_nothing_while_a_turn_runs_under_its_drain() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_owned());
        let build = BuildId::parse("261124-3f9c2a1e").unwrap();
        let socket = root.path().join("daemon.sock");
        let ended = counting(&socket, r#"{"draining":true}"#, 2);
        let mut ready = false;
        let error = apply(
            &paths,
            &System,
            1,
            &build,
            Some(&socket),
            false,
            &mut || ready = true,
        )
        .unwrap_err();
        assert!(!ready, "the window is never told to quit");
        assert!(
            format!("{error:#}").contains("2 turns run on river-pilot-daemon"),
            "{error:#}"
        );
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(5)).unwrap(),
            "drain",
            "the drain is let go"
        );
        assert!(!paths.state().exists(), "the installer state is untouched");
    }

    /// `--interrupt` (Restart now) still acquires and holds the daemon's drain
    /// so no new turn starts, without refusing turns already running.
    #[test]
    fn apply_with_interrupt_holds_drain_without_waiting_for_running_turns() {
        let parsed = super::Flags::parse(&[
            "--pid".to_owned(),
            "1".to_owned(),
            "--build".to_owned(),
            "261124-3f9c2a1e".to_owned(),
            "--interrupt".to_owned(),
        ])
        .expect("parses --interrupt");
        assert!(parsed.interrupt);

        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_owned());
        let build = BuildId::parse("261124-3f9c2a1e").unwrap();
        let socket = root.path().join("daemon.sock");
        let ended = counting(&socket, r#"{"draining":true}"#, 2);
        let mut ready = false;
        let error = apply(&paths, &System, 1, &build, Some(&socket), true, &mut || {
            ready = true
        })
        .unwrap_err();
        assert!(!ready);
        let message = format!("{error:#}");
        assert!(
            !message.contains("turns run on river-pilot-daemon"),
            "interrupt skips the running-turn gate: {message}"
        );
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(5)).unwrap(),
            "drain",
            "the drain was acquired and held until apply unwound"
        );
    }

    /// A copy has no agents and no other place to install to, and its path is
    /// always said, never guessed.
    #[test]
    fn a_renamed_copy_is_never_healed_scheduled_or_installed() {
        for command in [
            &["heal"][..],
            &["install"],
            &["disable"],
            &["enable"],
            &["follow", "on"],
            &["status", "--daemon"],
        ] {
            let flags = ["--instance-home", "/profile", "--app", "/copy.app"];
            let args = command.iter().chain(&flags).map(|arg| (*arg).to_owned());
            let error = run(&args.collect::<Vec<_>>()).unwrap_err();
            assert!(
                format!("{error:#}").contains("--instance-home"),
                "{error:#}"
            );
        }
        let without_app = ["status", "--instance-home", "/profile"].map(str::to_owned);
        let error = run(&without_app).unwrap_err();
        assert!(
            format!("{error:#}").contains("--instance-home"),
            "{error:#}"
        );
    }

    /// `supports` answers for what this installer can do and refuses the
    /// rest, touching nothing, so a caller can tell it from an older one.
    #[test]
    fn supports_names_only_what_this_installer_does() {
        let ask =
            |args: &[&str]| run(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
        assert!(ask(&["supports", "follow"]).is_ok());
        assert!(ask(&["supports", "direct-https"]).is_ok());
        assert!(ask(&["supports", "instance-home"]).is_ok());
        assert!(ask(&["supports", "something-else"]).is_err());
        assert!(ask(&["supports"]).is_err());
    }
}
