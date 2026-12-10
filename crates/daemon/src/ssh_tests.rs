//! The installer's ssh: River Pilot's shared options and an upload over a slow
//! link, bounded by how long ssh takes no byte, never by how long it runs.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;

use super::*;

fn has_ssh() -> bool {
    std::process::Command::new("ssh").arg("-V").output().is_ok()
}

fn target(program: PathBuf, destination: &str, ssh_options: Vec<String>) -> Target {
    Target {
        name: "box".into(),
        program,
        destination: destination.into(),
        forward_agent: false,
        ssh_options,
        iroh_proxy: None,
    }
}

/// The `ConnectTimeout` values among `words`.
fn connect_timeouts<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    words
        .into_iter()
        .filter(|word| word.to_ascii_lowercase().starts_with("connecttimeout"))
        .collect()
}

/// The installer's ssh and the ssh rsync runs (`-e`) pass River Pilot's
/// `ConnectTimeout` only to a destination whose ssh configuration sets
/// none; a value in the configuration or in a host's own `ssh_options`
/// applies instead. The stand-in answers `ssh -G` with the real ssh
/// reading a configuration of the test's own.
#[tokio::test]
async fn the_installer_s_ssh_leaves_connect_timeout_to_the_user_s_ssh_configuration() -> Result<()>
{
    if !has_ssh() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config");
    fs_err::write(&config, "Host slow.invalid\n  ConnectTimeout 45\n")?;
    let ssh = dir.path().join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!("#!/bin/sh\nexec ssh -F '{}' \"$@\"\n", config.display()),
    )?;
    let ours = format!(
        "ConnectTimeout={}",
        river_pilot_core::ssh::DEFAULT_CONNECT_TIMEOUT.as_secs()
    );
    let own = vec!["-o".to_owned(), "ConnectTimeout=7".to_owned()];
    for (destination, options, expected) in [
        ("slow.invalid", Vec::new(), Vec::new()),
        ("other.invalid", Vec::new(), vec![ours.as_str()]),
        ("other.invalid", own.clone(), vec!["ConnectTimeout=7"]),
    ] {
        let target = target(ssh.clone(), destination, options);
        let given = ssh_options(&target).await;
        assert_eq!(&given[..3], ["-T", "-o", "BatchMode=yes"], "{given:?}");
        assert_eq!(
            connect_timeouts(given.iter().map(String::as_str)),
            expected,
            "{destination}: {given:?}"
        );
        let command = ssh_command(&target).await?;
        assert_eq!(
            connect_timeouts(command.split_whitespace()),
            expected,
            "{destination}: {command}"
        );
    }
    Ok(())
}

/// rsync's ssh never makes a shared master: `ControlMaster=no` comes first,
/// so it wins over the user's own options, which ssh reads after it.
#[tokio::test]
async fn rsyncs_ssh_uses_a_shared_master_and_never_makes_one() -> Result<()> {
    let ssh = PathBuf::from("ssh");
    let own = vec!["-o".to_owned(), "ControlMaster=auto".to_owned()];
    for options in [Vec::new(), own] {
        let command = ssh_command(&target(ssh.clone(), "other.invalid", options)).await?;
        let words: Vec<&str> = command.split_whitespace().collect();
        assert_eq!(&words[..3], ["ssh", "-o", "ControlMaster=no"], "{command}");
    }
    Ok(())
}

/// A build of `bytes` bytes in `dir`.
fn build(dir: &Path, bytes: usize) -> Result<Build> {
    let content: Vec<u8> = (0..bytes).map(|index| (index * 7 % 251) as u8).collect();
    let path = dir.join("river-pilot-daemon");
    fs_err::write(&path, &content)?;
    Ok(Build {
        platform: "test".into(),
        hash: sha256_hex(&content)[..16].to_owned(),
        size: bytes as u64,
        path,
    })
}

/// The idle bound in these tests: `IDLE` scaled down 120 times.
const IDLE_HERE: Duration = Duration::from_millis(500);

/// A stand-in for ssh that runs the remote script with what it reads from
/// its stdin passed on 32 KiB at a time every 100 ms: a link far slower
/// than the pipe, whose pauses are each shorter than the idle bound.
fn throttled_ssh(dir: &Path) -> Result<PathBuf> {
    throttled(dir, 32 << 10)
}

/// A stand-in for ssh that passes the script `chunk` bytes of its stdin
/// every 100 ms.
fn throttled(dir: &Path, chunk: usize) -> Result<PathBuf> {
    throttled_every(dir, chunk, Duration::from_millis(100))
}

/// A stand-in for ssh that passes the script `chunk` bytes of its stdin
/// every `period`.
fn throttled_every(dir: &Path, chunk: usize, period: Duration) -> Result<PathBuf> {
    stand_in(dir, chunk, period, None)
}

/// A stand-in for ssh that passes the script 4 KiB of its stdin every
/// 100 ms, as `throttled` does, and says what the host has received as it
/// takes each piece: it prints the bytes it has passed on, up to the
/// build's `size`, after each one. What the host takes reaches the daemon
/// with no other process to wait for: the reports the script itself
/// prints come from a second loop, three programs a beat, each of which a
/// loaded machine may run late.
fn reporting(dir: &Path, size: u64) -> Result<PathBuf> {
    stand_in(dir, 4 << 10, Duration::from_millis(100), Some(size))
}

/// A stand-in for ssh that runs the remote script and passes it `chunk`
/// bytes of its stdin every `period`; with `report`, it also prints what
/// it has passed on (`RECEIVED`), up to that many bytes, after each piece.
/// It ends with the script, with its status, as ssh does: one process
/// runs the script and waits for it, and another passes it its input, so
/// a script that fails with its input not all taken, while the daemon
/// still holds its stdin open, ends the upload with the script's own
/// error, never leaving it waiting. A script that ends as its input is
/// being passed to it ends the one passing it, never the stand-in, whose
/// status stays the script's.
fn stand_in(dir: &Path, chunk: usize, period: Duration, report: Option<u64>) -> Result<PathBuf> {
    let path = dir.join(format!(
        "stand-in-ssh-{chunk}-{}-{}",
        period.as_millis(),
        report.map_or_else(|| "quiet".to_owned(), |size| size.to_string())
    ));
    let report = report.map_or_else(String::new, |size| {
        format!(
            "syswrite(STDOUT, \"{RECEIVED} \" . ($taken < {size} ? $taken : {size}) . \"\\n\");"
        )
    });
    river_pilot_harness::fixture::executable(
        &path,
        format!(
            r#"#!/bin/sh
{settings}for last; do :; done
exec perl -e '
use POSIX ();
pipe(my $from, my $to) or die "pipe: $!";
my $script = fork() // die "fork: $!";
if ($script == 0) {{
  close($to);
  open(STDIN, "<&", $from) or die "stdin: $!";
  exec("sh", "-c", $ARGV[0]) or die "sh: $!";
}}
close($from);
my $feeder = fork() // die "fork: $!";
if ($feeder == 0) {{
  $SIG{{PIPE}} = "IGNORE";
  my $taken = 0;
  while (1) {{
    my $got = sysread(STDIN, my $piece, {chunk});
    last unless $got;
    my $at = 0;
    while ($at < $got) {{
      my $put = syswrite($to, $piece, $got - $at, $at);
      POSIX::_exit(0) unless defined $put;
      $at += $put;
    }}
    $taken += $got;
    {report}
    select(undef, undef, undef, {period});
  }}
  POSIX::_exit(0);
}}
close($to);
close(STDIN);
waitpid($script, 0);
my $status = $?;
kill("KILL", $feeder);
waitpid($feeder, 0);
exit(($status & 127) ? 128 + ($status & 127) : $status >> 8);
' "$last"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            period = period.as_secs_f32(),
        ),
    )?;
    Ok(path)
}

/// A stand-in ends with its script, as ssh does, whatever is left of its
/// input: an upload whose script fails after it took the whole build,
/// while the daemon waits to be asked whether to put it in place, fails
/// with the script's error, through a stand-in that reports what it takes
/// and through one that does not.
#[tokio::test]
async fn an_upload_through_a_stand_in_fails_with_its_script() -> Result<()> {
    for report in [true, false] {
        let dir = tempfile::tempdir()?;
        let mut build = build(dir.path(), 16 << 10)?;
        // The build the host checks is not the one named: its script fails
        // once it has it all, before it asks for the answer.
        build.hash = "0".repeat(16);
        let ssh = if report {
            reporting(dir.path(), build.size)?
        } else {
            throttled(dir.path(), 4 << 10)?
        };
        // The test's own bound on what it waits for, never a limit of the code.
        let error = tokio::time::timeout(
            Duration::from_secs(20),
            upload_within(
                &target(ssh, "box", Vec::new()),
                &build,
                &dir.path().join("remote").display().to_string(),
                "daemon",
                "755",
                IDLE_HERE,
                &|| true,
                &|_| {},
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("report {report}: the upload outlived its failed script"))?
        .expect_err("a build the host finds corrupted fails");
        let error = format!("{error:#}");
        assert!(
            error.contains("the remote rejected the upload (exit status: 1)")
                && error.contains("upload corrupted"),
            "report {report}: {error}"
        );
    }
    Ok(())
}

/// A script that ends before it takes its input ends the stand-in with its
/// own status, never the stand-in's write into the pipe it left: the
/// upload fails with the script's error.
#[tokio::test]
async fn an_upload_whose_script_ends_before_its_input_fails_with_its_status() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 256 << 10)?;
    // The script cannot make its folder under a file.
    let root = dir.path().join("file");
    fs_err::write(&root, "")?;
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        upload_within(
            &target(reporting(dir.path(), build.size)?, "box", Vec::new()),
            &build,
            &root.display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &|_| {},
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the upload outlived its failed script"))?
    .expect_err("a script that cannot make its folder fails");
    let error = format!("{error:#}");
    assert!(
        error.contains("the remote rejected the upload (exit status: 1)")
            && error.contains("mkdir"),
        "{error}"
    );
    Ok(())
}

/// Once ssh has taken the last byte, an upload whose host still takes what
/// ssh holds for longer than the idle bound finishes: the host's reports of
/// what it received are its progress then. Here the pipe to the script
/// holds 64 KiB, which the host takes at 40 KiB/s, saying so as it takes
/// each 4 KiB (`reporting`). The script's own reports are tested at the
/// cadence they keep (`the_upload_script_s_own_reports_keep_an_upload_moving`).
#[tokio::test]
async fn an_upload_the_host_still_takes_after_ssh_holds_all_of_it_finishes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 128 << 10)?;
    let remote = dir.path().join("remote");
    let target = target(reporting(dir.path(), build.size)?, "box", Vec::new());
    let sent = upload_within(
        &target,
        &build,
        &remote.display().to_string(),
        "daemon",
        "755",
        IDLE_HERE,
        &|| true,
        &|_| {},
    )
    .await?;
    assert_eq!(sent, build.size);
    assert_eq!(
        fs_err::read(
            remote
                .join("daemon")
                .join(&build.hash)
                .join("river-pilot-daemon")
        )?,
        fs_err::read(&build.path)?
    );
    Ok(())
}

/// The upload script's own reports of what the host received keep an
/// upload moving once ssh holds every byte: here they are its only
/// progress. The bound is 4 s, so the script reports each second, as it
/// does under the 60 s bound of a real upload, where a scaled-down bound
/// would have it report each eighth of a second, three programs each time,
/// which a loaded machine may run late. The 60 KiB build fits in the pipe
/// to ssh, so ssh holds all of it at once, and the host takes it 4 KiB at
/// a time every 300 ms, longer than the bound in all.
#[tokio::test]
async fn the_upload_script_s_own_reports_keep_an_upload_moving() -> Result<()> {
    let idle = Duration::from_secs(4);
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 60 << 10)?;
    let remote = dir.path().join("remote");
    let target = target(
        throttled_every(dir.path(), 4 << 10, Duration::from_millis(300))?,
        "box",
        Vec::new(),
    );
    let held = Mutex::new(None);
    let sent = upload_within(
        &target,
        &build,
        &remote.display().to_string(),
        "daemon",
        "755",
        idle,
        &|| true,
        &|progress| {
            if let Progress::Uploading { sent, total } = progress
                && sent == total
            {
                held.lock().get_or_insert_with(Instant::now);
            }
        },
    )
    .await?;
    let after = held
        .lock()
        .context("ssh never held the whole build")?
        .elapsed();
    assert_eq!(sent, build.size);
    assert!(
        after > idle,
        "the host took the build in {after:?} after ssh held it, within the {idle:?} bound: the script's reports were never needed"
    );
    assert_eq!(
        fs_err::read(
            remote
                .join("daemon")
                .join(&build.hash)
                .join("river-pilot-daemon")
        )?,
        fs_err::read(&build.path)?
    );
    Ok(())
}

/// Set in the copy of this test binary a paused-upload test runs
/// (`run_paused`): the folder its upload goes to.
const PAUSED: &str = "RIVER_PILOT_DAEMON_TEST_UPLOAD_PAUSED";

/// Runs this binary's test `name` again as a process of its own, with
/// `dir` for its upload, and requires that it uploaded (`uploaded`): a
/// test the name no longer matches runs nothing, and would pass.
fn run_paused(name: &str, dir: &Path) -> Result<()> {
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", name, "--nocapture"])
        .env(PAUSED, dir)
        .stdin(std::process::Stdio::null())
        .output()?;
    anyhow::ensure!(
        output.status.success() && dir.join("uploaded").exists(),
        "the paused upload failed ({}):\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// In the copy `run_paused` runs: once ssh holds every byte of the
/// upload, this process is stopped (SIGSTOP) for 800 ms, past the 500 ms
/// bound, and let go, by a helper started then; nothing else of this test
/// binary stops with it.
fn pause_on_the_last_byte(total: u64) -> impl Fn(Progress) + Send + Sync {
    let paused = std::sync::atomic::AtomicBool::new(false);
    move |progress| {
        if let Progress::Uploading { sent, .. } = progress
            && sent == total
            && !paused.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let pid = std::process::id();
            let _ = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("kill -STOP {pid}; sleep 0.8; kill -CONT {pid}"))
                .stdin(std::process::Stdio::null())
                .spawn();
        }
    }
}

/// A daemon stopped and let go, or not run, for longer than the idle
/// bound wakes with the bound past and the host's reports of what it
/// received still unread: it reads them before it looks at the bound, and
/// an upload the host kept taking meanwhile finishes.
#[tokio::test]
async fn an_upload_whose_daemon_was_not_scheduled_past_the_bound_reads_its_progress_first()
-> Result<()> {
    if let Some(dir) = std::env::var_os(PAUSED) {
        let dir = PathBuf::from(dir);
        let build = build(&dir, 128 << 10)?;
        let remote = dir.join("remote");
        // The host takes the 64 KiB ssh still holds at 40 KiB/s, saying so
        // as it takes each 4 KiB.
        let target = target(reporting(&dir, build.size)?, "box", Vec::new());
        let sent = upload_within(
            &target,
            &build,
            &remote.display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &pause_on_the_last_byte(build.size),
        )
        .await?;
        assert_eq!(sent, build.size);
        fs_err::write(dir.join("uploaded"), "")?;
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    run_paused(
        "ssh::tests::an_upload_whose_daemon_was_not_scheduled_past_the_bound_reads_its_progress_first",
        dir.path(),
    )
}

/// The same, where all the host says while the daemon is stopped is that
/// it has the whole build (`RECEIVED_ALL`) and checked it, with no count
/// past the last one the daemon read: the upload finishes.
#[tokio::test]
async fn a_daemon_paused_past_the_bound_reads_that_the_host_has_it_all() -> Result<()> {
    if let Some(dir) = std::env::var_os(PAUSED) {
        let dir = PathBuf::from(dir);
        let build = build(&dir, 19)?;
        // A host that says it has the whole build as it takes it, and 200 ms
        // on, while this process is stopped from its last write for 800 ms
        // (past the 500 ms bound), that it has it all and checked it. The
        // daemon, stopped as it works, wakes with its timer due before it
        // learns that line is there.
        let ssh = dir.join("all-at-once-ssh");
        river_pilot_harness::fixture::executable(
            &ssh,
            format!(
                "#!/bin/sh\n{settings}printf '\\n%s\\n' {ready}\necho '{received} {size}'\nhead -c {size} >/dev/null\nsleep 0.2\necho {received_all}\necho {verified}\nread -r answer\n[ \"$answer\" = {rename} ]\n",
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                ready = river_pilot_core::ssh::READY,
                size = build.size,
                received = RECEIVED,
                received_all = RECEIVED_ALL,
                verified = VERIFIED,
                rename = RENAME,
            ),
        )?;
        let sent = upload_within(
            &target(ssh, "box", Vec::new()),
            &build,
            &dir.join("remote").display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &pause_on_the_last_byte(build.size),
        )
        .await?;
        assert_eq!(sent, build.size);
        fs_err::write(dir.join("uploaded"), "")?;
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    run_paused(
        "ssh::tests::a_daemon_paused_past_the_bound_reads_that_the_host_has_it_all",
        dir.path(),
    )
}

/// A host that takes nothing but writes without end still has its upload
/// given up on as stalled: the reader, polled first, never keeps the
/// bound from being looked at.
#[tokio::test]
async fn an_upload_to_a_host_that_only_writes_still_stalls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 1 << 20)?;
    let ssh = dir.path().join("chatty-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{settings}printf '\\n%s\\n' {ready}\nexec yes chatter\n",
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            ready = river_pilot_core::ssh::READY,
        ),
    )?;
    // The test's own bound on what it waits for, never a limit of the code.
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        upload_within(
            &target(ssh, "box", Vec::new()),
            &build,
            &dir.path().join("remote").display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &|_| {},
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("an upload to a host that only writes never stalled"))?
    .expect_err("a host that takes nothing stalls the upload");
    assert!(
        format!("{error:#}").contains("made no progress"),
        "{error:#}"
    );
    Ok(())
}

/// An upload that takes many times the idle bound in all, but never goes
/// that long without ssh taking a byte, finishes in place.
#[tokio::test]
async fn a_slow_upload_that_keeps_moving_finishes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 1 << 20)?;
    let remote = dir.path().join("remote");
    let target = target(throttled_ssh(dir.path())?, "box", Vec::new());
    let started = Instant::now();
    let sent = upload_within(
        &target,
        &build,
        &remote.display().to_string(),
        "daemon",
        "755",
        IDLE_HERE,
        &|| true,
        &|_| {},
    )
    .await?;
    let took = started.elapsed();
    assert_eq!(sent, build.size);
    assert!(
        took > IDLE_HERE * 4,
        "the upload took long enough to show a total bound would cut it: {took:?}"
    );
    assert_eq!(
        fs_err::read(
            remote
                .join("daemon")
                .join(&build.hash)
                .join("river-pilot-daemon")
        )?,
        fs_err::read(&build.path)?
    );
    Ok(())
}

/// A stand-in for ssh whose script starts and then takes 64 KiB and
/// nothing more, holding the connection open.
fn stalled_ssh(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("stalled-ssh");
    river_pilot_harness::fixture::executable(
        &path,
        format!(
            "#!/bin/sh\n{settings}printf '%s\\n' {ready}\nhead -c 65536 >/dev/null\nexec sleep 60\n",
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            ready = river_pilot_core::ssh::READY,
        ),
    )?;
    Ok(path)
}

/// An upload ssh stops taking is given up on once it has taken nothing for
/// the idle bound, and the error says so.
#[tokio::test]
async fn an_upload_ssh_stops_taking_fails_after_the_idle_bound() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 1 << 20)?;
    let target = target(stalled_ssh(dir.path())?, "box", Vec::new());
    let started = Instant::now();
    let error = upload_within(
        &target,
        &build,
        &dir.path().join("remote").display().to_string(),
        "daemon",
        "755",
        IDLE_HERE,
        &|| true,
        &|_| {},
    )
    .await
    .expect_err("a stalled upload fails");
    let took = started.elapsed();
    assert!(
        format!("{error:#}").contains("made no progress for 500ms"),
        "{error:#}"
    );
    assert!(took >= IDLE_HERE, "{took:?}");
    assert!(took < IDLE_HERE + Duration::from_secs(5), "{took:?}");
    Ok(())
}

/// The idle bound starts once the script runs: an ssh whose setup takes
/// longer than it still uploads. The build is larger than a pipe holds, so
/// bytes written before the script runs would wait out the setup.
#[tokio::test]
async fn an_upload_over_an_ssh_slower_to_set_up_than_the_idle_bound_finishes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 1 << 20)?;
    let remote = dir.path().join("remote");
    let ssh = dir.path().join("slow-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{}sleep {}\nfor last; do :; done\nexec sh -c \"$last\"\n",
            river_pilot_harness::fixture::SSH_SETTINGS,
            (IDLE_HERE * 4).as_secs_f32()
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let sent = upload_within(
        &target,
        &build,
        &remote.display().to_string(),
        "daemon",
        "755",
        IDLE_HERE,
        &|| true,
        &|_| {},
    )
    .await?;
    assert_eq!(sent, build.size);
    Ok(())
}

/// What a login file prints before the script runs, a line it leaves open
/// included, never hides `READY`: the upload starts and finishes.
#[tokio::test]
async fn an_upload_past_login_output_that_leaves_a_line_open_finishes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 64 << 10)?;
    let remote = dir.path().join("remote");
    let ssh = dir.path().join("chatty-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{}printf 'Welcome!'\nfor last; do :; done\nexec sh -c \"$last\"\n",
            river_pilot_harness::fixture::SSH_SETTINGS
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let sent = tokio::time::timeout(
        Duration::from_secs(30),
        upload_within(
            &target,
            &build,
            &remote.display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &|_| {},
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the upload never started past the login output"))??;
    assert_eq!(sent, build.size);
    Ok(())
}

/// An upload whose host stops taking it once ssh holds all of it, so no
/// write is left to wait on, still fails after the idle bound: the host's
/// own reports of what it received stop growing.
#[tokio::test]
async fn an_upload_the_host_stops_taking_after_the_last_byte_fails_after_the_idle_bound()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 19)?;
    let ssh = dir.path().join("swallowing-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{settings}printf '\\n%s\\n' {ready}\ncat >/dev/null\nexec sleep 60\n",
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            ready = river_pilot_core::ssh::READY,
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        upload_within(
            &target,
            &build,
            &dir.path().join("remote").display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| true,
            &|_| {},
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("an upload the host stopped taking never failed"))?
    .expect_err("a stalled upload fails");
    assert!(
        format!("{error:#}").contains("made no progress for 500ms, after 19 of 19 bytes"),
        "{error:#}"
    );
    assert!(started.elapsed() >= IDLE_HERE, "{:?}", started.elapsed());
    Ok(())
}

/// An upload stopped part-way, as Settings' Cancel stops an install while
/// it uploads, returns at once and kills its ssh, and leaves nothing in
/// place on the host: its partial file goes with the script.
#[tokio::test]
async fn an_upload_stopped_part_way_kills_its_ssh_and_leaves_nothing_in_place() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 1 << 20)?;
    let remote = dir.path().join("remote");
    let installed = remote.join("daemon").join(&build.hash);
    let ssh = dir.path().join("slow-ssh");
    // The script runs as sshd runs it: a child of ssh's end, reading and
    // writing the connection, so it sees it close when ssh goes.
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            r#"#!/bin/sh
{settings}echo $$ > '{pid}'
for last; do :; done
chunk='{chunk}'
while :; do
  dd bs=4096 count=1 2>/dev/null > "$chunk"
  [ -s "$chunk" ] || break
  cat "$chunk"
  sleep 0.1
done | sh -c "$last"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            pid = dir.path().join("ssh-pid").display(),
            chunk = dir.path().join("chunk").display(),
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let uploading = {
        let (target, build, root) = (target.clone(), build.clone(), remote.display().to_string());
        tokio::spawn(async move {
            upload_within(
                &target,
                &build,
                &root,
                "daemon",
                "755",
                IDLE,
                &|| true,
                &|_| {},
            )
            .await
        })
    };
    // Under way: the host's partial file exists.
    let partial = |dir: &Path| -> bool {
        fs_err::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with(".upload."))
        })
    };
    let started = Instant::now();
    while !partial(&installed) {
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(20),
            "the upload never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid: i32 = fs_err::read_to_string(dir.path().join("ssh-pid"))?
        .trim()
        .parse()?;
    uploading.abort();
    let stopped = tokio::time::timeout(Duration::from_secs(5), uploading)
        .await
        .map_err(|_| anyhow::anyhow!("the stopped upload never returned"))?;
    assert!(stopped.is_err_and(|error| error.is_cancelled()));
    let started = Instant::now();
    loop {
        let state = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()?;
        let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
        if state.is_empty() || state.starts_with('Z') {
            break;
        }
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(5),
            "ssh {pid} still runs ({state})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let started = Instant::now();
    while partial(&installed) {
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(10),
            "the host kept the stopped upload's partial file"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!installed.join("river-pilot-daemon").exists());
    Ok(())
}

/// Once the host has the whole build, its own checks take what they take:
/// one that checks for longer than the idle bound still finishes.
#[tokio::test]
async fn an_upload_the_host_checks_for_longer_than_the_idle_bound_finishes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 19)?;
    let ssh = dir.path().join("checking-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{settings}printf '\\n%s\\n' {ready}\nhead -c 19 >/dev/null\necho {received}\nsleep {checks}\necho {verified}\nread -r answer\n",
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            ready = river_pilot_core::ssh::READY,
            received = RECEIVED_ALL,
            verified = VERIFIED,
            checks = (IDLE_HERE * 4).as_secs_f32(),
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let started = Instant::now();
    let sent = upload_within(
        &target,
        &build,
        &dir.path().join("remote").display().to_string(),
        "daemon",
        "755",
        IDLE_HERE,
        &|| true,
        &|_| {},
    )
    .await?;
    assert_eq!(sent, build.size);
    assert!(
        started.elapsed() >= IDLE_HERE * 4,
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

/// An upload whose end loses to a stop, the host having the whole build
/// and checked it, never puts it in place: it fails as canceled, its ssh
/// ends, and the host drops its partial file.
#[tokio::test]
async fn an_upload_whose_end_loses_to_a_stop_puts_nothing_in_place() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build = build(dir.path(), 64 << 10)?;
    let remote = dir.path().join("remote");
    let installed = remote.join("daemon").join(&build.hash);
    let ssh = dir.path().join("pid-ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{}echo $$ > '{}'\nfor last; do :; done\nsh -c \"$last\"\n",
            river_pilot_harness::fixture::SSH_SETTINGS,
            dir.path().join("ssh-pid").display()
        ),
    )?;
    let target = target(ssh, "box", Vec::new());
    let asked = std::sync::atomic::AtomicBool::new(false);
    let error = tokio::time::timeout(
        Duration::from_secs(30),
        upload_within(
            &target,
            &build,
            &remote.display().to_string(),
            "daemon",
            "755",
            IDLE_HERE,
            &|| {
                asked.store(true, std::sync::atomic::Ordering::SeqCst);
                false
            },
            &|_| {},
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("an upload whose end lost never returned"))?
    .expect_err("an upload whose end lost fails");
    assert!(asked.load(std::sync::atomic::Ordering::SeqCst));
    assert!(format!("{error:#}").contains("was canceled"), "{error:#}");
    assert!(!installed.join("river-pilot-daemon").exists());
    let started = Instant::now();
    while fs_err::read_dir(&installed)?.flatten().next().is_some() {
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(10),
            "the host kept the canceled upload's partial file"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid: i32 = fs_err::read_to_string(dir.path().join("ssh-pid"))?
        .trim()
        .parse()?;
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()?;
    let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
    assert!(
        state.is_empty() || state.starts_with('Z'),
        "ssh {pid} still runs ({state})"
    );
    Ok(())
}

#[tokio::test]
async fn ssh_and_rsync_ssh_command_terminate_options_before_destination() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let argv = dir.path().join("argv");
    let ssh_bin = dir.path().join("record-ssh");
    river_pilot_harness::fixture::executable(
        &ssh_bin,
        format!(
            "#!/bin/sh\n{}printf '%s\\n' \"$@\" > '{}'\n",
            river_pilot_harness::fixture::SSH_SETTINGS,
            argv.display()
        ),
    )?;
    let target_host = target(ssh_bin.clone(), "team@team-box", Vec::new());
    let mut child = ssh(&target_host, "true").await?;
    assert!(child.wait().await?.success());
    let recorded: Vec<String> = fs_err::read_to_string(&argv)?
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(recorded.len() >= 3, "{recorded:?}");
    assert_eq!(recorded[recorded.len() - 3], "--", "{recorded:?}");
    assert_eq!(
        recorded[recorded.len() - 2],
        "team@team-box",
        "{recorded:?}"
    );

    let plain = ssh_command(&target(PathBuf::from("ssh"), "other.invalid", Vec::new())).await?;
    let plain_words: Vec<&str> = plain.split_whitespace().collect();
    assert_eq!(plain_words.last().copied(), Some("--"), "{plain}");

    let with_user = ssh_command(&target(
        PathBuf::from("ssh"),
        "alice@other.invalid",
        Vec::new(),
    ))
    .await?;
    let user_words: Vec<&str> = with_user.split_whitespace().collect();
    assert_eq!(
        &user_words[user_words.len() - 3..],
        ["-l", "alice", "--"],
        "{with_user}"
    );

    for bad in [
        "-oProxyCommand=evil",
        "alice@-oProxyCommand=evil",
        "-alice@other.invalid",
        "@other.invalid",
        "alice@",
        "other:invalid",
        "other\"invalid",
        "other'invalid",
        "al:ice@other.invalid",
    ] {
        assert!(
            ssh_command(&target(PathBuf::from("ssh"), bad, Vec::new()))
                .await
                .is_err(),
            "{bad:?} must be rejected"
        );
    }
    Ok(())
}

#[tokio::test]
async fn target_with_iroh_proxy_adds_proxy_options_for_ssh_and_temp_config_for_rsync() -> Result<()>
{
    let proxy = river_pilot_core::link::IrohProxy {
        endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
        command: "'/usr/local/bin/river-pilot-daemon' iroh-proxy --endpoint '0123' --host 'box'"
            .into(),
        fallback_ssh: true,
    };
    let mut t = target(
        PathBuf::from("/nonexistent/ssh"),
        "box",
        vec![
            "-F".into(),
            "/tmp/custom-ssh-config".into(),
            "-o".into(),
            "ProxyJump=bastion".into(),
            "-o".into(),
            "ProxyCommand=evil-proxy".into(),
            "-J".into(),
            "jump-host".into(),
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
        ],
    );
    t.iroh_proxy = Some(proxy.clone());

    // First-option-wins: `-o ProxyCommand=... -o ProxyJump=none` MUST precede
    // user `-o ProxyJump=bastion` from `target.ssh_options`.
    let exec_opts = ssh_options_for_exec(&t).await;
    let proxy_idx = exec_opts
        .windows(2)
        .position(|pair| pair[0] == "-o" && pair[1] == format!("ProxyCommand={}", proxy.command))
        .expect("missing ProxyCommand");
    let jump_none_idx = exec_opts
        .windows(2)
        .position(|pair| pair[0] == "-o" && pair[1] == "ProxyJump=none")
        .expect("missing ProxyJump=none");
    let user_jump_idx = exec_opts
        .windows(2)
        .position(|pair| pair[0] == "-o" && pair[1] == "ProxyJump=bastion")
        .expect("missing user option");
    assert!(
        proxy_idx < user_jump_idx && jump_none_idx < user_jump_idx,
        "Iroh proxy options must precede target.ssh_options: {exec_opts:?}"
    );

    let direct_opts = ssh_options_for_exec(&t.without_iroh()).await;
    assert!(
        !direct_opts
            .iter()
            .any(|arg| arg == &format!("ProxyCommand={}", proxy.command) || arg == "ProxyJump=none"),
        "without_iroh must omit Iroh proxy options: {direct_opts:?}"
    );

    // TempIrohSshConfig must reject newlines / control characters in command.
    let bad_proxy = river_pilot_core::link::IrohProxy {
        command: "good\nLocalCommand evil".into(),
        ..proxy.clone()
    };
    assert!(TempIrohSshConfig::create(&bad_proxy, None).is_err());

    // TempIrohSshConfig folds the winning user `-F` file cleanly and passes ControlPath=none.
    let (user_config, _) = split_user_ssh_configs(&t.ssh_options);
    assert_eq!(user_config.as_deref(), Some("/tmp/custom-ssh-config"));
    let cfg = TempIrohSshConfig::create(&proxy, user_config.as_deref())?;
    let cfg_path = cfg.path.clone();
    let contents = fs_err::read_to_string(&cfg_path)?;
    assert!(contents.contains(&format!("ProxyCommand {}", proxy.command)));
    assert!(contents.contains("ProxyJump none"));
    assert!(contents.contains("ControlPath none"));
    assert!(
        contents.contains("Include \"/tmp/custom-ssh-config\""),
        "user -F config must be folded via Include: {contents}"
    );

    // Last `-F` wins (matching OpenSSH), and relative `-F ./ssh-config` resolves
    // against `std::env::current_dir()` so `Include` does not look under `~/.ssh`.
    let multi_opts = vec![
        "-F".into(),
        "/tmp/first-ignored.conf".into(),
        "-F./relative-ssh-config".into(),
        "-o".into(),
        "BatchMode=yes".into(),
    ];
    let (winning_cfg, remaining) = split_user_ssh_configs(&multi_opts);
    assert_eq!(winning_cfg.as_deref(), Some("./relative-ssh-config"));
    assert_eq!(remaining, vec!["-o", "BatchMode=yes"]);
    let rel_cfg = TempIrohSshConfig::create(&proxy, winning_cfg.as_deref())?;
    let rel_contents = fs_err::read_to_string(&rel_cfg.path)?;
    let expected_abs = std::env::current_dir()?.join("./relative-ssh-config");
    assert!(
        rel_contents.contains(&format!("Include \"{}\"", expected_abs.display())),
        "relative -F must resolve against current_dir(): {rel_contents}"
    );
    assert!(
        !rel_contents.contains("first-ignored.conf"),
        "earlier -F must be ignored (last -F wins): {rel_contents}"
    );

    // `-F none` (case-insensitive) disables reading any user/system ssh config file.
    for none_val in ["none", "NONE", "None"] {
        let none_cfg = TempIrohSshConfig::create(&proxy, Some(none_val))?;
        let none_contents = fs_err::read_to_string(&none_cfg.path)?;
        assert!(
            !none_contents.contains("Include "),
            "-F {none_val} must omit all Include directives: {none_contents}"
        );
    }
    // Reject empty `-F ""` and paths ending in `\` (escaping the closing quote).
    assert!(TempIrohSshConfig::create(&proxy, Some("")).is_err());
    assert!(TempIrohSshConfig::create(&proxy, Some("/tmp/bad\\")).is_err());

    let rsync_cmd = ssh_command_with(&t, Some(&cfg_path)).await?;
    assert!(
        rsync_cmd.contains("-o ControlPath=none"),
        "iroh rsync must disable ControlPath: {rsync_cmd}"
    );
    assert!(
        !rsync_cmd.contains("ProxyJump=none"),
        "CLI -o ProxyJump=none must not be emitted because OpenSSH CLI ProxyJump=none suppresses -F ProxyCommand: {rsync_cmd}"
    );
    assert!(
        rsync_cmd.contains(&format!("-F {}", cfg_path.display())),
        "{rsync_cmd}"
    );
    assert!(
        !rsync_cmd.contains("-F /tmp/custom-ssh-config"),
        "user -F must be stripped so last-F-wins never overrides TempIrohSshConfig: {rsync_cmd}"
    );
    assert!(
        !rsync_cmd.contains("ProxyJump=bastion")
            && !rsync_cmd.contains("ProxyCommand=evil-proxy")
            && !rsync_cmd.contains("jump-host"),
        "CLI proxy overrides in target.ssh_options must be stripped for iroh rsync: {rsync_cmd}"
    );
    assert!(
        rsync_cmd.contains("StrictHostKeyChecking=yes"),
        "non-proxy user options must be preserved for iroh rsync: {rsync_cmd}"
    );
    drop(cfg);
    assert!(
        !cfg_path.exists(),
        "TempIrohSshConfig must delete temp file on drop"
    );

    // End-to-end real OpenSSH `-G` resolution: verify `ssh_command_with` +
    // `TempIrohSshConfig` resolves `proxycommand` to our exact Iroh proxy
    // command (NOT `none`, NOT `/bin/false`, NOT `bastion`) while preserving
    // non-proxy settings (`HostName`, `User`) from the user's `-F` config.
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let dir = tempfile::tempdir()?;
        let user_cfg_path = dir.path().join("user-ssh.conf");
        fs_err::write(
            &user_cfg_path,
            "Host box\n  HostName 127.0.0.1\n  User alice\n  ControlPath /tmp/stale-ctrl\n  ProxyJump bastion\n  ProxyCommand /bin/false\n",
        )?;
        let mut real_target = target(
            PathBuf::from("ssh"),
            "box",
            vec![
                "-F".into(),
                user_cfg_path.to_string_lossy().into_owned(),
                "-J".into(),
                "cli-jump".into(),
                "-o".into(),
                "ProxyCommand=/bin/true".into(),
            ],
        );
        real_target.iroh_proxy = Some(proxy.clone());
        let (winning, _) = split_user_ssh_configs(&real_target.ssh_options);
        let temp_cfg = TempIrohSshConfig::create(&proxy, winning.as_deref())?;
        let rsync_e = ssh_command_with(&real_target, Some(&temp_cfg.path)).await?;
        let mut words: Vec<&str> = rsync_e.split_whitespace().collect();
        let program = words.remove(0);
        // Strip trailing `--` so `-G box` can be passed to OpenSSH.
        assert_eq!(words.pop(), Some("--"), "{rsync_e}");
        let resolved = std::process::Command::new(program)
            .args(&words)
            .args(["-G", "--", "box"])
            .output()?;
        assert!(
            resolved.status.success(),
            "ssh -G failed: {}",
            String::from_utf8_lossy(&resolved.stderr)
        );
        let stdout = String::from_utf8_lossy(&resolved.stdout);
        let proxy_line = stdout
            .lines()
            .find(|line| line.starts_with("proxycommand "))
            .unwrap_or("");
        assert_eq!(
            proxy_line,
            format!("proxycommand {}", proxy.command),
            "OpenSSH must resolve proxycommand to our exact Iroh proxy command, not none/bastion/false:\n{stdout}"
        );
        assert!(
            stdout.lines().any(|line| line == "hostname 127.0.0.1"),
            "user -F HostName must still be included:\n{stdout}"
        );
        assert!(
            stdout.lines().any(|line| line == "user alice"),
            "user -F User must still be included:\n{stdout}"
        );
        assert!(
            stdout.lines().any(|line| line == "controlmaster false")
                && !stdout.lines().any(|line| line.starts_with("controlpath ")),
            "ControlMaster must be false and ControlPath unset (none) despite user config:\n{stdout}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn upload_within_falls_back_to_direct_ssh_when_iroh_fails_before_ready() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log = dir.path().join("upload-calls.log");
    let build_file = dir.path().join("river-pilot-daemon");
    fs_err::write(&build_file, b"binary-payload")?;
    let build = Build {
        platform: "linux-x86_64".into(),
        path: build_file,
        hash: "deadbeef".into(),
        size: 14,
    };
    let fake_ssh = dir.path().join("fake-upload-ssh");
    river_pilot_harness::fixture::executable(
        &fake_ssh,
        format!(
            r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  echo "iroh" >> '{log}'
  echo "iroh-proxy: connection failed" >&2
  exit 255
fi
echo "direct" >> '{log}'
printf '\nRIVER_PILOT_READY\n'
dd bs=1 count=14 of=/dev/null 2>/dev/null
printf 'RIVER_PILOT_RECEIVED_ALL\n'
printf 'RIVER_PILOT_VERIFIED\n'
IFS= read -r ans || true
[ "$ans" = "rename" ]
"#,
            log = log.display(),
        ),
    )?;
    let mut t = target(fake_ssh, "box", Vec::new());
    t.iroh_proxy = Some(river_pilot_core::link::IrohProxy {
        endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
        command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
        fallback_ssh: true,
    });
    let uploaded = upload_within(
        &t,
        &build,
        "/tmp/root",
        "daemon",
        "0755",
        Duration::from_secs(10),
        &|| true,
        &|_| {},
    )
    .await?;
    assert_eq!(uploaded, 14);
    let calls = fs_err::read_to_string(&log)?;
    assert_eq!(calls.lines().collect::<Vec<_>>(), vec!["iroh", "direct"]);
    Ok(())
}

#[tokio::test]
async fn upload_within_and_rsync_never_fall_back_on_ssh_host_key_or_auth_errors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let build_file = dir.path().join("river-pilot-daemon");
    fs_err::write(&build_file, b"binary-payload")?;
    let build = Build {
        platform: "linux-x86_64".into(),
        path: build_file.clone(),
        hash: "deadbeef".into(),
        size: 14,
    };

    let verbose_host_key = format!(
        "Host key verification failed.\n{}",
        "debug3: verbose ssh diagnostic trailing noise line\n".repeat(120)
    );
    for (label, stderr_msg, expect_in_tail) in [
        (
            "host-key",
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.",
            true,
        ),
        ("auth", "Permission denied (publickey).", true),
        ("verbose-host-key", verbose_host_key.as_str(), false),
    ] {
        // 1. `upload_within` must fail immediately without falling back to direct SSH.
        let upload_log = dir.path().join(format!("upload-{label}.log"));
        let fake_upload_ssh = dir.path().join(format!("fake-upload-ssh-{label}"));
        river_pilot_harness::fixture::executable(
            &fake_upload_ssh,
            format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "-G" ]; then exit 1; fi
done
has_proxy=0
for arg in "$@"; do
  case "$arg" in ProxyCommand=*) has_proxy=1 ;; esac
done
if [ "$has_proxy" = "1" ]; then echo "iroh" >> '{log}'; else echo "direct" >> '{log}'; fi
cat >&2 <<'EOF'
{stderr_msg}
EOF
exit 255
"#,
                log = upload_log.display(),
            ),
        )?;
        let mut t = target(fake_upload_ssh, "box", Vec::new());
        t.iroh_proxy = Some(river_pilot_core::link::IrohProxy {
            endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
            fallback_ssh: true,
        });
        let err = upload_within(
            &t,
            &build,
            "/tmp/root",
            "daemon",
            "0755",
            Duration::from_secs(10),
            &|| true,
            &|_| {},
        )
        .await
        .expect_err("upload_within must fail on SSH auth/host-key error");
        let err_text = format!("{err:#}");
        if expect_in_tail {
            assert!(
                river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&err_text),
                "{label}: expected auth/host-key error in {err_text}"
            );
        }
        let calls = fs_err::read_to_string(&upload_log)?;
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            vec!["iroh"],
            "{label}: upload_within must NEVER fall back to direct SSH: {calls:?}"
        );

        // 2. `rsync` must also fail immediately without falling back to direct SSH
        //    (even when rsync appends its own trailing `rsync error:` line after ssh's).
        if std::process::Command::new("rsync")
            .arg("--version")
            .output()
            .is_ok()
        {
            let rsync_log = dir.path().join(format!("rsync-{label}.log"));
            let fake_rsync_ssh = dir.path().join(format!("fake-rsync-ssh-{label}"));
            river_pilot_harness::fixture::executable(
                &fake_rsync_ssh,
                format!(
                    r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "-G" ]; then exit 1; fi
done
has_iroh=0
for arg in "$@"; do
  case "$arg" in *river-pilot-iroh-ssh-*) has_iroh=1 ;; esac
done
if [ "$has_iroh" = "1" ]; then echo "iroh" >> '{log}'; else echo "direct" >> '{log}'; fi
cat >&2 <<'EOF'
{stderr_msg}
EOF
exit 255
"#,
                    log = rsync_log.display(),
                ),
            )?;
            let mut rt = target(fake_rsync_ssh, "box", Vec::new());
            rt.iroh_proxy = Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            });
            let err = rsync(
                &rt,
                Direction::Upload,
                &build_file,
                "/tmp/remote-payload",
                14,
                Duration::from_secs(10),
                &|_| {},
            )
            .await
            .expect_err("rsync must fail on SSH auth/host-key error");
            let err_text = format!("{err:#}");
            if expect_in_tail {
                assert!(
                    river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&err_text),
                    "{label}: expected auth/host-key error in {err_text}"
                );
            }
            let calls = fs_err::read_to_string(&rsync_log)?;
            assert_eq!(
                calls.lines().collect::<Vec<_>>(),
                vec!["iroh"],
                "{label}: rsync must NEVER fall back to direct SSH: {calls:?}"
            );
        }
    }
    Ok(())
}

/// Deterministic regression test: when `wait` resolves in `tokio::select!`
/// before `stdout` has yielded its buffered `--progress` bytes (and even while
/// `stderr` is still open or also unread), `read_rsync_streams` must drain
/// `stdout` (including an unterminated final progress line at EOF) and `stderr`
/// concurrently before returning.
#[tokio::test]
async fn rsync_streams_drain_buffered_progress_when_wait_wins_select() -> Result<()> {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    /// Reader that yields `Pending` once on the initial `select!` poll so an
    /// already-resolved `wait` future always wins `select!`, then serves the
    /// buffered bytes during the post-exit drain.
    struct PendingOnceReader {
        yielded_pending: bool,
        data: std::io::Cursor<Vec<u8>>,
    }

    impl PendingOnceReader {
        fn new(bytes: &[u8]) -> Self {
            Self {
                yielded_pending: false,
                data: std::io::Cursor::new(bytes.to_vec()),
            }
        }
    }

    impl tokio::io::AsyncRead for PendingOnceReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if !self.yielded_pending {
                self.yielded_pending = true;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let slice = std::io::BufRead::fill_buf(&mut self.data)?;
            let take = slice.len().min(buf.remaining());
            buf.put_slice(&slice[..take]);
            std::io::BufRead::consume(&mut self.data, take);
            Poll::Ready(Ok(()))
        }
    }

    #[cfg(unix)]
    fn exit_status(code: u32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(i32::try_from(code).expect("exit code fits i32") << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: u32) -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code)
    }

    // 1. Success exit: `wait` wins immediately while stdout still holds the
    //    rsync 3 progress bytes (`3,000,000 100%`).
    let reached = std::sync::atomic::AtomicU64::new(0);
    let result = read_rsync_streams(
        "box",
        PendingOnceReader::new(
            b"payload.bin\n\r          1,000   0%    0.00kB/s    0:00:00  \r      3,000,000 100%    2.79GB/s    0:00:00 (xfr#1, to-chk=0/1)\n",
        ),
        PendingOnceReader::new(b""),
        std::future::ready(Ok(exit_status(0))),
        Duration::from_secs(5),
        &|sent| {
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        },
        &|_| {},
    )
    .await?;
    assert!(result.status.is_some_and(|s| s.success()));
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        3_000_000,
        "post-exit stdout drain must report buffered progress on exit 0"
    );

    // 2. Retryable drop (exit 12): `wait` wins immediately while BOTH stdout
    //    progress (`1,500,000 50%`) and stderr diagnostics remain unread.
    let reached = std::sync::atomic::AtomicU64::new(0);
    let result = read_rsync_streams(
        "box",
        PendingOnceReader::new(b"      1,500,000  50%    2.79GB/s    0:00:00\n"),
        PendingOnceReader::new(b"rsync error: error in rsync protocol data stream (code 12)\n"),
        std::future::ready(Ok(exit_status(12))),
        Duration::from_secs(5),
        &|sent| {
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        },
        &|_| {},
    )
    .await?;
    assert_eq!(result.status.and_then(|s| s.code()), Some(12));
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        1_500_000,
        "post-exit stdout drain must report buffered progress on drop so rsync resets stuck count"
    );
    assert!(
        result
            .tail
            .iter()
            .any(|line| line.contains("protocol data stream")),
        "post-exit stderr drain must preserve diagnostics alongside stdout drain: {:?}",
        result.tail
    );

    // 3. Unterminated final progress line (no trailing \r/\n) at EOF while
    //    stderr is held open by a stray grandchild: concurrent join drains
    //    stdout immediately even though stderr hits STDERR_DRAIN.
    let (_hold_stderr_writer, stalled_stderr) = tokio::io::duplex(64);
    let reached = std::sync::atomic::AtomicU64::new(0);
    let result = read_rsync_streams(
        "box",
        PendingOnceReader::new(b"3000000 100% 2.79GB/s 0:00:00"),
        stalled_stderr,
        std::future::ready(Ok(exit_status(0))),
        Duration::from_secs(5),
        &|sent| {
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        },
        &|_| {},
    )
    .await?;
    assert!(result.status.is_some_and(|s| s.success()));
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        3_000_000,
        "concurrent drain must flush unterminated final progress even when stderr stays open"
    );

    // 4. rsync 3.5+ format (`B` suffix on byte counts, upstream #459): both
    //    `exit 0` (`3,000,000B 100%`) and retryable `exit 12` (`1,500,000B 50%`)
    //    must parse identically to rsync <= 3.4.
    let reached = std::sync::atomic::AtomicU64::new(0);
    let result = read_rsync_streams(
        "box",
        PendingOnceReader::new(
            b"payload.bin\n\r         32,768B   1%       0B/s    0:00:00  \r      3,000,000B 100%    495MB/s    0:00:00 (xfr#1, to-chk=0/1)\n",
        ),
        PendingOnceReader::new(b""),
        std::future::ready(Ok(exit_status(0))),
        Duration::from_secs(5),
        &|sent| {
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        },
        &|_| {},
    )
    .await?;
    assert!(result.status.is_some_and(|s| s.success()));
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        3_000_000,
        "rsync 3.5+ exit 0 progress line must reach 3,000,000"
    );

    let reached = std::sync::atomic::AtomicU64::new(0);
    let result = read_rsync_streams(
        "box",
        PendingOnceReader::new(b"      1,500,000B  50%    495MB/s    0:00:00\n"),
        PendingOnceReader::new(b"rsync error: error in rsync protocol data stream (code 12)\n"),
        std::future::ready(Ok(exit_status(12))),
        Duration::from_secs(5),
        &|sent| {
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        },
        &|_| {},
    )
    .await?;
    assert_eq!(result.status.and_then(|s| s.code()), Some(12));
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        1_500_000,
        "rsync 3.5+ exit 12 progress line must preserve bytes moved before drop"
    );

    Ok(())
}

/// Regression test for `rsync_once` dropping buffered stdout `--progress`
/// lines when `child.wait()` wins `tokio::select!` on a fast-exiting rsync
/// (both on `exit 0` and on retryable drops like `exit 12`, and when the
/// final progress line has no trailing `\r`/`\n`). Runs in its own process
/// because it prepends a stand-in `rsync` to `PATH`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rsync_once_drains_buffered_progress_after_fast_exit() -> Result<()> {
    const NAME: &str = "ssh::tests::rsync_once_drains_buffered_progress_after_fast_exit";
    let Some(root) = std::env::var_os("RIVER_PILOT_TEST_FAST_RSYNC").map(PathBuf::from) else {
        let root = tempfile::Builder::new().tempdir_in("/tmp")?;
        let bin = root.path().join("bin");
        fs_err::create_dir_all(&bin)?;
        let mkfifo = std::process::Command::new("mkfifo")
            .arg(root.path().join("alive.fifo"))
            .status()?;
        anyhow::ensure!(mkfifo.success(), "mkfifo failed");
        river_pilot_harness::fixture::executable(
            &bin.join("rsync"),
            format!(
                r#"#!/bin/sh
# Causal handshake: emit "gate" on stderr so `messages` runs while stdout is
# still empty, then open alive.fifo for writing (unblocked once `messages` opens
# the read end), write the progress line to stdout, and exit immediately. The
# kernel closes alive.fifo on exit, so `messages` returns only after stdout
# holds the unread progress line and the child has already exited.
printf 'gate\n' >&2
exec 9>'{root}/alive.fifo'
if [ -f '{root}/v35_fail' ]; then
  printf '      1,500,000B  50%%    495MB/s    0:00:00\n'
  printf 'rsync error: error in rsync protocol data stream (code 12)\n' >&2
  exit 12
fi
if [ -f '{root}/v35' ]; then
  printf 'payload.bin\n\r         32,768B   1%%       0B/s    0:00:00  \r      3,000,000B 100%%    495MB/s    0:00:00 (xfr#1, to-chk=0/1)\n'
  exit 0
fi
if [ -f '{root}/fail' ]; then
  printf '      1,500,000  50%%    2.79GB/s    0:00:00\n'
  printf 'rsync error: error in rsync protocol data stream (code 12)\n' >&2
  exit 12
fi
if [ -f '{root}/no_eol' ]; then
  printf '3000000 100%% 2.79GB/s 0:00:00'
  exit 0
fi
printf 'payload.bin\n\r          1,000   0%%    0.00kB/s    0:00:00  \r      3,000,000 100%%    2.79GB/s    0:00:00 (xfr#1, to-chk=0/1)\n'
exit 0
"#,
                root = root.path().display()
            ),
        )?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([NAME, "--exact", "--nocapture"])
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH")?),
            )
            .env("RIVER_PILOT_TEST_FAST_RSYNC", root.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        anyhow::ensure!(
            output.status.success() && stdout.contains("1 passed"),
            "{NAME} failed in its own process:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    };

    let target = target(PathBuf::from("/bin/false"), "testhost", Vec::new());
    let src = std::ffi::OsStr::new("/tmp/unused-src");
    let dst = std::ffi::OsStr::new("testhost:/tmp/unused-dst");
    let fifo = root.join("alive.fifo");
    let wait_for_exit = |line: String| {
        if line == "gate" {
            let mut reader = fs_err::File::open(&fifo).expect("open alive.fifo");
            let mut sink = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut sink).expect("read alive.fifo to EOF");
        }
    };

    for iter in 0..25 {
        let reached = std::sync::atomic::AtomicU64::new(0);
        let failure = rsync_once(
            &target,
            src,
            dst,
            Duration::from_secs(5),
            &|sent| {
                reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
            },
            &wait_for_exit,
        )
        .await?;
        assert!(failure.is_none(), "exit 0 iter {iter} unexpectedly failed");
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            3_000_000,
            "exit 0 iter {iter} dropped final buffered progress"
        );
    }

    fs_err::write(root.join("no_eol"), b"1")?;
    for iter in 0..10 {
        let reached = std::sync::atomic::AtomicU64::new(0);
        let failure = rsync_once(
            &target,
            src,
            dst,
            Duration::from_secs(5),
            &|sent| {
                reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
            },
            &wait_for_exit,
        )
        .await?;
        assert!(failure.is_none(), "no_eol iter {iter} unexpectedly failed");
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            3_000_000,
            "no_eol iter {iter} dropped trailing unterminated progress line"
        );
    }
    fs_err::remove_file(root.join("no_eol"))?;

    fs_err::write(root.join("fail"), b"1")?;
    for iter in 0..25 {
        let reached = std::sync::atomic::AtomicU64::new(0);
        let failure = rsync_once(
            &target,
            src,
            dst,
            Duration::from_secs(5),
            &|sent| {
                reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
            },
            &wait_for_exit,
        )
        .await?;
        let failure = failure.expect("exit 12 must return retryable RsyncFailure");
        assert!(
            failure.reason.contains("the connection broke")
                && failure.reason.contains("protocol data stream"),
            "exit 12 iter {iter} lost stderr diagnostic: {}",
            failure.reason
        );
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            1_500_000,
            "exit 12 iter {iter} dropped buffered progress before drop"
        );
    }
    fs_err::remove_file(root.join("fail"))?;

    // rsync 3.5+ format (`B` suffix on byte counts): exit 0 and retryable exit 12.
    fs_err::write(root.join("v35"), b"1")?;
    for iter in 0..10 {
        let reached = std::sync::atomic::AtomicU64::new(0);
        let failure = rsync_once(
            &target,
            src,
            dst,
            Duration::from_secs(5),
            &|sent| {
                reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
            },
            &wait_for_exit,
        )
        .await?;
        assert!(
            failure.is_none(),
            "v35 exit 0 iter {iter} unexpectedly failed"
        );
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            3_000_000,
            "v35 exit 0 iter {iter} dropped rsync 3.5+ progress"
        );
    }
    fs_err::remove_file(root.join("v35"))?;

    fs_err::write(root.join("v35_fail"), b"1")?;
    for iter in 0..10 {
        let reached = std::sync::atomic::AtomicU64::new(0);
        let failure = rsync_once(
            &target,
            src,
            dst,
            Duration::from_secs(5),
            &|sent| {
                reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
            },
            &wait_for_exit,
        )
        .await?;
        let failure = failure.expect("v35 exit 12 must return retryable RsyncFailure");
        assert!(
            failure.reason.contains("the connection broke")
                && failure.reason.contains("protocol data stream"),
            "v35 exit 12 iter {iter} lost stderr diagnostic: {}",
            failure.reason
        );
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            1_500_000,
            "v35 exit 12 iter {iter} dropped rsync 3.5+ progress before drop"
        );
    }
    Ok(())
}
