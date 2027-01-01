use std::{path::Path, sync::Arc};

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{Authority, WatchScope},
    model::Workspace,
    store::{Store, rows},
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

fn thread(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Coordinator",
        Workspace {
            cwd: "/tmp".into(),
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

/// A thread with instructions, a scratchpad, a watch and one message in the
/// history the model reads.
fn coordinator(store: &mut Store) -> Result<(String, String)> {
    let id = thread(store)?;
    let worker = thread(store)?;
    store.update_instructions(&id, "", None, Some("Keep prod up"), None)?;
    store.set_scratchpad(&id, "Block 3 lands at step 400", 0)?;
    store.subscribe(&id, WatchScope::Thread, Some(&worker))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "type":"message","id":Uuid::new_v4().to_string(),"role":"user",
        "content":[{"type":"input_text","text":"A stale order from last week"}]
    }}))?;
    Ok((id, worker))
}

fn history(store: &Store, id: &str) -> Result<String> {
    Ok(serde_json::to_string(&store.history(id)?.active)?)
}

/// Whether the request that has a rolled thread rebuild its situation is
/// queued for it or already in its transcript.
fn asked_to_rebuild(store: &Store, id: &str) -> Result<bool> {
    let queued = store
        .queued(Some(id))?
        .iter()
        .any(|message| message.prompt.contains("This thread was rolled"));
    let delivered = !rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND instr(body,'This thread was rolled')",
        [id],
    )?
    .is_empty();
    Ok(queued || delivered)
}

#[tokio::test]
async fn a_roll_clears_history_and_scratchpad_and_keeps_orders_and_watches() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, worker) = coordinator(&mut core.state.store.lock())?;
    assert!(history(&core.state.store.lock(), &id)?.contains("A stale order"));

    dispatch(
        &core,
        Actor::User,
        Action::Roll {
            id: id.clone(),
            note: "Rebuild after the block 3 handoff".into(),
        },
    )
    .await?;

    let store = core.state.store.lock();
    assert!(
        !history(&store, &id)?.contains("A stale order"),
        "the model no longer reads what came before the roll"
    );
    let rolled = store.thread(&id)?;
    assert_eq!(rolled.scratchpad, "");
    assert_eq!(rolled.scratchpad_revision, 2);
    assert_eq!(rolled.instructions, "Keep prod up");
    assert_eq!(store.watches(&id)?.len(), 1);
    assert_eq!(store.watchers(&worker)?, std::slice::from_ref(&id));
    assert_eq!(
        store.staff_rows(&id, "roll")?,
        [json!({
            "note": "Rebuild after the block 3 handoff",
            "scratchpad": "Block 3 lands at step 400",
        })],
        "the scratchpad a roll empties is kept"
    );
    let divider = rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'",
        [&id],
    )?;
    assert_eq!(divider.len(), 1);
    assert_eq!(
        divider[0]["text"],
        "Rolled: Rebuild after the block 3 handoff"
    );
    assert!(asked_to_rebuild(&store, &id)?);
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_roll_ends_a_turn_under_way() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let (id, _) = coordinator(&mut store)?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.status','running','$.activeTurn',json('true')) WHERE id=?1",
            [&id],
        )?;
        id
    };
    dispatch(
        &core,
        Actor::User,
        Action::Roll {
            id: id.clone(),
            note: String::new(),
        },
    )
    .await?;
    let store = core.state.store.lock();
    assert!(!history(&store, &id)?.contains("A stale order"));
    assert_eq!(store.thread(&id)?.scratchpad, "");
    assert!(asked_to_rebuild(&store, &id)?);
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_thread_never_rolls_itself_and_only_the_user_rolls_one_that_acts_for_them() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, worker) = coordinator(&mut core.state.store.lock())?;
    let roll = |agent: &str, target: &str| {
        dispatch(
            &core,
            Actor::OnBehalf {
                agent: agent.to_owned(),
                authority: Authority::ActsForUser,
            },
            Action::Roll {
                id: target.to_owned(),
                note: String::new(),
            },
        )
    };
    let own = roll(&id, &id).await.unwrap_err();
    assert!(format!("{own:#}").contains("cannot roll itself"), "{own:#}");

    core.state.store.lock().set_delegate(&id, true)?;
    let acting = roll(&worker, &id).await.unwrap_err();
    assert!(
        format!("{acting:#}").contains("only the user"),
        "{acting:#}"
    );

    let store = core.state.store.lock();
    assert!(history(&store, &id)?.contains("A stale order"));
    assert_eq!(store.thread(&id)?.scratchpad, "Block 3 lands at step 400");
    assert!(store.staff_rows(&id, "roll")?.is_empty());
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn warp_standing_orders_inherit_live_and_enforce_authority() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let commission = root.path().join("captain.md");
    fs_err::write(&commission, "Captain commission v1")?;
    let order_item_id = Uuid::new_v4().to_string();

    let (cos, captain, worker, outsider, warp_id) = {
        let mut store = core.state.store.lock();
        let cos = thread(&mut store)?;
        let captain = thread(&mut store)?;
        let worker = thread(&mut store)?;
        let outsider = thread(&mut store)?;
        store.set_delegate(&cos, true)?;
        store.set_persistent(&worker, Some(crate::model::Persistence::new(1800)))?;
        let warp = store.create_warp("Lane A")?;
        for tid in [&captain, &worker] {
            let mut t = store.thread(tid)?;
            t.warp = Some(warp.id.clone());
            if tid == &worker {
                t.parent = Some(captain.clone());
                t.reports_to = Some(captain.clone());
            }
            store.save_thread(&t)?;
        }
        store.update_instructions(&captain, "", None, None, commission.to_str())?;
        store.update_instructions(
            &captain,
            "",
            commission.to_str(),
            Some("Captain-local note"),
            None,
        )?;
        store.event(&json!({
            "kind": "item",
            "threadId": cos,
            "item": {
                "id": order_item_id,
                "threadId": cos,
                "kind": "user",
                "state": "complete",
                "text": "Keep 36 replicas stepping at all costs",
                "at": "2026-12-27T15:30:00Z",
                "rev": 1,
            }
        }))?;
        (cos, captain, worker, outsider, warp.id)
    };

    let err = crate::warps::execute(
        &core,
        &worker,
        json!({"op": "set_orders", "standing_orders": "rogue"}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("authority over every active member"),
        "{err:#}"
    );

    let set = crate::warps::execute(
        &core,
        &cos,
        json!({
            "op": "set_orders",
            "warp": warp_id,
            "standing_orders": format!("Schwerpunkt: [principal order](item:{order_item_id})"),
        }),
    )
    .await?;
    let saved_orders = set["standingOrders"].as_str().unwrap();
    assert!(
        saved_orders.contains("Keep 36 replicas stepping at all costs"),
        "expected item link expansion in {saved_orders}"
    );

    let listed = crate::warps::execute(&core, &captain, json!({"op": "list"})).await?;
    let warp_entry = listed["warps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == warp_id)
        .unwrap();
    assert_eq!(warp_entry["standingOrders"], saved_orders);

    {
        let store = core.state.store.lock();
        let cap_t = store.thread(&captain)?;
        let cap_eff = crate::instructions::effective_for_thread(
            &store,
            &cap_t,
            Some("Captain commission v1"),
        );
        assert!(cap_eff.contains("Captain commission v1"));
        assert!(cap_eff.contains("# Warp standing orders"));
        assert!(cap_eff.contains("Keep 36 replicas stepping at all costs"));
        assert!(cap_eff.contains("# Standing orders\n\nCaptain-local note"));

        let worker_t = store.thread(&worker)?;
        let worker_eff = crate::instructions::effective_for_thread(&store, &worker_t, None);
        assert!(worker_eff.starts_with("# Warp standing orders\n\n"));
        assert!(worker_eff.contains("Keep 36 replicas stepping at all costs"));

        let as_cos = store.read_thread(
            &cos,
            crate::records::ReadThread {
                id: Some(captain.clone()),
                view: None,
                before: None,
            },
        )?;
        assert_eq!(as_cos["thread"]["standingOrders"], "Captain-local note");
        assert!(as_cos["thread"]["instructionsFile"].is_string());
        assert!(as_cos["thread"].get("draft").is_none());

        let as_outsider = store.read_thread(
            &outsider,
            crate::records::ReadThread {
                id: Some(captain.clone()),
                view: None,
                before: None,
            },
        )?;
        assert!(as_outsider["thread"].get("standingOrders").is_none());
        assert!(as_outsider["thread"].get("instructionsFile").is_none());
    }

    let cap_set = crate::warps::execute(
        &core,
        &captain,
        json!({"op": "set_orders", "standing_orders": "Updated by captain"}),
    )
    .await?;
    assert_eq!(cap_set["standingOrders"], "Updated by captain");
    Ok(())
}

#[test]
fn legacy_warp_echo_preserves_standing_orders_and_explicit_clear_clears_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Lane B")?;
    store.set_warp_standing_orders(&warp.id, "Keep prod healthy")?;

    // Simulate an older peer echoing the warp JSON without `standingOrders` (deserializes as None).
    let mut echo = store.warp(&warp.id)?;
    echo.standing_orders = None;
    store.replica_put_warps(&[echo])?;
    assert_eq!(
        store.warp(&warp.id)?.standing_orders_str(),
        "Keep prod healthy"
    );

    // Explicit clear (`Some("")`) clears the stored orders.
    let mut cleared = store.warp(&warp.id)?;
    cleared.standing_orders = Some(String::new());
    store.replica_put_warps(&[cleared])?;
    assert_eq!(store.warp(&warp.id)?.standing_orders_str(), "");
    Ok(())
}

#[test]
fn oversized_standing_orders_are_rejected_and_delete_removes_staff_log() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Lane C")?;
    let huge = "x".repeat(crate::instructions::MAX_BYTES + 1);
    assert!(store.set_warp_standing_orders(&warp.id, &huge).is_err());

    let id = thread(&mut store)?;
    store.set_scratchpad(&id, "secret scratchpad", 0)?;
    store.roll(&id, "roll before delete")?;
    assert_eq!(store.staff_rows(&id, "roll")?.len(), 1);
    crate::records::delete_thread_rows(&store.conn, &id)?;
    assert!(store.staff_rows(&id, "roll")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn sub_supervisor_cannot_overwrite_parent_warp_orders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let sub = {
        let mut store = core.state.store.lock();
        let captain = thread(&mut store)?;
        let sub = thread(&mut store)?;
        let leaf = thread(&mut store)?;
        let warp = store.create_warp("Nested")?;
        for (tid, parent, reports_to) in [
            (&captain, None, None),
            (&sub, Some(&captain), Some(&captain)),
            (&leaf, Some(&sub), Some(&sub)),
        ] {
            let mut t = store.thread(tid)?;
            t.warp = Some(warp.id.clone());
            t.parent = parent.cloned();
            t.reports_to = reports_to.cloned();
            store.save_thread(&t)?;
        }
        sub
    };
    // `sub` has a direct report (`leaf`), but does NOT have authority over `captain`.
    let err = crate::warps::execute(
        &core,
        &sub,
        json!({"op": "set_orders", "standing_orders": "hijack"}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("authority over every active member"),
        "{err:#}"
    );
    Ok(())
}

#[test]
fn standing_orders_fence_user_version_export_schema_and_combined_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Fenced")?;
    let id = thread(&mut store)?;
    let mut t = store.thread(&id)?;
    t.warp = Some(warp.id.clone());
    store.save_thread(&t)?;

    // Setting warp standing orders raises user_version to 12 and archive schemaVersion to 6.
    store.set_warp_standing_orders(&warp.id, "Lane rule")?;
    let ver: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver, 12);
    store.archive_thread(&id)?;
    let archive: Value = serde_json::from_str(&fs_err::read_to_string(
        store.archive_dir(&id).join("manifest.json"),
    )?)?;
    assert_eq!(archive["schemaVersion"], 6);

    // Combined budget check: 20 KiB thread instructions + 20 KiB warp orders must fail.
    let twenty_k = "a".repeat(20 * 1024);
    store.patch(json!({"id": id, "instructions": twenty_k}))?;
    assert!(store.set_warp_standing_orders(&warp.id, &twenty_k).is_err());

    // Clearing warp standing orders drops user_version back to 2 and archive schemaVersion to 4.
    store.set_warp_standing_orders(&warp.id, "")?;
    let ver_after: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver_after, 2);
    store.archive_thread(&id)?;
    let archive_after: Value = serde_json::from_str(&fs_err::read_to_string(
        store.archive_dir(&id).join("manifest.json"),
    )?)?;
    assert_eq!(archive_after["schemaVersion"], 4);
    Ok(())
}

#[test]
fn receiver_side_watch_filter_drops_unwanted_legacy_digests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = thread(&mut store)?;
    let target = thread(&mut store)?;
    store.subscribe_to(
        &watcher,
        crate::delegation::WatchScope::Thread,
        Some(&target),
        Some(vec![crate::delegation::WatchEvent::Failed]),
    )?;
    let replied = crate::delegation::WatchEvent::from_digest_text(
        &format!(
            r#"Watched thread "Worker (phase 1) cleanup" ({target}, warp "Lane (v2)") replied: all done"#
        ),
        &target,
    );
    assert_eq!(replied, Some(crate::delegation::WatchEvent::Replied));
    assert!(!store.watch_allows_digest(
        &watcher,
        &target,
        crate::delegation::WatchEvent::Replied
    )?);
    assert!(store.watch_allows_digest(&watcher, &target, crate::delegation::WatchEvent::Failed)?);
    Ok(())
}

#[test]
fn set_thread_warp_enforces_combined_budget_and_fence_failure_rolls_back_warp_orders() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Ordered")?;
    let twenty_k = "a".repeat(20 * 1024);
    store.set_warp_standing_orders(&warp.id, &twenty_k)?;

    let id = thread(&mut store)?;
    store.patch(json!({"id": id, "instructions": twenty_k}))?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    assert!(
        store
            .set_thread_warp(&id, Some(&warp.id), None, (&a, &g))
            .is_err(),
        "moving a 20 KiB thread into a 20 KiB ordered warp must be rejected"
    );

    let warp2 = store.create_warp("Atomic")?;
    store.set_warp_standing_orders(&warp.id, "")?;
    crate::store::fail_next_flag_schema_sync(true);
    assert!(
        store
            .set_warp_standing_orders(&warp2.id, "Must roll back")
            .is_err()
    );
    assert_eq!(store.warp(&warp2.id)?.standing_orders_str(), "");
    Ok(())
}

#[tokio::test]
async fn roll_respects_stop_recorded_after_admission_epochs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        thread(&mut store)?
    };
    let pressed = core.state.agent.epochs(&id);
    crate::action::stop(&core, &id).await?;
    crate::staff::roll(&core, &Actor::User, &id, "rolled while stopping", pressed).await?;
    let store = core.state.store.lock();
    assert!(
        store.queued(Some(&id))?.is_empty(),
        "roll must not queue rebuild turn after a later Stop"
    );
    Ok(())
}

#[test]
fn live_file_growth_overflowing_standing_orders_fails_loudly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let file = root.path().join("role.md");
    fs_err::write(&file, "a".repeat(20 * 1024))?;
    let warp = store.create_warp("LiveFile")?;
    store.set_warp_standing_orders(&warp.id, &"b".repeat(8 * 1024))?;

    let id = thread(&mut store)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.set_thread_warp(&id, Some(&warp.id), None, (&a, &g))?;
    store.update_instructions(&id, "", None, None, file.to_str())?;
    store.update_instructions(&id, "", file.to_str(), Some(&"c".repeat(2 * 1024)), None)?;

    let grown = "a".repeat(30 * 1024);
    fs_err::write(&file, &grown)?;
    assert!(
        store
            .mirror_instructions(&id, file.to_str().unwrap(), &grown)
            .is_err()
    );
    let thread_row = store.thread(&id)?;
    assert!(
        crate::instructions::effective_checked_for_thread(&store, &thread_row, Some(&grown))
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn restoring_retired_thread_checks_combined_budget_and_older_peer_snapshots_omit_ordered_warps()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (warp_id, id) = {
        let mut store = core.state.store.lock();
        let warp = store.create_warp("OrderedRestore")?;
        let id = thread(&mut store)?;
        let (a, g) = crate::team_sharing::tool::test_gate();
        store.set_thread_warp(&id, Some(&warp.id), None, (&a, &g))?;
        let twenty_k = "a".repeat(20 * 1024);
        store.patch(json!({"id": id, "instructions": twenty_k}))?;
        store.patch(json!({"id": id, "placement": "retired"}))?;
        // Retired thread is skipped when setting warp orders.
        store.set_warp_standing_orders(&warp.id, &twenty_k)?;
        // Restoring the retired thread into the 20 KiB ordered warp must be rejected.
        assert!(
            store
                .patch(json!({"id": id, "placement": "active"}))
                .is_err(),
            "restoring a retired 20 KiB thread into a 20 KiB ordered warp must fail"
        );
        // Text-only runtime composition also fails loudly instead of silently truncating orders.
        let t = store.thread(&id)?;
        assert!(
            crate::instructions::effective_checked_for_thread(&store, &t, None).is_err(),
            "text-only effective_checked_for_thread must fail loudly on overflow"
        );
        (warp.id, id)
    };
    let _ = id;

    // An older peer without `warp-standing-orders` capability must not receive ordered warps in snapshots.
    let legacy_policy = crate::session::CallPolicy {
        peer_supports_warp_orders: false,
        ..Default::default()
    };
    let snap = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("legacy-host".into()),
        crate::session::Request::Snapshot,
        None,
        legacy_policy,
    )
    .await?;
    let warps = snap["warps"].as_array().unwrap();
    assert!(
        !warps.iter().any(|w| w["id"] == warp_id),
        "ordered warp must be withheld from older peer snapshots: {warps:?}"
    );
    Ok(())
}

#[test]
fn gateway_digest_respects_watch_event_filters_and_live_warp_broadcast_strips_ordered_warps()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let pr_watcher = thread(&mut store)?;
    let disc_watcher = thread(&mut store)?;
    let worker = thread(&mut store)?;
    store.subscribe_to(
        &pr_watcher,
        crate::delegation::WatchScope::Thread,
        Some(&worker),
        Some(vec![crate::delegation::WatchEvent::Pr]),
    )?;
    store.subscribe_to(
        &disc_watcher,
        crate::delegation::WatchScope::Thread,
        Some(&worker),
        Some(vec![crate::delegation::WatchEvent::Disconnected]),
    )?;
    let worker_row = store.thread(&worker)?;
    let digests = store.gateway_digest(&[worker_row], |list| {
        format!("Model gateway outage affecting {list}")
    })?;
    let recipients: Vec<&str> = digests.iter().map(|(sub, _)| sub.as_str()).collect();
    assert_eq!(recipients, vec![disc_watcher.as_str()]);
    assert_eq!(
        digests[0].1.watch_event,
        Some(crate::delegation::WatchEvent::Disconnected)
    );
    assert_eq!(
        crate::delegation::WatchEvent::from_digest_text(&digests[0].1.text, &digests[0].1.from),
        Some(crate::delegation::WatchEvent::Disconnected)
    );

    let line: std::sync::Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-warps".into(),
        payload: json!([
            {"id": "w1", "name": "Plain", "color": 0, "position": 0},
            {"id": "w2", "name": "Ordered", "color": 1, "position": 1, "standingOrders": "Keep prod up"},
        ]),
        from: None,
    })?
    .into();
    let stripped = crate::link::serve::strip_ordered_warps(line);
    let parsed: crate::session::Frame = serde_json::from_str(&stripped)?;
    let crate::session::Frame::Event { payload, .. } = parsed else {
        panic!("expected event frame");
    };
    let warps = payload.as_array().unwrap();
    assert_eq!(warps.len(), 1);
    assert_eq!(warps[0]["id"], "w1");
    Ok(())
}

#[tokio::test]
async fn disconnected_configured_host_blocks_setting_warp_standing_orders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    core.state
        .peers
        .outdated
        .lock()
        .insert("offline-vm".into(), "needs update".into());
    let (cos, warp_id) = {
        let mut store = core.state.store.lock();
        let cos = thread(&mut store)?;
        store.set_delegate(&cos, true)?;
        let warp = store.create_warp("LocalOnly")?;
        (cos, warp.id)
    };
    let err = crate::warps::execute(
        &core,
        &cos,
        json!({"op": "set_orders", "warp": warp_id, "standing_orders": "Keep prod up"}),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("offline-vm"), "{err:#}");
    Ok(())
}

#[tokio::test]
async fn disconnected_remembered_inbound_peer_blocks_setting_warp_standing_orders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (cos, warp_id) = {
        let mut store = core.state.store.lock();
        let cos = thread(&mut store)?;
        store.set_delegate(&cos, true)?;
        let warp = store.create_warp("Remembered")?;
        store.conn.execute(
            "INSERT INTO peers(host_id, body) VALUES(?1, ?2)",
            rusqlite::params!["inbound-legacy-host", r#"{"name":"laptop"}"#],
        )?;
        (cos, warp.id)
    };
    let err = crate::warps::execute(
        &core,
        &cos,
        json!({"op": "set_orders", "warp": warp_id, "standing_orders": "Keep prod up"}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("inbound-legacy-host"),
        "{err:#}"
    );
    Ok(())
}

#[tokio::test]
async fn relayed_ordered_warp_is_rejected_when_downstream_peer_is_legacy() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core_b = core(root.path())?;
    {
        let store = core_b.state.store.lock();
        store.conn.execute(
            "INSERT INTO peers(host_id, body) VALUES(?1, ?2)",
            rusqlite::params!["legacy-host-c", r#"{"name":"legacy-c"}"#],
        )?;
    }
    let req = crate::session::Request::PeerEvent {
        id: "ready-check-1".into(),
        body: json!({"op": "warp_orders_ready", "visited": ["upgraded-host-a"]}),
    };
    let err = crate::session::handle_in_with_policy(
        &core_b,
        Actor::Peer("upgraded-host-a".into()),
        req,
        None,
        crate::session::CallPolicy {
            peer_supports_warp_orders: true,
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("legacy-host-c"), "{err:#}");

    // If a downstream peer disconnects *after* preflight passes and before delivery,
    // B must still persist A's ordered warp locally so B's workers immediately run
    // with the new constraints (never stale orders), while older peer snapshots
    // continue withholding ordered warps.
    crate::replica::apply(
        &core_b,
        "upgraded-host-a",
        "river-pilot-warps",
        &json!([
            {"id": "w-ordered", "name": "Ordered", "color": 0, "position": 0, "standingOrders": "Keep prod up"},
        ]),
    )?;
    {
        let mut store = core_b.state.store.lock();
        let worker = thread(&mut store)?;
        let (a, g) = crate::team_sharing::tool::test_gate();
        store.set_thread_warp(&worker, Some("w-ordered"), None, (&a, &g))?;
        let t = store.thread(&worker)?;
        let effective = crate::instructions::effective_checked_for_thread(&store, &t, None)?;
        assert!(
            effective.contains("Keep prod up"),
            "local worker on B must immediately inherit replicated standing orders even while C is disconnected: {effective}"
        );
    }
    let legacy_snap = crate::session::handle_in_with_policy(
        &core_b,
        Actor::Peer("legacy-host-c".into()),
        crate::session::Request::Snapshot,
        None,
        crate::session::CallPolicy {
            peer_supports_warp_orders: false,
            ..Default::default()
        },
    )
    .await?;
    assert!(
        !legacy_snap["warps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "w-ordered"),
        "legacy peer snapshot must still withhold ordered warps"
    );
    Ok(())
}

#[tokio::test]
async fn aggregate_gateway_digest_delivers_when_any_watch_allows_disconnected() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (sub, first_watched, second_watched) = {
        let mut store = core.state.store.lock();
        let sub = thread(&mut store)?;
        let first = thread(&mut store)?;
        let second = thread(&mut store)?;
        store.subscribe_to(
            &sub,
            crate::delegation::WatchScope::Thread,
            Some(&first),
            Some(vec![crate::delegation::WatchEvent::Pr]),
        )?;
        store.subscribe_to(
            &sub,
            crate::delegation::WatchScope::Thread,
            Some(&second),
            Some(vec![crate::delegation::WatchEvent::Disconnected]),
        )?;
        (sub, first, second)
    };
    let req = crate::session::Request::PeerEvent {
        id: "gw-agg-1".into(),
        body: json!({
            "op": "post_peer",
            "recipient": sub,
            "event": {
                "id": "ev-gw-1",
                "from": first_watched,
                "fromTitle": "First",
                "kind": "watch",
                "text": format!("Model gateway outage affecting {first_watched}, {second_watched}"),
                "at": "2026-12-30T00:00:00Z",
            }
        }),
    };
    let res = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("legacy-host".into()),
        req,
        None,
        crate::session::CallPolicy::default(),
    )
    .await?;
    assert_ne!(
        res["filtered"],
        json!(true),
        "aggregate gateway digest must not be dropped when another watch allows Disconnected: {res}"
    );
    Ok(())
}

#[test]
fn failed_archive_restore_rolls_back_restored_ordered_warp_atomically() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store)?;
    let warp = store.create_warp("ArchivedOrdered")?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.set_thread_warp(&id, Some(&warp.id), None, (&a, &g))?;
    store.set_warp_standing_orders(&warp.id, "Keep prod up")?;
    let mut archive = store.archive_thread(&id)?;
    archive["details"]["workspaces"] = json!(null);

    let root2 = tempfile::tempdir()?;
    let mut fresh = Store::open(root2.path())?;
    let (a2, g2) = crate::team_sharing::tool::test_gate();
    assert!(
        fresh
            .import_thread_authorized(&archive, "origin", "Origin", (&a2, &g2))
            .is_err()
    );
    assert!(
        fresh.warp(&warp.id).is_err(),
        "failed archive restore must roll back the restored ordered warp"
    );
    let ver: i64 = fresh
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver, 2);
    Ok(())
}

#[tokio::test]
async fn gateway_digest_rejects_unrelated_disconnected_subscription() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (sub, thread_a, thread_b) = {
        let mut store = core.state.store.lock();
        let sub = thread(&mut store)?;
        let a = thread(&mut store)?;
        let b = thread(&mut store)?;
        store.subscribe_to(
            &sub,
            crate::delegation::WatchScope::Thread,
            Some(&a),
            Some(vec![crate::delegation::WatchEvent::Pr]),
        )?;
        store.subscribe_to(
            &sub,
            crate::delegation::WatchScope::Thread,
            Some(&b),
            Some(vec![crate::delegation::WatchEvent::Disconnected]),
        )?;
        (sub, a, b)
    };
    let _ = thread_b;
    // Digest affects ONLY thread_a (watched for `pr`); unrelated subscription on thread_b must NOT admit it.
    let req = crate::session::Request::PeerEvent {
        id: "gw-only-a".into(),
        body: json!({
            "op": "post_peer",
            "recipient": sub,
            "event": {
                "id": "ev-gw-a",
                "from": thread_a,
                "fromTitle": "A",
                "kind": "watch",
                "text": format!("Model gateway outage affecting \"A\" ({thread_a})"),
                "at": "2026-12-30T00:00:00Z",
            }
        }),
    };
    let res = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("legacy-host-x".into()),
        req,
        None,
        crate::session::CallPolicy::default(),
    )
    .await?;
    assert_eq!(
        res["filtered"],
        json!(true),
        "unrelated disconnected watch on thread_b must not admit outage digest about thread_a alone: {res}"
    );
    Ok(())
}

#[tokio::test]
async fn shared_daemon_does_not_block_setting_personal_warp_standing_orders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (cos, warp_id) = {
        let mut store = core.state.store.lock();
        let cos = thread(&mut store)?;
        store.set_delegate(&cos, true)?;
        let warp = store.create_warp("PersonalWithSharedLink")?;
        // Remember a one-way shared daemon in `peers`: must NOT block personal warp orders!
        store.conn.execute(
            "INSERT INTO peers(host_id, body) VALUES(?1, ?2)",
            rusqlite::params!["shared-daemon-1", r#"{"name":"team-hub","shared":true}"#],
        )?;
        (cos, warp.id)
    };
    let res = crate::warps::execute(
        &core,
        &cos,
        json!({"op": "set_orders", "warp": warp_id, "standing_orders": "Keep prod up"}),
    )
    .await?;
    assert_eq!(res["standingOrders"], json!("Keep prod up"));
    Ok(())
}

#[tokio::test]
async fn shared_warp_standing_orders_update_rejects_older_shared_daemon() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let warp_id = {
        let mut store = core.state.store.lock();
        let warp: crate::warps::Warp = serde_json::from_value(json!({
            "id": "w-shared-1",
            "name": "Team Lane",
            "color": 0,
            "sharedHost": "legacy-shared-hub",
        }))?;
        store.replica_put_warps_for_shared("legacy-shared-hub", &[warp])?;
        "w-shared-1".to_owned()
    };
    let err = crate::session::handle_in_with_policy(
        &core,
        Actor::User,
        crate::session::Request::Act {
            action: crate::action::Action::UpdateWarp {
                warp: warp_id,
                name: None,
                color: None,
                standing_orders: Some("Enforce team policy".into()),
                token_budget: None,
            },
        },
        None,
        crate::session::CallPolicy::default(),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("legacy-shared-hub"),
        "forwarding UpdateWarp standing_orders to an older/offline shared daemon must fail loudly: {err:#}"
    );
    Ok(())
}

#[tokio::test]
async fn warp_orders_ready_ack_durably_fences_db_against_rollback_before_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core_c = core(root.path())?;
    {
        let store = core_c.state.store.lock();
        let initial_ver: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(initial_ver, 2);
    }
    // Host C acknowledges `warp_orders_ready` before any ordered warp is delivered.
    let res = crate::session::handle_in_with_policy(
        &core_c,
        Actor::Peer("upgraded-host-b".into()),
        crate::session::Request::PeerEvent {
            id: "ready-c-1".into(),
            body: json!({"op": "warp_orders_ready", "visited": ["upgraded-host-a", "upgraded-host-b"]}),
        },
        None,
        crate::session::CallPolicy {
            peer_supports_warp_orders: true,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(res["ready"], json!(true));
    // Even if C disconnects immediately before receiving A's ordered warp (and even
    // after another sync_flag_schema_version run), C's DB stays fenced at version 3
    // so `ac5ca101` refuses to open it on rollback.
    let store = core_c.state.store.lock();
    store.sync_flag_schema_version()?;
    crate::store::ensure_flag_schema_version_conn(&store.conn, 4)?;
    let fenced_ver: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(
        fenced_ver, 12,
        "readiness ack must fence DB at schema version 12 so pre-change 2..=11 builds refuse rollback"
    );
    Ok(())
}

#[tokio::test]
async fn unauthorized_set_orders_rejects_before_querying_or_fencing_peers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (worker, warp_id) = {
        let mut store = core.state.store.lock();
        let worker = thread(&mut store)?;
        let warp = store.create_warp("AuthFirst")?;
        let (a, g) = crate::team_sharing::tool::test_gate();
        store.set_thread_warp(&worker, Some(&warp.id), None, (&a, &g))?;
        // Register an offline peer: if readiness ran before authorization, the error
        // would name this peer instead of returning the authorization error.
        store.conn.execute(
            "INSERT INTO peers(host_id, body) VALUES(?1, ?2)",
            rusqlite::params!["peer-must-not-be-touched", r#"{"name":"peer-c"}"#],
        )?;
        (worker, warp.id)
    };
    let err = crate::warps::execute(
        &core,
        &worker,
        json!({"op": "set_orders", "warp": warp_id, "standing_orders": "Unauthorized rule"}),
    )
    .await
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("Only a thread that acts for the user or a captain"),
        "unauthorized caller must fail authorization before touching peers: {msg}"
    );
    assert!(
        !msg.contains("peer-must-not-be-touched"),
        "readiness check must not run for unauthorized caller: {msg}"
    );
    // Local DB version must also remain unfenced at 2.
    let ver: i64 = core
        .state
        .store
        .lock()
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver, 2);
    Ok(())
}

#[tokio::test]
async fn pull_sync_withholds_ordered_warps_from_peers_lacking_warp_orders_capability() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (plain_id, ordered_id) = {
        let mut store = core.state.store.lock();
        let plain = store.create_warp("PlainPull")?;
        let ordered = store.create_warp("OrderedPull")?;
        store.set_warp_standing_orders(&ordered.id, "Keep prod up")?;
        (plain.id, ordered.id)
    };
    let legacy_policy = crate::session::CallPolicy {
        peer_supports_warp_orders: false,
        ..Default::default()
    };
    let upgraded_policy = crate::session::CallPolicy {
        peer_supports_warp_orders: true,
        ..Default::default()
    };
    let generation = crate::log::generation(&core.state.store.lock().conn)?;
    // Boot & incremental pull (`sync` call) must omit ordered warps for older peers.
    for call_args in [
        json!({"replica": true, "boot": ""}),
        json!({"replica": true, "generation": generation, "after": 0, "full": true}),
    ] {
        let legacy_reply = crate::session::handle_in_with_policy(
            &core,
            Actor::Peer("legacy-pull-peer".into()),
            crate::session::Request::Pull {
                call: "sync".into(),
                args: call_args.clone(),
                bulk: false,
            },
            None,
            legacy_policy.clone(),
        )
        .await?;
        let legacy_warps: Vec<&str> = legacy_reply["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["tbl"] == "warp")
            .filter_map(|e| e["key"].as_str())
            .collect();
        assert!(legacy_warps.contains(&plain_id.as_str()), "{legacy_reply}");
        assert!(
            !legacy_warps.contains(&ordered_id.as_str()),
            "older peer pull sync must not receive ordered warps: {legacy_reply}"
        );

        let upgraded_reply = crate::session::handle_in_with_policy(
            &core,
            Actor::Peer("upgraded-pull-peer".into()),
            crate::session::Request::Pull {
                call: "sync".into(),
                args: call_args,
                bulk: false,
            },
            None,
            upgraded_policy.clone(),
        )
        .await?;
        let upgraded_warps: Vec<&str> = upgraded_reply["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["tbl"] == "warp")
            .filter_map(|e| e["key"].as_str())
            .collect();
        assert!(upgraded_warps.contains(&plain_id.as_str()));
        assert!(
            upgraded_warps.contains(&ordered_id.as_str()),
            "upgraded peer pull sync must receive ordered warps: {upgraded_reply}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn remote_file_backed_set_instructions_rejects_older_owner_for_direct_and_warp_act()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (cos, remote_id) = {
        let mut store = core.state.store.lock();
        let cos = thread(&mut store)?;
        store.set_delegate(&cos, true)?;
        let remote_id = uuid::Uuid::new_v4().to_string();
        let mut remote_thread = store.thread(&cos)?;
        remote_thread.id = remote_id.clone();
        remote_thread.host = "legacy-worker-host".into();
        remote_thread.title = "Remote File-Backed".into();
        remote_thread.delegate = false;
        remote_thread.instructions = "from file".into();
        // Leave instructions_file = None on the local replica (stale replica case where owner just attached a file).
        remote_thread.instructions_file = None;
        store.conn.execute(
            "INSERT INTO threads(id, body) VALUES(?1, ?2)",
            rusqlite::params![remote_id, serde_json::to_string(&remote_thread)?],
        )?;
        (cos, remote_id)
    };

    // 1) Direct Action::SetInstructions to a file-backed thread on an older/offline peer must fail loudly.
    let err_direct = crate::session::handle_in_with_policy(
        &core,
        Actor::User,
        crate::session::Request::Act {
            action: crate::action::Action::SetInstructions {
                id: remote_id.clone(),
                instructions: "Standing rule".into(),
            },
        },
        None,
        crate::session::CallPolicy::default(),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_direct:#}").contains("legacy-worker-host"),
        "direct SetInstructions on remote file-backed thread must check owner capability: {err_direct:#}"
    );

    // 2) `warp act` set_instructions on the same remote file-backed thread must also fail loudly.
    let err_warp = crate::warps::execute(
        &core,
        &cos,
        json!({
            "op": "act",
            "thread": remote_id,
            "action": {"action": "set_instructions", "instructions": "Standing rule"},
        }),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err_warp:#}").contains("legacy-worker-host"),
        "warp act set_instructions on remote file-backed thread must check owner capability: {err_warp:#}"
    );
    Ok(())
}

#[tokio::test]
async fn roll_racing_pending_delivery_stops_and_fences_pre_roll_session_before_clearing()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        thread(&mut store)?
    };
    // Hold the delivery lock while the thread still looks idle (simulating a
    // concurrent Send that reserved delivery before Roll checked busyness).
    let delivery = core.state.agent.lock_delivery(&id).await?;
    let pre_epoch = core.state.agent.kill_epoch(&id);
    let core_roll = core.clone();
    let id_roll = id.clone();
    let roll_task = tokio::spawn(async move {
        let pressed = core_roll.state.agent.epochs(&id_roll);
        crate::staff::roll(&core_roll, &Actor::User, &id_roll, "fresh", pressed).await
    });
    tokio::task::yield_now().await;

    // While holding delivery, the racing Send starts a turn and persists an item.
    {
        let mut store = core.state.store.lock();
        let mut t = store.thread(&id)?;
        t.status = crate::model::Status::Running;
        t.active_turn = true;
        store.save_thread(&t)?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": id,
            "item": {
                "type": "message",
                "id": Uuid::new_v4().to_string(),
                "role": "assistant",
                "content": [{"type": "output_text", "text": "racing turn output"}],
            }
        }))?;
    }
    // Release delivery so Roll can proceed; Roll must re-check busyness under
    // delivery, stop the racing turn, fence pre_epoch, and leave history empty!
    drop(delivery);
    roll_task.await??;

    // Pre-roll epoch must be fenced so any late Event::Persist from the racing
    // session is dropped at the kill_epoch check.
    assert!(
        core.state.agent.kill_epoch(&id) > pre_epoch,
        "Roll must bump kill_epoch to fence any prior session"
    );
    let store = core.state.store.lock();
    assert!(
        !history(&store, &id)?.contains("racing turn output"),
        "Roll racing a pending delivery must clear racing turn output"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}
