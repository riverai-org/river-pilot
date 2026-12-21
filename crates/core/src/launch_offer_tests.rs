use std::sync::{Arc, Mutex};

use axum::{
    Router,
    http::{HeaderMap, StatusCode, header::USER_AGENT},
    routing::get,
};
use serde_json::json;

use crate::launch_offer::{answer, answer_at, answer_at_with_ua, parse};

/// A service at a local address that answers `/offer` with what `said`
/// holds now, as a status and a body, recording each received `User-Agent`.
async fn service(
    said: Arc<Mutex<(StatusCode, String)>>,
    user_agents: Arc<Mutex<Vec<Option<String>>>>,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/offer",
        get(move |headers: HeaderMap| {
            let said = said.lock().unwrap().clone();
            let ua = headers
                .get(USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            user_agents.lock().unwrap().push(ua);
            async move { said }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/offer")
}

#[test]
fn only_an_offer_with_a_title_shows() {
    let reply = parse(r#"{"offer":{"title":"Free models","models":["a/one",null," ","b/two"]}}"#);
    // Older windows still decide visibility from this boolean alone.
    assert_eq!(reply["shown"], true);
    assert_eq!(reply["models"], json!(["a/one", "b/two"]));
    for none in [
        r#"{"offer": null}"#,
        r#"{"offer": {"title": "  "}}"#,
        r#"{"offer": {}}"#,
        r#"{}"#,
        r#"[]"#,
        "not json",
        "",
    ] {
        assert_eq!(parse(none), json!({"shown": false}), "{none}");
    }
}

#[tokio::test]
async fn it_shows_only_while_the_service_says_so() {
    let on = json!({"offer": {"title": "Free model", "label": "Launch offer"}}).to_string();
    let said = Arc::new(Mutex::new((StatusCode::OK, on.clone())));
    let user_agents = Arc::new(Mutex::new(Vec::new()));
    let url = service(said.clone(), user_agents.clone()).await;
    // Third-party offer URLs do not receive River Pilot's User-Agent.
    assert_eq!(answer_at(&url).await, json!({"shown": true, "models": []}));
    assert_eq!(user_agents.lock().unwrap().as_slice(), &[None]);

    // Built-in hosted service offer URLs carry the version-derived User-Agent.
    assert_eq!(answer_at_with_ua(&url, true).await["shown"], true);
    assert_eq!(
        user_agents.lock().unwrap().as_slice(),
        &[None, Some(river_pilot_harness::build::user_agent())]
    );
    let preset_offer = crate::provider::presets()
        .iter()
        .find_map(|preset| preset.offer.as_ref().map(|offer| offer.url.as_str()))
        .expect("shipped presets include a hosted offer URL");
    let preset_host = reqwest::Url::parse(preset_offer)
        .unwrap()
        .host_str()
        .unwrap()
        .to_owned();
    assert!(crate::provider::is_preset_service_url(preset_offer));
    assert!(!crate::provider::is_preset_service_url(&format!(
        "http://{preset_host}/offer"
    )));
    assert!(!crate::provider::is_preset_service_url(&format!(
        "https://{preset_host}:8443/offer"
    )));
    assert!(!crate::provider::is_preset_service_url(&format!(
        "https://{preset_host}.example.com/offer"
    )));
    assert!(!crate::provider::is_preset_service_url(
        "https://third-party.example/offer"
    ));

    // Switched off at the service: hidden at the next ask.
    *said.lock().unwrap() = (StatusCode::OK, json!({"offer": null}).to_string());
    assert_eq!(answer_at(&url).await, json!({"shown": false}));

    // A service that cannot say, or says it with an error, shows none.
    *said.lock().unwrap() = (StatusCode::SERVICE_UNAVAILABLE, on.clone());
    assert_eq!(answer_at(&url).await, json!({"shown": false}));
    *said.lock().unwrap() = (StatusCode::NOT_FOUND, String::new());
    assert_eq!(answer_at(&url).await, json!({"shown": false}));

    // Nobody listening there.
    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = gone.local_addr().unwrap();
    drop(gone);
    assert_eq!(
        answer_at(&format!("http://{address}/offer")).await,
        json!({"shown": false})
    );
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
