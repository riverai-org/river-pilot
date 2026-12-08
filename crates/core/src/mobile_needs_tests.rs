use anyhow::{Context, Result};
use serde_json::json;

use crate::{mobile_needs, needs_human::DeclaredNeed, store::Store, store_tests::create};

fn decision(owner: &str, title: &str, context: &str) -> Result<DeclaredNeed> {
    Ok(serde_json::from_value(json!({
        "kind": "decision", "url": format!("thread:{owner}"), "title": title, "question": title,
        "blocked_on": "Choose an option", "context": context,
        "recommendation": "Ship", "priority": "p1", "options": ["Ship", "Wait"],
    }))?)
}

#[test]
fn a_phone_reads_a_decision_with_its_question_and_follows_its_dismissal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.declare_needs(
        &owner,
        Some("note"),
        &[decision(&owner, "Ship it?", &"c".repeat(20_000))?],
    )?;
    let listed = store.needs_human(None)?;
    let need = listed.first().context("the decision is listed")?;
    let question = need
        .question
        .as_ref()
        .context("a decision has a question")?["id"]
        .clone();

    let read = mobile_needs::read(&store)?;
    assert_eq!(read["total"], 1);
    let row = &read["needs"][0];
    assert_eq!(
        (
            &row["id"],
            &row["kind"],
            &row["declaredKind"],
            &row["threadId"]
        ),
        (
            &json!(need.id),
            &json!("decision"),
            &json!("decision"),
            &json!(owner)
        )
    );
    assert_eq!(
        row["questionId"], question,
        "the phone finds the question among its pending items"
    );
    assert!(
        row.get("question").is_none(),
        "the question item itself stays in the snapshot"
    );
    assert_eq!(
        (&row["recommendation"], &row["priority"], &row["blockedOn"]),
        (&json!("Ship"), &json!("p1"), &json!("Choose an option"))
    );
    assert_eq!(
        row["context"].as_str().map(str::len),
        Some(8000),
        "a long context is cut"
    );
    assert_eq!(row["dismissed"], false);
    assert_eq!(row["memory"], false);

    store.set_need_dismissed(&owner, &need.id, Some(&need.version), true)?;
    assert_eq!(mobile_needs::read(&store)?["needs"][0]["dismissed"], true);
    Ok(())
}

#[test]
fn a_phone_is_sent_only_the_needs_of_threads_this_host_owns() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = create(&mut store, root.path())?;
    let replica = create(&mut store, root.path())?;
    for id in [&owned, &replica] {
        store.declare_needs(id, Some("note"), &[decision(id, "Ship it?", "Ready.")?])?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','other-host') WHERE id=?1",
        [&replica],
    )?;
    let read = mobile_needs::read(&store)?;
    let threads: Vec<_> = read["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|need| need["threadId"].clone())
        .collect();
    assert_eq!(threads, [json!(owned)]);
    Ok(())
}

#[test]
fn a_long_list_keeps_what_still_waits_and_says_how_many_there_are() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let count = mobile_needs::ROW_LIMIT + 3;
    for index in 0..count {
        store.declare_needs(
            &owner,
            Some("note"),
            &[decision(&owner, &format!("Decision {index}?"), "Ready.")?],
        )?;
    }
    let read = mobile_needs::read(&store)?;
    assert_eq!(read["total"], count);
    assert_eq!(
        read["needs"].as_array().map(Vec::len),
        Some(mobile_needs::ROW_LIMIT)
    );

    // The user puts the oldest aside, as many as the phone is sent. The
    // three that still wait are newer than all of them, and are not the
    // ones the cut drops.
    let listed = store.listed_needs(None)?;
    for need in listed.iter().take(mobile_needs::ROW_LIMIT) {
        store.set_need_dismissed(&owner, &need.id, Some(&need.version), true)?;
    }
    let waiting: Vec<&str> = listed[mobile_needs::ROW_LIMIT..]
        .iter()
        .map(|need| need.id.as_str())
        .collect();
    let read = mobile_needs::read(&store)?;
    let rows = read["needs"].as_array().context("the rows")?;
    assert_eq!(read["total"], count);
    assert_eq!(rows.len(), mobile_needs::ROW_LIMIT);
    let first: Vec<&str> = rows
        .iter()
        .take(waiting.len())
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert_eq!(first, waiting, "open items lead the list");
    assert!(
        rows[waiting.len()..]
            .iter()
            .all(|row| row["dismissed"] == true)
    );
    Ok(())
}

#[test]
fn a_secret_the_cut_would_split_is_redacted_whole() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let secret = "sample-pass-1234";
    let credentials = format!("https://alice:{secret}@example.invalid/path");
    // Each text ends its cut just before the `@` the credential pattern needs.
    let before_at = credentials.find('@').context("the URL has credentials")?;
    let at_limit = |limit: usize| format!("{}{credentials}", "x".repeat(limit - before_at));
    let mut need = decision(&owner, &at_limit(500), &at_limit(8000))?;
    need.blocked_on = Some(at_limit(1000));
    // With no options, the recommendation is the thread's own words.
    need.options.clear();
    need.recommendation = Some(at_limit(1000));
    assert!(
        crate::redact::text(&at_limit(500)).is_some_and(|text| !text.contains(secret)),
        "the whole title is one the redactor recognizes"
    );
    store.declare_needs(&owner, Some("note"), &[need])?;
    let read = mobile_needs::read(&store)?;
    let row = &read["needs"][0];
    for field in ["title", "context", "blockedOn", "recommendation"] {
        let sent = row[field]
            .as_str()
            .with_context(|| format!("`{field}` is sent"))?;
        assert!(
            !sent.contains(secret),
            "`{field}` kept the secret its cut split: {sent}"
        );
    }
    assert!(!read.to_string().contains(secret));
    Ok(())
}

#[test]
fn mobile_needs_carries_and_redacts_multiple_recommendations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let secret = "sample-pass-9876";
    let credentials = format!("https://alice:{secret}@example.invalid/path");
    let mut need: DeclaredNeed = serde_json::from_value(json!({
        "kind": "decision",
        "url": format!("thread:{owner}"),
        "title": "File notes?",
        "question": "Which notes?",
        "blocked_on": "Choose notes",
        "context": "All three are ready.",
        "options": ["Note A", "Note B", "Note C"],
        "multiple": true,
        "recommendations": ["Note A", "Note B", "Note C"]
    }))?;
    store.declare_needs(&owner, Some("note"), &[need.clone()])?;
    let read = mobile_needs::read(&store)?;
    let row = &read["needs"][0];
    assert_eq!(row["recommendation"], json!("Note A"));
    assert_eq!(
        row["recommendations"],
        json!(["Note A", "Note B", "Note C"])
    );

    // Free-text multiple recommendations with secrets are redacted and clipped.
    need.options.clear();
    need.title = "Secret recs".into();
    need.question = Some("Secret recs?".into());
    need.recommendation = Some("Keep".into());
    need.recommendations = vec!["Keep".into(), credentials];
    store.declare_needs(&owner, Some("note2"), &[need])?;
    let read = mobile_needs::read(&store)?;
    assert!(!read.to_string().contains(secret));
    let secret_row = read["needs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["title"] == "Secret recs")
        .unwrap();
    assert_eq!(secret_row["recommendations"].as_array().unwrap().len(), 2);
    Ok(())
}
