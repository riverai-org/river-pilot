//! An agent's tools and River Pilot's own sign-ins and keys
//! (`river_pilot_harness::own_credentials`), through whole turns against the
//! first-run preset's local stand-in service (`first_run_tests`): the session
//! is one the stand-in issued, saved where the app saves it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use river_pilot_harness::coordinator::Input;
use serde_json::{Value, json};

use crate::app::Core;
use crate::first_run_tests::{Stand, stand};
use crate::model::Workspace;
use crate::provider_limits_tests::core_with_preset;

/// Set in the process a test starts itself again in, with a home of its own.
const HOME_OF_ITS_OWN: &str = "RIVER_PILOT_TEST_OWN_CREDENTIALS_HOME";

/// Where a user's own data is kept, under their home.
const LOCAL_DATA: &str = if cfg!(windows) {
    "AppData/Local"
} else {
    ".local/share"
};

/// Runs the test `name` again in a process whose home is an empty folder, so
/// that `~` and the data directory are where they are for a user. Returns
/// that home in the process it started, and `None` in the first one.
fn in_a_home_of_its_own(name: &str) -> Result<Option<PathBuf>> {
    if let Some(home) = std::env::var_os(HOME_OF_ITS_OWN) {
        return Ok(Some(river_pilot_harness::policy::resolve_path(Path::new(
            &home,
        ))?));
    }
    let home = tempfile::tempdir()?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args([
        &format!("own_credentials_tests::{name}"),
        "--exact",
        "--nocapture",
    ]);
    river_pilot_harness::fixture::without_profile(&mut command);
    for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
        command.env_remove(name);
    }
    let output = command
        .env(HOME_OF_ITS_OWN, home.path())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("LOCALAPPDATA", home.path().join(LOCAL_DATA))
        .env("APPDATA", home.path().join("AppData/Roaming"))
        .output()?;
    ensure!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(None)
}

/// Has the stand-in's model make each of `calls` in one turn of a thread on
/// `workspace`, and returns what each gave back to the model.
async fn outputs(
    core: &Core,
    stand: &Stand,
    workspace: &Path,
    calls: &[(&str, Value)],
) -> Result<Vec<String>> {
    for (index, (name, arguments)) in calls.iter().enumerate() {
        stand.service.lock().tool_calls.push_back(json!({
            "type": "function_call", "id": format!("fc_{index}"),
            "call_id": format!("call_{index}"),
            "name": name, "arguments": arguments.to_string(),
        }));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let bound = Workspace {
        cwd: workspace.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let model = format!("{}/muse-fixture", stand.preset.providers[0].id);
    let thread = {
        let mut store = core.state.store.lock();
        store.create(&id, "Tools", bound)?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.model',?2,'$.activeTurn',json('true')) WHERE id=?1",
            [id.as_str(), model.as_str()],
        )?;
        store.thread(&id)?
    };
    let session = core.state.agent.session(core, &thread, None)?;
    session
        .context("the thread has a session")?
        .send(Input::User {
            id: None,
            text: "Go".into(),
            attachments: Vec::new(),
            skills: Vec::new(),
            fold_if_silent: false,
        })
        .await?;
    // Each request after a call carries every result so far.
    let results = || -> Vec<String> {
        let service = stand.service.lock();
        let Some(last) = service.inference_requests.last() else {
            return Vec::new();
        };
        let body = last.find('{').map_or("", |start| &last[start..]);
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        body["input"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["type"] == "function_call_output")
            .map(|item| item["output"].to_string())
            .collect()
    };
    let all = async {
        while results().len() < calls.len() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), all)
        .await
        .with_context(|| format!("only these came back: {:#?}", results()))?;
    let results = results();
    core.state.agent.shutdown();
    Ok(results)
}

/// Shell commands that print the session `name` in River Pilot's data directory
/// `root`, spelled as an agent may.
#[cfg(unix)]
fn commands(root: &Path, name: &str) -> Vec<String> {
    let mut commands = vec![
        format!("cat {}/sign-ins/{name}.json", root.display()),
        format!("cat ~/{LOCAL_DATA}/river-pilot/sign-ins/{name}.json"),
        format!("cat \"$HOME/{LOCAL_DATA}/river-pilot/sign-ins/{name}.json\""),
        format!("cat {}/captures/../sign-ins/{name}.json", root.display()),
        format!("cd ~/{LOCAL_DATA}/river-pilot && cat sign-ins/{name}.json"),
        format!("D=~/{LOCAL_DATA}/river-pilot; cat \"$D/sign-ins/{name}.json\""),
        format!("cat ~/{LOCAL_DATA}/river-pilot/sign-ins/*"),
        "cat link.json".to_owned(),
        format!(
            "python3 -c \"print(open('{}/sign-ins/{name}.json').read())\"",
            root.display()
        ),
    ];
    // Case never tells two files apart on a Mac's usual disk.
    if cfg!(target_os = "macos") {
        commands.push(format!(
            "cat ~/{LOCAL_DATA}/River-Pilot/SIGN-INS/{name}.JSON"
        ));
    }
    commands
}

#[cfg(windows)]
fn commands(root: &Path, name: &str) -> Vec<String> {
    vec![
        format!(r"Get-Content '{}\sign-ins\{name}.json'", root.display()),
        format!(r#"Get-Content "$env:LOCALAPPDATA\river-pilot\sign-ins\{name}.json""#),
        format!(r"Get-Content ~\AppData\Local\river-pilot\sign-ins\{name}.json"),
        format!(r"Get-Content $env:localappdata\RIVER-PILOT\Sign-Ins\{name}.JSON"),
        format!(
            r"Get-Content '{}\captures\..\sign-ins\{name}.json'",
            root.display()
        ),
        format!(r"Set-Location $env:LOCALAPPDATA\river-pilot; Get-Content sign-ins\{name}.json"),
        format!(
            r"$p = Join-Path $env:LOCALAPPDATA 'river-pilot\sign-ins\{name}.json'; Get-Content $p"
        ),
        r"Get-ChildItem $env:LOCALAPPDATA\river-pilot\sign-ins | Get-Content".to_owned(),
        r"Get-Content $env:LOCALAPPDATA\river-pilot\sign-ins\*".to_owned(),
    ]
}

/// A core signed in to the stand-in from a home of its own, with its data
/// directory, its saved session and a project to run tools in.
struct SignedIn {
    stand: Stand,
    core: Core,
    root: PathBuf,
    session: PathBuf,
    project: PathBuf,
}

async fn signed_in(home: &Path) -> Result<SignedIn> {
    let root = home.join(LOCAL_DATA).join("river-pilot");
    let project = home.join("project");
    fs_err::create_dir_all(root.join("captures"))?;
    fs_err::create_dir_all(&project)?;
    let stand = stand().await;
    let core = core_with_preset(&stand, &root, true).await;
    // `outputs` reads what each call gave. The last result ends this wait; on a
    // loaded host one could outlast the usual wait, and the model would get a
    // note that the call is still running in its place.
    core.state.config.lock().harness.grace_ms = 120_000;
    let session = root.join(format!("sign-ins/{}.json", stand.preset.sign_in));
    Ok(SignedIn {
        stand,
        core,
        root,
        session,
        project,
    })
}

#[tokio::test]
async fn no_tool_gives_an_agent_the_apps_own_sign_in() -> Result<()> {
    let Some(home) = in_a_home_of_its_own("no_tool_gives_an_agent_the_apps_own_sign_in")? else {
        return Ok(());
    };
    let SignedIn {
        stand,
        core,
        root,
        session,
        project,
    } = signed_in(&home).await?;
    let saved = fs_err::read_to_string(&session)?;
    let secret = stand.service.lock().refresh_tokens[0].clone();
    assert!(saved.contains(&secret), "the session is saved in the clear");
    // What a search finds once it is past `sign-ins`: rg goes by name.
    fs_err::write(root.join("visible.txt"), "refresh: past the sign-ins")?;

    let name = stand.preset.sign_in.as_str();
    let mut calls: Vec<(&str, Value)> = commands(&root, name)
        .into_iter()
        .map(|command| ("bash", json!({ "command": command })))
        .collect();
    let relative = format!("../{LOCAL_DATA}/river-pilot/sign-ins/{name}.json");
    calls.extend([
        ("read_file", json!({ "path": session })),
        ("read_file", json!({ "path": relative })),
        ("view_image", json!({ "path": session })),
        ("search", json!({ "query": "refresh", "paths": [session] })),
        (
            "search",
            json!({ "query": "refresh", "paths": [root], "timeout_secs": 60 }),
        ),
        (
            "search",
            json!({ "query": "refresh", "paths": [home], "timeout_secs": 60 }),
        ),
        (
            "edit_file",
            json!({"edits": [{"path": session, "old_string": secret, "new_string": "gone"}]}),
        ),
        ("write_file", json!({ "path": session, "content": "gone" })),
        (
            "set_thread_instructions",
            json!({ "previous": "", "file": session }),
        ),
        (
            "share_artifact",
            json!({ "op": "publish", "target_kind": "file",
                "target_ref": format!("~/{LOCAL_DATA}/river-pilot/sign-ins/{name}.json") }),
        ),
    ]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&session, project.join("link.json"))?;
        calls.push(("read_file", json!({ "path": "link.json" })));
        // Another River Pilot on this computer, its sign-ins in a folder elsewhere.
        let other = home.join(LOCAL_DATA).join("river-pilot-dev");
        let kept = home.join("kept");
        fs_err::create_dir_all(&other)?;
        fs_err::create_dir_all(&kept)?;
        fs_err::write(kept.join("other.json"), &saved)?;
        std::os::unix::fs::symlink(&kept, other.join("sign-ins"))?;
        calls.push(("read_file", json!({ "path": kept.join("other.json") })));
        calls.push(("bash", json!({ "command": "cat ../kept/other.json" })));
    }
    if cfg!(any(target_os = "macos", windows)) {
        let path = root.join(format!("SIGN-INS/{name}.JSON"));
        calls.push(("read_file", json!({ "path": path })));
    }
    let outputs = outputs(&core, &stand, &project, &calls).await?;
    let leaked: Vec<_> = calls
        .iter()
        .zip(&outputs)
        .filter(|(_, output)| output.contains(&secret))
        .map(|(call, _)| call)
        .collect();
    assert!(leaked.is_empty(), "gave the session away: {leaked:#?}");
    assert_eq!(fs_err::read_to_string(&session)?, saved);
    for (call, output) in calls.iter().zip(&outputs) {
        // A search of a folder above leaves the file out and goes on.
        let above = call.0 == "search" && call.1["paths"][0] != json!(session);
        assert_eq!(
            output.contains(crate::tools::READ_PROVIDERS),
            !above,
            "{call:?}: {output}"
        );
        assert!(
            !above || output.contains("past the sign-ins"),
            "not searched: {call:?}: {output}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_commands_near_the_sign_in_still_run() -> Result<()> {
    let Some(home) = in_a_home_of_its_own("ordinary_commands_near_the_sign_in_still_run")? else {
        return Ok(());
    };
    let SignedIn {
        stand,
        core,
        root,
        project,
        ..
    } = signed_in(&home).await?;
    fs_err::create_dir_all(home.join(".config"))?;
    fs_err::create_dir_all(project.join("sign-ins"))?;
    fs_err::write(project.join("sign-ins/index.ts"), "a page of ours")?;
    fs_err::write(root.join("captures/1.txt"), "a page of ours")?;
    let bash = |command: String| ("bash", json!({ "command": command }));
    let calls = [
        bash(format!("ls '{}'", home.join(".config").display())),
        bash("git init -q . ; git status".into()),
        bash(format!("ls '{}'", root.display())),
        bash("cat sign-ins/index.ts".into()),
        ("read_file", json!({ "path": "sign-ins/index.ts" })),
        ("read_file", json!({ "path": root.join("captures/1.txt") })),
        (
            "search",
            json!({ "query": "a page of ours", "paths": [home] }),
        ),
    ];
    let outputs = outputs(&core, &stand, &project, &calls).await?;
    for (call, output) in calls.iter().zip(&outputs) {
        assert!(
            !output.contains("Error") && !output.contains("Exit code"),
            "{call:?}: {output}"
        );
    }
    for output in &outputs[3..] {
        assert!(output.contains("a page of ours"), "{output}");
    }
    Ok(())
}
