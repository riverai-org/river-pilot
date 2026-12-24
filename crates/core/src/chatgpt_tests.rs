use super::*;
use crate::app::NoopPlatform;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

struct Server {
    issuer: String,
    requests: mpsc::Receiver<Vec<(String, String)>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(status: u16, body: Value, pause: Option<oneshot::Receiver<()>>) -> Server {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        let mut pause = pause;
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (header_end, content_length) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
                if let Some(end) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    assert!(headers.starts_with("POST /oauth/token HTTP/1.1"));
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    break (end + 4, length);
                }
            };
            while bytes.len() < header_end + content_length {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
            }
            let form = String::from_utf8_lossy(&bytes[header_end..header_end + content_length]);
            let parsed = Url::parse(&format!("http://localhost/?{form}")).unwrap();
            sender
                .send(parsed.query_pairs().into_owned().collect())
                .await
                .unwrap();
            if let Some(pause) = pause.take() {
                let _ = pause.await;
            }
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    Server {
        issuer,
        requests,
        task,
    }
}

fn token(label: &str) -> String {
    static EXPIRES_AT: LazyLock<u64> = LazyLock::new(|| now() + 3600);
    let payload = json!({
        "exp": *EXPIRES_AT,
        "email": "person@example.com",
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "account-1",
            "chatgpt_plan_type": "plus"
        }
    });
    format!(
        "header.{}.{label}",
        URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

fn token_response(label: &str) -> Value {
    json!({"access_token": token(label), "id_token": token("identity"), "refresh_token": format!("refresh-{label}"), "expires_in": 3600})
}

fn open_session(root: &TempDir, issuer: &str) -> Arc<Session> {
    let mut session = Session::open(root.path()).unwrap();
    session.issuer = issuer.into();
    session.port = 0;
    session.refresh_retry_delay = Duration::from_millis(5);
    Arc::new(session)
}

pub(crate) async fn seed(session: &Session, expires_at: u64) -> String {
    let mut stored: Stored = serde_json::from_value::<TokenResponse>(token_response("old"))
        .unwrap()
        .into_stored(None)
        .unwrap();
    stored.expires_at = expires_at;
    let token = stored.access_token.clone();
    session.persist(0, Some(stored)).await.unwrap();
    token
}

async fn usage_request(listener: &TcpListener, account: &str) -> TcpStream {
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /usage http/1.1\r\n"));
    assert!(request.contains("\r\nauthorization: bearer "));
    assert!(request.contains(&format!("\r\nchatgpt-account-id: {account}\r\n")));
    stream
}

async fn reply_usage(mut stream: TcpStream) {
    let body = json!({
        "rate_limit": {
            "primary_window": null,
            "secondary_window": {"used_percent": 8.5, "limit_window_seconds": 604800, "reset_at": now()+3600}
        },
        "credits": {"has_credits": true, "unlimited": false, "balance":"59073.5396690000"}
    }).to_string();
    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn login_seeds_usage_before_a_message_and_shares_the_read_with_the_desktop() {
    let root = TempDir::new().unwrap();
    let issuer = server(200, token_response("login"), None).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut session = open_session(&root, &issuer.issuer);
    Arc::get_mut(&mut session).unwrap().usage_fixture =
        Some(format!("http://{}/usage", listener.local_addr().unwrap()));
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    assert_eq!(callback(&url, &parameter(&url, "state")).await, 200);
    let request = usage_request(&listener, "account-1").await;
    assert!(session.status().ready);
    assert!(session.usage().is_none());
    tokio::join!(session.ensure_usage(false), reply_usage(request));
    let reading = session.usage().unwrap();
    assert_eq!(reading.windows.len(), 1);
    assert_eq!(reading.windows[0].label, "7d");
    assert_eq!(reading.windows[0].remaining_percent, 91);
    assert_eq!(
        reading.credits.unwrap().balance.as_deref(),
        Some("59073.5396690000")
    );
    let mut reopened = open_session(&root, &issuer.issuer);
    Arc::get_mut(&mut reopened).unwrap().usage_fixture = session.usage_fixture.clone();
    assert!(reopened.usage().is_none());
    let revision = reopened.usage_revision();
    tokio::join!(reopened.ensure_usage(false), async {
        reply_usage(usage_request(&listener, "account-1").await).await;
    });
    assert_eq!(
        reopened.usage_since(revision).unwrap().windows[0].remaining_percent,
        91
    );
    // Even if a credit balance survives a scheduled reset, the UI can request
    // a replacement window. Two concurrent refreshes share one response.
    reopened.inner.lock().usage.as_mut().unwrap().windows[0].resets_at =
        Some("2000-01-01T00:00:00Z".into());
    assert!(reopened.usage().unwrap().windows.is_empty());
    // A remount after a missed timer must also replace a partial snapshot.
    *reopened.usage_fetch.lock().await = None;
    tokio::join!(reopened.ensure_usage(false), async {
        reply_usage(usage_request(&listener, "account-1").await).await;
    });
    assert_eq!(reopened.usage().unwrap().windows.len(), 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            reopened.ensure_usage(true),
            reopened.ensure_usage(true),
            async {
                reply_usage(usage_request(&listener, "account-1").await).await;
            }
        );
    })
    .await
    .unwrap();
    assert_eq!(reopened.usage().unwrap().windows[0].remaining_percent, 91);
}

#[tokio::test]
async fn late_baseline_never_overwrites_live_usage_or_crosses_sign_ins() {
    let root = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut session = open_session(&root, "https://example.invalid");
    Arc::get_mut(&mut session).unwrap().usage_fixture =
        Some(format!("http://{}/usage", listener.local_addr().unwrap()));
    session.replace_test_account("first", "fixture");
    let (generation, account) = session.preview_session().unwrap();
    let auth = Arc::clone(&session).pinned_auth(generation, account);
    tokio::join!(session.ensure_usage(false), async {
        let request = usage_request(&listener, "first").await;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-codex-primary-used-percent", "50".parse().unwrap());
        auth.observe_response(
            &"https://chatgpt.com/backend-api/codex/responses"
                .parse()
                .unwrap(),
            &headers,
        );
        reply_usage(request).await;
    });
    assert_eq!(session.usage().unwrap().windows[0].remaining_percent, 50);
    tokio::join!(session.ensure_usage(true), async {
        let request = usage_request(&listener, "first").await;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-codex-primary-used-percent", "57".parse().unwrap());
        auth.observe_response(
            &"https://chatgpt.com/backend-api/codex/responses"
                .parse()
                .unwrap(),
            &headers,
        );
        reply_usage(request).await;
    });
    assert_eq!(session.usage().unwrap().windows[0].remaining_percent, 43);
    let revision = session.usage_revision();
    tokio::join!(session.ensure_usage(true), async {
        let mut request = usage_request(&listener, "first").await;
        request
            .write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    assert!(session.usage_since(revision).is_none());
    assert_eq!(session.usage().unwrap().windows[0].remaining_percent, 43);
    session.replace_test_account("second", "fixture");
    tokio::join!(session.ensure_usage(false), async {
        let request = usage_request(&listener, "second").await;
        session.replace_test_account("third", "fixture");
        reply_usage(request).await;
    });
    assert!(session.usage().is_none());
    tokio::join!(session.ensure_usage(false), async {
        let mut request = usage_request(&listener, "third").await;
        request
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    tokio::time::timeout(Duration::from_millis(100), session.ensure_usage(false))
        .await
        .unwrap();
    assert!(session.usage().is_none());
    assert!(session.status().ready);
}

async fn reset_exchange(listener: &TcpListener, method: &str, response: Value) -> Value {
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut raw = Vec::new();
    while !raw.ends_with(b"\r\n\r\n") {
        raw.push(stream.read_u8().await.unwrap());
    }
    let head = String::from_utf8(raw).unwrap().to_ascii_lowercase();
    let suffix = if method == "post" { "/consume" } else { "" };
    assert!(head.starts_with(&format!(
        "{method} /rate-limit-reset-credits{suffix} http/1.1\r\n"
    )));
    assert!(head.contains("\r\nchatgpt-account-id: fixture\r\n"));
    assert!(head.contains("\r\nauthorization: bearer fixture\r\n"));
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map(|n| n.parse().unwrap())
        .unwrap_or(0);
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).await.unwrap();
    let body = response.to_string();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await.unwrap();
    if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&payload).unwrap()
    }
}

#[tokio::test]
async fn chatgpt_resets_are_filtered_confirmed_once_and_bound_to_the_login() {
    let root = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut session = open_session(&root, "https://example.invalid");
    Arc::get_mut(&mut session).unwrap().usage_fixture =
        Some(format!("http://{}/usage", listener.local_addr().unwrap()));
    assert!(session.saved_resets().await.is_err());
    session.replace_test_account("fixture", "fixture");
    let available = json!({"id":"reset-1","reset_type":"codex_rate_limits","status":"available","expires_at":"2099-01-01T00:00:00Z"});
    let inventory = json!({"credits":[
        {"id":"other","reset_type":"other","status":"available"},
        {"id":"spent","reset_type":"codex_rate_limits","status":"used"},
        {"id":"old","reset_type":"codex_rate_limits","status":"available","expires_at":"2020-01-01T00:00:00Z"},
        {"id":"later","reset_type":"codex_rate_limits","status":"available","expires_at":null},
        available,available
    ]});
    let (list, _) = tokio::join!(
        session.saved_resets(),
        reset_exchange(&listener, "get", inventory.clone())
    );
    let list = list.unwrap();
    assert_eq!(list.len(), 2);
    assert!(!serde_json::to_string(&list).unwrap().contains("reset-1"));
    assert!(session.use_reset("reset-1").await.is_err());
    let (generation, account) = session.preview_session().unwrap();
    let auth = Arc::clone(&session).pinned_auth(generation, account);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-codex-primary-used-percent", "100".parse().unwrap());
    auth.observe_response(
        &"https://chatgpt.com/backend-api/codex/responses"
            .parse()
            .unwrap(),
        &headers,
    );
    assert!(session.usage().is_some());
    let choice = &list[0].choice;
    let (first, duplicate, body) = tokio::join!(biased;
        session.use_reset(choice), session.use_reset(choice),
        reset_exchange(&listener,"post",json!({"code":"reset","windows_reset":2})));
    assert!(duplicate.is_err());
    assert_eq!(
        serde_json::to_value(first.unwrap()).unwrap(),
        json!({"code":"reset","windows_reset":2})
    );
    assert_eq!(
        body,
        json!({"credit_id":"reset-1","redeem_request_id":choice})
    );
    assert!(session.usage().is_none());
    let url = "https://chatgpt.com/backend-api/codex/responses"
        .parse()
        .unwrap();
    auth.observe_response(&url, &headers);
    assert!(
        session.usage().is_none(),
        "a pre-reset request was still in flight"
    );
    let (generation, account) = session.preview_session().unwrap();
    let next = Arc::clone(&session).pinned_auth(generation, account);
    headers.insert("x-codex-primary-used-percent", "1".parse().unwrap());
    next.observe_response(&url, &headers);
    assert_eq!(session.usage().unwrap().windows[0].remaining_percent, 99);
    assert!(session.use_reset(choice).await.is_err());
    let (list, _) = tokio::join!(
        session.saved_resets(),
        reset_exchange(&listener, "get", inventory)
    );
    session.replace_test_account("fixture", "fixture");
    assert!(session.use_reset(&list.unwrap()[0].choice).await.is_err());
}

#[test]
fn usage_drops_elapsed_windows_and_stale_credit_balances_without_guessing_a_refill() {
    let root = TempDir::new().unwrap();
    let session = open_session(&root, "https://example.invalid");
    session.replace_test_account("fixture", "fixture");
    let (generation, account) = session.preview_session().unwrap();
    let pinned = Arc::clone(&session).pinned_auth(generation, account);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-codex-primary-used-percent", "50".parse().unwrap());
    headers.insert("x-codex-credits-unlimited", "false".parse().unwrap());
    headers.insert("x-codex-credits-has-credits", "1".parse().unwrap());
    let url = "https://chatgpt.com/backend-api/codex/responses"
        .parse()
        .unwrap();
    pinned.observe_response(&url, &headers);
    assert_eq!(session.usage().unwrap().windows.len(), 1);
    let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    session.inner.lock().usage.as_mut().unwrap().windows[0].resets_at = Some(past.clone());
    let usage = session.usage().unwrap();
    assert!(usage.windows.is_empty());
    assert!(usage.credits.unwrap().has_credits);
    session.inner.lock().usage.as_mut().unwrap().checked_at = Some(past);
    assert!(session.usage().is_none());
}

fn parameter(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .unwrap()
        .1
        .into_owned()
}

async fn callback(url: &Url, state: &str) -> reqwest::StatusCode {
    let mut callback = Url::parse(&parameter(url, "redirect_uri")).unwrap();
    callback
        .query_pairs_mut()
        .extend_pairs([("state", state), ("code", "test-code")]);
    Client::new().get(callback).send().await.unwrap().status()
}

async fn settled(session: &Session) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while session.status().pending {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn agent_waiters_receive_browser_login_and_can_sign_out_without_credentials() {
    let root = TempDir::new().unwrap();
    let server = server(200, token_response("agent"), None).await;
    let session = open_session(&root, &server.issuer);
    assert!(
        !session
            .execute(&NoopPlatform, Operation::Status {})
            .await
            .unwrap()
            .signed_in
    );
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    let state = parameter(&url, "state");
    let (first, second, response) = tokio::join!(
        session.execute(
            &NoopPlatform,
            Operation::Wait {
                timeout_seconds: Some(2)
            }
        ),
        session.execute(
            &NoopPlatform,
            Operation::Wait {
                timeout_seconds: Some(2)
            }
        ),
        callback(&url, &state),
    );
    assert_eq!(response, 200);
    for status in [first.unwrap(), second.unwrap()] {
        assert!(status.signed_in);
        assert!(status.ready);
        assert!(!status.pending);
        assert!(!status.requires_reauth);
        assert!(status.error.is_none());
        let output = serde_json::to_string(&status).unwrap();
        for secret in [token("agent"), "refresh-agent".into(), "account-1".into()] {
            assert!(!output.contains(&secret));
        }
    }
    assert!(
        session
            .execute(
                &NoopPlatform,
                Operation::Wait {
                    timeout_seconds: None
                }
            )
            .await
            .unwrap()
            .signed_in
    );
    assert!(
        !session
            .execute(&NoopPlatform, Operation::SignOut {})
            .await
            .unwrap()
            .signed_in
    );
    assert!(!session.storage.path.exists());
}

#[tokio::test]
async fn agent_wait_timeout_keeps_login_pending_and_cancel_wakes_waiters() {
    let root = TempDir::new().unwrap();
    let session = open_session(&root, "http://127.0.0.1:1");
    session.begin().await.unwrap();
    assert!(
        session
            .wait(Duration::from_millis(10))
            .await
            .unwrap()
            .pending
    );
    let (waited, cancelled) = tokio::join!(
        session.execute(
            &NoopPlatform,
            Operation::Wait {
                timeout_seconds: Some(1)
            }
        ),
        session.execute(&NoopPlatform, Operation::Cancel {}),
    );
    for status in [waited.unwrap(), cancelled.unwrap()] {
        assert!(!status.pending);
        assert!(!status.signed_in);
    }
}

#[tokio::test]
async fn agent_wait_reports_failed_login_without_returning_token_service_secrets() {
    let root = TempDir::new().unwrap();
    let server = server(401, json!({"error": "secret-token-service-detail"}), None).await;
    let session = open_session(&root, &server.issuer);
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    let state = parameter(&url, "state");
    let (status, response) = tokio::join!(
        session.execute(
            &NoopPlatform,
            Operation::Wait {
                timeout_seconds: Some(2)
            }
        ),
        callback(&url, &state),
    );
    assert_eq!(response, 200);
    let status = status.unwrap();
    assert!(!status.pending);
    assert!(!status.signed_in);
    assert!(status.error.is_some());
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains("secret-token-service-detail")
    );
}

#[tokio::test]
async fn account_selected_during_sign_out_is_not_reported_ready() {
    let root = TempDir::new().unwrap();
    let session = open_session(&root, "http://127.0.0.1:1");
    seed(&session, now() + 3600).await;
    assert!(
        session
            .execute(&NoopPlatform, Operation::Status {})
            .await
            .unwrap()
            .ready
    );
    let observed = Arc::new(Mutex::new(Vec::new()));
    let statuses = Arc::clone(&observed);
    let weak = Arc::downgrade(&session);
    session.set_notify(Arc::new(move || {
        statuses.lock().push(weak.upgrade().unwrap().status());
    }));
    assert!(
        !session
            .execute(&NoopPlatform, Operation::SignOut {})
            .await
            .unwrap()
            .ready
    );
    let statuses = observed.lock();
    assert!(
        statuses
            .iter()
            .any(|status| status.signed_in && !status.ready)
    );
    assert!(statuses.iter().all(|status| !status.ready));
    assert!(!statuses.last().unwrap().signed_in);
}

#[tokio::test]
async fn agent_account_operations_reject_invalid_actions_and_unbounded_waits() {
    let root = TempDir::new().unwrap();
    let session = Arc::new(Session::open(root.path()).unwrap());
    for seconds in [0, 601, u64::MAX] {
        assert!(
            session
                .execute(
                    &NoopPlatform,
                    Operation::Wait {
                        timeout_seconds: Some(seconds)
                    }
                )
                .await
                .is_err()
        );
    }
    assert!(serde_json::from_value::<Operation>(json!({"action": "export_tokens"})).is_err());
    assert!(
        serde_json::from_value::<Operation>(json!({"action": "status", "token": "secret"}))
            .is_err()
    );
}

#[tokio::test]
async fn login_checks_state_pkce_and_persists_private_credentials() {
    let root = TempDir::new().unwrap();
    let mut server = server(200, token_response("login"), None).await;
    let session = open_session(&root, &server.issuer);
    let notifications = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&notifications);
    session.set_notify(Arc::new(move || {
        observed.fetch_add(1, Ordering::SeqCst);
    }));
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    assert_eq!(parameter(&url, "client_id"), CLIENT_ID);
    assert_eq!(
        parameter(&url, "scope"),
        "openid profile email offline_access"
    );
    assert_eq!(parameter(&url, "code_challenge_method"), "S256");
    assert_eq!(callback(&url, "wrong-state").await, 400);
    assert!(session.status().pending);
    assert!(server.requests.try_recv().is_err());
    assert_eq!(callback(&url, &parameter(&url, "state")).await, 200);
    settled(&session).await;
    let form = server.requests.recv().await.unwrap();
    let verifier = &form
        .iter()
        .find(|(key, _)| key == "code_verifier")
        .unwrap()
        .1;
    assert_eq!(
        parameter(&url, "code_challenge"),
        crate::loopback::challenge(verifier)
    );
    assert!(form.contains(&("redirect_uri".into(), parameter(&url, "redirect_uri"))));
    assert!(session.status().signed_in);
    assert_eq!(
        session.status().email.as_deref(),
        Some("person@example.com")
    );
    assert_eq!(session.status().plan.as_deref(), Some("plus"));
    tokio::time::timeout(Duration::from_secs(1), async {
        while notifications.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let serialized = serde_json::to_string(&session.status()).unwrap();
    assert!(!serialized.contains("refresh-login"));
    assert!(!serialized.contains(&token("login")));
    #[cfg(unix)]
    assert_eq!(
        fs_err::metadata(&session.storage.path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let reopened = Session::open(root.path()).unwrap();
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        token("login")
    );
    assert_eq!(fs_err::read_dir(root.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn cancel_and_timeout_release_pending_login() {
    let root = TempDir::new().unwrap();
    let session = open_session(&root, "http://127.0.0.1:1");
    session.begin().await.unwrap();
    assert!(session.begin().await.is_err());
    session.cancel();
    assert!(!session.status().pending);
    assert!(!session.status().signed_in);
    let mut timed = Session::open(root.path()).unwrap();
    timed.port = 0;
    timed.login_timeout = Duration::from_millis(10);
    let timed = Arc::new(timed);
    timed.begin().await.unwrap();
    settled(&timed).await;
    assert!(timed.status().error.unwrap().contains("timed out"));
}

#[tokio::test]
async fn busy_port_does_not_cancel_the_existing_listener() {
    let root = TempDir::new().unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut session = Session::open(root.path()).unwrap();
    assert_eq!(session.port, 1455);
    session.port = listener.local_addr().unwrap().port();
    let session = Arc::new(session);
    let error = session.begin().await.unwrap_err().to_string();
    assert!(error.contains("Finish or cancel the other login"));
    assert!(!session.status().pending);
    assert!(
        TcpStream::connect(listener.local_addr().unwrap())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn cancel_during_exchange_never_publishes_credentials() {
    let root = TempDir::new().unwrap();
    let (release, wait) = oneshot::channel();
    let mut server = server(200, token_response("login"), Some(wait)).await;
    let session = open_session(&root, &server.issuer);
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    callback(&url, &parameter(&url, "state")).await;
    server.requests.recv().await.unwrap();
    session.cancel();
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!session.status().signed_in);
    assert!(!session.storage.path.exists());
}

#[tokio::test]
async fn refresh_is_single_flight_and_old_rejections_use_rotated_token() {
    let root = TempDir::new().unwrap();
    let mut server = server(200, token_response("new"), None).await;
    let session = open_session(&root, &server.issuer);
    let old = seed(&session, now() + 3600).await;
    let (one, two) = tokio::join!(
        session.credentials(Some(&old)),
        session.credentials(Some(&old))
    );
    assert_eq!(one.unwrap().access_token, token("new"));
    assert_eq!(two.unwrap().access_token, token("new"));
    let form = server.requests.recv().await.unwrap();
    assert!(form.contains(&("grant_type".into(), "refresh_token".into())));
    assert!(form.contains(&("refresh_token".into(), "refresh-old".into())));
    assert!(server.requests.try_recv().is_err());
    let reopened = Session::open(root.path()).unwrap();
    assert_eq!(
        reopened
            .inner
            .lock()
            .credentials
            .as_ref()
            .unwrap()
            .refresh_token,
        "refresh-new"
    );
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        token("new")
    );
}

#[tokio::test]
async fn expiration_buffer_refreshes_before_expiry() {
    let root = TempDir::new().unwrap();
    let mut server = server(200, token_response("new"), None).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, now() + 30).await;
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        token("new")
    );
    assert!(server.requests.recv().await.is_some());
}

#[tokio::test]
async fn invalid_grant_requires_reauthentication_without_retries_or_secret_errors() {
    let root = TempDir::new().unwrap();
    let mut server = server(
        400,
        json!({"error":"invalid_grant", "error_description":"SECRET-refresh-old"}),
        None,
    )
    .await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    let (first, second) = tokio::join!(session.credentials(None), session.credentials(None));
    let error = first.err().unwrap().to_string();
    assert!(second.is_err());
    assert!(error.contains("Sign in"));
    assert!(!error.contains("SECRET"));
    assert!(session.status().signed_in);
    assert!(session.status().error.is_some());
    assert!(session.storage.path.exists());
    assert!(session.credentials(None).await.is_err());
    let reopened = open_session(&root, &server.issuer);
    assert!(reopened.status().signed_in);
    assert!(reopened.status().error.is_some());
    assert!(reopened.credentials(None).await.is_err());
    reopened.begin().await.unwrap();
    assert!(reopened.status().signed_in);
    assert!(reopened.status().pending);
    reopened.cancel();
    assert!(reopened.status().signed_in);
    assert!(reopened.status().error.is_some());
    assert!(reopened.credentials(None).await.is_err());
    assert!(Session::open(root.path()).unwrap().status().signed_in);
    server.requests.recv().await.unwrap();
    assert!(server.requests.try_recv().is_err());
    reopened.sign_out().await.unwrap();
    assert!(!reopened.status().signed_in);
    assert!(!session.storage.path.exists());
}

#[tokio::test]
async fn successful_reauthentication_replaces_the_blocked_session() {
    let root = TempDir::new().unwrap();
    let server = server(200, token_response("reauthenticated"), None).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    let mut stored = session.inner.lock().credentials.clone().unwrap();
    stored.requires_reauth = true;
    session.persist(0, Some(stored)).await.unwrap();
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    assert!(session.status().signed_in);
    callback(&url, &parameter(&url, "state")).await;
    settled(&session).await;
    assert!(session.status().signed_in);
    assert!(session.status().error.is_none());
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        token("reauthenticated")
    );
    assert!(
        !Session::open(root.path())
            .unwrap()
            .inner
            .lock()
            .credentials
            .as_ref()
            .unwrap()
            .requires_reauth
    );
}

#[tokio::test]
async fn waiting_for_refresh_is_bounded_and_does_not_block_the_account() {
    let root = TempDir::new().unwrap();
    let mut session = Session::open(root.path()).unwrap();
    assert_eq!(session.refresh_wait, Duration::from_secs(60));
    session.refresh_wait = Duration::from_millis(10);
    seed(&session, now() + 3600).await;
    let refresh = session.refresh.lock().await;
    let error = session.credentials(None).await.err().unwrap().to_string();
    assert!(error.contains("Timed out waiting"));
    assert!(session.status().signed_in);
    assert!(session.status().error.is_none());
    drop(refresh);
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        token("old")
    );
}

#[tokio::test]
async fn sign_out_wins_against_inflight_refresh() {
    let root = TempDir::new().unwrap();
    let (release, wait) = oneshot::channel();
    let mut server = server(200, token_response("new"), Some(wait)).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    let refreshing = Arc::clone(&session);
    let task = tokio::spawn(async move { refreshing.credentials(None).await });
    server.requests.recv().await.unwrap();
    session.sign_out().await.unwrap();
    assert!(!session.status().signed_in);
    release.send(()).unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(!session.storage.path.exists());
    assert!(session.credentials(None).await.is_err());
}

#[tokio::test]
async fn cancelling_a_caller_does_not_abandon_refresh_rotation() {
    let root = TempDir::new().unwrap();
    let (release, wait) = oneshot::channel();
    let mut server = server(200, token_response("new"), Some(wait)).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    let refreshing = Arc::clone(&session);
    let task = tokio::spawn(async move { refreshing.credentials(None).await });
    server.requests.recv().await.unwrap();
    task.abort();
    release.send(()).unwrap();
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        token("new")
    );
    assert!(server.requests.try_recv().is_err());
}

#[tokio::test]
async fn failed_persistence_does_not_publish_rotated_credentials() {
    let root = TempDir::new().unwrap();
    let server = server(200, token_response("new"), None).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    fs_err::remove_file(&session.storage.path).unwrap();
    fs_err::create_dir(&session.storage.path).unwrap();
    assert!(session.credentials(None).await.is_err());
    assert!(session.status().signed_in);
    assert!(session.status().error.is_some());
    assert!(
        session
            .inner
            .lock()
            .credentials
            .as_ref()
            .unwrap()
            .requires_reauth
    );
    assert!(session.credentials(None).await.is_err());
}

#[tokio::test]
async fn failed_sign_out_blocks_credentials_and_keeps_retry_available() {
    let root = TempDir::new().unwrap();
    let session = Arc::new(Session::open(root.path()).unwrap());
    seed(&session, now() + 3600).await;
    fs_err::remove_file(&session.storage.path).unwrap();
    fs_err::create_dir(&session.storage.path).unwrap();
    assert!(session.sign_out().await.is_err());
    assert!(session.status().signed_in);
    assert_eq!(
        session.status().email.as_deref(),
        Some("person@example.com")
    );
    assert!(session.status().error.is_some());
    assert!(session.credentials(None).await.is_err());
    assert!(session.begin().await.is_err());
    fs_err::remove_dir(&session.storage.path).unwrap();
    session.sign_out().await.unwrap();
    assert!(!session.status().signed_in);
    assert!(session.status().error.is_none());
    assert!(!Session::open(root.path()).unwrap().status().signed_in);
}

/// What the account shows for a saved session it cannot read.
fn assert_unreadable(session: &Session) {
    let status = session.status();
    assert!(status.signed_in && status.requires_reauth, "{status:?}");
    assert!(!status.ready && !status.can_retry, "{status:?}");
    assert_eq!(
        status.error.as_deref(),
        Some("The saved ChatGPT session could not be read. Sign in to ChatGPT again.")
    );
}

#[tokio::test]
async fn a_saved_session_that_cannot_be_read_waits_for_a_new_sign_in() {
    for saved in [
        b"not-json-secret".as_slice(),
        b"\x01\x00\xd0\x8c",
        b"{}",
        br#"{"access_token":"","refresh_token":"r","account_id":"a","expires_at":1}"#,
    ] {
        let root = TempDir::new().unwrap();
        let path = root.path().join("chatgpt-session.json");
        crate::private_file::write(&path, saved, LABEL).unwrap();
        let server = server(200, token_response("new"), None).await;
        let session = open_session(&root, &server.issuer);
        assert_unreadable(&session);
        let error = session.credentials(None).await.unwrap_err();
        assert!(error.to_string().contains("could not be read"), "{error}");
        // What the log says never quotes the file.
        let logged = format!("{:#}", session.storage.load().err().unwrap());
        assert!(!logged.contains("secret"), "{logged}");

        // Nothing but the user's own sign-in or sign-out touches the file.
        assert!(!session.try_recover(true).await.unwrap());
        session.begin().await.unwrap();
        session.cancel();
        assert_unreadable(&session);
        assert_eq!(fs_err::read(&path).unwrap(), saved);

        let url = Url::parse(&session.begin().await.unwrap()).unwrap();
        assert_eq!(callback(&url, &parameter(&url, "state")).await, 200);
        settled(&session).await;
        assert!(session.status().ready);
        assert_eq!(session.status().error, None);
        assert!(Session::open(root.path()).unwrap().status().ready);

        crate::private_file::write(&path, saved, LABEL).unwrap();
        let session = Session::open(root.path()).unwrap();
        session.sign_out().await.unwrap();
        assert!(!session.status().signed_in && !session.status().requires_reauth);
        assert!(!path.exists());
    }
}

/// Coming back from a version that encrypts the saved session: still signed
/// in, and the next save is one that every version reads.
#[tokio::test]
async fn an_encrypted_session_stays_signed_in_and_is_saved_plain_again() {
    let root = TempDir::new().unwrap();
    let keys = crate::saved_session::tests::keys_in(root.path());
    let server = server(200, token_response("new"), None).await;
    let session = open_session(&root, &server.issuer);
    let old = seed(&session, now() + 3600).await;
    let path = session.storage.path.clone();
    keys.seal(&path);
    assert!(serde_json::from_slice::<Stored>(&fs_err::read(&path).unwrap()).is_err());

    let session = open_session(&root, &server.issuer);
    assert!(session.status().ready, "{:?}", session.status());
    let renewed = session.credentials(Some(&old)).await.unwrap();
    assert_eq!(renewed.access_token, token("new"));
    let saved: Stored = serde_json::from_slice(&fs_err::read(&path).unwrap()).unwrap();
    assert_eq!(saved.access_token, token("new"));
}

/// Cancelling at any moment, also while the new session is being saved,
/// leaves either the file as it was or the new session, never neither.
#[tokio::test]
async fn cancelling_a_sign_in_never_loses_both_the_unreadable_file_and_the_new_session() {
    let saved = b"not-json-secret".as_slice();
    for step in 0..60 {
        let root = TempDir::new().unwrap();
        let path = root.path().join("chatgpt-session.json");
        crate::private_file::write(&path, saved, LABEL).unwrap();
        let mut server = server(200, token_response("new"), None).await;
        let session = open_session(&root, &server.issuer);
        let url = Url::parse(&session.begin().await.unwrap()).unwrap();
        callback(&url, &parameter(&url, "state")).await;
        server.requests.recv().await.unwrap();
        tokio::time::sleep(Duration::from_micros(150 * step)).await;
        session.cancel();
        settled(&session).await;
        // The sign-in's task has ended once nothing else holds the session.
        tokio::time::timeout(Duration::from_secs(3), async {
            while Arc::strong_count(&session) > 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        if session.status().ready {
            assert!(Session::open(root.path()).unwrap().status().ready);
        } else {
            assert_unreadable(&session);
            assert_eq!(fs_err::read(&path).ok().as_deref(), Some(saved), "{step}");
        }
    }
}

#[tokio::test]
async fn a_failed_sign_in_leaves_an_unreadable_session_as_it_was() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("chatgpt-session.json");
    crate::private_file::write(&path, b"not-json-secret", LABEL).unwrap();
    let server = server(401, json!({}), None).await;
    let session = open_session(&root, &server.issuer);
    let url = Url::parse(&session.begin().await.unwrap()).unwrap();
    callback(&url, &parameter(&url, "state")).await;
    settled(&session).await;
    let status = session.status();
    assert!(status.requires_reauth && !status.ready, "{status:?}");
    assert!(status.error.unwrap().contains("rejected"));
    assert_eq!(fs_err::read(&path).unwrap(), b"not-json-secret");
    session.begin().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_file_others_can_read_is_not_used() {
    let root = TempDir::new().unwrap();
    let session = Session::open(root.path()).unwrap();
    seed(&session, now() + 3600).await;
    fs_err::set_permissions(
        &session.storage.path,
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_unreadable(&Session::open(root.path()).unwrap());
}

#[tokio::test]
async fn river_pilot_starts_with_a_chatgpt_session_it_cannot_read() {
    let root = TempDir::new().unwrap();
    crate::private_file::write(
        &root.path().join("chatgpt-session.json"),
        b"not-json-secret",
        LABEL,
    )
    .unwrap();
    let install = crate::app::Install {
        root: root.path().into(),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "test".into(),
    };
    let config = crate::config::Config {
        provider_source: crate::provider::Source::Defaults,
        ..Default::default()
    };
    let store = crate::store::Store::open(root.path()).unwrap();
    let state = crate::app::State::new(install, store, config, None).unwrap();
    // The provider stays listed, so Settings says to sign in again.
    let config = state.config.lock();
    let chatgpt = config
        .providers
        .iter()
        .find(|provider| provider.account() == Some(crate::oauth::CHATGPT))
        .expect("ChatGPT is listed");
    let error = state.catalog.accounts.require_ready(chatgpt).unwrap_err();
    assert!(
        error.to_string().contains("Sign in to ChatGPT again"),
        "{error}"
    );
}

#[tokio::test]
async fn stale_sign_out_removes_revoked_credentials_but_preserves_new_sessions() {
    let root = TempDir::new().unwrap();
    let session = Session::open(root.path()).unwrap();
    seed(&session, now() + 3600).await;
    {
        let mut inner = session.inner.lock();
        inner.generation += 1;
        inner.credentials = None;
    }
    session.persist(0, None).await.unwrap();
    assert!(!session.storage.path.exists());
    let replacement = serde_json::from_value::<TokenResponse>(token_response("replacement"))
        .unwrap()
        .into_stored(None)
        .unwrap();
    session.persist(1, Some(replacement)).await.unwrap();
    session.persist(0, None).await.unwrap();
    let reopened = Session::open(root.path()).unwrap();
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        token("replacement")
    );
}

#[tokio::test]
async fn refresh_without_a_rotated_refresh_token_keeps_the_existing_one() {
    let root = TempDir::new().unwrap();
    let mut response = token_response("new");
    response.as_object_mut().unwrap().remove("refresh_token");
    let server = server(200, response, None).await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    session.credentials(None).await.unwrap();
    assert_eq!(
        session
            .inner
            .lock()
            .credentials
            .as_ref()
            .unwrap()
            .refresh_token,
        "refresh-old"
    );
}

fn relay_daemon(root: &TempDir, issuer: &str) -> Arc<Session> {
    let mut daemon = Session::open(root.path()).unwrap();
    daemon.issuer = issuer.into();
    daemon.port = relay_port();
    Arc::new(daemon)
}

/// A free loopback port for a relayed sign-in, which binds and releases its
/// port across separate listeners. Ports come from below every supported
/// platform's ephemeral range (Linux 32768+, macOS 49152+), so no port-0 bind
/// or outgoing connection in a parallel test can take one between those
/// binds. The process ID spreads concurrent test processes apart. Tests that
/// use it run `in_own_process`.
fn relay_port() -> u16 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    const FIRST: usize = 20_000;
    const COUNT: usize = 12_000;
    let start = std::process::id() as usize * 16;
    loop {
        let offset = (start + NEXT.fetch_add(1, Ordering::Relaxed)) % COUNT;
        let port = u16::try_from(FIRST + offset).unwrap();
        if std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

/// Runs the relay test `name` alone in a fresh copy of this test binary and
/// returns true once it passed there, or false when this is that copy. A
/// child that another test thread is spawning holds a copy of every
/// descriptor until its exec, so in a shared process a closed listener's
/// port can stay bound when the next listener binds it.
fn in_own_process(name: &str) -> bool {
    if std::env::var("RIVER_PILOT_TEST_OWN_PROCESS").as_deref() == Ok(name) {
        return false;
    }
    let output = river_pilot_harness::fixture::without_profile(&mut std::process::Command::new(
        std::env::current_exe().unwrap(),
    ))
    .args([&format!("chatgpt::tests::{name}"), "--exact", "--nocapture"])
    .env("RIVER_PILOT_TEST_OWN_PROCESS", name)
    .output()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{name} failed in its own process:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "{name} did not run in its own process:\n{stdout}"
    );
    true
}

type Delivered = mpsc::Receiver<(String, Result<String>)>;

async fn relay(relay: &Relay, url: &Url) -> Result<Delivered> {
    let (sender, delivered) = mpsc::channel(1);
    relay
        .start(
            url.as_str(),
            Duration::from_secs(5),
            move |state, code| async move {
                let _ = sender.send((state, code)).await;
            },
        )
        .await?;
    Ok(delivered)
}

#[tokio::test]
async fn relayed_sign_in_passes_only_the_code_and_keeps_every_secret_on_the_daemon() {
    if in_own_process("relayed_sign_in_passes_only_the_code_and_keeps_every_secret_on_the_daemon") {
        return;
    }
    let root = TempDir::new().unwrap();
    let mut server = server(200, token_response("relayed"), None).await;
    let daemon = relay_daemon(&root, &server.issuer);
    assert!(
        daemon.finish_relayed("stray", "code".into()).is_err(),
        "a code with no relayed sign-in pending is refused"
    );
    let url = Url::parse(&daemon.begin_relayed().await.unwrap()).unwrap();
    assert!(daemon.status().pending);
    let desktop = Relay::default();
    let mut delivered = relay(&desktop, &url).await.unwrap();
    assert_eq!(callback(&url, "wrong-state").await, 400);
    assert_eq!(callback(&url, &parameter(&url, "state")).await, 200);
    let (state, code) = delivered.recv().await.unwrap();
    let code = code.unwrap();
    assert_eq!(
        (state.as_str(), code.as_str()),
        (parameter(&url, "state").as_str(), "test-code")
    );
    assert!(
        server.requests.try_recv().is_err(),
        "the desktop never exchanges the code"
    );
    assert!(
        daemon
            .finish_relayed("another-attempt", code.clone())
            .is_err(),
        "a code for another attempt is refused"
    );
    daemon.finish_relayed(&state, code).unwrap();
    settled(&daemon).await;
    assert!(daemon.status().ready);
    let form = server.requests.recv().await.unwrap();
    let verifier = &form
        .iter()
        .find(|(key, _)| key == "code_verifier")
        .unwrap()
        .1;
    assert_eq!(
        parameter(&url, "code_challenge"),
        crate::loopback::challenge(verifier)
    );
    assert!(!url.as_str().contains(verifier.as_str()));
    let secrets = [token("relayed"), "refresh-relayed".to_owned()];
    let status = serde_json::to_string(&daemon.status()).unwrap();
    assert!(secrets.iter().all(|secret| !status.contains(secret)));
    let files: Vec<_> = fs_err::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files, vec![daemon.storage.path.clone()]);
    #[cfg(unix)]
    assert_eq!(
        fs_err::metadata(&daemon.storage.path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn a_cancelled_relay_releases_its_port_and_a_retry_signs_in() {
    if in_own_process("a_cancelled_relay_releases_its_port_and_a_retry_signs_in") {
        return;
    }
    let root = TempDir::new().unwrap();
    let server = server(200, token_response("retry"), None).await;
    let daemon = relay_daemon(&root, &server.issuer);
    let desktop = Relay::default();
    let first = Url::parse(&daemon.begin_relayed().await.unwrap()).unwrap();
    let _abandoned = relay(&desktop, &first).await.unwrap();
    desktop.cancel().await;
    daemon.cancel();
    assert!(
        daemon
            .finish_relayed(&parameter(&first, "state"), "late".into())
            .is_err(),
        "a cancelled attempt takes no code"
    );
    let second = Url::parse(&daemon.begin_relayed().await.unwrap()).unwrap();
    assert_eq!(
        parameter(&first, "redirect_uri"),
        parameter(&second, "redirect_uri")
    );
    let mut delivered = relay(&desktop, &second)
        .await
        .expect("the cancelled attempt released the callback port");
    daemon.fail_relayed(&parameter(&first, "state"), "stale failure");
    assert!(
        daemon.status().pending,
        "a stale failure leaves the new attempt alone"
    );
    assert_eq!(callback(&second, &parameter(&second, "state")).await, 200);
    let (state, code) = delivered.recv().await.unwrap();
    daemon.finish_relayed(&state, code.unwrap()).unwrap();
    settled(&daemon).await;
    assert!(daemon.status().ready);
}

#[tokio::test]
async fn a_relay_failure_ends_the_attempt_and_shows_in_the_account_status() {
    if in_own_process("a_relay_failure_ends_the_attempt_and_shows_in_the_account_status") {
        return;
    }
    let root = TempDir::new().unwrap();
    let server = server(200, token_response("failed"), None).await;
    let session = relay_daemon(&root, &server.issuer);
    let url = Url::parse(&session.begin_relayed().await.unwrap()).unwrap();
    let busy = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, session.port)).unwrap();
    assert!(
        relay(&Relay::default(), &url).await.is_err(),
        "a busy callback port fails before any browser opens"
    );
    drop(busy);
    session.fail_relayed(
        &parameter(&url, "state"),
        "ChatGPT sign-in was not approved. Try again.",
    );
    let status = session.status();
    assert!(!status.pending && !status.signed_in);
    assert_eq!(
        status.error.as_deref(),
        Some("ChatGPT sign-in was not approved. Try again.")
    );
    assert!(
        session
            .finish_relayed(&parameter(&url, "state"), "test-code".into())
            .is_err()
    );
    assert_eq!(fs_err::read_dir(root.path()).unwrap().count(), 0);
}

/// The ChatGPT backend routes a conversation to the replica holding its
/// prompt cache by `session-id` and `thread-id`, not by the body's
/// `prompt_cache_key`: a seat request from this driver carries both, with
/// the thread's id, beside its account.
#[tokio::test]
async fn a_seat_request_names_its_thread_as_session_and_thread_id() {
    use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
    use river_pilot_harness::{
        AuthScheme, Credential, Endpoint, HttpClient, Item, ResponsesClient, RetryPolicy,
        responses::Request,
    };

    type Seen = Arc<Mutex<Vec<HeaderMap>>>;
    async fn respond(State(seen): State<Seen>, headers: HeaderMap, Json(_): Json<Value>) -> String {
        seen.lock().push(headers);
        let completed = json!({"type":"response.completed","response":{"id":"seat-response"}});
        format!("event: response.completed\ndata: {completed}\n\n")
    }

    let root = TempDir::new().unwrap();
    let session = Arc::new(Session::open(root.path()).unwrap());
    seed(&session, now() + 3600).await;
    let seen = Seen::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/responses", post(respond))
        .with_state(seen.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HttpClient::new(
        Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Session("chatgpt".into()),
        },
        RetryPolicy::default(),
    )
    .unwrap()
    .with_session(Some(session));
    let request = Request {
        model: "gpt-6.2-astra".into(),
        instructions: "be brief".into(),
        input: vec![Item::user_text("hi")],
        tools: Vec::new(),
        effort: None,
        thread: Some("thread-1".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (sink, mut events) = mpsc::channel(16);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.unwrap();
    server.abort();
    let seen = seen.lock();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["chatgpt-account-id"], "account-1");
    assert_eq!(seen[0]["session-id"], "thread-1");
    assert_eq!(seen[0]["thread-id"], "thread-1");
}

async fn scripted_server(responses: Vec<(u16, Value)>) -> Server {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        let mut queue = std::collections::VecDeque::from(responses);
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (header_end, content_length) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
                if let Some(end) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    assert!(headers.starts_with("POST /oauth/token HTTP/1.1"));
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    break (end + 4, length);
                }
            };
            while bytes.len() < header_end + content_length {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
            }
            let form = String::from_utf8_lossy(&bytes[header_end..header_end + content_length]);
            let parsed = Url::parse(&format!("http://localhost/?{form}")).unwrap();
            sender
                .send(parsed.query_pairs().into_owned().collect())
                .await
                .unwrap();
            let (status, body) = queue
                .pop_front()
                .unwrap_or((500, json!({"error": "unexpected"})));
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    Server {
        issuer,
        requests,
        task,
    }
}

#[tokio::test]
async fn a_sign_in_server_out_of_reach_is_an_outage_of_that_server() {
    let root = TempDir::new().unwrap();
    let session = open_session(&root, "http://127.0.0.1:1");
    seed(&session, 0).await;
    let error = session.credentials(None).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<CredentialError>(),
            Some(CredentialError::Unreachable { url, .. }) if url == "http://127.0.0.1:1"
        ),
        "{error:#}"
    );
    assert!(session.status().ready, "an outage keeps the session");
}

#[tokio::test]
async fn transient_refresh_failure_retries_once_and_never_marks_requires_reauth() {
    let root = TempDir::new().unwrap();
    // First two requests return 503 (initial + 1 retry), third returns 200.
    let mut server = scripted_server(vec![
        (503, json!({"error": "temporarily_unavailable"})),
        (503, json!({"error": "temporarily_unavailable"})),
        (200, token_response("recovered")),
    ])
    .await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;

    let error = session.credentials(None).await.unwrap_err().to_string();
    assert!(error.contains("503"), "{error}");
    // Initial attempt + 1 retry.
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.try_recv().is_err());

    // Session stays ready and unmarked on disk so the next attempt succeeds cleanly.
    let status = session.status();
    assert!(status.signed_in);
    assert!(status.ready);
    assert!(!status.requires_reauth);
    let reopened = open_session(&root, &server.issuer);
    assert!(reopened.status().ready);
    assert!(!reopened.status().requires_reauth);

    // Next call succeeds once the server recovers.
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        token("recovered")
    );
    assert!(server.requests.recv().await.is_some());
}

#[tokio::test]
async fn nested_openai_refresh_refusal_code_requires_reauth_without_secret_leak() {
    let root = TempDir::new().unwrap();
    let mut server = server(
        401,
        json!({"error": {"code": "refresh_token_reused", "message": "SECRET-refresh-old"}}),
        None,
    )
    .await;
    let session = open_session(&root, &server.issuer);
    seed(&session, 0).await;
    let error = session.credentials(None).await.unwrap_err().to_string();
    assert!(error.contains("Sign in"), "{error}");
    assert!(!error.contains("SECRET"), "{error}");
    assert!(session.status().requires_reauth);
    assert!(!session.status().ready);
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.try_recv().is_err());
}

#[tokio::test]
async fn persisted_requires_reauth_session_recovers_on_next_use_when_refresh_succeeds() {
    let root = TempDir::new().unwrap();
    let mut server = server(200, token_response("healed"), None).await;
    let seeded = open_session(&root, &server.issuer);
    seed(&seeded, 0).await;
    let mut stored = seeded.inner.lock().credentials.clone().unwrap();
    stored.requires_reauth = true;
    seeded.persist(0, Some(stored)).await.unwrap();

    // Reopening from disk simulates upgrading with a session previously poisoned by a blip.
    let reopened = open_session(&root, &server.issuer);
    assert!(reopened.status().signed_in);
    assert!(reopened.status().requires_reauth);
    assert!(!reopened.status().ready);

    // One automatic recovery refresh succeeds and clears requires_reauth in memory and on disk.
    assert!(reopened.try_recover(false).await.unwrap());
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.try_recv().is_err());
    assert!(reopened.status().ready);
    assert!(!reopened.status().requires_reauth);
    assert!(reopened.status().error.is_none());
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        token("healed")
    );
    let persisted = open_session(&root, &server.issuer);
    assert!(persisted.status().ready);
    assert!(!persisted.status().requires_reauth);
}

#[tokio::test]
async fn persisted_requires_reauth_session_stays_blocked_when_recovery_is_refused() {
    let root = TempDir::new().unwrap();
    let mut server = scripted_server(vec![
        (400, json!({"error": "invalid_grant"})),
        (400, json!({"error": "invalid_grant"})),
        (200, token_response("explicit-retry")),
    ])
    .await;
    let seeded = open_session(&root, &server.issuer);
    seed(&seeded, 0).await;
    let mut stored = seeded.inner.lock().credentials.clone().unwrap();
    stored.requires_reauth = true;
    seeded.persist(0, Some(stored)).await.unwrap();

    let reopened = open_session(&root, &server.issuer);
    // Automatic recovery tries once and keeps requires_reauth on definitive refusal.
    assert!(!reopened.try_recover(false).await.unwrap());
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.try_recv().is_err());
    assert!(reopened.status().requires_reauth);
    assert!(!reopened.status().ready);

    // A second automatic recovery attempt does not hit the server again.
    assert!(!reopened.try_recover(false).await.unwrap());
    assert!(server.requests.try_recv().is_err());

    // Pressing "Try again" (explicit = true) attempts one refresh and keeps requires_reauth on refusal.
    assert!(!reopened.try_recover(true).await.unwrap());
    assert!(server.requests.recv().await.is_some());
    assert!(server.requests.try_recv().is_err());
    assert!(reopened.status().requires_reauth);

    // When the server accepts a later explicit "Try again", recovery clears the flag.
    assert!(reopened.try_recover(true).await.unwrap());
    assert!(server.requests.recv().await.is_some());
    assert!(reopened.status().ready);
    assert!(!reopened.status().requires_reauth);
}

#[tokio::test]
async fn concurrent_automatic_recovery_callers_wait_for_in_flight_refresh_and_both_succeed() {
    let root = TempDir::new().unwrap();
    let (release, pause) = oneshot::channel();
    let mut server = server(200, token_response("shared-healed"), Some(pause)).await;
    let seeded = open_session(&root, &server.issuer);
    seed(&seeded, 0).await;
    let mut stored = seeded.inner.lock().credentials.clone().unwrap();
    stored.requires_reauth = true;
    seeded.persist(0, Some(stored)).await.unwrap();

    let reopened = open_session(&root, &server.issuer);
    assert!(reopened.status().can_retry);
    let first = tokio::spawn({
        let s = Arc::clone(&reopened);
        async move { s.try_recover(false).await.unwrap() }
    });
    // Wait until the first caller has sent its refresh request and is paused in flight.
    assert!(server.requests.recv().await.is_some());

    // A second automatic caller arriving while recovery is in flight waits for it
    // instead of returning false early and rejecting the turn.
    let second = tokio::spawn({
        let s = Arc::clone(&reopened);
        async move { s.try_recover(false).await.unwrap() }
    });
    tokio::task::yield_now().await;
    assert!(
        !second.is_finished(),
        "second caller must wait on in-flight recovery"
    );

    release.send(()).unwrap();
    assert!(first.await.unwrap());
    assert!(second.await.unwrap());
    // Strictly one HTTP refresh request was issued for both callers.
    assert!(server.requests.try_recv().is_err());
    assert!(reopened.status().ready);
    assert!(!reopened.status().requires_reauth);
    assert!(!reopened.status().can_retry);
}
