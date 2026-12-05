use serde_json::{Value, json};

use crate::reply_delta::reply;

const ROWS: &[(&str, &str)] = &[("rows", "id")];

fn index(rows: Value, title: &str) -> Value {
    json!({"rows": rows, "title": title, "localTime": "12:00"})
}

fn token(reply: &Value) -> String {
    reply["token"].as_str().unwrap().to_owned()
}

#[test]
fn a_client_without_a_token_gets_the_whole_reply_and_a_token() {
    let first = reply(
        index(json!([{"id": 1, "x": "a"}]), "t-whole"),
        None,
        ROWS,
        &["localTime"],
    );
    assert_eq!(first["rows"], json!([{"id": 1, "x": "a"}]));
    assert_eq!(first["title"], "t-whole");
    assert!(first.get("delta").is_none());
    assert!(!token(&first).is_empty());
    let unknown = reply(
        index(json!([{"id": 1, "x": "a"}]), "t-whole"),
        Some("not-a-token"),
        ROWS,
        &["localTime"],
    );
    assert_eq!(
        unknown["rows"], first["rows"],
        "an unknown token gets the whole reply"
    );
}

#[test]
fn an_unchanged_reply_is_a_few_bytes() {
    let rows = json!([{"id": 1, "x": "a"}, {"id": 2, "x": "b"}]);
    let first = reply(index(rows.clone(), "t-same"), None, ROWS, &["localTime"]);
    let again = reply(
        index(rows, "t-same"),
        Some(&token(&first)),
        ROWS,
        &["localTime"],
    );
    assert_eq!(again["delta"], true);
    assert_eq!(again["token"], first["token"]);
    assert_eq!(again["changes"], json!({"localTime": {"value": "12:00"}}));
}

#[test]
fn only_changed_rows_and_sections_travel() {
    let first = reply(
        index(json!([{"id": 1, "x": "a"}, {"id": 2, "x": "b"}]), "t-rows"),
        None,
        ROWS,
        &["localTime"],
    );
    let edited = reply(
        index(json!([{"id": 1, "x": "a"}, {"id": 2, "x": "c"}]), "t-rows"),
        Some(&token(&first)),
        ROWS,
        &["localTime"],
    );
    assert_eq!(
        edited["changes"]["rows"],
        json!({"key": "id", "rows": [{"id": 2, "x": "c"}]}),
        "an edited row travels alone, without the order"
    );
    assert!(edited["changes"].get("title").is_none());

    let added = reply(
        index(
            json!([{"id": 3, "x": "d"}, {"id": 1, "x": "a"}, {"id": 2, "x": "c"}]),
            "t-renamed",
        ),
        Some(&token(&edited)),
        ROWS,
        &["localTime"],
    );
    assert_eq!(
        added["changes"]["rows"],
        json!({"key": "id", "rows": [{"id": 3, "x": "d"}], "order": [3, 1, 2]})
    );
    assert_eq!(added["changes"]["title"], json!({"value": "t-renamed"}));

    let removed = reply(
        index(
            json!([{"id": 3, "x": "d"}, {"id": 2, "x": "c"}]),
            "t-renamed",
        ),
        Some(&token(&added)),
        ROWS,
        &["localTime"],
    );
    assert_eq!(
        removed["changes"]["rows"],
        json!({"key": "id", "rows": [], "order": [3, 2]})
    );
}
