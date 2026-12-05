use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use crate::{
    model::{Thread, Workspace},
    store::Store,
};

fn repository_thread(store: &mut Store, repo: &std::path::Path) -> Result<String> {
    fs_err::create_dir_all(repo.join(".git"))?;
    fs_err::create_dir_all(repo.join("apps/tool"))?;
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Commissioned",
        Workspace {
            cwd: repo.join("apps/tool").to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn read(thread: &Thread) -> Result<String> {
    crate::instructions::read(thread, thread.instructions_file.as_deref().unwrap())
}

#[test]
fn instructions_file_is_read_on_each_call_mirrored_as_text_and_fails_loudly_when_missing()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    let mut store = Store::open(root.path())?;
    let id = repository_thread(&mut store, &repo)?;
    store.update_instructions(&id, "", None, Some("Text rules"), None)?;
    let commission = repo.join("roles/captain.md");
    fs_err::create_dir_all(commission.parent().unwrap())?;
    fs_err::write(&commission, "Captain rules v1")?;

    let missing = store
        .update_instructions(&id, "Text rules", None, None, Some("roles/absent.md"))
        .unwrap_err();
    assert!(
        format!("{missing:#}").contains("roles/absent.md"),
        "{missing:#}"
    );
    assert!(store.thread(&id)?.instructions_file.is_none());

    let thread =
        store.update_instructions(&id, "Text rules", None, None, Some("roles/captain.md"))?;
    assert_eq!(
        thread.instructions_file.as_deref(),
        Some("roles/captain.md")
    );
    assert_eq!(thread.instructions, "Captain rules v1");
    assert_eq!(read(&thread)?, "Captain rules v1");

    fs_err::write(&commission, "Captain rules v2")?;
    let text = read(&store.thread(&id)?)?;
    assert_eq!(text, "Captain rules v2");
    assert!(
        store
            .mirror_instructions(&id, "roles/captain.md", &text)?
            .is_some()
    );
    assert!(
        store
            .mirror_instructions(&id, "roles/captain.md", &text)?
            .is_none()
    );
    let mut older_reader = serde_json::to_value(store.thread(&id)?)?;
    older_reader
        .as_object_mut()
        .unwrap()
        .remove("instructionsFile");
    let older_reader: Thread = serde_json::from_value(older_reader)?;
    assert_eq!(
        older_reader.instructions, "Captain rules v2",
        "a reader that ignores the file still has the latest contents"
    );

    let stale = [
        ("Captain rules v1", Some("roles/captain.md")),
        ("Captain rules v2", None),
        ("Captain rules v2", Some("roles/other.md")),
    ];
    for (previous, previous_file) in stale {
        let error = store
            .update_instructions(&id, previous, previous_file, None, Some(""))
            .unwrap_err();
        assert!(format!("{error:#}").contains("changed"), "{error:#}");
    }
    let refused = store
        .update_instructions(
            &id,
            "Captain rules v2",
            Some("roles/captain.md"),
            Some("Overwrite"),
            None,
        )
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("roles/captain.md"),
        "{refused:#}"
    );

    fs_err::remove_file(&commission)?;
    let error = read(&store.thread(&id)?).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("roles/captain.md"), "{message}");
    assert!(
        message.contains(&commission.display().to_string()),
        "{message}"
    );

    let absolute = root.path().join("absolute.md");
    fs_err::write(&absolute, "Absolute rules")?;
    let thread = store.update_instructions(
        &id,
        "Captain rules v2",
        Some("roles/captain.md"),
        None,
        Some(absolute.to_str().unwrap()),
    )?;
    assert_eq!(read(&thread)?, "Absolute rules");
    let details = store.read_thread(
        &id,
        crate::records::ReadThread {
            id: None,
            view: None,
            before: None,
        },
    )?;
    assert_eq!(details["thread"]["instructionsFile"], json!(absolute));

    let thread =
        store.update_instructions(&id, "Absolute rules", absolute.to_str(), None, Some(""))?;
    assert!(thread.instructions_file.is_none());
    assert_eq!(thread.instructions, "Absolute rules");
    drop(store);
    let store = Store::open(root.path())?;
    assert!(store.thread(&id)?.instructions_file.is_none());
    Ok(())
}

/// A Chief of Staff's commission loads by its absolute path whichever way it
/// was adopted, from a thread whose workspace is in no repository: one an
/// older setup wrote in a policy repository's checkout, named there or
/// through the link into `~/.agents/skills` that setup made, and read anew
/// after a pull; and one a local setup wrote in `~/.agents/skills` itself.
#[test]
fn an_adopted_commission_loads_from_a_policy_repository_or_the_home_skills() -> Result<()> {
    let root = tempfile::tempdir()?;
    let skills = root.path().join("home/.agents/skills");
    let checkout = root.path().join("code/policies");
    fs_err::create_dir_all(checkout.join(".git"))?;
    let adopted = checkout.join("p/ada/skills/chief-of-staff-policy");
    fs_err::create_dir_all(adopted.join("commissions"))?;
    let commission = adopted.join("commissions/chief-of-staff.md");
    fs_err::write(&commission, "Orders from the repository")?;
    fs_err::create_dir_all(&skills)?;
    std::os::unix::fs::symlink(&adopted, skills.join("chief-of-staff-policy"))?;
    let local = skills.join("executive-assistant-policy/commissions/executive-assistant.md");
    fs_err::create_dir_all(local.parent().unwrap())?;
    fs_err::write(&local, "Local orders")?;

    let workspace = root.path().join("scratch");
    fs_err::create_dir_all(&workspace)?;
    let mut store = Store::open(root.path())?;
    let linked = skills.join("chief-of-staff-policy/commissions/chief-of-staff.md");
    for (file, expected) in [
        (&commission, "Orders from the repository"),
        (&linked, "Orders from the repository"),
        (&local, "Local orders"),
    ] {
        let id = Uuid::new_v4().to_string();
        store.create(
            &id,
            "Standing",
            Workspace {
                cwd: workspace.to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let thread = store.update_instructions(&id, "", None, None, file.to_str())?;
        assert_eq!(thread.instructions, expected, "{}", file.display());
        assert_eq!(read(&thread)?, expected, "{}", file.display());
    }

    fs_err::write(&commission, "Orders after a pull")?;
    for file in [&commission, &linked] {
        let thread = store
            .threads()?
            .into_iter()
            .find(|thread| thread.instructions_file.as_deref() == file.to_str())
            .unwrap();
        assert_eq!(read(&thread)?, "Orders after a pull", "{}", file.display());
    }
    Ok(())
}

#[test]
fn instructions_file_rejects_river_pilot_config_data_and_credential_directories() -> Result<()> {
    use std::collections::HashMap;
    use std::ffi::OsString;

    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    let repo = root.path().join("repo");
    let custom_config = root.path().join("custom-river-pilot-config");
    let custom_data = root.path().join("custom-river-pilot-data");
    let river_pilot_home = root.path().join("river-pilot-home");

    fs_err::create_dir_all(repo.join(".git"))?;
    fs_err::create_dir_all(home.join(".ssh"))?;
    fs_err::create_dir_all(home.join(".aws"))?;
    fs_err::create_dir_all(home.join(".gnupg"))?;
    fs_err::create_dir_all(home.join(".config/river-pilot"))?;
    fs_err::create_dir_all(home.join(".local/share/river-pilot"))?;
    fs_err::create_dir_all(&custom_config)?;
    fs_err::create_dir_all(&custom_data)?;
    fs_err::create_dir_all(&river_pilot_home)?;

    let env: HashMap<&str, OsString> = [
        ("HOME", home.as_os_str().to_os_string()),
        (
            "RIVER_PILOT_CONFIG_DIR",
            custom_config.as_os_str().to_os_string(),
        ),
        (
            "RIVER_PILOT_DATA_DIR",
            custom_data.as_os_str().to_os_string(),
        ),
        (
            "RIVER_PILOT_HOME",
            river_pilot_home.as_os_str().to_os_string(),
        ),
    ]
    .into_iter()
    .collect();
    let protected =
        river_pilot_harness::policy::ProtectedDirs::from_lookup(|k| env.get(k).cloned());

    let ssh_key = home.join(".ssh/id_rsa");
    let aws_creds = home.join(".aws/credentials");
    let gnupg_key = home.join(".gnupg/secring.gpg");
    let river_pilot_cfg = home.join(".config/river-pilot/config.toml");
    let river_pilot_db = home.join(".local/share/river-pilot/river-pilot.db");
    let custom_cfg_file = custom_config.join("secrets.toml");
    let custom_data_file = custom_data.join("store.sqlite");
    let profile_file = river_pilot_home.join("config/config.toml");
    for file in [
        &ssh_key,
        &aws_creds,
        &gnupg_key,
        &river_pilot_cfg,
        &river_pilot_db,
        &custom_cfg_file,
        &custom_data_file,
        &profile_file,
    ] {
        fs_err::create_dir_all(file.parent().unwrap())?;
        fs_err::write(file, "sensitive")?;
        let err =
            crate::instructions::ensure_allowed_with(file, file.to_str().unwrap(), &protected)
                .unwrap_err();
        assert!(
            format!("{err:#}")
                .contains("cannot read from River Pilot's config/data/state or credential"),
            "{}: {err:#}",
            file.display()
        );
    }

    // A symlink inside the repository pointing to a sensitive file is also rejected.
    let link = repo.join("roles-link.md");
    std::os::unix::fs::symlink(&ssh_key, &link)?;
    assert!(crate::instructions::ensure_allowed_with(&link, "roles-link.md", &protected).is_err());

    // An ordinary file in the repo, in a managed worktree, or in `~/.agents/skills` is still allowed.
    let ok_repo = repo.join("roles.md");
    fs_err::write(&ok_repo, "ok")?;
    crate::instructions::ensure_allowed_with(&ok_repo, "roles.md", &protected)?;
    let managed_wt_file = home.join(".local/share/river-pilot/worktrees/my-wt/roles.md");
    fs_err::create_dir_all(managed_wt_file.parent().unwrap())?;
    fs_err::write(&managed_wt_file, "worktree rules")?;
    crate::instructions::ensure_allowed_with(
        &managed_wt_file,
        managed_wt_file.to_str().unwrap(),
        &protected,
    )?;
    let ok_skill = home.join(".agents/skills/policy/commission.md");
    fs_err::create_dir_all(ok_skill.parent().unwrap())?;
    fs_err::write(&ok_skill, "ok")?;
    crate::instructions::ensure_allowed_with(&ok_skill, ok_skill.to_str().unwrap(), &protected)?;

    // End-to-end through `Store::update_instructions` against the real `$HOME/.ssh` path
    // (including with leading whitespace, without reading or touching any real file on disk).
    if let Some(real_home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let mut store = Store::open(root.path())?;
        let id = repository_thread(&mut store, &repo)?;
        let target =
            std::path::PathBuf::from(real_home).join(".ssh/river-pilot-nonexistent-test-key");
        for attempt in [
            target.to_string_lossy().into_owned(),
            format!(" {}", target.display()),
        ] {
            let err = store
                .update_instructions(&id, "", None, None, Some(&attempt))
                .unwrap_err();
            assert!(
                format!("{err:#}")
                    .contains("cannot read from River Pilot's config/data/state or credential"),
                "{attempt}: {err:#}"
            );
        }
        assert!(store.thread(&id)?.instructions_file.is_none());
    }
    Ok(())
}
