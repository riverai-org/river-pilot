use crate::ssh_config::hosts_in;

#[test]
fn hosts_follow_includes_and_skip_patterns() {
    let home = tempfile::tempdir().unwrap();
    let ssh = home.path().join(".ssh");
    fs_err::create_dir_all(ssh.join("conf.d")).unwrap();
    fs_err::write(
        ssh.join("config"),
        "# comment\nHost *\n  ServerAliveInterval 30\nInclude ~/.devtool/ssh_config \"conf.d/*\"\nInclude \"~/with space/config\"\nhost=work\nHost gpu !bastion db-?\nHost gpu\n",
    )
    .unwrap();
    fs_err::create_dir_all(home.path().join(".devtool")).unwrap();
    fs_err::write(
        home.path().join(".devtool/ssh_config"),
        "Host dev-box dev-box-1\n  HostName box.tailnet\nInclude ../.ssh/config\n",
    )
    .unwrap();
    fs_err::write(ssh.join("conf.d/b"), "Host bravo\n").unwrap();
    fs_err::write(ssh.join("conf.d/a"), "Host alpha\n").unwrap();
    fs_err::create_dir_all(home.path().join("with space")).unwrap();
    fs_err::write(home.path().join("with space/config"), "Host \"spaced\"\n").unwrap();

    assert_eq!(
        hosts_in(&ssh.join("config"), home.path()),
        [
            "dev-box",
            "dev-box-1",
            "alpha",
            "bravo",
            "spaced",
            "work",
            "gpu"
        ]
    );
}

#[test]
fn a_missing_config_has_no_hosts() {
    let home = tempfile::tempdir().unwrap();
    assert!(hosts_in(&home.path().join(".ssh/config"), home.path()).is_empty());
}
