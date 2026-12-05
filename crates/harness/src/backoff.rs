//! Shared per-account backoff and pause coordination across concurrent clients
//! and agent threads.
//!
//! Keeps parallel threads using the same provider account from causing a retry
//! storm when the server enforces per-account concurrency, request-rate, or
//! per-pod limits, and suppresses hammering while a provider reports its
//! inference service is paused.

use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::{sync::Notify, time::Instant};

use crate::responses::{MAX_BACKOFF, jitter, spread};

/// Default cooldown during which sibling callers fail fast after a service
/// reports inference is paused (`service_paused`).
pub const DEFAULT_PAUSE_COOLDOWN: Duration = Duration::from_secs(30);

/// Default spacing between probes emerging from a shared backoff window so
/// concurrent waiters do not wake and send requests in lockstep.
pub const DEFAULT_PROBE_PACE: Duration = Duration::from_millis(250);

/// Whether a transient busy / rate-limit refusal is scoped to this account or
/// to the provider service / network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyScope {
    /// Per-account concurrency or request-rate limit.
    Account,
    /// Per-pod, upstream pool, or service-level busy capacity.
    Service,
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
        scope: BusyScope,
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

#[derive(Debug)]
struct State {
    generation: u64,
    /// Monotonically incremented when a pause or terminal refusal notice is
    /// observed (`record_paused`, `record_refusal`).
    refusal_generation: u64,
    /// Highest `refusal_generation` cleared by a non-stale `record_success`.
    recovered_generation: u64,
    busy_until: Option<Instant>,
    pace_until: Option<Instant>,
    busy_since: Option<SystemTime>,
    last_busy_at: Option<Instant>,
    busy_streak: u32,
    busy_scope: BusyScope,
    busy_reason: String,
    paused_until: Option<Instant>,
    paused_message: Option<String>,
    paused_generation: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            generation: 0,
            refusal_generation: 0,
            recovered_generation: 0,
            busy_until: None,
            pace_until: None,
            busy_since: None,
            last_busy_at: None,
            busy_streak: 0,
            busy_scope: BusyScope::Account,
            busy_reason: String::new(),
            paused_until: None,
            paused_message: None,
            paused_generation: 0,
        }
    }
}

impl State {
    /// Decays stale busy state if no busy refusal arrived for at least
    /// `MAX_BACKOFF` after `busy_until` and `pace_until` elapsed (for instance,
    /// after a stopped or failed turn with no subsequent `2xx`).
    fn decay_stale_busy(&mut self, now: Instant) {
        if self.busy_until.is_some_and(|until| until > now)
            || self.pace_until.is_some_and(|until| until > now)
        {
            return;
        }
        let reference = self
            .busy_until
            .into_iter()
            .chain(self.pace_until)
            .chain(self.last_busy_at)
            .max();
        if reference.is_some_and(|at| now.saturating_duration_since(at) >= MAX_BACKOFF) {
            self.busy_until = None;
            self.pace_until = None;
            self.busy_since = None;
            self.last_busy_at = None;
            self.busy_streak = 0;
            self.busy_reason.clear();
        }
    }
}

/// Coordinates rate-limit backoff and pause suppression for one provider
/// account (or standalone provider) across all concurrent threads.
pub struct SharedBackoff {
    state: Mutex<State>,
    paused_notify: Notify,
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
            pause_cooldown,
            probe_pace,
        }
    }

    /// Checks whether this account is currently paused or backed off before a
    /// caller sends an HTTP request.
    pub fn before_attempt(&self) -> Gate {
        let now = Instant::now();
        let mut state = self.state.lock();
        if let Some(until) = state.paused_until {
            if until > now {
                return Gate::Paused {
                    message: state.paused_message.clone().unwrap_or_default(),
                    refusal_generation: state.paused_generation,
                };
            }
            state.paused_until = None;
            state.paused_message = None;
            state.paused_generation = 0;
        }
        state.decay_stale_busy(now);
        if let Some(until) = state.busy_until {
            if until > now {
                let remaining = until.saturating_duration_since(now);
                let stagger_span = (remaining / 4)
                    .max(self.probe_pace)
                    .min(Duration::from_secs(2));
                let stagger = stagger_span.mul_f64(spread());
                let since = state.busy_since.unwrap_or_else(SystemTime::now);
                return Gate::Wait {
                    delay: remaining + stagger,
                    since,
                    scope: state.busy_scope,
                    reason: state.busy_reason.clone(),
                };
            }
            state.busy_until = None;
        }
        if let Some(until) = state.pace_until {
            if until > now {
                let remaining = until.saturating_duration_since(now);
                let stagger = self.probe_pace.mul_f64(spread());
                let since = state.busy_since.unwrap_or_else(SystemTime::now);
                return Gate::Wait {
                    delay: remaining + stagger,
                    since,
                    scope: state.busy_scope,
                    reason: state.busy_reason.clone(),
                };
            }
            state.pace_until = None;
        }
        // When emerging from an active busy period, pace subsequent sibling
        // callers briefly so one probe checks the server first instead of all
        // queued threads firing in the same millisecond.
        if state.busy_since.is_some() && !self.probe_pace.is_zero() {
            state.pace_until = Some(now + self.probe_pace);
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
    /// state.generation` while `busy_until` is still in the future) share the
    /// active backoff wave instead of multiplying the streak.
    pub fn record_rate_limit(
        &self,
        attempt_generation: u64,
        after: Option<Duration>,
        base_delay: Duration,
        scope: BusyScope,
        reason: String,
    ) -> RateLimitRecord {
        let now = Instant::now();
        let mut state = self.state.lock();
        if let Some(until) = state.paused_until {
            if until > now {
                return RateLimitRecord::Paused {
                    message: state.paused_message.clone().unwrap_or_default(),
                    refusal_generation: state.paused_generation,
                };
            }
            state.paused_until = None;
            state.paused_message = None;
            state.paused_generation = 0;
        }
        state.decay_stale_busy(now);

        let same_wave = state.generation != attempt_generation
            && state.busy_until.is_some_and(|until| until > now);
        if !same_wave {
            state.generation = state.generation.wrapping_add(1);
            state.busy_streak = state.busy_streak.saturating_add(1);
        }
        let since = *state.busy_since.get_or_insert_with(SystemTime::now);
        state.last_busy_at = Some(now);
        let streak = state.busy_streak.max(1);
        let floor = match after {
            Some(after) => after.max(self.probe_pace),
            None => base_delay
                .saturating_mul(1 << (streak - 1).min(16))
                .min(MAX_BACKOFF)
                .mul_f64(0.5),
        };
        let target = now + floor;
        state.busy_until = Some(
            state
                .busy_until
                .map_or(target, |existing| existing.max(target)),
        );
        state.pace_until = None;
        state.busy_scope = scope;
        state.busy_reason = reason;

        let shared_remaining = state
            .busy_until
            .expect("busy_until just set")
            .saturating_duration_since(now);
        let wait = match after {
            Some(after) => {
                let base = shared_remaining.max(after);
                let spread_cap = (base / 4).max(self.probe_pace.min(Duration::from_secs(1)));
                let jitter_span = if base.is_zero() {
                    Duration::from_secs(1)
                } else {
                    spread_cap.max(Duration::from_secs(1).min(base))
                };
                base + jitter_span.mul_f64(spread())
            }
            None => {
                let step = base_delay
                    .saturating_mul(1 << (streak - 1).min(16))
                    .min(MAX_BACKOFF);
                shared_remaining.max(step.mul_f64(jitter()))
            }
        };
        RateLimitRecord::Wait { delay: wait, since }
    }

    /// Records that inference is paused (`service_paused`), starting the shared
    /// cooldown and waking any sibling callers currently sleeping in backoff so
    /// they exit immediately without sending another request. Returns the
    /// recorded `refusal_generation`.
    pub fn record_paused(&self, message: String) -> u64 {
        let now = Instant::now();
        let refusal_generation = {
            let mut state = self.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.refusal_generation = state.refusal_generation.wrapping_add(1);
            state.busy_until = None;
            state.pace_until = None;
            state.busy_since = None;
            state.last_busy_at = None;
            state.busy_streak = 0;
            state.busy_reason.clear();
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
        state.refusal_generation = state.refusal_generation.wrapping_add(1);
        state.refusal_generation
    }

    /// Clears active backoff/pause state once an attempt from the current
    /// generation completes successfully, ignoring stale completions from
    /// before a newer refusal or pause arrived.
    pub fn record_success(&self, attempt_generation: u64) {
        let mut state = self.state.lock();
        if state.generation != attempt_generation {
            return;
        }
        state.recovered_generation = state.refusal_generation;
        state.busy_until = None;
        state.pace_until = None;
        state.busy_since = None;
        state.last_busy_at = None;
        state.busy_streak = 0;
        state.busy_reason.clear();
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
        let now = Instant::now();
        let state = self.state.lock();
        state.busy_until.is_some_and(|until| until > now)
            || state.pace_until.is_some_and(|until| until > now)
    }

    /// Whether this account is currently inside a shared pause cooldown.
    pub fn is_paused(&self) -> bool {
        let now = Instant::now();
        self.state
            .lock()
            .paused_until
            .is_some_and(|until| until > now)
    }

    /// Sleeps for `wait`, returning early if another caller records a service
    /// pause while this task is waiting.
    pub async fn sleep_or_paused(&self, wait: Duration) {
        let notified = self.paused_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_paused() {
            return;
        }
        tokio::select! {
            biased;
            () = notified => {}
            () = tokio::time::sleep(wait) => {}
        }
    }
}
