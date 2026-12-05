use std::{
    os::unix::fs::symlink,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use super::*;
use crate::{
    environment::tests::script,
    policy::Class,
    tools::{Operation, builtin_specs, translate},
};

fn args(value: Value) -> Args {
    serde_json::from_value(value).unwrap()
}

async fn result(root: &Path, value: Value) -> Result<Value> {
    Ok(serde_json::from_str(&search(root, args(value)).await?)?)
}

#[test]
fn search_is_a_typed_read_only_builtin() {
    let specs = builtin_specs();
    let spec = specs.iter().find(|spec| spec.name == "search").unwrap();
    assert_eq!(spec.class, Class::Read);
    assert_eq!(spec.parameters["required"], json!(["query"]));
    let (operation, class) =
        translate(&specs, "search", r#"{"query":"fn main","literal":true}"#).unwrap();
    assert_eq!(class, Class::Read);
    assert!(matches!(
        operation,
        Operation::Search(Args { literal: true, .. })
    ));
    assert!(translate(&specs, "search", r#"{"paths":[]}"#).is_err());
}

#[tokio::test]
async fn search_returns_context_paths_and_editor_columns_with_ignore_rules() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs_err::write(dir.path().join(".gitignore"), "ignored.rs\n")?;
    fs_err::write(dir.path().join("ignored.rs"), "needle\n")?;
    fs_err::create_dir(dir.path().join(".git"))?;
    fs_err::write(dir.path().join(".git/private"), "needle\n")?;
    fs_err::write(dir.path().join("binary"), b"needle\0data")?;
    fs_err::write(dir.path().join(".hidden.rs"), "before\n😀 needle\nafter\n")?;
    let external = tempfile::tempdir()?;
    fs_err::write(external.path().join("linked.rs"), "needle")?;
    symlink(external.path(), dir.path().join("linked"))?;
    let found = result(dir.path(), json!({"query":"needle","context":1})).await?;
    assert_eq!(found["truncated"], false);
    assert_eq!(found["root"], dir.path().to_str().unwrap());
    assert_eq!(
        found["results"],
        json!([
            {"path":".hidden.rs","line":1,"text":"before","is_match":false},
            {"path":".hidden.rs","line":2,"column":4,"text":"😀 needle","is_match":true},
            {"path":".hidden.rs","line":3,"text":"after","is_match":false}
        ])
    );
    Ok(())
}

#[tokio::test]
async fn paths_globs_literal_case_and_option_like_inputs_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs_err::create_dir(dir.path().join("a space"))?;
    fs_err::write(
        dir.path().join("a space/file.rs"),
        "A.B\naXb\n--pre=touch marker\n",
    )?;
    fs_err::write(dir.path().join("a space/file.txt"), "A.B\n")?;
    let found = result(dir.path(), json!({"query":"a.b", "literal":true, "ignore_case":true, "paths":["a space"], "globs":["*.rs"], "context":0})).await?;
    assert_eq!(found["results"].as_array().unwrap().len(), 1);
    assert_eq!(found["results"][0]["path"], "a space/file.rs");
    assert_eq!(found["results"][0]["text"], "A.B");
    let regex = result(
        dir.path(),
        json!({"query":"a.b", "ignore_case":true, "globs":["*.rs"], "context":0}),
    )
    .await?;
    assert_eq!(regex["results"].as_array().unwrap().len(), 2);
    let option = result(
        dir.path(),
        json!({"query":"--pre=touch marker", "literal":true, "context":0}),
    )
    .await?;
    assert_eq!(option["results"].as_array().unwrap().len(), 1);
    assert!(!dir.path().join("marker").exists());
    let absolute = result(dir.path(), json!({"query":"A.B", "literal":true, "paths":[dir.path().join("a space/file.rs")], "context":0})).await?;
    assert_eq!(absolute["results"][0]["path"], "a space/file.rs");
    let empty = result(dir.path(), json!({"query":"not found"})).await?;
    assert_eq!(empty["results"], json!([]));
    assert_eq!(empty["truncated"], false);
    Ok(())
}

#[tokio::test]
async fn output_limits_are_explicit_and_preserve_valid_json() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs_err::write(dir.path().join("many.txt"), "needle\n".repeat(2000))?;
    let small = result(
        dir.path(),
        json!({"query":"needle", "context":0,"max_results":3}),
    )
    .await?;
    assert_eq!(small["results"].as_array().unwrap().len(), 3);
    assert_eq!(small["truncated"], true);
    assert!(small["reason"].as_str().unwrap().contains("max_results"));
    let text = search(
        dir.path(),
        args(json!({"query":"needle", "max_results":1000, "max_output_chars":1024})),
    )
    .await?;
    assert!(text.chars().count() <= 1024);
    assert!(
        serde_json::from_str::<Value>(&text)?["reason"]
            .as_str()
            .unwrap()
            .contains("max_output_chars")
    );
    fs_err::write(
        dir.path().join("huge.txt"),
        format!("{}needle", "x".repeat(1_700_000)),
    )?;
    let huge = result(dir.path(), json!({"query":"needle", "paths":["huge.txt"]})).await?;
    assert_eq!(huge["truncated"], true);
    assert!(huge["reason"].as_str().unwrap().contains("line limit"));
    fs_err::write(dir.path().join("exact.txt"), "needle\nneedle\nneedle\n")?;
    let exact = result(
        dir.path(),
        json!({"query":"needle", "paths":["exact.txt"], "max_results":3,"context":0}),
    )
    .await?;
    assert_eq!(exact["truncated"], false);
    Ok(())
}

#[tokio::test]
async fn invalid_regex_missing_paths_and_missing_rg_fail_loudly() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let regex = search(dir.path(), args(json!({"query":"["})))
        .await
        .unwrap_err();
    assert!(regex.to_string().contains("regex parse error"), "{regex:#}");
    let missing = search(
        dir.path(),
        args(json!({"query":"needle", "paths":["missing"]})),
    )
    .await
    .unwrap_err();
    assert!(missing.to_string().contains("missing"), "{missing:#}");
    let executable = run(
        dir.path(),
        args(json!({"query":"needle"})),
        dir.path().join("no-rg").as_os_str(),
    )
    .await
    .unwrap_err();
    assert!(
        executable.to_string().contains("install ripgrep"),
        "{executable:#}"
    );
    Ok(())
}

#[tokio::test]
async fn timeout_and_cancellation_terminate_the_search_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let program = dir.path().join("slow-rg");
    script(
        &program,
        "echo $$ > pid.tmp && mv pid.tmp pid\nexec sleep 30",
    )?;
    let start = Instant::now();
    let error = run(
        dir.path(),
        args(json!({"query":"needle", "timeout_secs":1})),
        program.as_os_str(),
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("timed out after 1s"),
        "{error:#}"
    );
    assert!(start.elapsed() < Duration::from_secs(3));
    gone(dir.path()).await?;
    fs_err::remove_file(dir.path().join("pid"))?;
    let cwd = dir.path().to_owned();
    let task = tokio::spawn(async move {
        run(&cwd, args(json!({"query":"needle"})), program.as_os_str()).await
    });
    timeout(Duration::from_secs(2), async {
        while !dir.path().join("pid").exists() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    gone(dir.path()).await?;
    Ok(())
}

async fn gone(root: &Path) -> Result<()> {
    let pid = nix::unistd::Pid::from_raw(fs_err::read_to_string(root.join("pid"))?.trim().parse()?);
    timeout(Duration::from_secs(2), async {
        while nix::sys::signal::kill(pid, None).is_ok() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .context("search process survived cancellation")
}
