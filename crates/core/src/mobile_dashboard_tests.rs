use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use crate::{
    mobile_dashboard::{self, Args},
    model::Workspace,
    store::Store,
};

fn thread(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Dashboard thread",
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

#[test]
fn dashboard_advertises_support_and_keeps_visible_open_prs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = thread(&mut store)?;
    let replica = thread(&mut store)?;
    let deleted = thread(&mut store)?;
    for (number, id) in [&owned, &replica, &deleted].into_iter().enumerate() {
        let url = format!("https://github.com/acme/app/pull/{}", number + 1);
        store.save_pr(
            id,
            json!({"id":url,"url":url,"state":"OPEN","title":"Fix","number":number + 1}),
        )?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','other-host') WHERE id=?1",
        [&replica],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [&deleted],
    )?;
    store.save_pr(&owned, json!({"id":"closed","url":"https://github.com/acme/app/pull/4","state":"CLOSED","title":"Closed"}))?;
    let snapshot = crate::remote_control::snapshot(&store)?;
    assert_eq!(snapshot["capabilities"]["dashboard"], true);
    let data = mobile_dashboard::read(&store, Args::default())?;
    assert_eq!(data["prs"].as_array().unwrap().len(), 2);
    assert!(
        data["prs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pr| pr["threadId"] != deleted)
    );
    assert!(
        data["prs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pr| pr["threadId"] == replica && pr["threadHost"] == "other-host")
    );
    assert!(
        data["history"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["threadId"] == owned
                || (event["threadId"] == replica && event["kind"] == "pr_open"))
    );
    Ok(())
}

#[test]
fn dashboard_keeps_a_local_workers_pr_and_history_under_its_remote_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = thread(&mut store)?;
    let worker = thread(&mut store)?;
    let warp = store.create_warp("Dashboard")?;
    for id in [&parent, &worker] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.delegate(&worker, &parent)?;
    let parent_host = Uuid::new_v4().to_string();
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host',?2) WHERE id=?1",
        [&parent, &parent_host],
    )?;
    let url = "https://github.com/acme/app/pull/7";
    let saved = store.save_pr(
        &worker,
        json!({"id":url,"url":url,"title":"Worker change","state":"OPEN"}),
    )?;
    assert_eq!(saved["threadId"], parent);
    assert_eq!(saved["via"], worker);
    let dashboard = mobile_dashboard::read(&store, Args::default())?;
    assert_eq!(dashboard["totalPRs"], 1);
    assert_eq!(dashboard["prs"][0]["threadId"], parent);
    assert_eq!(dashboard["prs"][0]["threadHost"], parent_host);
    let event = dashboard["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "pr_open")
        .unwrap();
    assert_eq!(event["threadId"], parent);
    assert_eq!(event["threadHost"], parent_host);
    Ok(())
}

#[test]
fn dashboard_caps_rows_bytes_and_redacts_content_without_changing_records() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = thread(&mut store)?;
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    for number in 1..=120 {
        let url = format!("https://github.com/acme/app/pull/{number}");
        store.save_pr(&owned, json!({"id":url,"url":url,"state":"OPEN","title":format!("{secret} {}", "界".repeat(2000)),"number":number}))?;
        store.journal(
            &owned,
            "replied",
            &"x".repeat(10000),
            json!({"itemId":format!("reply-{number}")}),
        )?;
    }
    let data = mobile_dashboard::read(&store, Args::default())?;
    assert_eq!(data["totalPRs"], 120);
    assert!(data["prs"].as_array().unwrap().len() <= mobile_dashboard::ROW_LIMIT);
    assert!(data["history"].as_array().unwrap().len() <= mobile_dashboard::ROW_LIMIT);
    let encoded = serde_json::to_vec(&data)?;
    assert!(encoded.len() <= mobile_dashboard::BYTE_LIMIT);
    assert!(!String::from_utf8(encoded)?.contains(secret));
    let stored: String = store
        .conn
        .query_row("SELECT body FROM prs LIMIT 1", [], |row| row.get(0))?;
    assert!(stored.contains(secret));
    assert!(data["moreHistory"].as_bool().unwrap());
    Ok(())
}

#[test]
fn dashboard_redacts_credentials_that_cross_a_display_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = thread(&mut store)?;
    let secret = "https://u:abcdefghij@example.com";
    let url = "https://github.com/acme/app/pull/1";
    store.save_pr(
        &owned,
        json!({"id":url,"url":url,"state":"OPEN","title":format!("{}{secret}", "x".repeat(480))}),
    )?;
    store.journal(
        &owned,
        "replied",
        &format!("{}{secret}", "x".repeat(968)),
        json!({"itemId":"reply"}),
    )?;
    let data = mobile_dashboard::read(&store, Args::default())?;
    assert!(!data.to_string().contains("abcdefghij"));
    Ok(())
}

#[test]
fn dashboard_filters_deleted_and_replica_history_before_limiting_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let visible = thread(&mut store)?;
    store.journal(
        &visible,
        "replied",
        "Visible older activity",
        json!({"itemId":"reply"}),
    )?;
    store.conn.execute(
        "UPDATE journal SET at='2026-11-13T00:00:00.000Z' WHERE thread_id=?1",
        [&visible],
    )?;
    let deleted = thread(&mut store)?;
    let replica = thread(&mut store)?;
    for id in [&deleted, &replica] {
        for number in 0..110 {
            store.journal(
                id,
                "replied",
                "Hidden activity",
                json!({"itemId":format!("{id}-{number}")}),
            )?;
        }
        store.conn.execute(
            "UPDATE journal SET at='2026-11-13T00:01:00.000Z' WHERE thread_id=?1",
            [id],
        )?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [&deleted],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&replica],
    )?;
    let data = mobile_dashboard::read(&store, Args::default())?;
    let history = data["history"].as_array().unwrap();
    assert!(
        history
            .iter()
            .any(|entry| entry["threadId"] == visible && entry["kind"] == "reply")
    );
    assert!(history.iter().all(|entry| entry["threadId"] == visible));
    Ok(())
}

#[test]
fn dashboard_does_not_expose_deleted_history_while_purge_is_pending() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let removed = thread(&mut store)?;
    store.journal(
        &removed,
        "replied",
        "Private history",
        json!({"itemId":"reply"}),
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [&removed],
    )?;
    let data = mobile_dashboard::read(&store, Args::default())?;
    assert!(data["history"].as_array().unwrap().is_empty());
    Ok(())
}

fn insert_pr(store: &Store, thread: &str, number: u32, state: &str, checked: &str) -> Result<()> {
    let url = format!("https://github.com/acme/app/pull/{number}");
    let body = json!({"id":url,"url":url,"number":number,"title":"PR","state":state,"threadId":thread,"lastCheckedAt":checked});
    store.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3)",
        rusqlite::params![url, thread, body.to_string()],
    )?;
    Ok(())
}

fn asking(numbers: impl IntoIterator<Item = u32>) -> Args {
    Args {
        open: numbers
            .into_iter()
            .map(|number| format!("https://github.com/acme/app/pull/{number}"))
            .collect(),
    }
}

#[test]
fn dashboard_settles_every_asked_pr_that_left_the_open_state_however_old() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = thread(&mut store)?;
    let deleted = thread(&mut store)?;
    let now = chrono::Utc::now();
    let aged = |days: i64| (now - chrono::TimeDelta::days(days)).to_rfc3339();
    insert_pr(&store, &owned, 1, "MERGED", &aged(90))?;
    insert_pr(&store, &deleted, 2, "CLOSED", &aged(60))?;
    insert_pr(&store, &owned, 3, "OPEN", &aged(1))?;
    for number in 100..250 {
        insert_pr(&store, &owned, number, "MERGED", &aged(0))?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [&deleted],
    )?;
    let data = mobile_dashboard::read(&store, asking([1, 2, 3, 4, 1]))?;
    let mut settled = data["settled"].as_array().unwrap().clone();
    settled.sort_by_key(|done| done[0].as_str().unwrap_or_default().to_owned());
    assert_eq!(
        settled,
        vec![
            json!(["https://github.com/acme/app/pull/1", aged(90)]),
            json!(["https://github.com/acme/app/pull/2", aged(60)]),
        ],
        "an old terminal row settles its URL past 150 newer unrelated merges; an open row and an unknown URL do not"
    );
    assert_eq!(
        mobile_dashboard::read(&store, Args::default())?["settled"],
        json!([]),
        "a phone that asks about nothing learns nothing"
    );
    Ok(())
}

#[test]
fn dashboard_settles_every_asked_url_within_its_bounds_or_fails_loudly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = thread(&mut store)?;
    let checked = chrono::Utc::now().to_rfc3339();
    for number in 1..=1001 {
        insert_pr(&store, &owned, number, "CLOSED", &checked)?;
    }
    for number in 2000..2120 {
        let url = format!("https://github.com/acme/app/pull/{number}");
        store.save_pr(
            &owned,
            json!({"id":url,"url":url,"state":"OPEN","title":"界".repeat(2000),"number":number}),
        )?;
    }
    let data = mobile_dashboard::read(&store, asking(1..=1000))?;
    assert_eq!(
        data["settled"].as_array().unwrap().len(),
        mobile_dashboard::OPEN_LIMIT,
        "history and PR rows give way so every asked settlement fits"
    );
    assert_eq!(data["truncated"], true);
    assert!(serde_json::to_vec(&data)?.len() <= mobile_dashboard::BYTE_LIMIT);
    let error = mobile_dashboard::read(&store, asking(1..=1001)).expect_err(
        "a call asking more URLs than one answer settles fails instead of skipping some",
    );
    assert!(format!("{error:#}").contains("1001"), "{error:#}");

    let long = |number: u32| {
        format!(
            "https://github.com/acme/app/pull/{number}{}",
            "/commits".repeat(40)
        )
    };
    let mut long_urls = Vec::new();
    for number in 3000..3000 + mobile_dashboard::OPEN_LIMIT as u32 {
        let url = long(number);
        let body =
            json!({"id":url,"url":url,"state":"MERGED","threadId":owned,"lastCheckedAt":checked});
        store.conn.execute(
            "INSERT INTO prs VALUES(?1,?2,?3)",
            rusqlite::params![url, owned, body.to_string()],
        )?;
        long_urls.push(url);
    }
    let error = mobile_dashboard::read(&store, Args { open: long_urls })
        .expect_err("settlements that cannot fit fail instead of answering a partial list");
    assert!(
        format!("{error:#}").contains(&mobile_dashboard::BYTE_LIMIT.to_string()),
        "{error:#}"
    );
    Ok(())
}
