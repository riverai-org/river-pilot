use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use futures_util::FutureExt;
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::{
    pr::{Event, Fetched, Quota, Read},
    pr_poller::{Pollers, Source, Timing, next_delay},
    pr_tests::{conflicting, snapshot},
};

const URL: &str = "https://github.com/river-pilot/repo/pull/7";

fn timing() -> Timing {
    Timing {
        base: Duration::from_millis(40),
        idle_max: Duration::from_millis(320),
        error_max: Duration::from_millis(200),
        min_gap: Duration::from_millis(10),
        read_timeout: Duration::from_secs(5),
    }
}

fn quota(remaining: u64, resets_in: Duration) -> Quota {
    Quota {
        remaining,
        limit: 5000,
        reset: Instant::now() + resets_in,
    }
}

type Reply = Arc<dyn Fn(&str) -> Result<Fetched> + Send + Sync>;

/// A `Source` that counts batched reads and PRs read. Each PR read takes
/// the next of `replies`, repeating the last.
struct Fake {
    batches: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    quota: Quota,
    delay: Arc<Mutex<Duration>>,
    /// PRs too long for the batched page, read alone after `alone_delay`.
    alone: Arc<Mutex<Vec<String>>>,
    alone_delay: Duration,
    /// PRs whose finishing work, such as a required-checks lookup, is slow.
    slow_finish: Arc<Mutex<Vec<String>>>,
    /// Delays for the next finishing reads, in order, ahead of other rules.
    finish_delays: Arc<Mutex<VecDeque<Duration>>>,
}

impl Fake {
    fn new(replies: Vec<Reply>, quota: Quota) -> Self {
        Self {
            batches: Arc::default(),
            reads: Arc::default(),
            replies: Arc::new(Mutex::new(replies.into())),
            quota,
            delay: Arc::default(),
            alone: Arc::default(),
            alone_delay: Duration::from_millis(800),
            slow_finish: Arc::default(),
            finish_delays: Arc::default(),
        }
    }

    fn pollers(&self) -> Pollers {
        Pollers::new(self.source(), timing())
    }

    fn source(&self) -> Source {
        let (batches, reads) = (self.batches.clone(), self.reads.clone());
        let replies = self.replies.clone();
        let delay = self.delay.clone();
        let (alone, slow_finish) = (self.alone.clone(), self.slow_finish.clone());
        let finish_delays = self.finish_delays.clone();
        let alone_delay = self.alone_delay;
        let quota = self.quota;
        Source {
            fetch: Box::new(move |_, urls| {
                batches.fetch_add(1, Ordering::SeqCst);
                let alone = alone.lock().clone();
                let answers: Vec<_> = urls
                    .iter()
                    .map(|url| {
                        if alone.contains(url) {
                            Read::Alone
                        } else {
                            Read::Page(Box::new(serde_json::Value::Null))
                        }
                    })
                    .collect();
                let delay = *delay.lock();
                Box::pin(async move {
                    tokio::time::sleep(delay).await;
                    answers
                })
            }),
            finish: Box::new(move |_, url, page| {
                reads.fetch_add(1, Ordering::SeqCst);
                let result = {
                    let mut replies = replies.lock();
                    let reply = if replies.len() > 1 {
                        replies.pop_front().unwrap()
                    } else {
                        replies.front().unwrap().clone()
                    };
                    reply(&url)
                };
                let delay = if let Some(delay) = finish_delays.lock().pop_front() {
                    delay
                } else if page.is_none() || slow_finish.lock().contains(&url) {
                    alone_delay
                } else {
                    Duration::ZERO
                };
                Box::pin(async move {
                    tokio::time::sleep(delay).await;
                    result
                })
            }),
            quota: Box::new(move |_| Box::pin(async move { Ok(quota) })),
        }
    }

    fn batches(&self) -> usize {
        self.batches.load(Ordering::SeqCst)
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

fn open(quota: Option<Quota>) -> Reply {
    Arc::new(move |url| {
        let mut snapshot = snapshot();
        snapshot.url = url.to_owned();
        Ok(Fetched { snapshot, quota })
    })
}

fn merged() -> Reply {
    Arc::new(|url| {
        let mut merged = snapshot();
        merged.url = url.to_owned();
        merged.state = "MERGED".into();
        Ok(Fetched {
            snapshot: merged,
            quota: None,
        })
    })
}

fn rate_limited() -> Reply {
    Arc::new(|_| bail!("GraphQL: API rate limit already exceeded for user ID 23020003."))
}

async fn stopped(pollers: &Pollers) {
    let stopping = Instant::now();
    while !pollers.is_empty() {
        assert!(
            stopping.elapsed() < Duration::from_secs(5),
            "the poller stops with its last subscriber"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_reader_that_joins_an_in_flight_poll_waits_for_it_instead_of_asking_again() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    *fake.delay.lock() = Duration::from_millis(100);
    let pollers = fake.pollers();
    let _watch = pollers.subscribe("/tmp", URL);
    let first = pollers.current("/tmp", URL, Duration::from_secs(5));
    let late = async {
        while fake.batches() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        pollers.current("/tmp", URL, Duration::from_secs(5)).await
    };
    let (first, late) = tokio::join!(first, late);
    assert_eq!(first.unwrap().snapshot.url, URL);
    assert_eq!(late.unwrap().snapshot.url, URL);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        fake.batches(),
        1,
        "a reader that arrives while the poll is in flight is answered by it, and starts no second read"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn n_watchers_on_one_pr_share_one_poll() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = fake.pollers();
    let reads = (0..20).map(|_| pollers.current("/tmp", URL, Duration::from_secs(5)));
    for current in futures_util::future::join_all(reads).await {
        assert_eq!(current.unwrap().snapshot.url, URL);
    }
    assert_eq!(fake.reads(), 1, "20 concurrent readers cost one read");

    let watches = (0..10).map(|_| {
        pollers.watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_millis(400),
            |_| {},
            |error| panic!("unexpected poll error: {error}"),
        )
    });
    let before = fake.reads();
    for result in futures_util::future::join_all(watches).await {
        assert_eq!(result.unwrap()["timedOut"], true);
    }
    let polls = fake.reads() - before;
    assert!(
        (1..=6).contains(&polls),
        "10 watchers for 400ms at a 40ms base backing off cost {polls} reads, not one series each"
    );
    stopped(&pollers).await;
}

// current_thread with a paused clock: the ticker cannot run until all 11 have subscribed.
#[tokio::test(start_paused = true)]
async fn watched_prs_are_read_together_in_one_batch() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = fake.pollers();
    let urls: Vec<String> = (1..=11)
        .map(|n| format!("https://github.com/river-pilot/repo/pull/{n}"))
        .collect();
    let _subscribed: Vec<_> = urls
        .iter()
        .map(|url| pollers.subscribe("/tmp", url))
        .collect();
    let reads = urls
        .iter()
        .map(|url| pollers.current("/tmp", url, Duration::from_secs(5)));
    for (current, url) in futures_util::future::join_all(reads)
        .await
        .into_iter()
        .zip(&urls)
    {
        assert_eq!(&current.unwrap().snapshot.url, url);
    }
    assert_eq!(fake.reads(), 11);
    assert_eq!(
        fake.batches(),
        11usize.div_ceil(crate::pr::BATCH),
        "11 PRs subscribed together are read in batches of BATCH"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_asking_for_no_staleness_forces_a_read() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = fake.pollers();
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(fake.reads(), 1);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(fake.reads(), 1, "a fresh poll answers");
    pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert_eq!(fake.reads(), 2, "merge_pr's zero staleness forces a read");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_pr_backs_off() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = fake.pollers();
    let result = pollers
        .watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_millis(1000),
            |_| {},
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result["timedOut"], true);
    let polls = fake.reads();
    assert!(
        polls <= 7,
        "a 40ms base doubling to 320ms polls an unchanged PR at most 7 times in 1s, not 25: {polls}"
    );
}

#[test]
fn a_low_quota_waits_for_the_reset_and_a_reset_resumes() {
    let now = Instant::now();
    let base = Duration::from_secs(20);
    let plenty = quota(4000, Duration::from_secs(1800));
    assert_eq!(next_delay(base, Some(plenty), now), base);

    let under_half = quota(2000, Duration::from_secs(1800));
    assert_eq!(
        next_delay(base, Some(under_half), now),
        base * 2,
        "under half the hourly quota doubles the poll interval"
    );

    let under_third = quota(1200, Duration::from_secs(1800));
    assert_eq!(
        next_delay(base, Some(under_third), now),
        base * 4,
        "under a third of the hourly quota quadruples the poll interval"
    );

    let low = quota(600, Duration::from_secs(1800));
    let delay = next_delay(base, Some(low), now);
    assert!(
        (Duration::from_secs(1800)..=Duration::from_secs(1802)).contains(&delay),
        "under the floor, polling waits for the reset: {delay:?}"
    );

    let reset = Quota {
        reset: now - Duration::from_secs(1),
        ..low
    };
    assert_eq!(
        next_delay(base, Some(reset), now),
        base,
        "after the reset, polling resumes at its interval"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_low_quota_slows_polling_and_readers_get_the_cached_state_with_a_note() {
    let fake = Fake::new(
        vec![open(Some(quota(50, Duration::from_secs(3600))))],
        quota(50, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let watch = pollers.watch(
        "/tmp",
        URL,
        &[Event::Closed],
        Duration::from_millis(400),
        |_| {},
        |_| {},
    );
    let reads = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let current = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
        assert!(
            current
                .note
                .as_deref()
                .is_some_and(|note| note.contains("quota")),
            "a reader learns why its state is cached: {:?}",
            current.note
        );
    };
    let (result, ()) = tokio::join!(watch, reads);
    let result = result.unwrap();
    assert_eq!(
        fake.reads(),
        1,
        "a low quota stops further reads in the window"
    );
    assert!(
        result["throttled"]
            .as_str()
            .is_some_and(|note| note.contains("quota")),
        "{result}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_survives_rate_limit_errors_and_reports_the_change() {
    let fake = Fake::new(
        vec![
            open(None),
            rate_limited(),
            rate_limited(),
            rate_limited(),
            rate_limited(),
            merged(),
        ],
        quota(0, Duration::from_millis(50)),
    );
    let pollers = fake.pollers();
    let errors = Arc::new(AtomicUsize::new(0));
    let seen = errors.clone();
    let result = pollers
        .watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_secs(10),
            |_| {},
            move |error| {
                assert!(error.contains("rate limit"), "{error}");
                seen.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
    assert_eq!(result["events"], serde_json::json!(["closed"]));
    assert_eq!(
        errors.load(Ordering::SeqCst),
        4,
        "every failed poll is reported"
    );
    assert_eq!(fake.reads(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_success_after_a_failure_reaches_the_watcher() {
    let fake = Fake::new(
        vec![open(None), rate_limited(), open(None), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let events = Arc::new(Mutex::new(Vec::new()));
    let (polls, errors) = (events.clone(), events.clone());
    pollers
        .watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_secs(10),
            move |snapshot| polls.lock().push(format!("poll {}", snapshot.state)),
            move |_| errors.lock().push("error".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(
        *events.lock(),
        ["poll OPEN", "error", "poll OPEN", "poll MERGED"],
        "the recovered poll is recorded even though the PR did not change"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_that_returns_after_a_resolution_wakes_a_watch_that_started_conflicted() {
    let reply = |snapshot: fn() -> crate::pr::Snapshot| -> Reply {
        Arc::new(move |_| {
            Ok(Fetched {
                snapshot: snapshot(),
                quota: None,
            })
        })
    };
    let fake = Fake::new(
        vec![reply(conflicting), reply(snapshot), reply(conflicting)],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let states = Arc::new(Mutex::new(Vec::new()));
    let seen = states.clone();
    let result = pollers
        .watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_secs(10),
            move |snapshot| seen.lock().push(snapshot.conflicting()),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result["events"], serde_json::json!(["conflict"]));
    assert_eq!(*states.lock(), [true, false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_throttled_cached_snapshot_is_not_fresh() {
    let fake = Fake::new(
        vec![open(Some(quota(50, Duration::from_secs(3600))))],
        quota(50, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap()
        .fresh()
        .unwrap();
    let cached = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    let error = cached.fresh().unwrap_err();
    assert!(format!("{error:#}").contains("quota"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_outlasts_the_timeout_is_not_fresh() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = Pollers::new(
        fake.source(),
        Timing {
            read_timeout: Duration::from_millis(100),
            ..timing()
        },
    );
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap()
        .fresh()
        .unwrap();
    *fake.delay.lock() = Duration::from_millis(500);
    let late = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert!(
        late.note.is_some(),
        "a timed-out read says its state is old"
    );
    let error = late.fresh().unwrap_err();
    assert!(format!("{error:#}").contains("old"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_joining_after_a_failed_poll_does_not_record_the_cached_state() {
    let fake = Fake::new(
        vec![open(None), rate_limited()],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(pollers.current("/tmp", URL, Duration::ZERO).await.is_err());
    let polls = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(AtomicUsize::new(0));
    let (p, e) = (polls.clone(), errors.clone());
    pollers
        .watch(
            "/tmp",
            URL,
            &[Event::Closed],
            Duration::from_millis(50),
            move |_| {
                p.fetch_add(1, Ordering::SeqCst);
            },
            move |_| {
                e.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
    assert_eq!(
        polls.load(Ordering::SeqCst),
        0,
        "a baseline from before a failed poll is not a new observation"
    );
    assert!(errors.load(Ordering::SeqCst) >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn readers_that_act_on_check_jobs_refuse_a_cached_snapshot() {
    let fake = Fake::new(
        vec![open(Some(quota(50, Duration::from_secs(3600))))],
        quota(50, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .fresh("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let error = pollers
        .fresh("/tmp", URL, Duration::from_millis(5))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("old"),
        "pr_check_log must not resolve a check against stale state: {error:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_paginated_pr_does_not_hold_up_the_rest_of_its_batch() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let slow = "https://github.com/river-pilot/repo/pull/8".to_owned();
    fake.alone.lock().push(slow.clone());
    let pollers = fake.pollers();
    let _slow = pollers.subscribe("/tmp", &slow);
    let asked = Instant::now();
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "the fast PR waited {:?} for the slow one",
        asked.elapsed()
    );
    let slow = pollers
        .current("/tmp", &slow, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        slow.snapshot.url,
        "https://github.com/river-pilot/repo/pull/8"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_published_merge_outranks_a_poll_already_in_flight() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = Arc::new(fake.pollers());
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    *fake.delay.lock() = Duration::from_millis(300);
    let in_flight = {
        let pollers = pollers.clone();
        tokio::spawn(async move { pollers.current("/tmp", URL, Duration::ZERO).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut merged_pr = crate::pr_tests::snapshot();
    merged_pr.state = "MERGED".into();
    pollers.publish(URL, merged_pr, Instant::now());
    let _ = in_flight.await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let current = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        current.snapshot.state, "MERGED",
        "an OPEN read that started before the merge must not replace it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_whose_first_refresh_times_out_reports_stale_state_and_no_events() {
    let settled: Reply = Arc::new(|url| {
        let mut snapshot = snapshot();
        snapshot.url = url.to_owned();
        for check in &mut snapshot.checks {
            check.state = crate::pr::CheckState::Passed;
        }
        Ok(Fetched {
            snapshot,
            quota: None,
        })
    });
    let fake = Fake::new(vec![settled], quota(5000, Duration::from_secs(3600)));
    let pollers = Pollers::new(
        fake.source(),
        Timing {
            read_timeout: Duration::from_millis(100),
            ..timing()
        },
    );
    let _watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    *fake.delay.lock() = Duration::from_millis(500);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let result = pollers
        .watch(
            "/tmp",
            URL,
            &[Event::ChecksSettled],
            Duration::from_millis(50),
            |_| {},
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(result["events"], serde_json::json!([]), "{result}");
    assert_eq!(result["timedOut"], true);
    assert!(
        result["stale"]
            .as_str()
            .is_some_and(|note| note.contains("old")),
        "{result}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_after_the_last_one_leaves_reuses_a_fresh_cache_and_zero_staleness_reads_again() {
    let fake = Fake::new(
        vec![open(None), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let first = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(first.snapshot.state, "OPEN");
    assert_eq!(fake.reads(), 1);
    stopped(&pollers).await;

    let cached = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(cached.snapshot.state, "OPEN");
    assert_eq!(
        fake.reads(),
        1,
        "a repeat one-shot reader within max_age reuses the cached snapshot without polling"
    );

    let second = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert_eq!(
        second.snapshot.state, "MERGED",
        "asking for zero staleness still forces a fresh poll"
    );
    assert_eq!(fake.reads(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_poll_failure_invalidates_the_retained_cache_for_nonzero_max_age() {
    let fake = Fake::new(
        vec![open(None), rate_limited(), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let watch = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(fake.reads(), 1);

    // Force a failing poll while subscribed.
    assert!(pollers.current("/tmp", URL, Duration::ZERO).await.is_err());
    assert_eq!(fake.reads(), 2);

    // While still subscribed, a read with nonzero max_age must not return the
    // pre-failure cached success as fresh.
    assert!(
        pollers
            .current("/tmp", URL, Duration::from_secs(5))
            .await
            .is_err(),
        "a newer failure must not be hidden by the retained success cache while subscribed"
    );

    // After the subscription drops, a read with nonzero max_age still must not
    // serve the pre-failure cached success; it polls GitHub for fresh state.
    drop(watch);
    stopped(&pollers).await;
    let recovered = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        recovered.snapshot.state, "MERGED",
        "after a failure and subscription drop, nonzero max_age must re-poll instead of serving pre-failure cache"
    );
    assert_eq!(fake.reads(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_cache_and_failure_invalidation_are_shared_across_equivalent_pr_urls() {
    let mixed = "https://github.com/Acme/Repo/pull/7";
    let lower = "https://github.com/acme/repo/pull/7";
    let fake = Fake::new(
        vec![open(None), rate_limited(), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();

    // Cache hit across differently cased URLs preserves the caller's URL spelling.
    let first = pollers
        .current("/tmp", mixed, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(first.snapshot.url, mixed);
    stopped(&pollers).await;

    let cached_lower = pollers
        .current("/tmp", lower, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(cached_lower.snapshot.url, lower);
    assert_eq!(fake.reads(), 1, "equivalent PR URL shares the fresh cache");

    // A later failure under the lowercased URL invalidates the cached success
    // for the mixed-case attachment URL as well, even after subscription drop.
    assert!(
        pollers
            .current("/tmp", lower, Duration::ZERO)
            .await
            .is_err()
    );
    stopped(&pollers).await;
    assert_eq!(fake.reads(), 2);

    let after = pollers
        .current("/tmp", mixed, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(after.snapshot.url, mixed);
    assert_eq!(
        after.snapshot.state, "MERGED",
        "failure on lowercased URL must invalidate the mixed-case cache entry"
    );
    assert_eq!(fake.reads(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_success_finishing_after_a_newer_equivalent_url_failure_does_not_clear_the_failure()
 {
    let mixed = "https://github.com/Acme/Repo/pull/7";
    let lower = "https://github.com/acme/repo/pull/7";
    let fake = Fake::new(
        vec![open(None), rate_limited(), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    // Delay the first (older) read so the second (newer) failing read settles
    // first, then let the older success complete.
    fake.finish_delays
        .lock()
        .extend([Duration::from_millis(300), Duration::ZERO, Duration::ZERO]);
    let pollers = Arc::new(fake.pollers());

    let older = {
        let pollers = pollers.clone();
        tokio::spawn(async move { pollers.current("/tmp", mixed, Duration::from_secs(5)).await })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        pollers
            .current("/tmp", lower, Duration::from_secs(5))
            .await
            .is_err(),
        "the newer poll on the lowercased URL fails while the older mixed-case read is in flight"
    );
    assert_eq!(older.await.unwrap().unwrap().snapshot.state, "OPEN");
    stopped(&pollers).await;
    assert_eq!(fake.reads(), 2);

    let after = pollers
        .current("/tmp", mixed, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        after.snapshot.state, "MERGED",
        "the older success must not overwrite the newer failure in the retained cache"
    );
    assert_eq!(fake.reads(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_populates_the_cache_without_an_active_subscriber() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let pollers = fake.pollers();
    let mut merged_pr = crate::pr_tests::snapshot();
    merged_pr.url = URL.to_owned();
    merged_pr.state = "MERGED".into();
    pollers.publish(URL, merged_pr, Instant::now());
    let current = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(current.snapshot.state, "MERGED");
    assert_eq!(fake.reads(), 0, "published state answers from cache");
}

#[tokio::test(start_paused = true)]
async fn a_refused_batch_reads_the_quota_once() {
    let quota_calls = Arc::new(AtomicUsize::new(0));
    let counted = quota_calls.clone();
    let low = quota(0, Duration::from_secs(3600));
    let source = Source {
        fetch: Box::new(|_, urls| {
            Box::pin(async move {
                urls.into_iter()
                    .map(|_| Read::Refused("GraphQL: API rate limit exceeded".into()))
                    .collect()
            })
        }),
        finish: Box::new(|_, _, _| {
            Box::pin(async { unreachable!("refused batch never finishes") })
        }),
        quota: Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(low) })
        }),
    };
    let pollers = Pollers::new(source, timing());
    let urls: Vec<String> = (1..=6)
        .map(|n| format!("https://github.com/river-pilot/repo/pull/{n}"))
        .collect();
    let reads = urls
        .iter()
        .map(|url| pollers.current("/tmp", url, Duration::from_secs(5)));
    for result in futures_util::future::join_all(reads).await {
        assert!(result.is_err());
    }
    assert_eq!(
        quota_calls.load(Ordering::SeqCst),
        1,
        "a refused batch of 6 PRs queries the GraphQL quota once, not once per PR"
    );
    assert!(pollers.quota_paused());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_required_checks_lookup_does_not_hold_up_its_batch() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let slow = "https://github.com/river-pilot/repo/pull/8".to_owned();
    fake.slow_finish.lock().push(slow.clone());
    let pollers = fake.pollers();
    let _slow = pollers.subscribe("/tmp", &slow);
    let asked = Instant::now();
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "the fast PR waited {:?} for the slow one's lookup",
        asked.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_subscribed_while_another_paginates_reads_at_once() {
    let fake = Fake::new(vec![open(None)], quota(5000, Duration::from_secs(3600)));
    let slow = "https://github.com/river-pilot/repo/pull/8".to_owned();
    fake.alone.lock().push(slow.clone());
    let pollers = fake.pollers();
    let _slow = pollers.subscribe("/tmp", &slow);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let asked = Instant::now();
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "a new PR waited {:?} for another PR's pagination",
        asked.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_for_a_dropped_subscription_never_reaches_its_replacement() {
    let fake = Fake::new(
        vec![open(None), merged()],
        quota(5000, Duration::from_secs(3600)),
    );
    fake.slow_finish.lock().push(URL.to_owned());
    let pollers = fake.pollers();
    let first = pollers.subscribe("/tmp", URL);
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(first);
    let _second = pollers.subscribe("/tmp", URL);
    let current = pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        current.snapshot.state, "MERGED",
        "the abandoned OPEN read settled into the new subscription"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_a_cached_pr_learns_when_another_pr_reports_a_low_quota() {
    let other = "https://github.com/river-pilot/repo/pull/8";
    let by_url: Reply = Arc::new(move |url| {
        let mut snapshot = snapshot();
        snapshot.url = url.to_owned();
        let left = if url == other { 50 } else { 5000 };
        Ok(Fetched {
            snapshot,
            quota: Some(quota(left, Duration::from_secs(3600))),
        })
    });
    let fake = Fake::new(vec![by_url], quota(50, Duration::from_secs(3600)));
    let pollers = Pollers::new(
        fake.source(),
        Timing {
            base: Duration::from_secs(30),
            idle_max: Duration::from_secs(240),
            read_timeout: Duration::from_secs(3),
            ..timing()
        },
    );
    let _a = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    let _b = pollers.subscribe("/tmp", other);
    pollers
        .current("/tmp", other, Duration::from_secs(5))
        .await
        .unwrap();
    let asked = Instant::now();
    let cached = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "the reader waited {:?} instead of getting cached state",
        asked.elapsed()
    );
    assert!(
        cached
            .note
            .as_deref()
            .is_some_and(|note| note.contains("quota")),
        "{:?}",
        cached.note
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_discarded_read_still_shares_its_low_quota_with_the_replacement() {
    let fake = Fake::new(
        vec![
            open(Some(quota(50, Duration::from_secs(3600)))),
            open(Some(quota(5000, Duration::from_secs(3600)))),
        ],
        quota(50, Duration::from_secs(3600)),
    );
    fake.finish_delays
        .lock()
        .extend([Duration::from_millis(600), Duration::ZERO]);
    let pollers = Pollers::new(
        fake.source(),
        Timing {
            base: Duration::from_secs(30),
            idle_max: Duration::from_secs(240),
            read_timeout: Duration::from_secs(3),
            ..timing()
        },
    );
    let first = pollers.subscribe("/tmp", URL);
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(first);
    let _second = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap()
        .fresh()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    let asked = Instant::now();
    let cached = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "the reader waited {:?} although the shared quota is low",
        asked.elapsed()
    );
    assert!(
        cached
            .note
            .as_deref()
            .is_some_and(|note| note.contains("quota")),
        "{:?}",
        cached.note
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn no_poll_starts_during_a_low_quota_pause_even_for_a_new_subscription() {
    let fake = Fake::new(
        vec![
            open(Some(quota(50, Duration::from_millis(400)))),
            open(Some(quota(5000, Duration::from_secs(3600)))),
        ],
        quota(5000, Duration::from_secs(3600)),
    );
    let pollers = fake.pollers();
    let a = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(fake.reads(), 1);

    let other = "https://github.com/river-pilot/repo/pull/8";
    let _b = pollers.subscribe("/tmp", other);
    let asked = Instant::now();
    let Err(error) = pollers.current("/tmp", other, Duration::from_secs(5)).await else {
        panic!("a PR with nothing cached gets an error during the pause");
    };
    assert!(
        asked.elapsed() < Duration::from_millis(200),
        "a reader of an unpolled PR waited {:?} during the pause",
        asked.elapsed()
    );
    assert!(format!("{error:#}").contains("paused"), "{error:#}");
    drop(a);
    let cached = pollers.current("/tmp", URL, Duration::ZERO).await.unwrap();
    assert!(
        cached
            .note
            .as_deref()
            .is_some_and(|note| note.contains("paused")),
        "a cached PR still answers with a pause note after its subscription drops: {:?}",
        cached.note
    );
    assert!(
        cached.fresh().is_err(),
        "a paused cached snapshot is not fresh"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fake.reads(), 1, "no poll starts before the reset");

    tokio::time::sleep(Duration::from_millis(1400)).await;
    let after = pollers
        .current("/tmp", other, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(after.snapshot.url, other);
    assert!(fake.reads() >= 2, "polling resumes after the reset");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_during_a_pause_returns_at_once_with_or_without_cached_state() {
    let fake = Fake::new(
        vec![open(Some(quota(50, Duration::from_secs(3600))))],
        quota(50, Duration::from_secs(3600)),
    );
    let pollers = Pollers::new(
        fake.source(),
        Timing {
            read_timeout: Duration::from_secs(30),
            ..timing()
        },
    );
    let _cached = pollers.subscribe("/tmp", URL);
    pollers
        .current("/tmp", URL, Duration::from_secs(5))
        .await
        .unwrap();
    for _ in 0..20 {
        let cached = pollers
            .current("/tmp", URL, Duration::ZERO)
            .now_or_never()
            .expect("a cached read returns on its first poll during the pause")
            .unwrap();
        assert!(
            cached
                .note
                .as_deref()
                .is_some_and(|note| note.contains("paused"))
        );
        let unpolled = pollers
            .current(
                "/tmp",
                "https://github.com/river-pilot/repo/pull/8",
                Duration::ZERO,
            )
            .now_or_never()
            .expect("an unpolled read returns on its first poll during the pause");
        assert!(unpolled.is_err(), "a PR with no state gets the pause error");
    }
    assert_eq!(fake.reads(), 1, "no poll starts during the pause");
}
