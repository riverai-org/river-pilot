use std::path::{Path, PathBuf};

use crate::user_context::{agents_md_in, first_shadowing, skill_roots_in};

fn write_skill(root: &Path, name: &str, description: &str) {
    fs_err::create_dir_all(root.join(name)).unwrap();
    fs_err::write(
        root.join(name).join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n"),
    )
    .unwrap();
}

fn listed(roots: &[PathBuf], cwd: &Path) -> Vec<river_pilot_harness::skills::Skill> {
    let (skills, invalid) = river_pilot_harness::skills::discover(roots, cwd).unwrap();
    assert!(invalid.is_empty(), "{invalid:?}");
    skills
}

#[test]
fn skill_roots_run_own_config_then_shared_config_then_agents_then_claude() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("config/river-pilot-custom");
    let shared = dir.path().join("config/river-pilot");
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    fs_err::create_dir_all(&work).unwrap();

    let roots = skill_roots_in(&own, std::slice::from_ref(&shared), &home);
    assert_eq!(
        roots,
        vec![
            own.join("skills"),
            shared.join("skills"),
            home.join(".agents/skills"),
            home.join(".claude/skills"),
        ]
    );

    for (root, names) in [
        (&roots[0], &["fixture-deploy"][..]),
        (&roots[1], &["fixture-deploy", "fixture-ship"]),
        (
            &roots[2],
            &["fixture-deploy", "fixture-ship", "fixture-lint"],
        ),
        (
            &roots[3],
            &[
                "fixture-deploy",
                "fixture-ship",
                "fixture-lint",
                "fixture-format",
            ],
        ),
    ] {
        for name in names {
            write_skill(root, name, &format!("from {}", root.display()));
        }
    }
    let skills = listed(&roots, &work);
    for (name, root) in [
        ("fixture-deploy", &roots[0]),
        ("fixture-ship", &roots[1]),
        ("fixture-lint", &roots[2]),
        ("fixture-format", &roots[3]),
    ] {
        let found: Vec<_> = skills.iter().filter(|s| s.name == name).collect();
        assert_eq!(found.len(), 1, "{name}: {skills:?}");
        assert_eq!(found[0].description, format!("from {}", root.display()));
    }
}

#[test]
fn skills_both_config_folders_link_to_the_same_dotfiles_are_listed_once() {
    let dir = tempfile::tempdir().unwrap();
    let dotfiles = dir.path().join("dotfiles/skills");
    write_skill(&dotfiles, "fixture-deploy", "from dotfiles");
    write_skill(&dotfiles, "fixture-ship", "from dotfiles");
    let own = dir.path().join("config/river-pilot-custom");
    let shared = dir.path().join("config/river-pilot");
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    fs_err::create_dir_all(&own).unwrap();
    fs_err::create_dir_all(shared.join("skills/ship")).unwrap();
    fs_err::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(&dotfiles, own.join("skills")).unwrap();
    std::os::unix::fs::symlink(
        dotfiles.join("fixture-deploy"),
        shared.join("skills/deploy"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        dotfiles.join("fixture-ship/SKILL.md"),
        shared.join("skills/ship/SKILL.md"),
    )
    .unwrap();
    assert!(shared.join("skills/ship/SKILL.md").is_file());

    let skills = listed(
        &skill_roots_in(&own, std::slice::from_ref(&shared), &home),
        &work,
    );
    for name in ["fixture-deploy", "fixture-ship"] {
        let found: Vec<_> = skills.iter().filter(|s| s.name == name).collect();
        assert_eq!(found.len(), 1, "{name}: {skills:?}");
        assert_eq!(
            PathBuf::from(&found[0].path),
            fs_err::canonicalize(dotfiles.join(name).join("SKILL.md")).unwrap()
        );
    }
}

#[test]
fn agents_md_prefers_own_then_shared_and_skips_missing_folders() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own");
    let shared = dir.path().join("shared");
    let missing = dir.path().join("missing");

    assert_eq!(
        agents_md_in(&own, &[missing.clone(), shared.clone()]),
        own.join("AGENTS.md")
    );

    fs_err::create_dir_all(&shared).unwrap();
    fs_err::write(shared.join("AGENTS.md"), "shared rules").unwrap();
    assert_eq!(
        agents_md_in(&own, &[missing.clone(), shared.clone()]),
        shared.join("AGENTS.md")
    );

    fs_err::remove_file(shared.join("AGENTS.md")).unwrap();
    fs_err::create_dir_all(&own).unwrap();
    fs_err::write(own.join("AGENTS.md"), "own rules").unwrap();
    assert_eq!(
        agents_md_in(&own, &[missing, shared.clone()]),
        own.join("AGENTS.md")
    );
}

#[test]
fn agents_md_linked_from_both_folders_to_one_file_is_read_once_without_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("dotfiles/AGENTS.md");
    let own = dir.path().join("own");
    let shared = dir.path().join("shared");
    fs_err::create_dir_all(target.parent().unwrap()).unwrap();
    fs_err::write(&target, "dotfile rules").unwrap();
    for folder in [&own, &shared] {
        fs_err::create_dir_all(folder).unwrap();
        std::os::unix::fs::symlink(&target, folder.join("AGENTS.md")).unwrap();
    }

    let chosen = agents_md_in(&own, std::slice::from_ref(&shared));
    assert_eq!(chosen, own.join("AGENTS.md"));
    let docs = river_pilot_harness::context::with_global(Some(&chosen), Vec::new());
    assert_eq!(docs, vec![(chosen.clone(), "dotfile rules".to_owned())]);
    assert!(first_shadowing(&chosen, &shared.join("AGENTS.md")));
}

#[test]
fn agents_md_in_both_folders_with_different_files_reads_own_and_warns_once() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own");
    let shared = dir.path().join("shared");
    for (folder, text) in [(&own, "own rules"), (&shared, "shared rules")] {
        fs_err::create_dir_all(folder).unwrap();
        fs_err::write(folder.join("AGENTS.md"), text).unwrap();
    }

    for _ in 0..2 {
        assert_eq!(
            agents_md_in(&own, std::slice::from_ref(&shared)),
            own.join("AGENTS.md")
        );
    }
    assert!(!first_shadowing(
        &own.join("AGENTS.md"),
        &shared.join("AGENTS.md")
    ));
}
