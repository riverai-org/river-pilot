//! A search goes past what it cannot read, on every system.

use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use super::*;

/// A new file at `path` that holds `needle` and that rg cannot read for as
/// long as what is returned is held.
fn unreadable(path: &Path) -> std::fs::File {
    std::fs::write(path, "needle\n").unwrap();
    let mut open = std::fs::File::options();
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut open, 0);
    let held = open.read(true).open(path).unwrap();
    #[cfg(unix)]
    held.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o0))
        .unwrap();
    assert!(std::fs::read(path).is_err(), "this user reads every file");
    held
}

async fn searched(root: &Path, args: Value) -> Result<String> {
    search(root, serde_json::from_value(args)?).await
}

#[tokio::test]
async fn a_file_that_cannot_be_read_costs_no_match_and_is_named() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("found.txt"), "needle\n")?;
    std::fs::create_dir(dir.path().join("in"))?;
    let _held = ["a.txt", "in/b.txt"].map(|name| unreadable(&dir.path().join(name)));
    let output = searched(dir.path(), json!({"query": "needle"})).await?;
    let found: Value = serde_json::from_str(&output)?;
    assert_eq!(found["results"][0]["path"], "found.txt");
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1));
    let named = json!(["a.txt", Path::new("in").join("b.txt")]);
    assert_eq!(found["unreadable"], named);
    assert_eq!(found["truncated"], false);

    // Nothing found is no answer while a file was not looked at.
    let error = searched(dir.path(), json!({"query": "elsewhere"})).await;
    let error = format!("{:#}", error.unwrap_err());
    assert!(error.contains("a.txt"), "{error}");
    Ok(())
}

/// River Pilot's own sign-ins and keys are left out of what could not be read
/// as they are of the results: neither named nor counted.
#[tokio::test]
async fn the_apps_own_files_are_not_among_the_unreadable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("sign-ins"))?;
    crate::own_credentials::keep(&data);
    std::fs::write(dir.path().join("found.txt"), "needle\n")?;
    let _held = unreadable(&data.join("sign-ins").join("acme.json"));
    for (query, matches) in [("needle", 1), ("elsewhere", 0)] {
        let output = searched(dir.path(), json!({"query": query})).await?;
        let found: Value = serde_json::from_str(&output)?;
        assert_eq!(found["results"].as_array().map(Vec::len), Some(matches));
        assert!(!output.contains("acme"), "{output}");
        assert!(!output.contains("unreadable"), "{output}");
    }
    Ok(())
}

/// The names count towards the size asked for, and what does not fit is said.
#[tokio::test]
async fn the_unreadable_keep_to_the_output_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("found.txt"), "needle\n")?;
    let _held: Vec<_> = (0..60)
        .map(|n| unreadable(&dir.path().join(format!("{n:02}-{}", "x".repeat(40)))))
        .collect();
    let args = json!({"query": "needle", "max_output_chars": 1024});
    let output = searched(dir.path(), args).await?;
    assert!(output.chars().count() <= 1024, "{output}");
    let found: Value = serde_json::from_str(&output)?;
    assert_eq!(found["results"][0]["path"], "found.txt");
    let named = found["unreadable"].as_array().map_or(0, Vec::len);
    assert!((1..60).contains(&named), "{output}");
    assert_eq!(found["unreadable_more"], true);
    let all = searched(dir.path(), json!({"query": "needle"})).await?;
    let all: Value = serde_json::from_str(&all)?;
    assert_eq!(all["unreadable"].as_array().map(Vec::len), Some(60));
    assert_eq!(all["unreadable_more"], Value::Null);

    // Also when the results alone reach it.
    std::fs::write(dir.path().join("found.txt"), "needle\n".repeat(60))?;
    let args = json!({"query": "needle", "max_output_chars": 1024, "context": 0});
    let output = searched(dir.path(), args).await?;
    assert!(output.chars().count() <= 1024, "{output}");
    let found: Value = serde_json::from_str(&output)?;
    assert_eq!(found["truncated"], true);
    Ok(())
}

/// Neither a folder that is not there nor a pattern rg does not take passes
/// for something unreadable, and a broken ignore file is not one.
#[tokio::test]
async fn only_what_could_not_be_read_is_let_pass() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("found.txt"), "needle\n")?;
    let _held = unreadable(&dir.path().join("a.txt"));
    for (args, said) in [
        (json!({"query": "needle", "paths": [".", "gone"]}), "gone"),
        (
            json!({"query": "needle", "paths": [".", ""]}),
            "does not exist",
        ),
        (json!({"query": "("}), "regex parse error"),
        (json!({"query": "needle", "globs": ["["]}), "parsing glob"),
    ] {
        let error = searched(dir.path(), args).await.unwrap_err();
        assert!(format!("{error:#}").contains(said), "{error:#}");
    }
    std::fs::write(dir.path().join(".gitignore"), "{a\n")?;
    let output = searched(dir.path(), json!({"query": "needle"})).await?;
    let found: Value = serde_json::from_str(&output)?;
    assert_eq!(found["results"][0]["path"], "found.txt");
    assert_eq!(found["unreadable"], json!(["a.txt"]));
    Ok(())
}

/// What rg says and how it ends, when it is not what it does on its own.
#[cfg(unix)]
#[tokio::test]
async fn a_search_that_did_not_finish_fails_and_names_none_of_the_apps_files() -> Result<()> {
    const SUM: &str = r#"echo '{"type":"summary","data":{}}'"#;
    let dir = tempfile::tempdir()?;
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("sign-ins"))?;
    crate::own_credentials::keep(&data);
    let program = dir.path().join("rg");
    // Gone since, with a name that is not UTF-8, and cut off.
    let own = "echo 'rg: ./data/sign-ins/acme.json: locked' >&2
printf 'rg: ./data/sign-ins/acme\\377.json: locked\\n' >&2
printf 'rg: ./data/sign-ins/acm' >&2";
    let ended = async |body: String| {
        crate::environment::tests::script(&program, &body)?;
        let args = serde_json::from_value(json!({"query": "needle"}))?;
        run(dir.path(), args, program.as_os_str()).await
    };
    let output = ended(format!("{own}\n{SUM}\nexit 2")).await?;
    assert!(!output.contains("acm") && !output.contains("unreadable"));
    // Killed on Windows, killed elsewhere, ended by a fault of its own, and
    // failed without a word.
    for body in [
        format!("{own}\nexit 1"),
        format!("{own}\n{SUM}\nkill -9 $$"),
        format!("{own}\n{SUM}\nexit 3"),
        format!("{SUM}\nexit 2"),
    ] {
        let error = format!("{:#}", ended(body).await.unwrap_err());
        assert!(error.contains("rg search failed"), "{error}");
        assert!(!error.contains("acm"), "{error}");
    }
    Ok(())
}
