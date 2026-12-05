use std::{path::Path, process::Command, time::Duration};

use anyhow::{Result, ensure};

use super::{Operation, changes_nothing, contacts_remote, json_escaped, redact, secret_name};
use crate::credentials::WITHHELD;

/// No global or system config: the machine's own cannot decide a test.
const HERMETIC: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

/// A repository whose origin holds no credential, with one commit.
fn repository() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/team/r.git",
        ],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "first",
        ],
    ] {
        git_in(dir.path(), args)?;
    }
    Ok(dir)
}

/// Runs git in `dir` outside any operation, as an agent's shell would.
fn git_in(dir: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .envs(HERMETIC)
        .current_dir(dir)
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// A remote whose URL holds a password, and words git prints for it that
/// no scrubbing of URLs cleans.
const LEAK: &str = "ssh://git:OperationCanary9@example.invalid/r.git";
const SAID: &str = "git:OperationCanary9@example.invalid: Permission denied (publickey).";

/// A remote that holds a credential, added between two operations (by an
/// agent's shell, say) and taken out again while the second one's command
/// runs, so the reading after it misses it: the second operation read
/// before its command, and withholds. The first operation's reading
/// predates the remote, which is why no operation outlives its own work.
#[tokio::test]
async fn a_remote_added_between_operations_is_read_by_the_next() -> Result<()> {
    let dir = repository()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let first = Operation::new();
    let words = first
        .before("git", &["rev-parse", "HEAD"], &cwd, &HERMETIC)
        .await
        .stderr("git", &cwd, "fatal: x", &HERMETIC)
        .await;
    assert_eq!(words, "fatal: x");

    git_in(dir.path(), &["remote", "add", "leak", LEAK])?;
    let second = Operation::new();
    let before = second
        .before("git", &["rev-parse", "HEAD"], &cwd, &HERMETIC)
        .await;
    let stale = first
        .before("git", &["rev-parse", "HEAD"], &cwd, &HERMETIC)
        .await;
    git_in(dir.path(), &["remote", "remove", "leak"])?;
    let words = before.stderr("git", &cwd, SAID, &HERMETIC).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(!words.contains("OperationCanary9"), "{words}");
    // Kept past its work, the first operation would have passed them.
    let words = stale.stderr("git", &cwd, SAID, &HERMETIC).await;
    assert!(words.contains("OperationCanary9"), "{words}");
    assert_eq!((first.readings(), second.readings()), (1, 1));
    Ok(())
}

/// A command of the operation's own that changes the configuration, here
/// adding a remote that holds a credential, ends the shared reading: the
/// next command reads again and sees the remote, though it is taken out
/// before that command's failure is read.
#[tokio::test]
async fn a_change_inside_an_operation_is_read_by_its_next_command() -> Result<()> {
    let dir = repository()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let operation = Operation::new();
    let limit = Duration::from_secs(30);
    crate::workflow::run_within_env(
        &operation,
        limit,
        "git",
        &cwd,
        &["rev-parse", "HEAD"],
        &HERMETIC,
    )
    .await?;
    crate::workflow::run_within_env(
        &operation,
        limit,
        "git",
        &cwd,
        &["remote", "add", "leak", LEAK],
        &HERMETIC,
    )
    .await?;
    let before = operation
        .before("git", &["rev-parse", "HEAD"], &cwd, &HERMETIC)
        .await;
    git_in(dir.path(), &["remote", "remove", "leak"])?;
    let words = before.stderr("git", &cwd, SAID, &HERMETIC).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(!words.contains("OperationCanary9"), "{words}");
    // One reading for the first command and the change, one after it.
    assert_eq!(operation.readings(), 2);
    Ok(())
}

/// While a command that can change the configuration runs, every other
/// command reads for itself; after it, the next one reads again, and the
/// commands after that share its reading.
#[tokio::test]
async fn a_command_running_alongside_a_change_reads_for_itself() -> Result<()> {
    let dir = repository()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let operation = Operation::new();
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    let changing = operation
        .before("git", &["config", "core.x", "1"], &cwd, &HERMETIC)
        .await;
    assert_eq!(operation.readings(), 1);
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    drop(operation.before("git", &["log"], &cwd, &HERMETIC).await);
    assert_eq!(operation.readings(), 3);
    drop(changing);
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    drop(
        operation
            .before("gh", &["pr", "view"], &cwd, &HERMETIC)
            .await,
    );
    assert_eq!(operation.readings(), 4);
    Ok(())
}

/// Each operation River Pilot runs on its own takes one reading in a checkout,
/// however many git commands it runs there: a Changes refresh, a HEAD
/// observation, a workspace inspection. A second checkout is read on its
/// own, and a program other than git or gh needs none.
#[tokio::test]
async fn each_operation_takes_one_reading_per_checkout() -> Result<()> {
    let dir = repository()?;
    fs_err::write(dir.path().join("tracked.txt"), "one\n")?;
    git_in(dir.path(), &["add", "tracked.txt"])?;
    git_in(
        dir.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "tracked",
        ],
    )?;
    fs_err::write(dir.path().join("tracked.txt"), "two\n")?;
    fs_err::write(dir.path().join("new.txt"), "new\n")?;
    // Canonical, as a thread's workspace is (`Machine::directory`): a
    // Changes refresh runs from git's `--show-toplevel`, a real path, and a
    // reading is kept per directory as written (`Operation`), so through a
    // symlink (macOS's /var) it would read twice.
    let cwd = fs_err::canonicalize(dir.path())?
        .to_string_lossy()
        .into_owned();

    let operation = Operation::new();
    let diff = crate::thread_diff::read_in(&operation, &cwd).await?;
    let diff = serde_json::to_value(diff)?;
    assert_eq!(diff["files"].as_array().map(Vec::len), Some(2), "{diff}");
    assert_eq!(operation.readings(), 1);

    let operation = Operation::new();
    let head = crate::git::head(&crate::machine::Machine, &operation, &cwd).await?;
    assert!(head.is_some());
    assert_eq!(operation.readings(), 1);

    let operation = Operation::new();
    let workspace =
        crate::workflow::inspect_workspace(&crate::machine::Machine, &operation, &cwd).await?;
    assert_eq!(workspace.branch.as_deref(), Some("main"));
    assert_eq!(operation.readings(), 1);

    let other = repository()?;
    let other = fs_err::canonicalize(other.path())?
        .to_string_lossy()
        .into_owned();
    crate::workflow::run(&operation, "git", &other, &["rev-parse", "HEAD"]).await?;
    crate::workflow::run(&operation, "git", &other, &["status"]).await?;
    assert_eq!(operation.readings(), 2);
    crate::workflow::run(&operation, "echo", &cwd, &["done"]).await?;
    assert_eq!(operation.readings(), 2);
    Ok(())
}

/// Only commands that read alone share a reading: one that can write the
/// configuration, the legacy remotes' files or which branch HEAD names, or
/// one not known, ends it.
#[test]
fn only_reading_commands_keep_the_shared_reading() {
    for (program, args) in [
        ("git", &["rev-parse", "--is-inside-work-tree"][..]),
        (
            "git",
            &["-c", "core.quotePath=false", "diff", "--name-status"],
        ),
        ("git", &["--literal-pathspecs", "ls-tree", "-r", "HEAD"]),
        ("git", &["status", "--porcelain=v2", "--branch"]),
        ("git", &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        ("git", &["remote", "get-url", "origin"]),
        ("git", &["remote", "-v"]),
        ("git", &["config", "--get", "remote.origin.url"]),
        ("git", &["worktree", "list", "--porcelain"]),
        ("/usr/bin/git", &["log", "-1", "--format=%s", "HEAD"]),
        ("gh", &["pr", "view", "1", "--json", "state"]),
        ("gh", &["api", "repos/o/r/branches/main"]),
        ("gh", &["repo", "view", "--json", "url"]),
    ] {
        assert!(changes_nothing(program, args), "{program} {args:?}");
    }
    for (program, args) in [
        (
            "git",
            &["remote", "add", "x", "https://example.invalid/r.git"][..],
        ),
        (
            "git",
            &[
                "remote",
                "set-url",
                "origin",
                "https://example.invalid/r.git",
            ],
        ),
        ("git", &["config", "branch.main.remote", "origin"]),
        ("git", &["config", "--unset", "url.x.insteadOf"]),
        ("git", &["symbolic-ref", "HEAD", "refs/heads/other"]),
        ("git", &["checkout", "-b", "work"]),
        (
            "git",
            &[
                "worktree", "add", "--track", "-b", "b", "--", "/tmp/x", "origin/b",
            ],
        ),
        ("git", &["fetch", "origin", "main"]),
        ("git", &["commit", "-m", "x"]),
        ("git", &["-C"]),
        ("git", &[]),
        ("gh", &["pr", "checkout", "1"]),
        ("gh", &["repo", "set-default", "o/r"]),
        ("gh", &["auth", "setup-git"]),
        ("sh", &["-c", "git config x y"]),
        (
            "git",
            &[
                "remote",
                "-v",
                "set-url",
                "origin",
                "https://example.invalid/r.git",
            ],
        ),
        (
            "git",
            &[
                "remote",
                "--verbose",
                "add",
                "x",
                "https://example.invalid/r.git",
            ],
        ),
        ("git", &["remote", "-v", "rename", "origin", "o"]),
        ("git", &["config", "core.t", "value", "--get"]),
        (
            "git",
            &["config", "--file", "f", "core.t", "value", "--list"],
        ),
        (
            "git",
            &[
                "config",
                "remote.x.url",
                "https://example.invalid/r.git",
                "--get-regexp",
            ],
        ),
    ] {
        assert!(!changes_nothing(program, args), "{program} {args:?}");
    }
}

/// The commands that contact a remote, where git prints remotes' URLs, read
/// for themselves: a remote that holds a credential, added outside River Pilot
/// after the operation's first command and taken out while the fetch runs,
/// is read before the fetch.
#[tokio::test]
async fn a_command_that_contacts_a_remote_reads_for_itself() -> Result<()> {
    let dir = repository()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let operation = Operation::new();
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    git_in(dir.path(), &["remote", "add", "leak", LEAK])?;
    let fetch = operation
        .before("git", &["fetch", "leak"], &cwd, &HERMETIC)
        .await;
    git_in(dir.path(), &["remote", "remove", "leak"])?;
    let words = fetch.stderr("git", &cwd, SAID, &HERMETIC).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(!words.contains("OperationCanary9"), "{words}");
    assert_eq!(operation.readings(), 2);
    // The fetch ended the shared reading: the next command reads again.
    // `ls-remote` reads for itself and keeps that reading, which the
    // command after it shares.
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    assert_eq!(operation.readings(), 3);
    drop(
        operation
            .before("git", &["ls-remote", "origin", "HEAD"], &cwd, &HERMETIC)
            .await,
    );
    assert_eq!(operation.readings(), 4);
    drop(operation.before("git", &["log"], &cwd, &HERMETIC).await);
    assert_eq!(operation.readings(), 4);
    Ok(())
}

/// In a partial clone any git command can fetch a missing object from the
/// promisor remote and print its URL failing: each reads for itself, and a
/// remote that holds a credential, added after the operation's first
/// command, is read by the next.
#[tokio::test]
async fn every_command_in_a_partial_clone_reads_for_itself() -> Result<()> {
    let dir = repository()?;
    for args in [
        &["config", "core.repositoryformatversion", "1"][..],
        &["config", "extensions.partialClone", "origin"],
        &["config", "remote.origin.promisor", "true"],
    ] {
        git_in(dir.path(), args)?;
    }
    let cwd = dir.path().to_string_lossy().into_owned();
    let operation = Operation::new();
    drop(operation.before("git", &["status"], &cwd, &HERMETIC).await);
    git_in(dir.path(), &["remote", "add", "leak", LEAK])?;
    let diff = operation
        .before("git", &["diff", "HEAD"], &cwd, &HERMETIC)
        .await;
    git_in(dir.path(), &["remote", "remove", "leak"])?;
    let words = diff.stderr("git", &cwd, SAID, &HERMETIC).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(!words.contains("OperationCanary9"), "{words}");
    drop(operation.before("git", &["log"], &cwd, &HERMETIC).await);
    assert_eq!(operation.readings(), 3);
    let blocking = Operation::new();
    drop(blocking.before_blocking("git", &["status"], &cwd, &HERMETIC));
    drop(blocking.before_blocking("git", &["log"], &cwd, &HERMETIC));
    assert_eq!(blocking.readings(), 2);
    Ok(())
}

#[test]
fn the_commands_that_contact_a_remote_are_told_apart() {
    for args in [
        &["fetch", "--no-recurse-submodules", "origin", "main"][..],
        &["-c", "core.x=1", "fetch", "origin"],
        &["pull", "--ff-only"],
        &["push", "origin", "HEAD"],
        &["clone", "https://example.invalid/r.git", "r"],
        &["ls-remote", "--symref", "origin", "HEAD"],
        &["remote", "show", "origin"],
        &["remote", "update"],
        &["remote", "set-head", "origin", "--auto"],
        &["archive", "--remote=origin", "HEAD"],
        &["submodule", "update", "--init"],
    ] {
        assert!(contacts_remote("git", args), "{args:?}");
    }
    for args in [
        &["ls-remote", "--get-url", "origin"][..],
        &["remote", "show", "-n", "origin"],
        &["remote", "get-url", "origin"],
        &["remote", "-v"],
        &["status"],
        &["worktree", "add", "-b", "b", "--", "/tmp/x", "main"],
    ] {
        assert!(!contacts_remote("git", args), "{args:?}");
    }
    assert!(!contacts_remote("gh", &["pr", "view"]));
}

/// A token in a command's environment, as gh's comes from the daemon's.
const TOKEN: &str = "ghp_InjectedCanary0123456789abcdefghij";

/// A git stand-in, `name/git` in `dir`, that prints the `GH_TOKEN` it was
/// given to stdout and to stderr, as a trace target naming it does
/// (`trace2.envVars`), then exits with `code`.
fn printing_git(dir: &Path, name: &str, code: u8) -> Result<String> {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder)?;
    let git = folder.join("git");
    river_pilot_harness::fixture::executable(
        &git,
        format!(
            "#!/bin/sh\nprintf 'out %s\\n' \"$GH_TOKEN\"\nprintf 'trace: GH_TOKEN=%s\\n' \"$GH_TOKEN\" >&2\nexit {code}\n"
        ),
    )?;
    Ok(git.to_string_lossy().into_owned())
}

/// Whatever turned the printing on, and whenever: no credential in a
/// command's environment survives in its words, the error or the words a
/// caller tests. What it printed to stdout is data and comes back as it
/// printed it.
#[tokio::test]
async fn a_credential_in_a_commands_environment_never_reaches_its_words() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let envs = [("GH_TOKEN", TOKEN), HERMETIC[0], HERMETIC[1]];

    let failing = printing_git(dir.path(), "failing", 1)?;
    let Err(error) = crate::workflow::run_within_env(
        &Operation::new(),
        Duration::from_secs(10),
        &failing,
        &cwd,
        &["status"],
        &envs,
    )
    .await
    else {
        anyhow::bail!("the stand-in exits 1");
    };
    let message = format!("{error:#}");
    ensure!(
        !message.contains(TOKEN),
        "the error kept the token: {message}"
    );
    ensure!(
        message.contains("GH_TOKEN=[redacted]"),
        "the error says what git said, the token taken out: {message}"
    );
    ensure!(
        crate::workflow::command_says(&error, |said| said.contains("GH_TOKEN=[redacted]")
            && !said.contains(TOKEN)),
        "the words a caller tests kept the token"
    );

    let passing = printing_git(dir.path(), "passing", 0)?;
    let printed = crate::workflow::run_within_env(
        &Operation::new(),
        Duration::from_secs(10),
        &passing,
        &cwd,
        &["status"],
        &envs,
    )
    .await?;
    ensure!(
        printed == format!("out {TOKEN}"),
        "the output is data, as printed: {printed}"
    );
    Ok(())
}

/// A command's stdout comes back byte for byte as it printed it, a value of
/// a credential's variable in it or not: a file's name
/// (`GOOGLE_APPLICATION_CREDENTIALS`) or a token. River Pilot parses it, and a
/// rewritten path or ref would point elsewhere.
#[tokio::test]
async fn a_commands_output_comes_back_as_it_printed_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let folder = dir.path().join("printing");
    std::fs::create_dir_all(&folder)?;
    let git = folder.join("git");
    river_pilot_harness::fixture::executable(
        &git,
        "#!/bin/sh\nprintf '%s\\0%s\\0' \"$GOOGLE_APPLICATION_CREDENTIALS\" \"$GH_TOKEN\"\n",
    )?;
    let envs = [
        ("GOOGLE_APPLICATION_CREDENTIALS", "service-account.json"),
        ("GH_TOKEN", TOKEN),
        HERMETIC[0],
        HERMETIC[1],
    ];
    let printed = crate::workflow::run_within_env(
        &Operation::new(),
        Duration::from_secs(10),
        &git.to_string_lossy(),
        &cwd,
        &["ls-files", "-z"],
        &envs,
    )
    .await?;
    ensure!(
        printed.as_bytes() == format!("service-account.json\0{TOKEN}\0").as_bytes(),
        "the output is as printed: {printed:?}"
    );
    Ok(())
}

/// A failure's words are scrubbed of the command's credentials wherever
/// they come from, also on the blocking path.
#[test]
fn the_words_of_a_failure_lose_the_commands_credentials() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let envs = [("GH_TOKEN", TOKEN), HERMETIC[0], HERMETIC[1]];
    let operation = Operation::new();
    let words = operation
        .before_blocking("git", &["status"], &cwd, &envs)
        .stderr_blocking("git", &cwd, &format!("fatal: {TOKEN} refused"), &envs);
    ensure!(
        words == "fatal: [redacted] refused",
        "the words kept the token: {words}"
    );
    Ok(())
}

/// Only a whole credential is taken out of a command's words: the start of
/// one, and a value too short to be one, stay.
#[tokio::test]
async fn only_a_whole_credential_is_taken_out_of_words() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let operation = Operation::new();
    let before = operation
        .before(
            "sh",
            &[],
            &cwd,
            &[("GH_TOKEN", TOKEN), ("GITHUB_TOKEN", "short")],
        )
        .await;
    let start = &TOKEN[..20];
    let mut words = format!("fatal: {TOKEN} then {start} and short").into_bytes();
    before.scrub(&mut words);
    ensure!(
        words == format!("fatal: [redacted] then {start} and short").into_bytes(),
        "{}",
        String::from_utf8_lossy(&words)
    );
    Ok(())
}

/// A credential's variable is told by its name, in any case; any other is
/// left alone. Adding a name is one line in `SECRET_NAME_PARTS`.
#[test]
fn credential_variables_are_told_by_their_names() {
    for (name, secret) in [
        ("GH_TOKEN", true),
        ("GITHUB_TOKEN", true),
        ("GH_ENTERPRISE_TOKEN", true),
        ("GITHUB_ENTERPRISE_TOKEN", true),
        ("npm_config__authToken", true),
        ("OPENAI_API_KEY", true),
        ("AWS_SECRET_ACCESS_KEY", true),
        ("CLIENT_SECRET", true),
        ("DB_PASSWORD", true),
        ("SMTP_PASSWD", true),
        ("GOOGLE_APPLICATION_CREDENTIALS", true),
        ("SSH_PRIVATE_KEY", true),
        ("STRIPE_KEY", true),
        ("SSHPASS", true),
        ("GPG_PASSPHRASE", true),
        ("SSH_KEY_PASSPHRASE", true),
        ("OPENAI_APIKEY", true),
        ("AZURE_DEVOPS_EXT_PAT", true),
        ("MYSQL_PWD", true),
        ("HOME", false),
        ("PWD", false),
        ("OLDPWD", false),
        ("GIT_AUTHOR_NAME", false),
        ("GIT_AUTHOR_EMAIL", false),
        ("CLASSPATH", false),
        ("PATH", false),
        ("GH_HOST", false),
        ("SSH_AUTH_SOCK", false),
        ("KEYCHAIN_PATH", false),
        ("MONKEY", false),
        ("AWS_ACCESS_KEY_ID", false),
    ] {
        assert_eq!(secret_name(name), secret, "{name}");
    }
}

/// A real git told to print variables by name (`trace2.envVars`, from a
/// global config the operation's reading never saw turned on), to a target
/// that writes them as they are and to one that writes JSON: what River Pilot
/// keeps of its words has each credential's value taken out, in either
/// form, and keeps the rest, `HOME` among it.
#[tokio::test]
async fn a_credential_a_trace_names_is_taken_out_of_gits_words() -> Result<()> {
    const KEY: &str = "sk-TraceCanary0123456789abcdef";
    const PASSWORD: &str = "pa\"ss\\wo/rd+12";
    const PASSWORD_IN_JSON: &str = "pa\\\"ss\\\\wo/rd+12";
    let dir = tempfile::tempdir()?;
    let global = dir.path().join("global");
    std::fs::write(
        &global,
        "[trace2]\n\tperfTarget = true\n\teventTarget = true\n\tenvVars = OPENAI_API_KEY,MY_PASSWORD,HOME\n",
    )?;
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home)?;
    let cwd = dir.path().join("not-a-repository");
    std::fs::create_dir_all(&cwd)?;
    let global = global.to_string_lossy().into_owned();
    let home = home.to_string_lossy().into_owned();
    let cwd = cwd.to_string_lossy().into_owned();
    let envs = [
        ("GIT_CONFIG_GLOBAL", global.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("HOME", home.as_str()),
        ("OPENAI_API_KEY", KEY),
        ("MY_PASSWORD", PASSWORD),
    ];
    let Err(error) = crate::workflow::run_within_env(
        &Operation::new(),
        Duration::from_secs(10),
        "git",
        &cwd,
        &["rev-parse", "--is-inside-work-tree"],
        &envs,
    )
    .await
    else {
        anyhow::bail!("git outside a repository fails");
    };
    let message = format!("{error:#}");
    ensure!(!message.contains(KEY), "the error kept the key: {message}");
    ensure!(
        crate::workflow::command_says(&error, |said| said.contains("OPENAI_API_KEY:[redacted]")
            && said.contains("MY_PASSWORD:[redacted]")
            && said.contains(r#""param":"MY_PASSWORD","value":"[redacted]""#)
            && said.contains(&format!("HOME:{home}"))
            && !said.contains(KEY)
            && !said.contains(PASSWORD)
            && !said.contains(PASSWORD_IN_JSON)),
        "git's words lost the key and the password, as they are and in JSON, and kept HOME"
    );
    Ok(())
}

/// A value as git's event target writes it: a quote, a backslash and the
/// control characters escaped, the rest as it is.
#[test]
fn a_value_is_escaped_as_gits_json_writes_it() {
    assert_eq!(
        json_escaped(b"pa\"ss\\wo/rd\t+12\x01x\n\r\x08\x0c\xc3\xa9"),
        br#"pa\"ss\\wo/rd\t+12\u0001x\n\r\b\f"#
            .iter()
            .copied()
            .chain([0xc3, 0xa9])
            .collect::<Vec<_>>()
    );
    assert_eq!(json_escaped(b"plain-token-0123"), b"plain-token-0123");
}

/// Two credentials that overlap where they are printed are taken out as
/// one, leaving no part of either.
#[test]
fn overlapping_credentials_leave_no_part_of_either() {
    let mut printed = b"x AAAABBBBCCCC y AAAABBBB z".to_vec();
    redact(&mut printed, &[b"AAAABBBB".to_vec(), b"BBBBCCCC".to_vec()]);
    assert_eq!(printed, b"x [redacted] y [redacted] z");
}
