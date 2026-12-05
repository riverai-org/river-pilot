use std::{collections::HashMap, os::unix::fs::PermissionsExt};

use anyhow::Result;
use serde_json::Value;

use crate::{
    action::{Action, Actor, dispatch},
    answers_tests::tool_model,
    model::Placement,
    queue::{Delivery, RequestOrigin},
    stop_all_tests::{core_with_model, create, until},
};

/// The output of every bash call the model got back, by call id.
fn outputs(requests: &[Value]) -> HashMap<String, String> {
    requests
        .iter()
        .flat_map(|body| body["input"].as_array().cloned().unwrap_or_default())
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| {
            (
                item["call_id"].as_str().unwrap_or_default().to_owned(),
                item["output"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_threads_tools_get_their_own_tmpdir_until_it_retires() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = tool_model(r#"printf %s "$TMPDIR""#)?;
    let core = core_with_model(root.path(), &model.url)?;
    let threads = {
        let mut store = core.state.store.lock();
        [create(&mut store, "First")?, create(&mut store, "Second")?]
    };
    for id in &threads {
        let (_, delivered) = crate::queue::submit(
            &core,
            id,
            "Print TMPDIR".into(),
            Vec::new(),
            Vec::new(),
            Delivery::Now,
            RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(id),
        )?;
        delivered.await??;
    }
    until("both turns to finish", || {
        let store = core.state.store.lock();
        Ok(outputs(&requests.lock()).len() == 2
            && threads
                .iter()
                .all(|id| store.thread(id).is_ok_and(|thread| !thread.status.busy())))
    })
    .await?;

    // The root this data root's threads got, inside the test's data root.
    let tmpdirs = river_pilot_harness::tmpdir::existing_root(
        &crate::agent::tmpdir_parent(&core),
        &crate::agent::tmpdir_record(&core),
    )
    .expect("the tools made a TMPDIR root");
    assert_eq!(tmpdirs.parent(), Some(root.path()));
    let dir = |id: &str| tmpdirs.join(river_pilot_harness::tmpdir::key(id));
    let mut seen: Vec<String> = outputs(&requests.lock()).into_values().collect();
    seen.sort();
    let mut expected: Vec<String> = threads
        .iter()
        .map(|id| dir(id).display().to_string())
        .collect();
    expected.sort();
    assert_eq!(seen, expected, "each thread's bash sees its own TMPDIR");
    for id in &threads {
        let mode = fs_err::metadata(dir(id))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{id}'s TMPDIR is private");
    }

    let interrupted = tmpdirs.join(format!(".removing-{}", uuid::Uuid::new_v4()));
    fs_err::create_dir(&interrupted)?;
    dispatch(
        &core,
        Actor::User,
        Action::SetPlacement {
            id: threads[0].clone(),
            placement: Placement::Retired,
        },
    )
    .await?;
    until(
        "the retired thread's TMPDIR and an interrupted removal to go",
        || Ok(!dir(&threads[0]).exists() && !interrupted.exists()),
    )
    .await?;
    assert!(
        dir(&threads[1]).is_dir(),
        "an active thread keeps its TMPDIR"
    );
    core.state.agent.shutdown();
    fs_err::remove_dir_all(dir(&threads[1]))?;
    Ok(())
}
