use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    search::{Node, Request, Scope, Sort, fts, parse, run},
    store::Store,
    store_tests::create,
};

fn item(store: &mut Store, thread: &str, id: &str, body: Value) -> Result<()> {
    let mut body = body;
    body["id"] = json!(id);
    body["threadId"] = json!(thread);
    body["state"]
        .as_str()
        .is_none()
        .then(|| body["state"] = json!("complete"));
    store.event(&json!({"threadId":thread,"kind":"item","item":body}))?;
    Ok(())
}

fn search(store: &Store, query: &str) -> Result<Value> {
    run(
        store,
        &Request {
            query: query.to_owned(),
            context: 12,
            sort: Sort::Relevance,
            owned: false,
            limit: None,
            tool_output: None,
        },
    )
}

fn hit_ids(result: &Value) -> Vec<String> {
    let mut ids: Vec<String> = result["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["hits"].as_array().unwrap().clone())
        .map(|hit| hit["itemId"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn backfill(store: &mut Store) -> Result<()> {
    while !store.index_search_batch(2)? {}
    Ok(())
}

#[test]
fn parses_operators_and_quotes_terms_so_fts_syntax_cannot_be_injected() {
    let query = parse(r#"deploy "rolling update" -canary (granite OR cobalt) title:infra from:agent tool:bash warp:"Night shift" in:all"#).unwrap();
    assert_eq!(query.title, ["infra"]);
    assert_eq!(query.from, ["agent"]);
    assert_eq!(query.tools, ["bash"]);
    assert_eq!(query.warps, ["night shift"]);
    assert_eq!(query.scope, Scope::All);
    assert_eq!(
        fts(query.expr.as_ref().unwrap()).unwrap(),
        r#"(("deploy" AND "rolling update" AND ("granite" OR "cobalt")) NOT "canary")"#
    );
    let nested = parse("alpha -(beta -gamma)").unwrap();
    assert_eq!(
        fts(nested.expr.as_ref().unwrap()).unwrap(),
        r#"(("alpha") NOT (("beta") NOT "gamma"))"#
    );

    let typing = parse("hello wor").unwrap();
    assert_eq!(
        fts(typing.expr.as_ref().unwrap()).unwrap(),
        r#"("hello" AND "wor"*)"#
    );
    let injected = parse("NEAR b:c *x ^y text:z").unwrap();
    assert_eq!(
        fts(injected.expr.as_ref().unwrap()).unwrap(),
        r#"("NEAR" AND "b:c" AND "*x" AND "^y" AND "text:z"*)"#
    );
    let unclosed = parse(r#"a" OR NEAR(b c)"#).unwrap();
    assert_eq!(
        fts(unclosed.expr.as_ref().unwrap()).unwrap(),
        r#"("a" AND " OR NEAR(b c)")"#
    );

    let regex = parse("/err(or)?\\/x/ match-case:Foo").unwrap();
    assert_eq!(regex.regex, ["err(or)?/x"]);
    assert_eq!(regex.exact, ["Foo"]);
    assert!(matches!(regex.expr, Some(Node::Term { .. })));

    assert!(
        parse("-only")
            .map(|q| fts(q.expr.as_ref().unwrap()))
            .unwrap()
            .is_err()
    );
    assert!(parse("(a OR title:b)").is_err());
    // Filters narrow every match, so a top-level OR can't offer them as an
    // alternative; `in:` only picks where to look.
    for joined in [
        "foo OR /bar/",
        "title:alpha OR title:beta",
        "a OR match-case:B",
        "tool:bash OR from:peer",
    ] {
        assert!(parse(joined).is_err(), "{joined}");
    }
    assert!(parse("title:alpha (foo OR bar)").is_ok());
    assert!(parse("in:all foo OR bar").is_ok());
    assert!(parse("from:robots").is_err());
}

#[test]
fn indexes_finished_items_keeps_the_index_current_and_drops_deleted_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    item(
        &mut store,
        &thread,
        "u",
        json!({"kind":"user","text":"Please deploy the gateway"}),
    )?;
    item(
        &mut store,
        &thread,
        "r",
        json!({"kind":"reasoning","text":"Thinking about the gateway"}),
    )?;
    item(
        &mut store,
        &thread,
        "a",
        json!({"kind":"assistant","state":"running","text":"Deploying the gateway"}),
    )?;
    item(
        &mut store,
        &thread,
        "t",
        json!({"kind":"tool","text":"kubectl rollout",
        "tool":{"name":"bash","arguments":{"command":"kubectl rollout status gateway"},"output":"rollout finished secretword"}}),
    )?;
    backfill(&mut store)?;
    assert_eq!(
        hit_ids(&search(&store, "gateway")?),
        ["t", "u"],
        "reasoning and running agent text are not indexed"
    );

    item(
        &mut store,
        &thread,
        "a",
        json!({"kind":"assistant","text":"Deployed the gateway"}),
    )?;
    assert_eq!(hit_ids(&search(&store, "gateway")?), ["a", "t", "u"]);
    assert_eq!(hit_ids(&search(&store, "gateway from:user")?), ["u"]);
    assert_eq!(hit_ids(&search(&store, "rollout tool:bash")?), ["t"]);
    assert!(
        hit_ids(&search(&store, "secretword")?).is_empty(),
        "tool output is off by default"
    );

    let result = search(&store, "deployed")?;
    let snippet = result["groups"][0]["hits"][0]["snippet"].as_str().unwrap();
    assert!(snippet.contains("\u{1}Deployed\u{2}"), "{snippet}");
    assert_eq!(result["groups"][0]["threadId"], thread);

    store.patch(json!({"id":thread,"placement":"retired"}))?;
    assert!(
        hit_ids(&search(&store, "gateway")?).is_empty(),
        "retired threads need in:retired"
    );
    assert_eq!(hit_ids(&search(&store, "gateway in:retired")?).len(), 3);
    Ok(())
}

#[test]
fn backfill_indexes_existing_history_resumably_and_tool_output_follows_its_setting() -> Result<()> {
    let root = tempfile::tempdir()?;
    {
        let mut store = Store::open(root.path())?;
        let thread = create(&mut store, root.path())?;
        for index in 0..7 {
            item(
                &mut store,
                &thread,
                &format!("m{index}"),
                json!({"kind":"assistant","text":format!("History line {index}")}),
            )?;
        }
        item(
            &mut store,
            &thread,
            "t",
            json!({"kind":"tool","text":"cargo test",
            "tool":{"name":"bash","arguments":{"command":"cargo test"},"output":"thread panicked at overflow"}}),
        )?;
        // Simulate history from before the index existed.
        store.conn.execute_batch(
            "DELETE FROM item_search; DELETE FROM maintenance WHERE task='search_index';",
        )?;
        assert!(!store.index_search_batch(3)?);
    }
    let mut store = Store::open(root.path())?;
    backfill(&mut store)?;
    assert_eq!(hit_ids(&search(&store, "history")?).len(), 7);

    assert!(store.set_search_tool_output(true)?);
    assert!(!store.set_search_tool_output(true)?);
    backfill(&mut store)?;
    assert_eq!(hit_ids(&search(&store, "panicked")?), ["t"]);
    assert_eq!(hit_ids(&search(&store, "panicked in:output")?), ["t"]);
    assert!(hit_ids(&search(&store, "cargo in:output")?).is_empty());

    store.set_search_tool_output(false)?;
    backfill(&mut store)?;
    assert!(hit_ids(&search(&store, "panicked")?).is_empty());
    Ok(())
}

#[test]
fn matches_other_languages_case_regex_and_groups_by_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    item(
        &mut store,
        &first,
        "fr",
        json!({"kind":"user","text":"Le café est prêt"}),
    )?;
    item(
        &mut store,
        &first,
        "ja",
        json!({"kind":"assistant","text":"東京 の サーバー を 再起動 しました"}),
    )?;
    item(
        &mut store,
        &second,
        "case",
        json!({"kind":"assistant","text":"Run GPU checks, then gpu burn-in"}),
    )?;
    item(
        &mut store,
        &second,
        "err",
        json!({"kind":"assistant","text":"error code E1234 in shard 7"}),
    )?;
    item(
        &mut store,
        &second,
        "err2",
        json!({"kind":"assistant","text":"another error without a code"}),
    )?;
    backfill(&mut store)?;

    assert_eq!(hit_ids(&search(&store, "cafe")?), ["fr"]);
    assert_eq!(hit_ids(&search(&store, "東京")?), ["ja"]);
    assert_eq!(hit_ids(&search(&store, "match-case:GPU")?), ["case"]);
    assert!(hit_ids(&search(&store, "match-case:Gpu")?).is_empty());
    assert_eq!(hit_ids(&search(&store, "error /E\\d{4}/")?), ["err"]);
    let regex_only = search(&store, "/e\\d{4}/")?;
    assert_eq!(hit_ids(&regex_only), ["err"]);
    assert!(
        regex_only["groups"][0]["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("\u{1}E1234\u{2}")
    );
    assert!(search(&store, "/(/")?["error"].is_string());
    for hostile in [
        r#"a" OR NEAR(b"#,
        "NEAR(x y) ^z *",
        "text:x output:y",
        "\"\"",
        "(((",
        "-",
    ] {
        let result = search(&store, hostile)?;
        assert!(result["groups"].is_array(), "{hostile}: {result}");
    }

    for (id, text) in [
        ("abc", "alpha beta gamma"),
        ("ab", "alpha beta"),
        ("a", "alpha"),
    ] {
        item(
            &mut store,
            &first,
            id,
            json!({"kind":"assistant","text":text}),
        )?;
    }
    assert_eq!(
        hit_ids(&search(&store, "alpha -(beta -gamma) ")?),
        ["a", "abc"],
        "a grouped exclusion keeps its own exclusions"
    );

    let grouped = search(&store, "error OR cafe")?;
    let groups = grouped["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let counts: Vec<i64> = groups
        .iter()
        .map(|group| group["count"].as_i64().unwrap())
        .collect();
    assert_eq!(counts.iter().sum::<i64>(), 3);
    assert_eq!(grouped["totalHits"], 3);

    let titled = search(&store, "title:test")?;
    assert_eq!(
        titled["groups"].as_array().unwrap().len(),
        2,
        "a title-only query lists threads"
    );
    Ok(())
}

#[test]
fn message_filters_alone_list_only_the_matching_messages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let shell = create(&mut store, root.path())?;
    let chat = create(&mut store, root.path())?;
    item(
        &mut store,
        &shell,
        "bash",
        json!({"kind":"tool","tool":{"name":"bash","arguments":{"command":"ls"},"output":"README.md"}}),
    )?;
    item(
        &mut store,
        &shell,
        "read",
        json!({"kind":"tool","tool":{"name":"read_file","arguments":{"path":"README.md"}}}),
    )?;
    item(
        &mut store,
        &chat,
        "peer",
        json!({"kind":"user","from":shell,"text":"Status update"}),
    )?;
    item(
        &mut store,
        &chat,
        "user",
        json!({"kind":"user","text":"Thanks"}),
    )?;

    let bash = search(&store, "tool:bash")?;
    assert_eq!(hit_ids(&bash), ["bash"]);
    assert_eq!(bash["groups"].as_array().unwrap().len(), 1);
    assert_eq!(bash["groups"][0]["threadId"], shell);
    assert_eq!(hit_ids(&search(&store, "from:peer")?), ["peer"]);
    assert_eq!(hit_ids(&search(&store, "from:user in:all")?), ["user"]);

    assert!(hit_ids(&search(&store, "in:output")?).is_empty());
    store.set_search_tool_output(true)?;
    backfill(&mut store)?;
    assert_eq!(hit_ids(&search(&store, "in:output")?), ["bash"]);
    Ok(())
}

#[test]
fn case_and_regex_checks_are_not_starved_by_better_ranked_candidates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    // Short messages rank above the long one, and outnumber the hit limit.
    let tx = store.conn.transaction()?;
    for index in 0..6_000i64 {
        let body = json!({"id":format!("s{index}"),"threadId":thread,"kind":"assistant","state":"complete","text":"gpu"});
        tx.execute(
            "INSERT INTO items VALUES(?1,?2,?3,?4)",
            rusqlite::params![thread, format!("s{index}"), body.to_string(), index + 1],
        )?;
    }
    tx.commit()?;
    item(
        &mut store,
        &thread,
        "long",
        json!({"kind":"assistant","text":"After a long burn-in the GPU on node 7 reported error E4242 again"}),
    )?;

    assert_eq!(hit_ids(&search(&store, "match-case:GPU")?), ["long"]);
    assert_eq!(hit_ids(&search(&store, "gpu /e\\d{4}/")?), ["long"]);

    let broad = search(&store, "gpu")?;
    assert_eq!(broad["totalHits"], 5_000);
    assert!(
        broad["partial"].is_object(),
        "a capped result says it is incomplete"
    );
    Ok(())
}

#[test]
#[ignore = "performance check; run with --ignored --nocapture"]
fn word_and_phrase_queries_stay_fast_on_a_large_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let threads: Vec<String> = (0..20)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<_>>()?;
    let words = [
        "gateway", "rollout", "shard", "kernel", "deploy", "cache", "tensor", "replica", "token",
        "queue",
    ];
    let tx = store.conn.transaction()?;
    for index in 0..100_000usize {
        let text = (0..40)
            .map(|offset| words[(index * 7 + offset * 3) % words.len()])
            .collect::<Vec<_>>()
            .join(" ");
        let body = json!({"id":format!("p{index}"),"threadId":threads[index % 20],"kind":"assistant","state":"complete","text":format!("{text} item{index}")});
        tx.execute(
            "INSERT INTO items VALUES(?1,?2,?3,?4)",
            rusqlite::params![
                threads[index % 20],
                format!("p{index}"),
                body.to_string(),
                index as i64 + 1
            ],
        )?;
    }
    tx.commit()?;
    for query in [
        "item4242",
        "\"gateway rollout\" item77",
        "kernel item9999 -cache",
        "item5*",
        "title:test item123",
    ] {
        let mut samples: Vec<f64> = (0..20)
            .map(|_| {
                let started = std::time::Instant::now();
                search(&store, query).unwrap();
                started.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        samples.sort_by(f64::total_cmp);
        let p95 = samples[18];
        println!(
            "search_perf query={query:?} items=100000 p50_ms={:.1} p95_ms={p95:.1}",
            samples[10]
        );
        assert!(p95 < 50.0, "{query}: p95 {p95:.1} ms");
    }
    Ok(())
}

/// A hub asks each owner with `owned`: the owner answers for its own
/// threads, not the replicas it holds of others', so no hit comes back
/// twice or from a stale copy. `limit` bounds each group's hits, and each
/// group carries its best hit's rank for the hub to merge by.
#[test]
fn an_owned_search_answers_only_for_owned_threads_bounded_and_ranked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owned = create(&mut store, root.path())?;
    let mut row = serde_json::to_value(store.thread(&owned)?)?;
    let replica = uuid::Uuid::new_v4().to_string();
    row["id"] = json!(replica);
    row["host"] = json!("another-host");
    store.replica_receive(&row, true)?;
    for thread in [&owned, &replica] {
        for id in ["a", "b", "c"] {
            item(
                &mut store,
                thread,
                id,
                json!({"kind":"assistant","text":format!("the gateway answer {id}")}),
            )?;
        }
    }
    backfill(&mut store)?;

    let everything = search(&store, "gateway")?;
    assert_eq!(everything["groups"].as_array().unwrap().len(), 2);

    let answer = run(
        &store,
        &Request {
            query: "gateway".to_owned(),
            context: 12,
            sort: Sort::Relevance,
            owned: true,
            limit: Some(2),
            tool_output: None,
        },
    )?;
    let groups = answer["groups"].as_array().unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|group| group["threadId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [owned.as_str()],
        "only the owned thread: {answer}"
    );
    assert_eq!(groups[0]["count"], 3, "the count is every hit");
    assert_eq!(groups[0]["hits"].as_array().unwrap().len(), 2, "{answer}");
    assert!(groups[0]["rank"].is_f64(), "{answer}");
    Ok(())
}

fn ask(store: &Store, query: &str, tool_output: Option<bool>) -> Result<Value> {
    run(
        store,
        &Request {
            query: query.to_owned(),
            context: 12,
            sort: Sort::Relevance,
            owned: true,
            limit: None,
            tool_output,
        },
    )
}

/// A hub asks with its own tool-output setting. An owner leaves output out
/// when asked to, and says in `toolOutput` whether it searched output, so a
/// hub knows when an owner that does not index output answered only part.
#[test]
fn a_search_says_whether_it_searched_tool_output_and_leaves_it_out_when_asked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    item(
        &mut store,
        &thread,
        "t",
        json!({"kind":"tool","text":"cargo test",
        "tool":{"name":"bash","arguments":{"command":"cargo test"},"output":"thread panicked at overflow"}}),
    )?;
    store.set_search_tool_output(true)?;
    backfill(&mut store)?;
    let with = ask(&store, "panicked", None)?;
    assert_eq!(hit_ids(&with), ["t"]);
    assert_eq!(with["toolOutput"], true);
    for query in ["panicked", "panicked in:output"] {
        let without = ask(&store, query, Some(false))?;
        assert!(hit_ids(&without).is_empty(), "{query}: {without}");
        assert_eq!(without["toolOutput"], false, "{query}");
    }

    store.set_search_tool_output(false)?;
    backfill(&mut store)?;
    assert_eq!(ask(&store, "panicked", Some(true))?["toolOutput"], false);
    Ok(())
}
