//! What this crate's unit tests share: one process, set up before any test
//! starts.

// The unit tests here start without the profile and directories of the
// shell running them (`river_pilot_harness::fixture::PROFILE_VARIABLES`): most
// read the config directory a test build keeps for itself
// (`config::directory`), which a profile (`RIVER_PILOT_HOME`) outranks, and which
// is a folder of the process's own (`keep_settings_of_its_own`). This runs
// before `main`, so before libtest starts a thread. A test that reruns
// itself (`RIVER_PILOT_TEST_CONFIG_CASE`) keeps what its parent gave it, through
// `river_pilot_harness::fixture::without_profile`.
ctor::declarative::ctor! {
    #[ctor(unsafe)]
    fn start_without_a_profile() {
        if std::env::var_os("RIVER_PILOT_TEST_CONFIG_CASE").is_none() {
            // SAFETY: no other thread runs before `main`.
            unsafe { river_pilot_harness::fixture::unset_profile() };
        }
        // SAFETY: as above.
        unsafe { keep_settings_of_its_own() };
    }
}

/// The settings folder this process made for itself
/// (`keep_settings_of_its_own`), which it removes as it exits.
pub(crate) static OWN_SETTINGS: std::sync::OnceLock<std::path::PathBuf> =
    std::sync::OnceLock::new();

/// Gives this process a settings folder of its own when nothing names one
/// (`config::directory`: no `RIVER_PILOT_HOME`, no `RIVER_PILOT_CONFIG_DIR`, and no
/// `RIVER_PILOT_DATA_DIR` under `RIVER_PILOT_TEST_MODE`), as a test that reruns itself
/// with none is given too. Without it a test build falls back to a folder
/// named by its pid, which nothing removes: a later process given the same
/// pid read the settings an earlier one left. This one has a random name and
/// is made new, never an existing folder adopted; it is named in
/// `RIVER_PILOT_CONFIG_DIR`, and removed as the process exits (`remove_own_settings`).
/// A process killed first leaves it, and no other process ever reads it.
///
/// # Safety
///
/// As `std::env::set_var`: no other thread may read the environment while it
/// runs. It runs before `main`.
unsafe fn keep_settings_of_its_own() {
    let named = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if named("RIVER_PILOT_HOME")
        || std::env::var_os("RIVER_PILOT_CONFIG_DIR").is_some()
        || (std::env::var_os("RIVER_PILOT_TEST_MODE").is_some_and(|value| value == "1")
            && std::env::var_os("RIVER_PILOT_DATA_DIR").is_some())
    {
        return;
    }
    let folder = match tempfile::Builder::new()
        .prefix("river-pilot-core-test-config-")
        .tempdir()
    {
        Ok(folder) => folder.keep(),
        Err(error) => {
            // Tests that fell back to a shared folder could read another
            // process's settings: none runs.
            eprintln!("river-pilot-core tests: no settings folder of their own: {error}");
            std::process::abort();
        }
    };
    // SAFETY: the caller's.
    unsafe { std::env::set_var("RIVER_PILOT_CONFIG_DIR", &folder) };
    if OWN_SETTINGS.set(folder).is_ok() {
        unsafe extern "C" {
            fn atexit(cb: extern "C" fn()) -> std::ffi::c_int;
        }
        // SAFETY: `remove_own_settings` takes nothing and returns nothing,
        // as ISO C `atexit` (POSIX libc / Windows UCRT) asks.
        unsafe { atexit(remove_own_settings) };
    }
}

/// Removes this process's own settings folder (`OWN_SETTINGS`) as it exits:
/// only that one, never a folder a test named in `RIVER_PILOT_CONFIG_DIR`.
extern "C" fn remove_own_settings() {
    if let Some(folder) = OWN_SETTINGS.get() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

// A test that reads what is logged sets a subscriber for its own thread
// (`tracing::subscriber::set_default`). tracing-core caches, per log line,
// whether any subscriber wants it, when the line is first reached; while
// no more than one subscriber is registered it asks only the default of
// the thread that reached it, so a line a sibling test reached first, on a
// thread with no subscriber, is cached as wanted by none, and the reading
// test misses it. Two subscribers registered for the whole process, before
// any test starts, that want every line "sometimes" make tracing-core ask
// every registered subscriber, and never cache a line as unwanted: each
// event then asks its own thread's subscriber. They record nothing.
ctor::declarative::ctor! {
    #[ctor(unsafe)]
    fn every_log_line_asks_its_threads_subscriber() {
        for _ in 0..2 {
            // Kept for the whole process: its registration holds it weakly.
            std::mem::forget(tracing::Dispatch::new(Undecided));
        }
    }
}

/// Wants every log line "sometimes", and records none of them.
struct Undecided;

impl tracing::Subscriber for Undecided {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        false
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Process-global fan-out subscriber shared by unit tests that observe log
/// events emitted from spawned tasks across threads (where thread-local
/// `with_default` does not follow `tokio::spawn`). Installing one global
/// default avoids `set_global_default` panics when multiple such tests run
/// in the same process under `cargo test`.
struct GlobalTap {
    listeners:
        parking_lot::RwLock<Vec<(u64, std::sync::Arc<dyn tracing::Subscriber + Send + Sync>)>>,
    next_id: std::sync::atomic::AtomicU64,
    spans: std::sync::atomic::AtomicU64,
}

impl GlobalTap {
    fn global() -> &'static Self {
        static TAP: std::sync::OnceLock<&'static GlobalTap> = std::sync::OnceLock::new();
        TAP.get_or_init(|| {
            let tap: &'static GlobalTap = Box::leak(Box::new(GlobalTap {
                listeners: parking_lot::RwLock::new(Vec::new()),
                next_id: std::sync::atomic::AtomicU64::new(1),
                spans: std::sync::atomic::AtomicU64::new(1),
            }));
            tracing::subscriber::set_global_default(tap)
                .expect("no other test sets a global subscriber directly");
            tap
        })
    }

    fn snapshot(&self) -> Vec<std::sync::Arc<dyn tracing::Subscriber + Send + Sync>> {
        let listeners = self.listeners.read();
        if listeners.is_empty() {
            return Vec::new();
        }
        listeners.iter().map(|(_, sub)| sub.clone()).collect()
    }
}

impl tracing::Subscriber for &'static GlobalTap {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        self.listeners
            .read()
            .iter()
            .any(|(_, sub)| sub.enabled(metadata))
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let id = tracing::span::Id::from_u64(
            self.spans
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        for sub in self.snapshot() {
            if sub.enabled(span.metadata()) {
                let _ = sub.new_span(span);
            }
        }
        id
    }

    fn record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        for sub in self.snapshot() {
            sub.record(id, values);
        }
    }

    fn record_follows_from(&self, span: &tracing::span::Id, follows: &tracing::span::Id) {
        for sub in self.snapshot() {
            sub.record_follows_from(span, follows);
        }
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let metadata = event.metadata();
        for sub in self.snapshot() {
            if sub.enabled(metadata) && sub.event_enabled(event) {
                sub.event(event);
            }
        }
    }

    fn enter(&self, span: &tracing::span::Id) {
        for sub in self.snapshot() {
            sub.enter(span);
        }
    }

    fn exit(&self, span: &tracing::span::Id) {
        for sub in self.snapshot() {
            sub.exit(span);
        }
    }
}

/// Removes a test's listener from [`GlobalTap`] when dropped, even on panic.
pub(crate) struct GlobalSubscriberGuard {
    id: u64,
}

impl Drop for GlobalSubscriberGuard {
    fn drop(&mut self) {
        GlobalTap::global()
            .listeners
            .write()
            .retain(|(id, _)| *id != self.id);
    }
}

/// Registers `subscriber` to receive events dispatched to the process-global
/// tracing subscriber until the returned guard is dropped.
pub(crate) fn add_global_subscriber(
    subscriber: std::sync::Arc<dyn tracing::Subscriber + Send + Sync>,
) -> GlobalSubscriberGuard {
    let tap = GlobalTap::global();
    let id = tap
        .next_id
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tap.listeners.write().push((id, subscriber));
    tracing::callsite::rebuild_interest_cache();
    GlobalSubscriberGuard { id }
}
