//! Riding out a service outage: what is retried, how long, how often, and
//! how the threads of one app share the wait. Time is tokio's paused clock,
//! so twenty minutes pass in an instant.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use reqwest::StatusCode;
use tokio::{io::AsyncWriteExt, sync::mpsc, time::Instant};

use crate::{
    SharedBackoff,
    responses::{
        MAX_BACKOFF, RequestError, Retry, RetryPolicy, StreamEvent, outage_wait, reachable,
        retry_mark, service_error, with_retries_with,
    },
};

const BASE: &str = "https://models.example";

fn status(code: u16, after: Option<Duration>) -> RequestError {
    let status = StatusCode::from_u16(code).unwrap();
    RequestError::from_status(
        status,
        "upstream connect error",
        format!("HTTP {code}"),
        after,
        BASE,
    )
}

fn policy(window: Duration) -> RetryPolicy {
    RetryPolicy {
        unreachable_window: window,
        ..RetryPolicy::default()
    }
}

/// One request against a service that answers `code` until `down` has
/// passed, then answers; each try's `RETRY_HEADER` value is kept.
async fn ride(
    policy: &RetryPolicy,
    backoff: Option<&SharedBackoff>,
    code: u16,
    down: Instant,
    marks: &std::sync::Mutex<Vec<Option<&'static str>>>,
) -> (anyhow::Result<()>, Vec<Retry>) {
    let (sink, mut events) = mpsc::channel(4096);
    let result = with_retries_with(policy, Some(&sink), backoff, None, "m", |_| async move {
        marks.lock().unwrap().push(retry_mark());
        if Instant::now() < down {
            Err(status(code, None))
        } else {
            Ok(())
        }
    })
    .await;
    drop(sink);
    let mut retries = Vec::new();
    while let Some(event) = events.recv().await {
        if let StreamEvent::Retry {
            retry: Some(retry), ..
        } = event
        {
            retries.push(retry);
        }
    }
    (result, retries)
}

#[tokio::test(start_paused = true)]
async fn a_twenty_minute_outage_is_ridden_out_and_the_request_goes_through() {
    for code in [503] {
        let start = Instant::now();
        let down = start + Duration::from_secs(20 * 60);
        let marks = std::sync::Mutex::new(Vec::new());
        let policy = policy(Duration::from_secs(30 * 60));
        let (result, retries) = ride(&policy, None, code, down, &marks).await;
        result.unwrap();
        let finished = start.elapsed();
        assert!(
            finished >= Duration::from_secs(20 * 60),
            "{code}: {finished:?}"
        );
        // Back within one longest wait of the service.
        assert!(
            finished <= Duration::from_secs(20 * 60) + MAX_BACKOFF,
            "{code}: {finished:?}"
        );
        let since = retries[0].unreachable_since.expect("an outage");
        assert!(
            retries
                .iter()
                .all(|retry| retry.unreachable_since == Some(since)
                    && retry.max_attempts == 0
                    && retry.delay <= MAX_BACKOFF)
        );
        // Full jitter averages half the 60 s cap: about forty tries in twenty
        // minutes, never one a second.
        assert!(
            (20..=120).contains(&retries.len()),
            "{code}: {}",
            retries.len()
        );
        let marks = marks.into_inner().unwrap();
        assert_eq!(marks[0], None, "a first try is no retry");
        assert!(
            marks[1..].iter().all(|mark| *mark == Some("outage")),
            "{marks:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_outage_longer_than_the_window_fails_after_a_marked_last_try() {
    let start = Instant::now();
    let window = Duration::from_secs(30 * 60);
    let marks = std::sync::Mutex::new(Vec::new());
    let (result, _) = ride(
        &policy(window),
        None,
        503,
        start + Duration::from_secs(3600),
        &marks,
    )
    .await;
    let error = result.unwrap_err();
    // Not handed to the gateway probe, which would take the 503's front
    // door answering for the service being back.
    assert!(
        matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Exhausted { outage: None, .. })
        ),
        "{error:?}"
    );
    assert!(start.elapsed() >= window && start.elapsed() < window + MAX_BACKOFF);
    let marks = marks.into_inner().unwrap();
    assert_eq!(marks.last(), Some(&Some("outage-last")));
    assert_eq!(
        marks
            .iter()
            .filter(|mark| **mark == Some("outage-last"))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn a_try_that_crosses_the_deadline_is_not_the_last_unless_it_says_so() {
    // Each try takes three minutes to fail, so tries straddle the deadline.
    let window = Duration::from_secs(30 * 60);
    let marks = std::sync::Mutex::new(Vec::new());
    let result: anyhow::Result<()> =
        with_retries_with(&policy(window), None, None, None, "m", |_| async {
            marks.lock().unwrap().push(retry_mark());
            tokio::time::sleep(Duration::from_secs(180)).await;
            Err(status(503, None))
        })
        .await;
    assert!(result.is_err());
    let marks = marks.into_inner().unwrap();
    assert_eq!(marks.last(), Some(&Some("outage-last")), "{marks:?}");
    assert_eq!(
        marks
            .iter()
            .filter(|mark| **mark == Some("outage-last"))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_probe_holds_the_other_threads_and_a_stopped_one_hands_on() {
    let shared = Arc::new(SharedBackoff::new());
    let policy = policy(Duration::from_secs(30 * 60));
    let tries = Arc::new(std::sync::Mutex::new(Vec::new()));
    // Every try hangs for five minutes before its 503.
    let run = |thread: usize| {
        let (shared, policy, tries) = (shared.clone(), policy.clone(), tries.clone());
        async move {
            with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
                tries.lock().unwrap().push((thread, Instant::now()));
                async {
                    tokio::time::sleep(Duration::from_secs(300)).await;
                    Err::<(), _>(status(503, None))
                }
            })
            .await
        }
    };
    // One thread opens the outage; four more then wait on its probes.
    let first = tokio::spawn(run(0));
    tokio::time::sleep(Duration::from_secs(301)).await;
    let others: Vec<_> = (1..5).map(|thread| tokio::spawn(run(thread))).collect();
    tokio::time::sleep(Duration::from_secs(1200)).await;
    let started = |tries: &[(usize, Instant)], from: Instant| {
        tries.iter().filter(|(_, at)| *at >= from).count()
    };
    {
        // One try at a time, each five minutes long, however many wait.
        let tries = tries.lock().unwrap();
        assert!(
            tries
                .windows(2)
                .all(|pair| pair[1].1 - pair[0].1 >= Duration::from_secs(300)),
            "{tries:?}"
        );
    }
    // Stopping the thread whose probe is in flight hands the probe on.
    let probing = tries.lock().unwrap().last().unwrap().0;
    let stopped = Instant::now();
    if probing == 0 {
        first.abort();
    } else {
        others[probing - 1].abort();
    }
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(started(&tries.lock().unwrap(), stopped), 1);
    first.abort();
    for other in others {
        other.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn windows_that_end_together_add_no_request_beside_the_probe() {
    let shared = Arc::new(SharedBackoff::new());
    let policy = policy(Duration::from_secs(10 * 60));
    let in_flight = Arc::new(AtomicU32::new(0));
    let most = Arc::new(AtomicU32::new(0));
    // Every try hangs for five minutes before its 503.
    let run = || {
        let (shared, policy) = (shared.clone(), policy.clone());
        let (in_flight, most) = (in_flight.clone(), most.clone());
        async move {
            with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
                let (in_flight, most) = (in_flight.clone(), most.clone());
                async move {
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(300)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Err::<(), _>(status(503, None))
                }
            })
            .await
        }
    };
    // One thread opens the outage; four more start together once it is known,
    // so their windows all end at the same moment, mid-probe.
    let first = tokio::spawn(run());
    tokio::time::sleep(Duration::from_secs(301)).await;
    let others: Vec<_> = (0..4).map(|_| tokio::spawn(run())).collect();
    for other in others {
        assert!(other.await.unwrap().is_err());
    }
    assert!(first.await.unwrap().is_err());
    // Never more than the one probe at a time, even as the windows ran out.
    assert_eq!(most.load(Ordering::SeqCst), 1);
}

/// A sign-in that accepts any token once refreshed: a 401 is refreshed.
struct Session;

impl crate::SessionAuth for Session {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = anyhow::Result<crate::SessionCredentials>> + Send + 'a,
        >,
    > {
        Box::pin(async {
            Ok(crate::SessionCredentials {
                access_token: "token".into(),
                headers: Vec::new(),
            })
        })
    }

    fn rejected(&self, status: StatusCode, _headers: &reqwest::header::HeaderMap) -> bool {
        status == StatusCode::UNAUTHORIZED
    }
}

#[tokio::test]
async fn a_sign_in_refreshed_mid_probe_does_not_end_the_outage() {
    use tokio::io::AsyncReadExt;
    // The probe's first answer is a 401 its sign-in refreshes; every other
    // request is a slow 503, so a thread let out early overlaps it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (in_flight, most, served) = (
        Arc::new(AtomicU32::new(0)),
        Arc::new(AtomicU32::new(0)),
        Arc::new(AtomicU32::new(0)),
    );
    let server = {
        let (in_flight, most, served) = (in_flight.clone(), most.clone(), served.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (in_flight, most, served) = (in_flight.clone(), most.clone(), served.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let _ = stream.read(&mut buf).await;
                    let reply = if served.fetch_add(1, Ordering::SeqCst) == 0 {
                        "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    } else {
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    };
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        })
    };
    let auth = Arc::new(
        crate::auth::Authorizer::new(crate::Endpoint {
            base_url: format!("http://{addr}/v1"),
            auth: crate::AuthScheme::Bearer,
            credential: crate::Credential::Session("account".into()),
        })
        .unwrap()
        .with_session(Some(Arc::new(Session))),
    );
    let url = format!("http://{addr}/v1/responses");
    let shared = Arc::new(SharedBackoff::new());
    let base = Duration::from_millis(10);
    let _ = shared.record_outage("m", 0, None, base, "HTTP 503".into(), None);
    let policy = RetryPolicy {
        base_delay: base,
        ..policy(Duration::from_secs(60))
    };
    let threads: Vec<_> = (0..3)
        .map(|_| {
            let (shared, policy, auth, url) =
                (shared.clone(), policy.clone(), auth.clone(), url.clone());
            tokio::spawn(async move {
                with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
                    let (auth, url) = (auth.clone(), url.clone());
                    async move {
                        let client = reqwest::Client::new();
                        let sent = auth.send("test", || client.post(&url), None).await?;
                        if sent.response.status() == StatusCode::SERVICE_UNAVAILABLE {
                            Err(status(503, None))
                        } else {
                            Ok(())
                        }
                    }
                })
                .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    for thread in threads {
        thread.abort();
    }
    server.abort();
    assert!(served.load(Ordering::SeqCst) >= 2);
    // Only the probe's refreshed request was out; the others kept waiting.
    assert_eq!(most.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_probe_answered_ends_the_wait_for_every_thread_at_once() {
    let shared = Arc::new(SharedBackoff::new());
    let policy = policy(Duration::from_secs(30 * 60));
    let back = Instant::now() + Duration::from_secs(600);
    let finished = Arc::new(std::sync::Mutex::new(Vec::new()));
    let runs = (0..5).map(|_| {
        let (shared, policy, finished) = (shared.clone(), policy.clone(), finished.clone());
        async move {
            with_retries_with(&policy, None, Some(&shared), None, "m", |_| async move {
                if Instant::now() < back {
                    return Err(status(503, None));
                }
                // Back: headers at once, then a long answer.
                crate::responses::observe_answer(StatusCode::OK);
                tokio::time::sleep(Duration::from_secs(120)).await;
                Ok(())
            })
            .await
            .unwrap();
            finished.lock().unwrap().push(Instant::now());
        }
    });
    futures_util::future::join_all(runs).await;
    let finished = finished.lock().unwrap();
    // No thread waits for the probe's whole answer before starting its own.
    let spread = *finished.iter().max().unwrap() - *finished.iter().min().unwrap();
    assert!(spread < Duration::from_secs(25), "{spread:?}");
}

#[tokio::test(start_paused = true)]
async fn only_retries_of_an_outage_say_so() {
    // A 503, then a rate limit, then a server error, then an answer.
    let answers = std::sync::Mutex::new(vec![
        status(500, None),
        status(429, Some(Duration::from_secs(1))),
        status(503, None),
    ]);
    let marks = std::sync::Mutex::new(Vec::new());
    let result: anyhow::Result<()> = with_retries_with(
        &policy(Duration::from_secs(1800)),
        None,
        None,
        None,
        "m",
        |_| async {
            marks.lock().unwrap().push(retry_mark());
            answers.lock().unwrap().pop().map_or(Ok(()), Err)
        },
    )
    .await;
    result.unwrap();
    assert_eq!(
        marks.into_inner().unwrap(),
        [None, Some("outage"), None, None]
    );
}

#[tokio::test(start_paused = true)]
async fn a_connection_check_neither_waits_on_an_outage_nor_marks_its_tries() {
    let shared = SharedBackoff::new();
    // Another thread found the service down.
    let _ = shared.record_outage(
        "m",
        0,
        None,
        Duration::from_secs(30),
        "HTTP 503".into(),
        None,
    );
    let marks = std::sync::Mutex::new(Vec::new());
    let start = Instant::now();
    let result: anyhow::Result<()> = with_retries_with(
        &policy(Duration::ZERO),
        None,
        Some(&shared),
        None,
        "m",
        |_| async {
            marks.lock().unwrap().push(retry_mark());
            Err(status(503, None))
        },
    )
    .await;
    assert!(result.is_err());
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    assert!(marks.into_inner().unwrap().iter().all(Option::is_none));
    // Inside a server's deadline it fails at once without sending.
    let _ = shared.record_outage(
        "m",
        0,
        Some(Duration::from_secs(60)),
        Duration::from_millis(500),
        "HTTP 503".into(),
        None,
    );
    let sent = AtomicU32::new(0);
    let result: anyhow::Result<()> = with_retries_with(
        &policy(Duration::ZERO),
        None,
        Some(&shared),
        None,
        "m",
        |_| {
            sent.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_thread_that_gives_up_leaves_the_servers_deadline_to_the_others() {
    let shared = Arc::new(SharedBackoff::new());
    let start = Instant::now();
    let tries = Arc::new(std::sync::Mutex::new(Vec::new()));
    // A thread with ten seconds of window left probes, and is told to wait a
    // minute: it gives up. Another thread, with time left, waits it out.
    let run = |window: u64, delay: u64| {
        let (shared, tries) = (shared.clone(), tries.clone());
        async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let _ = with_retries_with(
                &policy(Duration::from_secs(window)),
                None,
                Some(&shared),
                None,
                "m",
                |_| {
                    tries.lock().unwrap().push(start.elapsed());
                    async {
                        if start.elapsed() < Duration::from_secs(300) {
                            Err::<(), _>(status(503, Some(Duration::from_secs(60))))
                        } else {
                            Ok(())
                        }
                    }
                },
            )
            .await;
        }
    };
    tokio::join!(run(10, 0), run(1800, 1));
    let tries = tries.lock().unwrap();
    assert!(
        tries
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= Duration::from_secs(60)),
        "{tries:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_retry_after_longer_than_any_wait_ends_the_request() {
    for after in [
        Duration::from_secs(3 * 3600),
        Duration::from_secs(u64::MAX / 2),
    ] {
        let tries = AtomicU32::new(0);
        let shared = SharedBackoff::new();
        let result: anyhow::Result<()> = with_retries_with(
            &policy(Duration::from_secs(1800)),
            None,
            Some(&shared),
            None,
            "m",
            |_| {
                tries.fetch_add(1, Ordering::SeqCst);
                async move { Err(status(503, Some(after))) }
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(tries.load(Ordering::SeqCst), 1);
        // The others keep the server's whole deadline, up to a day.
        let (crate::responses::Gate::Wait { delay, .. }, _) = shared.begin("m") else {
            panic!("expected Wait");
        };
        let deadline = after.min(Duration::from_secs(24 * 3600));
        assert!(delay >= deadline && delay <= deadline * 2, "{delay:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn no_try_goes_out_before_a_servers_deadline() {
    // One minute of outage window, and a service that asks for two.
    let after = Some(Duration::from_secs(120));
    for shared in [None, Some(SharedBackoff::new())] {
        let start = Instant::now();
        let sent = std::sync::Mutex::new(Vec::new());
        let result: anyhow::Result<()> = with_retries_with(
            &policy(Duration::from_secs(60)),
            None,
            shared.as_ref(),
            None,
            "m",
            |_| async {
                sent.lock().unwrap().push(start.elapsed());
                Err(status(503, after))
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(sent.into_inner().unwrap(), [Duration::ZERO]);
    }
    // A thread waiting on another's outage when its window ends does not
    // send before the deadline the other was given.
    let shared = SharedBackoff::new();
    let _ = shared.record_outage(
        "m",
        0,
        after,
        Duration::from_millis(500),
        "HTTP 503".into(),
        None,
    );
    let sent = AtomicU32::new(0);
    let result: anyhow::Result<()> = with_retries_with(
        &policy(Duration::from_secs(60)),
        None,
        Some(&shared),
        None,
        "m",
        |_| {
            sent.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_siblings_answer_does_not_cut_short_an_answered_failures_delay() {
    let shared = Arc::new(SharedBackoff::new());
    let start = Instant::now();
    let tries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let failing = {
        let (shared, tries) = (shared.clone(), tries.clone());
        async move {
            let _ = with_retries_with(
                &policy(Duration::from_secs(1800)),
                None,
                Some(&shared),
                None,
                "m",
                |_| {
                    tries.lock().unwrap().push(start.elapsed());
                    async { Err::<(), _>(status(500, Some(Duration::from_secs(60)))) }
                },
            )
            .await;
        }
    };
    let answering = {
        let shared = shared.clone();
        async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            with_retries_with(
                &policy(Duration::from_secs(1800)),
                None,
                Some(&shared),
                None,
                "m",
                |_| async { Ok(()) },
            )
            .await
            .unwrap();
        }
    };
    tokio::join!(failing, answering);
    let tries = tries.lock().unwrap();
    assert!(
        tries
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= Duration::from_secs(60)),
        "{tries:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn one_models_outage_holds_back_no_other_model_on_the_account() {
    let shared = Arc::new(SharedBackoff::new());
    let start = Instant::now();
    let policy = policy(Duration::from_secs(1800));
    // One model is down for twenty minutes; meanwhile a thread on another
    // model of the same account sends a request every minute.
    let down = {
        let (shared, policy) = (shared.clone(), policy.clone());
        async move {
            with_retries_with(&policy, None, Some(&shared), None, "down", |_| async {
                if start.elapsed() < Duration::from_secs(1200) {
                    Err(status(503, None))
                } else {
                    Ok(())
                }
            })
            .await
            .unwrap();
        }
    };
    let healthy = {
        let shared = shared.clone();
        async move {
            let mut waited = Duration::ZERO;
            for _ in 0..15 {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let sent = Instant::now();
                with_retries_with(&policy, None, Some(&shared), None, "up", |_| async {
                    Ok(())
                })
                .await
                .unwrap();
                waited = waited.max(sent.elapsed());
            }
            waited
        }
    };
    let ((), waited) = tokio::join!(down, healthy);
    assert_eq!(
        waited,
        Duration::ZERO,
        "the healthy model waited {waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_late_failure_does_not_open_a_second_probe() {
    let shared = Arc::new(SharedBackoff::new());
    let policy = policy(Duration::from_secs(1800));
    let in_flight = Arc::new(AtomicU32::new(0));
    let most = Arc::new(AtomicU32::new(0));
    // Two first tries fail a minute apart; every later try takes two
    // minutes to fail.
    let run = |first: u64| {
        let (shared, policy, in_flight, most) = (
            shared.clone(),
            policy.clone(),
            in_flight.clone(),
            most.clone(),
        );
        async move {
            let tries = AtomicU32::new(0);
            let _ = with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
                let (in_flight, most) = (in_flight.clone(), most.clone());
                let slow = if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                    first
                } else {
                    120
                };
                async move {
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(slow)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Err::<(), _>(status(503, None))
                }
            })
            .await;
        }
    };
    let first = tokio::spawn(run(1));
    let late = tokio::spawn(run(61));
    tokio::time::sleep(Duration::from_secs(62)).await;
    // From here on, only one try at a time.
    most.store(in_flight.load(Ordering::SeqCst), Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(900)).await;
    assert_eq!(most.load(Ordering::SeqCst), 1);
    first.abort();
    late.abort();
}

#[tokio::test(start_paused = true)]
async fn a_503_rides_out_a_502_stops_after_four_tries_and_a_final_answer_at_once() {
    let window = Duration::from_secs(1800);
    let final_503 = || {
        let body = serde_json::json!({"error": {"code": "unavailable", "message": "m", "retryable": false}});
        service_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &body.to_string(),
            "m".into(),
            None,
        )
        .unwrap()
        .unavailable(StatusCode::SERVICE_UNAVAILABLE, BASE, true)
    };
    let count = |make: Box<dyn Fn() -> RequestError>| {
        let policy = policy(window);
        async move {
            let tries = AtomicU32::new(0);
            let start = Instant::now();
            let result: anyhow::Result<()> =
                with_retries_with(&policy, None, None, None, "m", |_| {
                    tries.fetch_add(1, Ordering::SeqCst);
                    let error = make();
                    async move { Err(error) }
                })
                .await;
            assert!(result.is_err());
            (tries.load(Ordering::SeqCst), start.elapsed())
        }
    };
    let (tries, took) = count(Box::new(|| status(503, None))).await;
    assert!(
        tries > 20 && took >= window,
        "503: {tries} tries in {took:?}"
    );
    let (tries, took) = count(Box::new(|| status(502, None))).await;
    assert!(
        tries == 4 && took < Duration::from_secs(60),
        "502: {tries} tries in {took:?}"
    );
    let (tries, _) = count(Box::new(final_503)).await;
    assert_eq!(tries, 1, "retryable: false");
}

#[tokio::test(start_paused = true)]
async fn a_probe_answered_late_keeps_a_newer_failures_deadline() {
    let shared = Arc::new(SharedBackoff::new());
    let start = Instant::now();
    let policy = policy(Duration::from_secs(1800));
    // The model went down; one thread's probe goes out at once and takes
    // a minute to come back answered.
    let _ = shared.record_outage(
        "m",
        0,
        None,
        Duration::from_millis(1),
        "HTTP 503".into(),
        None,
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (_, probe) = shared.begin("m");
    let probe = probe.expect("a probe");
    // Meanwhile another request's 503 arrives late, asking for two minutes.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let generation = shared.generation();
    let _ = shared.record_outage(
        "m",
        generation.wrapping_sub(1),
        Some(Duration::from_secs(120)),
        Duration::from_millis(500),
        "HTTP 503".into(),
        None,
    );
    tokio::time::sleep(Duration::from_secs(55)).await;
    probe.answered();
    shared.end_probe("m", &probe);
    // A third thread does not send before the deadline the late 503 set.
    let sent = Arc::new(std::sync::Mutex::new(None));
    let at = sent.clone();
    with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
        at.lock().unwrap().get_or_insert(start.elapsed());
        async { Ok(()) }
    })
    .await
    .unwrap();
    let sent = sent.lock().unwrap().unwrap();
    assert!(sent >= Duration::from_secs(125), "{sent:?}");
}

/// A server that answers every request with a 503 in the service error
/// shape, with the
/// repeatable header or without it, as an older server does; counts them.
async fn always_503(marked: bool) -> (String, Arc<AtomicU32>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = Arc::new(AtomicU32::new(0));
    let count = served.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut request = [0; 8192];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
                let body = r#"{"error":{"code":"unavailable","message":"the model service is unavailable; retry shortly","retryable":true}}"#;
                let mark = if marked { "x-repeatable: true\r\n" } else { "" };
                let response = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\n{mark}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{address}/v1"), served)
}

#[tokio::test]
async fn a_service_that_marks_its_503s_is_waited_out_only_when_marked() {
    use crate::{
        AuthScheme, Credential, Endpoint, HttpClient, ResponsesClient, dialect::Dialect,
        responses::Request,
    };
    let dialect = Dialect {
        repeatable_header: Some("x-repeatable".into()),
        ..Dialect::default()
    };
    let policy = RetryPolicy {
        base_delay: Duration::from_millis(5),
        unreachable_window: Duration::from_millis(800),
        ..RetryPolicy::default()
    };
    let request = Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![crate::Item::user_text("go")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    // An older server's 503 has no mark: four tries, as before. A newer
    // server's marked 503 is waited out, more than four tries in the window.
    for (marked, ridden) in [(false, false), (true, true)] {
        let (base_url, served) = always_503(marked).await;
        let endpoint = Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        };
        let client = HttpClient::new(endpoint, policy.clone())
            .unwrap()
            .with_dialect(dialect.clone());
        let (sink, mut events) = mpsc::channel(256);
        let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });
        assert!(client.stream(&request, sink).await.is_err());
        drain.await.unwrap();
        let served = served.load(Ordering::SeqCst);
        if ridden {
            assert!(served > 4, "marked: {served} tries");
        } else {
            assert_eq!(served, 4, "unmarked");
        }
    }
    // Without a header named, every 503 before an answer is waited out.
    let plain = Dialect::default();
    assert!(plain.repeatable(&reqwest::header::HeaderMap::new()));
    assert!(!dialect.repeatable(&reqwest::header::HeaderMap::new()));
}

#[tokio::test(start_paused = true)]
async fn errors_that_will_not_fix_themselves_fail_at_once() {
    for code in [400, 401, 403] {
        assert!(
            matches!(status(code, None), RequestError::Terminal(_)),
            "{code}"
        );
    }
    assert!(matches!(status(413, None), RequestError::ContextLimit(_)));
    let tries = AtomicU32::new(0);
    let result: anyhow::Result<()> = with_retries_with(
        &policy(Duration::from_secs(1800)),
        None,
        None,
        None,
        "m",
        |_| {
            tries.fetch_add(1, Ordering::SeqCst);
            async { Err(status(403, None)) }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(tries.load(Ordering::SeqCst), 1);
}

#[test]
fn a_503_is_unavailable_unless_its_body_says_final_or_busy_and_not_repeatable() {
    let after = Some(Duration::from_secs(7));
    assert!(matches!(
        status(503, after),
        RequestError::Unreachable { after: Some(wait), .. } if wait == Duration::from_secs(7)
    ));
    // A 500, 502 or 504 may have reached the model: it keeps the
    // answered-retry budget.
    for code in [500, 502, 504] {
        assert!(
            matches!(status(code, None), RequestError::Retryable { .. }),
            "{code}"
        );
    }
    let body = |code: &str, retryable: bool| {
        serde_json::json!({"error": {"code": code, "message": "m", "retryable": retryable}})
            .to_string()
    };
    let classify = |status: StatusCode, code, retryable| {
        service_error(status, &body(code, retryable), "m".into(), None)
            .unwrap()
            .unavailable(status, BASE, true)
    };
    assert!(matches!(
        classify(StatusCode::SERVICE_UNAVAILABLE, "unavailable", true),
        RequestError::Unreachable { .. }
    ));
    assert!(matches!(
        classify(StatusCode::BAD_GATEWAY, "upstream", true),
        RequestError::Retryable { .. }
    ));
    // `retryable: false` is final, whatever the status.
    for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::BAD_GATEWAY] {
        assert!(matches!(
            classify(status, "not_live", false),
            RequestError::Terminal(_)
        ));
    }
    // A busy 503 that may be repeated is waited out as an outage; one that
    // may not is a rate limit.
    assert!(matches!(
        classify(StatusCode::SERVICE_UNAVAILABLE, "busy", true),
        RequestError::Unreachable { .. }
    ));
    let status = StatusCode::SERVICE_UNAVAILABLE;
    assert!(matches!(
        service_error(status, &body("busy", true), "m".into(), None)
            .unwrap()
            .unavailable(status, BASE, false),
        RequestError::RateLimited { .. }
    ));
    assert!(matches!(
        classify(StatusCode::BAD_GATEWAY, "upstream_auth_failed", false),
        RequestError::Terminal(_)
    ));
    assert!(matches!(
        classify(StatusCode::INTERNAL_SERVER_ERROR, "internal", true),
        RequestError::Retryable { .. }
    ));
}

#[test]
fn outage_waits_use_full_jitter_up_to_the_cap_and_honour_retry_after() {
    let base = Duration::from_millis(500);
    let waits: Vec<_> = (0..400).map(|_| outage_wait(base, 12, None)).collect();
    assert!(
        waits
            .iter()
            .all(|wait| !wait.is_zero() && *wait <= MAX_BACKOFF)
    );
    // Spread over the whole interval, not just its upper half.
    assert!(waits.iter().any(|wait| *wait < Duration::from_secs(15)));
    assert!(waits.iter().any(|wait| *wait > Duration::from_secs(45)));
    assert!(outage_wait(base, 1, None) <= base);
    for _ in 0..100 {
        let wait = outage_wait(base, 1, Some(Duration::from_secs(90)));
        assert!(wait > Duration::from_secs(90) && wait <= Duration::from_millis(112_500));
    }
}

#[tokio::test(start_paused = true)]
async fn the_threads_of_one_app_share_one_probe_through_an_outage() {
    const THREADS: usize = 12;
    let shared = Arc::new(SharedBackoff::new());
    let start = Instant::now();
    let down = start + Duration::from_secs(20 * 60);
    let policy = policy(Duration::from_secs(30 * 60));
    let marks = std::sync::Mutex::new(Vec::new());
    let (alone, _) = ride(&policy, None, 503, down, &marks).await;
    alone.unwrap();
    let alone = marks.lock().unwrap().len();

    let start = Instant::now();
    let down = start + Duration::from_secs(20 * 60);
    let tries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let runs = (0..THREADS).map(|_| {
        let (shared, policy, tries) = (shared.clone(), policy.clone(), tries.clone());
        async move {
            with_retries_with(&policy, None, Some(&shared), None, "m", |_| {
                tries.lock().unwrap().push(Instant::now());
                async move {
                    if Instant::now() < down {
                        Err(status(503, None))
                    } else {
                        Ok(())
                    }
                }
            })
            .await
        }
    });
    for result in futures_util::future::join_all(runs).await {
        result.unwrap();
    }
    let tries = tries.lock().unwrap();
    let during: Vec<_> = tries.iter().filter(|at| **at < down).collect();
    // Each thread's first try, then about one shared probe per wait: what
    // one thread alone sends, not twelve times as much.
    assert!(
        during.len() <= THREADS + alone + alone / 2,
        "{} tries during the outage; one thread alone made {alone}",
        during.len()
    );
    assert!(start.elapsed() < Duration::from_secs(20 * 60) + MAX_BACKOFF + Duration::from_secs(25));
}

#[tokio::test]
async fn the_gateway_probe_takes_a_503_for_a_service_still_down() {
    for (code, up) in [
        (503, false),
        (502, false),
        (504, false),
        (401, true),
        (404, true),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
            let response =
                format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        assert_eq!(
            reachable(&format!("http://{address}/v1")).await,
            up,
            "{code}"
        );
    }
}

/// What the stand-in for a model service behind a gateway answers a try with.
#[derive(Clone, Copy)]
enum Answer {
    /// The edge's own 503 while it cannot route a request, as the service
    /// passes it on: its body says nothing of `retryable`, and it asks for
    /// ten seconds.
    Edge,
    /// A 503 `busy` in the service error shape, marked repeatable as a
    /// service marks one it turned away before sending it on, or unmarked.
    Busy { marked: bool },
    /// A 429 `capacity_busy`: the model pool is busy.
    CapacityBusy,
    /// The model answers.
    Answered,
}

/// Holds the paused clock still while a try is on the wire, from just before
/// it is sent until the stand-in sees its connection closed. Tokio moves a
/// paused clock on to the next timer whenever the runtime has nothing to do,
/// even while a socket's data is still on its way; on macOS a loopback
/// connect is not ready at once, so the clock would jump to the client's
/// connect timeout and every try would fail to connect. Tokio does not move
/// the clock while a blocking task runs, so each try holds one.
#[derive(Clone, Default)]
struct OnTheWire {
    holds: Arc<std::sync::Mutex<Vec<std::sync::mpsc::Sender<()>>>>,
    /// A hold that ran out before its exchange ended.
    lapsed: Arc<AtomicBool>,
}

impl OnTheWire {
    /// A try is about to be sent.
    fn hold(&self) {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        self.holds.lock().unwrap().push(done);
        let lapsed = self.lapsed.clone();
        // Bounded in real time, so a try that never reaches the stand-in
        // fails the test instead of stopping the clock for good.
        tokio::task::spawn_blocking(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                wait.recv_timeout(Duration::from_secs(10))
            {
                lapsed.store(true, Ordering::SeqCst);
            }
        });
    }

    /// A try's exchange is over: the clock may move once no other is.
    fn release(&self) {
        drop(self.holds.lock().unwrap().pop());
    }
}

/// A stand-in for the service on the paused clock: each try is answered
/// with what `script` says for the time since `start`, and ends one of
/// `wire`'s holds once the client has closed its connection. Keeps when each
/// try came.
async fn gateway(
    start: Instant,
    script: fn(Duration) -> Answer,
    wire: OnTheWire,
) -> (String, Arc<std::sync::Mutex<Vec<Duration>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let tries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = tries.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let at = start.elapsed();
            kept.lock().unwrap().push(at);
            let response = move || {
                const JSON: &str = "content-type: application/json\r\n";
                const MARK: &str = "x-repeatable: true\r\n";
                let (status, mark, body) = match script(at) {
                    Answer::Edge => (
                        "503 Service Unavailable",
                        MARK,
                        r#"{"error":{"message":"Model routing temporarily unavailable","type":"server_error","code":"model_routing_unavailable"}}"#,
                    ),
                    Answer::Busy { marked } => (
                        "503 Service Unavailable",
                        if marked { MARK } else { "" },
                        r#"{"error":{"code":"busy","message":"The service is busy; retry shortly","retryable":true,"retry_after_seconds":10}}"#,
                    ),
                    Answer::CapacityBusy => (
                        "429 Too Many Requests",
                        "",
                        r#"{"error":{"code":"capacity_busy","message":"Capacity is busy; try again shortly.","retryable":true,"retry_after_seconds":10}}"#,
                    ),
                    Answer::Answered => {
                        let body = concat!(
                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"ok\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"ok\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15}}}\n\n"
                        );
                        return format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    }
                };
                format!(
                    "HTTP/1.1 {status}\r\nretry-after: 10\r\n{JSON}{mark}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let wire = wire.clone();
            tokio::spawn(async move {
                let mut request = [0; 8192];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
                let _ = socket.write_all(response().as_bytes()).await;
                // The rest of the request, then the client's close: it has
                // read the whole answer.
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut Vec::new()).await;
                wire.release();
            });
        }
    });
    (format!("http://{address}/v1"), tries)
}

/// `threads` turns of one app at once, each one request to the stand-in
/// as the app sends it: a dialect that names the repeatable header, the
/// default retries with the thirty-minute outage window, and the account's
/// one shared backoff.
/// What each turn ended with, how long they all took, and when each try
/// came.
async fn turns(
    threads: usize,
    script: fn(Duration) -> Answer,
) -> (Vec<Result<(), String>>, Duration, Vec<Duration>) {
    use crate::{
        AuthScheme, Credential, Endpoint, HttpClient, ResponsesClient, dialect::Dialect,
        responses::Request,
    };
    let start = Instant::now();
    let wire = OnTheWire::default();
    let (base_url, tries) = gateway(start, script, wire.clone()).await;
    let client = HttpClient::new(
        Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        },
        policy(Duration::from_secs(30 * 60)),
    )
    .unwrap()
    .with_dialect(Dialect {
        repeatable_header: Some("x-repeatable".into()),
        ..Dialect::default()
    })
    .with_backoff(Some(Arc::new(SharedBackoff::new())))
    .with_preflight(Some(Arc::new({
        let wire = wire.clone();
        move || {
            wire.hold();
            Ok(())
        }
    })));
    let request = Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![crate::Item::user_text("go")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let results = futures_util::future::join_all((0..threads).map(|_| async {
        let (sink, mut events) = mpsc::channel(4096);
        let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });
        let result = client
            .stream(&request, sink)
            .await
            .map(drop)
            .map_err(|error| format!("{error:#}"));
        drain.await.unwrap();
        result
    }))
    .await;
    assert!(
        !wire.lapsed.load(Ordering::SeqCst),
        "a try's exchange with the stand-in never ended"
    );
    let tries = tries.lock().unwrap().clone();
    (results, start.elapsed(), tries)
}

/// Twelve minutes down, past the ten a rate limit is waited out for, then
/// back: well inside the thirty-minute outage window.
const DOWN: Duration = Duration::from_secs(12 * 60);

/// One turn against a service down for `DOWN` with `answer`, then back.
async fn through_outage(script: fn(Duration) -> Answer) {
    let (results, took, tries) = turns(1, script).await;
    assert!(
        results[0].is_ok(),
        "{:?} after {took:?} and {} tries",
        results[0],
        tries.len()
    );
    assert!(took >= DOWN, "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn an_edge_503_is_ridden_out_for_the_whole_outage_window() {
    through_outage(|at| {
        if at < DOWN {
            Answer::Edge
        } else {
            Answer::Answered
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_busy_503_that_may_be_repeated_is_ridden_out_for_the_whole_outage_window() {
    through_outage(|at| {
        if at < DOWN {
            Answer::Busy { marked: true }
        } else {
            Answer::Answered
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_inside_an_outage_does_not_cut_it_short() {
    // Busy at first, then down, then busy from ten minutes on until back:
    // every try past ten minutes meets the rate limit. Two threads, so one
    // also waits on the other's rate limit through the shared gate.
    let (results, took, tries) = turns(2, |at| match at.as_secs() {
        0..15 => Answer::CapacityBusy,
        _ if at >= DOWN => Answer::Answered,
        600.. => Answer::CapacityBusy,
        _ => Answer::Edge,
    })
    .await;
    assert!(
        results.iter().all(Result::is_ok),
        "{results:?} after {took:?}"
    );
    assert!(took >= DOWN, "{took:?}");
    let limited = Duration::from_secs(600)..DOWN;
    assert!(
        tries.iter().any(|at| limited.contains(at)),
        "no try met the rate limit past ten minutes: {tries:?}"
    );
}

/// One turn against a service that refuses with `answer` for longer than
/// ten minutes: the rate limit's own window ends it.
async fn refused_for_ten_minutes(script: fn(Duration) -> Answer) {
    let (results, took, tries) = turns(1, script).await;
    let error = results[0].as_ref().unwrap_err();
    assert!(error.contains("rate limited for 10m"), "{error}");
    assert!(
        took >= Duration::from_secs(600) && took < Duration::from_secs(600) + MAX_BACKOFF,
        "{took:?} and {} tries",
        tries.len()
    );
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_alone_is_waited_out_for_ten_minutes() {
    refused_for_ten_minutes(|at| {
        if at < DOWN {
            Answer::CapacityBusy
        } else {
            Answer::Answered
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_busy_503_that_may_not_be_repeated_is_waited_out_for_ten_minutes() {
    refused_for_ten_minutes(|at| {
        if at < DOWN {
            Answer::Busy { marked: false }
        } else {
            Answer::Answered
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_threads_of_one_app_wait_out_a_busy_service_together() {
    fn script(at: Duration) -> Answer {
        if at < DOWN {
            Answer::Busy { marked: true }
        } else {
            Answer::Answered
        }
    }
    let (alone, _, tries) = turns(1, script).await;
    assert!(alone[0].is_ok(), "{alone:?}");
    let alone = tries.iter().filter(|at| **at < DOWN).count();
    const THREADS: usize = 6;
    let (results, _, tries) = turns(THREADS, script).await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    // One asks whether the service is back while the others hold: each
    // thread's first try, then about what one alone sends, not six times
    // as much.
    let together = tries.iter().filter(|at| **at < DOWN).count();
    assert!(
        together <= THREADS + alone + alone / 2,
        "{together} tries from {THREADS} threads; one alone made {alone}"
    );
}
