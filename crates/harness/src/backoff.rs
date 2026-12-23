//! Shared per-account backoff and pause coordination across concurrent clients
//! and agent threads.
//!
//! Keeps parallel threads using the same provider account from causing a retry
//! storm when the server enforces per-account concurrency, request-rate, or
//! per-pod limits, and suppresses hammering while a provider reports its
//! inference service is paused.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::{sync::Notify, time::Instant};

use crate::{
    clock,
    responses::{MAX_BACKOFF, backoff_step, jitter, outage_wait, spread},
};

/// Default cooldown during which sibling callers fail fast after a service
/// reports inference is paused (`service_paused`).
pub const DEFAULT_PAUSE_COOLDOWN: Duration = Duration::from_secs(30);

/// Default spacing between probes emerging from a shared backoff window so
/// concurrent waiters do not wake and send requests in lockstep.
pub const DEFAULT_PROBE_PACE: Duration = Duration::from_millis(250);

/// Whether a transient busy / rate-limit refusal is scoped to this account or
/// to the provider service / network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyScope {
    /// Per-account concurrency or request-rate limit.
    #[default]
    Account,
    /// Per-pod, upstream pool, or service-level busy capacity.
    Service,
}

/// How long a thread waiting on another's probe of a service that is down
/// sleeps before it looks again; the probe's outcome wakes it sooner.
pub const OUTAGE_PROBE_HOLD: Duration = Duration::from_secs(20);

/// The one request asking whether a service that was down is back. The
/// other threads wait until it is answered, fails, or is dropped.
#[derive(Debug)]
pub struct Probe {
    answered: AtomicBool,
    wake: Arc<Notify>,
    /// The generation it went out at: its answer says nothing about a
    /// failure recorded after it.
    generation: u64,
}

impl Probe {
    /// Answered, and no failure recorded since it went out.
    fn recovered(&self, down: &Wave) -> bool {
        self.answered.load(Ordering::Acquire) && self.generation >= down.generation
    }
}

impl Probe {
    /// The service answered the probe with anything but unavailable: it is
    /// back, whatever the answer says.
    pub(crate) fn answered(&self) {
        self.answered.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }
}

/// What a shared wait is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveKind {
    /// The service is busy or rate limits this account.
    Busy(BusyScope),
    /// The service is unavailable or cannot be reached: one caller at a time
    /// probes it, the rest wait.
    Down,
}

/// Decision returned by [`SharedBackoff::before_attempt`] before a caller
/// opens a network request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    /// No active backoff or pause; proceed with the attempt tagged by
    /// `generation`.
    Proceed { generation: u64 },
    /// Another caller on the same account already recorded a backoff window or
    /// just dispatched a probe; wait `delay` before trying again.
    Wait {
        delay: Duration,
        since: SystemTime,
        wave: WaveKind,
        reason: String,
    },
    /// Another caller recently observed `service_paused`; fail fast without
    /// hitting the network.
    Paused {
        message: String,
        refusal_generation: u64,
    },
}

/// Outcome of recording a rate-limit or busy refusal on [`SharedBackoff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RateLimitRecord {
    /// Wait `delay` before the next attempt; `since` is when this busy period
    /// began.
    Wait { delay: Duration, since: SystemTime },
    /// A newer `service_paused` cooldown is already active on this account;
    /// stop retrying immediately instead of replacing the pause with a busy
    /// wait.
    Paused {
        message: String,
        refusal_generation: u64,
    },
}

/// One shared wait: the account's while it is busy or rate limited, or a
/// model's while it is down.
#[derive(Debug, Default)]
struct Wave {
    until: Option<Instant>,
    /// Busy only: spacing between the callers that come out of the wait.
    pace_until: Option<Instant>,
    since: Option<SystemTime>,
    last_at: Option<Instant>,
    streak: u32,
    reason: String,
    /// Down only: the request asking whether the model is back.
    probe: Option<Arc<Probe>>,
    /// Down only: the generation of its latest failure; an answer to an
    /// attempt sent before it says nothing about now.
    generation: u64,
    /// The latest deadline a server's `Retry-After` set.
    asked_until: Option<Instant>,
    /// Down only: the endpoint the latest failure could not connect to, which
    /// the gateway probe watches for a thread that gives up; `None` when the
    /// service answered (a 503).
    resume: Option<String>,
}

impl Wave {
    /// Whether no failure arrived for at least `MAX_BACKOFF` after the wait
    /// and its pacing elapsed (for instance, after a stopped or failed turn
    /// with no subsequent `2xx`), and no probe is out.
    fn stale(&self, now: Instant) -> bool {
        if self.probe.is_some()
            || self.until.is_some_and(|until| until > now)
            || self.pace_until.is_some_and(|until| until > now)
        {
            return false;
        }
        let reference = self
            .until
            .into_iter()
            .chain(self.pace_until)
            .chain(self.last_at)
            .max();
        reference.is_some_and(|at| now.saturating_duration_since(at) >= MAX_BACKOFF)
    }

    fn asked(&self, now: Instant) -> bool {
        self.asked_until.is_some_and(|until| until > now)
    }

    /// The gate for a caller arriving while this wait holds, if it does.
    fn wait(&self, now: Instant, kind: WaveKind, pace: Duration) -> Option<Gate> {
        let since = self.since.unwrap_or_else(SystemTime::now);
        let reason = self.reason.clone();
        if let Some(until) = self.until.filter(|until| *until > now) {
            let remaining = until.saturating_duration_since(now);
            let stagger = (remaining / 4).max(pace).min(Duration::from_secs(2));
            return Some(Gate::Wait {
                delay: remaining + stagger.mul_f64(spread()),
                since,
                wave: kind,
                reason,
            });
        }
        if let Some(until) = self.pace_until.filter(|until| *until > now) {
            return Some(Gate::Wait {
                delay: until.saturating_duration_since(now) + pace.mul_f64(spread()),
                since,
                wave: kind,
                reason,
            });
        }
        None
    }
}

#[derive(Debug, Default)]
struct State {
    generation: u64,
    /// The generation of the latest rate limit, pause or refusal: a success
    /// from an attempt older than it is stale.
    reset_generation: u64,
    /// Monotonically incremented when a pause or terminal refusal notice is
    /// observed (`record_paused`, `record_refusal`).
    refusal_generation: u64,
    /// Highest `refusal_generation` cleared by a non-stale `record_success`.
    recovered_generation: u64,
    busy: Wave,
    busy_scope: BusyScope,
    /// Each model that is down, by name: one model's outage holds back no
    /// other model on the account.
    down: HashMap<String, Wave>,
    paused_until: Option<Instant>,
    paused_message: Option<String>,
    paused_generation: u64,
}

/// Coordinates rate-limit backoff and pause suppression for one provider
/// account (or standalone provider) across all concurrent threads, and the
/// outages of its models.
pub struct SharedBackoff {
    state: Mutex<State>,
    paused_notify: Notify,
    /// Wakes the threads waiting on an outage when its wait changes.
    wake: Arc<Notify>,
    pause_cooldown: Duration,
    probe_pace: Duration,
}

impl Default for SharedBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedBackoff {
    pub fn new() -> Self {
        Self::with_timings(DEFAULT_PAUSE_COOLDOWN, DEFAULT_PROBE_PACE)
    }

    pub fn with_timings(pause_cooldown: Duration, probe_pace: Duration) -> Self {
        Self {
            state: Mutex::new(State::default()),
            paused_notify: Notify::new(),
            wake: Arc::default(),
            pause_cooldown,
            probe_pace,
        }
    }

    /// Checks whether this account is currently paused or backed off before a
    /// caller sends an HTTP request.
    pub fn before_attempt(&self) -> Gate {
        let now = clock::now();
        let mut state = self.state.lock();
        match self.gate(&mut state, now) {
            Some(gate) => gate,
            None => self.proceed(&mut state, now),
        }
    }

    /// `before_attempt` for a request to `model`: it also waits while that
    /// model is down, and returns the probe the caller becomes when it is
    /// the one to ask whether the model is back.
    pub(crate) fn begin(&self, model: &str) -> (Gate, Option<Arc<Probe>>) {
        let now = clock::now();
        let mut state = self.state.lock();
        if let Some(gate) = self.gate(&mut state, now) {
            return (gate, None);
        }
        let generation = state.generation;
        let mut probe = None;
        if let Some(down) = state.down.get_mut(model) {
            if let Some(gate) = down.wait(now, WaveKind::Down, self.probe_pace) {
                return (gate, None);
            }
            match &down.probe {
                Some(out) if out.recovered(down) => {}
                Some(out) if !out.answered.load(Ordering::Acquire) => {
                    return (
                        Gate::Wait {
                            delay: OUTAGE_PROBE_HOLD,
                            since: down.since.unwrap_or_else(SystemTime::now),
                            wave: WaveKind::Down,
                            reason: down.reason.clone(),
                        },
                        None,
                    );
                }
                // Answered, but a failure since stands: ask again.
                Some(_) | None if !down.stale(now) => {
                    let made = Arc::new(Probe {
                        answered: AtomicBool::new(false),
                        wake: self.wake.clone(),
                        generation,
                    });
                    down.probe = Some(made.clone());
                    probe = Some(made);
                }
                Some(_) | None => {}
            }
            if probe.is_none() {
                // Answered, or stale: the model is back.
                state.down.remove(model);
            }
        }
        (self.proceed(&mut state, now), probe)
    }

    /// The account's pause and busy waits.
    fn gate(&self, state: &mut State, now: Instant) -> Option<Gate> {
        if let Some(until) = state.paused_until {
            if until > now {
                return Some(Gate::Paused {
                    message: state.paused_message.clone().unwrap_or_default(),
                    refusal_generation: state.paused_generation,
                });
            }
            state.paused_until = None;
            state.paused_message = None;
            state.paused_generation = 0;
        }
        if state.busy.stale(now) {
            state.busy = Wave::default();
        }
        state
            .busy
            .wait(now, WaveKind::Busy(state.busy_scope), self.probe_pace)
    }

    /// A caller proceeds. When emerging from an active busy period, pace its
    /// siblings briefly so one probe checks the server first instead of all
    /// queued threads firing in the same millisecond; a caller that goes on
    /// to wait does not.
    fn proceed(&self, state: &mut State, now: Instant) -> Gate {
        if state.busy.since.is_some() && !self.probe_pace.is_zero() {
            state.busy.pace_until = Some(now + self.probe_pace);
        }
        Gate::Proceed {
            generation: state.generation,
        }
    }

    /// Records a rate-limit or service-busy refusal and returns the jittered
    /// wait duration for this caller plus when the busy period began.
    ///
    /// If a newer `service_paused` cooldown is active, preserves the pause and
    /// returns [`RateLimitRecord::Paused`] so stale in-flight 429/503 responses
    /// never clear a pause.
    ///
    /// Simultaneous refusals from the same wave (`attempt_generation !=
    /// state.generation` while the wait still holds) share the active backoff
    /// wave instead of multiplying the streak.
    pub fn record_rate_limit(
        &self,
        attempt_generation: u64,
        after: Option<Duration>,
        base_delay: Duration,
        scope: BusyScope,
        reason: String,
    ) -> RateLimitRecord {
        let now = clock::now();
        let mut state = self.state.lock();
        if let Some(paused) = self.paused(&mut state, now) {
            return paused;
        }
        if state.busy.stale(now) {
            state.busy = Wave::default();
        }
        let same_wave = state.generation != attempt_generation
            && state.busy.until.is_some_and(|until| until > now);
        if !same_wave {
            state.generation = state.generation.wrapping_add(1);
            state.reset_generation = state.generation;
            state.busy.streak = state.busy.streak.saturating_add(1);
        }
        state.busy_scope = scope;
        let busy = &mut state.busy;
        let since = *busy.since.get_or_insert_with(SystemTime::now);
        busy.last_at = Some(now);
        busy.pace_until = None;
        busy.reason = reason;
        let exp_step = backoff_step(base_delay, busy.streak.max(1));
        let exp_floor = exp_step.mul_f64(0.5);
        let floor = match after {
            Some(after) => {
                busy.asked_until = busy.asked_until.max(Some(now + after));
                exp_floor.max(after).max(self.probe_pace)
            }
            None => exp_floor,
        };
        let until = busy
            .until
            .map_or(now + floor, |until| until.max(now + floor));
        busy.until = Some(until);
        let shared_remaining = until.saturating_duration_since(now);
        let exp_wait = shared_remaining.max(exp_step.mul_f64(jitter()));
        let delay = match after {
            Some(after) => {
                let base = shared_remaining.max(after);
                let spread_cap = (base / 4).max(self.probe_pace.min(Duration::from_secs(1)));
                let jitter_span = if base.is_zero() {
                    Duration::from_secs(1)
                } else {
                    spread_cap.max(Duration::from_secs(1).min(base))
                };
                exp_wait.max(base + jitter_span.mul_f64(spread()))
            }
            None => exp_wait,
        };
        RateLimitRecord::Wait { delay, since }
    }

    /// Records that `model` is unavailable or cannot be reached, and returns
    /// this caller's wait: exponential backoff with full jitter, at least any
    /// `Retry-After`. Every caller for the model waits out the same window,
    /// so one request at a time asks whether it is back.
    pub fn record_outage(
        &self,
        model: &str,
        attempt_generation: u64,
        after: Option<Duration>,
        base_delay: Duration,
        reason: String,
        resume: Option<String>,
    ) -> RateLimitRecord {
        let now = clock::now();
        let mut state = self.state.lock();
        if let Some(paused) = self.paused(&mut state, now) {
            return paused;
        }
        let generation = state.generation;
        let down = state.down.entry(model.to_owned()).or_default();
        if down.stale(now) {
            *down = Wave::default();
        }
        let same_wave =
            generation != attempt_generation && down.until.is_some_and(|until| until > now);
        if !same_wave {
            down.streak = down.streak.saturating_add(1);
        }
        let since = *down.since.get_or_insert_with(SystemTime::now);
        down.last_at = Some(now);
        // A probe in flight stays the probe: only its own request ends it
        // (`end_probe`), not another's failure arriving late.
        down.reason = reason;
        down.resume = resume;
        if let Some(after) = after {
            down.asked_until = down.asked_until.max(Some(now + after));
        }
        let target = now + outage_wait(base_delay, down.streak.max(1), after);
        let until = down.until.map_or(target, |until| until.max(target));
        down.until = Some(until);
        if !same_wave {
            state.generation = state.generation.wrapping_add(1);
            let generation = state.generation;
            if let Some(down) = state.down.get_mut(model) {
                down.generation = generation;
            }
        }
        drop(state);
        self.wake.notify_waiters();
        RateLimitRecord::Wait {
            delay: until.saturating_duration_since(now),
            since,
        }
    }

    /// The pause a record must not replace, clearing one that has ended.
    fn paused(&self, state: &mut State, now: Instant) -> Option<RateLimitRecord> {
        if let Some(until) = state.paused_until {
            if until > now {
                return Some(RateLimitRecord::Paused {
                    message: state.paused_message.clone().unwrap_or_default(),
                    refusal_generation: state.paused_generation,
                });
            }
            state.paused_until = None;
            state.paused_message = None;
            state.paused_generation = 0;
        }
        None
    }

    /// The current generation, for a caller that tries without waiting for
    /// the gate (its outage window is spent).
    pub(crate) fn generation(&self) -> u64 {
        self.state.lock().generation
    }

    /// Ends `probe` of `model` once its request is done or dropped:
    /// answered, the outage is over; otherwise another caller probes next.
    pub(crate) fn end_probe(&self, model: &str, probe: &Arc<Probe>) {
        let mut state = self.state.lock();
        let Some(down) = state.down.get_mut(model).filter(|down| {
            down.probe
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, probe))
        }) else {
            return;
        };
        if probe.recovered(down) {
            state.down.remove(model);
        } else {
            // Still down as far as anyone knows, or a failure recorded since
            // the probe went out stands: the next caller probes.
            down.probe = None;
            down.last_at = Some(clock::now());
        }
        drop(state);
        self.wake.notify_waiters();
    }

    /// `model` answered an attempt of `attempt_generation`: unless the
    /// attempt predates its latest failure, it is back.
    pub(crate) fn record_answer(&self, model: &str, attempt_generation: u64) {
        let mut state = self.state.lock();
        if state
            .down
            .get(model)
            .is_some_and(|down| attempt_generation >= down.generation)
        {
            state.down.remove(model);
            drop(state);
            self.wake.notify_waiters();
        }
    }

    /// Whether a server's `Retry-After` still holds back every caller for
    /// `model`.
    pub(crate) fn asked_to_wait(&self, model: &str) -> bool {
        let now = clock::now();
        let state = self.state.lock();
        state.busy.asked(now) || state.down.get(model).is_some_and(|down| down.asked(now))
    }

    /// The endpoint the gateway probe should watch for a thread that gives up
    /// on `model`'s outage without sending: set when the latest failure could
    /// not connect, `None` when the service answered.
    pub(crate) fn resume_url(&self, model: &str) -> Option<String> {
        let state = self.state.lock();
        state.down.get(model).and_then(|down| down.resume.clone())
    }

    /// Records that inference is paused (`service_paused`), starting the shared
    /// cooldown and waking any sibling callers currently sleeping in backoff so
    /// they exit immediately without sending another request. Returns the
    /// recorded `refusal_generation`.
    pub fn record_paused(&self, message: String) -> u64 {
        let now = clock::now();
        let refusal_generation = {
            let mut state = self.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.reset_generation = state.generation;
            state.refusal_generation = state.refusal_generation.wrapping_add(1);
            state.busy = Wave::default();
            state.paused_until = Some(now + self.pause_cooldown);
            state.paused_message = Some(message);
            state.paused_generation = state.refusal_generation;
            state.refusal_generation
        };
        self.paused_notify.notify_waiters();
        refusal_generation
    }

    /// Records a terminal refusal (such as `blocked` or `client_required`) so
    /// an earlier in-flight stream finishing afterwards cannot withdraw the
    /// newer Needs-you notice. Returns the recorded `refusal_generation`.
    pub fn record_refusal(&self) -> u64 {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.reset_generation = state.generation;
        state.refusal_generation = state.refusal_generation.wrapping_add(1);
        state.refusal_generation
    }

    /// Clears active backoff/pause state once an attempt from the current
    /// generation completes successfully, ignoring stale completions from
    /// before a newer refusal or pause arrived.
    pub fn record_success(&self, attempt_generation: u64) {
        let mut state = self.state.lock();
        if attempt_generation < state.reset_generation {
            return;
        }
        state.recovered_generation = state.refusal_generation;
        state.busy = Wave::default();
        state.paused_until = None;
        state.paused_message = None;
        state.paused_generation = 0;
    }

    /// Whether a pause or refusal recorded on this account has not yet been
    /// superseded by a non-stale successful completion.
    pub fn has_unrecovered_refusal(&self) -> bool {
        let state = self.state.lock();
        state.refusal_generation > state.recovered_generation
    }

    /// Whether `refusal_generation` is still the latest recorded refusal on
    /// this gate and has neither recovered nor been superseded by a newer
    /// refusal or pause.
    pub fn is_refusal_current(&self, refusal_generation: u64) -> bool {
        let state = self.state.lock();
        refusal_generation > 0
            && state.refusal_generation == refusal_generation
            && state.refusal_generation > state.recovered_generation
    }

    /// Whether this account is currently inside a shared rate-limit/busy
    /// backoff window (used by background polls such as usage-limit meters to
    /// avoid burning request budget while the account is throttled).
    pub fn is_busy(&self) -> bool {
        let now = clock::now();
        let state = self.state.lock();
        let held = |wave: &Wave| {
            wave.until.is_some_and(|until| until > now)
                || wave.pace_until.is_some_and(|until| until > now)
                || wave.probe.is_some()
        };
        held(&state.busy) || state.down.values().any(held)
    }

    /// Whether this account is currently inside a shared pause cooldown.
    pub fn is_paused(&self) -> bool {
        let now = clock::now();
        self.state
            .lock()
            .paused_until
            .is_some_and(|until| until > now)
    }

    /// Sleeps for `wait`, returning early if another caller records a service
    /// pause while this task is waiting.
    pub async fn sleep_or_paused(&self, wait: Duration) {
        self.sleep(wait, false).await;
    }

    /// `sleep_or_paused`, also returning early when a probe of a service
    /// that was down ends or a shared wait changes: for a caller waiting on
    /// the shared gate, which it asks again on waking.
    pub(crate) async fn sleep(&self, wait: Duration, shared: bool) {
        let notified = self.paused_notify.notified();
        let woken = self.wake.notified();
        tokio::pin!(notified, woken);
        notified.as_mut().enable();
        if shared {
            woken.as_mut().enable();
        }
        if self.is_paused() {
            return;
        }
        tokio::select! {
            biased;
            () = notified => {}
            () = woken, if shared => {}
            () = clock::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn record_rate_limit_enforces_exponential_floor_with_short_retry_after() {
        let shared = SharedBackoff::new();
        let base_delay = Duration::from_millis(500);
        let mut delays = Vec::new();
        let mut sibling_waits = Vec::new();

        for _ in 0..8 {
            let Gate::Proceed { generation } = shared.before_attempt() else {
                panic!("expected Proceed after advancing past previous window");
            };
            let RateLimitRecord::Wait { delay, .. } = shared.record_rate_limit(
                generation,
                Some(Duration::from_secs(1)),
                base_delay,
                BusyScope::Service,
                "HTTP 429".into(),
            ) else {
                panic!("expected Wait");
            };
            let Gate::Wait {
                delay: sibling_delay,
                ..
            } = shared.before_attempt()
            else {
                panic!("expected sibling Wait while backoff window is active");
            };
            delays.push(delay);
            sibling_waits.push(sibling_delay);
            // Advance just past the caller's wait (which is strictly > busy_until)
            // without hitting MAX_BACKOFF idle decay.
            tokio::time::advance(delay + Duration::from_millis(1)).await;
        }

        assert!(
            delays[0] > Duration::from_secs(1) && delays[0] <= Duration::from_secs(2),
            "wave 1 stays crisp: {delays:?}"
        );
        assert!(
            delays[3] > Duration::from_secs(2) && delays[3] <= Duration::from_secs(4),
            "wave 4 ramps past Retry-After: 1: {delays:?}"
        );
        assert!(
            sibling_waits[3] > Duration::from_secs(2),
            "shared busy_until enforces exponential floor for sibling callers: {sibling_waits:?}"
        );
        assert!(
            delays[7] > Duration::from_secs(30) && delays[7] <= MAX_BACKOFF,
            "wave 8 reaches MAX_BACKOFF band without exceeding cap: {delays:?}"
        );
        assert!(
            sibling_waits[7] > Duration::from_secs(30),
            "wave 8 shared floor reaches 30s for siblings: {sibling_waits:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn record_rate_limit_honours_larger_retry_after_and_none_fallback() {
        let base_delay = Duration::from_millis(500);

        // Retry-After: 30 is respected with positive jitter and shared floor >= 30s.
        let shared = SharedBackoff::new();
        let RateLimitRecord::Wait { delay, .. } = shared.record_rate_limit(
            0,
            Some(Duration::from_secs(30)),
            base_delay,
            BusyScope::Account,
            "HTTP 429".into(),
        ) else {
            panic!("expected Wait");
        };
        assert!(
            delay > Duration::from_secs(30) && delay <= Duration::from_millis(37_500),
            "{delay:?}"
        );
        let Gate::Wait {
            delay: sibling_delay,
            ..
        } = shared.before_attempt()
        else {
            panic!("expected sibling Wait");
        };
        assert!(sibling_delay > Duration::from_secs(30), "{sibling_delay:?}");

        // Retry-After: 90 (> MAX_BACKOFF) is still honoured without capping at MAX_BACKOFF.
        let shared_long = SharedBackoff::new();
        let RateLimitRecord::Wait { delay: long, .. } = shared_long.record_rate_limit(
            0,
            Some(Duration::from_secs(90)),
            base_delay,
            BusyScope::Account,
            "HTTP 429".into(),
        ) else {
            panic!("expected Wait");
        };
        assert!(
            long > Duration::from_secs(90) && long <= Duration::from_millis(112_500),
            "{long:?}"
        );

        // Missing Retry-After uses plain exponential backoff capped at MAX_BACKOFF.
        let shared_none = SharedBackoff::new();
        let mut none_delays = Vec::new();
        for _ in 0..8 {
            let Gate::Proceed { generation } = shared_none.before_attempt() else {
                panic!("expected Proceed");
            };
            let RateLimitRecord::Wait { delay, .. } = shared_none.record_rate_limit(
                generation,
                None,
                base_delay,
                BusyScope::Account,
                "HTTP 429".into(),
            ) else {
                panic!("expected Wait");
            };
            none_delays.push(delay);
            tokio::time::advance(delay + Duration::from_millis(1)).await;
        }
        assert!(
            none_delays[0] > Duration::from_millis(250)
                && none_delays[0] <= Duration::from_millis(500),
            "{none_delays:?}"
        );
        assert!(
            none_delays[7] > Duration::from_secs(30) && none_delays[7] <= MAX_BACKOFF,
            "{none_delays:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_keeps_a_rate_limits_retry_after() {
        let shared = SharedBackoff::new();
        let RateLimitRecord::Wait { .. } = shared.record_rate_limit(
            0,
            Some(Duration::from_secs(60)),
            Duration::from_millis(500),
            BusyScope::Account,
            "HTTP 429".into(),
        ) else {
            panic!("expected Wait");
        };
        let _ = shared.record_outage(
            "m",
            0,
            None,
            Duration::from_millis(500),
            "HTTP 503".into(),
            None,
        );
        // The model's short outage wait does not lift the account's minute.
        tokio::time::advance(Duration::from_secs(5)).await;
        let (Gate::Wait { delay, wave, .. }, _) = shared.begin("m") else {
            panic!("expected Wait");
        };
        assert_eq!(wave, WaveKind::Busy(BusyScope::Account));
        assert!(delay >= Duration::from_secs(54), "{delay:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_on_an_outage_keeps_no_rate_limit_alive() {
        let shared = SharedBackoff::new();
        let base = Duration::from_millis(500);
        let _ = shared.record_rate_limit(
            0,
            Some(Duration::from_secs(5)),
            base,
            BusyScope::Account,
            "HTTP 429".into(),
        );
        tokio::time::advance(Duration::from_secs(6)).await;
        // The model goes down for a long while; its waiters ask the gate
        // again and again without sending.
        let _ = shared.record_outage(
            "m",
            shared.generation(),
            Some(Duration::from_secs(600)),
            base,
            "HTTP 503".into(),
            None,
        );
        for _ in 0..200 {
            let (gate, _) = shared.begin("m");
            assert!(
                matches!(
                    gate,
                    Gate::Wait {
                        wave: WaveKind::Down,
                        ..
                    }
                ),
                "{gate:?}"
            );
            tokio::time::advance(Duration::from_secs(2)).await;
        }
        // The old rate limit has long ended for everyone.
        assert!(matches!(shared.begin("other").0, Gate::Proceed { .. }));
        assert!(matches!(
            shared.begin("m").0,
            Gate::Wait {
                wave: WaveKind::Down,
                ..
            }
        ));
    }
}
