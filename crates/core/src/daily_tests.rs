use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    daily::{DailyOp, MAX_STEPS, run},
    model::Workspace,
    store::Store,
    store_tests::create,
};

const DAY1: &str = "2026-10-15";
const DAY2: &str = "2026-10-16";
const DAY3: &str = "2026-10-17";

fn op(value: Value) -> DailyOp {
    serde_json::from_value(value).expect("valid daily op")
}

fn apply(store: &mut Store, today: &str, actor: Option<&str>, value: Value) -> Result<Value> {
    store.apply_daily(today, actor, op(value))
}

/// The user types a block, as the Daily view does.
fn typed(store: &mut Store, date: &str, text: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let last = blocks(store, date)?
        .iter()
        .rfind(|block| block["parent"].is_null())
        .map(|block| block["id"].clone());
    apply(
        store,
        date,
        None,
        json!({"op":"insert","date":date,"id":id,"after":last,"text":text}),
    )?;
    Ok(id)
}

fn blocks(store: &mut Store, date: &str) -> Result<Vec<Value>> {
    Ok(
        apply(store, date, None, json!({"op":"read","date":date}))?["blocks"]
            .as_array()
            .unwrap()
            .clone(),
    )
}

fn texts(store: &mut Store, today: &str, date: &str) -> Result<Vec<String>> {
    Ok(
        apply(store, today, None, json!({"op":"read","date":date}))?["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["text"].as_str().unwrap().to_owned())
            .collect(),
    )
}

#[test]
fn edits_need_the_current_revision_and_agent_checks_do_not_overwrite_typing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let agent = create(&mut store, root.path())?;
    let block = typed(&mut store, DAY1, "run checkpoint diff")?;
    let edited = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"edit","block":block,"revision":1,"text":"run checkpoint diff for RLM"}),
    )?;
    assert_eq!(edited["revision"], 2);
    let stale = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"edit","block":block,"revision":1,"text":"older draft"}),
    );
    assert!(stale.unwrap_err().to_string().contains("revision 2"));

    let checked = apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"check","block":block,"checked":true}),
    )?;
    assert_eq!(checked["checked"], true);
    assert_eq!(
        checked["revision"], 2,
        "a check leaves the text revision alone"
    );
    assert_eq!(checked["unread"], true);
    let typed_on = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"edit","block":block,"revision":2,"text":"run checkpoint diff for RLM run"}),
    )?;
    assert_eq!(
        typed_on["checked"], true,
        "the agent's check survives the user's edit"
    );
    assert_eq!(typed_on["text"], "run checkpoint diff for RLM run");
    assert_ne!(typed_on["unread"], true, "the user's edit marks it seen");
    Ok(())
}

#[test]
fn agents_never_rewrite_or_delete_what_others_wrote() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let agent = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let user = typed(&mut store, DAY1, "Continue group size scaling study")?;
    for change in [
        json!({"op":"edit","block":user,"revision":1,"text":"rewritten"}),
        json!({"op":"delete","block":user}),
    ] {
        let error = apply(&mut store, DAY1, Some(&agent), change).unwrap_err();
        assert!(error.to_string().contains("user wrote"), "{error}");
    }
    let added = apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"add","under":user,"items":["Run size 64"]}),
    )?;
    let step = added["added"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(added["added"][0]["author"], agent);
    assert_eq!(added["added"][0]["parent"], user);
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&other),
            json!({"op":"edit","block":step,"revision":1,"text":"Run size 128"}),
        )
        .unwrap_err()
        .to_string()
        .contains("Another thread")
    );
    apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"edit","block":step,"revision":1,"text":"Run size 128"}),
    )?;
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"insert","date":DAY1,"id":Uuid::new_v4().to_string(),"under":step,"text":"mine"}),
    )?;
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&agent),
            json!({"op":"delete","block":step})
        )
        .is_err(),
        "an agent cannot delete a block holding the user's items"
    );
    for ui_only in [
        json!({"op":"insert","date":DAY1,"id":Uuid::new_v4().to_string()}),
        json!({"op":"move","block":step}),
        json!({"op":"seen","block":step}),
    ] {
        assert!(apply(&mut store, DAY1, Some(&agent), ui_only).is_err());
    }
    let page = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"create_page","block":user,"title":"Scaling notes"}),
    )?;
    let page = page["id"].as_str().unwrap();
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&agent),
            json!({"op":"update_page","page":page,"revision":1,"body":"replaced"}),
        )
        .is_err()
    );
    apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"result","page":page,"text":"Size 64 converges"}),
    )?;
    apply(&mut store, DAY1, None, json!({"op":"delete","block":user}))?;
    assert!(
        texts(&mut store, DAY1, DAY1)?.is_empty(),
        "the user deletes any subtree"
    );
    Ok(())
}

#[test]
fn agent_checklists_follow_ste_limits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let agent = create(&mut store, root.path())?;
    let item = typed(&mut store, DAY1, "reward penalty for incorrect tool calls")?;
    let steps = |count: usize| -> Vec<String> {
        (1..=count)
            .map(|n| format!("Measure penalty weight {n}"))
            .collect()
    };
    let checklist = |store: &mut Store, items: Vec<String>| {
        apply(
            store,
            DAY1,
            Some(&agent),
            json!({"op":"add","under":item,"items":items}),
        )
    };
    let error = checklist(&mut store, steps(MAX_STEPS + 1)).unwrap_err();
    assert!(error.to_string().contains("at most 7"), "{error}");
    let long = vec!["word ".repeat(21)];
    let error = checklist(&mut store, long).unwrap_err();
    assert!(error.to_string().contains("21 words"), "{error}");
    checklist(&mut store, steps(5))?;
    assert!(
        checklist(&mut store, steps(3)).is_err(),
        "the limit counts items already under the block"
    );
    checklist(&mut store, steps(2))?;
    let step = blocks(&mut store, DAY1)?
        .into_iter()
        .find(|block| block["parent"] == item)
        .unwrap();
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&agent),
            json!({"op":"edit","block":step["id"],"revision":1,"text":"word ".repeat(21)}),
        )
        .is_err(),
        "an edited step keeps the word limit"
    );
    for n in 0..10 {
        apply(
            &mut store,
            DAY1,
            None,
            json!({"op":"insert","date":DAY1,"id":Uuid::new_v4().to_string(),"under":item,"text":format!("user note {n} {}", "long ".repeat(25))}),
        )?;
    }
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&agent),
            json!({"op":"add","items":["A top-level note may be longer than a checklist step: ".to_owned() + &"word ".repeat(25)]}),
        )
        .is_ok(),
        "top-level items are not checklist steps"
    );
    Ok(())
}

#[test]
fn unchecked_items_carry_over_to_a_new_day_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let open = typed(&mut store, DAY1, "Continue group size scaling study")?;
    let done = typed(&mut store, DAY1, "run checkpoint diff")?;
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"check","block":done,"checked":true}),
    )?;
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"add","under":open,"items":["size 64"]}),
    )?;
    let page = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"create_page","block":open,"title":"Scaling"}),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Looking ahead at an empty future day carries nothing into it.
    assert!(texts(&mut store, DAY1, DAY2)?.is_empty());

    let today = texts(&mut store, DAY2, DAY2)?;
    assert_eq!(today, ["Continue group size scaling study", "size 64"]);
    assert_eq!(
        texts(&mut store, DAY2, DAY2)?,
        today,
        "opening the day again adds no duplicates"
    );
    let day2 = blocks(&mut store, DAY2)?;
    assert_eq!(day2[0]["carriedFrom"], json!({"date":DAY1,"block":open}));
    assert_eq!(day2[1]["parent"], day2[0]["id"]);
    assert_eq!(day2[0]["page"], page, "the copy opens the same subpage");
    let original = blocks(&mut store, DAY1)?
        .into_iter()
        .find(|block| block["id"] == open)
        .unwrap();
    assert_eq!(
        original["carriedTo"], DAY2,
        "the original stays, marked carried"
    );
    let subpage = apply(&mut store, DAY2, None, json!({"op":"read","page":page}))?;
    assert_eq!(
        subpage["block"]["date"], DAY2,
        "the subpage follows the copy"
    );

    apply(
        &mut store,
        DAY2,
        None,
        json!({"op":"add","date":DAY3,"items":["planned ahead"]}),
    )?;
    let day3 = texts(&mut store, DAY3, DAY3)?;
    assert_eq!(
        day3,
        [
            "planned ahead",
            "Continue group size scaling study",
            "size 64"
        ],
        "a day written ahead still receives carried items when it becomes today"
    );
    assert_eq!(
        texts(&mut store, DAY3, DAY3)?.len(),
        3,
        "an item carries once, from the latest earlier day"
    );
    Ok(())
}

#[test]
fn subpages_collect_results_and_stored_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    fs_err::write(workspace.path().join("loss.png"), b"png!")?;
    let mut store = Store::open(root.path())?;
    let agent = create(&mut store, workspace.path())?;
    let remote = Uuid::new_v4().to_string();
    store.create(
        &remote,
        "Remote",
        Workspace {
            cwd: "/srv/work".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let item = typed(&mut store, DAY1, "run checkpoint diff")?;
    let page = apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"create_page","block":item,"title":"Checkpoint diff","body":"## Setup"}),
    )?;
    let page = page["id"].as_str().unwrap().to_owned();
    assert!(
        apply(
            &mut store,
            DAY1,
            Some(&agent),
            json!({"op":"create_page","block":item,"title":"Again"}),
        )
        .is_err(),
        "a block opens one subpage"
    );

    let files = root.path().join("daily");
    let store = crate::store_lock::StoreLock::new(store)?;
    let attach =
        |actor: &str, value: Value| run(&store, &files, true, DAY1, Some(actor), op(value));
    let chart = attach(&agent, json!({"op":"attach","page":page,"path":"loss.png"}))?;
    assert_eq!(chart["kind"], "image");
    assert_eq!(chart["pages"], json!([page]));
    let copy = chart["path"].as_str().unwrap().to_owned();
    assert_eq!(fs_err::read(&copy)?, b"png!", "Daily keeps its own copy");
    let report = attach(
        &remote,
        json!({"op":"attach","page":page,"content":"<h1>Diff</h1>","name":"diff.html"}),
    )?;
    assert_eq!(report["kind"], "html");
    assert_eq!(
        crate::daily::file_text(&store, report["id"].as_str().unwrap())?,
        "<h1>Diff</h1>"
    );
    assert!(
        attach(
            &agent,
            json!({"op":"attach","page":page,"url":"file:///etc/passwd"})
        )
        .is_err()
    );
    assert!(
        attach(
            &agent,
            json!({"op":"attach","page":"missing","content":"x","name":"x.txt"})
        )
        .is_err()
    );
    let large = workspace.path().join("large.bin");
    fs_err::File::create(&large)?.set_len(20 * 1024 * 1024 + 1)?;
    assert!(
        attach(
            &agent,
            json!({"op":"attach","page":page,"path":"large.bin"})
        )
        .is_err()
    );

    let mut store = store.into_inner();
    let result = apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"result","page":page,"text":"KL 0.02","files":[chart["id"]]}),
    )?;
    assert_eq!(result["results"][0]["author"], agent);
    assert_eq!(result["unread"], true);
    let view = apply(&mut store, DAY1, None, json!({"op":"read","page":page}))?;
    assert_eq!(view["files"].as_array().unwrap().len(), 2);
    assert_eq!(view["block"]["text"], "run checkpoint diff");
    let day = apply(&mut store, DAY1, None, json!({"op":"read"}))?;
    assert_eq!(day["pages"][0]["title"], "Checkpoint diff");

    apply(&mut store, DAY1, None, json!({"op":"delete","block":item}))?;
    assert!(
        apply(&mut store, DAY1, None, json!({"op":"read","page":page})).is_err(),
        "deleting the only block that opens a subpage deletes it"
    );
    assert!(
        !std::path::Path::new(&copy).exists(),
        "with its stored files"
    );
    Ok(())
}

#[test]
fn daily_off_rejects_every_operation_and_hides_the_tool() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    let store = crate::store_lock::StoreLock::new(store)?;
    let files = root.path().join("daily");
    for value in [
        json!({"op":"read"}),
        json!({"op":"add","items":["x"]}),
        json!({"op":"attach","page":"p","content":"x","name":"x.txt"}),
    ] {
        let error = run(&store, &files, false, DAY1, Some(&thread), op(value)).unwrap_err();
        assert!(error.to_string().contains("Daily is off"), "{error}");
    }
    let names = |daily: bool| -> Vec<String> {
        crate::tools::specs(
            false,
            daily,
            crate::memory::Participation::NONE,
            false,
            false,
        )
        .into_iter()
        .map(|spec| spec.name)
        .collect()
    };
    assert!(!names(false).iter().any(|name| name == "daily"));
    assert!(names(true).iter().any(|name| name == "daily"));
    let daily = crate::tools::specs(
        false,
        true,
        crate::memory::Participation::NONE,
        false,
        false,
    )
    .into_iter()
    .find(|spec| spec.name == "daily")
    .unwrap();
    let ops = daily.parameters["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .clone();
    assert!(ops.contains(&json!("add")) && ops.contains(&json!("attach")));
    for view_only in ["insert", "move", "seen"] {
        assert!(
            !ops.contains(&json!(view_only)),
            "{view_only} is for the Daily view"
        );
    }
    assert!(daily.parameters["properties"].get("after").is_none());
    Ok(())
}

#[test]
fn threads_outside_warps_write_and_find_their_moments() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    assert!(store.thread(&thread)?.warp.is_none());
    let files = root.path().join("daily");
    let item = typed(&mut store, DAY1, "Continue group size scaling study")?;
    let store = crate::store_lock::StoreLock::new(store)?;
    let added = run(
        &store,
        &files,
        true,
        DAY1,
        Some(&thread),
        op(json!({"op":"add","items":["Working on size 64"]})),
    )?;
    assert_eq!(added["added"][0]["author"], thread);
    let mut store = store.into_inner();
    let read = apply(&mut store, DAY1, Some(&thread), json!({"op":"read"}))?;
    assert_eq!(
        read["you"], thread,
        "an agent learns which blocks are its own"
    );
    assert_eq!(read["unread"], 1);
    let page = apply(
        &mut store,
        DAY1,
        Some(&thread),
        json!({"op":"create_page","block":item,"title":"Scaling"}),
    )?;
    let moments = store.daily_moments(&thread)?;
    let kinds: Vec<&str> = moments.iter().map(|moment| moment.kind).collect();
    assert_eq!(kinds, ["block", "page"]);
    assert!(
        moments
            .iter()
            .all(|moment| moment.unread && moment.date == DAY1)
    );
    let other = create(&mut store, root.path())?;
    assert!(
        store.daily_moments(&other)?.is_empty(),
        "another thread has no pointers"
    );
    let block = moments[0].id.clone();
    apply(&mut store, DAY1, None, json!({"op":"seen","block":block}))?;
    let seen = apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"seen","page":page["id"]}),
    )?;
    assert_eq!(seen["unread"], 0);
    assert_eq!(
        apply(&mut store, DAY1, None, json!({"op":"read"}))?["unreadDates"],
        json!([])
    );
    Ok(())
}

#[test]
fn the_view_indents_outdents_and_inserts_between_blocks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = typed(&mut store, DAY1, "first")?;
    let second = typed(&mut store, DAY1, "second")?;
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"move","block":second,"under":first}),
    )?;
    assert_eq!(blocks(&mut store, DAY1)?[1]["parent"], first);
    assert!(
        apply(
            &mut store,
            DAY1,
            None,
            json!({"op":"move","block":first,"under":second}),
        )
        .is_err(),
        "a block cannot nest under its own child"
    );
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"move","block":second,"after":first}),
    )?;
    assert!(blocks(&mut store, DAY1)?[1]["parent"].is_null());
    // Typing many lines between the same two blocks keeps their order.
    let mut after = first.clone();
    for n in 0..80 {
        let id = Uuid::new_v4().to_string();
        apply(
            &mut store,
            DAY1,
            None,
            json!({"op":"insert","date":DAY1,"id":id,"after":after,"text":format!("line {n}")}),
        )?;
        after = id;
    }
    let order = texts(&mut store, DAY1, DAY1)?;
    assert_eq!(order.first().unwrap(), "first");
    assert_eq!(order.last().unwrap(), "second");
    assert_eq!(
        order[1..81],
        (0..80).map(|n| format!("line {n}")).collect::<Vec<_>>()
    );
    assert!(
        apply(
            &mut store,
            DAY1,
            None,
            json!({"op":"insert","date":DAY1,"id":first,"text":"duplicate"}),
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn an_agent_deletes_a_subpage_only_when_it_wrote_all_of_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let agent = create(&mut store, root.path())?;
    let item = |store: &mut Store| -> Result<(String, String)> {
        let added = apply(
            store,
            DAY1,
            Some(&agent),
            json!({"op":"add","items":["Run size 64"]}),
        )?;
        let block = added["added"][0]["id"].as_str().unwrap().to_owned();
        let page = apply(
            store,
            DAY1,
            Some(&agent),
            json!({"op":"create_page","block":block,"title":"Size 64"}),
        )?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        Ok((block, page))
    };
    let delete = |store: &mut Store, block: &str| {
        apply(
            store,
            DAY1,
            Some(&agent),
            json!({"op":"delete","block":block}),
        )
    };

    let (mine, page) = item(&mut store)?;
    apply(
        &mut store,
        DAY1,
        Some(&agent),
        json!({"op":"result","page":page,"text":"Loss 1.9"}),
    )?;
    delete(&mut store, &mine)?;
    assert!(apply(&mut store, DAY1, None, json!({"op":"read","page":page})).is_err());

    let (shared, page) = item(&mut store)?;
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"result","page":page,"text":"Looks right"}),
    )?;
    let refused = delete(&mut store, &shared).unwrap_err().to_string();
    assert!(refused.contains("subpage"), "{refused}");
    let kept = apply(&mut store, DAY1, None, json!({"op":"read","page":page}))?;
    assert_eq!(
        kept["page"]["results"][0]["text"], "Looks right",
        "the user's result stays"
    );
    apply(
        &mut store,
        DAY1,
        None,
        json!({"op":"delete","block":shared}),
    )?;
    Ok(())
}

#[test]
fn agent_daily_attach_rejects_sensitive_credential_and_river_pilot_paths() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    fs_err::create_dir_all(home.join(".ssh"))?;
    fs_err::create_dir_all(home.join(".config/river-pilot"))?;
    let key = home.join(".ssh/id_rsa");
    let cfg = home.join(".config/river-pilot/config.toml");
    let ok = repo.join("chart.png");
    let link = repo.join("key-link.txt");
    fs_err::write(&key, "PRIVATE KEY")?;
    fs_err::write(&cfg, "secret")?;
    fs_err::write(&ok, "png")?;
    std::os::unix::fs::symlink(&key, &link)?;

    let protected = river_pilot_harness::policy::ProtectedDirs::from_lookup(|k| {
        (k == "HOME").then(|| home.as_os_str().to_os_string())
    });

    for bad in [
        key.to_string_lossy().into_owned(),
        format!(" {}", key.display()),
        cfg.to_string_lossy().into_owned(),
        "key-link.txt".to_owned(),
    ] {
        let req = op(json!({"op": "attach", "page": "p", "path": bad}));
        let err = crate::daily::source_with(&req, Some(&repo), &protected)
            .err()
            .expect("sensitive attach must fail for agent");
        assert!(
            format!("{err:#}")
                .contains("cannot read from River Pilot's config/data/state or credential"),
            "{bad}: {err:#}"
        );
    }

    // Normal in-workspace file succeeds for an agent.
    let good = op(json!({"op": "attach", "page": "p", "path": "chart.png"}));
    assert!(crate::daily::source_with(&good, Some(&repo), &protected).is_ok());

    // Direct user/UI attach (cwd = None) stays unaffected.
    let ui = op(json!({"op": "attach", "page": "p", "path": ok}));
    assert!(crate::daily::source_with(&ui, None, &protected).is_ok());
    Ok(())
}
