use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    model::{Placement, Workspace},
    state::EXCERPT_CHARS,
    store::Store,
    store_tests::create,
};

fn query(filter: Value) -> crate::state::StateQuery {
    serde_json::from_value(json!({"filter": filter})).unwrap()
}

fn status(store: &mut Store, id: &str, status: &str) -> Result<()> {
    store.event(&json!({"threadId":id,"kind":"status","status":status}))?;
    Ok(())
}

#[test]
fn state_tool_is_offered_only_to_a_delegate() {
    let names = |delegate: bool| -> Vec<String> {
        crate::tools::specs(
            false,
            false,
            crate::memory::Participation::NONE,
            delegate,
            false,
        )
        .into_iter()
        .map(|spec| spec.name)
        .collect()
    };
    assert!(!names(false).iter().any(|name| name == "state"));
    assert!(names(true).iter().any(|name| name == "state"));
}

#[test]
fn state_refuses_a_thread_that_does_not_act_for_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let error = store.state(&caller, query(json!({}))).unwrap_err();
    assert!(error.to_string().contains("acts for the user"), "{error:#}");
    store.set_delegate(&caller, true)?;
    assert!(store.state(&caller, query(json!({}))).is_ok());
    Ok(())
}

#[test]
fn state_lists_questions_prs_and_unwarped_threads_and_filters() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    store.patch(json!({"id": staff, "model": "gpt-6-astra", "contextWindow": 1_000_000}))?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&staff, Some(&warp.id))?;

    let asker = create(&mut store, root.path())?;
    store.assign_warp(&asker, Some(&warp.id))?;
    status(&mut store, &asker, "running")?;
    let question = store.ask_question(
        &asker,
        json!({"questions":[{"question":"Choose a direction","options":["First","Second"]}]}),
    )?;
    status(&mut store, &asker, "waiting")?;

    let shipper = create(&mut store, root.path())?;
    store.assign_warp(&shipper, Some(&warp.id))?;
    store.save_pr(
        &shipper,
        json!({"id":"pr","url":"https://github.com/river-pilot/repo/pull/42","number":42,"state":"OPEN","mergeable":"MERGEABLE","checks":"passed","reviewDecision":"APPROVED"}),
    )?;
    store.declare_needs(
        &shipper,
        Some("merge"),
        &[serde_json::from_value(json!({"kind":"pr_approval","url":"https://github.com/river-pilot/repo/pull/42","title":"Merge it"}))?],
    )?;
    store.bind(
        &shipper,
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: Some("ada/feature".into()),
            head: Some("abc123".into()),
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let long = "x".repeat(EXCERPT_CHARS + 50);
    store.event(&json!({"threadId":shipper,"kind":"item","item":{"id":"reply","threadId":shipper,"kind":"assistant","state":"complete","text":long,"at":"2026-01-01T00:00:00Z"}}))?;
    store.enqueue(&shipper, "Next".into(), vec![], vec![])?;
    store.event(&json!({"threadId":shipper,"kind":"item","item":{"id":"alert","threadId":shipper,"kind":"system","state":"complete","text":"Reminder"}}))?;

    let child = create(&mut store, root.path())?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &shipper)?;
    status(&mut store, &child, "waiting")?;
    store.event(&json!({"threadId":child,"kind":"item","item":{"id":"approval","threadId":child,"kind":"approval","state":"pending","text":"Run rm -rf build?","at":"2026-01-01T00:00:01Z"}}))?;

    let loner = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;
    let mut thread = store.thread(&retired)?;
    thread.placement = Placement::Retired;
    store.save_thread(&thread)?;

    let state = store.state(&staff, query(json!({})))?;
    let threads = state["threads"].as_array().unwrap();
    let find = |id: &str| threads.iter().find(|t| t["id"] == id).cloned().unwrap();
    assert_eq!(threads.len(), 5);
    assert!(!threads.iter().any(|t| t["id"] == retired));

    let asking = find(&asker);
    assert_eq!(asking["status"], "waiting");
    assert_eq!(asking["pendingQuestion"]["id"], question.id);
    assert_eq!(
        asking["pendingQuestion"]["questions"][0]["question"],
        "Choose a direction"
    );
    assert_eq!(
        asking["pendingQuestion"]["questions"][0]["options"],
        json!(["First", "Second"])
    );
    assert_eq!(asking["lastMessage"]["kind"], "question");

    let shipping = find(&shipper);
    assert_eq!(shipping["prs"][0]["number"], 42);
    assert_eq!(shipping["prs"][0]["checks"], "passed");
    assert_eq!(shipping["prs"][0]["reviewDecision"], "APPROVED");
    assert_eq!(shipping["branch"], "ada/feature");
    assert_eq!(shipping["head"], "abc123");
    assert_eq!(shipping["queued"], 1);
    assert_eq!(shipping["lastMessage"]["kind"], "assistant");
    let excerpt = shipping["lastMessage"]["excerpt"].as_str().unwrap();
    assert_eq!(excerpt.chars().count(), EXCERPT_CHARS + 1);
    assert!(excerpt.ends_with('…'));
    assert!(shipping.get("pendingQuestion").is_none());
    assert_eq!(
        state["alerts"],
        json!({&shipper: 1}),
        "{}",
        store.alert_counts()?.len()
    );

    let delegated = find(&child);
    assert_eq!(delegated["parent"], shipper);
    assert_eq!(delegated["pendingApproval"]["text"], "Run rm -rf build?");

    let staffed = find(&staff);
    assert_eq!(staffed["delegate"], true);
    assert_eq!(staffed["model"], "gpt-6-astra");
    assert_eq!(staffed["contextWindow"], 1_000_000);
    assert_eq!(staffed["warp"], warp.id);

    assert_eq!(state["unwarped"].as_array().unwrap().len(), 1);
    assert_eq!(state["unwarped"][0]["id"], loner);
    assert_eq!(state["warps"].as_array().unwrap().len(), 1);
    assert_eq!(state["warps"][0]["name"], "Project");
    assert_eq!(
        state["warps"][0]["counts"],
        json!({"running": 0, "waiting": 2, "idle": 2, "failed": 0})
    );

    let by_name = store.state(&staff, query(json!({"warp": "Project"})))?;
    assert_eq!(by_name["threads"].as_array().unwrap().len(), 4);
    assert!(by_name["unwarped"].as_array().unwrap().is_empty());
    let by_id = store.state(&staff, query(json!({"warp": warp.id})))?;
    assert_eq!(by_id["threads"], by_name["threads"]);
    assert!(store.state(&staff, query(json!({"warp": "Nope"}))).is_err());

    let needs = store.state(&staff, query(json!({"needsHuman": true})))?;
    let mut ids: Vec<&str> = needs["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    ids.sort();
    let mut expected = vec![asker.as_str(), child.as_str(), shipper.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
    let calm = store.state(&staff, query(json!({"needsHuman": false})))?;
    assert_eq!(calm["threads"].as_array().unwrap().len(), 2);
    let waiting = store.state(
        &staff,
        query(json!({"status": ["waiting"], "needsHuman": false})),
    )?;
    assert!(waiting["threads"].as_array().unwrap().is_empty());
    let idle = store.state(&staff, query(json!({"status": ["idle"]})))?;
    assert_eq!(idle["threads"].as_array().unwrap().len(), 3);
    Ok(())
}

#[test]
fn state_filters_active_needs_but_keeps_dismissed_items_and_pending_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let asker = create(&mut store, root.path())?;
    let question = store.ask_question(&asker, json!({"questions":[{"question":"Choose"}]}))?;
    let need = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&asker, &need.id, None, true)?;
    let active = store.state(&staff, query(json!({"needsHuman":true})))?;
    assert!(active["threads"].as_array().unwrap().is_empty());
    assert_eq!(active["needsHuman"][0]["dismissed"], true);
    let calm = store.state(&staff, query(json!({"needsHuman":false})))?;
    let asking = calm["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == asker)
        .unwrap();
    assert_eq!(asking["pendingQuestion"]["id"], question.id);
    assert_eq!(calm["needsHuman"][0]["dismissed"], true);
    store.set_need_dismissed(&asker, &need.id, None, false)?;
    let restored = store.state(&staff, query(json!({"needsHuman":true})))?;
    assert_eq!(restored["threads"].as_array().unwrap().len(), 1);
    assert_eq!(restored["threads"][0]["id"], asker);
    assert_eq!(restored["needsHuman"][0]["dismissed"], false);
    Ok(())
}

#[test]
fn state_for_five_hundred_threads_stays_under_a_mebibyte() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let warps: Vec<String> = (0..10)
        .map(|index| Ok(store.create_warp(&format!("Warp {index}"))?.id))
        .collect::<Result<_>>()?;
    for index in 0..500 {
        let id = create(&mut store, root.path())?;
        let mut thread = store.thread(&id)?;
        thread.title = format!("Worker {index}: a reasonably long sidebar title for the row");
        if index % 5 != 0 {
            thread.warp = Some(warps[index % 10].clone());
        }
        store.save_thread(&thread)?;
        store.save_pr(
            &id,
            json!({"id":format!("pr-{index}"),"url":format!("https://github.com/acme/app/pull/{index}"),"number":index,"state":"OPEN","mergeable":"MERGEABLE","checks":"pending","reviewDecision":""}),
        )?;
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":"complete","text":"y".repeat(2000),"at":"2026-01-01T00:00:00Z"}}))?;
        if index % 3 == 0 {
            store.ask_question(
                &id,
                json!({"questions":[{"question":"Choose a direction","options":["First","Second"]}]}),
            )?;
        }
    }
    // One renumbering for all 400 warp members: assign_warp renumbers every
    // thread on each call, which made this setup quadratic.
    store.arrange(Placement::Active)?;
    let started = std::time::Instant::now();
    let state = store.state(&staff, query(json!({})))?;
    let elapsed = started.elapsed();
    assert_eq!(state["threads"].as_array().unwrap().len(), 501);
    let bytes = serde_json::to_string(&state)?.len();
    assert!(
        bytes < 1 << 20,
        "{bytes} bytes for 501 threads in {elapsed:?}"
    );
    Ok(())
}
