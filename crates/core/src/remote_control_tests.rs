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

/// Every build of the iOS app is sent each field it decodes: `RiverPilotThread`
/// in the app's source today and at every revision that changed it. A
/// property the app starts to decode is one this host must send.
#[test]
fn the_phone_thread_fields_cover_what_every_build_of_the_ios_app_decodes() -> Result<()> {
    let current = app_source("ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift")?;
    let models = THREAD_MODELS
        .into_iter()
        .chain([("the iOS app's source", current.as_str())])
        .map(|(revision, source)| Ok((revision, decoded("RiverPilotThread", 8, source, revision)?)))
        .collect::<Result<_>>()?;
    assert_phones_decode(models)
}

/// The same for the Android app, which reads the same `snapshot` and events.
#[test]
fn the_phone_thread_fields_cover_what_every_build_of_the_android_app_decodes() -> Result<()> {
    let current = app_source("android/kit/src/main/kotlin/ai/river/pilot/kit/Model.kt")?;
    let models = ANDROID_THREAD_MODELS
        .into_iter()
        .chain([("the Android app's source", current.as_str())])
        .map(|(revision, source)| {
            Ok((
                revision,
                android_decoded("RiverPilotThread", 8, source, revision)?,
            ))
        })
        .collect::<Result<_>>()?;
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
            capabilities: vec![crate::link::DISMISS_QUESTION.into()],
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
    let hosts = crate::remote_control::advertised_hosts(&hub, &own);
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
    assert_eq!(snap["capabilities"]["steers"], json!(false));
    assert_eq!(snap["capabilities"]["models"], json!(false));
    assert_eq!(snap["capabilities"]["modelSettings"], json!(false));
    assert_eq!(snap["capabilities"]["sidebarOrder"], json!(false));
    assert_eq!(snap["capabilities"]["questionDismiss"], json!(true));
    assert_eq!(snap["capabilities"]["attachments"], json!(false));
    assert!(personal_calls.load(std::sync::atomic::Ordering::SeqCst) > 0);

    // Disconnected personal peer is dropped from advertised_hosts and refused on proxy calls.
    personal_connected.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        crate::remote_control::advertised_hosts(&hub, &own).len(),
        1,
        "disconnected personal peer must not be advertised"
    );
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &personal_core.state.host,
            "snapshot",
            json!({}),
        )
        .await
        .is_err()
    );
    personal_connected.store(true, std::sync::atomic::Ordering::Release);

    // Shared hub itself never advertises or proxies any peer.
    hub.state.peers.set_shared(true);
    let shared_hub_hosts = crate::remote_control::advertised_hosts(&hub, &own);
    assert_eq!(shared_hub_hosts.len(), 1);
    assert_eq!(shared_hub_hosts[0].id, hub.state.host);
    assert!(
        crate::remote_control::answer_for_host(
            &hub,
            &hub.state.host,
            &personal_core.state.host,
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

    // Non-allowlisted calls (including `models`) are refused explicitly without touching the peer.
    for blocked in [
        "models",
        "unpair",
        "dashboard",
        "sync",
        "turns",
        "create_thread",
        "plans",
        "unknown",
    ] {
        assert!(
            crate::remote_control::answer_for_host(
                &hub,
                &hub.state.host,
                &peer_core.state.host,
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

    // Proxied Steer via both `act` and `command` is unconditionally downgraded to Queue
    // so a proxied phone can never bypass a Stop-paused queue on the remote peer.
    let _ = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "act",
        json!({"action": {"action": "send", "id": public_tid, "prompt": "queued via act", "skills": [], "attachments": [], "delivery": "steer"}}),
    )
    .await;
    let _ = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
        "command",
        json!({
            "command": {"id": Uuid::new_v4().to_string(), "at": chrono::Utc::now().timestamp_millis()},
            "action": {"action": "send", "id": public_tid, "prompt": "queued via command", "skills": [], "attachments": [], "delivery": "steer"}
        }),
    )
    .await;
    assert_eq!(
        *seen_deliveries.lock(),
        vec![crate::queue::Delivery::Queue, crate::queue::Delivery::Queue],
        "proxied Steer must always downgrade to Queue before reaching peer"
    );

    // Proxied save_attachment & read_image forward cleanly over the host link.
    let saved = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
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
        "act",
        json!({"action": {"action": "update_warp", "warp": w_personal.id, "name": "Personal Renamed"}}),
    )
    .await?;
    assert_eq!(updated["name"], json!("Personal Renamed"));

    // 4. Personal warp MoveWarp succeeds, shifts placement order on P, and
    //    filters the returned thread rows so shared-host S's thread never leaks.
    let moved = crate::remote_control::answer_for_host(
        &hub,
        &hub.state.host,
        &peer_core.state.host,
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
    Ok(())
}
