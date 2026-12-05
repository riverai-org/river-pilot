use std::sync::{Arc, Mutex};

use axum::{Router, http::StatusCode, routing::get};
use serde_json::json;

use crate::launch_offer::{answer, shown_at, shows};

/// A service at a local address that answers `/offer` with what `said`
/// holds now, as a status and a body.
async fn service(said: Arc<Mutex<(StatusCode, String)>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/offer",
        get(move || {
            let said = said.lock().unwrap().clone();
            async move { said }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/offer")
}

#[test]
fn only_an_offer_with_a_title_shows() {
    assert!(shows(
        r#"{"offer": {"title": "Free model", "models": ["m"]}}"#
    ));
    for none in [
        r#"{"offer": null}"#,
        r#"{"offer": {"title": "  "}}"#,
        r#"{"offer": {}}"#,
        r#"{}"#,
        r#"[]"#,
        "not json",
        "",
    ] {
        assert!(!shows(none), "{none}");
    }
}

#[tokio::test]
async fn it_shows_only_while_the_service_says_so() {
    let on = json!({"offer": {"title": "Free model", "label": "Launch offer"}}).to_string();
    let said = Arc::new(Mutex::new((StatusCode::OK, on.clone())));
    let url = service(said.clone()).await;
    assert!(shown_at(&url).await);

    // Switched off at the service: hidden at the next ask.
    *said.lock().unwrap() = (StatusCode::OK, json!({"offer": null}).to_string());
    assert!(!shown_at(&url).await);

    // A service that cannot say, or says it with an error, shows none.
    *said.lock().unwrap() = (StatusCode::SERVICE_UNAVAILABLE, on.clone());
    assert!(!shown_at(&url).await);
    *said.lock().unwrap() = (StatusCode::NOT_FOUND, String::new());
    assert!(!shown_at(&url).await);

    // Nobody listening there.
    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = gone.local_addr().unwrap();
    drop(gone);
    assert!(!shown_at(&format!("http://{address}/offer")).await);
}

#[tokio::test]
async fn a_preset_without_an_offer_shows_none_and_an_unknown_one_is_refused() {
    // A preset with no offer at all says so without asking anyone.
    let plain = crate::provider::presets()
        .iter()
        .find(|preset| preset.offer.is_none())
        .expect("some preset has no offer");
    assert_eq!(answer(&plain.id).await.unwrap(), json!({"shown": false}));
    assert!(answer("no-such-preset").await.is_err());
}
