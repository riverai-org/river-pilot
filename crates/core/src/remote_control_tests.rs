use std::{sync::atomic::Ordering, time::Duration};

use anyhow::{Context, Result};
use serde_json::json;
use uuid::Uuid;

use crate::{
    action::{Action, Actor, permitted},
    model::Workspace,
    queue::{Delivery, RequestOrigin},
    remote_control::{
        ImportArgs, NewThreadArgs, PHONE_THREAD_FIELDS, Sender, SnapshotArgs, create_for_phone,
        first_message_sent, fits, fits_within, for_phone, labelled, labelled_instance,
        phone_repo_urls, phone_snapshot, short_hostname, snapshot, test_name, title_only,
    },
    store::Store,
};

fn thread(store: &mut Store, root: &std::path::Path, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: root.to_string_lossy().into_owned(),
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

fn item(store: &mut Store, thread: &str, id: &str, kind: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":thread,"item":{
        "id":id,"threadId":thread,"kind":kind,"text":text,"state":"complete"
    }}))?;
    Ok(())
}

#[test]
fn remote_control_steers_threads_and_arranges_warps_but_not_threads() {
    let allowed = [
        json!({"action":"send","id":"t","prompt":"hi","skills":[],"attachments":[]}),
        json!({"action":"stop","id":"t"}),
        json!({"action":"approve","id":"t","request":"r","allow":true,"answers":{}}),
        json!({"action":"set_unread","id":"t","unread":false}),
        json!({"action":"set_model","id":"t","model":"m","effort":"high","window":0}),
        json!({"action":"set_placement","id":"t","placement":"backlog"}),
        json!({"action":"set_placement","id":"t","placement":"retired"}),
        json!({"action":"set_placement","id":"t","placement":"active"}),
        json!({"action":"move_warp","warp":"w","placement":"active","before":null}),
        json!({"action":"update_warp","warp":"w","name":"Payments","color":null}),
    ];
    let denied = [
        json!({"action":"move_thread","id":"t","position":0,"warp":null}),
        json!({"action":"select_thread","id":"t"}),
        json!({"action":"close_thread","id":"t"}),
        json!({"action":"save_draft","id":"t","draft":"x","scroll":null}),
        json!({"action":"set_config","patch":{"keepAwake":false}}),
        json!({"action":"set_instructions","id":"t","instructions":""}),
        json!({"action":"delete_warp","warp":"w"}),
    ];
    for action in allowed {
        let action: Action = serde_json::from_value(action).unwrap();
        assert!(permitted(&Actor::RemoteControl, &action), "{action:?}");
    }
    for action in denied {
        let action: Action = serde_json::from_value(action).unwrap();
        assert!(!permitted(&Actor::RemoteControl, &action), "{action:?}");
    }
}

#[test]
fn a_phone_is_sent_only_the_thread_fields_it_decodes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Noted")?;
    store.set_scratchpad(&id, &"x".repeat(4096), 0)?;
    store.patch(json!({"id": id, "instructions": "be brief"}))?;
    let stored = serde_json::to_value(store.view(&store.thread(&id)?)?)?;
    assert_eq!(stored["scratchpad"].as_str().map(str::len), Some(4096));

    let snapshot = crate::remote_control::snapshot(&store)?;
    let sent = snapshot["threads"][0]
        .as_object()
        .context("the snapshot lists the thread")?;
    for (field, value) in sent {
        assert!(
            PHONE_THREAD_FIELDS.contains(&field.as_str()),
            "a phone was sent `{field}`, which it does not decode"
        );
        assert_eq!(value, &stored[field], "`{field}` is the row's own value");
    }
    for field in [
        "id",
        "title",
        "cwd",
        "model",
        "placement",
        "position",
        "status",
        "unread",
    ] {
        assert!(
            sent.contains_key(field),
            "the app cannot decode a row without `{field}`"
        );
    }
    assert_eq!(
        snapshot["sidebarThreads"][0]["host"], stored["host"],
        "the sidebar row still names the thread's host"
    );
    Ok(())
}

#[test]
fn phone_orders_reviewers_and_finished_children_from_snapshots_and_live_events() -> Result<()> {
    use crate::model::{Delegation, Role};
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let author = thread(&mut store, root.path(), "Author")?;
    let reviewer = thread(&mut store, root.path(), "Reviewer")?;
    let child = thread(&mut store, root.path(), "Child")?;
    let mut review = store.thread(&reviewer)?;
    review.role = Some(Role::Reviewer {
        author: author.clone(),
    });
    review.draft = "private draft".into();
    store.save_thread(&review)?;
    let mut delegated = store.thread(&child)?;
    delegated.parent = Some(author.clone());
    delegated.delegation = Some(Delegation::Finished);
    store.save_thread(&delegated)?;

    for snapshot in [
        snapshot(&store)?,
        phone_snapshot(&store, serde_json::from_value(json!({"retired":false}))?)?,
    ] {
        for field in ["threads", "sidebarThreads"] {
            let rows = snapshot[field].as_array().unwrap();
            let row = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap();
            assert_eq!(row(&reviewer)["role"]["author"], author);
            assert_eq!(row(&reviewer)["sidebarPending"], true);
            assert!(row(&reviewer).get("draft").is_none());
            assert_eq!(row(&child)["delegation"], "finished");
            assert_eq!(row(&child)["parent"], author);
            for t in [&review, &delegated] {
                let event = crate::warps::thread_event(&store, t)?;
                let live = for_phone("river-pilot-event", &event);
                let sidebar =
                    crate::remote_control::sidebar_thread(&event["thread"], &Default::default())
                        .unwrap();
                for key in [
                    "position",
                    "lastUsedAt",
                    "role",
                    "delegation",
                    "sidebarPending",
                ] {
                    assert_eq!(row(&t.id)[key], live["thread"][key]);
                    assert_eq!(row(&t.id)[key], sidebar[key]);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn phone_indicators_survive_snapshots_and_events_without_sending_private_bodies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Scheduled")?;
    let mut t = store.thread(&id)?;
    let until = "2030-01-01T12:00:00Z";
    t.draft = "unsent body".into();
    t.flags.insert("private".into());
    t.hold = "Waiting for review".into();
    t.queue_paused = true;
    t.sleep = Some(serde_json::from_value(
        json!({"until":until,"reminder":"reminder body","pending":false,"tick":true}),
    )?);
    t.persistent = Some(crate::model::Persistence::new(60));
    t.nudge = Some(serde_json::from_value(json!({"task":"task body"}))?);
    store.save_thread(&t)?;
    let event = crate::warps::thread_event(&store, &t)?;
    let live = for_phone("river-pilot-event", &event);
    let sidebar =
        crate::remote_control::sidebar_thread(&event["thread"], &Default::default()).unwrap();
    let expected = json!({"sleepUntil":until,"tick":true,"persistent":true,"queuePaused":true,
        "privateThread":true,"hasDraft":true,"openTask":true,"hold":"Waiting for review"});
    for snapshot in [
        snapshot(&store)?,
        phone_snapshot(&store, serde_json::from_value(json!({"retired":false}))?)?,
    ] {
        for row in [
            &snapshot["threads"][0],
            &snapshot["sidebarThreads"][0],
            &live["thread"],
            &sidebar,
        ] {
            assert_eq!(row["indicator"], expected);
            assert_eq!(row["sidebarPending"], true);
            assert!(!row.to_string().contains("body"));
        }
    }
    store.patch(json!({"id": id, "placement": "retired"}))?;
    let archived = phone_snapshot(&store, serde_json::from_value(json!({"retired":false}))?)?;
    assert_eq!(archived["threads"][0]["indicator"]["privateThread"], true);
    Ok(())
}

#[test]
fn a_phone_is_sent_what_an_idle_thread_waits_for_and_an_older_one_still_draws_a_ring() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Held")?;
    let long = "x".repeat(200);
    let mut t = store.thread(&id)?;
    for (waiting, nudge, status, expected) in [
        (
            json!({"prs":[41]}),
            json!(null),
            "idle",
            json!({"openTask":true,"waitingFor":{"prs":[41]}}),
        ),
        (
            json!({"thread":"captain"}),
            json!(null),
            "idle",
            json!({"openTask":true,"waitingFor":{"thread":"captain"}}),
        ),
        (
            json!({"text":long}),
            json!(null),
            "idle",
            json!({"openTask":true,"waitingFor":{"text":long[..160]}}),
        ),
        // Another computer's thread whose wait it keeps to itself.
        (
            json!({}),
            json!(null),
            "idle",
            json!({"openTask":true,"waitingFor":{}}),
        ),
        // An open task is drawn instead, and a working thread waits for nothing.
        (
            json!({"prs":[41]}),
            json!({"task":"PR #41: checks failed"}),
            "idle",
            json!({"openTask":true}),
        ),
        (
            json!({"thread":"captain"}),
            json!(null),
            "running",
            json!(null),
        ),
    ] {
        t.waiting_for = serde_json::from_value(waiting)?;
        t.nudge = serde_json::from_value(nudge)?;
        t.status = serde_json::from_value(json!(status))?;
        let event = crate::warps::thread_event(&store, &t)?;
        let live = for_phone("river-pilot-event", &event);
        let compact =
            crate::remote_control::sidebar_thread(&event["thread"], &Default::default()).unwrap();
        for row in [&live["thread"], &compact] {
            assert_eq!(row["indicator"], expected);
            assert_eq!(row["sidebarPending"], true);
        }
    }
    Ok(())
}

#[test]
fn a_ready_result_always_reports_whether_the_parent_accepted_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Review")?;
    let mut child = store.thread(&id)?;
    child.parent = Some("caller".into());
    child.delegation = Some(crate::model::Delegation::ResultReady);
    for accepted in [false, true] {
        child.acknowledged = accepted.then(|| "delivery".into());
        let event = crate::warps::thread_event(&store, &child)?;
        let live = for_phone("river-pilot-event", &event);
        let compact =
            crate::remote_control::sidebar_thread(&event["thread"], &Default::default()).unwrap();
        for row in [&live["thread"], &compact] {
            assert_eq!(
                row["indicator"],
                json!({"acknowledged":accepted,"conversation":false})
            );
        }
    }
    Ok(())
}

#[test]
fn a_thread_event_reaches_a_phone_with_only_the_fields_it_decodes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Noted")?;
    store.set_scratchpad(&id, &"x".repeat(4096), 0)?;
    let event = crate::warps::thread_event(&store, &store.thread(&id)?)?;
    assert_eq!(
        event["thread"]["scratchpad"].as_str().map(str::len),
        Some(4096)
    );

    let payload = for_phone("river-pilot-event", &event);
    assert_eq!(
        (&payload["kind"], &payload["threadId"]),
        (&event["kind"], &event["threadId"])
    );
    let sent = payload["thread"]
        .as_object()
        .context("the event carries the thread")?;
    for (field, value) in sent {
        assert!(
            PHONE_THREAD_FIELDS.contains(&field.as_str()),
            "a phone was sent `{field}` in an event, which it does not decode"
        );
        assert_eq!(
            value, &event["thread"][field],
            "`{field}` is the row's own value"
        );
    }
    for field in [
        "id",
        "title",
        "cwd",
        "model",
        "placement",
        "position",
        "status",
        "unread",
    ] {
        assert!(
            sent.contains_key(field),
            "the app cannot decode an event without `{field}`"
        );
    }

    let mut imported = event.clone();
    imported["items"] = json!([{"id": "i1"}]);
    let payload = for_phone("river-pilot-event", &imported);
    assert_eq!(
        payload["items"], imported["items"],
        "items beside the row are untouched"
    );

    let status = json!({"kind": "status", "threadId": id, "status": "running"});
    let payload = for_phone("river-pilot-event", &status);
    assert_eq!(payload, status, "an event with no thread goes out as it is");

    let mut gone = event.clone();
    gone["thread"]["deleted"] = json!(true);
    let payload = for_phone("river-pilot-event", &gone);
    assert_eq!(
        payload,
        json!({"kind": "threadDeleted", "threadId": id, "deleted": true}),
        "a deleted thread is still announced as a deletion"
    );

    let warps = json!({"thread": {"scratchpad": "kept"}});
    let payload = for_phone("river-pilot-warps", &warps);
    assert_eq!(
        payload, warps,
        "only a `river-pilot-event` carries a thread's row"
    );
    Ok(())
}

/// `RiverPilotThread` as it was declared at each revision of the app's
/// `Model.swift` that changed it, copied whole with
/// `git show <commit>:apps/ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift
/// | sed -n '/^public struct RiverPilotThread:/,/^}/p'`. A build of the app made
/// from any revision decodes one of these.
const THREAD_MODELS: [(&str, &str); 2] = [
    (
        "1d72bdff507e",
        include_str!("fixtures/river-pilot-thread-1d72bdff507e.swift"),
    ),
    (
        "6de56b1a9f4f",
        include_str!("fixtures/river-pilot-thread-6de56b1a9f4f.swift"),
    ),
];

/// The stored properties the struct `name` decodes in `source`, each with
/// whether a reply must carry it: the name of one is its key, since the
/// struct's `Codable` is synthesized. `required` is the least number of
/// required properties a correct read finds.
fn decoded(name: &str, required: usize, source: &str, of: &str) -> Result<Vec<(String, bool)>> {
    let body = source
        .split_once(&format!("public struct {name}:"))
        .with_context(|| format!("{of} declares {name}"))?
        .1
        .split_once("public init(")
        .with_context(|| format!("{name}'s stored properties come before its init in {of}"))?
        .0;
    anyhow::ensure!(
        !body.contains("CodingKeys"),
        "{name} renames its keys in {of}; compare the keys, not the property names"
    );
    let properties: Vec<(String, bool)> = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("public var "))
        .filter(|property| !property.contains('{'))
        .filter_map(|property| property.split_once(':'))
        .map(|(name, kind)| (name.to_owned(), !kind.trim().ends_with('?')))
        .collect();
    anyhow::ensure!(
        properties.iter().filter(|(_, needed)| *needed).count() >= required,
        "read {properties:?} as {name}'s stored properties in {of}"
    );
    Ok(properties)
}

/// `RiverPilotThread` as it was declared at each revision of the Android app's
/// `Model.kt` that changed it, copied whole with
/// `git show <commit>:apps/android/kit/src/main/kotlin/ai/river/pilot/kit/Model.kt
/// | sed -n '/^data class RiverPilotThread(/,/^}/p'`. A build of the app made
/// from any revision decodes one of these.
const ANDROID_THREAD_MODELS: [(&str, &str); 1] = [(
    "6a47328367f1",
    include_str!("fixtures/river-pilot-thread-android-6a47328367f1.kt"),
)];

/// The properties the class `name` decodes in the Android app's `source`,
/// each with whether a reply must carry it: the name of one is its key,
/// and `RiverPilotJson` reads an absent key as a property's default, or as null
/// for a nullable one (`explicitNulls = false`).
fn android_decoded(
    name: &str,
    required: usize,
    source: &str,
    of: &str,
) -> Result<Vec<(String, bool)>> {
    let body = source
        .split_once(&format!("data class {name}("))
        .with_context(|| format!("{of} declares {name}"))?
        .1
        .split_once("\n)")
        .with_context(|| format!("{name}'s constructor closes in {of}"))?
        .0;
    anyhow::ensure!(
        !body.contains("@SerialName"),
        "{name} renames its keys in {of}; compare the keys, not the property names"
    );
    let properties: Vec<(String, bool)> = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("val "))
        .filter_map(|property| property.split_once(':'))
        .map(|(name, kind)| {
            let kind = kind.trim().trim_end_matches(',');
            (name.to_owned(), !kind.contains('=') && !kind.ends_with('?'))
        })
        .collect();
    anyhow::ensure!(
        properties.iter().filter(|(_, needed)| *needed).count() >= required,
        "read {properties:?} as {name}'s properties in {of}"
    );
    Ok(properties)
}

/// A file of one of the phone apps, which live beside `river-pilot-core`.
fn app_source(path: &str) -> Result<String> {
    let apps = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let apps = apps
        .parent()
        .context("river-pilot-core has a parent directory")?;
    Ok(fs_err::read_to_string(apps.join("../apps").join(path))?)
}

/// Asserts a phone is sent every field in `models`, each a revision of
/// `RiverPilotThread` and the properties it decodes, and that the row of a
/// thread just created carries each one a build cannot decode without.
fn assert_phones_decode(models: Vec<(&str, Vec<(String, bool)>)>) -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    thread(&mut store, root.path(), "Sent")?;
    let snapshot = crate::remote_control::snapshot(&store)?;
    let sent = snapshot["threads"][0]
        .as_object()
        .context("the snapshot lists the thread")?;
    for (revision, properties) in models {
        for (property, required) in properties {
            assert!(
                PHONE_THREAD_FIELDS.contains(&property.as_str()),
                "RiverPilotThread at {revision} decodes `{property}`, which PHONE_THREAD_FIELDS does not send"
            );
            assert!(
                !required || sent.contains_key(&property),
                "RiverPilotThread at {revision} cannot decode a row without `{property}`, and a phone's row lacks it"
            );
        }
    }
    Ok(())
}

// Released builds require position. Current builds also accept rows without one.
fn current_thread_fields(properties: Vec<(String, bool)>) -> Vec<(String, bool)> {
    let required: Vec<_> = properties
        .iter()
        .filter_map(|(name, required)| required.then_some(name.as_str()))
        .collect();
    assert_eq!(
        required,
        [
            "id",
            "title",
            "cwd",
            "model",
            "placement",
            "status",
            "unread"
        ]
    );
    assert!(properties.contains(&("position".into(), false)));
    properties
}

/// Every build of the iOS app is sent each field it decodes: `RiverPilotThread`
/// in the app's source today and at every revision that changed it. A
/// property the app starts to decode is one this host must send.
#[test]
fn the_phone_thread_fields_cover_what_every_build_of_the_ios_app_decodes() -> Result<()> {
    let current = app_source("ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift")?;
    let mut models = THREAD_MODELS
        .into_iter()
        .map(|(revision, source)| Ok((revision, decoded("RiverPilotThread", 8, source, revision)?)))
        .collect::<Result<Vec<_>>>()?;
    let app = "the iOS app's source";
    models.push((
        app,
        current_thread_fields(decoded("RiverPilotThread", 7, &current, app)?),
    ));
    assert_phones_decode(models)
}

/// The same for the Android app, which reads the same `snapshot` and events.
#[test]
fn the_phone_thread_fields_cover_what_every_build_of_the_android_app_decodes() -> Result<()> {
    let current = app_source("android/kit/src/main/kotlin/ai/river/pilot/kit/Model.kt")?;
    let mut models = ANDROID_THREAD_MODELS
        .into_iter()
        .map(|(revision, source)| {
            Ok((
                revision,
                android_decoded("RiverPilotThread", 8, source, revision)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let app = "the Android app's source";
    models.push((
        app,
        current_thread_fields(android_decoded("RiverPilotThread", 7, &current, app)?),
    ));
    assert_phones_decode(models)
}

#[test]
fn a_snapshot_without_retired_threads_sends_their_titles_and_keeps_open_ones() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active = thread(&mut store, root.path(), "Active")?;
    let retired = thread(&mut store, root.path(), "Retired")?;
    let queued = thread(&mut store, root.path(), "Retired, queued")?;
    let unread = thread(&mut store, root.path(), "Retired, unread")?;
    for id in [&retired, &queued, &unread] {
        store.patch(json!({"id": id, "placement": "retired"}))?;
    }
    store.set_unread(&unread, true)?;
    let message = json!({"id": "queued", "threadId": queued, "prompt": "next", "skills": [], "attachments": [], "state": "queued"});
    store.conn.execute(
        "INSERT INTO queued_messages VALUES('queued', ?1, ?2)",
        [&queued, &message.to_string()],
    )?;
    let ids = |snapshot: &serde_json::Value| -> Vec<String> {
        let mut ids: Vec<String> = snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|thread| thread["id"].as_str().map(str::to_owned))
            .collect();
        ids.sort();
        ids
    };

    let all = snapshot(&store)?;
    let mut every = vec![
        active.clone(),
        retired.clone(),
        queued.clone(),
        unread.clone(),
    ];
    every.sort();
    assert_eq!(
        ids(&all),
        every,
        "a phone that sends no argument gets every owned thread"
    );
    assert!(all.get("retired").is_none() && all.get("retiredTitles").is_none());

    let args: SnapshotArgs = serde_json::from_value(json!({"retired": false}))?;
    let live = phone_snapshot(&store, args)?;
    let mut open = vec![active.clone(), queued.clone(), unread.clone()];
    open.sort();
    assert_eq!(
        ids(&live),
        open,
        "a retired thread with a queued message or unread stays"
    );
    assert_eq!(live["retired"], json!(false));
    assert_eq!(live["retiredTitles"], json!({retired.as_str(): "Retired"}));
    assert_eq!(live["sidebarThreads"], all["sidebarThreads"]);
    Ok(())
}

#[test]
fn a_live_only_snapshot_sends_no_activity_and_only_listed_repositories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_string_lossy().into_owned();
    store.conn.execute(
        "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'url','https://github.com/o/r'))",
        [json!([null, cwd]).to_string()],
    )?;
    let edits = |store: &mut Store, id: &str| -> Result<()> {
        for file in 0..5 {
            store.event(&json!({"kind": "edit", "threadId": id, "path": format!("crates/core/src/some/deep/module/file_{file}.rs"), "added": 3, "removed": 1}))?;
        }
        Ok(())
    };
    let active = thread(&mut store, root.path(), "Active")?;
    edits(&mut store, &active)?;
    for n in 0..200 {
        let retired = thread(&mut store, root.path(), &format!("Retired {n}"))?;
        edits(&mut store, &retired)?;
        store.patch(json!({"id": retired, "placement": "retired"}))?;
    }

    let all = snapshot(&store)?;
    assert_eq!(
        all["repoUrls"].as_object().map(|rows| rows.len()),
        Some(201),
        "a phone that sends no argument gets every thread's repository"
    );
    assert_eq!(
        all["activity"].as_object().map(|rows| rows.len()),
        Some(201)
    );

    let args: SnapshotArgs = serde_json::from_value(json!({"retired": false}))?;
    let live = phone_snapshot(&store, args)?;
    assert!(
        live.get("activity").is_none(),
        "no phone decodes `activity`"
    );
    assert_eq!(
        live["repoUrls"],
        json!({active.as_str(): "https://github.com/o/r"}),
        "only the listed thread's repository is sent"
    );
    assert_eq!(
        live["retiredTitles"].as_object().map(|rows| rows.len()),
        Some(200)
    );
    let every = serde_json::to_vec(&all)?.len();
    let titles = serde_json::to_vec(&live["retiredTitles"])?.len();
    let rest = serde_json::to_vec(&live)?.len() - titles;
    assert!(
        rest < 16 * 1024,
        "with 200 retired threads the reply outside `retiredTitles` is {rest} bytes, and {titles} with them; the full reply is {every}"
    );
    Ok(())
}

/// Both phone apps decode a `retired: false` reply: it carries every
/// `Snapshot` property either app requires, and leaves out no property
/// either app reads.
#[test]
fn both_phone_apps_decode_a_snapshot_without_retired_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    thread(&mut store, root.path(), "Listed")?;
    let args: SnapshotArgs = serde_json::from_value(json!({"retired": false}))?;
    let live = phone_snapshot(&store, args)?;
    let ios = app_source("ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift")?;
    let android = app_source("android/kit/src/main/kotlin/ai/river/pilot/kit/Model.kt")?;
    for (app, properties) in [
        ("iOS", decoded("Snapshot", 4, &ios, "the iOS app's source")?),
        (
            "Android",
            android_decoded("Snapshot", 4, &android, "the Android app's source")?,
        ),
    ] {
        for (property, required) in properties {
            assert_ne!(
                property, "activity",
                "the {app} app decodes `activity`, which a `retired: false` reply leaves out"
            );
            assert!(
                !required || live.get(&property).is_some(),
                "the {app} app cannot decode a snapshot without `{property}`"
            );
        }
    }
    Ok(())
}

#[test]
fn a_retired_thread_is_a_title_only_when_nothing_about_it_is_open() {
    let open = std::collections::HashSet::from(["queued"]);
    let row = json!({"id": "t", "placement": "retired", "unread": false});
    assert!(title_only(&row, "t", &open));
    assert!(!title_only(&row, "queued", &open), "a queued message");
    for (field, value) in [
        ("placement", json!("active")),
        ("unread", json!(true)),
        ("delegate", json!(true)),
        ("publication", json!({})),
        ("flags", json!(["private"])),
        (
            "setup",
            json!({"state": "preparing", "detail": "Copying history"}),
        ),
    ] {
        let mut kept = row.clone();
        kept[field] = value;
        assert!(!title_only(&kept, "t", &open), "{field} keeps the row");
    }
}

#[test]
fn sidebar_snapshot_and_updates_remove_retired_and_deleted_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active = thread(&mut store, root.path(), "Active")?;
    let retired = thread(&mut store, root.path(), "Retired")?;
    store.patch(json!({"id": retired, "placement": "retired"}))?;
    let snapshot = crate::remote_control::snapshot(&store)?;
    assert_eq!(snapshot["sidebarThreads"].as_array().unwrap().len(), 1);
    let mut changes = crate::remote_control::SidebarChanges::new([active.clone()].into_iter());
    let mut deleted = serde_json::to_value(store.thread(&active)?)?;
    deleted["deleted"] = json!(true);
    changes.push(
        &json!({"kind":"thread", "threadId": active, "thread": deleted}),
        true,
    );
    let batch = changes.take().unwrap();
    assert_eq!(
        batch["sidebar"][0],
        json!({"id":active, "removed":true, "deleted":true})
    );
    changes.push(
        &json!({"kind":"thread", "threadId": retired, "thread": store.thread(&retired)?}),
        true,
    );
    changes.push(
        &json!({"kind":"status", "threadId": retired, "status":"idle"}),
        true,
    );
    assert!(changes.take().is_none());
    Ok(())
}

#[test]
fn sidebar_deletion_survives_retirement_on_the_owner_and_replica() -> Result<()> {
    for initially_retired in [false, true] {
        let owner_root = tempfile::tempdir()?;
        let replica_root = tempfile::tempdir()?;
        let mut owner = Store::open(owner_root.path())?;
        let mut replica = Store::open(replica_root.path())?;
        let id = thread(&mut owner, owner_root.path(), "Delete after retirement")?;
        if initially_retired {
            owner.patch(json!({"id": id, "placement": "retired"}))?;
        }
        replica.replica_put_thread(&owner.thread(&id)?)?;
        let visible = if initially_retired {
            Vec::new()
        } else {
            vec![id.clone()]
        };
        let mut owner_changes =
            crate::remote_control::SidebarChanges::new(visible.clone().into_iter());
        let mut replica_changes = crate::remote_control::SidebarChanges::new(visible.into_iter());
        owner.patch(json!({"id": id, "placement": "retired"}))?;
        let retired = serde_json::to_value(owner.thread(&id)?)?;
        let retired_replica = replica.replica_receive(&retired, true)?;
        for (changes, retired) in [
            (&mut owner_changes, retired),
            (&mut replica_changes, retired_replica),
        ] {
            changes.push(
                &json!({"kind":"thread", "threadId":id, "thread":retired}),
                true,
            );
            let retirement = changes.take();
            if initially_retired {
                assert!(retirement.is_none());
            } else {
                assert_eq!(
                    retirement.unwrap()["sidebar"][0],
                    json!({"id":id, "removed":true})
                );
            }
        }
        let deleted = serde_json::to_value(owner.delete_thread(&id)?)?;
        let deleted_replica = replica.replica_receive(&deleted, true)?;
        owner_changes.push(
            &crate::client_view::event(&json!({"kind":"thread", "threadId":id, "thread":deleted})),
            true,
        );
        replica_changes.push(
            &json!({"kind":"thread", "threadId":id, "thread":deleted_replica}),
            true,
        );
        for changes in [&mut owner_changes, &mut replica_changes] {
            assert_eq!(
                changes.take().unwrap()["sidebar"][0],
                json!({"id":id, "removed":true, "deleted":true})
            );
        }
    }
    Ok(())
}

#[test]
fn sidebar_catchup_coalesces_visible_rows_and_merges_status_without_transcripts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Sidebar")?;
    let template = serde_json::to_value(store.thread(&id)?)?;
    let mut changes = crate::remote_control::SidebarChanges::new(std::iter::empty());
    for index in 0..1657 {
        let id = format!("thread-{index}");
        let mut row = template.clone();
        row["id"] = json!(id);
        row["placement"] = json!(if index < 43 { "active" } else { "retired" });
        changes.push(&json!({"kind":"thread", "threadId":id, "thread":row, "items":[{"text":"Never send this body"}]}), true);
        changes.push(
            &json!({"kind":"status", "threadId":id, "status":"waiting"}),
            true,
        );
    }
    let batch = changes.take().unwrap();
    assert_eq!(batch["sidebar"].as_array().unwrap().len(), 43);
    for update in batch["sidebar"].as_array().unwrap() {
        assert_eq!(update["thread"]["status"], "waiting");
        assert!(update["thread"].get("cwd").is_none());
        assert!(update.get("items").is_none());
    }
    assert!(changes.take().is_none());
    Ok(())
}

#[test]
fn no_client_means_no_pending_sidebar_batch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Sidebar")?;
    let row = serde_json::to_value(store.thread(&id)?)?;
    let mut changes = crate::remote_control::SidebarChanges::new(std::iter::empty());
    changes.push(
        &json!({"kind":"thread", "threadId":id, "thread":row}),
        false,
    );
    assert!(changes.take().is_none());
    Ok(())
}

#[test]
fn a_sidebar_of_any_size_keeps_the_newest_change_of_each_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Sidebar")?;
    let template = serde_json::to_value(store.thread(&id)?)?;
    // More visible threads than a sidebar once could have, and one more
    // that becomes visible.
    let visible: Vec<String> = (0..5000).map(|n| format!("thread-{n}")).collect();
    let mut changes = crate::remote_control::SidebarChanges::new(visible.iter().cloned());
    let every: Vec<String> = visible
        .iter()
        .cloned()
        .chain(["thread-new".to_owned()])
        .collect();
    // Each thread changes twice, with a 1 KiB title: megabytes of changes
    // wait to be sent.
    for round in 0..2 {
        for id in &every {
            let mut row = template.clone();
            row["id"] = json!(id);
            row["placement"] = json!("active");
            row["title"] = json!(format!("{round}{}", "x".repeat(1024)));
            changes.push(&json!({"kind":"thread", "threadId":id, "thread":row}), true);
            changes.push(
                &json!({"kind":"status", "threadId":id, "status":"waiting"}),
                true,
            );
        }
    }
    let batch = changes.take().context("a batch")?;
    let updates = batch["sidebar"].as_array().context("updates")?;
    assert_eq!(updates.len(), every.len(), "one change per thread");
    assert!(batch.to_string().len() > 5 * 1024 * 1024);
    for update in updates {
        assert!(
            update["thread"]["title"]
                .as_str()
                .is_some_and(|title| title.starts_with('1')),
            "the newest row: {}",
            update["id"]
        );
        assert_eq!(update["thread"]["status"], "waiting");
    }
    assert!(changes.take().is_none());
    Ok(())
}

#[test]
fn thread_import_arguments_name_the_sender_and_refuse_oversized_manifests() -> Result<()> {
    let args: ImportArgs = serde_json::from_value(
        json!({"manifest":{"schemaVersion":4},"from":{"id":"h1","name":"Laptop"}}),
    )?;
    assert_eq!(
        args.from,
        Sender {
            id: "h1".into(),
            name: "Laptop".into()
        }
    );
    assert_eq!(args.manifest["schemaVersion"], 4);
    assert!(serde_json::from_value::<ImportArgs>(json!({"manifest":{}})).is_err());
    fits(&json!({"transcript": []}))?;
    // Past the 50 MiB an older build allowed: this machine holds it.
    fits(&json!({"transcript": "x".repeat(51 * 1024 * 1024)}))?;
    let manifest = json!({"transcript": "x".repeat(1024 * 1024)});
    let size = serde_json::to_vec(&manifest)?.len();
    fits_within(&manifest, size)?;
    let error = fits_within(&manifest, size - 1).unwrap_err().to_string();
    assert!(
        error.contains("more than this computer can hold"),
        "{error}"
    );
    assert!(error.contains(&format!("{size} bytes")), "{error}");
    assert!(error.contains(&format!("({} bytes", size - 1)), "{error}");
    Ok(())
}

#[test]
fn thread_export_manifests_carry_what_import_needs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Portable")?;
    item(&mut store, &id, "m1", "assistant", "Hello")?;
    let manifest = store.manifest(&id)?;
    assert_eq!(manifest["schemaVersion"], 4);
    assert_eq!(manifest["details"]["thread"]["id"], id);
    assert_eq!(manifest["details"]["thread"]["host"], store.host);
    assert_eq!(manifest["transcript"][0]["id"], "m1");
    assert_eq!(manifest["transcript"][0]["text"], "Hello");
    Ok(())
}

#[test]
fn short_hostname_drops_the_domain() {
    assert_eq!(
        short_hostname("vm-ada.us-east4-a.c.example.internal"),
        "vm-ada"
    );
    assert_eq!(short_hostname("devbox"), "devbox");
}

#[test]
fn only_a_test_run_names_its_machine_by_the_fixture_name() {
    let fixture = || Some("devbox".to_owned());
    assert_eq!(test_name(true, fixture()), fixture());
    // Outside a test run the variable does nothing.
    assert_eq!(test_name(false, fixture()), None);
    // Nor does an empty one: the machine's own name stands.
    assert_eq!(test_name(true, Some(String::new())), None);
    assert_eq!(test_name(true, Some("  ".to_owned())), None);
    assert_eq!(test_name(true, None), None);
}

#[test]
fn a_dev_build_names_its_machine_apart_from_the_installed_build() {
    let machine = "Ada's MacBook Pro".to_owned();
    assert_eq!(labelled(machine.clone(), false), machine);
    assert_eq!(
        labelled(machine.clone(), true),
        "Ada's MacBook Pro (dev build)"
    );
    assert_eq!(
        labelled_instance(machine.clone(), false, Some("River Pilot Test")),
        "Ada's MacBook Pro (River Pilot Test)"
    );
    assert_eq!(
        labelled_instance(machine, true, Some("River Pilot Test")),
        "Ada's MacBook Pro (River Pilot Test, dev build)"
    );
}

#[test]
fn a_phone_is_sent_the_repositories_of_the_live_threads_this_host_owns() -> Result<()> {
    let root = tempfile::tempdir()?;
    let other_root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let mut other = Store::open(other_root.path())?;
    let owned = thread(&mut store, root.path(), "Owned")?;
    let deleted = thread(&mut store, root.path(), "Deleted")?;
    store.mark_deleted(&deleted)?;
    // A replica in the same directory shares the workspace's cache row.
    let replica = thread(&mut other, root.path(), "Replica")?;
    store.replica_put_thread(&other.thread(&replica)?)?;
    store.claim_stale_repos(None)?;
    let url = "https://github.com/acme/app";
    store.record_repo_lookups(&[(root.path().to_string_lossy().into_owned(), Ok(url.into()))])?;
    assert!(
        !store.repo_urls()?.contains_key(&replica),
        "a replica's repository is its owner's to send"
    );

    let expected = std::collections::HashMap::from([(owned, url.to_owned())]);
    assert_eq!(phone_repo_urls(&store)?, expected);
    assert_eq!(snapshot(&store)?["repoUrls"], json!(expected));
    Ok(())
}

/// A store left by an older build with shared published-thread records loads
/// as it is. The published thread and a teammate's conversation with it are
/// local threads like any other, the conversation is not delegated work,
/// and opening and reading the store rewrite none of their rows, so the
/// older build, taking its turn on the same store, still finds them as it
/// left them.
#[test]
fn an_older_builds_team_threads_load_and_stay_as_they_were() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (published, conversation) = {
        let mut store = Store::open(root.path())?;
        let published = thread(&mut store, root.path(), "Helper")?;
        let conversation = thread(&mut store, root.path(), "A teammate's question")?;
        // Legacy published-thread metadata written by an older build.
        let publication = json!({
            "name": "helper",
            "description": "Answers questions",
            "audience": ["@example.com"],
            "instructions": "Be brief.",
        });
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.publication',json(?2)) WHERE id=?1",
            rusqlite::params![published, publication.to_string()],
        )?;
        let caller = json!({
            "agent": "ada/helper",
            "conversation": "c1",
            "caller": {"login": "ann@example.com", "host": "h2", "hostName": "Ann's Mac"},
        });
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.parent',?2,'$.published',json(?3)) WHERE id=?1",
            rusqlite::params![conversation, published, caller.to_string()],
        )?;
        store.conn.execute(
            "INSERT INTO team_conversations(agent,conversation,thread_id) VALUES('ada/helper','c1',?1)",
            [&conversation],
        )?;
        (published, conversation)
    };
    let footprint = |store: &Store| -> Result<Vec<serde_json::Value>> {
        crate::store::rows(
            &store.conn,
            "SELECT json_array(id,body) FROM threads WHERE id IN (?1,?2)
            UNION ALL SELECT json_array(agent,conversation,thread_id) FROM team_conversations",
            rusqlite::params![published, conversation],
        )
    };
    let before = footprint(&Store::open(root.path())?)?;
    assert_eq!(
        before.len(),
        3,
        "both threads and the conversation: {before:?}"
    );

    let store = Store::open(root.path())?;
    let threads = store.threads()?;
    let helper = threads
        .iter()
        .find(|thread| thread.id == published)
        .context("the published thread")?;
    assert_eq!(
        helper.publication.as_ref().map(|p| p.name.as_str()),
        Some("helper")
    );
    let question = threads
        .iter()
        .find(|thread| thread.id == conversation)
        .context("the conversation")?;
    assert_eq!(question.parent.as_deref(), Some(published.as_str()));
    assert_eq!(
        question.published.as_ref().map(|p| p.caller.login.as_str()),
        Some("ann@example.com")
    );
    assert!(!question.delegated(), "a conversation never awaits review");
    assert!(
        serde_json::to_value(question)?["published"].is_object(),
        "clients still see it as a conversation"
    );
    assert_eq!(footprint(&store)?, before, "no row is rewritten");
    Ok(())
}

#[test]
fn a_phone_starts_an_untitled_thread_in_a_warp_and_its_folder_and_never_names_one() -> Result<()> {
    struct Silent;
    impl crate::app::Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let folder =
        river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?);
    let warp = store.create_warp("Payments")?.id;
    let project = thread(&mut store, &folder, "Refunds")?;
    store.assign_warp(&project, Some(&warp))?;
    // A warp whose only thread's folder is gone, as after a worktree cleanup.
    let gone = tempfile::tempdir()?;
    let gone_folder =
        river_pilot_installer::ipc::strip_windows_verbatim(gone.path().canonicalize()?);
    let stale_warp = store.create_warp("Ledger")?.id;
    let stale = thread(&mut store, &gone_folder, "Old ledger")?;
    store.assign_warp(&stale, Some(&stale_warp))?;
    drop(gone);
    let default = tempfile::tempdir()?;
    let default_folder =
        river_pilot_installer::ipc::strip_windows_verbatim(default.path().canonicalize()?)
            .to_string_lossy()
            .into_owned();
    let config = crate::config::Config {
        default_workspace: default_folder.clone(),
        ..crate::config::Config::default()
    };
    let install = crate::app::Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(install, store, config, None)?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let core = crate::app::Core::new(
            state.clone(),
            std::sync::Arc::new(Silent),
            std::sync::Arc::new(crate::app::NoopPlatform),
        );
        let args: NewThreadArgs = serde_json::from_value(json!({
            "id": Uuid::new_v4().to_string(), "request": Uuid::new_v4().to_string(),
            "prompt": "Fix the refund webhook", "warp": warp,
        }))?;
        let created = create_for_phone(&core, &args, false).await?;
        assert_eq!(
            created["cwd"],
            json!(folder.to_string_lossy()),
            "it works in the warp's folder"
        );
        let row = state.store.lock().thread(&args.id)?;
        assert_eq!(
            row.warp.as_deref(),
            Some(warp.as_str()),
            "it joins the warp"
        );
        assert!(
            row.untitled,
            "the first message names a phone-started thread"
        );
        assert!(
            row.user_model_at.is_some(),
            "a phone-started thread is the user's"
        );
        let again = create_for_phone(&core, &args, false).await?;
        assert_eq!(
            again["id"], created["id"],
            "a retry returns the thread the first call made"
        );
        // Once the first message is recorded, a retry of it counts as sent,
        // and the same request with other text is refused.
        assert!(!first_message_sent(&state.store.lock(), &args)?);
        item(&mut state.store.lock(), &args.id, &args.request, "user", &args.prompt)?;
        assert!(first_message_sent(&state.store.lock(), &args)?);
        let edited: NewThreadArgs = serde_json::from_value(json!({
            "id": args.id, "request": args.request, "prompt": "Fix the refund webhook and the docs", "warp": warp,
        }))?;
        assert!(
            first_message_sent(&state.store.lock(), &edited).is_err(),
            "a retry with other text is refused, not acknowledged"
        );
        let elsewhere: NewThreadArgs = serde_json::from_value(json!({
            "id": args.id, "request": args.request, "prompt": args.prompt,
        }))?;
        assert!(
            create_for_phone(&core, &elsewhere, false).await.is_err(),
            "an ID reused with another warp is refused, not answered as a repeat"
        );

        let stale_args: NewThreadArgs = serde_json::from_value(json!({
            "id": Uuid::new_v4().to_string(), "request": "s", "prompt": "Reconcile", "warp": stale_warp,
        }))?;
        let fallback = create_for_phone(&core, &stale_args, false).await?;
        assert_eq!(fallback["cwd"], json!(default_folder), "a removed folder is not reused");
        assert_eq!(
            state.store.lock().thread(&stale_args.id)?.warp.as_deref(),
            Some(stale_warp.as_str())
        );

        let empty: NewThreadArgs = serde_json::from_value(json!({
            "id": Uuid::new_v4().to_string(), "request": "r", "prompt": "  ",
        }))?;
        assert!(create_for_phone(&core, &empty, false).await.is_err());
        anyhow::Ok(())
    })?;
    for named in [
        json!({"cwd": "/"}),
        json!({"projectOf": "t"}),
        json!({"model": "m"}),
    ] {
        let mut args = json!({"id": Uuid::new_v4().to_string(), "request": "r", "prompt": "Go"});
        args.as_object_mut()
            .context("args")?
            .extend(named.as_object().context("named")?.clone());
        assert!(
            serde_json::from_value::<NewThreadArgs>(args).is_err(),
            "a phone names no folder, thread or model: {named}"
        );
    }
    Ok(())
}

#[test]
fn a_phone_is_told_which_of_its_newer_features_this_host_serves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, root.path(), "Tuned")?;
    store.patch(
        json!({"id": id, "model": "gpt-6-astra", "effort": "xhigh", "contextWindow": 1_000_000}),
    )?;
    let snapshot = snapshot(&store)?;
    for capability in ["models", "modelSettings", "needs", "attachments"] {
        assert_eq!(
            snapshot["capabilities"][capability], true,
            "a phone offers `{capability}` only to a host that lists it"
        );
    }
    let row = &snapshot["threads"][0];
    assert_eq!(
        (&row["model"], &row["effort"], &row["contextWindow"]),
        (&json!("gpt-6-astra"), &json!("xhigh"), &json!(1_000_000)),
        "the picker opens on what the thread runs with"
    );
    Ok(())
}

#[test]
fn a_phones_model_list_carries_each_models_efforts_and_context_windows() {
    let config = crate::config::Config::default();
    let list = crate::remote_control::phone_models(
        &config,
        json!({"models": [
            {"id": "gpt-6-astra", "api": "responses", "owner": "openai",
             "efforts": ["low", "medium", "high", "xhigh"]},
            {"id": "glm-5.3", "api": "responses", "owner": "glm", "efforts": []},
        ], "errors": []}),
    );
    assert_eq!(list["defaultModel"], json!(config.default_model));
    assert_eq!(list["defaultEffort"], json!(config.default_effort));
    assert_eq!(
        list["models"][0]["efforts"],
        json!(["low", "medium", "high", "xhigh"]),
        "a model keeps the efforts its provider's dialect gives it"
    );
    assert_eq!(
        list["models"][1]["efforts"],
        json!([]),
        "a model that takes no effort is offered none"
    );
    for model in list["models"].as_array().into_iter().flatten() {
        let id = model["id"].as_str().unwrap_or_default();
        assert_eq!(
            model["contextWindows"],
            json!(config.model_info(id).context_windows),
            "`set_model` accepts exactly the windows the phone is offered for {id}"
        );
        assert_eq!(
            model["contextWindows"][0],
            json!(config.window(id, 0)),
            "the first window is the model's default"
        );
    }
}

#[test]
fn a_phone_saves_an_attachment_on_the_host_and_a_file_too_large_is_refused() -> Result<()> {
    use base64::Engine as _;
    struct Silent;
    impl crate::app::Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let install = crate::app::Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let config = crate::config::Config::default();
    let state = std::sync::Arc::new(crate::app::State::new(install, store, config, None)?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let core = crate::app::Core::new(
            state.clone(),
            std::sync::Arc::new(Silent),
            std::sync::Arc::new(crate::app::NoopPlatform),
        );
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let saved = crate::remote_control::answer(
            &core,
            "save_attachment",
            json!({"name": "notes.txt", "mediaType": "text/plain", "bytesBase64": encode(b"from the phone")}),
        )
        .await?;
        assert_eq!(
            (&saved["name"], &saved["mediaType"]),
            (&json!("notes.txt"), &json!("text/plain"))
        );
        let path = std::path::PathBuf::from(saved["path"].as_str().context("the saved path")?);
        assert_eq!(fs_err::read(&path)?, b"from the phone");
        assert_eq!(
            path.parent(),
            Some(root.path().join("attachments").as_path()),
            "the file is kept where the desktop keeps its own attachments"
        );
        // What `send` then names is this value, as the desktop's own attach returns it.
        let action = json!({"action": "send", "id": "t", "prompt": "", "skills": [], "attachments": [saved], "delivery": "steer"});
        assert!(permitted(&Actor::RemoteControl, &serde_json::from_value::<Action>(action)?));

        let large = crate::remote_control::answer(
            &core,
            "save_attachment",
            json!({"name": "big.bin", "mediaType": "application/octet-stream", "bytesBase64": encode(&vec![0; 20 * 1024 * 1024 + 1])}),
        )
        .await;
        assert!(
            large.is_err_and(|error| format!("{error:#}").contains("20 MiB")),
            "a file over the desktop's own limit is refused"
        );
        // Too long to decode to 20 MiB or less, and not even base64: refused
        // by its length, so it is never decoded (a decode would fail first).
        let unread = crate::remote_control::answer(
            &core,
            "save_attachment",
            json!({"name": "big.bin", "mediaType": "application/octet-stream", "bytesBase64": "!".repeat((20 * 1024 * 1024usize).div_ceil(3) * 4 + 1)}),
        )
        .await;
        assert!(
            unread.is_err_and(|error| format!("{error:#}").contains("20 MiB")),
            "an encoding too long for the limit is refused before it is decoded"
        );
        anyhow::Ok(())
    })
}

/// Every action the Android app's `RemoteActionsTest` writes out is one this
/// host parses and lets a phone take: the test's raw strings are read from
/// its source, so a shape the app changes is checked against `Action` here.
#[test]
fn the_actions_the_android_app_writes_parse_and_are_allowed_from_a_phone() -> Result<()> {
    let source = app_source("android/kit/src/test/kotlin/ai/river/pilot/kit/RemoteActionsTest.kt")?;
    let written: Vec<String> = source
        .split("\"\"\"")
        .filter(|text| text.starts_with("{\"action\":"))
        .map(|text| text.replace("${Fixtures.SHIP}", "t"))
        .collect();
    let mut names = std::collections::HashSet::new();
    for wire in &written {
        let action: Action = serde_json::from_str(wire)
            .with_context(|| format!("the host does not parse {wire}"))?;
        assert!(
            permitted(&Actor::RemoteControl, &action),
            "a phone may not {}",
            action.name()
        );
        names.insert(action.name());
    }
    for name in [
        "send",
        "resume",
        "set_model",
        "edit_queued",
        "stop_all",
        "resume_all",
        "kill_thread_and_tools",
        "dismiss_need",
        "restore_need",
        "complete_need",
        "dismiss_alert",
        "dismiss_error",
        "set_placement",
    ] {
        assert!(names.contains(name), "the Android test writes no `{name}`");
    }
    // Fields a default would hide if the app misnamed them.
    let stop_all = written
        .iter()
        .find(|wire| wire.contains("stop_all"))
        .context("stop_all")?;
    assert!(matches!(
        serde_json::from_str(&stop_all.replace("true", "false"))?,
        Action::StopAll {
            include_acting: false
        }
    ));
    let model = written
        .iter()
        .find(|wire| wire.contains("1000000"))
        .context("set_model with a window")?;
    assert!(matches!(
        serde_json::from_str(model)?,
        Action::SetModel {
            context_window: Some(1_000_000),
            ..
        }
    ));
    Ok(())
}

#[test]
fn a_phone_is_told_needs_you_changed_without_being_sent_the_desktops_list() {
    // The desktop's event carries every linked host's items; a phone reads this host's own.
    assert!(
        !river_pilot_relay_protocol::FORWARDED_EVENTS.contains(&"river-pilot-needs-human"),
        "the list itself is not forwarded"
    );
    assert_eq!(
        for_phone(crate::phone_feed::NEEDS_CHANGED, &json!({})),
        json!({}),
        "the event that asks a phone to call `needs` carries nothing"
    );
}

#[test]
fn live_only_snapshot_matches_startup_snapshot_with_thousands_of_retired_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_string_lossy().into_owned();
    store.conn.execute(
        "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'url','https://github.com/org/repo'))",
        [json!([null, cwd]).to_string()],
    )?;
    store.remember_peer("peer-named", "build-vm", &[])?;
    store.remember_peer("peer-blank", "   ", &[])?;

    // Active, backlog, and open retired owned threads.
    let active = thread(&mut store, root.path(), "Active")?;
    let backlog = thread(&mut store, root.path(), "Backlog")?;
    store.patch(json!({"id": backlog, "placement": "backlog"}))?;
    let retired_unread = thread(&mut store, root.path(), "Retired unread")?;
    store.patch(json!({"id": retired_unread, "placement": "retired"}))?;
    store.set_unread(&retired_unread, true)?;
    let retired_queued = thread(&mut store, root.path(), "Retired queued")?;
    store.patch(json!({"id": retired_queued, "placement": "retired"}))?;
    let q_msg = json!({"id": "q-1", "threadId": retired_queued, "prompt": "hi", "skills": [], "attachments": [], "state": "queued"});
    store.conn.execute(
        "INSERT INTO queued_messages VALUES('q-1', ?1, ?2)",
        [&retired_queued, &q_msg.to_string()],
    )?;
    let retired_setup = thread(&mut store, root.path(), "Retired setup")?;
    store.patch(json!({"id": retired_setup, "placement": "retired"}))?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.setup', json(?2)) WHERE id = ?1",
        rusqlite::params![
            retired_setup,
            json!({"state": "preparing", "detail": "Init"}).to_string()
        ],
    )?;
    let retired_approval = thread(&mut store, root.path(), "Retired approval")?;
    store.patch(json!({"id": retired_approval, "placement": "retired"}))?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'appr-1', ?2, 9)",
        rusqlite::params![
            retired_approval,
            json!({"id": "appr-1", "threadId": retired_approval, "kind": "approval", "state": "pending", "text": "Allow"}).to_string()
        ],
    )?;
    let retired_tool = thread(&mut store, root.path(), "Retired tool")?;
    store.patch(json!({"id": retired_tool, "placement": "retired"}))?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'tool-1', ?2, 8)",
        rusqlite::params![
            retired_tool,
            json!({"id": "tool-1", "threadId": retired_tool, "kind": "tool", "state": "running", "text": "bash"}).to_string()
        ],
    )?;
    let retired_question = thread(&mut store, root.path(), "Retired pending question")?;
    store.patch(json!({"id": retired_question, "placement": "retired"}))?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'q-item', ?2, 10)",
        rusqlite::params![
            retired_question,
            json!({
                "id": "q-item",
                "threadId": retired_question,
                "kind": "question",
                "state": "pending",
                "text": "Pick",
                "request": {"questions": [{"id": "q1", "question": "Pick", "answer": {"attachments": [{"name": "pic.png"}]}}]}
            })
            .to_string()
        ],
    )?;
    let retired_alert = thread(&mut store, root.path(), "Retired alert")?;
    store.patch(json!({"id": retired_alert, "placement": "retired"}))?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'sys-1', ?2, 11)",
        rusqlite::params![
            retired_alert,
            json!({"id": "sys-1", "threadId": retired_alert, "kind": "system", "state": "open", "text": "Heads up"}).to_string()
        ],
    )?;

    // Deleted tombstone with dangling open item/queued/alert/inbox rows.
    let deleted = thread(&mut store, root.path(), "Deleted")?;
    store.mark_deleted(&deleted)?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'del-sys', ?2, 12)",
        rusqlite::params![
            deleted,
            json!({"id": "del-sys", "threadId": deleted, "kind": "system", "state": "open", "text": "Gone"}).to_string()
        ],
    )?;
    let del_q = json!({"id": "q-del", "threadId": deleted, "prompt": "gone", "skills": [], "attachments": [], "state": "queued"});
    store.conn.execute(
        "INSERT INTO queued_messages VALUES('q-del', ?1, ?2)",
        [&deleted, &del_q.to_string()],
    )?;

    let template = store.thread(&active)?;

    // Replicated peer threads: one remembered peer, one blank name, one unremembered peer, one retired replica.
    for (id, host, placement, title) in [
        (
            "peer-t1",
            "peer-named",
            crate::model::Placement::Active,
            "Remote active",
        ),
        (
            "peer-t2",
            "peer-blank",
            crate::model::Placement::Backlog,
            "Remote blank",
        ),
        (
            "peer-t3",
            "peer-unknown",
            crate::model::Placement::Active,
            "Remote unknown",
        ),
        (
            "peer-t4",
            "peer-named",
            crate::model::Placement::Retired,
            "Remote retired",
        ),
    ] {
        let mut row = template.clone();
        row.id = id.into();
        row.host = host.into();
        row.placement = placement;
        row.title = title.into();
        row.position = 50;
        store.conn.execute(
            "INSERT INTO threads(id, body) VALUES(?1, ?2)",
            rusqlite::params![id, serde_json::to_string(&row)?],
        )?;
    }

    // 2,500 retired read idle owned threads with bulky bodies.
    {
        let tx = store.conn.transaction()?;
        let padding = "x".repeat(512);
        for n in 0..2500 {
            let id = format!("ret-{n:04}");
            let mut row = template.clone();
            row.id = id.clone();
            row.host = store.host.clone();
            row.title = format!("Retired {n}");
            row.placement = crate::model::Placement::Retired;
            row.position = 1000 + n;
            row.scratchpad = padding.clone();
            tx.execute(
                "INSERT INTO threads(id, body) VALUES(?1, ?2)",
                rusqlite::params![id, serde_json::to_string(&row)?],
            )?;
        }
        tx.commit()?;
    }

    let lean = phone_snapshot(&store, serde_json::from_value(json!({"retired": false}))?)?;
    let legacy = crate::remote_control::phone_snapshot_via_startup(
        &store,
        serde_json::from_value(json!({"retired": false}))?,
    )?;
    let mut lean_keys: Vec<&String> = lean.as_object().unwrap().keys().collect();
    let mut legacy_keys: Vec<&String> = legacy.as_object().unwrap().keys().collect();
    lean_keys.sort();
    legacy_keys.sort();
    assert_eq!(lean_keys, legacy_keys, "snapshot top-level keys differ");
    for key in &lean_keys {
        assert_eq!(
            lean.get(key.as_str()),
            legacy.get(key.as_str()),
            "mismatch on snapshot field `{key}`"
        );
    }
    assert_eq!(
        lean, legacy,
        "lean retired:false snapshot must match startup_snapshot() filtered path identically"
    );
    assert_eq!(lean["retired"], json!(false));
    assert_eq!(
        lean["retiredTitles"].as_object().map(|rows| rows.len()),
        Some(2500)
    );

    // Verify optional hostName on sidebarThreads rows.
    let sidebar = lean["sidebarThreads"]
        .as_array()
        .context("sidebarThreads")?;
    let by_id: std::collections::HashMap<&str, &serde_json::Value> = sidebar
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    assert_eq!(
        by_id[active.as_str()]["hostName"],
        json!(crate::remote_control::computer_name()),
        "owned sidebar row carries local computer name"
    );
    assert_eq!(
        by_id["peer-t1"]["hostName"],
        json!("build-vm"),
        "remembered peer sidebar row carries peer name"
    );
    assert!(
        by_id["peer-t2"].get("hostName").is_none(),
        "blank peer name is omitted"
    );
    assert!(
        by_id["peer-t3"].get("hostName").is_none(),
        "unremembered peer omits hostName instead of sending raw host id"
    );
    assert!(!by_id.contains_key("peer-t4"), "retired replica excluded");
    assert!(!by_id.contains_key(deleted.as_str()), "deleted excluded");

    // Verify SidebarChanges live updates also attach hostName and omit raw host ids.
    let mut changes = crate::remote_control::SidebarChanges::with_host_names(
        std::iter::empty(),
        std::collections::HashMap::from([
            ("peer-named".into(), "build-vm".into()),
            ("peer-raw".into(), "peer-raw".into()),
        ]),
    );
    changes.push(
        &json!({
            "kind": "thread",
            "threadId": "peer-live",
            "thread": {"id": "peer-live", "host": "peer-named", "title": "Live", "placement": "active"}
        }),
        true,
    );
    changes.push(
        &json!({
            "kind": "thread",
            "threadId": "peer-raw-live",
            "thread": {"id": "peer-raw-live", "host": "peer-raw", "title": "Raw", "placement": "active"}
        }),
        true,
    );
    let batch = changes.take().context("sidebar batch")?;
    let updates: std::collections::HashMap<&str, &serde_json::Value> = batch["sidebar"]
        .as_array()
        .context("sidebar array")?
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    assert_eq!(
        updates["peer-live"]["thread"]["hostName"],
        json!("build-vm")
    );
    assert!(
        updates["peer-raw-live"]["thread"].get("hostName").is_none(),
        "raw host id equal to name must never be emitted as hostName"
    );

    // Reopen the store so `seed_remembered_peers` runs on `peer-unknown` (which
    // seeds `peers.body.name = host_id`). `hostName` must still be omitted so
    // raw host UUIDs never leak to phones after a restart.
    drop(store);
    let reopened = Store::open(root.path())?;
    let reopened_snap = phone_snapshot(
        &reopened,
        serde_json::from_value(json!({"retired": false}))?,
    )?;
    let reopened_by_id: std::collections::HashMap<&str, &serde_json::Value> =
        reopened_snap["sidebarThreads"]
            .as_array()
            .context("reopened sidebarThreads")?
            .iter()
            .filter_map(|row| Some((row["id"].as_str()?, row)))
            .collect();
    assert_eq!(
        reopened_by_id["peer-t1"]["hostName"],
        json!("build-vm"),
        "remembered peer keeps display name across restart"
    );
    assert!(
        reopened_by_id["peer-t3"].get("hostName").is_none(),
        "seeded fallback peer row (name == host_id) must not leak raw host id as hostName"
    );
    Ok(())
}

/// Proves the lean `retired: false` path reads retired read idle rows purely
/// from SQLite metadata without deserializing their full `Thread` JSON body
/// (unlike `startup_snapshot()`, which fails if any retired row omits required
/// `Thread` fields).
#[test]
fn live_only_snapshot_never_deserializes_retired_read_idle_bodies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active = thread(&mut store, root.path(), "Active")?;
    store.conn.execute(
        "INSERT INTO threads(id, body) VALUES('retired-minimal', ?1)",
        [json!({
            "id": "retired-minimal",
            "host": store.host,
            "placement": "retired",
            "title": "Retired minimal",
            "position": 500,
            "unread": false,
        })
        .to_string()],
    )?;
    assert!(
        store.startup_snapshot().is_err(),
        "startup_snapshot() deserializes every retired thread body"
    );
    let live = phone_snapshot(&store, serde_json::from_value(json!({"retired": false}))?)?;
    assert_eq!(live["retired"], json!(false));
    assert_eq!(
        live["retiredTitles"],
        json!({"retired-minimal": "Retired minimal"})
    );
    assert_eq!(live["threads"].as_array().map(Vec::len), Some(1));
    assert_eq!(live["threads"][0]["id"], json!(active));
    Ok(())
}

/// Every `send` a phone app puts on the wire steers a running turn: the
/// current iOS shape, an older build's `queue` (its offline outbox and its
/// fallbacks) and one with no delivery, over `act` and over `command`, and a
/// steer that reaches a thread whose queue a Stop paused. Each is recorded as
/// a steer when the host takes it, before any delivery runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_phone_send_steers_a_running_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = crate::stop_all_tests::create(&mut store, "Busy, then a phone's message")?;
    drop(store);
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let (_, started) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    tokio::time::timeout(Duration::from_secs(10), started).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Held, so no delivery takes a message out of the queue before it is read.
    let guard = core.state.agent.lock_delivery(&id).await?;
    let send = |delivery: Option<&str>| {
        let request = Uuid::new_v4().to_string();
        let mut action = json!({
            "action": "send", "id": id, "request": request, "prompt": "From the phone",
            "skills": [], "attachments": [],
        });
        if let Some(delivery) = delivery {
            action["delivery"] = json!(delivery);
        }
        (request, action)
    };
    let command =
        || json!({"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()});
    let mut cases = Vec::new();
    for (label, delivery) in [
        ("steer", Some("steer")),
        ("queue", Some("queue")),
        ("no delivery", None),
    ] {
        let (request, action) = send(delivery);
        cases.push((
            format!("act, {label}"),
            false,
            request,
            "act",
            json!({"action": action}),
        ));
        let (request, action) = send(delivery);
        cases.push((
            format!("command, {label}"),
            false,
            request,
            "command",
            json!({"command": command(), "action": action}),
        ));
    }
    let (request, action) = send(Some("steer"));
    cases.push((
        "act, steer, queue paused".into(),
        true,
        request,
        "act",
        json!({"action": action}),
    ));
    for (label, paused, request, call, args) in cases {
        if paused {
            core.state.store.lock().pause_queue(&id)?;
        }
        let task = tokio::spawn({
            let (core, call) = (core.clone(), call.to_owned());
            async move { crate::remote_control::answer(&core, &call, args).await }
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let message = loop {
            if let Ok(message) = core.state.store.lock().queued_message(&id, &request) {
                break message;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "{label}: the host took the message"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(message.steer, "{label}: the phone's message steers");
        task.abort();
    }
    drop(guard);
    core.state.agent.shutdown();
    Ok(())
}

/// A command a phone sent as `queue` before an update, sent again by the
/// updated app as `steer` (or by the old one as `queue`), is the same
/// request: the receipt answers it, and the message the host took steers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_command_sent_again_with_another_delivery_is_answered_from_its_receipt()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = crate::stop_all_tests::create(&mut store, "Busy, then a phone's command")?;
    drop(store);
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let (_, started) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    tokio::time::timeout(Duration::from_secs(10), started).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let request = Uuid::new_v4().to_string();
    let command =
        json!({"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()});
    let args = |delivery: &str| {
        json!({"command": command, "action": {
            "action": "send", "id": id, "request": request, "prompt": "From the outbox",
            "skills": [], "attachments": [], "delivery": delivery,
        }})
    };
    let guard = core.state.agent.lock_delivery(&id).await?;
    let first = tokio::spawn({
        let (core, args) = (core.clone(), args("queue"));
        async move { crate::remote_control::answer(&core, "command", args).await }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let message = loop {
        if let Ok(message) = core.state.store.lock().queued_message(&id, &request) {
            break message;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the host took the message"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(message.steer, "the command's message steers");
    drop(guard);
    tokio::time::timeout(Duration::from_secs(10), first).await???;
    for delivery in ["steer", "queue"] {
        let again = crate::remote_control::answer(&core, "command", args(delivery))
            .await
            .with_context(|| format!("the command sent again as {delivery}"))?;
        assert_eq!(
            again[crate::receipts::REPEATED],
            true,
            "{delivery}: {again}"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

struct TestPeerSession {
    peer_core: crate::app::Core,
    caller_host: String,
    shared: bool,
    state_shared: bool,
    capabilities: Vec<String>,
    connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    seen_deliveries: std::sync::Arc<parking_lot::Mutex<Vec<crate::queue::Delivery>>>,
}

impl crate::peers::Session for TestPeerSession {
    fn request(
        &self,
        request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        let peer_core = self.peer_core.clone();
        let caller_host = self.caller_host.clone();
        let calls = self.calls.clone();
        let seen_deliveries = self.seen_deliveries.clone();
        Box::pin(async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let record_delivery = |action: &crate::action::Action| {
                if let crate::action::Action::Send { delivery, .. } = action {
                    seen_deliveries.lock().push(*delivery);
                }
            };
            match &request {
                crate::session::Request::Act { action } => record_delivery(action),
                crate::session::Request::Command { run, .. } => {
                    if let crate::session::Request::Act { action } = run.as_ref() {
                        record_delivery(action);
                    }
                }
                _ => {}
            }
            crate::session::handle_in(
                &peer_core,
                crate::action::Actor::Peer(caller_host),
                request,
                None,
            )
            .await
        })
    }

    fn connected(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::Acquire)
    }

    fn state(&self) -> serde_json::Value {
        json!({
            "state": if self.connected() { "connected" } else { "disconnected" },
            "daemon": {
                "shared": self.state_shared,
                "capabilities": self.capabilities,
            }
        })
    }

    fn is_shared(&self) -> bool {
        self.shared
    }
}

#[test]
fn advertised_silence_uses_only_the_active_peer_link_clock() -> Result<()> {
    use crate::remote_control::{AdvertisedHost, owner_silence};
    let old = json!({"id":"a","name":"hub","protocol":1,"version":"1",
        "online":true,"synced":true,"directPair":false});
    let mut host: AdvertisedHost = serde_json::from_value(old.clone())?;
    assert_eq!(serde_json::to_value(&host)?, old);
    let since = "2026-01-01T00:00:00Z";
    for state in ["connected", "reconnecting"] {
        let link = json!({"state":state,"quietSince":since,"since":"2026-01-01T00:00:03Z"});
        host.silent_since = owner_silence(&link);
        let field = if state == "connected" {
            "quietSince"
        } else {
            "since"
        };
        assert_eq!(serde_json::to_value(&host)?["silentSince"], link[field]);
    }
    for state in ["connected", "offline", "incompatible", "connecting"] {
        assert!(owner_silence(&json!({"state":state,"since":since})).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn hub_proxy_advertises_and_proxies_personal_peers_but_excludes_shared_peers_and_shared_hub()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let personal_root = tempfile::tempdir()?;
    let shared_root = tempfile::tempdir()?;
    let state_shared_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let personal_core = crate::projector_tests::core(personal_root.path())?;
    let shared_core = crate::projector_tests::core(shared_root.path())?;
    let state_shared_core = crate::projector_tests::core(state_shared_root.path())?;
    let personal_tid = crate::projector_tests::thread(&personal_core, "Personal work")?;
    let _shared_tid = crate::projector_tests::thread(&shared_core, "Shared work")?;
    let _state_shared_tid = crate::projector_tests::thread(&state_shared_core, "Hello shared")?;

    let personal_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let personal_connected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let shared_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let state_shared_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let personal_peer = std::sync::Arc::new(crate::peers::Peer::new(
        personal_core.state.host.clone(),
        "build-vm".into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core: personal_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec![
                crate::link::DISMISS_QUESTION.into(),
                crate::link::RIVER_PILOT_EVENTS.into(),
            ],
            connected: personal_connected.clone(),
            calls: personal_calls.clone(),
            seen_deliveries: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    let shared_peer = std::sync::Arc::new(crate::peers::Peer::new(
        shared_core.state.host.clone(),
        "team-box".into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core: shared_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: true,
            state_shared: false,
            capabilities: Vec::new(),
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            calls: shared_calls.clone(),
            seen_deliveries: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    // Marked shared solely through `state()["daemon"]["shared"] == true` (session.is_shared() == false).
    let state_shared_peer = std::sync::Arc::new(crate::peers::Peer::new(
        state_shared_core.state.host.clone(),
        "hello-shared-box".into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core: state_shared_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: true,
            capabilities: Vec::new(),
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            calls: state_shared_calls.clone(),
            seen_deliveries: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    hub.state.peers.register(personal_peer)?;
    hub.state.peers.register(shared_peer)?;
    hub.state.peers.register(state_shared_peer)?;

    let own = river_pilot_relay_protocol::HostInfo {
        id: hub.state.host.clone(),
        name: "Laptop".into(),
        protocol: river_pilot_relay_protocol::PROTOCOL,
        version: hub.state.version.clone(),
    };
    let hosts = crate::remote_control::advertised_hosts(&hub, &own, false);
    let ids: Vec<&str> = hosts.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![hub.state.host.as_str(), personal_core.state.host.as_str()],
        "personal peer is advertised and both shared peers are excluded"
    );
    assert!(crate::remote_control::is_proxied_personal_peer(
        &hub,
        &personal_core.state.host
    ));
    assert!(!crate::remote_control::is_proxied_personal_peer(
        &hub,
        &shared_core.state.host
    ));
    assert!(!crate::remote_control::is_proxied_personal_peer(
        &hub,
        &state_shared_core.state.host
    ));

    // Shared peers (by trait OR hello daemon.shared) are refused before reaching the peer session.
    for (host, calls) in [
        (&shared_core.state.host, &shared_calls),
        (&state_shared_core.state.host, &state_shared_calls),
    ] {
        let err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            host,
            "test-device",
            "snapshot",
            json!({"retired": false}),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("shared host"),
            "shared peer refusal must be explicit: {err:#}"
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "shared peer session must never be invoked"
        );
    }

    // Personal peer snapshot succeeds, uses strict key allowlist (no desktop-only keys or stale
    // sidebarThreads), and derives capabilities from the peer's hello.
    let snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &personal_core.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(snap["threads"][0]["id"], json!(personal_tid));
    let keys: std::collections::HashSet<&str> = snap
        .as_object()
        .context("snapshot object")?
        .keys()
        .map(String::as_str)
        .collect();
    let expected: std::collections::HashSet<&str> = [
        "threads",
        "items",
        "queued",
        "alerts",
        "inboxPending",
        "outstandingRequests",
        "repoUrls",
        "warps",
        "retired",
        "retiredTitles",
        "capabilities",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        keys, expected,
        "proxied snapshot must expose only the explicit phone key allowlist (no config/home/notices/sidebarThreads)"
    );
    assert_eq!(snap["capabilities"]["sync"], json!(false));
    assert_eq!(snap["capabilities"]["turns"], json!(false));
    assert_eq!(snap["capabilities"]["steers"], json!(true));
    assert_eq!(snap["capabilities"]["models"], json!(true));
    assert_eq!(snap["capabilities"]["modelSettings"], json!(true));
    assert!(snap["capabilities"].get("accountLimits").is_none());
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &personal_core.state.host,
            "test-device",
            "account_limits",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(snap["capabilities"]["sidebarOrder"], json!(false));
    assert_eq!(snap["capabilities"]["dashboard"], json!(true));
    assert_eq!(snap["capabilities"]["items"], json!(true));
    assert_eq!(snap["capabilities"]["newThreads"], json!(true));
    assert_eq!(snap["capabilities"]["documents"], json!(true));
    assert_eq!(snap["capabilities"]["questionDismiss"], json!(true));
    assert_eq!(snap["capabilities"]["attachments"], json!(false));
    assert!(personal_calls.load(std::sync::atomic::Ordering::SeqCst) > 0);

    // Replicate personal_tid onto hub, then disconnect personal peer: still advertised with
    // online=false, synced=false; read-only snapshot serves replica, mutating calls are refused.
    {
        let mut repl_row = personal_core.state.store.lock().thread(&personal_tid)?;
        repl_row.host = personal_core.state.host.clone();
        crate::replica::apply_snapshot(
            &hub,
            &personal_core.state.host,
            &json!({"threads": [repl_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
    }
    personal_connected.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        crate::remote_control::advertised_hosts(&hub, &own, false).len(),
        1,
        "a phone that has not asked for away hosts is advertised only connected ones"
    );
    let offline_hosts = crate::remote_control::advertised_hosts(&hub, &own, true);
    assert_eq!(
        offline_hosts.len(),
        2,
        "disconnected personal peer stays advertised as offline (shared peers remain excluded)"
    );
    assert!(offline_hosts[0].online);
    assert!(offline_hosts[0].synced);
    assert_eq!(offline_hosts[1].id, personal_core.state.host);
    assert!(!offline_hosts[1].online);
    assert!(!offline_hosts[1].synced);
    assert!(!offline_hosts[1].direct_pair);
    let offline_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &personal_core.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(offline_snap["threads"][0]["id"], json!(personal_tid));
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &personal_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_unread", "id": personal_tid, "unread": true}}),
        )
        .await
        .is_err(),
        "mutating calls must fail when personal peer is offline"
    );
    personal_connected.store(true, std::sync::atomic::Ordering::Release);

    // Shared hub itself never advertises or proxies any peer.
    hub.state.peers.set_shared(true);
    let shared_hub_hosts = crate::remote_control::advertised_hosts(&hub, &own, true);
    assert_eq!(shared_hub_hosts.len(), 1);
    assert_eq!(shared_hub_hosts[0].id, hub.state.host);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &personal_core.state.host,
            "test-device",
            "snapshot",
            json!({}),
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn hub_proxy_enforces_central_privacy_filter_and_action_allowlist() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    let public_tid = crate::projector_tests::thread(&peer_core, "Public thread")?;
    let private_tid = crate::projector_tests::thread(&peer_core, "Private thread")?;
    {
        let mut store = peer_core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": public_tid,
            "item": {"id": "pub-1", "threadId": public_tid, "kind": "user", "state": "complete", "text": "hello public"}
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": private_tid,
            "item": {"id": "priv-1", "threadId": private_tid, "kind": "user", "state": "complete", "text": "top secret"}
        }))?;
        let mut priv_thread = store.thread(&private_tid)?;
        priv_thread.flags.insert("isolated".into());
        store.save_thread(&priv_thread)?;
    }

    let peer_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_deliveries = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let peer = std::sync::Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec![
                crate::link::DISMISS_QUESTION.into(),
                crate::link::ANSWER_ATTACHMENTS.into(),
                crate::link::RIVER_PILOT_EVENTS.into(),
            ],
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            calls: peer_calls.clone(),
            seen_deliveries: seen_deliveries.clone(),
        }),
    ));
    *peer.needs_human.lock() = json!([
        {
            "id": "n-own",
            "kind": "decision",
            "title": "Approve release",
            "url": "",
            "threadId": public_tid,
            "threadTitle": "Public thread",
            "since": "2026-12-11T00:00:00Z",
            "ownerHost": peer_core.state.host,
        },
        {
            "id": "n-third",
            "kind": "decision",
            "title": "Third host leak",
            "url": "",
            "threadId": "other-thread",
            "threadTitle": "Other",
            "since": "2026-12-11T00:00:00Z",
            "ownerHost": "third-host-id",
        }
    ]);
    hub.state.peers.register(peer)?;

    // Snapshot returns only the public thread; isolated/private thread is withheld by #30936.
    let snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    let thread_ids: Vec<&str> = snap["threads"]
        .as_array()
        .context("threads")?
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(thread_ids, vec![public_tid.as_str()]);

    // transcript_page succeeds on public thread and is refused by #30936 on isolated thread.
    let page = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "transcript_page",
        json!({"threadId": public_tid}),
    )
    .await?;
    assert_eq!(page["items"][0]["text"], json!("hello public"));
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "transcript_page",
            json!({"threadId": private_tid}),
        )
        .await
        .is_err(),
        "isolated thread transcript must be withheld by the central #30936 filter"
    );

    // Allowed phone action succeeds on public thread, refused on isolated thread.
    crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "set_unread", "id": public_tid, "unread": true}}),
    )
    .await?;
    assert!(peer_core.state.store.lock().thread(&public_tid)?.unread);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_unread", "id": private_tid, "unread": true}}),
        )
        .await
        .is_err()
    );

    // Desktop-only action is refused on the hub before reaching the peer session.
    let before_calls = peer_calls.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "delete_thread", "id": public_tid}}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        peer_calls.load(std::sync::atomic::Ordering::SeqCst),
        before_calls,
        "desktop-only action must be blocked on the hub before calling peer"
    );

    // Non-allowlisted calls (`unpair`, `thread_export`, `unknown`) are refused explicitly without touching the peer.
    for blocked in ["unpair", "thread_export", "thread_import", "unknown"] {
        assert!(
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_core.state.host,
                "test-device",
                blocked,
                json!({}),
            )
            .await
            .is_err(),
            "call `{blocked}` must be rejected by the explicit allowlist"
        );
    }
    assert_eq!(
        peer_calls.load(std::sync::atomic::Ordering::SeqCst),
        before_calls
    );

    // Proxied bare `act` phone sends always steer (`steer_from_phone`) for
    // River Pilot peers (`RIVER_PILOT_EVENTS`), while `command` preserves the
    // phone's delivery (forwarding `steer` without downgrading and keeping
    // legacy `queue` retries intact for exact-digest peers).
    for delivery in ["queue", "steer"] {
        let _ = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "send", "id": public_tid, "prompt": format!("act {delivery}"), "skills": [], "attachments": [], "delivery": delivery}}),
        )
        .await;
        let _ = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "command",
            json!({
                "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "send", "id": public_tid, "prompt": format!("command {delivery}"), "skills": [], "attachments": [], "delivery": delivery}
            }),
        )
        .await;
    }
    assert_eq!(
        *seen_deliveries.lock(),
        vec![
            crate::queue::Delivery::Steer,
            crate::queue::Delivery::Queue,
            crate::queue::Delivery::Steer,
            crate::queue::Delivery::Steer,
        ],
        "proxied act must steer and proxied command must preserve delivery for receipt identity"
    );

    // Proxied save_attachment & read_image forward cleanly over the host link.
    let saved = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "save_attachment",
        json!({"name": "note.txt", "mediaType": "text/plain", "bytesBase64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"proxied")}),
    )
    .await?;
    assert_eq!(saved["name"], json!("note.txt"));
    let img_root = tempfile::tempdir()?;
    let img_dir = img_root.path().to_string_lossy().into_owned();
    {
        let store = peer_core.state.store.lock();
        let mut row = store.thread(&public_tid)?;
        row.cwd = img_dir.clone();
        store.save_thread(&row)?;
    }
    let png_path = img_root.path().join("tiny.png");
    fs_err::write(&png_path, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])?;
    let image = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "read_image",
        json!({"path": "tiny.png", "cwd": img_dir}),
    )
    .await?;
    assert!(
        image["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,")),
        "proxied read_image returns encoded data URL: {image}"
    );

    // Proxied needs returns only the peer's own needs (filtering on ownerHost).
    let needs = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "needs",
        json!({}),
    )
    .await?;
    let need_ids: Vec<&str> = needs["needs"]
        .as_array()
        .context("needs array")?
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(need_ids, vec!["n-own"]);
    Ok(())
}

#[tokio::test]
async fn a_phone_opts_into_root_anchored_warp_moves_directly_and_through_a_hub() -> Result<()> {
    use std::sync::{Arc, atomic::AtomicBool};

    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::ROOT_WARP_MOVES));
    let (hub_dir, peer_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let hub = crate::projector_tests::core(hub_dir.path())?;
    let peer = crate::projector_tests::core(peer_dir.path())?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer.state.host.clone(),
        "VM".into(),
        Arc::new(TestPeerSession {
            peer_core: peer.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Default::default(),
            seen_deliveries: Default::default(),
        }),
    )))?;
    let (a, target, rows) = {
        let mut store = peer.state.store.lock();
        let a = store.create_warp("A")?;
        let b = store.create_warp("B")?;
        let c = store.create_warp("C")?;
        let mut rows = Vec::new();
        for (title, warp) in [("child", &b), ("C", &c), ("B", &b), ("A", &a)] {
            let id = thread(&mut store, peer_dir.path(), title)?;
            let mut row = store.thread(&id)?;
            row.position = rows.len() as i64;
            row.warp = Some(warp.id.clone());
            rows.push(row);
        }
        rows[0].parent = Some(rows[2].id.clone());
        (a, rows[1].id.clone(), rows)
    };
    hub.state.store.lock().save_warp(&a)?;
    for route in [&peer, &hub] {
        let call = |name, args| {
            crate::remote_control::answer_for_host(
                route,
                &route.state.host,
                &peer.state.host,
                "test-device",
                name,
                args,
            )
        };
        let snapshot = call("snapshot", json!({"retired":false})).await?;
        assert_eq!(snapshot["capabilities"]["rootWarpMoves"], true);
        let plain =
            json!({"action":"move_warp", "warp":a.id, "placement":"active", "before":target});
        let mut marked = plain.clone();
        marked["anchor"] = json!("root");
        // Old phones see B first. A root-aware phone sees C first, then B.
        for (action, expected) in [
            (plain, ["B", "child", "A", "C"]),
            (marked, ["A", "C", "B", "child"]),
        ] {
            let parsed: Action = serde_json::from_value(action.clone())?;
            assert_eq!(serde_json::to_value(parsed)?, action);
            for row in &rows {
                peer.state.store.lock().save_thread(row)?;
            }
            call("act", json!({"action":action})).await?;
            let moved = peer.state.store.lock().threads()?;
            assert_eq!(
                moved.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
                expected
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn unmarked_warp_move_keeps_a_loose_reviewer_and_backlog_child_in_place() -> Result<()> {
    use crate::model::{Delegation, Placement, Role};

    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let action = {
        let mut store = core.state.store.lock();
        let b = store.create_warp("B")?;
        let a = store.create_warp("A")?;
        let mut rows = Vec::new();
        for title in ["R", "B", "A", "P", "done"] {
            let id = thread(&mut store, dir.path(), title)?;
            let mut row = store.thread(&id)?;
            row.position = rows.len() as i64;
            rows.push(row);
        }
        rows[0].role = Some(Role::Reviewer {
            author: rows[3].id.clone(),
        });
        rows[1].warp = Some(b.id.clone());
        rows[2].warp = Some(a.id.clone());
        rows[4].placement = Placement::Backlog;
        rows[4].position = 0;
        rows[4].warp = Some(a.id);
        rows[4].parent = Some(rows[2].id.clone());
        rows[4].delegation = Some(Delegation::Finished);
        for row in &rows {
            store.save_thread(row)?;
        }
        json!({"action":"move_warp", "warp":b.id, "placement":"active", "before": rows[3].id})
    };
    crate::remote_control::answer_for_host(
        &core,
        &core.state.host,
        &core.state.host,
        "test-device",
        "act",
        json!({"action":action}),
    )
    .await?;
    let rows = core.state.store.lock().threads()?;
    assert_eq!(
        rows.iter()
            .filter(|t| t.placement == Placement::Active)
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        ["R", "A", "B", "P"]
    );
    assert!(
        rows.iter()
            .any(|t| t.title == "done" && t.placement == Placement::Backlog && t.position == 0)
    );
    Ok(())
}

/// Regression test for H -> P -> S transitive warp-edit isolation and proxied
/// snapshot `sharedHost` warp stripping:
/// - Hub `H` proxies personal peer `P`, while `P` is linked to shared daemon `S`.
/// - `UpdateWarp` (via both `act` and `command`) and `MoveWarp` targeting either
///   a shared warp known only to `P` or a shared warp replicated to both `H` and `P`
///   are rejected on `H` and never forwarded by `P` to `S`.
/// - `UpdateWarp` targeting a personal warp (`sharedHost == null`) succeeds.
/// - Proxied `snapshot` includes the personal warp and strips shared-host warps.
#[tokio::test]
async fn hub_proxy_blocks_shared_warp_edits_across_hops_and_strips_shared_warps_from_snapshot()
-> Result<()> {
    use serde_json::Value;
    use std::sync::Arc;

    struct SharedSpy {
        forwarded: Arc<parking_lot::Mutex<Vec<crate::session::Request>>>,
    }
    impl crate::peers::Session for SharedSpy {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.forwarded.lock().push(request);
            Box::pin(async { Ok(json!({"ok": true})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }
    struct PersonalPeerSession {
        peer_core: crate::app::Core,
        caller_host: String,
    }
    impl crate::peers::Session for PersonalPeerSession {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let peer_core = self.peer_core.clone();
            let caller_host = self.caller_host.clone();
            Box::pin(async move {
                crate::session::handle_in(
                    &peer_core,
                    crate::action::Actor::Peer(caller_host),
                    request,
                    None,
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;

    // Link shared daemon S to P (and replicate one shared warp to P only, and a
    // second shared warp to both H and P).
    let spy_forwarded = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let shared_host = "shared-team-box";
    peer_core
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            shared_host.into(),
            "Team Box".into(),
            Arc::new(SharedSpy {
                forwarded: spy_forwarded.clone(),
            }),
        )))?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        shared_host.into(),
        "Team Box".into(),
        Arc::new(SharedSpy {
            forwarded: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    let w_only_p = crate::warps::Warp {
        id: "11111111-1111-4111-8111-111111111111".into(),
        name: "Team Only P".into(),
        color: 1,
        style: Default::default(),
        shared_host: None,
    };
    let w_both = crate::warps::Warp {
        id: "22222222-2222-4222-8222-222222222222".into(),
        name: "Team Both".into(),
        color: 2,
        style: Default::default(),
        shared_host: None,
    };
    // Also replicate a shared-host thread onto P in "active" placement so a
    // valid personal-warp MoveWarp shifts it during reorder_warp.
    let shared_root = tempfile::tempdir()?;
    let shared_core = crate::projector_tests::core(shared_root.path())?;
    let shared_tid = crate::projector_tests::thread(&shared_core, "Secret team thread")?;
    let mut shared_thread = shared_core.state.store.lock().thread(&shared_tid)?;
    shared_thread.host = shared_host.into();
    shared_thread.position = 1;
    crate::replica::apply_snapshot(
        &peer_core,
        shared_host,
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [w_only_p, w_both],
            "dissolvedWarps": [],
        }),
    )?;
    crate::replica::apply_snapshot(
        &hub,
        shared_host,
        &json!({
            "threads": [],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [w_both],
            "dissolvedWarps": [],
        }),
    )?;

    // Create a shared personal warp (sharedHost == null) present on both H and P,
    // with p_tid at position 0 (before shared_thread at position 1) and p_tid2 at
    // position 2 so MoveWarp(before: None) shifts ALL THREE threads in "active".
    let p_tid = crate::projector_tests::thread(&peer_core, "VM task")?;
    let p_tid2 = crate::projector_tests::thread(&peer_core, "VM tail task")?;
    {
        let store = peer_core.state.store.lock();
        let mut r1 = store.thread(&p_tid)?;
        r1.position = 0;
        store.save_thread(&r1)?;
        let mut r2 = store.thread(&p_tid2)?;
        r2.position = 2;
        store.save_thread(&r2)?;
    }
    let w_personal = peer_core.state.store.lock().create_warp("Personal Dev")?;
    peer_core
        .state
        .store
        .lock()
        .assign_warp(&p_tid, Some(&w_personal.id))?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(PersonalPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
        }),
    )))?;
    crate::replica::apply_snapshot(
        &hub,
        &peer_core.state.host,
        &json!({
            "threads": [],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [w_personal],
            "dissolvedWarps": [],
        }),
    )?;

    // 1. Proxied snapshot includes personal warp and strips shared-host warps.
    let snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    let warp_ids: Vec<&str> = snap["warps"]
        .as_array()
        .context("warps array")?
        .iter()
        .filter_map(|w| w["id"].as_str())
        .collect();
    assert_eq!(
        warp_ids,
        vec![w_personal.id.as_str()],
        "proxied snapshot must strip sharedHost warps: {snap}"
    );

    // 2. H -> P -> S UpdateWarp (act + command) and MoveWarp are rejected for
    //    BOTH shared warps (known only to P and known to both H & P).
    for shared_id in [&w_only_p.id, &w_both.id] {
        let act_err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "update_warp", "warp": shared_id, "name": "Hijacked"}}),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{act_err:#}").contains("not a personal warp"),
            "act UpdateWarp on shared warp must fail on hub: {act_err:#}"
        );
        let cmd_err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "command",
            json!({
                "command": {"id": format!("cmd-{shared_id}"), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "update_warp", "warp": shared_id, "name": "Hijacked"},
            }),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{cmd_err:#}").contains("not a personal warp"),
            "command UpdateWarp on shared warp must fail on hub: {cmd_err:#}"
        );
        let move_err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "move_warp", "warp": shared_id, "placement": "active"}}),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{move_err:#}").contains("not a personal warp"),
            "MoveWarp on shared warp must fail on hub: {move_err:#}"
        );
    }
    assert!(
        spy_forwarded.lock().is_empty(),
        "P must never forward rejected warp actions to shared daemon S: {:?}",
        spy_forwarded.lock()
    );

    // 3. Personal warp UpdateWarp succeeds cleanly.
    let updated = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "update_warp", "warp": w_personal.id, "name": "Personal Renamed"}}),
    )
    .await?;
    assert_eq!(updated["name"], json!("Personal Renamed"));

    // 4. A personal peer with no extra link capabilities takes the same single
    //    move_warp request. Shared-host S's thread never leaks in the reply.
    assert_eq!(snap["capabilities"]["warpEdits"], true);
    assert_eq!(snap["capabilities"]["rootWarpMoves"], false);
    let moved = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "move_warp", "warp": w_personal.id, "placement": "active"}}),
    )
    .await?;
    let moved_ids: Vec<&str> = moved
        .as_array()
        .context("MoveWarp returns thread array")?
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(
        moved_ids.contains(&p_tid.as_str()),
        "MoveWarp reply must keep peer's own moved thread: {moved}"
    );
    assert!(
        !moved_ids.contains(&shared_tid.as_str()),
        "MoveWarp reply must strip shifted shared-host threads: {moved}"
    );
    let store = peer_core.state.store.lock();
    assert!(store.thread(&p_tid)?.position > store.thread(&p_tid2)?.position);
    Ok(())
}

#[test]
fn phone_snapshot_and_events_advertise_placement_edits_and_persistent_field() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let plain_id = thread(&mut store, root.path(), "Regular")?;
    let standing_id = thread(&mut store, root.path(), "Standing")?;
    store.set_persistent(&standing_id, Some(crate::model::Persistence::new(3600)))?;

    for args in [
        SnapshotArgs::default(),
        serde_json::from_value(json!({"retired": false}))?,
    ] {
        let snap = phone_snapshot(&store, args)?;
        assert_eq!(snap["capabilities"]["placementEdits"], json!(true));
        let rows = snap["threads"].as_array().context("threads array")?;
        let standing = rows
            .iter()
            .find(|r| r["id"] == standing_id)
            .context("standing thread present")?;
        assert_eq!(standing["persistent"]["tickSecs"], json!(3600));
        let plain = rows
            .iter()
            .find(|r| r["id"] == plain_id)
            .context("plain thread present")?;
        assert!(
            plain.get("persistent").is_none(),
            "non-persistent thread omits additive persistent field: {plain}"
        );
    }

    let standing_row = serde_json::to_value(store.view(&store.thread(&standing_id)?)?)?;
    let event = for_phone(
        "river-pilot-event",
        &json!({"kind": "thread", "thread": standing_row}),
    );
    assert_eq!(event["thread"]["persistent"]["tickSecs"], json!(3600));
    Ok(())
}

struct SharedSpy {
    forwarded: std::sync::Arc<parking_lot::Mutex<Vec<crate::session::Request>>>,
}

impl crate::peers::Session for SharedSpy {
    fn request(
        &self,
        request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        self.forwarded.lock().push(request);
        Box::pin(async { Ok(json!({"ok": true})) })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> serde_json::Value {
        json!({"state": "connected"})
    }

    fn is_shared(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn placement_undo_routes_to_one_owner_and_keeps_its_receipts_across_routes() -> Result<()> {
    use crate::session::{Request, handle_in};
    use std::sync::{Arc, atomic::AtomicBool};

    let (hub_dir, peer_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let hub = crate::projector_tests::core(hub_dir.path())?;
    let owner = crate::projector_tests::core(peer_dir.path())?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        owner.state.host.clone(),
        "VM".into(),
        Arc::new(TestPeerSession {
            peer_core: owner.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Default::default(),
            seen_deliveries: Default::default(),
        }),
    )))?;
    let id = crate::projector_tests::thread(&owner, "Monitor")?;
    owner.state.store.lock().set_scratchpad(&id, "private", 0)?;
    let command = |action| {
        json!({
            "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
            "action": action,
        })
    };
    let pair = || {
        let token = Uuid::new_v4().to_string();
        [
            command(
                json!({"action":"place_with_undo", "id":id, "from":"active", "placement":"retired", "token":token}),
            ),
            command(json!({"action":"undo_placement", "id":id, "token":token})),
        ]
    };
    let bare = |edit: serde_json::Value| {
        let mut action = edit["action"].clone();
        action["at"] = edit["command"]["at"].clone();
        json!({"action": action})
    };
    for (route, retry) in [(&owner, &hub), (&hub, &owner)] {
        let call = |name, args| {
            crate::remote_control::answer_for_host(
                route,
                &route.state.host,
                &owner.state.host,
                "phone",
                name,
                args,
            )
        };
        let snapshot = call("snapshot", json!({"retired":false})).await?;
        assert_eq!(snapshot["capabilities"]["placementUndo"], true);
        let [mut stale, unknown] = pair();
        stale["action"]["from"] = json!("backlog");
        for refused in [stale, unknown] {
            assert_eq!(
                call("command", refused.clone()).await?,
                json!({"placementRefused": true})
            );
            let repeated = crate::remote_control::answer_for_host(
                retry,
                &retry.state.host,
                &owner.state.host,
                "phone",
                "command",
                refused,
            )
            .await?;
            assert_eq!(repeated, json!({"placementRefused": true}));
        }
        for method in ["command", "act"] {
            let edits = if method == "act" {
                pair().map(bare)
            } else {
                pair()
            };
            for (edit, placement) in edits.iter().zip(["retired", "active"]) {
                let reply = call(method, edit.clone()).await?;
                assert_eq!(reply["id"], id);
                assert_eq!(reply["placement"], placement);
                assert!(reply.get("scratchpad").is_none());
            }
            // Both replies were lost. Even though Undo consumed the inverse,
            // retrying it must not report refusal or let a late retire run again.
            for edit in edits.iter().rev() {
                let reply = crate::remote_control::answer_for_host(
                    retry,
                    &retry.state.host,
                    &owner.state.host,
                    "phone",
                    method,
                    edit.clone(),
                )
                .await?;
                assert_eq!(reply[crate::receipts::REPEATED], true, "{method}: {reply}");
            }
            if method == "act" {
                // Advance the gestures and the owner's receipts together past
                // retention. Another command prunes them before the old retry.
                let old = chrono::Utc::now() - chrono::TimeDelta::days(8);
                owner
                    .state
                    .store
                    .lock()
                    .conn
                    .execute("UPDATE command_receipts SET at=?1", [old.to_rfc3339()])?;
                assert_eq!(
                    call("command", pair()[1].clone()).await?,
                    json!({"placementRefused":true})
                );
                let remaining: i64 = owner.state.store.lock().conn.query_row(
                    "SELECT count(*) FROM command_receipts",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(remaining, 1);
                for mut edit in edits {
                    edit["action"]["at"] = json!(old.timestamp_millis());
                    assert!(call("act", edit.clone()).await.is_err());
                    edit["action"]
                        .as_object_mut()
                        .context("action")?
                        .remove("at");
                    assert!(call("act", edit).await.is_err());
                }
            }
            assert_eq!(
                owner.state.store.lock().thread(&id)?.placement,
                crate::model::Placement::Active
            );
        }
    }

    // A desktop submits to its own daemon. The owner still records the
    // receipt, and its thread's position and draft on the hub stay local.
    crate::projector_tests::thread(&hub, "Local first")?;
    let replicate = || -> Result<_> {
        let row = owner.state.store.lock().thread(&id)?;
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&row)?;
        store.thread(&id)
    };
    let original = replicate()?;
    assert_ne!(
        original.position,
        owner.state.store.lock().thread(&id)?.position
    );
    for (edit, placement) in pair()
        .into_iter()
        .chain(pair().map(bare))
        .zip(["retired", "active", "retired", "active"])
    {
        let act = Request::Act {
            action: serde_json::from_value(edit["action"].clone())?,
        };
        assert_eq!(act.requires(), Some(crate::link::PLACEMENT_UNDO));
        assert!(act.replay_safe());
        let request = act.once(serde_json::from_value(edit["command"].clone())?);
        assert_eq!(request.requires(), Some(crate::link::PLACEMENT_UNDO));
        assert!(
            handle_in(&hub, Actor::Peer("other".into()), request.clone(), None)
                .await
                .is_err()
        );
        let answer = handle_in(&hub, Actor::User, request.clone(), None).await?;
        assert_eq!(answer["placement"], placement);
        assert_eq!(answer["position"], original.position);
        assert_eq!(replicate()?.position, original.position);
        let repeat = handle_in(&owner, Actor::User, request, None).await?;
        assert_eq!(repeat[crate::receipts::REPEATED], true);
    }
    Ok(())
}

#[tokio::test]
async fn phone_set_placement_moves_retires_clears_persistence_and_enforces_refusals() -> Result<()>
{
    use std::sync::Arc;

    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let standing = crate::projector_tests::thread(&core, "Standing monitor")?;
    let running = crate::projector_tests::thread(&core, "Busy turn")?;
    let pinned = crate::projector_tests::thread(&core, "Chief")?;
    let parent = crate::projector_tests::thread(&core, "Parent")?;
    let child = crate::projector_tests::thread(&core, "Delegated child")?;
    let deleted = crate::projector_tests::thread(&core, "Deleted")?;

    {
        let mut store = core.state.store.lock();
        // Give every thread a user item so retiring keeps it instead of deleting empty.
        for id in [&standing, &running, &pinned, &parent, &child, &deleted] {
            item(&mut store, id, &format!("u-{id}"), "user", "keep")?;
        }
        store.set_persistent(&standing, Some(crate::model::Persistence::new(1800)))?;
        let mut standing_row = store.thread(&standing)?;
        standing_row.reminder = Some(crate::model::ThreadReminder {
            until: "2026-12-13T00:00:00Z".into(),
            text: "check back".into(),
            failures: 0,
        });
        store.save_thread(&standing_row)?;

        let mut running_row = store.thread(&running)?;
        running_row.status = crate::model::Status::Running;
        store.save_thread(&running_row)?;

        let mut pinned_row = store.thread(&pinned)?;
        pinned_row.delegate = true;
        store.save_thread(&pinned_row)?;

        let mut child_row = store.thread(&child)?;
        child_row.parent = Some(parent.clone());
        child_row.delegation = Some(crate::model::Delegation::Working);
        store.save_thread(&child_row)?;

        store.patch(json!({"id": deleted, "placement": "retired"}))?;
        store.delete_thread(&deleted)?;
    }

    // Replicate a thread from a live shared host AND one from a remembered offline shared host.
    let shared_forwarded = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let live_shared_host = "shared-live-box";
    let offline_shared_host = "shared-offline-box";
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        live_shared_host.into(),
        "Live Shared".into(),
        Arc::new(SharedSpy {
            forwarded: shared_forwarded.clone(),
        }),
    )))?;
    let shared_root = tempfile::tempdir()?;
    let shared_core = crate::projector_tests::core(shared_root.path())?;
    let live_shared_tid = crate::projector_tests::thread(&shared_core, "Shared live thread")?;
    let offline_shared_tid = crate::projector_tests::thread(&shared_core, "Shared offline thread")?;
    {
        let mut live_row = shared_core.state.store.lock().thread(&live_shared_tid)?;
        live_row.host = live_shared_host.into();
        let mut offline_row = shared_core.state.store.lock().thread(&offline_shared_tid)?;
        offline_row.host = offline_shared_host.into();
        crate::replica::apply_snapshot(
            &core,
            live_shared_host,
            &json!({"threads": [live_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
        core.state.store.lock().remember_peer_mode(
            offline_shared_host,
            "Offline Shared",
            &[],
            true,
        )?;
        crate::replica::apply_snapshot(
            &core,
            offline_shared_host,
            &json!({"threads": [offline_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
    }

    // 1. Active -> Backlog preserves persistence (matching desktop).
    crate::remote_control::answer(
        &core,
        "act",
        json!({"action": {"action": "set_placement", "id": standing, "placement": "backlog"}}),
    )
    .await?;
    {
        let row = core.state.store.lock().thread(&standing)?;
        assert_eq!(row.placement, crate::model::Placement::Backlog);
        assert!(
            row.persistent.is_some(),
            "moving to backlog keeps persistence"
        );
    }

    // 2. Backlog -> Active moves back cleanly.
    crate::remote_control::answer(
        &core,
        "act",
        json!({"action": {"action": "set_placement", "id": standing, "placement": "active"}}),
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&standing)?.placement,
        crate::model::Placement::Active
    );

    // 3. Active -> Retired via command clears persistence, sleep, and reminder, and deduplicates repeats.
    let retire_cmd = json!({
        "command": {"id": "phone-retire-standing", "at": chrono::Utc::now().timestamp_millis()},
        "action": {"action": "set_placement", "id": standing, "placement": "retired"},
    });
    crate::remote_control::answer(&core, "command", retire_cmd.clone()).await?;
    {
        let row = core.state.store.lock().thread(&standing)?;
        assert_eq!(row.placement, crate::model::Placement::Retired);
        assert!(row.persistent.is_none(), "retiring turns persistence off");
        assert!(row.sleep.is_none(), "retiring clears armed sleep/tick");
        assert!(row.reminder.is_none(), "retiring clears dated reminder");
    }
    // Restore on desktop, then replay the phone's retire command: must be a no-op repeat.
    crate::session::handle_in(
        &core,
        Actor::User,
        crate::session::Request::Act {
            action: Action::SetPlacement {
                id: standing.clone(),
                placement: crate::model::Placement::Active,
            },
        },
        None,
    )
    .await?;
    let repeat = crate::remote_control::answer(&core, "command", retire_cmd).await?;
    assert_eq!(repeat[crate::receipts::REPEATED], json!(true));
    assert_eq!(
        core.state.store.lock().thread(&standing)?.placement,
        crate::model::Placement::Active
    );

    // 4. Refusal cases preserve all patch_thread invariants.
    // Busy thread cannot be retired.
    let busy_err = crate::remote_control::answer(
        &core,
        "act",
        json!({"action": {"action": "set_placement", "id": running, "placement": "retired"}}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{busy_err:#}").contains("Stop the active turn"),
        "{busy_err:#}"
    );
    assert_eq!(
        core.state.store.lock().thread(&running)?.placement,
        crate::model::Placement::Active
    );

    // Pinned thread cannot move to Backlog or Retire.
    for placement in ["backlog", "retired"] {
        assert!(
            crate::remote_control::answer(
                &core,
                "act",
                json!({"action": {"action": "set_placement", "id": pinned, "placement": placement}}),
            )
            .await
            .is_err(),
            "pinned thread must not move to {placement}"
        );
    }
    assert_eq!(
        core.state.store.lock().thread(&pinned)?.placement,
        crate::model::Placement::Active
    );

    // Delegated child cannot move separately; parent with unresolved child cannot retire.
    assert!(
        crate::remote_control::answer(
            &core,
            "act",
            json!({"action": {"action": "set_placement", "id": child, "placement": "backlog"}}),
        )
        .await
        .is_err()
    );
    assert!(
        crate::remote_control::answer(
            &core,
            "act",
            json!({"action": {"action": "set_placement", "id": parent, "placement": "retired"}}),
        )
        .await
        .is_err()
    );

    // Deleted and unknown threads are refused.
    for missing in [deleted.as_str(), "00000000-0000-4000-8000-000000000099"] {
        assert!(
            crate::remote_control::answer(
                &core,
                "act",
                json!({"action": {"action": "set_placement", "id": missing, "placement": "backlog"}}),
            )
            .await
            .is_err()
        );
    }

    // 5. Shared-host threads are excluded from phone snapshots and needs, and refused on all forwarded phone actions.
    {
        let mut store = core.state.store.lock();
        for (item_id, tid) in [
            ("q-local", standing.as_str()),
            ("q-shared-live", live_shared_tid.as_str()),
            ("q-shared-offline", offline_shared_tid.as_str()),
        ] {
            store.event(&json!({
                "kind": "item",
                "threadId": tid,
                "item": {
                    "id": item_id,
                    "threadId": tid,
                    "kind": "question",
                    "state": "pending",
                    "text": "Choose",
                    "request": {"id": item_id, "question": true, "questions": [{"id": "q1", "question": "Choose"}]}
                }
            }))?;
        }
        for args in [
            SnapshotArgs::default(),
            serde_json::from_value(json!({"retired": false}))?,
        ] {
            let snap = phone_snapshot(&store, args)?;
            let ids: Vec<&str> = snap["threads"]
                .as_array()
                .context("threads array")?
                .iter()
                .filter_map(|row| row["id"].as_str())
                .collect();
            assert!(ids.contains(&standing.as_str()));
            assert!(!ids.contains(&live_shared_tid.as_str()));
            assert!(!ids.contains(&offline_shared_tid.as_str()));
        }
        let needs = crate::mobile_needs::read(&store)?;
        let need_threads: Vec<&str> = needs["needs"]
            .as_array()
            .context("needs array")?
            .iter()
            .filter_map(|row| row["threadId"].as_str())
            .collect();
        assert!(
            need_threads.contains(&standing.as_str()),
            "owned thread's pending question must appear in mobile_needs: {needs}"
        );
        assert!(!need_threads.contains(&live_shared_tid.as_str()));
        assert!(!need_threads.contains(&offline_shared_tid.as_str()));
    }
    for shared_tid in [&live_shared_tid, &offline_shared_tid] {
        for action in [
            json!({"action": "set_placement", "id": shared_tid, "placement": "retired"}),
            json!({"action": "stop", "id": shared_tid}),
        ] {
            let act_err = crate::remote_control::answer(&core, "act", json!({"action": action}))
                .await
                .unwrap_err();
            assert!(
                format!("{act_err:#}").contains("may not forward"),
                "shared-host thread act must be refused: {act_err:#}"
            );
        }
        let ans_err = crate::remote_control::answer(
            &core,
            "answer_question",
            json!({"threadId": shared_tid, "id": "q1", "answers": {}}),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{ans_err:#}").contains("may not forward"),
            "shared-host thread answer_question must be refused: {ans_err:#}"
        );
        let cmd_err = crate::remote_control::answer(
            &core,
            "command",
            json!({
                "command": {"id": format!("cmd-{shared_tid}"), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "set_placement", "id": shared_tid, "placement": "retired"},
            }),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{cmd_err:#}").contains("may not forward"),
            "shared-host thread command must be refused: {cmd_err:#}"
        );
    }
    assert!(
        shared_forwarded.lock().is_empty(),
        "no phone request may ever reach a shared host: {:?}",
        shared_forwarded.lock()
    );
    Ok(())
}

#[tokio::test]
async fn hub_proxy_set_placement_enforces_capability_ownership_privacy_and_shared_host_exclusion()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let hub_root = tempfile::tempdir()?;
    let new_peer_root = tempfile::tempdir()?;
    let old_peer_root = tempfile::tempdir()?;
    let shared_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let new_peer = crate::projector_tests::core(new_peer_root.path())?;
    let old_peer = crate::projector_tests::core(old_peer_root.path())?;
    let shared_core = crate::projector_tests::core(shared_root.path())?;

    let hub_tid = crate::projector_tests::thread(&hub, "Hub local thread")?;
    let peer_tid = crate::projector_tests::thread(&new_peer, "Peer personal thread")?;
    let isolated_tid = crate::projector_tests::thread(&new_peer, "Peer isolated thread")?;
    let old_peer_tid = crate::projector_tests::thread(&old_peer, "Old peer thread")?;
    let shared_on_both_tid = crate::projector_tests::thread(&shared_core, "Shared on both")?;
    let shared_only_p_tid = crate::projector_tests::thread(&shared_core, "Shared only on P")?;

    {
        let mut store = new_peer.state.store.lock();
        item(&mut store, &peer_tid, "u-peer", "user", "keep")?;
        store.set_persistent(&peer_tid, Some(crate::model::Persistence::new(900)))?;
        store.set_scratchpad(&peer_tid, "secret hub scratchpad", 0)?;
        let mut priv_row = store.thread(&isolated_tid)?;
        priv_row.flags.insert("isolated".into());
        store.save_thread(&priv_row)?;
    }

    let spy_forwarded = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let shared_host = "shared-team-daemon";
    new_peer
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            shared_host.into(),
            "Team Shared".into(),
            Arc::new(SharedSpy {
                forwarded: spy_forwarded.clone(),
            }),
        )))?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        shared_host.into(),
        "Team Shared".into(),
        Arc::new(SharedSpy {
            forwarded: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;
    {
        let mut both_row = shared_core.state.store.lock().thread(&shared_on_both_tid)?;
        both_row.host = shared_host.into();
        let mut only_p_row = shared_core.state.store.lock().thread(&shared_only_p_tid)?;
        only_p_row.host = shared_host.into();
        crate::replica::apply_snapshot(
            &new_peer,
            shared_host,
            &json!({"threads": [both_row.clone(), only_p_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
        crate::replica::apply_snapshot(
            &hub,
            shared_host,
            &json!({"threads": [both_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
    }

    let new_peer_calls = Arc::new(AtomicUsize::new(0));
    let old_peer_calls = Arc::new(AtomicUsize::new(0));
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        new_peer.state.host.clone(),
        "new-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: new_peer.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec![crate::link::COMMAND_SET_PLACEMENT.into()],
            connected: Arc::new(AtomicBool::new(true)),
            calls: new_peer_calls.clone(),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        old_peer.state.host.clone(),
        "old-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: old_peer.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: Vec::new(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: old_peer_calls.clone(),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    // 1. Old peer without COMMAND_SET_PLACEMENT advertises placementEdits=false and rejects SetPlacement on the hub.
    let old_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &old_peer.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(old_snap["capabilities"]["placementEdits"], json!(false));
    let calls_before = old_peer_calls.load(Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &old_peer.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_placement", "id": old_peer_tid, "placement": "backlog"}}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        old_peer_calls.load(Ordering::SeqCst),
        calls_before,
        "old peer without COMMAND_SET_PLACEMENT must be rejected on hub before calling peer"
    );

    // 2. New peer advertises placementEdits=true and includes persistent in proxied snapshot.
    let new_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer.state.host,
        "test-device",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(new_snap["capabilities"]["placementEdits"], json!(true));
    assert_eq!(new_snap["threads"][0]["persistent"]["tickSecs"], json!(900));
    // A pre-Undo owner understands set_placement, not reversible edits.
    assert_eq!(new_snap["capabilities"]["placementUndo"], false);
    let before = new_peer_calls.load(Ordering::SeqCst);
    for action in [
        json!({"action":"place_with_undo", "id":peer_tid, "from":"active", "placement":"retired", "token":Uuid::new_v4().to_string()}),
        json!({"action":"undo_placement", "id":peer_tid, "token":Uuid::new_v4().to_string()}),
    ] {
        let result = crate::remote_control::answer_for_host(
            &hub, &hub.state.host, &new_peer.state.host, "device", "command",
            json!({"command":{"id":"refused", "at":chrono::Utc::now().timestamp_millis()}, "action":action}),
        ).await;
        assert!(result.is_err());
    }
    assert_eq!(new_peer_calls.load(Ordering::SeqCst), before);

    // 3. Proxied SetPlacement works on peer's personal thread, trims desktop-only fields, clears persistence on retire, and preserves command repeat replies.
    let backlogged = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "set_placement", "id": peer_tid, "placement": "backlog"}}),
    )
    .await?;
    assert_eq!(backlogged["placement"], json!("backlog"));
    assert!(
        backlogged.get("scratchpad").is_none(),
        "proxied SetPlacement reply must trim desktop-only fields: {backlogged}"
    );
    assert!(
        new_peer
            .state
            .store
            .lock()
            .thread(&peer_tid)?
            .persistent
            .is_some()
    );

    let retire_cmd = json!({
        "command": {"id": "proxy-retire-1", "at": chrono::Utc::now().timestamp_millis()},
        "action": {"action": "set_placement", "id": peer_tid, "placement": "retired"},
    });
    let retired = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer.state.host,
        "test-device",
        "command",
        retire_cmd.clone(),
    )
    .await?;
    assert_eq!(retired["placement"], json!("retired"));
    assert!(retired.get("persistent").is_none());
    assert!(
        new_peer
            .state
            .store
            .lock()
            .thread(&peer_tid)?
            .persistent
            .is_none()
    );
    let repeat = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer.state.host,
        "test-device",
        "command",
        retire_cmd,
    )
    .await?;
    assert_eq!(repeat[crate::receipts::REPEATED], json!(true));

    // 4. Isolated thread on peer is refused by #30936.
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_placement", "id": isolated_tid, "placement": "backlog"}}),
        )
        .await
        .is_err()
    );

    // 5. Hub's own thread and shared-host threads (both known to H and known only to P) are refused.
    let before_owner_checks = new_peer_calls.load(Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_placement", "id": hub_tid, "placement": "backlog"}}),
        )
        .await
        .is_err()
    );
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_placement", "id": shared_on_both_tid, "placement": "retired"}}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        new_peer_calls.load(Ordering::SeqCst),
        before_owner_checks,
        "threads known on hub to belong to another host must fail before calling peer"
    );
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer.state.host,
            "test-device",
            "act",
            json!({"action": {"action": "set_placement", "id": shared_only_p_tid, "placement": "retired"}}),
        )
        .await
        .is_err()
    );
    assert!(
        spy_forwarded.lock().is_empty(),
        "shared host S must never receive proxied SetPlacement: {:?}",
        spy_forwarded.lock()
    );
    Ok(())
}

/// Models an older deployed peer that advertises `COMMAND_SET_PLACEMENT` and
/// still forwards bare `Request::Act` transitively to a third host, while
/// enforcing that `Request::Command` runs only on the owning host. Proxied
/// `act` `SetPlacement` must travel as `Request::Command` so a third host's
/// thread (absent from hub H's local store) can never be moved through P.
#[tokio::test]
async fn hub_proxy_set_placement_wraps_act_as_command_to_block_transitive_forwarding_on_older_peers()
-> Result<()> {
    use std::sync::Arc;

    struct LegacyTransitivePeerSession {
        peer_core: crate::app::Core,
        caller_host: String,
        third_host: String,
        third_forwarded: Arc<parking_lot::Mutex<Vec<crate::session::Request>>>,
        seen_requests: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    }
    impl crate::peers::Session for LegacyTransitivePeerSession {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            let peer_core = self.peer_core.clone();
            let caller_host = self.caller_host.clone();
            let third_host = self.third_host.clone();
            let third_forwarded = self.third_forwarded.clone();
            let seen_requests = self.seen_requests.clone();
            Box::pin(async move {
                seen_requests.lock().push(request.name());
                match &request {
                    // Older peer's `session.rs` transitively forwarded bare `Request::Act`
                    // targeting a replicated thread owned by third host T.
                    crate::session::Request::Act { action }
                        if action.thread_id().is_some_and(|tid| {
                            matches!(
                                crate::peers::owner(&peer_core, tid),
                                crate::peers::Owner::Peer(ref host) if host == &third_host
                            )
                        }) =>
                    {
                        third_forwarded.lock().push(request);
                        Ok(json!({"placement": "retired"}))
                    }
                    // Every build advertising `COMMAND_SET_PLACEMENT` refuses forwarding
                    // `Request::Command` to a non-owning host.
                    crate::session::Request::Command { command, run }
                        if matches!(
                            run.as_ref(),
                            crate::session::Request::Act { action }
                                if action.thread_id().is_some_and(|tid| {
                                    matches!(
                                        crate::peers::owner(&peer_core, tid),
                                        crate::peers::Owner::Peer(ref host) if host == &third_host
                                    )
                                })
                        ) =>
                    {
                        anyhow::bail!(
                            "command {}: {} names a thread on {third_host}; a command runs on the host that owns its thread",
                            command.id,
                            run.label()
                        )
                    }
                    _ => {
                        crate::session::handle_in(
                            &peer_core,
                            crate::action::Actor::Peer(caller_host),
                            request,
                            None,
                        )
                        .await
                    }
                }
            })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> serde_json::Value {
            json!({
                "state": "connected",
                "daemon": {
                    "shared": false,
                    "capabilities": [crate::link::COMMAND_SET_PLACEMENT],
                }
            })
        }
    }

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let third_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    let third_core = crate::projector_tests::core(third_root.path())?;

    let own_tid = crate::projector_tests::thread(&peer_core, "Peer own thread")?;
    {
        let mut store = peer_core.state.store.lock();
        item(&mut store, &own_tid, "u-own", "user", "keep")?;
        store.set_scratchpad(&own_tid, "private peer notes", 0)?;
    }

    let third_host = "third-host-t";
    let third_tid = crate::projector_tests::thread(&third_core, "Third host thread")?;
    let mut third_row = third_core.state.store.lock().thread(&third_tid)?;
    third_row.host = third_host.into();
    // Replicate third_tid onto P ONLY (hub H has no local row for third_tid).
    crate::replica::apply_snapshot(
        &peer_core,
        third_host,
        &json!({"threads": [third_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
    )?;

    let third_forwarded = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen_requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "legacy-vm".into(),
        Arc::new(LegacyTransitivePeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            third_host: third_host.into(),
            third_forwarded: third_forwarded.clone(),
            seen_requests: seen_requests.clone(),
        }),
    )))?;

    // 1. Proxied `act` SetPlacement for third_tid (absent from H) travels as `command`,
    //    is refused by legacy peer P, and never reaches third host T.
    let err = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "set_placement", "id": third_tid, "placement": "retired"}}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("host that owns its thread"),
        "legacy peer must refuse non-owning SetPlacement command: {err:#}"
    );
    assert!(
        third_forwarded.lock().is_empty(),
        "third host T must never receive SetPlacement via legacy peer P: {:?}",
        third_forwarded.lock()
    );
    assert_eq!(seen_requests.lock().as_slice(), &["command"]);

    // 2. Proxied `act` SetPlacement for P's own thread also travels as `command`,
    //    updates P's thread, and trims desktop-only fields from the reply.
    let moved = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "test-device",
        "act",
        json!({"action": {"action": "set_placement", "id": own_tid, "placement": "backlog"}}),
    )
    .await?;
    assert_eq!(moved["placement"], json!("backlog"));
    assert!(moved.get("scratchpad").is_none());
    assert_eq!(
        peer_core.state.store.lock().thread(&own_tid)?.placement,
        crate::model::Placement::Backlog
    );
    assert_eq!(seen_requests.lock().as_slice(), &["command", "command"]);
    Ok(())
}

fn register_paired_phone(
    core: &crate::app::Core,
    phone: &crate::phone_pairing_tests::Phone,
) -> Result<()> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    core.state
        .store
        .lock()
        .pair_phone(&crate::phone_pairing::PairedPhone {
            id: phone.id(),
            name: "Work Phone".into(),
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            paired_at: "2026-12-12T00:00:00.000Z".into(),
            ..Default::default()
        })
}

fn stub_peer(
    name: &str,
    peer_core: crate::app::Core,
    caller_host: String,
    shared: bool,
    state_shared: bool,
    capabilities: Vec<String>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> std::sync::Arc<crate::peers::Peer> {
    let host = peer_core.state.host.clone();
    std::sync::Arc::new(crate::peers::Peer::new(
        host,
        name.into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core,
            caller_host,
            shared,
            state_shared,
            capabilities,
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            calls,
            seen_deliveries: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ))
}

#[tokio::test]
async fn direct_pair_enforces_three_layer_shared_exclusion_and_capability_matrix() -> Result<()> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    // Layer 1: PHONE_PAIR_OFFER and PHONE_PAIR_REISSUE are in DIAL_CAPABILITIES and
    // PEER_ONLY_CAPABILITIES (so shared daemon links strip both on hello and client).
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PHONE_PAIR_OFFER));
    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::PHONE_PAIR_OFFER));
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PHONE_PAIR_REISSUE));
    assert!(
        crate::peers::dial_capabilities()
            .iter()
            .any(|cap| cap == crate::link::PHONE_PAIR_REISSUE)
    );
    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::PHONE_PAIR_REISSUE));

    let hub_root = tempfile::tempdir()?;
    let new_peer_root = tempfile::tempdir()?;
    let offer_only_peer_root = tempfile::tempdir()?;
    let reissue_only_peer_root = tempfile::tempdir()?;
    let old_peer_root = tempfile::tempdir()?;
    let shared_peer_root = tempfile::tempdir()?;
    let state_shared_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let new_peer_core = crate::projector_tests::core(new_peer_root.path())?;
    let offer_only_peer_core = crate::projector_tests::core(offer_only_peer_root.path())?;
    let reissue_only_peer_core = crate::projector_tests::core(reissue_only_peer_root.path())?;
    let old_peer_core = crate::projector_tests::core(old_peer_root.path())?;
    let shared_peer_core = crate::projector_tests::core(shared_peer_root.path())?;
    let state_shared_core = crate::projector_tests::core(state_shared_root.path())?;

    let phone = crate::phone_pairing_tests::Phone::new()?;
    let pub_key_b64 = URL_SAFE_NO_PAD.encode(phone.public_key());
    register_paired_phone(&hub, &phone)?;

    let new_calls = Arc::new(AtomicUsize::new(0));
    let reissue_only_calls = Arc::new(AtomicUsize::new(0));
    let old_calls = Arc::new(AtomicUsize::new(0));
    let shared_calls = Arc::new(AtomicUsize::new(0));
    let state_shared_calls = Arc::new(AtomicUsize::new(0));

    hub.state.peers.register(stub_peer(
        "new-vm",
        new_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![
            crate::link::DISMISS_QUESTION.into(),
            crate::link::PHONE_PAIR_OFFER.into(),
            crate::link::PHONE_PAIR_REISSUE.into(),
        ],
        new_calls.clone(),
    ))?;
    hub.state.peers.register(stub_peer(
        "offer-only-vm",
        offer_only_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![
            crate::link::DISMISS_QUESTION.into(),
            crate::link::PHONE_PAIR_OFFER.into(),
        ],
        Arc::new(AtomicUsize::new(0)),
    ))?;
    hub.state.peers.register(stub_peer(
        "reissue-only-vm",
        reissue_only_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![
            crate::link::DISMISS_QUESTION.into(),
            crate::link::PHONE_PAIR_REISSUE.into(),
        ],
        reissue_only_calls.clone(),
    ))?;
    hub.state.peers.register(stub_peer(
        "old-vm",
        old_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![crate::link::DISMISS_QUESTION.into()],
        old_calls.clone(),
    ))?;
    hub.state.peers.register(stub_peer(
        "team-box",
        shared_peer_core.clone(),
        hub.state.host.clone(),
        true,
        false,
        vec![
            crate::link::PHONE_PAIR_OFFER.into(),
            crate::link::PHONE_PAIR_REISSUE.into(),
        ],
        shared_calls.clone(),
    ))?;
    hub.state.peers.register(stub_peer(
        "hello-shared",
        state_shared_core.clone(),
        hub.state.host.clone(),
        false,
        true,
        vec![
            crate::link::PHONE_PAIR_OFFER.into(),
            crate::link::PHONE_PAIR_REISSUE.into(),
        ],
        state_shared_calls.clone(),
    ))?;

    // Capability matrix:
    // 1. New hub + new peer -> directPair: true, directPairRecoverable: true.
    let new_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(new_snap["capabilities"]["directPair"], json!(true));
    assert_eq!(
        new_snap["capabilities"]["directPairRecoverable"],
        json!(true)
    );
    assert_eq!(new_snap["capabilities"]["questionBatches"], json!(true));
    assert_eq!(new_snap["capabilities"]["commands"], json!(true));
    // 1a. Peer with PHONE_PAIR_OFFER but lacking PHONE_PAIR_REISSUE (older/rolled-back peer)
    //     -> directPair: true, directPairRecoverable: false.
    let offer_only_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &offer_only_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(offer_only_snap["capabilities"]["directPair"], json!(true));
    assert_eq!(
        offer_only_snap["capabilities"]["directPairRecoverable"],
        json!(false),
        "peer without PHONE_PAIR_REISSUE must advertise directPairRecoverable: false"
    );
    // Peer advertising PHONE_PAIR_REISSUE without PHONE_PAIR_OFFER -> both false.
    let reissue_only_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &reissue_only_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        reissue_only_snap["capabilities"]["directPair"],
        json!(false)
    );
    assert_eq!(
        reissue_only_snap["capabilities"]["directPairRecoverable"],
        json!(false),
        "directPairRecoverable must stay false whenever directPair is false"
    );
    let before_reissue_only = reissue_only_calls.load(Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &reissue_only_peer_core.state.host,
            &phone.id(),
            "direct_pair",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        reissue_only_calls.load(Ordering::SeqCst),
        before_reissue_only
    );
    // 1b. Truthful directPair & directPairRecoverable across tri-state connections.phones,
    //     phones_moving, and shared config:
    //     - unset (connections = None, verified above) -> true / true
    //     - unset (connections.toml present without `phones` key) -> true / true
    //     - phones = Some(true) -> true / true
    //     - phones = Some(false) (explicitly disabled) -> false / false
    //     - phones_moving = Some(...) (pending migration) -> false / false
    //     - peer config sharedDaemon.enabled = true -> false / false
    new_peer_core.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: None,
        ..Default::default()
    });
    let unset_file_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        unset_file_snap["capabilities"]["directPair"],
        json!(true),
        "connections.toml with unset phones must advertise directPair: true"
    );
    assert_eq!(
        unset_file_snap["capabilities"]["directPairRecoverable"],
        json!(true)
    );
    new_peer_core.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(true),
        ..Default::default()
    });
    let on_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(on_snap["capabilities"]["directPair"], json!(true));
    assert_eq!(
        on_snap["capabilities"]["directPairRecoverable"],
        json!(true)
    );
    new_peer_core.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(false),
        ..Default::default()
    });
    let off_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        off_snap["capabilities"]["directPair"],
        json!(false),
        "explicit phones = false must advertise directPair: false"
    );
    assert_eq!(
        off_snap["capabilities"]["directPairRecoverable"],
        json!(false),
        "explicit phones = false must advertise directPairRecoverable: false"
    );
    {
        let mut cfg = new_peer_core.state.config.lock();
        cfg.connections = None;
        cfg.phones_moving = Some("old.invalid".into());
    }
    let moving_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        moving_snap["capabilities"]["directPair"],
        json!(false),
        "pending phones_moving migration must advertise directPair: false"
    );
    assert_eq!(
        moving_snap["capabilities"]["directPairRecoverable"],
        json!(false),
        "pending phones_moving migration must advertise directPairRecoverable: false"
    );
    {
        let mut cfg = new_peer_core.state.config.lock();
        cfg.phones_moving = None;
        cfg.shared_daemon.enabled = true;
    }
    let shared_cfg_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        shared_cfg_snap["capabilities"]["directPair"],
        json!(false),
        "peer with sharedDaemon.enabled in snapshot config must advertise directPair: false"
    );
    assert_eq!(
        shared_cfg_snap["capabilities"]["directPairRecoverable"],
        json!(false),
        "peer with sharedDaemon.enabled in snapshot config must advertise directPairRecoverable: false"
    );
    new_peer_core.state.config.lock().shared_daemon.enabled = false;
    // 2. New hub + old peer -> directPair: false, directPairRecoverable: false, and direct_pair
    //    refused cleanly without calling peer.
    let old_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &old_peer_core.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(old_snap["capabilities"]["directPair"], json!(false));
    assert_eq!(
        old_snap["capabilities"]["directPairRecoverable"],
        json!(false)
    );
    let before_old = old_calls.load(Ordering::SeqCst);
    let old_err = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &old_peer_core.state.host,
        &phone.id(),
        "direct_pair",
        json!({}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{old_err:#}").contains("does not support direct phone pairing"),
        "expected clean old-peer refusal: {old_err:#}"
    );
    assert_eq!(old_calls.load(Ordering::SeqCst), before_old);
    // 3. New phone + old hub: own snapshot (or legacy proxied snapshot) has no directPair key.
    let own_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &hub.state.host,
        &phone.id(),
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert!(own_snap["capabilities"].get("directPair").is_none());
    assert!(
        own_snap["capabilities"]
            .get("directPairRecoverable")
            .is_none()
    );
    // 4. Old hub + new peer: normal QR offer still transitions to AwaitingApproval.
    let qr_offers = crate::phone_pairing::Offers::default();
    let qr = qr_offers.open()?;
    let qr_claimed = qr_offers
        .claim(
            &new_peer_core.state.store.lock(),
            &qr.code,
            crate::phone_approval::AttemptInfo {
                device: phone.id(),
                public_key: phone.public_key().to_vec(),
                name: "Work Phone".into(),
                platform: river_pilot_relay_protocol::direct::Platform::Ios,
                info: Default::default(),
                digits: "123456".into(),
                transport: "t-qr".into(),
            },
        )
        .unwrap();
    assert!(matches!(
        qr_claimed,
        crate::phone_approval::Claimed::Waiting { .. }
    ));

    // Layer 2 (Hub): shared peers (trait OR hello daemon.shared) are refused without calling peer.
    for (host, calls) in [
        (&shared_peer_core.state.host, &shared_calls),
        (&state_shared_core.state.host, &state_shared_calls),
    ] {
        assert!(
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                host,
                &phone.id(),
                "direct_pair",
                json!({}),
            )
            .await
            .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    // Layer 2 (Hub): shared hub (`config.shared_daemon.enabled` tested FIRST while peer is still
    // registered in `by_host`, then `peers.set_shared(true)` which also clears peers) refuses
    // without calling peer.
    let before_new = new_calls.load(Ordering::SeqCst);
    hub.state.config.lock().shared_daemon.enabled = true;
    let cfg_shared_err = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        &phone.id(),
        "direct_pair",
        json!({}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{cfg_shared_err:#}").contains("does not serve host"),
        "expected shared-hub refusal, got {cfg_shared_err:#}"
    );
    assert_eq!(new_calls.load(Ordering::SeqCst), before_new);
    // Snapshot on config-shared hub is also refused without touching peer.
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer_core.state.host,
            &phone.id(),
            "snapshot",
            json!({"retired": false}),
        )
        .await
        .is_err()
    );
    assert_eq!(new_calls.load(Ordering::SeqCst), before_new);
    hub.state.config.lock().shared_daemon.enabled = false;

    hub.state.peers.set_shared(true);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer_core.state.host,
            &phone.id(),
            "direct_pair",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(new_calls.load(Ordering::SeqCst), before_new);
    hub.state.peers.set_shared(false);

    // Layer 3 (Peer P): prepare P with phones enabled and ready reach, then test every rejection.
    new_peer_core.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(true),
        ..Default::default()
    });
    let fake_ready = || {
        Some((
            "node-id-test".to_owned(),
            crate::phone_iroh::Reach {
                relays: Vec::new(),
                lookup: "none".into(),
                addrs: vec!["127.0.0.1:41234".into()],
                wss: None,
                fallback: None,
            },
        ))
    };
    let offers = crate::phone_pairing::Offers::default();

    // Missing caller in P.state.peers -> refused.
    assert!(
        crate::phones::pair_for_peer_with(
            &new_peer_core,
            &offers,
            fake_ready(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );

    // Caller registered as shared on P -> refused.
    let shared_caller_root = tempfile::tempdir()?;
    let shared_caller_core = crate::projector_tests::core(shared_caller_root.path())?;
    new_peer_core.state.peers.register(stub_peer(
        "shared-hub",
        shared_caller_core.clone(),
        new_peer_core.state.host.clone(),
        true,
        false,
        Vec::new(),
        Arc::new(AtomicUsize::new(0)),
    ))?;
    assert!(
        crate::phones::pair_for_peer_with(
            &new_peer_core,
            &offers,
            fake_ready(),
            &shared_caller_core.state.host,
            &pub_key_b64,
        )
        .is_err()
    );

    // Register personal hub on P -> now succeeds when P is personal, fails when P is shared.
    new_peer_core.state.peers.register(stub_peer(
        "Laptop",
        hub.clone(),
        new_peer_core.state.host.clone(),
        false,
        false,
        Vec::new(),
        Arc::new(AtomicUsize::new(0)),
    ))?;
    assert!(
        crate::phones::pair_for_peer_with(
            &new_peer_core,
            &offers,
            fake_ready(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_ok()
    );

    // P marked shared via config.shared_daemon.enabled (tested FIRST while hub is still in peers) -> refused.
    new_peer_core.state.config.lock().shared_daemon.enabled = true;
    let p_cfg_err = crate::phones::pair_for_peer_with(
        &new_peer_core,
        &offers,
        fake_ready(),
        &hub.state.host,
        &pub_key_b64,
    )
    .unwrap_err();
    assert!(
        format!("{p_cfg_err:#}").contains("Shared daemons"),
        "expected Layer 3 shared-daemon refusal, got {p_cfg_err:#}"
    );
    new_peer_core.state.config.lock().shared_daemon.enabled = false;

    // P marked shared via peers.set_shared(true) -> refused.
    new_peer_core.state.peers.set_shared(true);
    let p_flag_err = crate::phones::pair_for_peer_with(
        &new_peer_core,
        &offers,
        fake_ready(),
        &hub.state.host,
        &pub_key_b64,
    )
    .unwrap_err();
    assert!(
        format!("{p_flag_err:#}").contains("Shared daemons"),
        "expected Layer 3 shared-daemon refusal, got {p_flag_err:#}"
    );
    new_peer_core.state.peers.set_shared(false);

    // Session policy: shared_client refuses Request::PhonePairOffer, and non-Peer actors are refused.
    let req = crate::session::Request::PhonePairOffer {
        public_key: pub_key_b64.clone(),
    };
    let shared_client_err = crate::session::handle_in_with_session_policy(
        &new_peer_core,
        Actor::Peer(hub.state.host.clone()),
        req.clone(),
        None,
        crate::session::CallPolicy::default(),
        true,
    )
    .await
    .unwrap_err();
    assert!(format!("{shared_client_err:#}").contains("shared-daemon client"));
    for actor in [Actor::User, Actor::RemoteControl, Actor::Agent("t1".into())] {
        let err = crate::session::handle_in(&new_peer_core, actor, req.clone(), None)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("directly linked personal peer"),
            "non-peer actor must be refused: {err:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn direct_pair_enforces_strict_one_hop_live_phone_check_consent_and_redaction() -> Result<()>
{
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let hub_root = tempfile::tempdir()?;
    let p1_root = tempfile::tempdir()?;
    let p2_root = tempfile::tempdir()?;
    let s_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let p1 = crate::projector_tests::core(p1_root.path())?;
    let p2 = crate::projector_tests::core(p2_root.path())?;
    let s = crate::projector_tests::core(s_root.path())?;

    let phone = crate::phone_pairing_tests::Phone::new()?;
    let attacker = crate::phone_pairing_tests::Phone::new()?;
    let pub_key_b64 = URL_SAFE_NO_PAD.encode(phone.public_key());
    let attacker_key_b64 = URL_SAFE_NO_PAD.encode(attacker.public_key());
    register_paired_phone(&hub, &phone)?;

    let p1_calls = Arc::new(AtomicUsize::new(0));
    let p2_calls = Arc::new(AtomicUsize::new(0));
    let s_calls = Arc::new(AtomicUsize::new(0));

    // Topology: H <-> P1, P1 -> P2 (personal) and P1 -> S (shared). H is NOT linked to P2 or S.
    let seen_key = Arc::new(parking_lot::Mutex::new(None::<String>));
    struct CapturingPeer {
        p1: crate::app::Core,
        seen_key: Arc<parking_lot::Mutex<Option<String>>>,
        calls: Arc<AtomicUsize>,
    }
    impl crate::peers::Session for CapturingPeer {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let crate::session::Request::PhonePairOffer { public_key } = request {
                *self.seen_key.lock() = Some(public_key);
                let host = self.p1.state.host.clone();
                return Box::pin(async move {
                    Ok(json!({
                        "link": format!("{}v=2&node=n1&code=secret-code&host={host}&name=p1", river_pilot_relay_protocol::direct::LINK_PREFIX),
                        "host": host,
                        "name": "p1",
                        "expiresAt": 1234567890u64,
                    }))
                });
            }
            Box::pin(async { Ok(json!({})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> serde_json::Value {
            json!({
                "state": "connected",
                "daemon": {"shared": false, "capabilities": [crate::link::PHONE_PAIR_OFFER]},
            })
        }
    }

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        p1.state.host.clone(),
        "p1".into(),
        Arc::new(CapturingPeer {
            p1: p1.clone(),
            seen_key: seen_key.clone(),
            calls: p1_calls.clone(),
        }),
    )))?;
    p1.state.peers.register(stub_peer(
        "Laptop",
        hub.clone(),
        p1.state.host.clone(),
        false,
        false,
        vec![crate::link::PHONE_PAIR_OFFER.into()],
        Arc::new(AtomicUsize::new(0)),
    ))?;
    p1.state.peers.register(stub_peer(
        "p2",
        p2.clone(),
        p1.state.host.clone(),
        false,
        false,
        vec![crate::link::PHONE_PAIR_OFFER.into()],
        p2_calls.clone(),
    ))?;
    p1.state.peers.register(stub_peer(
        "shared-s",
        s.clone(),
        p1.state.host.clone(),
        true,
        false,
        Vec::new(),
        s_calls.clone(),
    ))?;

    // Strict 1-hop bound: Request::PhonePairOffer properties (routed_to itself stays private to
    // session.rs and is directly tested in session::phone_pair_offer_tests).
    let req = crate::session::Request::PhonePairOffer {
        public_key: pub_key_b64.clone(),
    };
    assert_eq!(req.requires(), Some(crate::link::PHONE_PAIR_OFFER));
    assert!(!req.replay_safe());
    assert!(req.only_while_connected());

    // Transitive H -> P1 -> P2 and H -> P1 -> S cannot be reached via H.
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &p2.state.host,
            &phone.id(),
            "direct_pair",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(p2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(s_calls.load(Ordering::SeqCst), 0);

    // Hub ignores any attacker-supplied key or host in phone args and uses ONLY authenticated device's stored key.
    let res = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &p1.state.host,
        &phone.id(),
        "direct_pair",
        json!({"publicKey": attacker_key_b64, "host": p2.state.host}),
    )
    .await?;
    assert_eq!(res["host"], json!(p1.state.host));
    assert_eq!(seen_key.lock().as_deref(), Some(pub_key_b64.as_str()));
    assert_eq!(p2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(s_calls.load(Ordering::SeqCst), 0);

    // DevicePairOffer Debug redacts link & code.
    let parsed: crate::phones::DevicePairOffer = serde_json::from_value(res)?;
    let dbg = format!("{parsed:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("secret-code"));
    assert!(!dbg.contains(&parsed.link));

    // Live paired phone check on hub: unknown device refused without calling peer.
    let before = p1_calls.load(Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &p1.state.host,
            "unknown-device-id",
            "direct_pair",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(p1_calls.load(Ordering::SeqCst), before);

    // Condition 1a: revoking phone on hub immediately refuses future direct_pair without calling peer.
    assert!(hub.state.store.lock().revoke_phone(&phone.id())?);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &p1.state.host,
            &phone.id(),
            "direct_pair",
            json!({}),
        )
        .await
        .is_err()
    );
    assert_eq!(p1_calls.load(Ordering::SeqCst), before);

    // Consent on P1: with connections = None or phones = false, P1 refuses without mutating config.
    let offers = crate::phone_pairing::Offers::default();
    let ready_stub = || {
        Some((
            "node-id-p1".to_owned(),
            crate::phone_iroh::Reach {
                relays: Vec::new(),
                lookup: "none".into(),
                addrs: vec!["127.0.0.1:41235".into()],
                wss: None,
                fallback: None,
            },
        ))
    };
    assert!(p1.state.config.lock().connections.is_none());
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    assert!(
        p1.state.config.lock().connections.is_none(),
        "refused PhonePairOffer must never enable connections.phones"
    );
    p1.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(false),
        ..Default::default()
    });
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    assert_eq!(
        p1.state.config.lock().connections.as_ref().unwrap().phones,
        Some(false),
        "connections.phones must remain false"
    );
    // With phones = true but endpoint not ready -> refused cleanly.
    p1.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(true),
        ..Default::default()
    });
    assert!(
        crate::phones::pair_for_peer_with(&p1, &offers, None, &hub.state.host, &pub_key_b64)
            .is_err()
    );
    // Malformed / off-curve public_key -> rejected before touching the offer pool.
    for bad in [
        "not!base64",
        &URL_SAFE_NO_PAD.encode([4u8; 32]),
        &URL_SAFE_NO_PAD.encode([2u8; 65]),
        &URL_SAFE_NO_PAD.encode([4u8; 65]),
    ] {
        assert!(
            crate::phones::pair_for_peer_with(&p1, &offers, ready_stub(), &hub.state.host, bad)
                .is_err(),
            "malformed key {bad} must be rejected"
        );
    }
    assert!(offers.inner.lock().device_open.is_empty());

    // Already-paired same key: pair_for_peer_with re-issues a key-bound offer without
    // modifying P1's existing paired_phones row, while still enforcing every security guard.
    register_paired_phone(&p1, &phone)?;
    assert!(
        p1.state
            .store
            .lock()
            .rename_phone(&phone.id(), "Renamed on P1")?
    );
    let before_reissue = p1
        .state
        .store
        .lock()
        .paired_phone(&phone.id())?
        .expect("paired on P1");
    let reissued = crate::phones::pair_for_peer_with(
        &p1,
        &offers,
        ready_stub(),
        &hub.state.host,
        &pub_key_b64,
    )?;
    assert_eq!(reissued["host"], json!(p1.state.host));
    assert_eq!(offers.inner.lock().device_open.len(), 1);
    assert_eq!(
        p1.state.store.lock().paired_phone(&phone.id())?.unwrap(),
        before_reissue
    );

    // Every guard still refuses the already-paired same key:
    // - Closed mode
    p1.state
        .settings_closed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    p1.state
        .settings_closed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    // - Shared self (config and peers flag)
    p1.state.config.lock().shared_daemon.enabled = true;
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    p1.state.config.lock().shared_daemon.enabled = false;
    p1.state.peers.set_shared(true);
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    p1.state.peers.set_shared(false);
    // Re-register personal hub and a shared caller after `set_shared(true)` cleared peer links.
    p1.state.peers.register(stub_peer(
        "Laptop",
        hub.clone(),
        p1.state.host.clone(),
        false,
        false,
        vec![crate::link::PHONE_PAIR_OFFER.into()],
        Arc::new(AtomicUsize::new(0)),
    ))?;
    p1.state.peers.register(stub_peer(
        "SharedHub",
        s.clone(),
        p1.state.host.clone(),
        true,
        false,
        Vec::new(),
        Arc::new(AtomicUsize::new(0)),
    ))?;
    // - Shared caller and unlinked caller
    assert!(
        crate::phones::pair_for_peer_with(&p1, &offers, ready_stub(), &s.state.host, &pub_key_b64,)
            .is_err()
    );
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            "unlinked-host",
            &pub_key_b64,
        )
        .is_err()
    );
    // - Explicit connections.phones = false
    p1.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(false),
        ..Default::default()
    });
    assert!(
        crate::phones::pair_for_peer_with(
            &p1,
            &offers,
            ready_stub(),
            &hub.state.host,
            &pub_key_b64,
        )
        .is_err()
    );
    p1.state.config.lock().connections = Some(river_pilot_net::settings::Connections {
        phones: Some(true),
        ..Default::default()
    });
    // - Different key colliding on an already-paired device_id
    p1.state
        .store
        .lock()
        .pair_phone(&crate::phone_pairing::PairedPhone {
            id: attacker.id(),
            name: "Existing Victim".into(),
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            public_key: pub_key_b64.clone(),
            paired_at: "2026-12-12T00:00:00.000Z".into(),
            ..Default::default()
        })?;
    let collide_err = crate::phones::pair_for_peer_with(
        &p1,
        &offers,
        ready_stub(),
        &hub.state.host,
        &attacker_key_b64,
    )
    .unwrap_err();
    assert!(
        format!("{collide_err:#}").contains("Another phone is already paired"),
        "expected device-id collision refusal: {collide_err:#}"
    );
    assert!(
        p1.state
            .store
            .lock()
            .revoke_pairing(&attacker.id(), "2026-12-12T00:00:00.000Z")?
    );

    // P1: revoking phone on P1 drops pending offers and blocks future direct_pair offers
    // on P1 until manual QR Allow.
    let transports = crate::phone_approval::Transports::default();
    assert!(crate::phone_approval::revoke(
        &p1.state.store.lock(),
        &offers,
        &transports,
        &phone.id(),
    )?);
    assert!(offers.inner.lock().device_open.is_empty());
    let revoked_err = crate::phones::pair_for_peer_with(
        &p1,
        &offers,
        ready_stub(),
        &hub.state.host,
        &pub_key_b64,
    )
    .unwrap_err();
    assert!(
        format!("{revoked_err:#}").contains("This phone was revoked on "),
        "expected P-side revocation block: {revoked_err:#}"
    );
    assert!(offers.inner.lock().device_open.is_empty());
    assert!(p1.state.store.lock().is_direct_pair_revoked(&phone.id())?);

    // Condition 1a: phones::phones resolves pairedVia to the live peer name, falling back to stored name.
    p1.state
        .store
        .lock()
        .pair_phone(&crate::phone_pairing::PairedPhone {
            id: attacker.id(),
            name: "Phone 2".into(),
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            public_key: attacker_key_b64,
            paired_at: "2026-12-12T00:00:00.000Z".into(),
            paired_via_host: Some(hub.state.host.clone()),
            paired_via_name: Some("Old Hub Name".into()),
            ..Default::default()
        })?;
    let listed = crate::phones::phones(&p1)?;
    let entry = listed.iter().find(|p| p.id == attacker.id()).unwrap();
    assert_eq!(
        entry.paired_via.as_deref(),
        Some("Laptop"),
        "live peer name overrides stored fallback"
    );
    let hub_peer = p1.state.peers.get(&hub.state.host).unwrap();
    p1.state
        .peers
        .unregister(&hub.state.host, &hub_peer.session);
    let listed_offline = crate::phones::phones(&p1)?;
    let entry_offline = listed_offline
        .iter()
        .find(|p| p.id == attacker.id())
        .unwrap();
    assert_eq!(
        entry_offline.paired_via.as_deref(),
        Some("Old Hub Name"),
        "falls back to stored hub name when peer is absent"
    );

    assert_eq!(p2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(s_calls.load(Ordering::SeqCst), 0);
    Ok(())
}

/// Proves a hub-proxied phone `act` send (whether `"steer"`, `"queue"`, or no
/// delivery, including on a Stop-paused thread) and a proxied `"steer"`
/// `command` steer a busy personal peer thread instead of queuing, that
/// `"queue"` / omitted `command` sends preserve `Delivery::Queue` for
/// receipt-digest compatibility (covering Android's outbox and iOS legacy
/// retries), and that repeated proxied commands match receipts on both
/// post-#31617 and exact-digest pre-#31617 peers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxied_phone_send_to_busy_peer_thread_steers_instead_of_queuing() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let mut store = Store::open(peer_root.path())?;
    let id = crate::stop_all_tests::create(&mut store, "Busy peer thread, proxied steer")?;
    drop(store);
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::stop_all_tests::core_with_model(peer_root.path(), &model.url)?;
    let peer_host = peer_core.state.host.clone();

    let peer = std::sync::Arc::new(crate::peers::Peer::new(
        peer_host.clone(),
        "remote-box".into(),
        std::sync::Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec![crate::link::RIVER_PILOT_EVENTS.into()],
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            seen_deliveries: std::sync::Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    hub.state.peers.register(peer)?;

    // Start a real running turn on the peer thread so the peer is busy.
    let (_, started) = crate::queue::submit(
        &peer_core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        peer_core.state.agent.epochs(&id),
    )?;
    tokio::time::timeout(Duration::from_secs(10), started).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the peer turn started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Hold delivery on the peer so each message stays inspectable in SQLite before handover.
    let guard = peer_core.state.agent.lock_delivery(&id).await?;
    let send = |delivery: Option<&str>| {
        let request = Uuid::new_v4().to_string();
        let mut action = json!({
            "action": "send", "id": id, "request": request, "prompt": "From proxied phone",
            "skills": [], "attachments": [],
        });
        if let Some(delivery) = delivery {
            action["delivery"] = json!(delivery);
        }
        (request, action)
    };
    let command =
        || json!({"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()});
    let mut cases = Vec::new();
    for (label, delivery) in [
        ("steer", Some("steer")),
        ("queue", Some("queue")),
        ("no delivery", None),
    ] {
        let (request, action) = send(delivery);
        cases.push((
            format!("proxied act, {label}"),
            false,
            true,
            request,
            "act",
            json!({"action": action}),
        ));
    }
    // Proxied `command` preserves the phone's delivery so receipts owned by an
    // older pre-#31617 exact-digest peer keep their digest on retry: `"steer"`
    // (new iOS commands) steers the busy peer thread, while `"queue"` / omitted
    // (Android's outbox and iOS legacy retries) queue cleanly.
    let (request, action) = send(Some("steer"));
    cases.push((
        "proxied command, steer".into(),
        false,
        true,
        request,
        "command",
        json!({"command": command(), "action": action}),
    ));
    for (label, delivery) in [("queue", Some("queue")), ("no delivery", None)] {
        let (request, action) = send(delivery);
        cases.push((
            format!("proxied command, {label}"),
            false,
            false,
            request,
            "command",
            json!({"command": command(), "action": action}),
        ));
    }
    let (request, action) = send(Some("steer"));
    cases.push((
        "proxied act, steer, queue paused".into(),
        true,
        true,
        request,
        "act",
        json!({"action": action}),
    ));
    for (label, paused, expect_steer, request, call, args) in cases {
        if paused {
            peer_core.state.store.lock().pause_queue(&id)?;
        }
        let task = tokio::spawn({
            let (hub, peer_host, call) = (hub.clone(), peer_host.clone(), call.to_owned());
            async move {
                crate::remote_control::answer_for_host(
                    &hub,
                    &hub.state.host,
                    &peer_host,
                    "dev-test",
                    &call,
                    args,
                )
                .await
            }
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let message = loop {
            if let Ok(message) = peer_core.state.store.lock().queued_message(&id, &request) {
                break message;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "{label}: the peer took the proxied message"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            message.steer, expect_steer,
            "{label}: unexpected steer flag on busy peer thread"
        );
        task.abort();
    }

    // Command receipt idempotency across delivery shapes on a post-#31617 peer.
    let cmd_req = Uuid::new_v4().to_string();
    let cmd_id = command();
    let cmd_args = |delivery: &str| {
        json!({
            "command": cmd_id,
            "action": {
                "action": "send", "id": id, "request": cmd_req, "prompt": "Outbox retry",
                "skills": [], "attachments": [], "delivery": delivery,
            }
        })
    };
    let first = tokio::spawn({
        let (hub, peer_host, args) = (hub.clone(), peer_host.clone(), cmd_args("steer"));
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_host,
                "dev-test",
                "command",
                args,
            )
            .await
        }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let cmd_message = loop {
        if let Ok(message) = peer_core.state.store.lock().queued_message(&id, &cmd_req) {
            break message;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "peer took proxied command"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(cmd_message.steer, "proxied command message must steer");
    drop(guard);
    tokio::time::timeout(Duration::from_secs(10), first).await???;
    for delivery in ["steer", "queue"] {
        let again = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_host,
            "dev-test",
            "command",
            cmd_args(delivery),
        )
        .await
        .with_context(|| format!("proxied command repeated as {delivery}"))?;
        assert_eq!(
            again[crate::receipts::REPEATED],
            true,
            "{delivery}: {again}"
        );
    }

    // Backwards compatibility: an older pre-#31617 exact-digest peer holding an
    // existing `Queue` receipt must accept a retried legacy `Queue` command
    // through this upgraded hub without a digest mismatch.
    use serde_json::Value;
    use std::sync::Arc;
    struct ExactDigestLegacyPeer {
        recorded: parking_lot::Mutex<std::collections::HashMap<String, String>>,
    }
    impl crate::peers::Session for ExactDigestLegacyPeer {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let res = (|| -> Result<Value> {
                let crate::session::Request::Command { command, run } = request else {
                    anyhow::bail!("expected Request::Command");
                };
                let digest = serde_json::to_string(&*run)?;
                let mut map = self.recorded.lock();
                if let Some(prev) = map.get(&command.id) {
                    if prev != &digest {
                        anyhow::bail!("command {} already named another request", command.id);
                    }
                    return Ok(json!({crate::receipts::REPEATED: true}));
                }
                map.insert(command.id, digest);
                Ok(json!({"queued": true}))
            })();
            Box::pin(async move { res })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "shared": false,
                    "capabilities": [crate::link::RIVER_PILOT_EVENTS],
                }
            })
        }
    }
    let legacy_host = "pre-31617-peer";
    let legacy_cmd_id = Uuid::new_v4().to_string();
    let legacy_req = Uuid::new_v4().to_string();
    let legacy_action: crate::action::Action = serde_json::from_value(json!({
        "action": "send", "id": id, "request": legacy_req, "prompt": "Legacy outbox entry",
        "skills": [], "attachments": [], "delivery": "queue",
    }))?;
    let recorded_digest = serde_json::to_string(&crate::session::Request::Act {
        action: legacy_action,
    })?;
    let mut initial_receipts = std::collections::HashMap::new();
    initial_receipts.insert(legacy_cmd_id.clone(), recorded_digest);
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        legacy_host.into(),
        "Legacy VM".into(),
        Arc::new(ExactDigestLegacyPeer {
            recorded: parking_lot::Mutex::new(initial_receipts),
        }),
    )))?;
    let legacy_retry = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        legacy_host,
        "dev-test",
        "command",
        json!({
            "command": {"id": legacy_cmd_id, "at": chrono::Utc::now().timestamp_millis()},
            "action": {
                "action": "send", "id": id, "request": legacy_req, "prompt": "Legacy outbox entry",
                "skills": [], "attachments": [], "delivery": "queue",
            }
        }),
    )
    .await
    .context("legacy queue retry on exact-digest pre-#31617 peer must succeed")?;
    assert_eq!(legacy_retry[crate::receipts::REPEATED], true);

    peer_core.state.agent.shutdown();
    Ok(())
}

/// Compatibility guard for legacy pre-River-Pilot peers (without
/// `RIVER_PILOT_EVENTS`) whose older queue logic auto-skipped unanswered
/// pending questions on `Delivery::Steer`: the hub advertises `steers: false`
/// and downgrades both bare `act` and `command` sends to `Delivery::Queue`
/// without returning an error, while River Pilot peers (advertising
/// `RIVER_PILOT_EVENTS`) advertise `steers: true` and receive `Steer`.
#[tokio::test]
async fn legacy_peer_without_river_pilot_events_downgrades_proxied_steers_to_queue() -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    let hub_root = tempfile::tempdir()?;
    let legacy_root = tempfile::tempdir()?;
    let modern_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let legacy_core = crate::projector_tests::core(legacy_root.path())?;
    let modern_core = crate::projector_tests::core(modern_root.path())?;

    let legacy_tid = {
        let mut store = legacy_core.state.store.lock();
        crate::stop_all_tests::create(&mut store, "Legacy peer thread")?
    };
    let modern_tid = {
        let mut store = modern_core.state.store.lock();
        crate::stop_all_tests::create(&mut store, "River Pilot peer thread")?
    };

    let legacy_seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let modern_seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        legacy_core.state.host.clone(),
        "Legacy Daemon".into(),
        Arc::new(TestPeerSession {
            peer_core: legacy_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec!["hosts".into(), crate::link::DISMISS_QUESTION.into()],
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: legacy_seen.clone(),
        }),
    )))?;
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        modern_core.state.host.clone(),
        "River Pilot VM".into(),
        Arc::new(TestPeerSession {
            peer_core: modern_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: vec!["hosts".into(), crate::link::RIVER_PILOT_EVENTS.into()],
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: modern_seen.clone(),
        }),
    )))?;

    let legacy_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &legacy_core.state.host,
        "dev-test",
        "snapshot",
        json!({}),
    )
    .await?;
    assert_eq!(
        legacy_snap["capabilities"]["steers"],
        json!(false),
        "legacy peer without RIVER_PILOT_EVENTS must advertise steers: false"
    );

    let modern_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &modern_core.state.host,
        "dev-test",
        "snapshot",
        json!({}),
    )
    .await?;
    assert_eq!(
        modern_snap["capabilities"]["steers"],
        json!(true),
        "River Pilot peer with RIVER_PILOT_EVENTS must advertise steers: true"
    );

    // Every proxied send shape (act steer/queue/omitted + command steer/queue)
    // to a legacy peer must succeed with zero error and downgrade to Queue.
    for (op, args) in [
        (
            "act",
            json!({"action": {"action": "send", "id": legacy_tid, "prompt": "legacy act steer", "skills": [], "attachments": [], "delivery": "steer"}}),
        ),
        (
            "act",
            json!({"action": {"action": "send", "id": legacy_tid, "prompt": "legacy act queue", "skills": [], "attachments": [], "delivery": "queue"}}),
        ),
        (
            "act",
            json!({"action": {"action": "send", "id": legacy_tid, "prompt": "legacy act default", "skills": [], "attachments": []}}),
        ),
        (
            "command",
            json!({
                "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "send", "id": legacy_tid, "prompt": "legacy cmd steer", "skills": [], "attachments": [], "delivery": "steer"}
            }),
        ),
        (
            "command",
            json!({
                "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "send", "id": legacy_tid, "prompt": "legacy cmd queue", "skills": [], "attachments": [], "delivery": "queue"}
            }),
        ),
    ] {
        let reply = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &legacy_core.state.host,
            "dev-test",
            op,
            args,
        )
        .await
        .with_context(|| format!("legacy peer {op} send must queue without error"))?;
        assert!(reply.is_object());
    }
    assert_eq!(
        *legacy_seen.lock(),
        vec![
            crate::queue::Delivery::Queue,
            crate::queue::Delivery::Queue,
            crate::queue::Delivery::Queue,
            crate::queue::Delivery::Queue,
            crate::queue::Delivery::Queue,
        ],
        "legacy peer without RIVER_PILOT_EVENTS must receive only Queue"
    );

    // A River Pilot peer with RIVER_PILOT_EVENTS still receives Steer on bare
    // act (queue or steer) and preserves Steer/Queue on command.
    for (op, args) in [
        (
            "act",
            json!({"action": {"action": "send", "id": modern_tid, "prompt": "modern act queue", "skills": [], "attachments": [], "delivery": "queue"}}),
        ),
        (
            "act",
            json!({"action": {"action": "send", "id": modern_tid, "prompt": "modern act steer", "skills": [], "attachments": [], "delivery": "steer"}}),
        ),
        (
            "command",
            json!({
                "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "send", "id": modern_tid, "prompt": "modern cmd steer", "skills": [], "attachments": [], "delivery": "steer"}
            }),
        ),
        (
            "command",
            json!({
                "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "send", "id": modern_tid, "prompt": "modern cmd queue", "skills": [], "attachments": [], "delivery": "queue"}
            }),
        ),
    ] {
        let reply = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &modern_core.state.host,
            "dev-test",
            op,
            args,
        )
        .await
        .with_context(|| format!("modern peer {op} send must succeed"))?;
        assert!(reply.is_object());
    }
    assert_eq!(
        *modern_seen.lock(),
        vec![
            crate::queue::Delivery::Steer,
            crate::queue::Delivery::Steer,
            crate::queue::Delivery::Steer,
            crate::queue::Delivery::Queue,
        ],
        "River Pilot peer with RIVER_PILOT_EVENTS must steer act and preserve command delivery"
    );

    Ok(())
}

#[tokio::test]
async fn phone_attachment_slices_return_unmodified_bytes_and_validate_ranges() -> Result<()> {
    use crate::remote_control::answer;
    use base64::{Engine, engine::general_purpose::STANDARD};

    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    for (call, args) in [
        ("snapshot", json!({})),
        ("sync", json!({"replica": true, "boot": ""})),
    ] {
        let reply = answer(&core, call, args).await?;
        assert_eq!(reply["capabilities"]["attachmentSlices"], true, "{call}");
    }
    let bytes = [0, 255, 128, 13, 10, 42, 0];
    let saved = answer(&core, "save_attachment", json!({
        "name": "data.bin", "mediaType": "application/octet-stream", "bytesBase64": STANDARD.encode(bytes),
    })).await?;
    let path = saved["path"].as_str().context("saved path")?;
    let args = json!({"path": path, "cwd": "", "offset": 0, "length": 4});
    let read = |args| answer(&core, "read_attachment_slice", args);
    let first = read(args.clone()).await?;
    assert_eq!(first["path"], path);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["totalBytes"], bytes.len());
    assert_eq!(first["bytesBase64"], STANDARD.encode(&bytes[..4]));
    assert_eq!(first["eof"], false);
    assert!(
        !first["revision"]
            .as_str()
            .context("file revision")?
            .is_empty()
    );
    let mut next = args.clone();
    next["offset"] = json!(4);
    let last = read(next).await?;
    assert_eq!(last["offset"], 4);
    assert_eq!(last["bytesBase64"], STANDARD.encode(&bytes[4..]));
    assert_eq!(last["eof"], true);
    assert_eq!(last["revision"], first["revision"]);
    for (key, value) in [
        ("offset", json!(-1)),
        ("offset", json!(8)),
        ("offset", json!(u64::MAX)),
        ("length", json!(0)),
        ("length", json!(0.5)),
        (
            "length",
            json!(crate::files::MAX_ATTACHMENT_SLICE_BYTES + 1),
        ),
        ("path", json!(null)),
        ("cwd", json!("/repo/.GiT")),
    ] {
        let mut bad = args.clone();
        bad[key] = value;
        assert!(read(bad.clone()).await.is_err(), "{bad}");
    }
    let file = fs_err::File::create(path)?;
    let empty = read(args.clone()).await?;
    assert_eq!(empty["bytesBase64"], "");
    assert_eq!(empty["eof"], true);
    assert_ne!(empty["revision"], first["revision"]);
    file.set_len(crate::session::ATTACHMENT_LIMIT as u64 + 1)?;
    assert!(read(args).await.is_err());
    Ok(())
}

#[tokio::test]
async fn phone_attachment_slices_are_store_only_even_with_a_bound_workspace() -> Result<()> {
    use crate::{remote_control::answer, session::Request};
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    thread(&mut core.state.store.lock(), ws.path(), "workspace")?;
    let dir = root.path().join("attachments");
    fs_err::create_dir_all(dir.join("nested"))?;
    let saved = dir.join("file");
    let workspace_file = ws.path().join("file");
    fs_err::write(&saved, b"saved")?;
    fs_err::write(&workspace_file, b"workspace")?;
    fs_err::write(dir.join("nested/file"), b"nested")?;
    let read = |path: &std::path::Path| {
        answer(
            &core,
            "read_attachment_slice",
            json!({
                "path": path, "cwd": ws.path(), "offset": 0, "length": 5,
            }),
        )
    };
    read(&saved).await?;
    for path in [
        workspace_file.clone(),
        "file".into(),
        dir.join("../attachments/file"),
        dir.join("nested"),
        dir.join("nested/file"),
        root.path().join("threads.sqlite"),
    ] {
        assert!(read(&path).await.is_err(), "{}", path.display());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&workspace_file, dir.join("outside"))?;
        std::os::unix::fs::symlink(&saved, dir.join("alias"))?;
        for name in ["outside", "alias"] {
            assert!(read(&dir.join(name)).await.is_err(), "{name}");
        }
    }
    fs_err::hard_link(&workspace_file, dir.join("hard"))?;
    assert!(read(&dir.join("hard")).await.is_err());
    let request = Request::ReadAttachmentSlice {
        path: saved.to_string_lossy().into_owned(),
        offset: 0,
        length: 5,
    };
    assert_eq!(request.requires(), Some(crate::link::ATTACHMENT_SLICE));
    assert_eq!(request.lane(), crate::link::Lane::Data);
    assert!(
        crate::session::handle(&core, Actor::Agent("t".into()), request.clone())
            .await
            .is_err()
    );
    assert!(
        crate::session::handle_in_with_session_policy(
            &core,
            Actor::Peer("p".into()),
            request,
            None,
            Default::default(),
            true
        )
        .await
        .is_err()
    );
    core.state.config.lock().shared_daemon.enabled = true;
    assert_eq!(
        answer(&core, "snapshot", json!({})).await?["capabilities"]["attachmentSlices"],
        false
    );
    assert!(read(&saved).await.is_err());
    Ok(())
}

#[tokio::test]
async fn phone_attachment_preview_confinement_etag_and_peer_proxy() -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hub_root = tempfile::tempdir()?;
    let new_peer_root = tempfile::tempdir()?;
    let old_peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let new_peer_core = crate::projector_tests::core(new_peer_root.path())?;
    let old_peer_core = crate::projector_tests::core(old_peer_root.path())?;

    // Local phone capabilities advertise attachmentPreviews: true.
    let local_snap =
        crate::remote_control::answer(&hub, "snapshot", json!({"retired": false})).await?;
    assert_eq!(
        local_snap["capabilities"]["attachmentPreviews"],
        json!(true)
    );

    // Seed an attachment, a capture file, and an outside secret file on hub.
    let hub_att_dir = hub_root.path().join("attachments");
    fs_err::create_dir_all(&hub_att_dir)?;
    let hub_md = hub_att_dir.join("notes.md");
    fs_err::write(&hub_md, "# Heading\n\nBody text\n")?;
    let hub_captures = hub_root.path().join("captures/t1");
    fs_err::create_dir_all(&hub_captures)?;
    let secret_capture = hub_captures.join("output.txt");
    fs_err::write(&secret_capture, "tool capture secret")?;
    let outside_dir = tempfile::tempdir()?;
    let outside_secret = outside_dir.path().join("id_ed25519");
    fs_err::write(&outside_secret, "PRIVATE KEY")?;

    // Phone reads `<root>/attachments/notes.md` and gets ETag short-circuit on repeat.
    let preview = crate::remote_control::answer(
        &hub,
        "read_attachment_preview",
        json!({"path": hub_md, "cwd": ""}),
    )
    .await?;
    assert_eq!(preview["kind"], json!("text"));
    assert_eq!(preview["text"], json!("# Heading\n\nBody text"));
    let etag = preview["etag"].as_str().context("preview etag")?.to_owned();
    let unchanged = crate::remote_control::answer(
        &hub,
        "read_attachment_preview",
        json!({"path": hub_md, "cwd": "", "known": etag}),
    )
    .await?;
    assert_eq!(unchanged["unchanged"], json!(true));

    // Phone is strictly refused on captures/, threads.sqlite, outside paths, and bound-workspace .git metadata.
    let hub_ws = tempfile::tempdir()?;
    fs_err::create_dir_all(hub_ws.path().join(".git"))?;
    let hub_git_config = hub_ws.path().join(".git/config");
    fs_err::write(
        &hub_git_config,
        "[remote \"origin\"]\n\turl = https://secret@example.com/repo.git\n",
    )?;
    let hub_readme = hub_ws.path().join("README.md");
    fs_err::write(&hub_readme, "# Workspace Readme\n")?;
    crate::workflow::execute(
        &hub,
        &Uuid::new_v4().to_string(),
        "create",
        json!({"title": "Hub Workspace", "cwd": hub_ws.path()}),
        false,
    )
    .await?;

    let ws_ok = crate::remote_control::answer(
        &hub,
        "read_attachment_preview",
        json!({"path": "README.md", "cwd": hub_ws.path()}),
    )
    .await?;
    assert_eq!(ws_ok["kind"], json!("text"));

    for denied in [
        secret_capture.as_path(),
        &hub_root.path().join("threads.sqlite"),
        outside_secret.as_path(),
        hub_git_config.as_path(),
    ] {
        assert!(
            crate::remote_control::answer(
                &hub,
                "read_attachment_preview",
                json!({"path": denied, "cwd": hub_ws.path()}),
            )
            .await
            .is_err(),
            "phone read_attachment_preview must refuse {}",
            denied.display()
        );
    }
    assert!(
        crate::remote_control::answer(
            &hub,
            "read_attachment_preview",
            json!({"path": ".git/config", "cwd": hub_ws.path()}),
        )
        .await
        .is_err(),
        "phone read_attachment_preview must refuse relative .git/config"
    );

    // Proxied personal peer: capability gated on ATTACHMENT_PREVIEW, and .git metadata refused there too.
    let peer_ws = tempfile::tempdir()?;
    fs_err::create_dir_all(peer_ws.path().join(".git"))?;
    let peer_git_config = peer_ws.path().join(".git/config");
    fs_err::write(&peer_git_config, "[core]\n\trepositoryformatversion = 0\n")?;
    crate::workflow::execute(
        &new_peer_core,
        &Uuid::new_v4().to_string(),
        "create",
        json!({"title": "Peer Workspace", "cwd": peer_ws.path()}),
        false,
    )
    .await?;
    let peer_att_dir = new_peer_root.path().join("attachments");
    fs_err::create_dir_all(&peer_att_dir)?;
    let peer_csv = peer_att_dir.join("metrics.csv");
    fs_err::write(&peer_csv, "Name,Score\nalpha,99\n")?;

    let new_calls = Arc::new(AtomicUsize::new(0));
    let prefix_peer_root = tempfile::tempdir()?;
    let prefix_peer_core = crate::projector_tests::core(prefix_peer_root.path())?;
    let prefix_calls = Arc::new(AtomicUsize::new(0));
    let old_calls = Arc::new(AtomicUsize::new(0));
    hub.state.peers.register(stub_peer(
        "new-vm",
        new_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![
            crate::link::ATTACHMENT_PREVIEW.into(),
            crate::link::PHONE_ATTACHMENT_PREVIEW.into(),
            crate::link::ATTACHMENT_SLICE.into(),
        ],
        new_calls.clone(),
    ))?;
    // A pre-fix peer advertising `ATTACHMENT_PREVIEW` without `PHONE_ATTACHMENT_PREVIEW`
    // must NOT be advertised or forwarded phone attachment previews.
    hub.state.peers.register(stub_peer(
        "prefix-vm",
        prefix_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        vec![crate::link::ATTACHMENT_PREVIEW.into()],
        prefix_calls.clone(),
    ))?;
    hub.state.peers.register(stub_peer(
        "old-vm",
        old_peer_core.clone(),
        hub.state.host.clone(),
        false,
        false,
        Vec::new(),
        old_calls.clone(),
    ))?;

    let prefix_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &prefix_peer_core.state.host,
        "dev-test",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(
        prefix_snap["capabilities"]["attachmentPreviews"],
        json!(false)
    );
    let prefix_before = prefix_calls.load(Ordering::SeqCst);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &prefix_peer_core.state.host,
            "dev-test",
            "read_attachment_preview",
            json!({"path": "/repo/.git/config", "cwd": "/repo"}),
        )
        .await
        .is_err(),
        "pre-fix peer without PHONE_ATTACHMENT_PREVIEW must be refused on hub"
    );
    assert_eq!(prefix_calls.load(Ordering::SeqCst), prefix_before);

    let new_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        "dev-test",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(new_snap["capabilities"]["attachmentPreviews"], json!(true));
    assert_eq!(new_snap["capabilities"]["attachmentSlices"], true);
    let slice = |host, path: &std::path::Path| {
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            host,
            "dev-test",
            "read_attachment_slice",
            json!({"path": path, "cwd": "", "offset": 1, "length": 3}),
        )
    };
    let chunk = slice(&new_peer_core.state.host, &peer_csv).await?;
    assert_eq!(chunk["bytesBase64"], "YW1l"); // "ame" from "Name,Score"
    assert!(slice(&new_peer_core.state.host, &hub_md).await.is_err());

    let proxied = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &new_peer_core.state.host,
        "dev-test",
        "read_attachment_preview",
        json!({"path": peer_csv, "cwd": ""}),
    )
    .await?;
    assert_eq!(proxied["kind"], json!("text"));
    assert_eq!(proxied["text"], json!("Name,Score\nalpha,99"));
    assert!(new_calls.load(Ordering::SeqCst) >= 2);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &new_peer_core.state.host,
            "dev-test",
            "read_attachment_preview",
            json!({"path": peer_git_config, "cwd": peer_ws.path()}),
        )
        .await
        .is_err(),
        "proxied phone read_attachment_preview must refuse peer .git/config"
    );

    let old_snap = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &old_peer_core.state.host,
        "dev-test",
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(old_snap["capabilities"]["attachmentPreviews"], json!(false));
    assert_eq!(old_snap["capabilities"]["attachmentSlices"], false);
    let calls_before = old_calls.load(Ordering::SeqCst);
    assert!(slice(&old_peer_core.state.host, &peer_csv).await.is_err());
    let old_err = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &old_peer_core.state.host,
        "dev-test",
        "read_attachment_preview",
        json!({"path": "/tmp/any.txt", "cwd": ""}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{old_err:#}").contains("does not support phone attachment previews"),
        "expected clean old-peer refusal: {old_err:#}"
    );
    assert_eq!(old_calls.load(Ordering::SeqCst), calls_before);

    Ok(())
}

#[tokio::test]
async fn transcript_page_proxies_online_with_allow_stale_and_sqlite_replica_offline_fallback()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct ReplicaPeerSession {
        peer_core: crate::app::Core,
        caller_host: String,
        connected: Arc<AtomicBool>,
        fail_transcript_with_link_err: Arc<AtomicBool>,
        transcript_calls: Arc<AtomicUsize>,
    }
    impl crate::peers::Session for ReplicaPeerSession {
        fn data_lane(&self) -> bool {
            true
        }
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            let peer_core = self.peer_core.clone();
            let caller_host = self.caller_host.clone();
            let fail = self.fail_transcript_with_link_err.load(Ordering::Acquire);
            let transcript_calls = self.transcript_calls.clone();
            Box::pin(async move {
                if matches!(request, crate::session::Request::TranscriptPage { .. }) {
                    transcript_calls.fetch_add(1, Ordering::SeqCst);
                    if fail {
                        anyhow::bail!("{}simulated slow/dropped link", crate::link::LINK_ERROR);
                    }
                }
                crate::session::handle_in(
                    &peer_core,
                    crate::action::Actor::Peer(caller_host),
                    request,
                    None,
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        fn state(&self) -> serde_json::Value {
            json!({
                "state": if self.connected() { "connected" } else { "disconnected" },
                "daemon": {
                    "shared": false,
                    "capabilities": crate::peers::dial_capabilities(),
                }
            })
        }
    }

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;

    let tid = crate::projector_tests::thread(&peer_core, "Cached VM thread")?;
    let hub_local_tid = crate::projector_tests::thread(&hub, "Hub own thread")?;
    {
        let mut store = peer_core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "u-1",
                "threadId": tid,
                "kind": "user",
                "state": "complete",
                "text": "Inspect logs"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "q-pic",
                "threadId": tid,
                "kind": "question",
                "state": "resolved",
                "text": "Attach screenshot",
                "request": {
                    "id": "q-pic",
                    "question": true,
                    "questions": [{
                        "id": "q1",
                        "question": "Screenshot?",
                        "answer": {
                            "selected": [],
                            "text": "",
                            "attachments": [{"name": "screen.png", "path": "/tmp/screen.png", "mediaType": "image/png"}]
                        }
                    }]
                }
            }
        }))?;
    }
    {
        let mut repl_row = peer_core.state.store.lock().thread(&tid)?;
        repl_row.host = peer_core.state.host.clone();
        crate::replica::apply_snapshot(
            &hub,
            &peer_core.state.host,
            &json!({"threads": [repl_row], "needsHuman": [], "repoUrls": {}, "warps": [], "dissolvedWarps": []}),
        )?;
        hub.state.store.lock().event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "sqlite-1",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Served from SQLite replica"
            }
        }))?;
    }

    let connected = Arc::new(AtomicBool::new(true));
    let fail_link = Arc::new(AtomicBool::new(false));
    let transcript_calls = Arc::new(AtomicUsize::new(0));
    let peer = Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(ReplicaPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            connected: connected.clone(),
            fail_transcript_with_link_err: fail_link.clone(),
            transcript_calls: transcript_calls.clone(),
        }),
    ));
    peer.synced.store(true, Ordering::Release);
    hub.state.peers.register(peer.clone())?;

    // 1. Online proxied `transcript_page` forwards to peer and applies `phone_item_answer_fallback`.
    let page1 = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "transcript_page",
        json!({"threadId": tid, "allowStale": true}),
    )
    .await?;
    assert_eq!(transcript_calls.load(Ordering::SeqCst), 1);
    assert!(page1.get("stale").is_none());
    assert_eq!(
        page1["items"][1]["request"]["questions"][0]["answer"]["text"],
        json!("Attached image: screen.png"),
        "picture-only answer fallback must apply to proxied pages: {page1}"
    );

    // 2. Link error while `allowStale: true` falls back to SQLite replica with `stale.state == "fetching"`.
    fail_link.store(true, Ordering::Release);
    let stale_online = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "transcript_page",
        json!({"threadId": tid, "allowStale": true}),
    )
    .await?;
    assert_eq!(
        stale_online["items"][0]["text"],
        json!("Served from SQLite replica")
    );
    assert_eq!(stale_online["stale"]["host"], json!("dev-vm"));
    assert_eq!(stale_online["stale"]["state"], json!("fetching"));
    fail_link.store(false, Ordering::Release);

    // 3. Offline peer: `answer_for_host` serves from SQLite replica with `stale.state == "offline"`,
    //    while foreign-host threads (`hub_local_tid`) are strictly refused.
    connected.store(false, Ordering::Release);
    let offline_from_sqlite = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "transcript_page",
        json!({"threadId": tid}),
    )
    .await?;
    assert_eq!(
        offline_from_sqlite["items"][0]["text"],
        json!("Served from SQLite replica")
    );
    assert_eq!(offline_from_sqlite["stale"]["host"], json!("dev-vm"));
    assert_eq!(offline_from_sqlite["stale"]["state"], json!("offline"));
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "transcript_page",
            json!({"threadId": hub_local_tid}),
        )
        .await
        .is_err(),
        "offline peer transcript_page must refuse threads belonging to another host"
    );
    Ok(())
}

#[tokio::test]
async fn online_answer_peer_proxies_sync_plans_briefs_dashboard_models_items_list_dir_and_create_options()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    crate::projector::backfill(&peer_core)?;

    let pub_tid = crate::projector_tests::thread(&peer_core, "VM Public Feature")?;
    let priv_tid = crate::projector_tests::thread(&peer_core, "VM Isolated Secret")?;
    let (pub_plan_id, pub_brief_id, priv_brief_id) = {
        let mut store = peer_core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": pub_tid,
            "item": {
                "id": "tool-1",
                "threadId": pub_tid,
                "kind": "tool",
                "state": "complete",
                "text": "cargo test\nall green",
                "tool": {"name": "bash", "input": {"command": "cargo test"}, "output": "all green"}
            }
        }))?;
        let plan = store.create_plan(
            &pub_tid,
            json!({"name": "Mobile Proxy Plan", "overview": "Proxy VM RPCs", "plan": "1. Ship it", "todos": []}),
        )?;
        let _priv_plan = store.create_plan(
            &priv_tid,
            json!({"name": "Secret Plan", "overview": "Top secret", "plan": "Hidden", "todos": []}),
        )?;
        let brief = store.create_brief(
            &pub_tid,
            json!({"title": "VM Architecture Brief", "summary": "How VM proxy works", "text": "# Proxy\n\nCleanly routed."}),
        )?;
        let priv_brief = store.create_brief(
            &priv_tid,
            json!({"title": "Classified Brief", "summary": "Withheld", "text": "Never leaked"}),
        )?;
        store.save_pr(
            &pub_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/101",
                "url": "https://github.com/riverai-org/river-pilot/pull/101",
                "number": 101,
                "title": "Add VM proxy",
                "state": "OPEN",
                "isDraft": false,
                "checks": "SUCCESS",
                "reviewDecision": "APPROVED",
                "lastCheckedAt": "2026-12-15T01:00:00Z",
            }),
        )?;
        store.save_pr(
            &priv_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/999",
                "url": "https://github.com/riverai-org/river-pilot/pull/999",
                "number": 999,
                "title": "Secret PR",
                "state": "OPEN",
                "isDraft": false,
                "checks": "SUCCESS",
                "lastCheckedAt": "2026-12-15T01:00:00Z",
            }),
        )?;
        store.journal(
            &pub_tid,
            "milestone",
            "Completed VM proxy",
            json!({"title": "Completed VM proxy"}),
        )?;
        let mut priv_row = store.thread(&priv_tid)?;
        priv_row.flags.insert("isolated".into());
        store.save_thread(&priv_row)?;
        (
            plan["id"].as_str().context("plan id")?.to_owned(),
            brief["id"].as_str().context("brief id")?.to_owned(),
            priv_brief["id"]
                .as_str()
                .context("priv brief id")?
                .to_owned(),
        )
    };
    crate::projector::backfill(&peer_core)?;

    // Configure workspaces on both hub and peer for `list_dir` and `create_thread_with_options`.
    let browse_root = tempfile::tempdir()?;
    let git_repo = browse_root.path().join("alpha-repo");
    let plain_dir = browse_root.path().join("beta-folder");
    let hidden_dir = browse_root.path().join(".secret-keys");
    fs_err::create_dir_all(git_repo.join(".git"))?;
    fs_err::create_dir_all(&plain_dir)?;
    fs_err::create_dir_all(&hidden_dir)?;
    fs_err::write(browse_root.path().join("README.txt"), "not a directory")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&hidden_dir, browse_root.path().join("sneaky-link"))?;
    peer_core.state.config.lock().default_workspace =
        browse_root.path().to_string_lossy().into_owned();
    // A peer lists only inside a workspace the host's threads use.
    bare_thread(
        &peer_core,
        &Uuid::new_v4().to_string(),
        &browse_root.path().to_string_lossy(),
    )?;
    crate::projector::backfill(&peer_core)?;

    let capped_root = tempfile::tempdir()?;
    for idx in 0..210 {
        fs_err::create_dir_all(capped_root.path().join(format!("dir-{idx:03}")))?;
    }

    let peer = Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    hub.state.peers.register(peer)?;

    let call_peer = |name: &'static str, args: serde_json::Value| {
        let hub = hub.clone();
        let host = peer_core.state.host.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                name,
                args,
            )
            .await
        }
    };

    // 1. Proxied `sync` (`replica: true`) boots public thread and withholds isolated thread.
    let sync_boot = call_peer("sync", json!({"replica": true, "boot": ""})).await?;
    assert_eq!(sync_boot["boot"], json!(true));
    let synced_threads: Vec<&str> = sync_boot["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "thread" && !e["row"].is_null())
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(synced_threads.contains(&pub_tid.as_str()));
    assert!(!synced_threads.contains(&priv_tid.as_str()));

    // `directory` and `turns` also proxy cleanly and withhold isolated thread.
    let dir_page = call_peer("directory", json!({})).await?;
    let dir_keys: Vec<&str> = dir_page["entries"]
        .as_array()
        .context("dir entries")?
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(dir_keys.contains(&pub_tid.as_str()));
    assert!(!dir_keys.contains(&priv_tid.as_str()));
    let turns_page = call_peer("turns", json!({"threadId": pub_tid})).await?;
    assert!(turns_page["entries"].is_array());
    assert!(
        call_peer("turns", json!({"threadId": priv_tid}))
            .await
            .is_err()
    );

    // 2. Proxied `plans`, `plan`, and `read_brief` (list + full id + prefix) enforce privacy.
    let plans = call_peer("plans", json!({})).await?;
    let plan_ids: Vec<&str> = plans["plans"]
        .as_array()
        .context("plans")?
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(plan_ids.contains(&pub_plan_id.as_str()));
    assert_eq!(
        plan_ids.len(),
        2,
        "public plan + public brief summary only: {plans}"
    );

    let plan_detail = call_peer("plan", json!({"id": pub_plan_id})).await?;
    assert_eq!(plan_detail["title"], json!("Mobile Proxy Plan"));
    assert_eq!(plan_detail["host"], json!(peer_core.state.host));

    let briefs_list = call_peer("read_brief", json!({})).await?;
    let brief_ids: Vec<&str> = briefs_list["briefs"]
        .as_array()
        .context("briefs")?
        .iter()
        .filter_map(|b| b["id"].as_str())
        .collect();
    assert_eq!(brief_ids, vec![pub_brief_id.as_str()]);

    let brief_full = call_peer("read_brief", json!({"id": pub_brief_id})).await?;
    assert_eq!(brief_full["title"], json!("VM Architecture Brief"));
    let brief_prefix = call_peer(
        "read_brief",
        json!({"id": format!("brief:{}", &pub_brief_id[..8])}),
    )
    .await?;
    assert_eq!(brief_prefix["id"], json!(pub_brief_id));
    assert!(
        call_peer("read_brief", json!({"id": priv_brief_id}))
            .await
            .is_err(),
        "isolated brief must not be readable through peer proxy"
    );

    // 3. Proxied `dashboard` returns public PR & history while withholding isolated PR.
    let dash = call_peer("dashboard", json!({})).await?;
    assert_eq!(dash["totalPRs"], json!(1));
    assert_eq!(dash["prs"][0]["number"], json!(101));
    assert!(!dash.to_string().contains("pull/999"));
    assert!(!dash["history"].as_array().context("history")?.is_empty());

    // 4. Proxied `models`, `items`, and `body`.
    let models = call_peer("models", json!({})).await?;
    assert!(models["models"].is_array());
    assert!(models.get("defaultModel").is_some());

    let items_hdr = call_peer(
        "items",
        json!({"threadId": pub_tid, "from": 1, "through": 10}),
    )
    .await?;
    assert_eq!(items_hdr["items"][0]["tool"]["outputBytes"], json!(9));
    assert!(items_hdr["items"][0]["tool"].get("output").is_none());

    let body_chunk = call_peer(
        "body",
        json!({"threadId": pub_tid, "itemId": "tool-1", "part": "output", "offset": 0}),
    )
    .await?;
    assert_eq!(body_chunk["text"], json!("all green"));
    assert_eq!(body_chunk["bytes"], json!(9));

    // 5. `list_dir` (proxied on peer AND local on hub): sorted non-hidden subdirs, isGitRepo, 200 cap, dot/.git refusal.
    let listed_default = call_peer("list_dir", json!({})).await?;
    let entries = listed_default["entries"].as_array().context("entries")?;
    let names: Vec<&str> = entries.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(
        names,
        vec!["alpha-repo", "beta-folder"],
        "hidden dirs, files, and symlinks to hidden dirs must be excluded: {listed_default}"
    );
    assert_eq!(entries[0]["isGitRepo"], json!(true));
    assert_eq!(entries[1]["isGitRepo"], json!(false));

    let listed_capped =
        crate::remote_control::answer(&hub, "list_dir", json!({"path": capped_root.path()}))
            .await?;
    assert_eq!(
        listed_capped["entries"].as_array().map(Vec::len),
        Some(crate::remote_control::LIST_DIR_LIMIT)
    );
    assert_eq!(listed_capped["entries"][0]["name"], json!("dir-000"));
    assert_eq!(listed_capped["entries"][199]["name"], json!("dir-199"));

    for bad_dir in [git_repo.join(".git"), hidden_dir.clone()] {
        assert!(
            call_peer("list_dir", json!({"path": bad_dir}))
                .await
                .is_err(),
            "proxied list_dir must refuse {}",
            bad_dir.display()
        );
        assert!(
            crate::remote_control::answer(&hub, "list_dir", json!({"path": bad_dir}))
                .await
                .is_err(),
            "local list_dir must refuse {}",
            bad_dir.display()
        );
    }

    // 6. `create_thread_with_options` (including `createWorktree: true`) on peer and local hub, plus `pr_check_log` routing/validation.
    let real_repo = tempfile::tempdir()?;
    let init_status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(real_repo.path())
        .status()?;
    assert!(init_status.success());
    let created_peer = call_peer(
        "create_thread_with_options",
        json!({
            "cwd": real_repo.path(),
            "createWorktree": true,
            "branch": "mobile/vm-wt-test",
            "model": "gpt-5.5",
            "effort": "high",
            "prompt": "",
        }),
    )
    .await?;
    let created_peer_id = created_peer["id"].as_str().context("created id")?;
    let peer_saved = peer_core.state.store.lock().thread(created_peer_id)?;
    assert_eq!(peer_saved.model, "gpt-5.5");
    assert!(
        peer_saved.setup.is_some() || peer_saved.cwd != real_repo.path().to_string_lossy(),
        "createWorktree: true must initiate worktree setup on peer"
    );

    let created_local = crate::remote_control::answer(
        &hub,
        "create_thread_with_options",
        json!({
            "cwd": real_repo.path(),
            "createWorktree": true,
            "branch": "mobile/hub-wt-test",
            "prompt": "",
        }),
    )
    .await?;
    let created_local_id = created_local["id"].as_str().context("local created id")?;
    assert!(
        hub.state
            .store
            .lock()
            .find_thread(created_local_id)?
            .is_some()
    );

    // `pr_check_log` refuses missing/foreign thread IDs cleanly.
    assert!(
        call_peer("pr_check_log", json!({"threadId": "", "check": "lint"}))
            .await
            .is_err()
    );
    assert!(
        call_peer(
            "pr_check_log",
            json!({"threadId": created_local_id, "check": "lint"}),
        )
        .await
        .is_err(),
        "proxied pr_check_log must refuse hub-owned thread"
    );
    Ok(())
}

#[tokio::test]
async fn offline_answer_for_host_serves_cached_replica_queries_and_rejects_mutations() -> Result<()>
{
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;

    let hub_own_tid = crate::projector_tests::thread(&hub, "Hub Local Thread")?;
    let vm_tid = crate::projector_tests::thread(&peer_core, "Offline VM Thread")?;
    let peer_host = peer_core.state.host.clone();

    let (vm_plan_id, vm_brief_id, hub_plan_id) = {
        let mut hub_store = hub.state.store.lock();
        let hub_plan = hub_store.create_plan(
            &hub_own_tid,
            json!({"name": "Hub Plan", "overview": "Local", "plan": "Local body", "todos": []}),
        )?;
        let vm_plan = hub_store.create_plan(
            &hub_own_tid,
            json!({"name": "Cached VM Plan", "overview": "Replicated", "plan": "VM plan body", "todos": []}),
        )?;
        let vm_brief = hub_store.create_brief(
            &hub_own_tid,
            json!({"title": "Cached VM Brief", "summary": "Offline brief", "text": "Offline brief body"}),
        )?;
        let warp = hub_store.create_warp("VM Warp")?;
        let mut vm_row = peer_core.state.store.lock().thread(&vm_tid)?;
        vm_row.host = peer_host.clone();
        vm_row.warp = Some(warp.id.clone());
        drop(hub_store);

        crate::replica::apply_snapshot(
            &hub,
            &peer_host,
            &json!({
                "threads": [vm_row],
                "needsHuman": [],
                "repoUrls": {(&vm_tid): "https://github.com/riverai-org/river-pilot"},
                "warps": [warp],
                "dissolvedWarps": [],
            }),
        )?;

        let mut hub_store = hub.state.store.lock();
        // Re-associate replicated artifacts and open PR to `vm_tid` in hub's store.
        hub_store.conn.execute(
            "UPDATE artifacts SET thread_id=?1, body=json_set(body,'$.threadId',?1) WHERE id IN (?2, ?3)",
            rusqlite::params![
                vm_tid,
                vm_plan["id"].as_str().unwrap(),
                vm_brief["id"].as_str().unwrap()
            ],
        )?;
        hub_store.event(&json!({
            "kind": "item",
            "threadId": vm_tid,
            "item": {
                "id": "vm-msg-1",
                "threadId": vm_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Cached reply from VM"
            }
        }))?;
        hub_store.save_pr(
            &vm_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/555",
                "url": "https://github.com/riverai-org/river-pilot/pull/555",
                "number": 555,
                "title": "Offline VM PR",
                "state": "OPEN",
                "isDraft": false,
                "checks": "PENDING",
                "lastCheckedAt": "2026-12-15T02:00:00Z",
            }),
        )?;
        (
            vm_plan["id"].as_str().context("vm plan id")?.to_owned(),
            vm_brief["id"].as_str().context("vm brief id")?.to_owned(),
            hub_plan["id"].as_str().context("hub plan id")?.to_owned(),
        )
    };

    let peer_calls = Arc::new(AtomicUsize::new(0));
    let peer = Arc::new(crate::peers::Peer::new(
        peer_host.clone(),
        "offline-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(false)),
            calls: peer_calls.clone(),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    ));
    *peer.needs_human.lock() = json!([
        {
            "id": "need-vm-1",
            "kind": "decision",
            "title": "Review VM deploy?",
            "url": format!("thread:{vm_tid}"),
            "threadId": vm_tid,
            "threadTitle": "Offline VM Thread",
            "since": "2026-12-15T00:00:00Z",
            "ownerHost": peer_host,
        },
        {
            "id": "need-other",
            "kind": "decision",
            "title": "Foreign",
            "url": "",
            "threadId": "other",
            "threadTitle": "Other",
            "since": "2026-12-15T00:00:00Z",
            "ownerHost": "foreign-host",
        }
    ]);
    *peer.repo_urls.lock() = json!({(&vm_tid): "https://github.com/riverai-org/river-pilot"});
    hub.state.peers.register(peer)?;

    let call_offline = |name: &'static str, args: serde_json::Value| {
        let hub = hub.clone();
        let host = peer_host.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                name,
                args,
            )
            .await
        }
    };

    // 1. Offline `snapshot` serves only `peer_host` threads.
    let snap = call_offline("snapshot", json!({"retired": false})).await?;
    assert_eq!(snap["capabilities"]["attachmentSlices"], false);
    assert!(snap["capabilities"].get("accountLimits").is_none());
    assert!(call_offline("account_limits", json!({})).await.is_err());
    let snap_tids: Vec<&str> = snap["threads"]
        .as_array()
        .context("threads")?
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(snap_tids, vec![vm_tid.as_str()]);
    assert_eq!(
        snap["repoUrls"][&vm_tid],
        json!("https://github.com/riverai-org/river-pilot")
    );

    // 2. Offline `sync` (`replica: true`): stale VM generation rebases, then `boot: ""` boots cached VM state!
    let rebased = call_offline(
        "sync",
        json!({"replica": true, "generation": "live-vm-gen", "after": 10}),
    )
    .await?;
    assert_eq!(rebased, json!({"rebase": true}));

    let boot = call_offline("sync", json!({"replica": true, "boot": ""})).await?;
    assert_eq!(boot["boot"], json!(true));
    assert!(
        boot["generation"]
            .as_str()
            .is_some_and(|g| g.starts_with("offline:"))
    );
    let boot_entries = boot["entries"].as_array().context("boot entries")?;
    assert!(
        boot_entries
            .iter()
            .any(|e| e["tbl"] == "thread" && e["key"] == vm_tid)
    );
    assert!(
        !boot_entries
            .iter()
            .any(|e| e["tbl"] == "thread" && e["key"] == hub_own_tid)
    );
    assert!(
        boot_entries
            .iter()
            .any(|e| e["tbl"] == "need" && e["row"]["id"] == "need-vm-1")
    );
    assert!(
        boot_entries
            .iter()
            .any(|e| e["tbl"] == "repo" && e["key"] == vm_tid)
    );

    let incr = call_offline(
        "sync",
        json!({
            "replica": true,
            "generation": boot["generation"],
            "after": boot["through"],
        }),
    )
    .await?;
    assert_eq!(incr["more"], json!(false));

    // 3. Offline `transcript_page`, `items`, `body`, `needs`, `dashboard`, `plans`, `plan`, `read_brief`.
    let page = call_offline("transcript_page", json!({"threadId": vm_tid})).await?;
    assert_eq!(page["items"][0]["text"], json!("Cached reply from VM"));
    assert_eq!(page["stale"]["state"], json!("offline"));
    assert_eq!(page["stale"]["host"], json!("offline-vm"));

    let items_hdr = call_offline(
        "items",
        json!({"threadId": vm_tid, "from": 1, "through": 10}),
    )
    .await?;
    assert_eq!(items_hdr["items"].as_array().map(Vec::len), Some(1));

    // A cached call's header carries the size of its output and never the output, and a
    // page stops at its budget, as the pages of this host's own items do.
    {
        let mut hub_store = hub.state.store.lock();
        hub_store.event(&json!({
            "kind": "item",
            "threadId": vm_tid,
            "item": {
                "id": "vm-tool-1",
                "threadId": vm_tid,
                "kind": "tool",
                "state": "complete",
                "text": format!("cargo test\n{}", "y".repeat(300_000)),
                "tool": {
                    "name": "bash",
                    "input": {"command": "x".repeat(2_000)},
                    "output": "y".repeat(300_000),
                }
            }
        }))?;
        hub_store.event(&json!({
            "kind": "item",
            "threadId": vm_tid,
            "item": {
                "id": "vm-msg-2",
                "threadId": vm_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "After the call"
            }
        }))?;
    }
    let first_page = call_offline(
        "items",
        json!({"threadId": vm_tid, "from": 1, "through": i64::MAX, "limitBytes": 1024}),
    )
    .await?;
    let first_ids: Vec<&str> = first_page["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(first_ids, vec!["vm-msg-1", "vm-tool-1"], "{first_page}");
    let call_header = &first_page["items"][1];
    assert_eq!(call_header["tool"]["outputBytes"], json!(300_000));
    assert!(call_header["tool"].get("output").is_none());
    assert!(call_header.get("text").is_none());
    assert!(
        first_page.to_string().len() < 8 * 1024,
        "a page of headers holds no output"
    );
    let next_from = first_page["next"].as_i64().context("a following page")?;
    let second_page = call_offline(
        "items",
        json!({"threadId": vm_tid, "from": next_from, "through": i64::MAX, "limitBytes": 1024}),
    )
    .await?;
    assert_eq!(second_page["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(second_page["items"][0]["id"], json!("vm-msg-2"));
    assert!(second_page["next"].is_null());

    let body_res = call_offline(
        "body",
        json!({"threadId": vm_tid, "itemId": "vm-msg-1", "part": "text", "offset": 0}),
    )
    .await?;
    assert_eq!(body_res["text"], json!("Cached reply from VM"));

    let needs = call_offline("needs", json!({})).await?;
    assert_eq!(needs["total"], json!(1));
    assert_eq!(needs["needs"][0]["id"], json!("need-vm-1"));

    let dash = call_offline("dashboard", json!({})).await?;
    assert_eq!(dash["totalPRs"], json!(1));
    assert_eq!(dash["prs"][0]["number"], json!(555));

    let plans = call_offline("plans", json!({})).await?;
    let plan_ids: Vec<&str> = plans["plans"]
        .as_array()
        .context("plans")?
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(plan_ids.contains(&vm_plan_id.as_str()));
    assert!(!plan_ids.contains(&hub_plan_id.as_str()));

    let vm_plan_detail = call_offline("plan", json!({"id": vm_plan_id})).await?;
    assert_eq!(vm_plan_detail["title"], json!("Cached VM Plan"));
    let foreign_plan = call_offline("plan", json!({"id": hub_plan_id})).await?;
    assert!(
        foreign_plan.is_null(),
        "offline peer plan must not return hub's own plan"
    );

    let briefs = call_offline("read_brief", json!({})).await?;
    assert_eq!(briefs["briefs"][0]["id"], json!(vm_brief_id));
    let brief_detail = call_offline("read_brief", json!({"id": &vm_brief_id[..8]})).await?;
    assert_eq!(brief_detail["title"], json!("Cached VM Brief"));

    // 4. All mutating / live-only calls fail cleanly with an offline error and 0 session calls.
    for (op, op_args) in [
        (
            "act",
            json!({"action": {"action": "set_unread", "id": vm_tid, "unread": true}}),
        ),
        (
            "command",
            json!({
                "command": {"id": "cmd-off-1", "at": chrono::Utc::now().timestamp_millis()},
                "action": {"action": "stop", "id": vm_tid}
            }),
        ),
        (
            "answer_question",
            json!({"threadId": vm_tid, "id": "q1", "answers": {}}),
        ),
        ("dismiss_question", json!({"threadId": vm_tid, "id": "q1"})),
        ("direct_pair", json!({})),
        (
            "save_attachment",
            json!({"name": "a.txt", "mediaType": "text/plain", "bytesBase64": ""}),
        ),
        (
            "create_thread",
            json!({"id": Uuid::new_v4().to_string(), "request": "r1", "prompt": "hi"}),
        ),
        ("create_thread_with_options", json!({"prompt": "hi"})),
        ("create_worktree", json!({"threadId": vm_tid})),
        ("list_dir", json!({})),
        (
            "pr_check_log",
            json!({"threadId": vm_tid, "check": "build"}),
        ),
        ("build_plan", json!({"id": vm_plan_id, "revision": 1})),
        (
            "merge_pr",
            json!({"threadId": vm_tid, "url": "https://github.com/riverai-org/river-pilot/pull/555"}),
        ),
    ] {
        let err = call_offline(op, op_args).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("offline"),
            "expected clear offline error for `{op}`, got: {msg}"
        );
    }
    assert_eq!(
        peer_calls.load(Ordering::SeqCst),
        0,
        "offline peer session must never be invoked"
    );
    Ok(())
}

/// Regression test for Blocker #1 (single-guard store lock on `create_thread_with_options`
/// with a nonempty prompt) and Should #14 (atomic creation-time `stop_epochs` across
/// intervening `Stop` and `Stop All`, locally and over personal peer proxy, including
/// options and attachments).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_thread_with_options_nonempty_prompt_never_deadlocks_and_honors_stop_and_stop_all()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };
    use tokio::time::timeout;

    // 1. Local `create_thread_with_options` with options (`model`, `effort`, `cwd`, `title`)
    //    AND a nonempty prompt + attachment completes without deadlocking `parking_lot::Mutex`
    //    and returns phone-shaped thread metadata.
    let local_root = tempfile::tempdir()?;
    let (local_model, local_requests) = crate::stop_all_tests::hanging_model()?;
    let local_core = crate::stop_all_tests::core_with_model(local_root.path(), &local_model.url)?;
    let ws_dir = tempfile::tempdir()?;
    let att_dir = local_root.path().join("attachments");
    fs_err::create_dir_all(&att_dir)?;
    let att_file = att_dir.join("spec.txt");
    fs_err::write(&att_file, "ios spec attachment")?;

    let direct_id = Uuid::new_v4().to_string();
    let direct_req = Uuid::new_v4().to_string();
    let created = timeout(
        Duration::from_secs(10),
        crate::remote_control::answer(
            &local_core,
            "create_thread_with_options",
            json!({
                "id": direct_id,
                "request": direct_req,
                "cwd": ws_dir.path(),
                "model": "test/gpt-5.5",
                "effort": "high",
                "title": "Mobile Options Prompt",
                "prompt": "Implement all 6 findings",
                "attachments": [{
                    "name": "spec.txt",
                    "mediaType": "text/plain",
                    "path": att_file,
                }],
            }),
        ),
    )
    .await
    .context("create_thread_with_options with nonempty prompt must not deadlock")??;
    assert_eq!(created["id"], json!(direct_id));
    assert_eq!(created["title"], json!("Mobile Options Prompt"));
    assert_eq!(created["model"], json!("test/gpt-5.5"));
    assert_eq!(created["effort"], json!("high"));
    assert!(
        created.get("scratchpad").is_none(),
        "phone_thread trimming must strip desktop-only fields: {created}"
    );

    // Attachment-only initial message (`prompt: ""` + nonempty `attachments`) also succeeds.
    let att_only_id = Uuid::new_v4().to_string();
    let att_only = timeout(
        Duration::from_secs(10),
        crate::remote_control::answer(
            &local_core,
            "create_thread_with_options",
            json!({
                "id": att_only_id,
                "cwd": ws_dir.path(),
                "prompt": "",
                "attachments": [{
                    "name": "spec.txt",
                    "mediaType": "text/plain",
                    "path": att_file,
                }],
            }),
        ),
    )
    .await
    .context("attachment-only create_thread_with_options")??;
    assert_eq!(att_only["id"], json!(att_only_id));
    local_core.state.agent.shutdown();
    let _ = local_requests;

    // 2. Intervening `Stop` and `Stop All` during local `create_thread_with_options` hold the
    //    initial message in the paused queue and never start a turn (nor on retry!).
    for use_stop_all in [false, true] {
        let race_root = tempfile::tempdir()?;
        let (model, requests) = crate::stop_all_tests::hanging_model()?;
        let core = crate::stop_all_tests::core_with_model(race_root.path(), &model.url)?;
        let race_ws = tempfile::tempdir()?;
        let tid = Uuid::new_v4().to_string();
        let req = Uuid::new_v4().to_string();
        let (reached, release) = crate::action::action_pause::install(&tid, "phone_created");
        let args = json!({
            "id": tid,
            "request": req,
            "cwd": race_ws.path(),
            "model": "test/gpt-5.5",
            "effort": "medium",
            "prompt": "Start turn unless stopped",
        });
        let creating = {
            let core = core.clone();
            let args = args.clone();
            tokio::spawn(async move {
                crate::remote_control::answer(&core, "create_thread_with_options", args).await
            })
        };
        timeout(Duration::from_secs(10), reached)
            .await
            .context("thread creation pause")??;
        if use_stop_all {
            crate::action::dispatch(
                &core,
                Actor::User,
                Action::StopAll {
                    include_acting: true,
                },
            )
            .await?;
        } else {
            crate::action::dispatch(&core, Actor::User, Action::Stop { id: tid.clone() }).await?;
            // Retry with identical args while stopped must also keep the message held!
            crate::remote_control::answer(&core, "create_thread_with_options", args).await?;
        }
        let _ = release.send(());
        let reply = timeout(Duration::from_secs(10), creating)
            .await
            .context("create_thread_with_options completion")???;
        assert_eq!(reply["id"], json!(tid));
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "intervening stop (stop_all={use_stop_all}) must prevent turn start"
        );
        let store = core.state.store.lock();
        let row = store.thread(&tid)?;
        assert!(
            !row.status.busy(),
            "unexpected busy status: {:?}",
            row.status
        );
        assert!(row.queue_paused, "queue must stay paused");
        if use_stop_all {
            assert!(row.stopped_by_all, "Stop All mark must stand");
        } else {
            assert!(row.stopped_by_user, "Stop mark must stand");
        }
        assert_eq!(
            store.queued(Some(&tid))?.len(),
            1,
            "initial message must remain queued behind pause"
        );
        drop(store);
        core.state.agent.shutdown();
    }

    // 3. Intervening `Stop` and `Stop All` during proxied `create_thread_with_options` on a
    //    linked personal peer ALSO hold the initial message and return full phone thread fields.
    for use_stop_all in [false, true] {
        let hub_root = tempfile::tempdir()?;
        let peer_root = tempfile::tempdir()?;
        let peer_ws = tempfile::tempdir()?;
        let hub = crate::projector_tests::core(hub_root.path())?;
        let (model, requests) = crate::stop_all_tests::hanging_model()?;
        let peer_core = crate::stop_all_tests::core_with_model(peer_root.path(), &model.url)?;
        hub.state.peers.register(Arc::new(crate::peers::Peer::new(
            peer_core.state.host.clone(),
            "dev-vm".into(),
            Arc::new(TestPeerSession {
                peer_core: peer_core.clone(),
                caller_host: hub.state.host.clone(),
                shared: false,
                state_shared: false,
                capabilities: crate::peers::dial_capabilities(),
                connected: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
                seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }),
        )))?;

        let tid = Uuid::new_v4().to_string();
        let req = Uuid::new_v4().to_string();
        let (reached, release) = crate::action::action_pause::install(&tid, "phone_created");
        let creating = {
            let hub = hub.clone();
            let peer_host = peer_core.state.host.clone();
            let cwd = peer_ws.path().to_path_buf();
            let tid = tid.clone();
            tokio::spawn(async move {
                crate::remote_control::answer_for_host(
                    &hub,
                    &hub.state.host,
                    &peer_host,
                    "dev-1",
                    "create_thread_with_options",
                    json!({
                        "id": tid,
                        "request": req,
                        "cwd": cwd,
                        "model": "test/gpt-5.5",
                        "prompt": "Proxied prompt held on stop",
                    }),
                )
                .await
            })
        };
        timeout(Duration::from_secs(10), reached)
            .await
            .context("proxied peer thread creation pause")??;
        if use_stop_all {
            crate::action::dispatch(
                &peer_core,
                Actor::User,
                Action::StopAll {
                    include_acting: true,
                },
            )
            .await?;
        } else {
            crate::action::dispatch(&peer_core, Actor::User, Action::Stop { id: tid.clone() })
                .await?;
        }
        let _ = release.send(());
        let reply = timeout(Duration::from_secs(10), creating)
            .await
            .context("proxied create_thread_with_options return")???;
        assert_eq!(reply["id"], json!(tid));
        assert_eq!(reply["model"], json!("test/gpt-5.5"));
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "proxied intervening stop (stop_all={use_stop_all}) must prevent peer turn start"
        );
        let store = peer_core.state.store.lock();
        let row = store.thread(&tid)?;
        assert!(row.queue_paused);
        assert_eq!(store.queued(Some(&tid))?.len(), 1);
        drop(store);
        peer_core.state.agent.shutdown();
    }
    Ok(())
}

/// Regression test for Blocker #4: 3-host topology where personal peer `peer_core` holds a
/// replicated shared-host / 3rd-host thread, plan, brief, PR, and milestone history (plus an
/// orphan unknown-owner artifact & PR) that `hub` has NO thread row or replica entry for.
/// Proves `answer_for_host` positively verifies `peer.host` ownership and excludes/rejects
/// every non-peer-owned plan, brief (list, prefix, and exact-ID!), and dashboard PR/history row.
#[tokio::test]
async fn proxied_documents_and_dashboard_fail_closed_on_third_host_rows_unknown_to_hub()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let third_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    let third_core = crate::projector_tests::core(third_root.path())?;

    let own_tid = crate::projector_tests::thread(&peer_core, "Peer Own Thread")?;
    let third_host = "shared-third-host";
    let third_tid = crate::projector_tests::thread(&third_core, "Third Host Secret Thread")?;
    let mut third_row = third_core.state.store.lock().thread(&third_tid)?;
    third_row.host = third_host.into();

    // Replicate `third_tid` onto `peer_core` ONLY — `hub` has NO thread row and NO replica entry!
    crate::replica::apply_snapshot(
        &peer_core,
        third_host,
        &json!({
            "threads": [third_row],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    assert!(hub.state.reader.lock().find_thread(&third_tid)?.is_none());
    assert!(!hub.state.replicas.lock().contains_key(&third_tid));

    let ghost_tid = crate::projector_tests::thread(&peer_core, "Unknown Host Thread")?;
    let (own_plan_id, own_brief_id, third_plan_id, third_brief_id, ghost_plan_id, ghost_brief_id) = {
        let mut store = peer_core.state.store.lock();
        let own_plan = store.create_plan(
            &own_tid,
            json!({"name": "Peer Own Plan", "overview": "Owned", "plan": "1. Do own", "todos": []}),
        )?;
        let own_brief = store.create_brief(
            &own_tid,
            json!({"title": "Peer Own Brief", "summary": "Owned brief", "text": "Owned content"}),
        )?;
        let third_plan = store.create_plan(
            &own_tid,
            json!({"name": "Third Host Leaked Plan", "overview": "Foreign", "plan": "Secret 3rd plan", "todos": []}),
        )?;
        let third_brief = store.create_brief(
            &own_tid,
            json!({"title": "Third Host Leaked Brief", "summary": "Foreign brief", "text": "Secret 3rd brief"}),
        )?;
        let ghost_plan = store.create_plan(
            &ghost_tid,
            json!({"name": "Ghost Owner Plan", "overview": "Orphan", "plan": "Orphan plan", "todos": []}),
        )?;
        let ghost_brief = store.create_brief(
            &ghost_tid,
            json!({"title": "Ghost Owner Brief", "summary": "Orphan", "text": "Orphan brief"}),
        )?;

        store.save_pr(
            &own_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/101",
                "url": "https://github.com/riverai-org/river-pilot/pull/101",
                "number": 101,
                "title": "Peer Own PR",
                "state": "OPEN",
                "isDraft": false,
                "checks": "SUCCESS",
                "lastCheckedAt": "2026-12-15T03:00:00Z",
            }),
        )?;
        store.save_pr(
            &own_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/303",
                "url": "https://github.com/riverai-org/river-pilot/pull/303",
                "number": 303,
                "title": "Third Host Secret PR",
                "state": "OPEN",
                "isDraft": false,
                "checks": "SUCCESS",
                "lastCheckedAt": "2026-12-15T03:01:00Z",
            }),
        )?;
        store.save_pr(
            &ghost_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/404",
                "url": "https://github.com/riverai-org/river-pilot/pull/404",
                "number": 404,
                "title": "Orphan Ghost PR",
                "state": "OPEN",
                "isDraft": false,
                "checks": "SUCCESS",
                "lastCheckedAt": "2026-12-15T03:02:00Z",
            }),
        )?;
        store.journal(
            &own_tid,
            "milestone",
            "Completed Peer Own Work",
            json!({"title": "Completed Peer Own Work"}),
        )?;
        store.journal(
            &own_tid,
            "milestone",
            "Third Host Secret Milestone",
            json!({"title": "Third Host Secret Milestone"}),
        )?;

        let tp_id = third_plan["id"].as_str().context("tp id")?.to_owned();
        let tb_id = third_brief["id"].as_str().context("tb id")?.to_owned();
        let gp_id = ghost_plan["id"].as_str().context("gp id")?.to_owned();
        let gb_id = ghost_brief["id"].as_str().context("gb id")?.to_owned();

        // Reassign 3rd-host artifacts/PRs/journal rows and strip `host` from `ghost_tid` in `peer_core`'s SQLite store.
        store.conn.execute(
            "UPDATE threads SET body=json_remove(body,'$.host') WHERE id=?1",
            rusqlite::params![ghost_tid],
        )?;
        store.conn.execute(
            "UPDATE artifacts SET thread_id=?1, body=json_set(body,'$.threadId',?1) WHERE id IN (?2, ?3)",
            rusqlite::params![third_tid, tp_id, tb_id],
        )?;
        store.conn.execute(
            "UPDATE prs SET thread_id=?1, body=json_set(body,'$.threadId',?1) WHERE id='https://github.com/riverai-org/river-pilot/pull/303'",
            rusqlite::params![third_tid],
        )?;
        store.conn.execute(
            "UPDATE journal SET thread_id=?1 WHERE text='Third Host Secret Milestone' OR json_extract(data,'$.url')='https://github.com/riverai-org/river-pilot/pull/303'",
            rusqlite::params![third_tid],
        )?;
        store.conn.execute(
            "UPDATE journal SET thread_id=?1 WHERE json_extract(data,'$.url')='https://github.com/riverai-org/river-pilot/pull/404'",
            rusqlite::params![ghost_tid],
        )?;
        (
            own_plan["id"].as_str().context("op id")?.to_owned(),
            own_brief["id"].as_str().context("ob id")?.to_owned(),
            tp_id,
            tb_id,
            gp_id,
            gb_id,
        )
    };

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    let call_peer = |name: &'static str, args: serde_json::Value| {
        let hub = hub.clone();
        let host = peer_core.state.host.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                name,
                args,
            )
            .await
        }
    };

    // 1. `plans` returns ONLY `peer_core`'s own artifacts and thread summary.
    let plans = call_peer("plans", json!({})).await?;
    let plan_ids: Vec<&str> = plans["plans"]
        .as_array()
        .context("plans")?
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(
        plan_ids.len(),
        2,
        "must include only own plan + own brief: {plans}"
    );
    assert!(plan_ids.contains(&own_plan_id.as_str()));
    assert!(plan_ids.contains(&own_brief_id.as_str()));
    assert!(!plans.to_string().contains(&third_tid));
    assert!(!plans.to_string().contains(&ghost_tid));

    // 2. Exact-ID `plan` succeeds for own plan and returns Null for 3rd-host and orphan plans!
    let own_plan_res = call_peer("plan", json!({"id": own_plan_id})).await?;
    assert_eq!(own_plan_res["title"], json!("Peer Own Plan"));
    assert_eq!(own_plan_res["host"], json!(peer_core.state.host));
    for forbidden_plan in [&third_plan_id, &ghost_plan_id] {
        let res = call_peer("plan", json!({"id": forbidden_plan})).await?;
        assert!(
            res.is_null(),
            "exact-ID plan for non-owned artifact {forbidden_plan} must fail closed to Null, got: {res}"
        );
    }

    // 3. `read_brief` (list, 8-char prefix, AND exact 36-char ID) excludes/rejects 3rd-host and orphan briefs!
    let brief_list = call_peer("read_brief", json!({})).await?;
    let brief_ids: Vec<&str> = brief_list["briefs"]
        .as_array()
        .context("briefs")?
        .iter()
        .filter_map(|b| b["id"].as_str())
        .collect();
    assert_eq!(brief_ids, vec![own_brief_id.as_str()]);

    let own_brief_res = call_peer("read_brief", json!({"id": own_brief_id})).await?;
    assert_eq!(own_brief_res["title"], json!("Peer Own Brief"));
    assert_eq!(own_brief_res["host"], json!(peer_core.state.host));

    for forbidden_brief in [
        third_brief_id.as_str(),
        &third_brief_id[..8],
        ghost_brief_id.as_str(),
        &ghost_brief_id[..8],
    ] {
        assert!(
            call_peer("read_brief", json!({"id": forbidden_brief}))
                .await
                .is_err(),
            "read_brief must reject non-owned brief `{forbidden_brief}`"
        );
    }

    // 4. `dashboard` excludes 3rd-host and orphan PRs AND 3rd-host history events!
    let dash = call_peer("dashboard", json!({})).await?;
    assert_eq!(dash["totalPRs"], json!(1), "dashboard: {dash}");
    assert_eq!(dash["prs"][0]["number"], json!(101));
    let dash_str = dash.to_string();
    assert!(!dash_str.contains("pull/303"), "3rd-host PR leaked: {dash}");
    assert!(!dash_str.contains("pull/404"), "orphan PR leaked: {dash}");
    assert!(
        !dash_str.contains("Third Host Secret"),
        "3rd-host title or milestone leaked in dashboard: {dash}"
    );
    assert!(dash_str.contains("Completed Peer Own Work"));
    Ok(())
}

/// Regression test for Blocker #7: `"build_plan"` phone RPC locally and over online peer proxy
/// (with both explicit `threadId` and omitted `threadId`), enforcing stale `revision` refusal,
/// wrong-thread refusal, 3rd-host/private-thread refusal, and recording `builtRevision`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_build_plan_enforces_revision_and_records_built_revision_locally_and_over_proxy()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let (hub_model, _) = crate::stop_all_tests::hanging_model()?;
    let (peer_model, _) = crate::stop_all_tests::hanging_model()?;
    let hub = crate::stop_all_tests::core_with_model(hub_root.path(), &hub_model.url)?;
    let peer_core = crate::stop_all_tests::core_with_model(peer_root.path(), &peer_model.url)?;

    let local_tid1 = crate::projector_tests::thread(&hub, "Local Plan Thread 1")?;
    let local_tid2 = crate::projector_tests::thread(&hub, "Local Plan Thread 2")?;
    let (local_plan1, local_plan2) = {
        let mut store = hub.state.store.lock();
        let p1 = store.create_plan(
            &local_tid1,
            json!({"name": "Local Plan One", "overview": "Overview 1", "plan": "Step 1", "todos": [{"id": "t1", "content": "Ship it"}]}),
        )?;
        let p2 = store.create_plan(
            &local_tid2,
            json!({"name": "Local Plan Two", "overview": "Overview 2", "plan": "Step 2", "todos": []}),
        )?;
        (p1, p2)
    };
    let lp1_id = local_plan1["id"].as_str().context("lp1 id")?;
    let lp1_rev = local_plan1["revision"].as_u64().context("lp1 rev")?;
    let lp2_id = local_plan2["id"].as_str().context("lp2 id")?;
    let lp2_rev = local_plan2["revision"].as_u64().context("lp2 rev")?;

    // 1. Stale revision is refused locally and leaves `builtRevision` unset.
    let stale_err = crate::remote_control::answer(
        &hub,
        "build_plan",
        json!({"id": lp1_id, "revision": lp1_rev + 1}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{stale_err:#}").contains("changed since"),
        "expected revision mismatch refusal: {stale_err:#}"
    );
    assert!(
        hub.state
            .store
            .lock()
            .plan(lp1_id)?
            .get("builtRevision")
            .is_none()
    );

    // Wrong `threadId` is refused cleanly.
    assert!(
        crate::remote_control::answer(
            &hub,
            "build_plan",
            json!({"threadId": local_tid2, "id": lp1_id, "revision": lp1_rev}),
        )
        .await
        .is_err()
    );

    // 2. Valid local `build_plan` WITHOUT `threadId` resolves owner, records `builtRevision` & `buildRequest`!
    let built1 = crate::remote_control::answer(
        &hub,
        "build_plan",
        json!({"id": lp1_id, "revision": lp1_rev}),
    )
    .await?;
    assert_eq!(built1["id"], json!(lp1_id));
    assert_eq!(built1["threadId"], json!(local_tid1));
    assert_eq!(built1["builtRevision"], json!(lp1_rev));
    assert!(
        built1["buildRequest"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let stored_lp1 = hub.state.store.lock().plan(lp1_id)?;
    assert_eq!(stored_lp1["builtRevision"], json!(lp1_rev));
    assert_eq!(stored_lp1["revision"], json!(lp1_rev));

    // Valid local `build_plan` WITH explicit `threadId` also succeeds.
    let built2 = crate::remote_control::answer(
        &hub,
        "build_plan",
        json!({"threadId": local_tid2, "id": lp2_id, "revision": lp2_rev}),
    )
    .await?;
    assert_eq!(built2["builtRevision"], json!(lp2_rev));
    assert_eq!(
        hub.state.store.lock().plan(lp2_id)?["builtRevision"],
        json!(lp2_rev)
    );

    // 3. Proxied peer `build_plan` (omitted `threadId`, explicit `threadId`, stale revision, and private thread refusal).
    let peer_tid1 = crate::projector_tests::thread(&peer_core, "Peer Plan Thread 1")?;
    let peer_tid2 = crate::projector_tests::thread(&peer_core, "Peer Plan Thread 2")?;
    let peer_priv_tid = crate::projector_tests::thread(&peer_core, "Peer Private Plan Thread")?;
    let (pp1_id, pp1_rev, pp2_id, pp2_rev, ppriv_id, ppriv_rev) = {
        let mut store = peer_core.state.store.lock();
        let p1 = store.create_plan(
            &peer_tid1,
            json!({"name": "Peer Plan 1", "overview": "VM 1", "plan": "Build VM 1", "todos": []}),
        )?;
        let p2 = store.create_plan(
            &peer_tid2,
            json!({"name": "Peer Plan 2", "overview": "VM 2", "plan": "Build VM 2", "todos": []}),
        )?;
        let pp = store.create_plan(
            &peer_priv_tid,
            json!({"name": "Private Plan", "overview": "Secret", "plan": "Hidden", "todos": []}),
        )?;
        let mut priv_row = store.thread(&peer_priv_tid)?;
        priv_row.flags.insert("isolated".into());
        store.save_thread(&priv_row)?;
        (
            p1["id"].as_str().unwrap().to_owned(),
            p1["revision"].as_u64().unwrap(),
            p2["id"].as_str().unwrap().to_owned(),
            p2["revision"].as_u64().unwrap(),
            pp["id"].as_str().unwrap().to_owned(),
            pp["revision"].as_u64().unwrap(),
        )
    };

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    let call_peer = |args: serde_json::Value| {
        let hub = hub.clone();
        let host = peer_core.state.host.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                "build_plan",
                args,
            )
            .await
        }
    };

    // Stale revision on peer refused!
    let peer_stale = call_peer(json!({"id": pp1_id, "revision": pp1_rev + 5}))
        .await
        .unwrap_err();
    assert!(format!("{peer_stale:#}").contains("changed since"));
    assert!(
        peer_core
            .state
            .store
            .lock()
            .plan(&pp1_id)?
            .get("builtRevision")
            .is_none()
    );

    // Private/isolated plan on peer refused (both with and without `threadId`)!
    assert!(
        call_peer(json!({"id": ppriv_id, "revision": ppriv_rev}))
            .await
            .is_err()
    );
    assert!(
        call_peer(json!({"threadId": peer_priv_tid, "id": ppriv_id, "revision": ppriv_rev}))
            .await
            .is_err()
    );

    // Valid proxied `build_plan` without `threadId` AND with `threadId`!
    let peer_built1 = call_peer(json!({"id": pp1_id, "revision": pp1_rev})).await?;
    assert_eq!(peer_built1["threadId"], json!(peer_tid1));
    assert_eq!(peer_built1["builtRevision"], json!(pp1_rev));
    assert_eq!(
        peer_core.state.store.lock().plan(&pp1_id)?["builtRevision"],
        json!(pp1_rev)
    );

    let peer_built2 =
        call_peer(json!({"threadId": peer_tid2, "id": pp2_id, "revision": pp2_rev})).await?;
    assert_eq!(peer_built2["builtRevision"], json!(pp2_rev));
    assert_eq!(
        peer_core.state.store.lock().plan(&pp2_id)?["builtRevision"],
        json!(pp2_rev)
    );

    hub.state.agent.shutdown();
    peer_core.state.agent.shutdown();
    Ok(())
}

/// Regression test for Blocker #8: `"merge_pr"` phone RPC locally and over online peer proxy,
/// covering `"merged"`, `"armed"`, and `"queued"` outcomes, method selection (`squash` / `rebase`
/// / `merge`), implicit `threadId` resolution from `url`, and clean refusal propagation (draft PR,
/// invalid method, foreign/3rd-host thread, isolated thread).
#[tokio::test]
async fn phone_merge_pr_executes_locally_and_over_proxy_with_real_outcomes_and_refusals()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    #[derive(Clone)]
    struct FakePr {
        number: u64,
        url: String,
        state: String,
        is_draft: bool,
        merge_state: String,
        auto_merge: bool,
        queued: bool,
    }

    fn install_fake_gh(
        cwd: &str,
        prs: Arc<parking_lot::Mutex<std::collections::HashMap<u64, FakePr>>>,
        merge_calls: Arc<parking_lot::Mutex<Vec<Vec<String>>>>,
    ) {
        crate::workflow::set_test_gh_for_cwd(
            cwd,
            Some(Arc::new(move |args: &[&str]| {
                if args.first() == Some(&"api") && args.get(1) == Some(&"graphql") {
                    let num = args
                        .iter()
                        .find_map(|a| a.strip_prefix("number="))
                        .and_then(|n| n.parse::<u64>().ok())
                        .context("missing number= in graphql query")?;
                    let map = prs.lock();
                    let pr = map
                        .get(&num)
                        .with_context(|| format!("unknown fake PR #{num}"))?;
                    let auto_merge = if pr.auto_merge {
                        json!({"mergeMethod": "SQUASH", "enabledAt": "2026-12-15T00:00:00Z"})
                    } else {
                        serde_json::Value::Null
                    };
                    let mq_entry = if pr.queued {
                        json!({"state": "QUEUED", "position": 1})
                    } else {
                        serde_json::Value::Null
                    };
                    return Ok(json!({
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "id": format!("PR_{num}"),
                                    "url": pr.url,
                                    "number": pr.number,
                                    "state": pr.state,
                                    "isDraft": pr.is_draft,
                                    "title": format!("Feature PR #{num}"),
                                    "body": "Ship feature",
                                    "baseRefName": "main",
                                    "headRefName": format!("feat/{num}"),
                                    "headRefOid": "abcdef1234567890abcdef1234567890abcdef12",
                                    "mergeable": "MERGEABLE",
                                    "mergeStateStatus": pr.merge_state,
                                    "reviewDecision": "APPROVED",
                                    "autoMergeRequest": auto_merge,
                                    "mergeQueueEntry": mq_entry,
                                    "isMergeQueueEnabled": pr.queued,
                                }
                            }
                        }
                    })
                    .to_string());
                }
                if args.first() == Some(&"api") {
                    let endpoint = args.get(1).copied().unwrap_or_default();
                    if endpoint.contains("/rules/branches/") {
                        return Ok("[]".to_owned());
                    }
                    return Ok("{}".to_owned());
                }
                if args.first() == Some(&"pr") && args.get(1) == Some(&"merge") {
                    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                    merge_calls.lock().push(owned_args);
                    let url = args.get(2).copied().unwrap_or_default();
                    let num: u64 = url
                        .rsplit('/')
                        .next()
                        .and_then(|n| n.parse().ok())
                        .context("parsing PR number from merge URL")?;
                    let mut map = prs.lock();
                    let pr = map.get_mut(&num).context("PR in map")?;
                    if args.contains(&"--auto") {
                        pr.auto_merge = true;
                    } else if num == 103 {
                        if args.contains(&"--delete-branch") {
                            anyhow::bail!(
                                "Pull request cannot delete branch when merge queue is enabled"
                            );
                        }
                        pr.queued = true;
                    } else {
                        pr.state = "MERGED".to_owned();
                    }
                    return Ok(String::new());
                }
                anyhow::bail!("unexpected fake gh call: {args:?}")
            })),
        );
    }

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let third_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    let third_core = crate::projector_tests::core(third_root.path())?;

    let hub_cwd = hub.state.root.to_string_lossy().into_owned();
    let peer_cwd = peer_core.state.root.to_string_lossy().into_owned();
    let hub_prs = Arc::new(parking_lot::Mutex::new(std::collections::HashMap::from([
        (
            101,
            FakePr {
                number: 101,
                url: "https://github.com/riverai-org/river-pilot/pull/101".into(),
                state: "OPEN".into(),
                is_draft: false,
                merge_state: "CLEAN".into(),
                auto_merge: false,
                queued: false,
            },
        ),
        (
            102,
            FakePr {
                number: 102,
                url: "https://github.com/riverai-org/river-pilot/pull/102".into(),
                state: "OPEN".into(),
                is_draft: false,
                merge_state: "BLOCKED".into(),
                auto_merge: false,
                queued: false,
            },
        ),
        (
            104,
            FakePr {
                number: 104,
                url: "https://github.com/riverai-org/river-pilot/pull/104".into(),
                state: "OPEN".into(),
                is_draft: true,
                merge_state: "DRAFT".into(),
                auto_merge: false,
                queued: false,
            },
        ),
    ])));
    let peer_prs = Arc::new(parking_lot::Mutex::new(std::collections::HashMap::from([
        (
            103,
            FakePr {
                number: 103,
                url: "https://github.com/riverai-org/river-pilot/pull/103".into(),
                state: "OPEN".into(),
                is_draft: false,
                merge_state: "CLEAN".into(),
                auto_merge: false,
                queued: false,
            },
        ),
        (
            201,
            FakePr {
                number: 201,
                url: "https://github.com/riverai-org/river-pilot/pull/201".into(),
                state: "OPEN".into(),
                is_draft: false,
                merge_state: "CLEAN".into(),
                auto_merge: false,
                queued: false,
            },
        ),
        (
            301,
            FakePr {
                number: 301,
                url: "https://github.com/riverai-org/river-pilot/pull/301".into(),
                state: "OPEN".into(),
                is_draft: false,
                merge_state: "CLEAN".into(),
                auto_merge: false,
                queued: false,
            },
        ),
    ])));
    let hub_merge_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let peer_merge_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
    install_fake_gh(&hub_cwd, hub_prs, hub_merge_calls.clone());
    install_fake_gh(&peer_cwd, peer_prs, peer_merge_calls.clone());

    let local_tid = crate::projector_tests::thread(&hub, "Local PR Owner")?;
    {
        let mut store = hub.state.store.lock();
        store.save_pr(
            &local_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/101",
                "url": "https://github.com/riverai-org/river-pilot/pull/101",
                "number": 101,
                "title": "Feature PR #101",
                "state": "OPEN",
                "isDraft": false,
            }),
        )?;
    }

    // 1. Local `merge_pr` WITHOUT `threadId` resolves owning thread from `prs` and merges with `rebase`!
    let merged_local = crate::remote_control::answer(
        &hub,
        "merge_pr",
        json!({
            "url": "https://github.com/riverai-org/river-pilot/pull/101",
            "method": "rebase",
        }),
    )
    .await?;
    assert_eq!(merged_local["outcome"], json!("merged"));
    assert!(
        hub_merge_calls
            .lock()
            .iter()
            .any(|args| args.iter().any(|a| a == "--rebase")),
        "expected --rebase in gh pr merge args: {:?}",
        hub_merge_calls.lock()
    );

    // 2. Local `merge_pr` on BLOCKED PR arms auto-merge (`outcome: "armed"`).
    let armed_local = crate::remote_control::answer(
        &hub,
        "merge_pr",
        json!({
            "threadId": local_tid,
            "url": "https://github.com/riverai-org/river-pilot/pull/102",
        }),
    )
    .await?;
    assert_eq!(armed_local["outcome"], json!("armed"));

    // 3. Refusals propagate cleanly: draft PR and invalid merge method.
    let draft_err = crate::remote_control::answer(
        &hub,
        "merge_pr",
        json!({
            "threadId": local_tid,
            "url": "https://github.com/riverai-org/river-pilot/pull/104",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{draft_err:#}").contains("draft"),
        "expected draft refusal: {draft_err:#}"
    );
    assert!(
        crate::remote_control::answer(
            &hub,
            "merge_pr",
            json!({
                "threadId": local_tid,
                "url": "https://github.com/riverai-org/river-pilot/pull/102",
                "method": "fast-forward",
            }),
        )
        .await
        .is_err()
    );

    // 4. Proxied peer `merge_pr`: merge queue (`"queued"`), omitted `threadId` (`"merged"`),
    //    and strict refusal on 3rd-host and private/isolated threads!
    let peer_tid = crate::projector_tests::thread(&peer_core, "Peer PR Owner")?;
    let peer_priv_tid = crate::projector_tests::thread(&peer_core, "Peer Private PR")?;
    let third_tid = crate::projector_tests::thread(&third_core, "Third Host PR")?;
    let mut third_row = third_core.state.store.lock().thread(&third_tid)?;
    third_row.host = "third-host-m".into();
    crate::replica::apply_snapshot(
        &peer_core,
        "third-host-m",
        &json!({
            "threads": [third_row],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    {
        let mut store = peer_core.state.store.lock();
        store.save_pr(
            &peer_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/201",
                "url": "https://github.com/riverai-org/river-pilot/pull/201",
                "number": 201,
                "title": "Feature PR #201",
                "state": "OPEN",
                "isDraft": false,
            }),
        )?;
        store.save_pr(
            &peer_priv_tid,
            json!({
                "id": "https://github.com/riverai-org/river-pilot/pull/301",
                "url": "https://github.com/riverai-org/river-pilot/pull/301",
                "number": 301,
                "title": "Secret PR #301",
                "state": "OPEN",
                "isDraft": false,
            }),
        )?;
        let mut priv_row = store.thread(&peer_priv_tid)?;
        priv_row.flags.insert("isolated".into());
        store.save_thread(&priv_row)?;
    }

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    let call_peer_merge = |args: serde_json::Value| {
        let hub = hub.clone();
        let host = peer_core.state.host.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                "merge_pr",
                args,
            )
            .await
        }
    };

    // Merge queue PR on peer -> `"queued"`!
    let queued_peer = call_peer_merge(json!({
        "threadId": peer_tid,
        "url": "https://github.com/riverai-org/river-pilot/pull/103",
        "method": "squash",
    }))
    .await?;
    assert_eq!(queued_peer["outcome"], json!("queued"));

    // Omitted `threadId` on peer resolves `peer_tid` from PR #201 and merges!
    let merged_peer = call_peer_merge(json!({
        "url": "https://github.com/riverai-org/river-pilot/pull/201",
        "method": "merge",
    }))
    .await?;
    assert_eq!(merged_peer["outcome"], json!("merged"));

    // 3rd-host thread replicated on peer (unknown to hub) is strictly refused before running `gh`!
    let calls_before = peer_merge_calls.lock().len();
    assert!(
        call_peer_merge(json!({
            "threadId": third_tid,
            "url": "https://github.com/riverai-org/river-pilot/pull/301",
        }))
        .await
        .is_err()
    );
    // Private/isolated thread PR on peer is also refused!
    assert!(
        call_peer_merge(json!({
            "threadId": peer_priv_tid,
            "url": "https://github.com/riverai-org/river-pilot/pull/301",
        }))
        .await
        .is_err()
    );
    assert!(
        call_peer_merge(json!({
            "url": "https://github.com/riverai-org/river-pilot/pull/301",
        }))
        .await
        .is_err()
    );
    assert_eq!(
        peer_merge_calls.lock().len(),
        calls_before,
        "rejected 3rd-host and private PR merges must never execute `gh pr merge`"
    );

    crate::workflow::set_test_gh_for_cwd(&hub_cwd, None);
    crate::workflow::set_test_gh_for_cwd(&peer_cwd, None);
    Ok(())
}

/// Regression test for Should #13: when proxied `"items"` hits `ItemsSince`'s 256 KiB byte cap
/// on a >256 KiB tool output item before reaching `through`, `format_items_headers_from_slice`
/// strips the tool output down to `outputBytes` (well under header `limitBytes`) and `"next"`
/// must still advance to `last_seq + 1` so subsequent items are never truncated.
#[tokio::test]
async fn proxied_items_pagination_continues_past_oversized_tool_output_without_truncating()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;

    let tid = crate::projector_tests::thread(&peer_core, "Big Tool Output Thread")?;
    let huge_output = "x".repeat(300 * 1024);
    {
        let mut store = peer_core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "u-1",
                "threadId": tid,
                "kind": "user",
                "state": "complete",
                "text": "Run big command"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "big-tool-2",
                "threadId": tid,
                "kind": "tool",
                "state": "complete",
                "text": format!("bash\n{huge_output}"),
                "tool": {
                    "name": "bash",
                    "input": {"command": "cat big.log"},
                    "output": huge_output,
                }
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "a-3",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Final answer after 300 KiB tool output"
            }
        }))?;
    }

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "dev-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    // Paginate from seq 1 through seq 3 across the >256 KiB `ItemsSince` boundary.
    let mut cursor = 1i64;
    let mut collected = Vec::new();
    let mut page_count = 0usize;
    loop {
        page_count += 1;
        anyhow::ensure!(page_count <= 10, "pagination did not terminate");
        let page = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "items",
            json!({"threadId": tid, "from": cursor, "through": 3}),
        )
        .await?;
        let items = page["items"].as_array().context("items array")?;
        collected.extend(items.iter().cloned());
        match page["next"].as_i64() {
            Some(next) => {
                assert!(
                    next > cursor,
                    "cursor must strictly advance: {next} <= {cursor}"
                );
                cursor = next;
            }
            None => break,
        }
    }
    assert!(
        page_count >= 2,
        "300 KiB tool item must split ItemsSince across >=2 pages, got {page_count}"
    );
    let ids: Vec<&str> = collected
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["u-1", "big-tool-2", "a-3"],
        "every item through seq 3 must arrive without truncation or duplication"
    );
    assert_eq!(collected[1]["tool"]["outputBytes"], json!(300 * 1024));
    assert!(collected[1]["tool"].get("output").is_none());
    assert_eq!(
        collected[2]["text"],
        json!("Final answer after 300 KiB tool output")
    );

    // Asking only `through: 2` (ending right at the 300 KiB item) terminates cleanly with `next: null` once seq 2 is delivered.
    let mut cursor_bounded = 1i64;
    let mut bounded_ids = Vec::new();
    loop {
        let page = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "items",
            json!({"threadId": tid, "from": cursor_bounded, "through": 2}),
        )
        .await?;
        for entry in page["items"].as_array().context("items")? {
            if let Some(id) = entry["id"].as_str() {
                bounded_ids.push(id.to_owned());
            }
        }
        match page["next"].as_i64() {
            Some(next) => cursor_bounded = next,
            None => break,
        }
    }
    assert_eq!(bounded_ids, vec!["u-1", "big-tool-2"]);
    Ok(())
}

/// Regression test for Should #12 & Should #7: a linked peer **without**
/// `CREATE_FIRST_MESSAGE_ADVANCE` queues prompt-only initial messages with the exact final prompt
/// in the creation lock hold and advances via `Delivery::Queue` (`Action::EditQueued { editing: false }`),
/// starting turns normally when unstopped while strictly honoring intervening `Stop` and `Stop All`
/// (both before `EditQueued` arrives and after `EditQueued` samples `epochs`, including retries),
/// and refusing attachment-carrying new threads cleanly before creating any placeholder thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_peer_without_create_first_message_advance_honors_stop_and_stop_all() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };
    use tokio::time::timeout;

    let legacy_caps = || -> Vec<String> {
        crate::peers::dial_capabilities()
            .into_iter()
            .filter(|cap| cap != crate::link::CREATE_FIRST_MESSAGE_ADVANCE)
            .collect()
    };

    // 1. Normal (unstopped) prompt-only creation on a peer without `CREATE_FIRST_MESSAGE_ADVANCE`
    //    starts the turn with the exact final prompt and empty attachments.
    {
        let unstopped_hub_root = tempfile::tempdir()?;
        let unstopped_peer_root = tempfile::tempdir()?;
        let peer_ws = tempfile::tempdir()?;
        let hub = crate::projector_tests::core(unstopped_hub_root.path())?;
        let (model, requests) = crate::stop_all_tests::hanging_model()?;
        let peer_core =
            crate::stop_all_tests::core_with_model(unstopped_peer_root.path(), &model.url)?;

        hub.state.peers.register(Arc::new(crate::peers::Peer::new(
            peer_core.state.host.clone(),
            "legacy-vm".into(),
            Arc::new(TestPeerSession {
                peer_core: peer_core.clone(),
                caller_host: hub.state.host.clone(),
                shared: false,
                state_shared: false,
                capabilities: legacy_caps(),
                connected: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
                seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }),
        )))?;

        let tid_with_prompt = Uuid::new_v4().to_string();
        let req_with_prompt = Uuid::new_v4().to_string();
        let reply = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "create_thread_with_options",
            json!({
                "id": tid_with_prompt,
                "request": req_with_prompt,
                "cwd": peer_ws.path(),
                "model": "test/gpt-5.5",
                "effort": "high",
                "prompt": "Start turn on legacy peer",
            }),
        )
        .await?;
        assert_eq!(reply["id"], json!(tid_with_prompt));
        assert_eq!(reply["model"], json!("test/gpt-5.5"));
        assert!(reply.get("scratchpad").is_none());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let delivered = peer_core
                .state
                .store
                .lock()
                .item(&tid_with_prompt, &req_with_prompt)?
                .is_some();
            if delivered && requests.load(Ordering::SeqCst) >= 1 {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "legacy peer normal creation did not deliver initial message and start turn"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        {
            let store = peer_core.state.store.lock();
            let item = store
                .item(&tid_with_prompt, &req_with_prompt)?
                .context("delivered legacy item")?;
            assert_eq!(item["text"], json!("Start turn on legacy peer"));
            assert!(
                item.get("attachments")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(Vec::is_empty)
            );
        }
        peer_core.state.agent.shutdown();
    }

    // 2. Deterministic intervening `Stop` and `Stop All` on a peer WITHOUT
    //    `CREATE_FIRST_MESSAGE_ADVANCE` across BOTH pause windows:
    //    - `"phone_created"` (after `"create"` returns, BEFORE `EditQueued` arrives at peer)
    //    - `"sampled"` (inside `EditQueued`, AFTER `epochs` was sampled on peer)
    for pause_stage in ["phone_created", "sampled"] {
        for use_stop_all in [false, true] {
            let stopped_hub_root = tempfile::tempdir()?;
            let stopped_peer_root = tempfile::tempdir()?;
            let peer_ws = tempfile::tempdir()?;
            let hub = crate::projector_tests::core(stopped_hub_root.path())?;
            let (model, requests) = crate::stop_all_tests::hanging_model()?;
            let peer_core =
                crate::stop_all_tests::core_with_model(stopped_peer_root.path(), &model.url)?;

            hub.state.peers.register(Arc::new(crate::peers::Peer::new(
                peer_core.state.host.clone(),
                "legacy-vm".into(),
                Arc::new(TestPeerSession {
                    peer_core: peer_core.clone(),
                    caller_host: hub.state.host.clone(),
                    shared: false,
                    state_shared: false,
                    capabilities: legacy_caps(),
                    connected: Arc::new(AtomicBool::new(true)),
                    calls: Arc::new(AtomicUsize::new(0)),
                    seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
                }),
            )))?;

            let tid = Uuid::new_v4().to_string();
            let req = Uuid::new_v4().to_string();
            let (reached, release) = crate::action::action_pause::install(&tid, pause_stage);
            let args = json!({
                "id": tid,
                "request": req,
                "cwd": peer_ws.path(),
                "model": "test/gpt-5.5",
                "prompt": "Must remain paused on legacy peer",
            });
            let creating = {
                let hub = hub.clone();
                let peer_host = peer_core.state.host.clone();
                let args = args.clone();
                tokio::spawn(async move {
                    crate::remote_control::answer_for_host(
                        &hub,
                        &hub.state.host,
                        &peer_host,
                        "dev-1",
                        "create_thread_with_options",
                        args,
                    )
                    .await
                })
            };
            timeout(Duration::from_secs(10), reached)
                .await
                .with_context(|| {
                    format!("legacy peer pause at {pause_stage} (stop_all={use_stop_all})")
                })??;
            if use_stop_all {
                crate::action::dispatch(
                    &peer_core,
                    Actor::User,
                    Action::StopAll {
                        include_acting: true,
                    },
                )
                .await?;
            } else {
                crate::action::dispatch(&peer_core, Actor::User, Action::Stop { id: tid.clone() })
                    .await?;
            }
            release.send(()).expect("release pause");
            let reply = timeout(Duration::from_secs(10), creating)
                .await
                .context("legacy peer create_thread_with_options completion")???;
            assert_eq!(reply["id"], json!(tid));
            assert_eq!(reply["sidebarPending"], json!(true));

            // Identical retry while stopped on legacy peer must ALSO leave queue paused!
            let retry_reply = crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_core.state.host,
                "dev-1",
                "create_thread_with_options",
                args,
            )
            .await?;
            assert_eq!(retry_reply["id"], json!(tid));

            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(
                requests.load(Ordering::SeqCst),
                0,
                "legacy peer intervening stop (stage={pause_stage}, stop_all={use_stop_all}) must never start a turn"
            );
            let store = peer_core.state.store.lock();
            let row = store.thread(&tid)?;
            assert!(
                !row.status.busy(),
                "unexpected busy status on legacy peer: {:?}",
                row.status
            );
            assert!(row.queue_paused, "legacy peer queue must remain paused");
            if use_stop_all {
                assert!(
                    row.stopped_by_all,
                    "Stop All mark must stand on legacy peer"
                );
            } else {
                assert!(row.stopped_by_user, "Stop mark must stand on legacy peer");
            }
            let queued = store.queued(Some(&tid))?;
            assert_eq!(queued.len(), 1, "initial message must stay queued");
            assert_eq!(queued[0].prompt, "Must remain paused on legacy peer");
            assert!(queued[0].attachments.is_empty());
            drop(store);
            peer_core.state.agent.shutdown();
        }
    }
    Ok(())
}

/// Regression test for Should #13: after the initial message has been delivered into
/// `store.item(id, request)` (and removed from `queued_messages`), `first_message_sent_with`
/// and `create_thread_with_options` retries validate full attachment identity (`path` normalized
/// via `current_attachment_path`, `name`, and `media_type`) AND exact prompt text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delivered_first_message_retry_validates_attachment_identity_and_prompt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let ws_dir = tempfile::tempdir()?;
    let att_dir = root.path().join("attachments");
    fs_err::create_dir_all(&att_dir)?;
    let att_a_path = att_dir.join("a.txt");
    let att_b_path = att_dir.join("b.txt");
    fs_err::write(&att_a_path, "attachment A")?;
    fs_err::write(&att_b_path, "attachment B")?;

    let att_a = crate::model::Attachment {
        path: att_a_path.to_string_lossy().into_owned(),
        name: "a.txt".into(),
        media_type: "text/plain".into(),
    };
    let att_b = crate::model::Attachment {
        path: att_b_path.to_string_lossy().into_owned(),
        name: "b.txt".into(),
        media_type: "text/plain".into(),
    };

    // Deliver a real thread's initial message with prompt + `att_a` into `items`.
    // Supply an explicit `title` (`untitled: false`) so background auto-title generation
    // never fires a second `/v1/responses` call against `hanging_model`.
    let tid = Uuid::new_v4().to_string();
    let req = Uuid::new_v4().to_string();
    crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "title": "Spec check",
            "cwd": ws_dir.path(),
            "prompt": "Inspect spec",
            "attachments": [&att_a],
        }),
    )
    .await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let store = core.state.store.lock();
        if store.item(&tid, &req)?.is_some()
            && store.queued_message(&tid, &req).is_err()
            && requests.load(Ordering::SeqCst) >= 1
        {
            break;
        }
        drop(store);
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "initial message was not delivered from queued_messages into items"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let turns_after_first = requests.load(Ordering::SeqCst);
    assert_eq!(turns_after_first, 1);

    // (i) Identical prompt + attachment succeeds idempotently without starting another turn.
    {
        let store = core.state.store.lock();
        assert!(crate::remote_control::first_message_sent_with(
            &store,
            &tid,
            &req,
            "  Inspect spec  ",
            std::slice::from_ref(&att_a),
        )?);
    }
    let idem_reply = crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "title": "Spec check",
            "cwd": ws_dir.path(),
            "prompt": "Inspect spec",
            "attachments": [&att_a],
        }),
    )
    .await?;
    assert_eq!(idem_reply["id"], json!(tid));
    assert_eq!(requests.load(Ordering::SeqCst), turns_after_first);

    // (ii) Replaced attachment `A -> B` (same count = 1, different path/name) is rejected!
    let err_replaced = crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "cwd": ws_dir.path(),
            "prompt": "Inspect spec",
            "attachments": [&att_b],
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_replaced:#}").contains("different first message"),
        "expected conflict error for replaced attachment, got: {err_replaced:#}"
    );
    {
        let store = core.state.store.lock();
        let same_name_diff_path = crate::model::Attachment {
            path: att_b_path.to_string_lossy().into_owned(),
            name: "a.txt".into(),
            media_type: "text/plain".into(),
        };
        assert!(
            crate::remote_control::first_message_sent_with(
                &store,
                &tid,
                &req,
                "Inspect spec",
                &[same_name_diff_path],
            )
            .is_err(),
            "replacing attachment path while keeping name/media_type must be rejected"
        );
    }

    // (iii) Removed attachment (`[]` against delivered `[att_a]`) is rejected!
    let err_removed = crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "cwd": ws_dir.path(),
            "prompt": "Inspect spec",
            "attachments": [],
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_removed:#}").contains("different first message"),
        "expected conflict error for removed attachment, got: {err_removed:#}"
    );

    // (iv) Changed attachment `media_type` or `name` is rejected!
    for mutated in [
        crate::model::Attachment {
            media_type: "application/pdf".into(),
            ..att_a.clone()
        },
        crate::model::Attachment {
            name: "renamed.txt".into(),
            ..att_a.clone()
        },
    ] {
        let err_mut = crate::remote_control::answer(
            &core,
            "create_thread_with_options",
            json!({
                "id": tid,
                "request": req,
                "cwd": ws_dir.path(),
                "prompt": "Inspect spec",
                "attachments": [mutated],
            }),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err_mut:#}").contains("different first message"),
            "expected conflict error for mutated attachment metadata, got: {err_mut:#}"
        );
    }

    // (v-a) Attachment-only retry (`prompt: ""` + `[att_a]`) against delivered non-empty prompt is rejected!
    let err_empty_prompt_retry = crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "cwd": ws_dir.path(),
            "prompt": "",
            "attachments": [&att_a],
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_empty_prompt_retry:#}").contains("different first message"),
        "expected conflict error when retrying empty prompt against delivered prompt, got: {err_empty_prompt_retry:#}"
    );

    // (v-b) Deliver an attachment-only initial message (`prompt: ""` + `[att_a]`):
    //       identical attachment-only retry succeeds idempotently, while changed prompt or
    //       changed/removed attachment is rejected!
    let att_only_tid = Uuid::new_v4().to_string();
    let att_only_req = Uuid::new_v4().to_string();
    crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": att_only_tid,
            "request": att_only_req,
            "cwd": ws_dir.path(),
            "prompt": "",
            "attachments": [&att_a],
        }),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let store = core.state.store.lock();
        if store.item(&att_only_tid, &att_only_req)?.is_some()
            && store.queued_message(&att_only_tid, &att_only_req).is_err()
        {
            break;
        }
        drop(store);
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "attachment-only message was not delivered into items"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Identical attachment-only retry succeeds idempotently.
    let att_only_idem = crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": att_only_tid,
            "request": att_only_req,
            "cwd": ws_dir.path(),
            "prompt": "",
            "attachments": [&att_a],
        }),
    )
    .await?;
    assert_eq!(att_only_idem["id"], json!(att_only_tid));

    // Non-empty prompt retry against delivered attachment-only item is rejected!
    assert!(
        crate::remote_control::answer(
            &core,
            "create_thread_with_options",
            json!({
                "id": att_only_tid,
                "request": att_only_req,
                "cwd": ws_dir.path(),
                "prompt": "Added text on retry",
                "attachments": [&att_a],
            }),
        )
        .await
        .is_err()
    );
    // Replaced attachment on attachment-only item is rejected!
    assert!(
        crate::remote_control::answer(
            &core,
            "create_thread_with_options",
            json!({
                "id": att_only_tid,
                "request": att_only_req,
                "cwd": ws_dir.path(),
                "prompt": "",
                "attachments": [&att_b],
            }),
        )
        .await
        .is_err()
    );

    // (i-b) Legacy attachment path remapping (`current_attachment_path`) succeeds idempotently
    //       while a different legacy file `b.txt` is rejected!
    let legacy_old_root = tempfile::tempdir()?;
    crate::snapshot::remember_legacy_attachments(legacy_old_root.path(), root.path());
    let old_att_a = crate::model::Attachment {
        path: legacy_old_root
            .path()
            .join("attachments/a.txt")
            .to_string_lossy()
            .into_owned(),
        name: "a.txt".into(),
        media_type: "text/plain".into(),
    };
    let old_att_b = crate::model::Attachment {
        path: legacy_old_root
            .path()
            .join("attachments/b.txt")
            .to_string_lossy()
            .into_owned(),
        name: "b.txt".into(),
        media_type: "text/plain".into(),
    };
    {
        let store = core.state.store.lock();
        assert!(crate::remote_control::first_message_sent_with(
            &store,
            &tid,
            &req,
            "Inspect spec",
            &[old_att_a],
        )?);
        assert!(
            crate::remote_control::first_message_sent_with(
                &store,
                &tid,
                &req,
                "Inspect spec",
                &[old_att_b],
            )
            .is_err()
        );
    }

    // (iii-b) Adding an attachment on retry when the delivered item had `[]` is also rejected!
    let text_only_tid = Uuid::new_v4().to_string();
    let text_only_req = Uuid::new_v4().to_string();
    crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": text_only_tid,
            "request": text_only_req,
            "cwd": ws_dir.path(),
            "prompt": "Text only message",
            "attachments": [],
        }),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let store = core.state.store.lock();
        if store.item(&text_only_tid, &text_only_req)?.is_some()
            && store
                .queued_message(&text_only_tid, &text_only_req)
                .is_err()
        {
            break;
        }
        drop(store);
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "text-only message was not delivered into items"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        crate::remote_control::answer(
            &core,
            "create_thread_with_options",
            json!({
                "id": text_only_tid,
                "request": text_only_req,
                "cwd": ws_dir.path(),
                "prompt": "Text only message",
                "attachments": [&att_a],
            }),
        )
        .await
        .is_err(),
        "adding an attachment onto a delivered text-only item must be rejected"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Regression test for Should #7: on a linked peer lacking `CREATE_FIRST_MESSAGE_ADVANCE`,
/// (a) nonempty `attachments` fails closed cleanly without creating a thread or writing any
/// runnable placeholder prompt, and (b) prompt-only retries with a changed prompt are rejected
/// both while queued and after delivery into `items`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_peer_without_create_first_message_advance_refuses_attachments_and_changed_prompt_retry()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };
    use tokio::time::timeout;

    let legacy_caps: Vec<String> = crate::peers::dial_capabilities()
        .into_iter()
        .filter(|cap| cap != crate::link::CREATE_FIRST_MESSAGE_ADVANCE)
        .collect();

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let peer_ws = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let peer_core = crate::stop_all_tests::core_with_model(peer_root.path(), &model.url)?;
    let att_dir = peer_root.path().join("attachments");
    fs_err::create_dir_all(&att_dir)?;
    let att_file = att_dir.join("spec.txt");
    fs_err::write(&att_file, "attachment bytes")?;
    let peer_calls = Arc::new(AtomicUsize::new(0));

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "legacy-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: legacy_caps,
            connected: Arc::new(AtomicBool::new(true)),
            calls: peer_calls.clone(),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;

    // (a) Nonempty `attachments` (both prompt+attachment and attachment-only) fail closed
    //     without sending any RPC or creating a runnable placeholder thread on the peer.
    for candidate_prompt in ["Inspect spec attachment", ""] {
        let tid_att = Uuid::new_v4().to_string();
        let req_att = Uuid::new_v4().to_string();
        let err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "create_thread_with_options",
            json!({
                "id": tid_att,
                "request": req_att,
                "cwd": peer_ws.path(),
                "prompt": candidate_prompt,
                "attachments": [{
                    "name": "spec.txt",
                    "mediaType": "text/plain",
                    "path": att_file,
                }],
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "Linked host legacy-vm must be updated before starting a new thread with attachments from a phone"
        );
        let store = peer_core.state.store.lock();
        assert!(
            store.find_thread(&tid_att)?.is_none(),
            "legacy peer must not create a placeholder thread when attachments are rejected"
        );
        assert!(
            store.queued(None)?.is_empty(),
            "legacy peer must not enqueue any placeholder prompt"
        );
    }
    assert_eq!(
        peer_calls.load(Ordering::SeqCst),
        0,
        "legacy peer attachment rejection must fail closed before peer RPCs"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    // (b-1) Prompt-only retry while queued (held by `Stop`) rejects changed prompts.
    let queued_tid = Uuid::new_v4().to_string();
    let queued_req = Uuid::new_v4().to_string();
    let (reached, release) = crate::action::action_pause::install(&queued_tid, "phone_created");
    let creating = {
        let hub = hub.clone();
        let peer_host = peer_core.state.host.clone();
        let cwd = peer_ws.path().to_path_buf();
        let queued_tid = queued_tid.clone();
        let queued_req = queued_req.clone();
        tokio::spawn(async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_host,
                "dev-1",
                "create_thread_with_options",
                json!({
                    "id": queued_tid,
                    "request": queued_req,
                    "cwd": cwd,
                    "prompt": "Original queued prompt",
                }),
            )
            .await
        })
    };
    timeout(Duration::from_secs(10), reached)
        .await
        .context("pause at phone_created")??;
    crate::action::dispatch(
        &peer_core,
        Actor::User,
        Action::Stop {
            id: queued_tid.clone(),
        },
    )
    .await?;
    release.send(()).expect("release pause");
    timeout(Duration::from_secs(10), creating)
        .await
        .context("queued legacy creation")???;

    for (retry_req, retry_prompt) in [
        (queued_req.clone(), "Changed queued prompt"),
        (Uuid::new_v4().to_string(), "Changed prompt with new req"),
    ] {
        let err = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "create_thread_with_options",
            json!({
                "id": queued_tid,
                "request": retry_req,
                "cwd": peer_ws.path(),
                "prompt": retry_prompt,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("different first message"),
            "expected changed-prompt conflict while queued, got: {err:#}"
        );
    }
    assert_eq!(
        peer_core.state.store.lock().queued(Some(&queued_tid))?[0].prompt,
        "Original queued prompt"
    );

    // (b-2) Prompt-only retry after delivery into `items` accepts identical prompt idempotently
    //       and rejects changed prompts.
    let delivered_tid = Uuid::new_v4().to_string();
    let delivered_req = Uuid::new_v4().to_string();
    crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": delivered_tid,
            "request": delivered_req,
            "cwd": peer_ws.path(),
            "title": "Legacy delivered thread",
            "prompt": "Original delivered prompt",
        }),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if peer_core
            .state
            .store
            .lock()
            .item(&delivered_tid, &delivered_req)?
            .is_some()
            && requests.load(Ordering::SeqCst) >= 1
        {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "legacy prompt-only message was not delivered into items"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let idem = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": delivered_tid,
            "request": delivered_req,
            "cwd": peer_ws.path(),
            "title": "Legacy delivered thread",
            "prompt": "  Original delivered prompt  ",
        }),
    )
    .await?;
    assert_eq!(idem["id"], json!(delivered_tid));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(
        peer_core
            .state
            .store
            .lock()
            .queued(Some(&delivered_tid))?
            .is_empty()
    );

    let err_changed = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": delivered_tid,
            "request": delivered_req,
            "cwd": peer_ws.path(),
            "prompt": "Mutated delivered prompt",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_changed:#}").contains("different first message"),
        "expected changed-prompt conflict after delivery, got: {err_changed:#}"
    );

    peer_core.state.agent.shutdown();
    Ok(())
}

/// Regression test for Should #8: when `Act(EditQueued)` fails on the legacy-peer path,
/// `edit_err` is retained and returned whenever post-error verification (`Snapshot` / `ItemsSince`)
/// does not positively observe completion evidence for the exact finalized payload (`prompt` and
/// empty `attachments`), and suppressed only when positive completion evidence is observed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_peer_failed_edit_queued_requires_completion_evidence() -> Result<()> {
    use std::sync::{Arc, atomic::AtomicUsize};

    #[derive(Clone, Copy)]
    enum EditQueuedFault {
        None,
        /// `Act(EditQueued)` fails while `Snapshot` and `ItemsSince` succeed with the message
        /// absent from both `queued` and `items`.
        FailAbsentFromBoth,
        /// `Act(EditQueued)` fails before advancing (leaving `"create"`'s unadvanced `Queued` row
        /// on an idle, unpaused thread).
        FailWithoutAdvancing,
        /// `Act(EditQueued)` runs on the peer (advancing/holding the message) and then fails on
        /// the return path, simulating a lost RPC reply after completion.
        FailAfterApplying,
        /// `Act(EditQueued)` runs on the peer, waits until the message is delivered into `items`,
        /// and then fails on the return path.
        FailAfterDelivered,
    }

    struct FaultyLegacyPeerSession {
        peer_core: crate::app::Core,
        caller_host: String,
        capabilities: Vec<String>,
        fault: Arc<parking_lot::Mutex<EditQueuedFault>>,
        edit_failures: Arc<AtomicUsize>,
        snapshot_calls: Arc<AtomicUsize>,
        items_since_calls: Arc<AtomicUsize>,
    }

    impl crate::peers::Session for FaultyLegacyPeerSession {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            let peer_core = self.peer_core.clone();
            let caller_host = self.caller_host.clone();
            let fault = *self.fault.lock();
            let edit_failures = self.edit_failures.clone();
            let snapshot_calls = self.snapshot_calls.clone();
            let items_since_calls = self.items_since_calls.clone();
            Box::pin(async move {
                match &request {
                    crate::session::Request::Snapshot => {
                        snapshot_calls.fetch_add(1, Ordering::SeqCst);
                    }
                    crate::session::Request::ItemsSince { .. } => {
                        items_since_calls.fetch_add(1, Ordering::SeqCst);
                    }
                    crate::session::Request::Act {
                        action:
                            action @ crate::action::Action::EditQueued {
                                id,
                                request: req_id,
                                ..
                            },
                    } => match fault {
                        EditQueuedFault::None => {}
                        EditQueuedFault::FailAbsentFromBoth => {
                            peer_core.state.store.lock().delete_queued(id, req_id)?;
                            edit_failures.fetch_add(1, Ordering::SeqCst);
                            anyhow::bail!("injected EditQueued failure (absent)");
                        }
                        EditQueuedFault::FailWithoutAdvancing => {
                            edit_failures.fetch_add(1, Ordering::SeqCst);
                            anyhow::bail!("injected EditQueued failure (unadvanced)");
                        }
                        EditQueuedFault::FailAfterApplying => {
                            crate::session::handle_in(
                                &peer_core,
                                crate::action::Actor::Peer(caller_host),
                                crate::session::Request::Act {
                                    action: action.clone(),
                                },
                                None,
                            )
                            .await?;
                            edit_failures.fetch_add(1, Ordering::SeqCst);
                            anyhow::bail!("injected EditQueued reply drop");
                        }
                        EditQueuedFault::FailAfterDelivered => {
                            let tid = id.clone();
                            let rid = req_id.clone();
                            crate::session::handle_in(
                                &peer_core,
                                crate::action::Actor::Peer(caller_host),
                                crate::session::Request::Act {
                                    action: action.clone(),
                                },
                                None,
                            )
                            .await?;
                            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                            loop {
                                if peer_core.state.store.lock().item(&tid, &rid)?.is_some() {
                                    break;
                                }
                                anyhow::ensure!(
                                    tokio::time::Instant::now() < deadline,
                                    "timed out waiting for delivery before injected failure"
                                );
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                            edit_failures.fetch_add(1, Ordering::SeqCst);
                            anyhow::bail!("injected EditQueued failure after delivery");
                        }
                    },
                    _ => {}
                }
                crate::session::handle_in(
                    &peer_core,
                    crate::action::Actor::Peer(caller_host),
                    request,
                    None,
                )
                .await
            })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> serde_json::Value {
            json!({
                "state": "connected",
                "daemon": {
                    "shared": false,
                    "capabilities": self.capabilities,
                }
            })
        }

        fn is_shared(&self) -> bool {
            false
        }
    }

    let legacy_caps: Vec<String> = crate::peers::dial_capabilities()
        .into_iter()
        .filter(|cap| cap != crate::link::CREATE_FIRST_MESSAGE_ADVANCE)
        .collect();

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let peer_ws = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let peer_core = crate::stop_all_tests::core_with_model(peer_root.path(), &model.url)?;

    let fault = Arc::new(parking_lot::Mutex::new(EditQueuedFault::FailAbsentFromBoth));
    let edit_failures = Arc::new(AtomicUsize::new(0));
    let snapshot_calls = Arc::new(AtomicUsize::new(0));
    let items_since_calls = Arc::new(AtomicUsize::new(0));

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "legacy-vm".into(),
        Arc::new(FaultyLegacyPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            capabilities: legacy_caps,
            fault: fault.clone(),
            edit_failures: edit_failures.clone(),
            snapshot_calls: snapshot_calls.clone(),
            items_since_calls: items_since_calls.clone(),
        }),
    )))?;

    // 1. `Act(EditQueued)` fails while `Snapshot` and `ItemsSince` succeed WITHOUT the message
    //    delivered or queued -> `answer_for_host` MUST return `Err(edit_err)`!
    let absent_tid = Uuid::new_v4().to_string();
    let absent_req = Uuid::new_v4().to_string();
    let err_absent = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": absent_tid,
            "request": absent_req,
            "cwd": peer_ws.path(),
            "prompt": "Must not be acknowledged when absent",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_absent:#}").contains("injected EditQueued failure (absent)"),
        "expected retained EditQueued error when absent from Snapshot & ItemsSince, got: {err_absent:#}"
    );
    assert_eq!(edit_failures.load(Ordering::SeqCst), 1);
    assert!(
        snapshot_calls.load(Ordering::SeqCst) >= 1 && items_since_calls.load(Ordering::SeqCst) >= 1,
        "post-error verification must inspect Snapshot and ItemsSince"
    );
    assert!(
        peer_core
            .state
            .store
            .lock()
            .item(&absent_tid, &absent_req)?
            .is_none()
            && peer_core
                .state
                .store
                .lock()
                .queued(Some(&absent_tid))?
                .is_empty()
    );

    // Retry on that existing thread while still absent from both `queued` and `items` ALSO errors.
    let err_absent_retry = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": absent_tid,
            "request": absent_req,
            "cwd": peer_ws.path(),
            "prompt": "Must not be acknowledged when absent",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_absent_retry:#}").contains("different first message"),
        "retry with message absent from both queued and items must fail closed, got: {err_absent_retry:#}"
    );

    // 2. `Act(EditQueued)` fails while the message sits unadvanced (`QueueState::Queued` on an
    //    idle, unpaused thread) -> returns `Err(edit_err)` on both initial create and retry, and
    //    clearing the fault allows retry to advance the queued message and start the turn!
    *fault.lock() = EditQueuedFault::FailWithoutAdvancing;
    let unadv_tid = Uuid::new_v4().to_string();
    let unadv_req = Uuid::new_v4().to_string();
    let err_unadv = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": unadv_tid,
            "request": unadv_req,
            "cwd": peer_ws.path(),
            "prompt": "Advance on retry after transient EditQueued failure",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_unadv:#}").contains("injected EditQueued failure (unadvanced)"),
        "expected retained EditQueued error when queue was never advanced, got: {err_unadv:#}"
    );
    let err_unadv_retry = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": unadv_tid,
            "request": unadv_req,
            "cwd": peer_ws.path(),
            "prompt": "Advance on retry after transient EditQueued failure",
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_unadv_retry:#}").contains("injected EditQueued failure (unadvanced)"),
        "expected retained EditQueued error on retry when queue was never advanced, got: {err_unadv_retry:#}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    *fault.lock() = EditQueuedFault::None;
    let recovered = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": unadv_tid,
            "request": unadv_req,
            "cwd": peer_ws.path(),
            "prompt": "Advance on retry after transient EditQueued failure",
        }),
    )
    .await?;
    assert_eq!(recovered["id"], json!(unadv_tid));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if peer_core
            .state
            .store
            .lock()
            .item(&unadv_tid, &unadv_req)?
            .is_some()
            && requests.load(Ordering::SeqCst) >= 1
        {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "retry after clearing EditQueued fault did not deliver message"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3a. Positive completion evidence via `Snapshot.queued` (held on `queuePaused` after `Stop`
    //     when `EditQueued` reply drops) suppresses `edit_err`.
    *fault.lock() = EditQueuedFault::FailAfterApplying;
    let applied_tid = Uuid::new_v4().to_string();
    let applied_req = Uuid::new_v4().to_string();
    let (reached, release) = crate::action::action_pause::install(&applied_tid, "phone_created");
    let paused_task = {
        let hub = hub.clone();
        let peer_host = peer_core.state.host.clone();
        let cwd = peer_ws.path().to_path_buf();
        let applied_tid = applied_tid.clone();
        let applied_req = applied_req.clone();
        tokio::spawn(async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_host,
                "dev-1",
                "create_thread_with_options",
                json!({
                    "id": applied_tid,
                    "request": applied_req,
                    "cwd": cwd,
                    "prompt": "Held on paused queue despite dropped EditQueued reply",
                }),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .context("pause before EditQueued")??;
    crate::action::dispatch(
        &peer_core,
        Actor::User,
        Action::Stop {
            id: applied_tid.clone(),
        },
    )
    .await?;
    release.send(()).expect("release pause");
    let paused_ok = tokio::time::timeout(Duration::from_secs(10), paused_task)
        .await
        .context("paused EditQueued reply-drop recovery")???;
    assert_eq!(paused_ok["id"], json!(applied_tid));

    // 3b. Positive completion evidence via `ItemsSince` (delivered into `items` before `EditQueued`
    //     reply failed) suppresses `edit_err`.
    *fault.lock() = EditQueuedFault::FailAfterDelivered;
    let delivered_tid = Uuid::new_v4().to_string();
    let delivered_req = Uuid::new_v4().to_string();
    let delivered_ok = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "dev-1",
        "create_thread_with_options",
        json!({
            "id": delivered_tid,
            "request": delivered_req,
            "cwd": peer_ws.path(),
            "prompt": "Delivered into items before EditQueued failed",
        }),
    )
    .await?;
    assert_eq!(delivered_ok["id"], json!(delivered_tid));

    peer_core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn only_a_personal_daemon_offers_a_phone_account_limits() -> Result<()> {
    use crate::remote_control::answer;
    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    for shared in [false, true] {
        core.state.config.lock().shared_daemon.enabled = shared;
        let snapshot = answer(&core, "snapshot", json!({"retired":false})).await?;
        assert_eq!(snapshot["capabilities"]["accountLimits"] == true, !shared);
        assert_eq!(
            answer(&core, "account_limits", json!({})).await.is_ok(),
            !shared
        );
    }
    Ok(())
}

/// A phone is not this computer's user: a shared daemon lists it no folders,
/// as it lists none to a linked host.
#[tokio::test]
async fn a_shared_daemon_lists_a_phone_no_folders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let browse = tempfile::tempdir()?;
    fs_err::create_dir_all(browse.path().join("project"))?;
    let args = json!({"path": browse.path()});

    let listed = crate::remote_control::answer(&core, "list_dir", args.clone()).await?;
    assert_eq!(listed["entries"][0]["name"], json!("project"));

    core.state.config.lock().shared_daemon.enabled = true;
    let refused = crate::remote_control::answer(&core, "list_dir", args)
        .await
        .expect_err("a shared daemon lists a phone no folders");
    assert!(
        format!("{refused:#}").contains("shared daemon"),
        "{refused:#}"
    );
    Ok(())
}

/// A retried `create_thread_with_options` for a thread that holds no trace
/// of its first message, as one whose creation was cut short before the
/// message was queued, queues and delivers it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_create_sends_a_first_message_the_thread_never_recorded() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let ws_dir = tempfile::tempdir()?;
    let tid = Uuid::new_v4().to_string();
    let req = Uuid::new_v4().to_string();

    crate::workflow::execute(
        &core,
        &tid,
        "create",
        json!({"title": "Spec check", "cwd": ws_dir.path(), "humanCreated": true}),
        false,
    )
    .await?;
    assert!(!crate::remote_control::first_message_sent_with(
        &core.state.store.lock(),
        &tid,
        &req,
        "Inspect spec",
        &[],
    )?);

    let retry = json!({
        "id": tid,
        "request": req,
        "title": "Spec check",
        "cwd": ws_dir.path(),
        "prompt": "Inspect spec",
    });
    let reply =
        crate::remote_control::answer(&core, "create_thread_with_options", retry.clone()).await?;
    assert_eq!(reply["id"], json!(tid));
    {
        let store = core.state.store.lock();
        assert!(
            store.item(&tid, &req)?.is_some() || store.queued_message(&tid, &req).is_ok(),
            "a create that succeeds has recorded its first message"
        );
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        {
            let store = core.state.store.lock();
            if store.item(&tid, &req)?.is_some()
                && store.queued_message(&tid, &req).is_err()
                && requests.load(Ordering::SeqCst) >= 1
            {
                break;
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the recovered first message was not delivered"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    crate::remote_control::answer(&core, "create_thread_with_options", retry).await?;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "a later retry sends nothing again"
    );
    assert!(core.state.store.lock().queued_message(&tid, &req).is_err());
    Ok(())
}

/// A thread a phone starts in a warp on a linked host works in that warp's
/// folder there, which only that host can choose, and never in its default
/// folder. A host that cannot choose it is asked for no thread.
#[tokio::test]
async fn a_thread_started_in_a_linked_hosts_warp_works_in_the_warps_folder() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let project = tempfile::tempdir()?;
    let folder = river_pilot_installer::ipc::strip_windows_verbatim(project.path().canonicalize()?);
    let default = tempfile::tempdir()?;

    let mut warps = Vec::new();
    for (name, capabilities) in [
        ("dev-vm", crate::peers::dial_capabilities()),
        (
            "old-vm",
            crate::peers::dial_capabilities()
                .into_iter()
                .filter(|cap| cap != crate::link::CREATE_WARP_PROJECT)
                .collect(),
        ),
    ] {
        let peer_root = tempfile::tempdir()?;
        let peer_core = crate::projector_tests::core(peer_root.path())?;
        peer_core.state.config.lock().default_workspace =
            default.path().to_string_lossy().into_owned();
        let warp = {
            let mut store = peer_core.state.store.lock();
            let warp = store.create_warp("Payments")?.id;
            let existing = thread(&mut store, &folder, "Refunds")?;
            store.assign_warp(&existing, Some(&warp))?;
            warp
        };
        hub.state.peers.register(Arc::new(crate::peers::Peer::new(
            peer_core.state.host.clone(),
            name.into(),
            Arc::new(TestPeerSession {
                peer_core: peer_core.clone(),
                caller_host: hub.state.host.clone(),
                shared: false,
                state_shared: false,
                capabilities,
                connected: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
                seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }),
        )))?;
        warps.push((peer_root, peer_core, warp));
    }
    let start = |host: String, warp: String| {
        let hub = hub.clone();
        async move {
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &host,
                "dev-1",
                "create_thread_with_options",
                json!({"warp": warp, "prompt": ""}),
            )
            .await
        }
    };

    let (_, dev_core, dev_warp) = &warps[0];
    let created = start(dev_core.state.host.clone(), dev_warp.clone()).await?;
    let created_id = created["id"].as_str().context("created id")?;
    let row = dev_core.state.store.lock().thread(created_id)?;
    assert_eq!(row.warp.as_deref(), Some(dev_warp.as_str()));
    assert_eq!(
        row.cwd,
        folder.to_string_lossy(),
        "it works in the warp's folder, not the host's default one"
    );

    let (_, old_core, old_warp) = &warps[1];
    let before = old_core.state.store.lock().threads()?.len();
    let refused = start(old_core.state.host.clone(), old_warp.clone())
        .await
        .expect_err("a host that cannot choose the warp's folder starts no thread");
    assert!(
        format!("{refused:#}").contains("must be updated"),
        "{refused:#}"
    );
    assert_eq!(old_core.state.store.lock().threads()?.len(), before);
    Ok(())
}

/// A retried `create_thread_with_options` that asks for a worktree finds a
/// thread whose creation was cut short right after the thread itself was
/// written, before its settings or its worktree setup were recorded. The
/// retry records them before it queues the first message, which then runs in
/// the worktree and never in the checkout the thread was created in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_create_records_the_worktree_a_cut_short_creation_never_did() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = crate::stop_all_tests::hanging_model()?;
    let core = crate::stop_all_tests::core_with_model(root.path(), &model.url)?;
    let (_work, folder) = repository_with_origin()?;

    let tid = Uuid::new_v4().to_string();
    let req = Uuid::new_v4().to_string();
    bare_thread(&core, &tid, &folder)?;
    crate::remote_control::answer(
        &core,
        "create_thread_with_options",
        json!({
            "id": tid,
            "request": req,
            "title": "Spec check",
            "cwd": folder,
            "createWorktree": true,
            "branch": "mobile/recovered",
            "prompt": "Inspect spec",
        }),
    )
    .await?;
    {
        let store = core.state.store.lock();
        let row = store.thread(&tid)?;
        assert!(
            row.setup.is_some() || row.cwd != folder,
            "the worktree is recorded before the first message is advanced"
        );
        assert!(
            row.user_model_at.is_some(),
            "the thread takes the settings its creation never recorded"
        );
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let (row, delivered) = {
            let store = core.state.store.lock();
            (store.thread(&tid)?, store.item(&tid, &req)?.is_some())
        };
        let started = requests.load(Ordering::SeqCst) >= 1;
        anyhow::ensure!(
            !(started || delivered) || row.cwd != folder,
            "the first message ran in the checkout the thread was created in"
        );
        if started && delivered {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the first message never ran in the worktree: {:?}",
            row.setup
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// A repository with one commit and an `origin`, in a folder of its own.
fn repository_with_origin() -> Result<(tempfile::TempDir, String)> {
    let git = |cwd: &std::path::Path, args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(cwd)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    let work = tempfile::tempdir()?;
    let work_root = river_pilot_installer::ipc::strip_windows_verbatim(work.path().canonicalize()?);
    let repo = work_root.join("repo");
    let remote = work_root.join("remote.git");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "fixture"])?;
    git(
        &work_root,
        &[
            "clone",
            "-q",
            "--bare",
            &repo.to_string_lossy(),
            &remote.to_string_lossy(),
        ],
    )?;
    git(
        &repo,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    )?;
    Ok((work, repo.to_string_lossy().into_owned()))
}

/// Thread `id` as creation leaves it when cut short right after the thread
/// itself is written: in `folder`, with no settings, message or setup.
fn bare_thread(core: &crate::app::Core, id: &str, folder: &str) -> Result<()> {
    core.state.store.lock().create(
        id,
        "Spec check",
        Workspace {
            cwd: folder.to_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(())
}

/// A retried `create_thread_with_options` with no first message records the
/// worktree a cut-short creation never did before it returns the thread, so
/// a later message cannot run in the checkout the thread was created in. A
/// thread that has been used where it is stays there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_create_without_a_message_records_the_worktree_and_leaves_a_used_thread_alone()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let (_work, folder) = repository_with_origin()?;
    let retry = |id: &str, branch: &str| {
        let core = core.clone();
        let args = json!({
            "id": id,
            "title": "Spec check",
            "cwd": folder,
            "createWorktree": true,
            "branch": branch,
            "prompt": "",
        });
        async move { crate::remote_control::answer(&core, "create_thread_with_options", args).await }
    };

    let tid = Uuid::new_v4().to_string();
    bare_thread(&core, &tid, &folder)?;
    let reply = retry(&tid, "mobile/recovered-empty").await?;
    assert!(
        !reply["setup"].is_null() || reply["cwd"] != json!(folder),
        "the thread a retry returns has its worktree recorded: {reply}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let ready = loop {
        let row = core.state.store.lock().thread(&tid)?;
        if row.setup.is_none() && row.cwd != folder {
            break row;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the worktree was never ready: {:?}",
            row.setup
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    retry(&tid, "mobile/recovered-empty").await?;
    let after = core.state.store.lock().thread(&tid)?;
    assert_eq!(
        (after.cwd, after.setup),
        (ready.cwd, None),
        "a thread in its worktree is asked for no other"
    );

    let used = Uuid::new_v4().to_string();
    bare_thread(&core, &used, &folder)?;
    item(
        &mut core.state.store.lock(),
        &used,
        "m1",
        "assistant",
        "Hello",
    )?;
    retry(&used, "mobile/never").await?;
    let row = core.state.store.lock().thread(&used)?;
    assert_eq!(
        (row.cwd, row.setup),
        (folder.clone(), None),
        "a thread used where it is stays there"
    );
    Ok(())
}

/// A linked host whose `create` does not finish a cut-short creation is asked
/// for no thread in a new worktree, with or without a first message: a retry
/// there could deliver a message in the checkout the worktree was to spare.
#[tokio::test]
async fn a_linked_host_that_cannot_finish_a_cut_short_creation_starts_no_worktree_thread()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = crate::projector_tests::core(hub_root.path())?;
    let peer_core = crate::projector_tests::core(peer_root.path())?;
    let (_work, folder) = repository_with_origin()?;
    let calls = Arc::new(AtomicUsize::new(0));
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_core.state.host.clone(),
        "old-vm".into(),
        Arc::new(TestPeerSession {
            peer_core: peer_core.clone(),
            caller_host: hub.state.host.clone(),
            shared: false,
            state_shared: false,
            capabilities: crate::peers::dial_capabilities()
                .into_iter()
                .filter(|cap| {
                    cap != crate::link::CREATE_FINISHES_SETUP
                        && cap != crate::link::CREATE_FIRST_MESSAGE_ADVANCE
                })
                .collect(),
            connected: Arc::new(AtomicBool::new(true)),
            calls: calls.clone(),
            seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }),
    )))?;
    for prompt in ["", "Inspect spec"] {
        let refused = crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &peer_core.state.host,
            "dev-1",
            "create_thread_with_options",
            json!({
                "id": Uuid::new_v4().to_string(),
                "request": Uuid::new_v4().to_string(),
                "cwd": folder,
                "createWorktree": true,
                "prompt": prompt,
            }),
        )
        .await
        .expect_err("a host that cannot finish a cut-short creation starts no worktree thread");
        assert!(
            format!("{refused:#}").contains("must be updated"),
            "{refused:#}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the host is asked nothing");
    assert!(peer_core.state.store.lock().threads()?.is_empty());
    Ok(())
}

/// A linked daemon lists folders only inside the workspaces this host's
/// threads use: one of them and the folders in it, never the folder above or
/// one beside it. With no path it lists the default workspace where that is
/// such a folder, and otherwise those workspaces themselves, so a phone
/// picking a folder through its hub has somewhere to start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_lists_folders_only_inside_the_hosts_workspaces() -> Result<()> {
    use crate::session::{Request, handle_in};

    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let outside = tempfile::tempdir()?;
    let workspace = outside.path().join("project");
    fs_err::create_dir_all(workspace.join("crates/core"))?;
    fs_err::create_dir_all(workspace.join(".git"))?;
    fs_err::create_dir_all(outside.path().join("private-notes"))?;
    bare_thread(
        &core,
        &Uuid::new_v4().to_string(),
        &workspace.to_string_lossy(),
    )?;
    crate::projector::backfill(&core)?;
    let list = |args: serde_json::Value| {
        let core = core.clone();
        async move {
            handle_in(
                &core,
                Actor::Peer("hub".into()),
                Request::Backend {
                    method: "list_dir".into(),
                    params: args,
                },
                None,
            )
            .await
        }
    };
    let names = |listed: &serde_json::Value| -> Vec<String> {
        listed["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
            .collect()
    };

    let listed = list(json!({"path": workspace})).await?;
    assert_eq!(names(&listed), ["crates"], "{listed}");
    let deeper = list(json!({"path": workspace.join("crates")})).await?;
    assert_eq!(names(&deeper), ["core"], "{deeper}");

    for refused in [
        outside.path().to_path_buf(),
        outside.path().join("private-notes"),
        workspace.join(".."),
        root.path().to_path_buf(),
    ] {
        let answer = list(json!({"path": refused})).await;
        assert!(
            answer.is_err(),
            "a peer must not list {}: {answer:?}",
            refused.display()
        );
    }

    // No path: the default workspace, where the host's threads use it.
    core.state.config.lock().default_workspace = workspace.to_string_lossy().into_owned();
    let by_default = list(json!({})).await?;
    assert_eq!(by_default["path"], listed["path"]);
    assert_eq!(names(&by_default), ["crates"], "{by_default}");
    assert!(by_default.get("roots").is_none(), "{by_default}");

    // No path and a default workspace no thread uses: the workspaces, and
    // nothing of what the default workspace holds.
    core.state.config.lock().default_workspace = outside.path().to_string_lossy().into_owned();
    let roots = list(json!({})).await?;
    assert_eq!(roots["roots"], json!(true), "{roots}");
    assert_eq!(names(&roots), ["project"], "{roots}");
    assert_eq!(roots["entries"][0]["path"], listed["path"], "{roots}");
    assert_eq!(roots["entries"][0]["isGitRepo"], json!(true), "{roots}");
    Ok(())
}

/// A shared host is told nothing of this computer's folders, not even inside
/// a workspace a personal peer may list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_host_lists_none_of_a_peers_folders() -> Result<()> {
    use crate::session::{Request, handle_in};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let workspace = tempfile::tempdir()?;
    fs_err::create_dir_all(workspace.path().join("src"))?;
    let folder = workspace.path().to_string_lossy().into_owned();
    bare_thread(&core, &Uuid::new_v4().to_string(), &folder)?;
    crate::projector::backfill(&core)?;
    core.state.config.lock().default_workspace = folder.clone();
    for (host, shared) in [("personal-hub", false), ("shared-hub", true)] {
        core.state.peers.register(Arc::new(crate::peers::Peer::new(
            host.into(),
            host.into(),
            Arc::new(TestPeerSession {
                peer_core: core.clone(),
                caller_host: core.state.host.clone(),
                shared,
                state_shared: shared,
                capabilities: crate::peers::dial_capabilities(),
                connected: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
                seen_deliveries: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }),
        )))?;
    }
    let list = |host: &str, args: serde_json::Value| {
        let core = core.clone();
        let actor = Actor::Peer(host.to_owned());
        async move {
            handle_in(
                &core,
                actor,
                Request::Backend {
                    method: "list_dir".into(),
                    params: args,
                },
                None,
            )
            .await
        }
    };

    for args in [json!({}), json!({"path": folder})] {
        let listed = list("personal-hub", args.clone()).await?;
        assert_eq!(listed["entries"][0]["name"], json!("src"), "{listed}");
        let refused = list("shared-hub", args).await;
        assert!(
            refused.is_err(),
            "a shared host listed a folder: {refused:?}"
        );
    }
    Ok(())
}

/// This computer's own user lists any folder, as before: one no thread uses,
/// and the default workspace with no path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_local_user_lists_folders_no_thread_uses() -> Result<()> {
    use crate::session::{Request, handle_in};

    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    let unused = tempfile::tempdir()?;
    fs_err::create_dir_all(unused.path().join("inbox"))?;
    core.state.config.lock().default_workspace = unused.path().to_string_lossy().into_owned();
    for args in [json!({}), json!({"path": unused.path()})] {
        let listed = handle_in(
            &core,
            Actor::User,
            Request::Backend {
                method: "list_dir".into(),
                params: args,
            },
            None,
        )
        .await?;
        assert_eq!(listed["entries"][0]["name"], json!("inbox"), "{listed}");
        assert!(listed.get("roots").is_none(), "{listed}");
    }
    Ok(())
}

/// A peer's listing is read through the folder as it was opened, not by its
/// path: a workspace swapped for a link to a folder outside it once it is
/// open, and put back afterwards, shows its own folders and Git marker, never
/// the other folder's. A workspace that is such a link when it is opened does
/// not open at all.
#[cfg(unix)]
#[test]
fn a_workspace_swapped_for_a_link_while_it_is_listed_shows_nothing_outside_it() -> Result<()> {
    use crate::session::OpenFolder;

    let root = tempfile::tempdir()?;
    let root = crate::session::resolve_for_confinement(root.path())?;
    let workspace = root.join("project");
    let moved = root.join("project-moved");
    let outside = root.join("outside");
    fs_err::create_dir_all(workspace.join("src"))?;
    fs_err::create_dir_all(workspace.join("checkout"))?;
    fs_err::create_dir_all(outside.join("secret-plans/.git"))?;
    fs_err::create_dir_all(outside.join("checkout/.git"))?;
    fs_err::create_dir_all(outside.join(".git"))?;

    let folder = OpenFolder::open(&workspace).context("opening the workspace")?;
    fs_err::rename(&workspace, &moved)?;
    std::os::unix::fs::symlink(&outside, &workspace)?;
    assert_eq!(
        folder.folders()?,
        [("checkout".to_owned(), false), ("src".to_owned(), false)],
        "the listing followed the link swapped in"
    );
    assert!(!folder.holds_git(), "the Git marker is the other folder's");
    assert!(
        OpenFolder::open(&workspace).is_none(),
        "a workspace that is a link opened"
    );
    assert!(
        OpenFolder::open(&workspace.join("secret-plans")).is_none(),
        "a folder opened through a link in its path"
    );

    // A folder in the workspace swapped for a link gives no Git marker either.
    fs_err::remove_file(&workspace)?;
    fs_err::rename(&moved, &workspace)?;
    fs_err::remove_dir(workspace.join("checkout"))?;
    std::os::unix::fs::symlink(outside.join("checkout"), workspace.join("checkout"))?;
    assert_eq!(
        folder.folders()?,
        [("src".to_owned(), false)],
        "a link to a folder was listed"
    );
    Ok(())
}

/// Makes the empty folder `folder` a junction to `target`, in place
/// (`FSCTL_SET_REPARSE_POINT`), as it can be made while another holds it open.
#[cfg(windows)]
fn make_junction(folder: &std::path::Path, target: &std::path::Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt as _;

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::IO::DeviceIoControl,
    };
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    let print: Vec<u16> = target.as_os_str().encode_wide().collect();
    let substitute: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(print.iter().copied())
        .collect();
    let substitute_bytes = (substitute.len() * 2) as u16;
    let print_bytes = (print.len() * 2) as u16;
    // The mount point's four name fields, then both names, each ended by a zero.
    let mut names: Vec<u16> = vec![0, substitute_bytes, substitute_bytes + 2, print_bytes];
    names.extend(&substitute);
    names.push(0);
    names.extend(&print);
    names.push(0);
    let mut buffer: Vec<u8> = Vec::new();
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend(((names.len() * 2) as u16).to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(names.iter().flat_map(|unit| unit.to_le_bytes()));

    let wide = river_pilot_installer::ipc::to_wide_null(folder.as_os_str());
    // SAFETY: `wide` is a NUL-terminated path; the handle is closed below.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    anyhow::ensure!(
        handle != INVALID_HANDLE_VALUE && !handle.is_null(),
        "opening {} to make it a junction: {}",
        folder.display(),
        std::io::Error::last_os_error()
    );
    let mut returned = 0u32;
    // SAFETY: `handle` is live, and `buffer` is a whole reparse data buffer.
    let set = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    let error = std::io::Error::last_os_error();
    // SAFETY: `handle` is the live handle opened above, closed once.
    unsafe { CloseHandle(handle) };
    anyhow::ensure!(set != 0, "making {} a junction: {error}", folder.display());
    Ok(())
}

/// On Windows an empty folder can be made a junction in place while it is
/// held open. A peer's listing is read from the handle, so a workspace made a
/// junction to a folder outside it once it is open shows none of that
/// folder's folders nor its Git marker; one that is a junction when it is
/// opened does not open; and a folder in a workspace that is a junction is
/// not listed.
#[cfg(windows)]
#[test]
fn a_workspace_made_a_junction_while_it_is_listed_shows_nothing_outside_it() -> Result<()> {
    use crate::session::OpenFolder;

    let root = tempfile::tempdir()?;
    let root = crate::session::resolve_for_confinement(root.path())?;
    let workspace = root.join("project");
    let outside = root.join("outside");
    fs_err::create_dir_all(&workspace)?;
    fs_err::create_dir_all(outside.join("secret-plans"))?;
    fs_err::create_dir_all(outside.join(".git"))?;

    let folder = OpenFolder::open(&workspace).context("opening the workspace")?;
    assert!(folder.folders()?.is_empty());
    make_junction(&workspace, &outside)?;
    assert!(
        fs_err::read_dir(&workspace)?.next().is_some(),
        "the junction leads nowhere, so the test shows nothing"
    );
    assert!(
        folder.folders()?.is_empty(),
        "the listing followed the junction made of the workspace"
    );
    assert!(!folder.holds_git(), "the Git marker is the other folder's");
    assert!(
        OpenFolder::open(&workspace).is_none(),
        "a workspace that is a junction opened"
    );
    assert!(
        OpenFolder::open(&workspace.join("secret-plans")).is_none(),
        "a folder opened through a junction in its path"
    );

    // A folder in a workspace that is a junction is no folder of it.
    let other = root.join("other-project");
    fs_err::create_dir_all(other.join("src"))?;
    fs_err::create_dir_all(other.join("checkout"))?;
    make_junction(&other.join("checkout"), &outside)?;
    let folder = OpenFolder::open(&other).context("opening the other workspace")?;
    assert_eq!(
        folder.folders()?,
        [("src".to_owned(), false)],
        "a junction to a folder was listed"
    );
    Ok(())
}
