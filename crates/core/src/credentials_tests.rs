use crate::credentials::{
    WITHHELD, at_start, at_start_blocking, command_variable, config_reasons, env_reasons,
    known_askpass, known_helper, plain_ssh, repository, scrub, stderr, stderr_blocking,
};

/// Every form git accepts loses what could let someone else in and keeps
/// what names the repository; a form that cannot be vouched for is not
/// sent at all.
#[test]
fn a_remote_loses_its_credentials_and_keeps_its_repository() {
    for (remote, expected) in [
        (
            "https://user:token@github.com/team/repo.git",
            Some("https://github.com/team/repo.git"),
        ),
        (
            "https://ghp_token@github.com/team/repo",
            Some("https://github.com/team/repo"),
        ),
        // A query can name the repository as well as hold a token.
        ("http://host/repo.git?private_token=x#frag", None),
        ("https://host/repo.git#frag", None),
        (
            "git+https://user:pw@host/repo.git",
            Some("git+https://host/repo.git"),
        ),
        (
            "ssh://git@github.com/team/repo.git",
            Some("ssh://git@github.com/team/repo.git"),
        ),
        // git hands ssh the whole user part as the account: `git:pw` is
        // not `git`.
        ("ssh://git:pw@host:22/team/repo", None),
        // A user part that names an account and cannot be kept: without
        // it the URL could name another account's repository.
        ("ssh://user%3Asecret@host/repo.git", None),
        ("SSH://:pw@host/repo", None),
        (
            "ssh+git://user@[::1]:2222/~user/repo",
            Some("ssh+git://user@[::1]:2222/~user/repo"),
        ),
        ("ssh+git://user:pw@[::1]:2222/~user/repo", None),
        ("ftp://user:pa(ss)word@host/repo.git", None),
        ("ftp://host/repo.git?x#y", None),
        ("git://host/team/repo.git", Some("git://host/team/repo.git")),
        (
            "https://host/team/repo@v1.git",
            Some("https://host/team/repo@v1.git"),
        ),
        (
            "ssh://host/root/link/../repo.git",
            Some("ssh://host/root/link/../repo.git"),
        ),
        (
            "git@github.com:team/repo.git",
            Some("git@github.com:team/repo.git"),
        ),
        ("git@[::1]:repo.git", Some("git@[::1]:repo.git")),
        ("[2001:db8::1]:repo.git", Some("[2001:db8::1]:repo.git")),
        ("host:team/repo@v1.git", Some("host:team/repo@v1.git")),
        ("file:///srv/repo#one.git", Some("file:///srv/repo#one.git")),
        (
            "file://user:FileSecret9@localhost/tmp/x@y/origin.git?z#w",
            Some("file://localhost/tmp/x@y/origin.git?z#w"),
        ),
        ("file://bad host/repo.git", None),
        ("/srv/git/team@x:repo.git", Some("/srv/git/team@x:repo.git")),
        ("../origin.git", Some("../origin.git")),
        // Git reads these as host `user` and a path holding the rest, or a
        // path with `?` in it: nothing that can be shown free of a secret.
        ("user:secret@host:team/repo.git", None),
        ("git@host:repo.git?access_token=secret#secret", None),
        ("ssh://host/repo.git?secret", None),
        ("ext::sshpass -p secret ssh -l git host %S /repo.git", None),
        ("fd::17", None),
        (r"C:\repositories\repo@v1.git", None),
        ("https://user:pa/ss@host/repo", None),
        ("http://127.0.0.1:9/repo?token=Probe Secret9", None),
        ("", None),
    ] {
        assert_eq!(repository(remote).as_deref(), expected, "{remote}");
    }
}

/// Distinct repositories stay distinct, and one repository named with and
/// without credentials is the same.
#[test]
fn repositories_compare_by_what_names_them() {
    for (a, b) in [
        (
            "git@example.invalid:repo@v1.git",
            "git@example.invalid:another@v1.git",
        ),
        ("file:///repos/repo#one.git", "file:///repos/repo#two.git"),
        (
            "ssh://host/root/link/../repo.git",
            "ssh://host/root/repo.git",
        ),
    ] {
        assert_ne!(repository(a), repository(b), "{a} and {b}");
        assert!(repository(a).is_some() && repository(b).is_some());
    }
    // An ftp path can start in the account's home: two accounts' URLs are
    // not one repository, so neither is vouched for without its account.
    for remote in [
        "ftp://alice:pw@example.invalid/repo.git",
        "ftp://bob:pw@example.invalid/repo.git",
        "ssh://alice%3Ax@example.invalid/~/repo.git",
        "ssh://bob%3Ax@example.invalid/~/repo.git",
        // ssh's account here is `alice:pw`, as for `alice%3Apw`: not
        // `alice`, whose repository this would otherwise be taken for.
        "ssh://alice:pw@example.invalid/~/repo.git",
        "git+ssh://alice:other@example.invalid/~/repo.git",
    ] {
        assert_eq!(repository(remote), None, "{remote}");
    }
    assert_ne!(
        repository("ssh://alice@example.invalid/~/repo.git"),
        repository("ssh://bob@example.invalid/~/repo.git")
    );
    assert_eq!(
        repository("https://user:secret@example.invalid/team/repo.git"),
        repository("https://example.invalid/team/repo.git")
    );
    // Git decodes a `file://` URL whole before it splits it: escapes that
    // become `/` in the authority make it name another path, which this
    // cannot tell, so neither is vouched for.
    for remote in [
        "file://ignored%2Ftmp%2Fone%2Fa@localhost/repo.git",
        "file://ignored%2Ftmp%2Ftwo%2Fa@localhost/repo.git",
        "ssh://git%40host%2Fa@example.invalid/repo.git",
    ] {
        assert_eq!(repository(remote), None, "{remote}");
    }
    // A query can pick the repository (`?repo=alice`): two URLs that differ
    // only in theirs are not taken for one.
    for remote in [
        "https://example.invalid/git?repo=alice",
        "https://example.invalid/git?repo=bob",
    ] {
        assert_eq!(repository(remote), None, "{remote}");
    }
}

/// A URL in text loses its credentials however it is quoted or what it
/// holds: a quote, parenthesis or colon inside or after it does not end it.
#[test]
fn text_loses_the_credentials_of_every_url_in_it() {
    for (text, expected) in [
        (
            "fatal: unable to access 'https://h/r.git?access_token=s3cr3t#x/': Could not resolve host: h",
            "fatal: unable to access 'https://h/r.git?[redacted]#[redacted] Could not resolve host: h",
        ),
        (
            "'https://h/r.git?access_token=abc(secret)def/': failed",
            "'https://h/r.git?[redacted] failed",
        ),
        (
            "ftp://user:pa(ss)word@example.invalid/repo.git (cloning)",
            "ftp://example.invalid/repo.git (cloning)",
        ),
        (
            "https://user:p?ss@host/repo and ssh://u:s3cr3t@h/r, see https://h/doc?a=s3cr3t&b#frag=secret.",
            "https://host/repo and ssh://u@h/r, see https://h/doc?[redacted]&[redacted]#[redacted]",
        ),
        (
            "https://github.com/o/r/pull/1#issuecomment-12 and https://h/f.rs#L3-L9 stay",
            "https://github.com/o/r/pull/1#issuecomment-12 and https://h/f.rs#L3-L9 stay",
        ),
        ("no URL here: user@host:path", "no URL here: user@host:path"),
        (
            "Cannot access “https://user:ProbeSecret9@example.invalid/repo.git”",
            "Cannot access “https://example.invalid/repo.git”",
        ),
        (
            "naïve\u{a0}https://user:pw@example.invalid/r.git — é",
            "naïve\u{a0}https://example.invalid/r.git — é",
        ),
        // A URL inside another's run is read too.
        (
            "failed [https://example.invalid/r](https://user:CanarySecret9@other.invalid/r)",
            "failed [https://example.invalid/r](https://other.invalid/r)",
        ),
        // Only whitespace ends a URL: a password with a quote in it goes
        // whole, and where a character ends a URL in fact, what follows up
        // to an `@` is taken for its user part rather than left.
        (
            "fatal: unable to access 'https://user:pre\"CanarySecret9@host/repo': invalid URL",
            "fatal: unable to access 'https://host/repo': invalid URL",
        ),
        (
            "See <https://example.invalid>,user@example.invalid for details",
            "See <https://example.invalid for details",
        ),
        (
            "\"https://example.invalid\" and user@example.invalid",
            "\"https://example.invalid\" and user@example.invalid",
        ),
    ] {
        assert_eq!(scrub(text), expected, "{text}");
        assert!(!scrub(text).contains("secret"));
        assert!(!scrub(text).contains("s3cr3t"));
    }
}

/// Text with many URLs, each inside the last's run, is read in time
/// proportional to its length: each URL's run and query are read once.
#[test]
fn many_urls_in_one_run_are_read_once() {
    for unit in ["https://h/?", "https://h/", "https://u:p@h/x,"] {
        let text = format!("{}secret", unit.repeat(8192));
        let started = std::time::Instant::now();
        let scrubbed = scrub(&text);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{unit}: {:?}",
            started.elapsed()
        );
        if unit.contains('?') {
            assert!(!scrubbed.contains("secret"));
        }
        assert!(!scrubbed.contains("u:p@"));
    }
}

/// A submodule's remote can hold a credential its superproject's config
/// does not: River Pilot's fetches never go into submodules, so their errors
/// never quote one. Both runners: setup's (`workflow::recreate_worktree`)
/// and a restore's (`migrate::recreate_worktrees`).
#[tokio::test]
async fn a_submodule_s_remote_never_reaches_a_fetch_s_error() -> anyhow::Result<()> {
    const CANARY: &str = "SubCnry7Q";
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let git = |cwd: &std::path::Path, args: &[&str]| -> anyhow::Result<String> {
        let output = std::process::Command::new("git")
            .args(["-c", "protocol.file.allow=always"])
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let at = |path: &std::path::Path| path.to_string_lossy().into_owned();
    // A submodule repository and a superproject that holds it.
    git(&root, &["init", "-q", "--bare", "sub.git"])?;
    git(&root, &["init", "-q", "--bare", "super.git"])?;
    let seed = root.join("seed");
    git(
        &root,
        &["clone", "-q", &at(&root.join("sub.git")), &at(&seed)],
    )?;
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "one"])?;
    git(&seed, &["push", "-q", "origin", "HEAD:main"])?;
    let work = root.join("work");
    git(
        &root,
        &["clone", "-q", &at(&root.join("super.git")), &at(&work)],
    )?;
    git(
        &work,
        &["submodule", "add", "-q", &at(&root.join("sub.git")), "sub"],
    )?;
    git(&work, &["commit", "-q", "-m", "add sub"])?;
    git(&work, &["push", "-q", "origin", "HEAD:main"])?;
    // The checkout River Pilot works in, its submodule populated, and the
    // submodule's own remote holding the canary in an ssh user part. Its
    // ssh answers as ssh does, quoting the user part without a scheme.
    let checkout = root.join("checkout");
    git(
        &root,
        &[
            "clone",
            "-q",
            "--recurse-submodules",
            &at(&root.join("super.git")),
            &at(&checkout),
        ],
    )?;
    let ssh = root.join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        "#!/bin/sh\nfor a; do case \"$a\" in *@*) echo \"$a: Permission denied (publickey).\" >&2;; esac; done\nexit 255\n",
    )?;
    let sub = checkout.join("sub");
    git(
        &sub,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("ssh://git:{CANARY}@example.invalid/sub.git"),
        ],
    )?;
    git(&sub, &["config", "core.sshCommand", &at(&ssh)])?;
    // origin moves the superproject's submodule on, on two branches.
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "two"])?;
    git(&seed, &["push", "-q", "origin", "HEAD:main"])?;
    git(&work.join("sub"), &["pull", "-q", "origin", "main"])?;
    git(&work, &["commit", "-q", "-am", "bump sub"])?;
    git(&work, &["push", "-q", "origin", "HEAD:main"])?;
    git(&work, &["push", "-q", "origin", "HEAD:feature"])?;
    git(&work, &["push", "-q", "origin", "HEAD:restored"])?;

    let made = crate::workflow::recreate_worktree(
        &crate::machine::Machine,
        &serde_json::json!({
            "cwd": at(&root.join("checkout-feature")),
            "repository": at(&checkout),
            "branch": "feature",
        }),
        std::time::Duration::from_secs(60),
    )
    .await;
    if let Err(error) = &made {
        let said = format!("{error:#}");
        assert!(!said.contains(CANARY), "{said}");
    }
    made?;

    let failed = crate::migrate::recreate_worktrees(&[crate::migrate::Worktree {
        cwd: at(&root.join("checkout-restored")),
        repository: at(&checkout),
        branch: "restored".into(),
    }]);
    assert!(
        failed.iter().all(|(_, error)| !error.contains(CANARY)),
        "{failed:?}"
    );
    assert!(failed.is_empty(), "{failed:?}");
    Ok(())
}

/// A repository whose remote holds credentials.
fn repository_with_credentials(remote: &str) -> anyhow::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", remote][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?}");
    }
    Ok(dir)
}

/// The environment the tests' git reads with: no global or system config,
/// so the machine's own `~/.gitconfig` cannot decide them.
const HERMETIC: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

/// Runs git in `dir`, failing on any error.
fn git_in(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new("git")
        .args(args)
        .envs(HERMETIC)
        .current_dir(dir)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Whether a remote at `url` can put a credential in git's words.
fn flagged(url: &str) -> bool {
    !config_reasons(format!("remote.origin.url\n{url}\0").as_bytes()).is_empty()
}

/// A remote whose URL holds a credential's place makes git's words go
/// unsaid: a user part other than a plain ssh account (an https user can be
/// a token), a password, a query or fragment, a control character, an
/// escape git decodes into a delimiter, a transport command, or a form that
/// does not parse. A local path and a plain https, ssh or scp-like URL hold
/// none.
#[test]
fn a_remote_that_can_hold_a_credential_is_told_from_one_that_cannot() {
    for url in [
        "https://github.com/team/repo.git",
        "git@github.com:team/repo.git",
        "ssh://git@example.invalid:22/team/repo",
        "ssh+git://user@[::1]:2222/~user/repo",
        "git://example.invalid/team/repo.git",
        "https://example.invalid/team/repo@v1.git",
        "example.invalid:team/repo@v1.git",
        "/Users/me/My Repos/repo.git",
        "./origin.git",
        "../origin.git",
        "/srv/git/team/repo.git",
        "~/origin.git",
        "file:///srv/repo#one.git",
    ] {
        assert!(!flagged(url), "{url}");
    }
    // A drive letter makes a local path on Windows only: elsewhere git reads
    // `h:/repo` as the ssh host `h`, whose path can hold a token.
    assert_eq!(flagged(r"C:\repositories\repo.git"), !cfg!(windows));
    assert!(flagged("h:/repo.git?access_token=secret") || cfg!(windows));
    for url in [
        "https://user:token@github.com/team/repo.git",
        "https://ghp_token@github.com/team/repo",
        "https://org@dev.azure.com/org/project/_git/repo",
        "http://example.invalid/repo.git?private_token=x",
        "https://example.invalid/repo.git#frag",
        "ssh://git:pw@example.invalid/repo",
        "ssh://user%3Asecret@example.invalid/repo.git",
        "ssh://git:secret%2Fmore@example.invalid/repo.git",
        "ftp://user:pw@example.invalid/repo.git",
        "file://user:pw@localhost/repo.git",
        "file://ignored%2Ftmp%2Fa@localhost/repo.git",
        "user:secret@example.invalid:team/repo.git",
        "git@example.invalid:repo.git?access_token=secret",
        "ext::sshpass -p secret ssh example.invalid %S /repo.git",
        "fd::17",
        "alias:\nSuffix@example.invalid/r.git",
        "http://127.0.0.1:9/repo?token=Probe Secret9",
        "https://example.invalid/r .git",
        "https://user:CanarySecret9%40example.invalid/repo.git",
        // A URL that lost its scheme's colon is a local path to git, which
        // quotes it whole.
        "https//user:CanarySecret9@example.invalid/repo.git",
        "https//example.invalid/repo.git?token=CanarySecret9",
        // Its password escaped, so no `@` is left in it.
        "https//user:CanarySecret9%40example.invalid/repo.git",
        "https://example.invalid:notaport/repo.git",
        "ssh://bad host/repo.git",
        "file://bad host/repo.git",
    ] {
        assert!(flagged(url), "{url}");
    }
}

/// Every setting git can print a credential from is named, never by what it
/// holds: a remote's fetch and push URLs, a submodule's, a rewrite's base,
/// `http.extraHeader`, and a `credential` section's URL. A helper's command
/// (`gh auth setup-git` writes one) and plain URLs name nothing.
#[test]
fn every_setting_git_can_print_a_credential_from_is_named() {
    let listing = concat!(
        "http.extraheader\nAuthorization: Bearer HdrCanary9\0",
        "http.https://example.invalid/.extraheader\nAuthorization: Bearer HdrCanary9\0",
        "credential.https://user:CredCanary9@example.invalid.username\nada\0",
        "url.ssh://git:RewriteCanary9@example.invalid/.pushinsteadof\nssh://example.invalid/\0",
        "url.http://127.0.0.1:9/repo?token=Probe Secret9.insteadof\nalias:\0",
        "submodule.lib.url\nhttps://u:SubCanary9@example.invalid/lib.git\0",
        "remote.origin.pushurl\nhttps://PushCanary9@example.invalid/r.git\0",
        "branch.main.remote\nhttps://example.invalid/r.git?token=BranchCanary9\0",
        "remote.pushdefault\nhttps://u:DefaultCanary9@example.invalid/r.git\0",
        "trace2.eventtarget\n2\0",
        // A setting with no value is its key alone.
        "url.https://u:BareCanary9@example.invalid/.insteadof\0",
    );
    let named: Vec<String> = config_reasons(listing.as_bytes())
        .iter()
        .map(ToString::to_string)
        .collect();
    for (subject, count) in [
        ("`http.extraHeader` is set", 2),
        ("a `credential.*` section has a user name", 1),
        ("a `credential.*` user name is set", 1),
        ("a `url.*.pushInsteadOf` rewrite has a user name", 1),
        ("a `url.*.insteadOf` rewrite has a query", 1),
        ("a `url.*.insteadOf` rewrite has a user name", 1),
        ("a branch's remote has a query", 1),
        ("`remote.pushDefault` has a user name", 1),
        ("`trace2.eventTarget` is on", 1),
        ("a submodule has a user name", 1),
        ("a remote has a user name", 1),
    ] {
        let found = named.iter().filter(|n| n.starts_with(subject)).count();
        assert_eq!(found, count, "{subject}: {named:?}");
    }
    assert_eq!(named.len(), 12, "{named:?}");
    for name in &named {
        assert!(
            !name.contains("Canary9") && !name.contains("Secret9"),
            "{name}"
        );
    }
    let clean = concat!(
        "credential.helper\n!/usr/bin/gh auth git-credential\0",
        "credential.https://github.com.helper\n!/usr/bin/gh auth git-credential\0",
        "url.https://github.com/.insteadof\ngh:\0",
        "url.git@github.com:.insteadof\nhttps://github.com/\0",
        "url.git@github.com:.pushinsteadof\nhttps://github.com/\0",
        "url.ssh://git@github.com/.insteadof\nhttps://github.com/\0",
        "branch.main.remote\norigin\0",
        "remote.pushdefault\nupstream\0",
        "trace2.normaltarget\n0\0",
        "trace2.eventtarget\n/var/log/git-trace2\0",
        "trace2.configparams\ncore.*\0",
        "remote.origin.url\ngit@github.com:team/repo.git\0",
        "remote.local.url\n/Users/me/My Repos/repo.git\0",
        "submodule.lib.url\n../lib.git\0",
        "credential.trace\nfalse\0",
        "credential.https://dev.azure.com.trace\n/var/log/gcm-trace\0",
    );
    assert_eq!(config_reasons(clean.as_bytes()), Vec::new());
    for value in ["1", "true", "/dev/stderr"] {
        let listing = format!("credential.trace\n{value}\0");
        let named: Vec<String> = config_reasons(listing.as_bytes())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(named.len(), 1, "{value}: {named:?}");
        assert!(
            named[0].starts_with("`credential.trace` is on"),
            "{value}: {named:?}"
        );
    }
}

/// Where no remote or setting can hold a credential, git's words pass as
/// git said them: a repository with plain https and ssh remotes.
#[tokio::test]
async fn git_s_words_pass_where_nothing_can_hold_a_credential() -> anyhow::Result<()> {
    let said = "fatal: unable to access 'https://example.invalid/team/r.git/': Could not resolve host: example.invalid";
    for remote in [
        "https://example.invalid/team/r.git",
        "git@example.invalid:team/r.git",
    ] {
        let dir = repository_with_credentials(remote)?;
        let cwd = dir.path().to_string_lossy().into_owned();
        let awaited = stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await,
        )
        .await;
        assert_eq!(awaited, said, "{remote}");
        let blocking = stderr_blocking(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start_blocking("git", &cwd, &HERMETIC),
        );
        assert_eq!(blocking, said, "{remote}");
    }
    Ok(())
}

/// Git's words are withheld wherever git can print a credential from the
/// repository's configuration, however git defines or rewrites the remote:
/// in its config, in a `remotes/` or `branches/` file or a symlink to one,
/// put together by an `insteadOf` rewrite, pushed through a
/// `pushInsteadOf` one, split by a line break, in a submodule's URL, in
/// `http.extraHeader`, or in a `credential` section's URL. What stands for
/// them names the command's remote or setting and why, never the URL.
#[tokio::test]
async fn git_s_words_are_withheld_wherever_git_can_print_a_credential() -> anyhow::Result<()> {
    type Arrange = fn(&std::path::Path) -> anyhow::Result<()>;
    let cases: [(&str, Arrange, &str); 12] = [
        (
            "https://u:TokCanary9@example.invalid/r.git",
            |_| Ok(()),
            "a remote has a user name, token or password",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                fs_err::create_dir_all(dir.join(".git/remotes"))?;
                fs_err::write(
                    dir.join(".git/remotes/legacy"),
                    "URL: ssh://git:TokCanary9@example.invalid/r.git\nPull: refs/heads/main:refs/remotes/legacy/main\n",
                )?;
                Ok(())
            },
            "a remote has",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                fs_err::create_dir_all(dir.join(".git/remotes"))?;
                let target = dir.join("elsewhere");
                fs_err::write(&target, "URL: ssh://git:TokCanary9@example.invalid/r.git\n")?;
                std::os::unix::fs::symlink(&target, dir.join(".git/remotes/linked"))?;
                Ok(())
            },
            "a remote has",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                fs_err::create_dir_all(dir.join(".git/branches"))?;
                fs_err::write(
                    dir.join(".git/branches/older"),
                    "https://user:TokCanary9@example.invalid/r.git#main\n",
                )?;
                Ok(())
            },
            "a remote has",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                fs_err::create_dir_all(dir.join(".git/branches"))?;
                let target = dir.join("elsewhere");
                fs_err::write(&target, "ssh://git:TokCanary9@example.invalid/r.git\n")?;
                std::os::unix::fs::symlink(&target, dir.join(".git/branches/linked-branch"))?;
                Ok(())
            },
            "a remote has",
        ),
        (
            "alias:TokCanary9@example.invalid/r.git",
            |dir| git_in(dir, &["config", "url.ssh://git:.insteadOf", "alias:"]),
            "a remote has a user name, token or password",
        ),
        (
            "ssh://example.invalid/r.git",
            |dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "url.ssh://git:TokCanary9@example.invalid/.pushInsteadOf",
                        "ssh://example.invalid/",
                    ],
                )
            },
            "a `url.*.pushInsteadOf` rewrite",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                git_in(
                    dir,
                    &["config", "url.ssh://git:TokCanary9.insteadOf", "alias:"],
                )?;
                git_in(
                    dir,
                    &[
                        "config",
                        "remote.origin.url",
                        "alias:\nSuffix@example.invalid/r.git",
                    ],
                )
            },
            // A URL that does not parse fully names no remote.
            "a remote has a line break",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "submodule.lib.url",
                        "https://u:TokCanary9@example.invalid/lib.git",
                    ],
                )
            },
            "a submodule has",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "http.https://example.invalid/.extraHeader",
                        "Authorization: Bearer TokCanary9",
                    ],
                )
            },
            "`http.extraHeader` is set",
        ),
        (
            "https://example.invalid/plain.git",
            |dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "credential.https://u:TokCanary9@example.invalid.username",
                        "u",
                    ],
                )
            },
            "a `credential.*` section",
        ),
        (
            "https//u:TokCanary9@example.invalid/r.git",
            |_| Ok(()),
            "a remote is in a form",
        ),
    ];
    let said = "git:TokCanary9@example.invalid: Permission denied (publickey).\n\
                fatal: unable to access 'https://u:TokCanary9@example.invalid/r.git/'";
    for (remote, arrange, named) in cases {
        let dir = repository_with_credentials(remote)?;
        arrange(dir.path())?;
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start("git", &cwd, &HERMETIC).await,
            )
            .await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            ),
        ] {
            assert!(words.starts_with(WITHHELD), "{named}: {words}");
            assert!(words.contains(named), "{named}: {words}");
            assert!(!words.contains("TokCanary9"), "{words}");
            assert!(
                !words.contains("example.invalid"),
                "no URL is named: {words}"
            );
        }
    }
    Ok(())
}

/// A variable that makes git or gh print what it sends withholds their
/// words, named: git's trace targets, `GIT_CURL_VERBOSE`, gh's `GH_DEBUG`
/// and, for gh, its older `DEBUG`. One set to nothing, `0` or `false` is
/// off, and the `_REDACT` switches, which hide more, are no trace.
#[tokio::test]
async fn a_variable_that_makes_git_print_what_it_sends_withholds_its_words() -> anyhow::Result<()> {
    let dir = repository_with_credentials("https://example.invalid/r.git")?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Authentication failed for 'https://example.invalid/r.git/'";
    let words = |program: &'static str, name: &'static str, value: &'static str| {
        let cwd = cwd.clone();
        async move {
            let envs = [HERMETIC[0], HERMETIC[1], (name, value)];
            let found = at_start(program, &cwd, &envs).await;
            stderr(program, &cwd, said, &envs, found).await
        }
    };
    for name in [
        "GIT_TRACE",
        "GIT_TRACE_CURL",
        "GIT_TRACE2",
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
        "GIT_CURL_VERBOSE",
        "GH_DEBUG",
        "GCM_TRACE",
    ] {
        let words = words("git", name, "1").await;
        assert!(words.starts_with(WITHHELD), "{name}: {words}");
        assert!(words.contains(&format!("`{name}`")), "{name}: {words}");
    }
    assert!(words("gh", "DEBUG", "api").await.starts_with(WITHHELD));
    // A trace written to a path that is stderr is in git's words too,
    // whatever this process's own descriptor there is (a file, under a
    // test runner that sends stderr to one).
    for path in ["/dev/stderr", "/dev/fd/2", "/proc/self/fd/2"] {
        let words = words("git", "GIT_TRACE", path).await;
        assert!(words.starts_with(WITHHELD), "GIT_TRACE={path}: {words}");
    }
    // Git traces curl whenever `GIT_CURL_VERBOSE` is there, whatever it holds.
    for value in ["", "0", "false"] {
        let words = words("git", "GIT_CURL_VERBOSE", value).await;
        assert!(
            words.starts_with(WITHHELD),
            "GIT_CURL_VERBOSE={value}: {words}"
        );
    }
    assert_eq!(words("git", "DEBUG", "1").await, said, "DEBUG is gh's");
    for (name, value) in [
        ("GIT_TRACE", ""),
        ("GIT_TRACE", "0"),
        ("GIT_TRACE", "false"),
        ("GIT_TRACE", "/tmp/git-trace-that-git-would-make"),
        ("GIT_TRACE", "3"),
        ("GIT_TRACE2_EVENT", "af_unix:/tmp/trace.sock"),
        ("GIT_TRACE_REDACT", "1"),
        ("GIT_TRACE2_REDACT", "1"),
        ("GIT_TRACE2_PARENT_SID", "abc"),
        ("GCM_TRACE", "0"),
        ("GCM_TRACE", "/tmp/gcm-trace-that-gcm-would-make"),
        ("GCM_TRACE_SECRETS", "1"),
    ] {
        assert_eq!(words("git", name, value).await, said, "{name}={value}");
    }
    Ok(())
}

/// A `trace2` target in git's config makes git print what it runs, and with
/// `trace2.configParams` settings' values: on, it withholds git's words,
/// named by the setting; off, it does not.
#[tokio::test]
async fn a_trace2_target_in_git_s_config_withholds_its_words() -> anyhow::Result<()> {
    let said = "fatal: Authentication failed for 'https://example.invalid/r.git/'";
    // Git writes a target to stderr only for `1`, `2` or `true`; a file or
    // socket target takes nothing into git's words.
    for (value, withheld) in [
        ("2", true),
        ("1", true),
        ("TRUE", true),
        // A path to stderr is stderr.
        ("/dev/stderr", true),
        ("/dev/fd/2", true),
        ("9", false),
        ("/tmp/trace", false),
        ("af_unix:/tmp/trace.sock", false),
        ("0", false),
        ("false", false),
    ] {
        let dir = repository_with_credentials("https://example.invalid/r.git")?;
        git_in(dir.path(), &["config", "trace2.normalTarget", value])?;
        let cwd = dir.path().to_string_lossy().into_owned();
        let words = stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await,
        )
        .await;
        if withheld {
            assert!(words.starts_with(WITHHELD), "{value}: {words}");
            assert!(words.contains("`trace2.normalTarget`"), "{words}");
        } else {
            assert_eq!(words, said, "{value}");
        }
    }
    Ok(())
}

/// A remote that only global settings name (`remote.origin.prune`) has no
/// URL, which `remote get-url` refuses: it holds no credential, and git's
/// words pass rather than being withheld as unreadable.
#[tokio::test]
async fn a_remote_global_settings_name_without_a_url_holds_none() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    git_in(dir.path(), &["init", "-q"])?;
    let global = dir.path().join("global");
    fs_err::write(&global, "[remote \"origin\"]\n\tprune = true\n")?;
    let global = global.to_string_lossy().into_owned();
    let envs = [("GIT_CONFIG_GLOBAL", global.as_str()), HERMETIC[1]];
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: 'origin' does not appear to be a git repository";
    assert_eq!(
        stderr("git", &cwd, said, &envs, at_start("git", &cwd, &envs).await).await,
        said
    );
    assert_eq!(
        stderr_blocking(
            "git",
            &cwd,
            said,
            &envs,
            at_start_blocking("git", &cwd, &envs)
        ),
        said
    );
    Ok(())
}

/// The configuration read as git starts counts as much as the reading after
/// it fails: a credential taken out of a remote while git ran still
/// withholds what git said, which quotes it.
#[tokio::test]
async fn a_credential_taken_out_while_git_ran_still_withholds_its_words() -> anyhow::Result<()> {
    let dir = repository_with_credentials("https://u:RaceCanary9@example.invalid/r.git")?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let started = at_start("git", &cwd, &HERMETIC).await;
    git_in(
        dir.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/r.git",
        ],
    )?;
    let said = "fatal: unable to access 'https://u:RaceCanary9@example.invalid/r.git/'";
    let words = stderr("git", &cwd, said, &HERMETIC, started).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(!words.contains("RaceCanary9"), "{words}");
    // A remote defined in a legacy file, read before git starts, counts as
    // much as one in the config.
    let dir = repository_with_credentials("https://example.invalid/plain.git")?;
    fs_err::create_dir_all(dir.path().join(".git/remotes"))?;
    fs_err::write(
        dir.path().join(".git/remotes/legacy"),
        "URL: ssh://git:RaceCanary9@example.invalid/r.git\n",
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let started = at_start("git", &cwd, &HERMETIC).await;
    fs_err::remove_file(dir.path().join(".git/remotes/legacy"))?;
    let said = "git:RaceCanary9@example.invalid: Permission denied (publickey).";
    let words = stderr("git", &cwd, said, &HERMETIC, started).await;
    assert!(words.contains("a remote has"), "{words}");
    assert!(!words.contains("RaceCanary9"), "{words}");
    // A credential a rewrite puts together, the rewrite taken out while git
    // runs: what git used is read before it starts.
    let dir = repository_with_credentials("alias:RaceCanary9@example.invalid/repo.git")?;
    git_in(dir.path(), &["config", "url.ssh://git.insteadOf", "alias"])?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let started = at_start("git", &cwd, &HERMETIC).await;
    let blocking = at_start_blocking("git", &cwd, &HERMETIC);
    git_in(
        dir.path(),
        &["config", "--unset", "url.ssh://git.insteadOf"],
    )?;
    let said = "git:RaceCanary9@example.invalid: Permission denied (publickey).";
    for words in [
        stderr("git", &cwd, said, &HERMETIC, started).await,
        stderr_blocking("git", &cwd, said, &HERMETIC, blocking),
    ] {
        assert!(words.contains("a remote's URL as git uses it"), "{words}");
        assert!(!words.contains("RaceCanary9"), "{words}");
    }
    // Read clean at both ends, git's words pass.
    let words = stderr(
        "git",
        &cwd,
        "fatal: x",
        &HERMETIC,
        at_start("git", &cwd, &HERMETIC).await,
    )
    .await;
    assert_eq!(words, "fatal: x");
    Ok(())
}

/// When git cannot answer for the configuration, its words are withheld
/// rather than passed on unchecked; nothing said needs nothing withheld.
#[tokio::test]
async fn git_s_words_are_withheld_when_the_configuration_cannot_be_read() {
    let gone = "/nonexistent/river-pilot-credentials-test";
    let said = "fatal: Pw7Secret";
    for words in [
        stderr_blocking(
            "git",
            gone,
            said,
            &HERMETIC,
            at_start_blocking("git", gone, &HERMETIC),
        ),
        stderr(
            "git",
            gone,
            said,
            &HERMETIC,
            at_start("git", gone, &HERMETIC).await,
        )
        .await,
    ] {
        assert!(words.starts_with(WITHHELD), "{words}");
        assert!(words.contains("could not list"), "{words}");
        assert!(!words.contains("Pw7Secret"), "{words}");
    }
    assert_eq!(stderr("git", gone, "", &[], None).await, "");
    // Another program's words are only scrubbed.
    assert_eq!(
        stderr("rg", gone, "https://u:pw@example.invalid/x", &[], None).await,
        "https://example.invalid/x"
    );
}

/// A failure whose words are withheld is still told apart, as callers do
/// (not a repository, a merge queue, a rate limit): what the command said
/// is tested, never shown, in any form of the error.
#[tokio::test]
async fn a_withheld_failure_is_still_told_apart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let error = crate::workflow::run_within_env(
        &crate::credentials::Operation::new(),
        std::time::Duration::from_secs(30),
        "git",
        &cwd,
        &["rev-parse", "--is-inside-work-tree"],
        &[("GIT_TRACE", "1")],
    )
    .await
    .expect_err("not a repository");
    for shown in [format!("{error:#}"), format!("{error:?}")] {
        assert!(shown.contains(WITHHELD), "{shown}");
        assert!(!shown.contains("not a git repository"), "{shown}");
    }
    assert!(crate::workflow::command_says(&error, |said| {
        said.contains("not a git repository")
    }));
    assert!(!crate::workflow::command_says(&error, |said| said.contains("merge queue")));
    Ok(())
}

/// A fetch from a remote that lost its scheme's colon, which git reads as
/// a local path and quotes whole, says why its words are withheld and
/// never the password, written plainly or escaped so no `@` is left.
#[tokio::test]
async fn a_failed_fetch_from_a_url_that_lost_its_colon_withholds_its_words() -> anyhow::Result<()> {
    for remote in [
        "https//user:FetchCanary9@example.invalid/repo.git",
        "https//user:FetchCanary9%40example.invalid/repo.git",
    ] {
        let dir = repository_with_credentials(remote)?;
        let cwd = dir.path().to_string_lossy().into_owned();
        let error = crate::workflow::run_within_env(
            &crate::credentials::Operation::new(),
            std::time::Duration::from_secs(30),
            "git",
            &cwd,
            &["fetch", "origin"],
            &HERMETIC,
        )
        .await
        .expect_err("no such repository");
        for shown in [format!("{error:#}"), format!("{error:?}")] {
            assert!(shown.contains(WITHHELD), "{remote}: {shown}");
            assert!(!shown.contains("FetchCanary9"), "{remote}: {shown}");
        }
    }
    Ok(())
}

/// A rate limit gh reports is still named where gh's words are withheld,
/// in River Pilot's words, so a caller that keeps only the message (the PR
/// poller, the status board) still knows it.
#[tokio::test]
async fn a_rate_limit_is_named_where_gh_s_words_are_withheld() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = dir.path().join("gh");
    river_pilot_harness::fixture::executable(
        &gh,
        "#!/bin/sh\necho 'GraphQL: API rate limit exceeded for user ID 1.' >&2\nexit 1\n",
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let error = crate::workflow::run_within_env(
        &crate::credentials::Operation::new(),
        std::time::Duration::from_secs(30),
        &gh.to_string_lossy(),
        &cwd,
        &["api", "graphql"],
        &[("GH_DEBUG", "1")],
    )
    .await
    .expect_err("gh failed");
    let shown = format!("{error:#}");
    assert!(shown.contains(WITHHELD), "{shown}");
    assert!(!shown.contains("user ID 1"), "{shown}");
    assert!(crate::pr::rate_limited(&shown), "{shown}");
    Ok(())
}

/// A partial clone's remote, which `git remote -v` follows with its
/// filter, is read as any other: a plain one holds no credential.
#[tokio::test]
async fn a_partial_clone_s_remote_is_read_as_any_other() -> anyhow::Result<()> {
    let dir = repository_with_credentials("https://example.invalid/r.git")?;
    git_in(dir.path(), &["config", "remote.origin.promisor", "true"])?;
    git_in(
        dir.path(),
        &["config", "remote.origin.partialclonefilter", "blob:none"],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: could not fetch abc from promisor remote";
    assert_eq!(
        stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await
        )
        .await,
        said
    );
    // A token in it still withholds.
    git_in(
        dir.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://u:PromisorCanary9@example.invalid/r.git",
        ],
    )?;
    let words = stderr(
        "git",
        &cwd,
        said,
        &HERMETIC,
        at_start("git", &cwd, &HERMETIC).await,
    )
    .await;
    assert!(words.contains("a remote has"), "{words}");
    Ok(())
}

/// A URL can hold a line break and a tab, which `git remote -v` prints as
/// they are, so a piece of it can read as a remote's name: the message
/// that stands for git's words names no such piece, through either path.
#[tokio::test]
async fn a_url_split_over_lines_never_names_a_piece_of_itself() -> anyhow::Result<()> {
    let dir = repository_with_credentials("https://example.invalid/plain.git")?;
    git_in(
        dir.path(),
        &[
            "config",
            "remote.origin.url",
            "ssh://git:prefix\nSplitCanary9\t@example.invalid/r.git",
        ],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Could not read from remote repository.";
    for words in [
        stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await,
        )
        .await,
        stderr_blocking(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start_blocking("git", &cwd, &HERMETIC),
        ),
    ] {
        assert!(words.starts_with(WITHHELD), "{words}");
        assert!(!words.contains("SplitCanary9"), "{words}");
        assert!(!words.contains("prefix"), "{words}");
    }
    Ok(())
}

/// A withheld message never names a remote, submodule or branch, nor a
/// variable or setting the user named: a name is the user's own text, and
/// can hold or be a credential. Each is named by a canary, across every
/// kind of reason, through both paths, and in the setup detail serialized.
#[tokio::test]
async fn no_withheld_message_names_a_remote_submodule_or_branch() -> anyhow::Result<()> {
    const NAME: &str = "NameCanary9";
    type Arrange = Box<dyn Fn(&std::path::Path) -> anyhow::Result<()>>;
    let remote = |url: &'static str| -> Arrange {
        Box::new(move |dir| git_in(dir, &["remote", "add", NAME, url]))
    };
    let mut cases: Vec<(&str, Arrange)> = vec![
        (
            "a user part",
            remote("https://u:Tok1@example.invalid/r.git"),
        ),
        (
            "a query",
            remote("https://example.invalid/r.git?access_token=Tok2"),
        ),
        (
            "a line break",
            remote("ssh://git:prefix\nTok3@example.invalid/r.git"),
        ),
        (
            "an escape",
            remote("ssh://git@example.invalid%2Fother/r.git"),
        ),
        (
            "a transport's command",
            remote("ext::sshpass -p Tok4 ssh example.invalid %S /r.git"),
        ),
        (
            "a lost colon",
            remote("https//user:Tok5@example.invalid/r.git"),
        ),
        (
            "an scp-like password",
            remote("user:Tok6@example.invalid:team/r.git"),
        ),
        // The name is the password a rewrite puts together, while its
        // other URL holds a credential as written.
        (
            "a rewrite",
            Box::new(|dir| {
                for (key, value) in [
                    (
                        "remote.NameCanary9.url",
                        "alias:NameCanary9@example.invalid/r.git",
                    ),
                    (
                        "remote.NameCanary9.pushurl",
                        "https://u:Tok7@example.invalid/p.git",
                    ),
                    ("url.ssh://git.insteadOf", "alias"),
                ] {
                    git_in(dir, &["config", key, value])?;
                }
                Ok(())
            }),
        ),
        (
            "a submodule",
            Box::new(|dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "submodule.NameCanary9.url",
                        "https://u:Tok8@example.invalid/s.git",
                    ],
                )
            }),
        ),
        (
            "a branch's remote",
            Box::new(|dir| {
                git_in(
                    dir,
                    &[
                        "config",
                        "branch.NameCanary9.remote",
                        "https://example.invalid/r.git?t=Tok9",
                    ],
                )
            }),
        ),
        (
            "a legacy remote",
            Box::new(|dir| {
                let folder = dir.join(".git/remotes");
                fs_err::create_dir_all(&folder)?;
                fs_err::write(
                    folder.join(NAME),
                    "URL: https://u:Tok10@example.invalid/r.git\n",
                )?;
                Ok(())
            }),
        ),
        (
            "a trace2 target",
            Box::new(|dir| git_in(dir, &["config", "trace2.NameCanary9.eventTarget", "2"])),
        ),
    ];
    let said = "fatal: Could not read from remote repository.";
    for (kind, arrange) in cases.drain(..) {
        let dir = repository_with_credentials("https://example.invalid/plain.git")?;
        arrange(dir.path())?;
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start("git", &cwd, &HERMETIC).await,
            )
            .await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            ),
        ] {
            assert!(words.starts_with(WITHHELD), "{kind}: {words}");
            assert!(
                !words.to_lowercase().contains("namecanary9"),
                "{kind}: {words}"
            );
            let setup = crate::model::Setup {
                state: crate::model::SetupState::Failed,
                detail: words.clone(),
                reason: None,
            };
            let json = serde_json::to_string(&setup)?;
            assert!(
                !json.to_lowercase().contains("namecanary9"),
                "{kind}: {json}"
            );
        }
    }
    // A tracing variable the user named is said by its kind.
    let dir = repository_with_credentials("https://example.invalid/plain.git")?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let envs = [HERMETIC[0], HERMETIC[1], ("GIT_TRACE_NAMECANARY9", "1")];
    let words = stderr("git", &cwd, said, &envs, at_start("git", &cwd, &envs).await).await;
    assert!(words.starts_with(WITHHELD), "{words}");
    assert!(words.contains("a `GIT_TRACE_*` variable"), "{words}");
    assert!(!words.to_lowercase().contains("namecanary9"), "{words}");
    Ok(())
}

/// A command git runs through the shell can put a secret in git's words:
/// the shell's error starts with the whole command, and the command can
/// print what it was given. Each setting and variable git takes one from
/// withholds them, named by itself and never by its value, through both
/// paths.
#[tokio::test]
async fn a_command_git_runs_withholds_its_words() -> anyhow::Result<()> {
    let said = "sshpass -p CmdCanary9 ssh: 1: sshpass: not found\nfatal: Could not read from remote repository.";
    for (key, value, subject) in [
        (
            "core.sshCommand",
            "sshpass -p CmdCanary9 ssh",
            "`core.sshCommand`",
        ),
        ("core.askPass", "/opt/CmdCanary9/askpass", "`core.askPass`"),
        ("core.gitProxy", "proxy-with CmdCanary9", "`core.gitProxy`"),
        (
            "credential.helper",
            "!f() { echo password=CmdCanary9; }; f",
            "a `credential.*` helper",
        ),
        // A known helper with the switch that prints each password it finds.
        ("credential.helper", "netrc -d", "a `credential.*` helper"),
        ("credential.trace", "1", "`credential.trace`"),
    ] {
        let dir = repository_with_credentials("git@example.invalid:team/r.git")?;
        git_in(dir.path(), &["config", key, value])?;
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start("git", &cwd, &HERMETIC).await,
            )
            .await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            ),
        ] {
            assert!(words.starts_with(WITHHELD), "{key}: {words}");
            assert!(words.contains(subject), "{key}: {words}");
            assert!(!words.contains("CmdCanary9"), "{key}: {words}");
        }
    }
    let dir = repository_with_credentials("git@example.invalid:team/r.git")?;
    let cwd = dir.path().to_string_lossy().into_owned();
    for (name, value) in [
        ("GIT_SSH_COMMAND", "sshpass -p CmdCanary9 ssh"),
        ("GIT_SSH", "/opt/CmdCanary9/my-ssh"),
        ("GIT_ASKPASS", "/opt/CmdCanary9/askpass"),
        ("SSH_ASKPASS", "/opt/CmdCanary9/askpass"),
        ("GIT_PROXY_COMMAND", "proxy-with CmdCanary9"),
    ] {
        let envs = [HERMETIC[0], HERMETIC[1], (name, value)];
        for words in [
            stderr("git", &cwd, said, &envs, at_start("git", &cwd, &envs).await).await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &envs,
                at_start_blocking("git", &cwd, &envs),
            ),
        ] {
            assert!(words.starts_with(WITHHELD), "{name}: {words}");
            assert!(words.contains(&format!("`{name}`")), "{name}: {words}");
            assert!(!words.contains("CmdCanary9"), "{name}: {words}");
        }
    }
    Ok(())
}

/// A real fetch through an ssh command that holds a password: the shell
/// names the whole command when its program is missing, and the error says
/// why git's words are withheld instead.
#[tokio::test]
async fn a_failed_fetch_through_an_ssh_command_withholds_its_words() -> anyhow::Result<()> {
    let dir = repository_with_credentials("ssh://git@example.invalid/r.git")?;
    git_in(
        dir.path(),
        &[
            "config",
            "core.sshCommand",
            "no-such-sshpass-CmdCanary9 -p CmdCanary9 ssh",
        ],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let error = crate::workflow::run_within_env(
        &crate::credentials::Operation::new(),
        std::time::Duration::from_secs(30),
        "git",
        &cwd,
        &["ls-remote", "origin"],
        &HERMETIC,
    )
    .await
    .expect_err("no such program");
    for shown in [format!("{error:#}"), format!("{error:?}")] {
        assert!(shown.contains(WITHHELD), "{shown}");
        assert!(!shown.contains("CmdCanary9"), "{shown}");
    }
    Ok(())
}

/// After a failure, `ssh -G` reads ssh's own configuration for each host
/// the remotes reach over ssh (`-F`, `~/.ssh/config`, `Include`, `Match`
/// and the command's `-o` options applied), with the ssh command git runs,
/// and for each jump host: a debug `LogLevel`, a `ProxyCommand`, a
/// `LocalCommand` ssh may run, a `KnownHostsCommand` and a `Match exec`
/// withhold git's words, named by the setting, a jump host's own as much
/// as the remote's; so does a configuration `ssh -G` cannot read.
/// `ProxyJump` to a plain host, a `LocalCommand` ssh may not run and a
/// quieter `LogLevel` keep them. Both remote forms, both paths.
#[tokio::test]
async fn ssh_s_configuration_that_runs_or_prints_commands_withholds_git_s_words()
-> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let said = "ssh: Could not resolve hostname px.invalid: Name or service not known\nfatal: Could not read from remote repository.";
    for (settings, subject) in [
        ("LogLevel DEBUG1", Some("ssh's `LogLevel`")),
        (
            "ProxyCommand sshpass -p SshCanary9 ssh jump.invalid -W %h:%p",
            Some("ssh's `ProxyCommand`"),
        ),
        (
            "PermitLocalCommand yes\n  LocalCommand echo SshCanary9",
            Some("ssh's `LocalCommand`"),
        ),
        (
            "KnownHostsCommand /bin/echo SshCanary9",
            Some("ssh's `KnownHostsCommand`"),
        ),
        ("NoSuchSetting SshCanary9", Some("ssh's configuration")),
        (
            "Match exec \"echo SshCanary9 >/dev/null\"",
            Some("ssh's `Match exec`"),
        ),
        (
            "ProxyJump jump.invalid\nHost jump.invalid\n  ProxyCommand echo SshCanary9",
            Some("ssh's `ProxyCommand`"),
        ),
        (
            "ProxyJump git@jump.invalid:2200\nHost jump.invalid\n  LogLevel DEBUG2",
            Some("ssh's `LogLevel`"),
        ),
        ("ProxyJump jump.invalid", None),
        ("ProxyJump jump.invalid,second.invalid", None),
        ("LocalCommand echo SshCanary9", None),
        ("LogLevel VERBOSE", None),
        ("ProxyCommand none", None),
    ] {
        for remote in ["ssh://git@px.invalid/r.git", "git@px.invalid:team/r.git"] {
            let dir = repository_with_credentials(remote)?;
            let config = private_file(dir.path(), &format!("Host px.invalid\n  {settings}\n"))?;
            git_in(
                dir.path(),
                &["config", "core.sshCommand", &format!("ssh -F {config}")],
            )?;
            let cwd = dir.path().to_string_lossy().into_owned();
            for words in [
                stderr(
                    "git",
                    &cwd,
                    said,
                    &HERMETIC,
                    at_start("git", &cwd, &HERMETIC).await,
                )
                .await,
                stderr_blocking(
                    "git",
                    &cwd,
                    said,
                    &HERMETIC,
                    at_start_blocking("git", &cwd, &HERMETIC),
                ),
            ] {
                match subject {
                    Some(subject) => {
                        assert!(words.starts_with(WITHHELD), "{settings} {remote}: {words}");
                        assert!(words.contains(subject), "{settings} {remote}: {words}");
                        assert!(
                            !words.contains("SshCanary9"),
                            "{settings} {remote}: {words}"
                        );
                    }
                    None => assert_eq!(words, said, "{settings} {remote}"),
                }
            }
        }
    }
    Ok(())
}

/// A real `ls-remote` through a command ssh's configuration runs, at its
/// default `LogLevel`, that prints what it was given into git's words: a
/// `ProxyCommand`, and a `Match exec`, which `ssh -G` does not list. They
/// are withheld, named by the setting. Skipped where ssh is not installed,
/// or where the command's words do not reach git's.
#[tokio::test]
async fn a_failed_fetch_through_a_command_ssh_s_configuration_runs_withholds_its_words()
-> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    for (config, subject) in [
        (
            "Host px.invalid\n  ProxyCommand /bin/sh -c \"echo connecting with PxCanary9 >&2; exit 1\"\n",
            "ssh's `ProxyCommand`",
        ),
        (
            "Match exec \"echo checking with PxCanary9 >&2; true\"\n  LogLevel INFO\n",
            "ssh's `Match exec`",
        ),
    ] {
        let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
        let config_path = private_file(dir.path(), config)?;
        git_in(
            dir.path(),
            &[
                "config",
                "core.sshCommand",
                &format!("ssh -F {config_path}"),
            ],
        )?;
        let raw = std::process::Command::new("git")
            .args(["ls-remote", "origin"])
            .current_dir(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()?;
        if !String::from_utf8_lossy(&raw.stderr).contains("PxCanary9") {
            continue;
        }
        let cwd = dir.path().to_string_lossy().into_owned();
        let error = crate::workflow::run_within_env(
            &crate::credentials::Operation::new(),
            std::time::Duration::from_secs(30),
            "git",
            &cwd,
            &["ls-remote", "origin"],
            &HERMETIC,
        )
        .await
        .expect_err("the fetch fails");
        for shown in [format!("{error:#}"), format!("{error:?}")] {
            assert!(shown.contains(WITHHELD), "{subject}: {shown}");
            assert!(shown.contains(subject), "{subject}: {shown}");
            assert!(!shown.contains("PxCanary9"), "{subject}: {shown}");
        }
    }
    Ok(())
}

/// A `Match exec` that hangs, after a failure git may never have started
/// ssh for, stops reading ssh's configuration within its limit, and the
/// words are withheld, through both paths.
#[tokio::test]
async fn a_hanging_match_exec_withholds_git_s_words_within_its_limit() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
    let config = private_file(dir.path(), "Match exec \"sleep 20\"\n  LogLevel INFO\n")?;
    git_in(
        dir.path(),
        &["config", "core.sshCommand", &format!("ssh -F {config}")],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: ambiguous argument 'HEAD': unknown revision";
    let started = std::time::Instant::now();
    let blocking = {
        let cwd = cwd.clone();
        tokio::task::spawn_blocking(move || {
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            )
        })
    };
    let words = stderr(
        "git",
        &cwd,
        said,
        &HERMETIC,
        at_start("git", &cwd, &HERMETIC).await,
    )
    .await;
    let blocking = blocking.await?;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    for words in [words, blocking] {
        assert!(words.starts_with(WITHHELD), "{words}");
        assert!(words.contains("ssh's configuration"), "{words}");
    }
    Ok(())
}

/// A remote whose ssh host begins with `-`, which ssh could take for an
/// option, withholds git's words without running `ssh -G` at all; for a
/// host that does not, the same configuration's `Match exec` runs, once,
/// and withholds them itself.
#[tokio::test]
async fn a_host_that_begins_with_a_dash_is_never_handed_to_ssh() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let said = "fatal: strange hostname '-px.invalid' blocked";
    for (remote, probed) in [
        ("ssh://-px.invalid/r.git", false),
        ("ssh://git@px.invalid/r.git", true),
    ] {
        let dir = repository_with_credentials(remote)?;
        let marker = dir.path().join("ssh-probed");
        let config = private_file(
            dir.path(),
            &format!(
                "Match exec \"touch {}\"\n  LogLevel INFO\n",
                marker.display()
            ),
        )?;
        git_in(
            dir.path(),
            &["config", "core.sshCommand", &format!("ssh -F {config}")],
        )?;
        let cwd = dir.path().to_string_lossy().into_owned();
        let words = stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await,
        )
        .await;
        assert_eq!(marker.exists(), probed, "{remote}");
        if probed {
            assert!(words.starts_with(WITHHELD), "{remote}: {words}");
            assert!(words.contains("ssh's `Match exec`"), "{remote}: {words}");
        } else {
            assert!(words.starts_with(WITHHELD), "{remote}: {words}");
            assert!(words.contains("a remote's ssh host"), "{remote}: {words}");
            let blocking = stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            );
            assert!(blocking.starts_with(WITHHELD), "{remote}: {blocking}");
            assert!(!marker.exists(), "{remote}");
        }
    }
    Ok(())
}

/// ssh's configuration is read however git reaches ssh: for a remote in
/// git's scp-like form with an IPv6 address, and through a `GIT_SSH`
/// given as a relative path, as git runs it from the repository; one that
/// cannot be started withholds, as it may have started for git. Both
/// paths.
#[tokio::test]
async fn ssh_s_configuration_is_read_however_git_reaches_ssh() -> anyhow::Result<()> {
    let Some(ssh) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|folder| folder.join("ssh"))
        .find(|path| path.is_file())
    else {
        return Ok(());
    };
    let said = "fatal: Could not read from remote repository.";
    let runs = "Host *\n  ProxyCommand echo SshCanary9\n";
    let plain = "Host *\n  LogLevel INFO\n";
    for (remote, config, git_ssh, subject) in [
        (
            "git@[::1]:team/r.git",
            runs,
            None,
            Some("ssh's `ProxyCommand`"),
        ),
        ("git@[::1]:team/r.git", plain, None, None),
        (
            "ssh://git@px.invalid/r.git",
            runs,
            Some("./tools/ssh"),
            Some("ssh's `ProxyCommand`"),
        ),
        (
            "ssh://git@px.invalid/r.git",
            plain,
            Some("./tools/ssh"),
            None,
        ),
        (
            "ssh://git@px.invalid/r.git",
            plain,
            Some("/nonexistent/river-pilot-test/ssh"),
            Some("ssh's configuration"),
        ),
    ] {
        let dir = repository_with_credentials(remote)?;
        let config_path = private_file(dir.path(), config)?;
        if git_ssh.is_some() {
            // A wrapper named `ssh`, as a `GIT_SSH` is, that reads this
            // configuration.
            let tools = dir.path().join("tools");
            std::fs::create_dir(&tools)?;
            let wrapper = tools.join("ssh");
            // Written by a child process, so its start never meets a
            // descriptor this process holds open for writing (ETXTBSY).
            river_pilot_harness::fixture::executable(
                &wrapper,
                format!(
                    "#!/bin/sh\nexec '{}' -F '{config_path}' \"$@\"\n",
                    ssh.display()
                ),
            )?;
        } else {
            git_in(
                dir.path(),
                &[
                    "config",
                    "core.sshCommand",
                    &format!("ssh -F {config_path}"),
                ],
            )?;
        }
        let envs: Vec<(&str, &str)> = HERMETIC
            .iter()
            .copied()
            .chain(git_ssh.map(|program| ("GIT_SSH", program)))
            .collect();
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr("git", &cwd, said, &envs, at_start("git", &cwd, &envs).await).await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &envs,
                at_start_blocking("git", &cwd, &envs),
            ),
        ] {
            match subject {
                Some(subject) => {
                    assert!(words.starts_with(WITHHELD), "{remote} {git_ssh:?}: {words}");
                    assert!(words.contains(subject), "{remote} {git_ssh:?}: {words}");
                    assert!(
                        !words.contains("SshCanary9"),
                        "{remote} {git_ssh:?}: {words}"
                    );
                }
                None => assert_eq!(words, said, "{remote} {git_ssh:?}"),
            }
        }
    }
    Ok(())
}

/// A `Match exec` that leaves a process holding ssh's pipes open after ssh
/// exits stops reading ssh's configuration within its limit, through both
/// paths, and what it left running is stopped with it.
#[tokio::test]
async fn a_match_exec_that_keeps_ssh_s_pipes_open_is_stopped_within_its_limit() -> anyhow::Result<()>
{
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
    let marker = dir.path().join("left-running");
    let config = private_file(
        dir.path(),
        &format!(
            "Match exec \"(sleep 8; touch {}) & true\"\n  LogLevel INFO\n",
            marker.display()
        ),
    )?;
    git_in(
        dir.path(),
        &["config", "core.sshCommand", &format!("ssh -F {config}")],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Could not read from remote repository.";
    let started = std::time::Instant::now();
    let blocking = {
        let cwd = cwd.clone();
        tokio::task::spawn_blocking(move || {
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            )
        })
    };
    let words = stderr(
        "git",
        &cwd,
        said,
        &HERMETIC,
        at_start("git", &cwd, &HERMETIC).await,
    )
    .await;
    let blocking = blocking.await?;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    for words in [words, blocking] {
        assert!(words.starts_with(WITHHELD), "{words}");
    }
    // What the `Match exec` left would have made the marker at 8 s.
    tokio::time::sleep(std::time::Duration::from_secs(10).saturating_sub(started.elapsed())).await;
    assert!(!marker.exists(), "what the Match exec left kept running");
    Ok(())
}

/// A jump host is read in the configuration ssh reads, the last `-F` the
/// command gives: a `ProxyCommand` there withholds git's words though the
/// first `-F` holds none. Both paths.
#[tokio::test]
async fn a_jump_host_is_read_in_the_last_configuration_the_command_names() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
    let first = dir.path().join("ssh-config-first");
    std::fs::write(&first, "Host *\n  LogLevel INFO\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o600))?;
    }
    let last = private_file(
        dir.path(),
        "Host px.invalid\n  ProxyJump jump.invalid\nHost jump.invalid\n  ProxyCommand echo SshCanary9\n",
    )?;
    git_in(
        dir.path(),
        &[
            "config",
            "core.sshCommand",
            &format!("ssh -F {} -F {last}", first.display()),
        ],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Could not read from remote repository.";
    for words in [
        stderr(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start("git", &cwd, &HERMETIC).await,
        )
        .await,
        stderr_blocking(
            "git",
            &cwd,
            said,
            &HERMETIC,
            at_start_blocking("git", &cwd, &HERMETIC),
        ),
    ] {
        assert!(words.starts_with(WITHHELD), "{words}");
        assert!(words.contains("ssh's `ProxyCommand`"), "{words}");
    }
    Ok(())
}

/// A remote's `uploadpack` or `receivepack` other than git's own program
/// is a command git runs, which can print what it was given: it withholds
/// git's words, as a real fetch from a local repository through one that
/// prints a canary shows. Git's own, by name or path, does not.
#[tokio::test]
async fn a_remote_s_upload_or_receive_pack_withholds_git_s_words() -> anyhow::Result<()> {
    for value in [
        "git-upload-pack",
        "/usr/lib/git-core/git-upload-pack",
        "/opt/homebrew/bin/git-upload-pack",
    ] {
        let listing = format!("remote.origin.uploadpack\n{value}\0");
        assert_eq!(config_reasons(listing.as_bytes()), Vec::new(), "{value}");
    }
    for value in ["git-receive-pack", "/usr/bin/git-receive-pack"] {
        let listing = format!("remote.origin.receivepack\n{value}\0");
        assert_eq!(config_reasons(listing.as_bytes()), Vec::new(), "{value}");
    }
    for (key, value, subject) in [
        (
            "uploadpack",
            "sh -c 'echo PackCanary9'",
            "a remote's `uploadpack`",
        ),
        (
            "uploadpack",
            "/opt/x/my-upload-pack",
            "a remote's `uploadpack`",
        ),
        (
            "uploadpack",
            "git-upload-pack --strict",
            "a remote's `uploadpack`",
        ),
        (
            "receivepack",
            "sudo -u git git-receive-pack",
            "a remote's `receivepack`",
        ),
    ] {
        let listing = format!("remote.origin.{key}\n{value}\0");
        let named: Vec<String> = config_reasons(listing.as_bytes())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(named.len(), 1, "{value}: {named:?}");
        assert!(named[0].starts_with(subject), "{value}: {named:?}");
        assert!(!named[0].contains("PackCanary9"), "{value}: {named:?}");
    }
    let origin = tempfile::tempdir()?;
    git_in(origin.path(), &["init", "-q", "--bare"])?;
    let dir = repository_with_credentials(&origin.path().to_string_lossy())?;
    git_in(
        dir.path(),
        &[
            "config",
            "remote.origin.uploadpack",
            "/bin/sh -c \"echo packing with PackCanary9 >&2; exit 1\"",
        ],
    )?;
    let raw = std::process::Command::new("git")
        .args(["fetch", "origin"])
        .current_dir(dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()?;
    assert!(
        String::from_utf8_lossy(&raw.stderr).contains("PackCanary9"),
        "the upload-pack command's words reach git's"
    );
    let cwd = dir.path().to_string_lossy().into_owned();
    let error = crate::workflow::run_within_env(
        &crate::credentials::Operation::new(),
        std::time::Duration::from_secs(30),
        "git",
        &cwd,
        &["fetch", "origin"],
        &HERMETIC,
    )
    .await
    .expect_err("the upload-pack command fails");
    for shown in [format!("{error:#}"), format!("{error:?}")] {
        assert!(shown.contains(WITHHELD), "{shown}");
        assert!(shown.contains("a remote's `uploadpack`"), "{shown}");
        assert!(!shown.contains("PackCanary9"), "{shown}");
    }
    Ok(())
}

/// A remote changed from ssh to https while git ran still had git reach
/// the ssh host first: its configuration, as the reading before the
/// command found it, is read too, and a `ProxyCommand` there withholds.
/// Both paths.
#[tokio::test]
async fn a_remote_changed_while_git_ran_still_has_its_ssh_host_read() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
    let config = private_file(
        dir.path(),
        "Host px.invalid\n  ProxyCommand echo SshCanary9\n",
    )?;
    git_in(
        dir.path(),
        &["config", "core.sshCommand", &format!("ssh -F {config}")],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let before = at_start("git", &cwd, &HERMETIC).await;
    let before_blocking = at_start_blocking("git", &cwd, &HERMETIC);
    git_in(
        dir.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/r.git",
        ],
    )?;
    git_in(dir.path(), &["config", "--unset", "core.sshCommand"])?;
    let said = "fatal: Could not read from remote repository.";
    for words in [
        stderr("git", &cwd, said, &HERMETIC, before).await,
        stderr_blocking("git", &cwd, said, &HERMETIC, before_blocking),
    ] {
        assert!(words.starts_with(WITHHELD), "{words}");
        assert!(words.contains("ssh's `ProxyCommand`"), "{words}");
    }
    Ok(())
}

/// Reading ssh's configuration cancelled before its limit, as an
/// operation with a shorter one of its own does, stops what a `Match exec`
/// started too, not ssh alone.
#[tokio::test]
async fn a_cancelled_ssh_check_stops_what_its_match_exec_started() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@px.invalid/r.git")?;
    let marker = dir.path().join("left-running");
    let config = private_file(
        dir.path(),
        &format!(
            "Match exec \"(sleep 3; touch {}) & sleep 30\"\n  LogLevel INFO\n",
            marker.display()
        ),
    )?;
    git_in(
        dir.path(),
        &["config", "core.sshCommand", &format!("ssh -F {config}")],
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Could not read from remote repository.";
    let before = at_start("git", &cwd, &HERMETIC).await;
    let started = std::time::Instant::now();
    let cut = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        stderr("git", &cwd, said, &HERMETIC, before),
    )
    .await;
    assert!(cut.is_err(), "the check outlived the operation's limit");
    // What the `Match exec` started would have made the marker at 3 s.
    tokio::time::sleep(std::time::Duration::from_secs(5).saturating_sub(started.elapsed())).await;
    assert!(!marker.exists(), "what the Match exec started kept running");
    Ok(())
}

/// ssh prints the account it logs in as (`user@host: Permission
/// denied`): one ssh's configuration gives that is not a plain account
/// name withholds git's words; a plain one does not. Both paths.
#[tokio::test]
async fn an_ssh_user_that_is_not_a_plain_account_withholds_git_s_words() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let said = "Permission denied (publickey).\nfatal: Could not read from remote repository.";
    for (user, withheld) in [("git:SshCanary9", true), ("git", false)] {
        let dir = repository_with_credentials("ssh://px.invalid/r.git")?;
        let config = private_file(dir.path(), &format!("Host px.invalid\n  User {user}\n"))?;
        git_in(
            dir.path(),
            &["config", "core.sshCommand", &format!("ssh -F {config}")],
        )?;
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start("git", &cwd, &HERMETIC).await,
            )
            .await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            ),
        ] {
            if withheld {
                assert!(words.starts_with(WITHHELD), "{user}: {words}");
                assert!(words.contains("ssh's `User`"), "{user}: {words}");
                assert!(!words.contains("SshCanary9"), "{user}: {words}");
            } else {
                assert_eq!(words, said, "{user}");
            }
        }
    }
    Ok(())
}

/// Writes `text` to a file ssh reads in `dir`, private as ssh wants its
/// configuration, and gives its path.
fn private_file(dir: &std::path::Path, text: &str) -> anyhow::Result<String> {
    let path = dir.join("ssh-config");
    std::fs::write(&path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(path.to_string_lossy().into_owned())
}

/// ssh's debug output prints the proxy command its config runs, password
/// and all, into git's words: a real `ls-remote` through `ssh -v` and
/// through `LogLevel=debug1` says why git's words are withheld instead.
/// Skipped where ssh is not installed, or prints no such line.
#[tokio::test]
async fn ssh_s_debug_output_withholds_git_s_words() -> anyhow::Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = repository_with_credentials("ssh://git@proxied.invalid/r.git")?;
    let config = dir.path().join("ssh-config");
    std::fs::write(
        &config,
        "Host proxied.invalid\n  ProxyCommand false --password=PxCanary9 %h\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))?;
    }
    let config = config.to_string_lossy().into_owned();
    let cwd = dir.path().to_string_lossy().into_owned();
    for command in [
        format!("ssh -F {config} -v"),
        format!("ssh -F {config} -o LogLevel=debug1"),
    ] {
        let raw = std::process::Command::new("git")
            .args(["ls-remote", "origin"])
            .current_dir(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_SSH_COMMAND", &command)
            .output()?;
        if !String::from_utf8_lossy(&raw.stderr).contains("PxCanary9") {
            // This ssh prints no proxy command: nothing to withhold.
            continue;
        }
        let envs = [
            HERMETIC[0],
            HERMETIC[1],
            ("GIT_SSH_COMMAND", command.as_str()),
        ];
        let error = crate::workflow::run_within_env(
            &crate::credentials::Operation::new(),
            std::time::Duration::from_secs(30),
            "git",
            &cwd,
            &["ls-remote", "origin"],
            &envs,
        )
        .await
        .expect_err("the proxy command fails");
        for shown in [format!("{error:#}"), format!("{error:?}")] {
            assert!(shown.contains(WITHHELD), "{command}: {shown}");
            assert!(!shown.contains("PxCanary9"), "{command}: {shown}");
        }
    }
    Ok(())
}

/// A plain `ssh` with the options a multi-account setup uses, the ssh
/// programs `GIT_SSH` names, and the common credential helpers keep git's
/// words; anything outside them (another option, a quoted or `$` word, a
/// missing value, another program or helper) withholds them.
#[test]
fn only_a_plain_ssh_or_a_known_helper_keeps_git_s_words() {
    for command in [
        "ssh",
        "/usr/bin/ssh",
        "ssh -i ~/.ssh/id_work -o IdentitiesOnly=yes",
        "/usr/bin/ssh -F /home/me/.ssh/config -p 2222 -4",
        "ssh -6 -o IdentityFile=/home/me/.ssh/key",
        "ssh -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/dev/null -o BatchMode=yes",
        "ssh -o StrictHostKeyChecking=ask -o LogLevel=VERBOSE",
        "ssh -oStrictHostKeyChecking=no -q -T",
        "ssh -o IdentitiesOnly=Yes -o BatchMode=NO",
        "ssh -o ConnectTimeout=10 -o ServerAliveInterval=30 -o ServerAliveCountMax=3 -o ConnectionAttempts=2",
        "ssh -o PasswordAuthentication=no -o PubkeyAuthentication=yes",
        "ssh -o PreferredAuthentications=publickey,keyboard-interactive -o LogLevel=ERROR",
        "ssh -o AddKeysToAgent=yes -o IdentityAgent=~/.1password/agent.sock",
        "ssh -o ControlMaster=auto -o ControlPath=~/.ssh/cm-%r@%h:%p -o ControlPersist=10m",
        "ssh -o CertificateFile=~/.ssh/id-cert.pub -i $HOME/.ssh/id_work",
        "ssh -oIdentityFile=$HOME/.ssh/key",
    ] {
        assert!(plain_ssh(command), "{command}");
        let listing = format!("core.sshcommand\n{command}\0");
        assert_eq!(config_reasons(listing.as_bytes()), Vec::new(), "{command}");
        assert_eq!(
            command_variable("GIT_SSH_COMMAND", command),
            None,
            "{command}"
        );
    }
    for command in [
        "ssh -i /a -o ProxyCommand=nc",
        "ssh -l git",
        "ssh -i '/path with space'",
        "ssh -i \"/home/me/key\"",
        "ssh -i `cat /x`",
        "ssh -i /a; echo x",
        "ssh -i /a | tee",
        "ssh -i /a && x",
        "ssh -i",
        "ssh -p 22a",
        "ssh -p",
        "ssh -o IdentitiesOnly=maybe",
        "ssh -o BatchMode",
        "ssh -i /a\\ b",
        "sshpass -p secret ssh",
        "ssh2 -i /a",
        "bin/ssh",
        "/usr/bin/sshpass",
        "ssh -i $SECRET/key",
        "ssh -i ${HOME}/key",
        "ssh -i /a$HOME/key",
        "ssh -oProxyCommand=nc",
        "ssh -o LogLevel=LOUD",
        "ssh -o ConnectTimeout=ten",
        "ssh -o PreferredAuthentications=publickey,secret",
        "ssh -o AddKeysToAgent=$HOME/x",
        "ssh -o",
        "ssh -o=",
        "ssh -q -x",
        // ssh's debug output, which prints the commands its config runs.
        "ssh -v",
        "ssh -vv",
        "ssh -vvv",
        "ssh -F /home/me/.ssh/config -v",
        "ssh -o LogLevel=debug1",
        "ssh -oLogLevel=DEBUG3",
        "ssh -o LogLevel=debug",
    ] {
        assert!(!plain_ssh(command), "{command}");
        let listing = format!("core.sshcommand\n{command}\0");
        let named: Vec<String> = config_reasons(listing.as_bytes())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(named.len(), 1, "{command}: {named:?}");
        assert!(
            named[0].starts_with("`core.sshCommand` is set"),
            "{command}: {named:?}"
        );
        assert_eq!(
            command_variable("GIT_SSH_COMMAND", command),
            Some("`GIT_SSH_COMMAND`")
        );
    }
    for program in ["ssh", "/usr/bin/ssh", "plink", "C:/Tools/tortoiseplink"] {
        assert_eq!(command_variable("GIT_SSH", program), None, "{program}");
    }
    for program in ["/usr/local/bin/my-ssh", "sshpass", "/opt/ssh/wrapper"] {
        assert_eq!(
            command_variable("GIT_SSH", program),
            Some("`GIT_SSH`"),
            "{program}"
        );
    }
    for helper in [
        "osxkeychain",
        "store",
        "store --file ~/.git-credentials",
        "cache --timeout=3600",
        "libsecret",
        "manager",
        "manager-core",
        "wincred",
        "/usr/local/share/gcm-core/git-credential-manager",
        "/usr/lib/git-core/git-credential-libsecret",
        "!/usr/bin/gh auth git-credential",
        "!/opt/homebrew/bin/gh auth git-credential",
        "!gh auth git-credential",
        "!/opt/homebrew/bin/glab auth git-credential",
        "!glab auth git-credential",
        "oauth",
        "/usr/bin/git-credential-oauth",
        "netrc -f /home/me/.netrc",
        "netrc -k --file=/home/me/.netrc",
        "cache --timeout 3600 --socket /run/user/1000/git/socket",
        "store --file=/home/me/.git-credentials",
    ] {
        assert!(known_helper(helper), "{helper}");
        let listing = format!(
            "credential.helper\n{helper}\0credential.https://github.com.helper\n{helper}\0"
        );
        assert_eq!(config_reasons(listing.as_bytes()), Vec::new(), "{helper}");
    }
    for helper in [
        "!f() { echo password=x; }; f",
        "!/usr/bin/gh auth git-credential --extra",
        "!/usr/bin/pass show git",
        "!sh -c x",
        "my-helper",
        "/opt/bin/my-helper",
        "store --file $HOME/x",
        "bin/git-credential-store",
        // Shell syntax around an allowed name.
        "!$(printf${IFS}HelperCanary9>&2)/gh auth git-credential",
        "!/usr/bin/gh auth git-credential; echo x",
        "!/opt/(x)/gh auth git-credential",
        "!aws codecommit credential-helper $@",
        "!/opt/bin/glab auth git-credential --token x",
        "!relative/gh auth git-credential",
        "store --file /a(b",
        "/usr/lib/git-core/git-credential-store\t--file x",
        // A switch that prints what a helper finds, or any it does not
        // know, on a known helper.
        "netrc -d",
        "netrc --debug",
        "netrc -v",
        "netrc -f /home/me/.netrc -d",
        "netrc -g gpg2",
        "netrc -f",
        "netrc -f -d",
        "netrc -k=1",
        "cache --timeout ten",
        "cache --timeout",
        "store --file",
        "store --file=",
        "osxkeychain --verbose",
        "oauth -verbose",
        "manager --trace",
    ] {
        assert!(!known_helper(helper), "{helper}");
        let listing = format!("credential.helper\n{helper}\0");
        let named: Vec<String> = config_reasons(listing.as_bytes())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(named.len(), 1, "{helper}: {named:?}");
        assert!(
            named[0].starts_with("a `credential.*` helper is set"),
            "{helper}: {named:?}"
        );
    }
    // A helper reset to nothing, as `credential.helper=` does, names nothing.
    assert_eq!(config_reasons(b"credential.helper\n\0"), Vec::new());
    // The askpass programs desktops and git set keep git's words, by name
    // or by absolute path; anything else, an argument included, does not.
    for askpass in [
        "ksshaskpass",
        "/usr/bin/ksshaskpass",
        "/usr/lib/ssh/ssh-askpass",
        "/usr/lib/ssh/x11-ssh-askpass",
        "/usr/libexec/openssh/gnome-ssh-askpass",
        "/usr/lib/openssh/ssh-askpass-gnome",
        "/usr/bin/lxqt-openssh-askpass",
        "/usr/lib/seahorse/seahorse-ssh-askpass",
        "/usr/lib/git-core/git-gui--askpass",
        "/usr/local/share/gcm-core/git-credential-manager",
    ] {
        assert!(known_askpass(askpass), "{askpass}");
        assert_eq!(command_variable("SSH_ASKPASS", askpass), None, "{askpass}");
        assert_eq!(command_variable("GIT_ASKPASS", askpass), None, "{askpass}");
        let listing = format!("core.askpass\n{askpass}\0");
        assert_eq!(config_reasons(listing.as_bytes()), Vec::new(), "{askpass}");
    }
    for askpass in [
        "/usr/bin/ksshaskpass --secret",
        "ksshaskpass x",
        "/usr/bin/ksshaskpass;echo",
        "/opt/bin/my-askpass",
        "bin/ksshaskpass",
        "$HOME/ksshaskpass",
        "'/usr/bin/ksshaskpass'",
    ] {
        assert!(!known_askpass(askpass), "{askpass}");
        assert_eq!(
            command_variable("SSH_ASKPASS", askpass),
            Some("`SSH_ASKPASS`"),
            "{askpass}"
        );
        assert_eq!(
            command_variable("GIT_ASKPASS", askpass),
            Some("`GIT_ASKPASS`"),
            "{askpass}"
        );
        let listing = format!("core.askpass\n{askpass}\0");
        let named: Vec<String> = config_reasons(listing.as_bytes())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(named.len(), 1, "{askpass}: {named:?}");
        assert!(
            named[0].starts_with("`core.askPass` is set"),
            "{askpass}: {named:?}"
        );
    }
}

/// A variable git takes a command or trace target from withholds git's
/// words whatever its bytes: a value that is not UTF-8, which git still
/// hands on, is one this cannot read.
#[cfg(unix)]
#[test]
fn a_variable_that_is_not_utf8_withholds_git_s_words() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let bytes = |text: &[u8]| OsString::from_vec(text.to_vec());
    for (name, subject) in [
        ("GIT_SSH_COMMAND", "`GIT_SSH_COMMAND`"),
        ("GIT_SSH", "`GIT_SSH`"),
        ("GIT_ASKPASS", "`GIT_ASKPASS`"),
        ("SSH_ASKPASS", "`SSH_ASKPASS`"),
        ("GIT_PROXY_COMMAND", "`GIT_PROXY_COMMAND`"),
        ("GIT_TRACE", "`GIT_TRACE`"),
        ("GH_DEBUG", "`GH_DEBUG`"),
    ] {
        let value = bytes(b"printf ByteCanary9 >&2; exit 1 #\xff");
        let named: Vec<String> =
            env_reasons("git", [(OsString::from(name), value)].into_iter(), &[])
                .iter()
                .map(ToString::to_string)
                .collect();
        assert!(
            named.iter().any(|n| n.starts_with(subject)),
            "{name}: {named:?}"
        );
        assert!(
            named.iter().all(|n| !n.contains("ByteCanary9")),
            "{name}: {named:?}"
        );
    }
    // A plain ssh, as bytes that are UTF-8, keeps them.
    let plain = env_reasons(
        "git",
        [(
            OsString::from("GIT_SSH_COMMAND"),
            bytes(b"ssh -i /home/me/.ssh/key"),
        )]
        .into_iter(),
        &[],
    );
    assert_eq!(plain, Vec::new());
    // A name that is not UTF-8 is none git reads.
    let other = env_reasons(
        "git",
        [(bytes(b"GIT_SSH\xff"), bytes(b"x"))].into_iter(),
        &[],
    );
    assert_eq!(other, Vec::new());
}

/// A `credential.*` user name, which git prints in the URL it asks a
/// password for and which can be a token, withholds git's words, named by
/// the kind of setting, never its value, through both paths.
#[tokio::test]
async fn a_credential_user_name_withholds_git_s_words() -> anyhow::Result<()> {
    let said = "fatal: could not read Password for 'http://UserCanary9@example.invalid': terminal prompts disabled";
    for key in [
        "credential.username",
        "credential.https://example.invalid.username",
    ] {
        let dir = repository_with_credentials("https://example.invalid/r.git")?;
        git_in(dir.path(), &["config", key, "UserCanary9"])?;
        let cwd = dir.path().to_string_lossy().into_owned();
        for words in [
            stderr(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start("git", &cwd, &HERMETIC).await,
            )
            .await,
            stderr_blocking(
                "git",
                &cwd,
                said,
                &HERMETIC,
                at_start_blocking("git", &cwd, &HERMETIC),
            ),
        ] {
            assert!(words.starts_with(WITHHELD), "{key}: {words}");
            assert!(
                words.contains("a `credential.*` user name"),
                "{key}: {words}"
            );
            assert!(!words.contains("UserCanary9"), "{key}: {words}");
        }
    }
    // Set to nothing, as a reset does, it names nothing.
    assert_eq!(config_reasons(b"credential.username\n\0"), Vec::new());
    Ok(())
}

/// A configuration larger than a pipe holds is read as git writes it, so
/// the reading never stalls. A reading that stalled would end at
/// `CONFIG_LIMIT` unread, and a configuration not read withholds the words:
/// they come through only when every reading finished. How long the
/// readings took is not checked, so a slow machine cannot fail it.
#[test]
fn a_large_configuration_is_read_without_stalling() -> anyhow::Result<()> {
    let dir = repository_with_credentials("https://example.invalid/r.git")?;
    let mut config = fs_err::read_to_string(dir.path().join(".git/config"))?;
    for remote in 0..20 {
        config.push_str(&format!(
            "[remote \"padding{remote}\"]\n\turl = https://example.invalid/{}.git\n",
            "p".repeat(10_000)
        ));
    }
    fs_err::write(dir.path().join(".git/config"), config)?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let said = "fatal: Could not resolve host: example.invalid";
    let words = stderr_blocking(
        "git",
        &cwd,
        said,
        &HERMETIC,
        at_start_blocking("git", &cwd, &HERMETIC),
    );
    assert_eq!(words, said);
    Ok(())
}

/// Stdout is data: a remote's URL is read as git printed it, and the
/// repository it names compares equal to the one named without credentials,
/// whatever the path holds. A diff of a file whose name holds a password
/// keeps its hunks.
#[tokio::test]
async fn data_is_read_as_git_printed_it() -> anyhow::Result<()> {
    let remote = "https://user:foobar@example.invalid/foobar.git";
    let dir = repository_with_credentials(remote)?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let url = crate::workflow::run(
        &crate::credentials::Operation::new(),
        "git",
        &cwd,
        &["remote", "get-url", "origin"],
    )
    .await?;
    assert_eq!(url, remote);
    assert_eq!(
        repository(&url),
        repository("https://example.invalid/foobar.git")
    );
    assert_eq!(
        repository(&url).as_deref(),
        Some("https://example.invalid/foobar.git")
    );

    let dir = repository_with_credentials("https://user:pass@example.invalid/r.git")?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir.path())
            .status()
    };
    fs_err::write(dir.path().join("password.rs"), "one\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "init"])?;
    fs_err::write(dir.path().join("password.rs"), "two\n")?;
    let diff = serde_json::to_value(crate::thread_diff::read(&cwd).await?)?;
    let text = diff.to_string();
    assert!(text.contains("password.rs"), "{text}");
    assert!(text.contains("\"+two\""), "the file's hunk is read: {text}");
    Ok(())
}

/// Text with any characters around its URLs is kept or sent whole: a work
/// log entry and an error answered to a window or a linked host.
#[test]
fn text_around_a_url_can_be_any_character() -> anyhow::Result<()> {
    let text = "Cannot access “https://user:ProbeSecret9@example.invalid/repo.git” — é";
    let refusal = crate::errors::refusal(&anyhow::anyhow!(text));
    assert_eq!(
        refusal,
        "Cannot access “https://example.invalid/repo.git” — é"
    );
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Thread",
        crate::model::Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.journal(&id, "setup", text, serde_json::json!({}))?;
    let kept: String = store.conn.query_row(
        "SELECT text FROM journal WHERE thread_id=?1 AND kind='setup'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(kept, refusal);
    Ok(())
}

/// A setup detail is written without credentials wherever it is serialized:
/// stored, sent to a window or phone, or synced to a linked host.
#[test]
fn a_setup_detail_serializes_without_credentials() {
    let setup = crate::model::Setup {
        state: crate::model::SetupState::Failed,
        detail: "git fetch failed: unable to access 'https://u:secret@h/r.git?t=secret/'".into(),
        reason: None,
    };
    let json = serde_json::to_string(&setup).unwrap();
    assert!(!json.contains("secret"), "{json}");
    assert!(json.contains("https://h/r.git"), "{json}");
}

/// Git and gh run only where their words are redacted: a new place that
/// starts one directly fails here. Run them through `workflow::run` (or
/// `run_within`), or redact their stderr with `credentials::stderr` before
/// making a message of it, and list the place below.
#[test]
fn git_and_gh_start_only_where_their_output_is_redacted() -> anyhow::Result<()> {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = manifest.join("..");
    let tauri = manifest.join("../../apps/desktop/src-tauri/src");
    let patterns = [
        "Command::new(\"git\")",
        "Command::new(\"gh\")",
        "command(\"git\")",
        "command(\"gh\")",
        "grouped(\"git\")",
        "grouped(\"gh\")",
        "Grouped::new(\"git\")",
        "Grouped::new(\"gh\")",
    ];
    let mut found = std::collections::BTreeMap::new();
    let mut stack = vec![crates, tauri];
    while let Some(dir) = stack.pop() {
        for entry in fs_err::read_dir(&dir)? {
            let path = entry?.path();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                if !matches!(name.as_str(), "target" | "tests" | "node_modules") {
                    stack.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") || name.ends_with("_tests.rs") {
                continue;
            }
            let text = fs_err::read_to_string(&path)?;
            let count = patterns
                .iter()
                .map(|p| text.matches(p).count())
                .sum::<usize>();
            if count > 0 {
                found.insert(name, count);
            }
        }
    }
    let allowed: std::collections::BTreeMap<String, usize> = [
        // The redaction's own read of the remotes.
        ("credentials.rs", 2),
        ("migrate.rs", 1),
        // `onboard doctor` asks gh, in no repository, whether it is signed
        // in and can read a repo: it reads the exit status alone, and none
        // of gh's words reach a message.
        ("onboarding.rs", 2),
        ("thread_diff.rs", 2),
    ]
    .into_iter()
    .map(|(name, count)| (name.to_owned(), count))
    .collect();
    assert_eq!(found, allowed);
    Ok(())
}

/// A seeded xorshift walk, so a failure names the round that made it.
struct Walk(u64);

impl Walk {
    fn below(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as usize
    }

    /// Up to `most` of any characters, multi-byte ones and those URLs hold
    /// among them.
    fn noise(&mut self, most: usize) -> String {
        const ALPHABET: &str =
            "aZ09 .,;:'\"()[]{}<>!?#&=@%+-_~/\t\n\\é“”«»\u{a0}\u{2009}中😀\u{0}\u{7f}";
        let alphabet: Vec<char> = ALPHABET.chars().collect();
        let count = self.below(most + 1);
        (0..count)
            .map(|_| alphabet[self.below(alphabet.len())])
            .collect::<String>()
            // Not another URL made of the noise.
            .replace("://", "")
    }

    /// The canary, with noise a credential's place can hold beside it: no
    /// whitespace, which ends a URL, and no `/` or `@`, which end a user
    /// part.
    fn secret(&mut self, canary: &str) -> String {
        let noise: String = self
            .noise(4)
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '/' | '@'))
            .collect();
        if self.below(2) == 0 {
            format!("{noise}{canary}")
        } else {
            format!("{canary}{noise}")
        }
    }
}

/// Any UTF-8 around URLs whose user parts, passwords, queries and
/// fragments hold a canary token, alone or overlapping another
/// secret: nothing panics, no piece of the canary four characters long or
/// longer comes out, and text with no credential in it comes back as it
/// went in.
#[test]
fn any_text_is_scrubbed_without_panicking_or_leaking() {
    const CANARY: &str = "Cnry3Pr0p";
    let pieces: Vec<&str> = (4..=CANARY.len())
        .flat_map(|len| (0..=CANARY.len() - len).map(move |at| &CANARY[at..at + len]))
        .collect();
    let leaked = |out: &str| pieces.iter().find(|piece| out.contains(**piece)).copied();
    let mut walk = Walk(0x9e37_79b9_7f4a_7c15);
    let schemes = [
        "https", "http", "ssh", "git+ssh", "ftp", "git", "HTTPS", "x-y.z",
    ];
    for round in 0..6000 {
        let scheme = schemes[walk.below(schemes.len())];
        let host = ["example.invalid", "h", "[::1]:22", "127.0.0.1:9"][walk.below(4)];
        // A path as a URL holds it: no whitespace, which ends a URL.
        let path: String = walk
            .noise(6)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let path = format!("/{path}");
        let secret = walk.secret(CANARY);
        // A second secret that shares a piece of the canary, so the two
        // overlap where they occur.
        let other = format!(
            "{}{}",
            &CANARY[walk.below(5)..],
            walk.noise(3).replace(char::is_whitespace, "")
        );
        // An ssh URL's plain user name is an account, kept on purpose: the
        // canary stands alone as a user only where a user can be a token.
        let ssh = scheme.contains("ssh");
        let url = match walk.below(9) {
            0 => format!("{scheme}://user:{secret}@{host}{path}"),
            1 if ssh => format!("{scheme}://git:{secret}@{host}{path}"),
            1 => format!("{scheme}://{secret}@{host}{path}"),
            2 => format!("{scheme}://u:x-oauth-basic@{host}{path}?t={secret}"),
            3 => format!("{scheme}://{host}{path}?a=1&token={secret}"),
            4 => format!("{scheme}://{host}{path}#{secret}"),
            5 => format!("{scheme}://{host}{path}?{secret}"),
            6 => format!("{scheme}://user:{secret}@{host}{path}?k={other}"),
            // An escape that is not UTF-8 beside it, or the canary twice
            // over, overlapping itself where it occurs.
            7 if walk.below(2) == 0 => format!("{scheme}://user:%FF{secret}%C3@{host}{path}"),
            7 => format!("{scheme}://user:{secret}{secret}@{host}{path}"),
            _ => format!("{scheme}://{host}{path}#a&{secret}"),
        };
        let separator = [" ", "\n", "\t", "\u{a0} "][walk.below(4)];
        // The URL as git quotes it, and inside another URL's run.
        let text = format!(
            "{}{separator}{url}{separator}'{url}'{separator}[{scheme}://example.invalid/r]({url}){separator}{}",
            walk.noise(12),
            walk.noise(12)
        );
        let scrubbed = scrub(&text);
        assert_eq!(
            leaked(&scrubbed),
            None,
            "round {round}: {text:?} became {scrubbed:?}"
        );
        // Every other function a remote's text reaches holds too.
        let _ = repository(&text);
        let _ = repository(&url);
        let _ = crate::errors::refusal(&anyhow::anyhow!(text.clone()));

        let clean = walk.noise(40);
        if !clean.contains("://") {
            assert_eq!(scrub(&clean), clean, "round {round}");
        }
        let plain_path: String = walk
            .noise(6)
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '?' | '#' | '@' | ':'))
            .collect();
        let plain = format!("{clean} {scheme}://{host}/{plain_path} {clean}");
        if !clean.contains("://") {
            assert_eq!(scrub(&plain), plain, "round {round}");
        }
        let _ = repository(&clean);
        let _ = config_reasons(format!("remote.origin.url\n{clean}\0").as_bytes());
        let _ = config_reasons(clean.as_bytes());
    }
}

/// A stand-in `git` first on a `PATH` for a reading's environment, running
/// `body`, in a fresh directory: the directory, and that environment's
/// `PATH`.
#[cfg(unix)]
fn stand_in_git(body: &str) -> anyhow::Result<(tempfile::TempDir, String)> {
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("bin");
    fs_err::create_dir_all(&bin)?;
    let git = bin.join("git");
    // Written by a child process, so its start never meets a descriptor
    // this process holds open for writing (ETXTBSY).
    river_pilot_harness::fixture::executable(&git, format!("#!/bin/sh\n{body}\n"))?;
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Ok((dir, path))
}

/// Each git a configuration reading starts leads a process group of its
/// own, never the caller's, in the reading that awaits and the one that
/// cannot: on macOS `git` can be Xcode's shim, and in the daemon's group a
/// SIGTERM from it ended the daemon's restart loop. The stand-in records
/// its pid, its group and its parent's group, a file for each reading.
#[cfg(unix)]
#[tokio::test]
async fn a_configuration_reading_runs_git_in_a_process_group_of_its_own() -> anyhow::Result<()> {
    let (dir, path) = stand_in_git(
        "printf '%s %s %s\\n' \"$$\" \"$(ps -o pgid= -p $$ | tr -d ' ')\" \"$(ps -o pgid= -p $PPID | tr -d ' ')\" >> \"$GROUPS_FILE\"\nexit 1",
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let awaited = dir.path().join("awaited").to_string_lossy().into_owned();
    let blocking = dir.path().join("blocking").to_string_lossy().into_owned();
    let read = at_start(
        "git",
        &cwd,
        &[("PATH", path.as_str()), ("GROUPS_FILE", awaited.as_str())],
    )
    .await;
    assert!(read.is_some(), "the awaited reading read the configuration");
    let read = {
        let (cwd, path, blocking) = (cwd.clone(), path.clone(), blocking.clone());
        tokio::task::spawn_blocking(move || {
            at_start_blocking(
                "git",
                &cwd,
                &[("PATH", path.as_str()), ("GROUPS_FILE", blocking.as_str())],
            )
        })
        .await?
    };
    assert!(
        read.is_some(),
        "the blocking reading read the configuration"
    );
    for (reading, file) in [("awaited", &awaited), ("blocking", &blocking)] {
        let recorded = fs_err::read_to_string(file)
            .map_err(|error| anyhow::anyhow!("the {reading} reading ran no git: {error}"))?;
        assert!(
            recorded.lines().next().is_some(),
            "the {reading} reading ran no git"
        );
        for line in recorded.lines() {
            let call: Vec<&str> = line.split(' ').collect();
            let [pid, group, parent_group] = call.as_slice() else {
                panic!("a malformed record from the {reading} reading: {recorded}");
            };
            assert_eq!(
                pid, group,
                "the {reading} reading's git leads a group of its own: {recorded}"
            );
            assert_ne!(
                group, parent_group,
                "the {reading} reading's git is outside its caller's group: {recorded}"
            );
        }
    }
    Ok(())
}

/// A named pipe the stand-in git and the helpers it starts hold open: each
/// git opens it, starts its helper, which inherits it, writes one line and
/// lets go of its own end. The test holds a write end of its own until it
/// waits for the end, so the pipe ends only once every helper has exited,
/// whatever reaps it after: a process's ends close as it exits, before it
/// is a zombie. A barrier on the helpers' exit, not a sleep.
#[cfg(unix)]
struct ExitBarrier {
    path: std::path::PathBuf,
    lines: tokio::sync::mpsc::UnboundedReceiver<Option<String>>,
    holder: Option<std::fs::File>,
}

#[cfg(unix)]
impl ExitBarrier {
    fn new(dir: &std::path::Path, name: &str) -> anyhow::Result<Self> {
        use std::io::BufRead;
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawFd};
        let path = dir.join(name);
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `c_path` is a valid C string.
        anyhow::ensure!(
            unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } == 0,
            "mkfifo {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        // Opened without blocking, as no writer has it yet; then a write
        // end of the test's own, so no read ends before the test lets go.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)?;
        let holder = std::fs::OpenOptions::new().write(true).open(&path)?;
        let fd = reader.as_raw_fd();
        // SAFETY: `fd` is `reader`'s, open for the calls.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            anyhow::ensure!(flags >= 0, "fcntl: {}", std::io::Error::last_os_error());
            anyhow::ensure!(
                libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) == 0,
                "fcntl: {}",
                std::io::Error::last_os_error()
            );
        }
        let (sender, lines) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if sender.send(Some(line)).is_err() {
                    return;
                }
            }
            let _ = sender.send(None);
        });
        Ok(Self {
            path,
            lines,
            holder: Some(holder),
        })
    }

    /// Waits for `count` gits to have started their helpers, up to the
    /// test's own bound.
    async fn started(&mut self, count: usize) -> anyhow::Result<()> {
        for seen in 0..count {
            match tokio::time::timeout(std::time::Duration::from_secs(10), self.lines.recv()).await
            {
                Ok(Some(Some(_))) => {}
                _ => anyhow::bail!("{seen} of {count} gits started their helpers"),
            }
        }
        Ok(())
    }

    /// Lets go of the test's own end and waits for the pipe's end: whether
    /// every helper exited within the test's own bound.
    async fn all_exited(&mut self) -> bool {
        self.holder = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match tokio::time::timeout_at(deadline, self.lines.recv()).await {
                Ok(Some(Some(_))) => {}
                Ok(Some(None) | None) => return true,
                Err(_) => return false,
            }
        }
    }
}

/// A process's state as `ps` reports it: empty once it is gone and reaped,
/// `Z…` while it is a zombie.
#[cfg(unix)]
fn process_state(pid: i32) -> String {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// The pids a stand-in recorded in `file`, a line each.
#[cfg(unix)]
fn recorded_pids(file: &std::path::Path) -> Vec<i32> {
    fs_err::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// Kills what a stand-in left running, should a reading have left it: the
/// processes the test itself started, by the pids they recorded.
#[cfg(unix)]
fn kill_recorded(pids: &[i32]) {
    for pid in pids {
        if !process_state(*pid).is_empty() {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
    }
}

/// What git starts goes with it when a reading is dropped, as when the
/// operation awaiting it is cancelled or the daemon stops: each stand-in
/// git leaves a helper holding its stdout, as a credential helper or an
/// ssh can, and waits; once the reading is dropped, every helper has
/// exited (`ExitBarrier`).
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_configuration_reading_ends_what_its_git_started() -> anyhow::Result<()> {
    let (dir, path) = stand_in_git(
        "exec 3>\"$BARRIER\"\nsleep 300 &\necho $! >> \"$HELPERS_FILE\"\necho started >&3\nexec 3>&-\nwait",
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    let helpers_file = dir.path().join("helpers");
    let mut barrier = ExitBarrier::new(dir.path(), "barrier")?;
    let envs = [
        ("PATH", path),
        ("HELPERS_FILE", helpers_file.to_string_lossy().into_owned()),
        ("BARRIER", barrier.path.to_string_lossy().into_owned()),
    ];
    let reading = tokio::spawn(async move {
        let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        at_start("git", &cwd, &envs).await
    });
    // The awaited reading starts its three gits together.
    let started = barrier.started(3).await;
    reading.abort();
    let _ = reading.await;
    let exited = barrier.all_exited().await;
    let helpers = recorded_pids(&helpers_file);
    kill_recorded(&helpers);
    started?;
    assert!(
        exited,
        "helpers outlived the dropped reading: {helpers:?}, states {:?}",
        helpers
            .iter()
            .map(|pid| process_state(*pid))
            .collect::<Vec<_>>()
    );
    for pid in &helpers {
        let state = process_state(*pid);
        assert!(
            state.is_empty() || state.starts_with('Z'),
            "helper {pid} still runs: {state}"
        );
    }
    Ok(())
}

/// What git leaves behind once it exits goes with it, in the reading that
/// awaits and the one that cannot, and git itself is reaped: each stand-in
/// git starts a helper that lets go of git's pipes and outlives it, as a
/// credential helper can, and exits. Once each reading returns, every
/// helper has exited (`ExitBarrier`; a zombie its adopter has yet to reap
/// counts), and every git, the reading's own child, is reaped and gone.
#[cfg(unix)]
#[tokio::test]
async fn a_configuration_reading_ends_what_its_git_left_and_reaps_git() -> anyhow::Result<()> {
    let (dir, path) = stand_in_git(
        "exec 3>\"$BARRIER\"\nsleep 300 </dev/null >/dev/null 2>&1 &\necho $! >> \"$HELPERS_FILE\"\necho $$ >> \"$LEADERS_FILE\"\necho started >&3\nexec 3>&-\nexit 1",
    )?;
    let cwd = dir.path().to_string_lossy().into_owned();
    for reading in ["awaited", "blocking"] {
        let helpers_file = dir.path().join(format!("{reading}-helpers"));
        let leaders_file = dir.path().join(format!("{reading}-leaders"));
        let mut barrier = ExitBarrier::new(dir.path(), &format!("{reading}-barrier"))?;
        let envs = [
            ("PATH", path.clone()),
            ("HELPERS_FILE", helpers_file.to_string_lossy().into_owned()),
            ("LEADERS_FILE", leaders_file.to_string_lossy().into_owned()),
            ("BARRIER", barrier.path.to_string_lossy().into_owned()),
        ];
        let read = if reading == "awaited" {
            let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            at_start("git", &cwd, &envs).await
        } else {
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || {
                let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                at_start_blocking("git", &cwd, &envs)
            })
            .await?
        };
        // Each git was reaped before the reading returned: no wait.
        let leaders = recorded_pids(&leaders_file);
        let unreaped: Vec<(i32, String)> = leaders
            .iter()
            .map(|pid| (*pid, process_state(*pid)))
            .filter(|(_, state)| !state.is_empty())
            .collect();
        let exited = barrier.all_exited().await;
        let helpers = recorded_pids(&helpers_file);
        kill_recorded(&helpers);
        assert!(
            read.is_some(),
            "the {reading} reading read the configuration"
        );
        assert!(!helpers.is_empty(), "the {reading} reading ran no git");
        assert!(
            exited,
            "helpers outlived the {reading} reading: {helpers:?}, states {:?}",
            helpers
                .iter()
                .map(|pid| process_state(*pid))
                .collect::<Vec<_>>()
        );
        assert!(
            unreaped.is_empty(),
            "the {reading} reading left git unreaped: {unreaped:?} of {leaders:?}"
        );
    }
    Ok(())
}
