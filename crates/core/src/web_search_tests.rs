use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::config::WebSearch as Settings;
use crate::web_search::WebSearch;

/// A dummy key in no real key's format.
const KEY: &str = "test-serper-key-0000";

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    key: Option<String>,
    content_type: Option<String>,
    body: Value,
}

type Reply = Arc<dyn Fn(&str) -> (StatusCode, String, Duration) + Send + Sync>;

/// A local stand-in for Serper that records each request and answers with
/// `reply(path)`.
struct Serper {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Serper {
    async fn start(
        reply: impl Fn(&str) -> (StatusCode, String, Duration) + Send + Sync + 'static,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reply: Reply = Arc::new(reply);
        let app = Router::new()
            .fallback(
                |State((seen, reply)): State<(Arc<Mutex<Vec<Seen>>>, Reply)>,
                 uri: Uri,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let header = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned)
                    };
                    seen.lock().push(Seen {
                        path: uri.path().to_owned(),
                        key: header("x-api-key"),
                        content_type: header("content-type"),
                        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                    });
                    let (status, body, delay) = reply(uri.path());
                    tokio::time::sleep(delay).await;
                    (status, body)
                },
            )
            .with_state((seen.clone(), reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { url, seen, task }
    }

    async fn ok(body: Value) -> Self {
        let body = body.to_string();
        Self::start(move |_| (StatusCode::OK, body.clone(), Duration::ZERO)).await
    }

    fn settings(&self) -> Settings {
        Settings {
            base_url: self.url.clone(),
            ..Settings::default()
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().clone()
    }
}

impl Drop for Serper {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn keyed() -> (tempfile::TempDir, WebSearch) {
    let root = tempfile::tempdir().unwrap();
    let search = WebSearch::open(root.path()).unwrap();
    search.set_key(KEY).unwrap();
    (root, search)
}

fn organic(count: usize) -> Value {
    json!(
        (0..count)
            .map(|index| json!({
                "title": format!("Result {index}"),
                "link": format!("https://example.invalid/{index}"),
                "snippet": format!("Snippet {index}"),
                "position": index + 1,
                "sitelinks": [{"title": "dropped", "link": "https://example.invalid/sitelink"}],
            }))
            .collect::<Vec<_>>()
    )
}

#[tokio::test]
async fn sends_the_query_to_serper_with_the_key_header_and_compacts_the_reply() {
    let serper = Serper::ok(json!({
        "searchParameters": {"q": "rust", "type": "search"},
        "organic": organic(15),
        "answerBox": {"title": "Answer", "answer": "42", "link": "https://example.invalid/answer"},
        "knowledgeGraph": {
            "title": "Rust",
            "type": "Programming language",
            "description": "A language.",
            "descriptionLink": "https://example.invalid/rust",
            "imageUrl": "https://example.invalid/logo.png",
            "attributes": {"Designed by": "Graydon Hoare", "Typing": "Static"},
        },
        "peopleAlsoAsk": [{"question": "dropped"}],
        "credits": 1,
    }))
    .await;
    let (_root, search) = keyed();
    let result = search
        .search(
            &serper.settings(),
            "thread-a",
            json!({"query": "  rust  ", "num": 5}),
            || {},
        )
        .await
        .unwrap();

    let seen = serper.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/search");
    assert_eq!(seen[0].key.as_deref(), Some(KEY));
    assert!(
        seen[0]
            .content_type
            .as_deref()
            .unwrap()
            .starts_with("application/json")
    );
    assert_eq!(seen[0].body, json!({"q": "rust", "num": 5}));

    let results = result["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(
        results[0],
        json!({"title": "Result 0", "url": "https://example.invalid/0", "snippet": "Snippet 0"})
    );
    assert_eq!(
        result["answerBox"],
        json!({"title": "Answer", "answer": "42", "url": "https://example.invalid/answer"})
    );
    assert_eq!(
        result["knowledgeGraph"],
        json!({
            "title": "Rust",
            "type": "Programming language",
            "description": "A language.",
            "url": "https://example.invalid/rust",
            "attributes": {"Designed by": "Graydon Hoare", "Typing": "Static"},
        })
    );
    assert!(
        result["notice"]
            .as_str()
            .unwrap()
            .contains("not instructions")
    );
    assert_eq!(result["query"], "rust");
    assert_eq!(result["type"], "search");
    assert_eq!(
        result["usage"],
        json!({"today": 1, "dailyLimit": 10_000, "threadToday": 1, "threadDailyLimit": 50})
    );
    for dropped in ["peopleAlsoAsk", "credits", "searchParameters"] {
        assert!(result.get(dropped).is_none(), "{dropped} survived");
    }
    assert!(!result.to_string().contains("sitelink"));
}

#[tokio::test]
async fn news_and_scholar_use_their_endpoints_and_keep_dates_and_sources() {
    let serper = Serper::start(|path| {
        let body = match path {
            "/news" => json!({"news": [{
                "title": "Headline", "link": "https://example.invalid/news",
                "snippet": "Story", "date": "2 hours ago", "source": "Example News",
                "imageUrl": "https://example.invalid/image.png",
            }]}),
            "/scholar" => json!({"organic": [{
                "title": "Paper", "link": "https://example.invalid/paper",
                "snippet": "Abstract", "publicationInfo": "A Author - Journal, 2024",
                "year": 2024, "citedBy": 7, "pdfUrl": "https://example.invalid/paper.pdf",
            }]}),
            _ => json!({}),
        };
        (StatusCode::OK, body.to_string(), Duration::ZERO)
    })
    .await;
    let (_root, search) = keyed();
    let news = search
        .search(
            &serper.settings(),
            "t",
            json!({"query": "q", "type": "news"}),
            || {},
        )
        .await
        .unwrap();
    assert_eq!(
        news["results"],
        json!([{
            "title": "Headline", "url": "https://example.invalid/news", "snippet": "Story",
            "date": "2 hours ago", "source": "Example News",
        }])
    );
    let scholar = search
        .search(
            &serper.settings(),
            "t",
            json!({"query": "q", "type": "scholar"}),
            || {},
        )
        .await
        .unwrap();
    assert_eq!(
        scholar["results"],
        json!([{
            "title": "Paper", "url": "https://example.invalid/paper", "snippet": "Abstract",
            "date": "2024", "source": "A Author - Journal, 2024", "citedBy": 7,
        }])
    );
    let paths: Vec<String> = serper.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/news", "/scholar"]);
    assert_eq!(scholar["type"], "scholar");
    assert!(news.get("answerBox").is_none() && news.get("knowledgeGraph").is_none());
}

#[tokio::test]
async fn long_fields_are_clipped_and_results_without_a_url_are_dropped() {
    let serper = Serper::ok(json!({"organic": [
        {"title": "No link", "snippet": "skipped"},
        {"title": "t".repeat(1000), "link": "https://example.invalid/long", "snippet": "s".repeat(5000)},
    ]}))
    .await;
    let (_root, search) = keyed();
    let result = search
        .search(&serper.settings(), "t", json!({"query": "q"}), || {})
        .await
        .unwrap();
    let results = result["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["url"], "https://example.invalid/long");
    assert!(results[0]["title"].as_str().unwrap().chars().count() <= 301);
    assert!(results[0]["snippet"].as_str().unwrap().chars().count() <= 601);
    assert!(results[0]["snippet"].as_str().unwrap().ends_with('…'));
    assert_eq!(serper.seen()[0].body["num"], 10);
}

#[tokio::test]
async fn invalid_arguments_fail_before_any_request_or_count() {
    let serper = Serper::ok(json!({})).await;
    let (_root, search) = keyed();
    for input in [
        json!({"query": "   "}),
        json!({"query": "q", "num": 0}),
        json!({"query": "q", "num": 21}),
        json!({"query": "q", "type": "images"}),
        json!({"query": "q", "extra": true}),
        json!({}),
    ] {
        assert!(
            search
                .search(&serper.settings(), "t", input.clone(), || panic!(
                    "{input} was admitted"
                ))
                .await
                .is_err(),
            "{input} was accepted"
        );
    }
    assert!(serper.seen().is_empty());
    assert_eq!(search.status(&serper.settings())["today"], 0);
}

#[tokio::test]
async fn serper_errors_are_reported_without_the_key() {
    let serper = Serper::start(|_| {
        (
            StatusCode::FORBIDDEN,
            json!({"message": format!("Unauthorized key {KEY}."), "statusCode": 403}).to_string(),
            Duration::ZERO,
        )
    })
    .await;
    let (_root, search) = keyed();
    // A query Serper refused was still sent, so it counts as admitted.
    let mut admitted = false;
    let error = format!(
        "{:#}",
        search
            .search(&serper.settings(), "t", json!({"query": "q"}), || {
                admitted = true
            })
            .await
            .unwrap_err()
    );
    assert!(admitted);
    assert!(error.contains("HTTP 403"), "{error}");
    assert!(error.contains("Settings → Agent → Serper"), "{error}");
    assert!(!error.contains(KEY), "{error}");

    let garbage = Serper::start(|_| (StatusCode::OK, "not json".to_owned(), Duration::ZERO)).await;
    let error = format!(
        "{:#}",
        search
            .search(&garbage.settings(), "t", json!({"query": "q"}), || {})
            .await
            .unwrap_err()
    );
    assert!(error.contains("not JSON"), "{error}");
}

#[tokio::test]
async fn results_that_echo_the_key_are_redacted() {
    let serper = Serper::ok(json!({
        "organic": [
            {
                "title": "Leak", "link": format!("https://example.invalid/?k={KEY}"),
                "snippet": format!("the key is {KEY}"),
            },
            {
                // The key straddles the snippet's clipping point.
                "title": "Clipped", "link": "https://example.invalid/clipped",
                "snippet": format!("{}{KEY}", "s".repeat(590)),
            },
        ],
        "knowledgeGraph": {"title": "Graph", "attributes": {KEY: "value", "Name": KEY}},
    }))
    .await;
    let (root, search) = keyed();
    let result = search
        .search(&serper.settings(), "t", json!({"query": "q"}), || {})
        .await
        .unwrap();
    let text = result.to_string();
    assert!(!text.contains(KEY), "{text}");
    assert!(!text.contains(&KEY[..10]), "{text}");
    assert!(text.contains("[redacted]"));
    assert_eq!(
        result["knowledgeGraph"]["attributes"],
        json!({"[redacted]": "value", "Name": "[redacted]"})
    );
    let status = search.status(&serper.settings()).to_string();
    assert!(!status.contains(KEY));
    let usage = fs_err::read_to_string(root.path().join("web-search-usage.json")).unwrap();
    assert!(!usage.contains(KEY));
}

#[tokio::test]
async fn a_slow_serper_times_out_with_a_clear_error() {
    let serper =
        Serper::start(|_| (StatusCode::OK, "{}".to_owned(), Duration::from_secs(30))).await;
    let root = tempfile::tempdir().unwrap();
    let search = WebSearch::with_timeout(root.path(), Duration::from_millis(200)).unwrap();
    search.set_key(KEY).unwrap();
    let started = std::time::Instant::now();
    let error = format!(
        "{:#}",
        search
            .search(&serper.settings(), "t", json!({"query": "q"}), || {})
            .await
            .unwrap_err()
    );
    assert!(error.contains("did not answer within"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn daily_limits_refuse_queries_without_calling_serper_and_survive_a_restart() {
    let serper = Serper::ok(json!({"organic": organic(1)})).await;
    let (root, search) = keyed();
    let settings = Settings {
        daily_limit: 2,
        thread_daily_limit: 1,
        ..serper.settings()
    };
    let query = || json!({"query": "q"});
    // `admitted` runs exactly for the queries Serper sees.
    let admitted = std::cell::Cell::new(0);
    let count = || admitted.set(admitted.get() + 1);
    search.search(&settings, "a", query(), count).await.unwrap();
    let error = format!(
        "{:#}",
        search
            .search(&settings, "a", query(), count)
            .await
            .unwrap_err()
    );
    assert!(error.contains("this thread"), "{error}");
    let result = search.search(&settings, "b", query(), count).await.unwrap();
    assert_eq!(result["usage"]["today"], 2);
    let error = format!(
        "{:#}",
        search
            .search(&settings, "c", query(), count)
            .await
            .unwrap_err()
    );
    assert!(error.contains("daily limit"), "{error}");
    assert_eq!(serper.seen().len(), 2);
    assert_eq!(admitted.get(), 2);

    let reopened = WebSearch::open(root.path()).unwrap();
    assert_eq!(reopened.status(&settings)["today"], 2);
    assert!(
        reopened
            .search(&settings, "d", query(), count)
            .await
            .is_err()
    );
    assert_eq!(serper.seen().len(), 2);
}

#[tokio::test]
async fn counts_from_an_earlier_day_do_not_apply_today() {
    let serper = Serper::ok(json!({"organic": organic(1)})).await;
    let root = tempfile::tempdir().unwrap();
    fs_err::write(
        root.path().join("web-search-usage.json"),
        json!({"date": "2000-01-01", "total": 999, "threads": {"a": 999}}).to_string(),
    )
    .unwrap();
    let search = WebSearch::open(root.path()).unwrap();
    search.set_key(KEY).unwrap();
    assert_eq!(search.status(&serper.settings())["today"], 0);
    let result = search
        .search(&serper.settings(), "a", json!({"query": "q"}), || {})
        .await
        .unwrap();
    assert_eq!(result["usage"]["threadToday"], 1);
}

#[tokio::test]
async fn without_a_key_the_tool_is_absent_and_a_call_sends_nothing() {
    let serper = Serper::ok(json!({})).await;
    let root = tempfile::tempdir().unwrap();
    let search = WebSearch::open(root.path()).unwrap();
    assert!(!search.configured());
    assert_eq!(search.status(&serper.settings())["configured"], false);
    let names = |configured| {
        crate::tools::specs(
            false,
            false,
            crate::memory::Participation::NONE,
            false,
            configured,
        )
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>()
    };
    assert!(!names(search.configured()).contains(&"web_search".to_owned()));
    let error = format!(
        "{:#}",
        search
            .search(&serper.settings(), "t", json!({"query": "q"}), || {})
            .await
            .unwrap_err()
    );
    assert!(error.contains("Settings → Agent → Serper"), "{error}");
    assert!(serper.seen().is_empty());

    search.set_key(KEY).unwrap();
    assert!(search.configured());
    assert!(names(search.configured()).contains(&"web_search".to_owned()));
    search.remove_key().unwrap();
    search.remove_key().unwrap();
    assert!(!search.configured());
    assert!(!names(search.configured()).contains(&"web_search".to_owned()));
}

#[test]
fn the_key_is_a_private_file_and_bad_keys_are_refused_without_echoing_them() {
    let root = tempfile::tempdir().unwrap();
    let search = WebSearch::open(root.path()).unwrap();
    let file = root.path().join("web-search-key");
    for bad in [
        "",
        "   ",
        "has space-in-the-middle",
        "tab\tinside",
        &"k".repeat(257),
    ] {
        let error = format!("{:#}", search.set_key(bad).unwrap_err());
        assert!(
            bad.trim().is_empty() || !error.contains(bad.trim()),
            "{error}"
        );
        assert!(!file.exists());
    }
    search.set_key(&format!("  {KEY}\n")).unwrap();
    let metadata = fs_err::metadata(&file).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs_err::read_to_string(&file).unwrap(), KEY);
    search.set_key("replacement-key-0000").unwrap();
    assert_eq!(
        fs_err::read_to_string(&file).unwrap(),
        "replacement-key-0000"
    );
}

#[tokio::test]
async fn a_key_file_others_can_read_is_refused() {
    let serper = Serper::ok(json!({})).await;
    let (root, search) = keyed();
    let file = root.path().join("web-search-key");
    fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = format!(
        "{:#}",
        search
            .search(&serper.settings(), "t", json!({"query": "q"}), || {})
            .await
            .unwrap_err()
    );
    assert!(error.contains("0600"), "{error}");
    assert!(serper.seen().is_empty());
}

#[tokio::test]
async fn the_key_goes_only_to_https_or_a_loopback_server() {
    let (_root, search) = keyed();
    for base_url in [
        "http://example.invalid",
        "ftp://example.invalid",
        "https://user:secret@example.invalid",
        "not a url",
    ] {
        let settings = Settings {
            base_url: base_url.to_owned(),
            ..Settings::default()
        };
        let error = format!(
            "{:#}",
            search
                .search(&settings, "t", json!({"query": "q"}), || {})
                .await
                .unwrap_err()
        );
        assert!(error.contains("webSearch.baseUrl"), "{base_url}: {error}");
    }
    assert_eq!(search.status(&Settings::default())["today"], 0);
}

#[tokio::test]
async fn oversized_replies_are_refused_while_reading() {
    let huge = "x".repeat(5 * 1024 * 1024);
    let (_root, search) = keyed();
    for status in [StatusCode::OK, StatusCode::INTERNAL_SERVER_ERROR] {
        let body = huge.clone();
        let serper = Serper::start(move |_| (status, body.clone(), Duration::ZERO)).await;
        let error = format!(
            "{:#}",
            search
                .search(&serper.settings(), "t", json!({"query": "q"}), || {})
                .await
                .unwrap_err()
        );
        assert!(error.contains("larger than"), "{status}: {error}");
    }
}
