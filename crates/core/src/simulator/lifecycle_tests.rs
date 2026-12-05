use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::simulator::android::tests::{EVENT_WAIT, wait_for};

/// The simulators a test drives: what each boot says, the boot each device is in, what was shut
/// down, and the clock a Detach timer waits on, which the test moves. Every wait ends once the
/// test's folder is gone.
struct Fake {
    dir: PathBuf,
    state: Mutex<FakeState>,
    changed: Condvar,
}

#[derive(Default)]
struct FakeState {
    /// Devices someone else started: a boot finds them on and says so.
    external: HashSet<String>,
    /// Boots that wait until they are canceled.
    held: bool,
    /// A held boot that is canceled finishes all the same, as `simctl boot` runs to its end.
    completes: bool,
    /// Boots that wait until the test opens the gate, and then start the device.
    gated: bool,
    holding: usize,
    /// The boot each device is in, and when it began.
    instances: HashMap<String, String>,
    booted_at: HashMap<String, SystemTime>,
    /// Devices whose boot cannot be told.
    unreadable: HashSet<String>,
    /// Reads of a boot that wait until the test opens the gate, and how many are waiting.
    reads_gated: bool,
    /// Per-device read gates (for interleaving two devices independently).
    gated_reads: HashSet<String>,
    reads_on: HashMap<String, usize>,
    reading: usize,
    /// The next read of a boot reads it, then waits while `held_after` is set: the device can
    /// change after it was read and before its reader goes on.
    hold_next_after: bool,
    held_after: bool,
    /// Forces the next boot's id, to test two boots falling in the same whole second.
    next_id: Option<String>,
    next: u32,
    shut: Vec<String>,
    fail_shutdown: bool,
    /// The fake clock, the delays waited for, and how far the waiters have looked.
    now: Duration,
    waits: Vec<Duration>,
    epoch: u64,
    seen: u64,
}

impl Fake {
    fn new(dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.to_owned(),
            state: Mutex::default(),
            changed: Condvar::new(),
        })
    }

    fn started_elsewhere(&self, udid: &str) {
        let mut state = self.state.lock();
        state.external.insert(udid.to_owned());
        state.next += 1;
        let instance = format!("ios-boot:{}", 9000 + state.next);
        state.instances.insert(udid.to_owned(), instance);
        state
            .booted_at
            .insert(udid.to_owned(), SystemTime::now() - Duration::from_secs(60));
    }

    /// `udid` shut down and started again outside River Pilot: a boot of its own, begun now.
    fn restarted(&self, udid: &str) {
        let mut state = self.state.lock();
        state.next += 1;
        let instance = format!("ios-boot:{}", 5000 + state.next);
        state.instances.insert(udid.to_owned(), instance);
        state.booted_at.insert(udid.to_owned(), SystemTime::now());
        self.changed.notify_all();
    }

    /// Holds every read of a boot while `held`, so the test acts while one is under way.
    fn hold_reads(&self, held: bool) {
        self.state.lock().reads_gated = held;
        self.changed.notify_all();
    }

    fn shut(&self) -> Vec<String> {
        self.state.lock().shut.clone()
    }

    fn wait_until(&self, what: &str, done: impl Fn(&FakeState) -> bool) {
        let deadline = std::time::Instant::now() + EVENT_WAIT;
        let mut state = self.state.lock();
        while !done(&state) {
            assert!(
                !self.changed.wait_until(&mut state, deadline).timed_out(),
                "never {what}"
            );
        }
    }

    /// Moves the clock on by `by`; a Detach timer looks at it at once (`seen`).
    fn advance(&self, by: Duration) {
        let mut state = self.state.lock();
        state.now += by;
        state.epoch += 1;
        self.changed.notify_all();
    }
}

impl Machine for Fake {
    fn boot(&self, udid: &str, cancel: &Cancel) -> super::Result<bool> {
        let mut state = self.state.lock();
        if state.held {
            state.holding += 1;
            self.changed.notify_all();
            while cancel.check().is_ok() && self.dir.exists() {
                self.changed.wait_for(&mut state, Duration::from_millis(10));
            }
            if !state.completes {
                // What a canceled boot started it shuts down itself, as `simulator::boot` does.
                state.shut.push(format!("canceled {udid}"));
                self.changed.notify_all();
                return Err(Error::Canceled);
            }
        }
        if state.gated {
            state.holding += 1;
            self.changed.notify_all();
            while state.gated && self.dir.exists() {
                self.changed.wait_for(&mut state, Duration::from_millis(10));
            }
        }
        if state.external.contains(udid) {
            return Ok(false);
        }
        state.next += 1;
        let instance = state
            .next_id
            .take()
            .unwrap_or_else(|| format!("ios-boot:{}", 100 + state.next));
        state.instances.insert(udid.to_owned(), instance);
        state.booted_at.insert(udid.to_owned(), SystemTime::now());
        Ok(true)
    }

    fn shutdown(&self, udid: &str, _cancel: &Cancel) -> super::Result<()> {
        let mut state = self.state.lock();
        if state.fail_shutdown {
            return Err(Error::Device("simctl shutdown failed".into()));
        }
        state.instances.remove(udid);
        state.booted_at.remove(udid);
        state.shut.push(udid.to_owned());
        self.changed.notify_all();
        Ok(())
    }

    fn instance(&self, udid: &str) -> std::result::Result<Booted, String> {
        let mut state = self.state.lock();
        *state.reads_on.entry(udid.to_owned()).or_default() += 1;
        self.changed.notify_all();
        if state.reads_gated || state.gated_reads.contains(udid) {
            state.reading += 1;
            self.changed.notify_all();
            while (state.reads_gated || state.gated_reads.contains(udid)) && self.dir.exists() {
                self.changed.wait_for(&mut state, Duration::from_millis(10));
            }
            state.reading -= 1;
            self.changed.notify_all();
        }
        let read = if state.unreadable.contains(udid) {
            Err("CoreSimulator keeps no time for its boot".to_owned())
        } else {
            state
                .instances
                .get(udid)
                .cloned()
                .ok_or_else(|| "it is not booted".to_owned())
                .map(|id| Booted {
                    id,
                    at: state.booted_at.get(udid).copied(),
                })
        };
        if std::mem::take(&mut state.hold_next_after) {
            state.reading += 1;
            self.changed.notify_all();
            while state.held_after && self.dir.exists() {
                self.changed.wait_for(&mut state, Duration::from_millis(10));
            }
            state.reading -= 1;
            self.changed.notify_all();
        }
        read
    }

    fn is_off(&self, udid: &str, _cancel: &Cancel) -> bool {
        let state = self.state.lock();
        !state.unreadable.contains(udid) && !state.instances.contains_key(udid)
    }

    fn wait(&self, delay: Duration, cancel: &Cancel) -> super::Result<()> {
        let mut state = self.state.lock();
        state.waits.push(delay);
        let deadline = state.now + delay;
        loop {
            if cancel.check().is_err() || !self.dir.exists() {
                return Err(Error::Canceled);
            }
            if state.now >= deadline {
                return Ok(());
            }
            state.seen = state.epoch;
            self.changed.notify_all();
            self.changed.wait_for(&mut state, Duration::from_millis(10));
        }
    }
}

/// Runs `call` on a thread of its own; its result is waited for with `recv_timeout(EVENT_WAIT)`,
/// so a call that never ends fails the test instead of hanging it.
fn spawned<T: Send + 'static>(
    call: impl FnOnce() -> T + Send + 'static,
) -> std::sync::mpsc::Receiver<T> {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(call());
    });
    finished
}

fn ios() -> String {
    uuid::Uuid::new_v4().to_string().to_ascii_uppercase()
}

fn window() -> String {
    format!("pane:{}", uuid::Uuid::new_v4())
}

fn setup() -> (tempfile::TempDir, Arc<Fake>, Arc<Lifecycle>) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path());
    let lifecycle = Arc::new(Lifecycle::new(dir.path(), fake.clone()));
    (dir, fake, lifecycle)
}

fn owners(lifecycle: &Lifecycle, udid: &str) -> Option<BTreeSet<String>> {
    lifecycle
        .read()
        .devices
        .get(udid)
        .map(|entry| entry.owners.clone())
}

/// A device someone else started (Xcode, Device Hub, Android Studio) is never recorded, and so
/// never shut down, whoever booted it in River Pilot and let go of it.
#[test]
fn simulator_a_device_river_pilot_did_not_start_is_never_shut_down() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.started_elsewhere(&udid);
    lifecycle
        .boot(&udid.to_ascii_lowercase(), "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
    let window = window();
    lifecycle.attach(&udid, &window, Some(1)).unwrap();
    lifecycle
        .acquire(&udid, "thread-b", &Cancel::default())
        .unwrap();
    assert!(
        lifecycle
            .release(&["thread-a".into(), "thread-b".into()])
            .is_empty()
    );
    assert!(lifecycle.window_exit(&window).is_empty());
    assert!(lifecycle.sweep(|_| true).is_empty());
    assert!(fake.shut().is_empty());

    // An Android emulator started outside River Pilot has no boot timestamp (`at: None`): `!started`
    // alone keeps it from being recorded.
    let android = "android:External_AVD";
    {
        let mut state = fake.state.lock();
        state.external.insert(android.to_owned());
        state
            .instances
            .insert(android.to_owned(), "android-pid:999".to_owned());
    }
    lifecycle
        .boot(android, "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(owners(&lifecycle, android), None);
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    assert!(fake.shut().is_empty());
}

/// A device River Pilot booted that someone shut down and started again since is in a boot of its
/// own: letting go of it forgets it and leaves it on.
#[test]
fn simulator_a_device_started_again_since_river_pilot_booted_it_stays_on() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    fake.restarted(&udid);
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    assert!(fake.shut().is_empty());
    assert_eq!(owners(&lifecycle, &udid), None);
    // A boot that finds it on (someone else's boot) does not claim it either.
    fake.started_elsewhere(&udid);
    lifecycle
        .boot(&udid, "thread-b", &Cancel::default())
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// A device stays on while any owner has it: a thread that used a device the pane booted keeps
/// it on after the window quits, and its last owner letting go shuts it down.
#[test]
fn simulator_the_last_owner_letting_go_shuts_the_device_down() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle.boot(&udid, &window, &Cancel::default()).unwrap();
    lifecycle
        .acquire(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert!(lifecycle.window_exit(&window).is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    assert_eq!(lifecycle.release(&["thread-a".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid.clone()]);
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// One window quitting never shuts down what another window, or a thread, uses; the last one
/// does. A window that quits lets go of every device it attached to.
#[test]
fn simulator_one_window_quitting_leaves_another_windows_device_on() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let (first, second) = (window(), window());
    lifecycle.boot(&udid, &first, &Cancel::default()).unwrap();
    lifecycle.attach(&udid, &second, Some(1)).unwrap();
    assert!(lifecycle.window_exit(&window()).is_empty());
    assert!(lifecycle.window_exit(&first).is_empty());
    assert!(fake.shut().is_empty());
    assert_eq!(lifecycle.window_exit(&second), vec![udid.clone()]);
    // A window that quit boots nothing more.
    let late = ios();
    assert_eq!(
        lifecycle.boot(&late, &first, &Cancel::default()),
        Err(Error::Canceled)
    );
    assert!(
        !fake.state.lock().instances.contains_key(&late),
        "it booted"
    );
    assert_eq!(fake.shut(), vec![udid]);
}

struct Silent;

impl crate::app::Events for Silent {
    fn emit(&self, _name: &str, _payload: serde_json::Value) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The thread that booted a simulator retiring shuts it down, through the hook every
/// retirement calls; a simulator a thread still running uses stays on.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_retiring_the_thread_that_booted_a_simulator_shuts_it_down() {
    let root = tempfile::tempdir().unwrap();
    let mut store = crate::store::Store::open(root.path()).unwrap();
    let thread = |store: &mut crate::store::Store| {
        let id = uuid::Uuid::new_v4().to_string();
        store
            .create(
                &id,
                "Simulator",
                crate::model::Workspace {
                    cwd: root.path().to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )
            .unwrap();
        store
            .patch(serde_json::json!({"id": id, "instructions": "Keep this thread"}))
            .unwrap();
        id
    };
    let (retiring, staying) = (thread(&mut store), thread(&mut store));
    let state = Arc::new(
        crate::app::State::new(
            crate::app::Install {
                root: root.path().to_owned(),
                resource_dir: root.path().to_owned(),
                system_config_dir: root.path().to_owned(),
                version: "test".to_owned(),
            },
            store,
            crate::config::Config::default(),
            None,
        )
        .unwrap(),
    );
    let core = crate::app::Core::new(state, Arc::new(Silent), Arc::new(crate::app::NoopPlatform));
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let (booted, used) = (ios(), ios());
    lifecycle
        .boot(&booted, &retiring, &Cancel::default())
        .unwrap();
    lifecycle.boot(&used, &staying, &Cancel::default()).unwrap();
    lifecycle
        .acquire(&used, &retiring, &Cancel::default())
        .unwrap();
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::SetPlacement {
            id: retiring.clone(),
            placement: crate::model::Placement::Retired,
        },
    )
    .await
    .unwrap();
    fake.wait_until("shut down the retired thread's simulator", |state| {
        !state.shut.is_empty()
    });
    assert_eq!(fake.shut(), vec![booted.clone()]);
    wait_for("let go of the retired thread", || {
        owners(&lifecycle, &used) == Some(BTreeSet::from([staying.clone()]))
    });
    assert_eq!(owners(&lifecycle, &booted), None);
}

/// A core on a store in `root`, and a thread maker: `kept` gives the thread something to keep
/// (instructions), so retiring it keeps it; an empty one is deleted as it retires.
fn core_in(root: &Path) -> (crate::app::Core, impl Fn(bool) -> String) {
    let store = crate::store::Store::open(root).unwrap();
    let state = Arc::new(
        crate::app::State::new(
            crate::app::Install {
                root: root.to_owned(),
                resource_dir: root.to_owned(),
                system_config_dir: root.to_owned(),
                version: "test".to_owned(),
            },
            store,
            crate::config::Config::default(),
            None,
        )
        .unwrap(),
    );
    let core = crate::app::Core::new(state, Arc::new(Silent), Arc::new(crate::app::NoopPlatform));
    let maker = core.clone();
    let cwd = root.to_string_lossy().into_owned();
    let thread = move |kept: bool| {
        let id = uuid::Uuid::new_v4().to_string();
        let mut store = maker.state.store.lock();
        store
            .create(
                &id,
                "Simulator",
                crate::model::Workspace {
                    cwd: cwd.clone(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )
            .unwrap();
        if kept {
            store
                .patch(serde_json::json!({"id": id, "instructions": "Keep this thread"}))
                .unwrap();
        }
        id
    };
    (core, thread)
}

async fn act(core: &crate::app::Core, action: crate::action::Action) {
    crate::action::dispatch(core, crate::action::Actor::User, action)
        .await
        .unwrap();
}

fn retire(id: &str) -> crate::action::Action {
    crate::action::Action::SetPlacement {
        id: id.to_owned(),
        placement: crate::model::Placement::Retired,
    }
}

/// An empty thread is deleted as it retires, and one closed is deleted too: neither reaches
/// `delegation::retired`, and both still shut down the simulator only it booted and drop it
/// from the record.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_retiring_or_closing_an_empty_thread_shuts_its_simulator_down() {
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    for close in [false, true] {
        let id = thread(false);
        let udid = ios();
        lifecycle.boot(&udid, &id, &Cancel::default()).unwrap();
        act(
            &core,
            if close {
                crate::action::Action::CloseThread {
                    id: id.clone(),
                    if_untitled: false,
                }
            } else {
                retire(&id)
            },
        )
        .await;
        assert!(
            core.state.store.lock().find_thread(&id).unwrap().is_none(),
            "the empty thread was deleted (close: {close})"
        );
        fake.wait_until("shut down the deleted thread's simulator", |state| {
            state.shut.contains(&udid)
        });
        wait_for("forget the deleted thread's simulator", || {
            owners(&lifecycle, &udid).is_none()
        });
    }
    assert!(!root.path().join(OWNED_FILE).exists());
}

/// However a thread goes (retired empty, closed, or retired and then deleted), the record never
/// goes on naming it: a device it shared with a thread still working stays on, owned by that
/// thread alone.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_a_deleted_thread_never_stays_named_in_the_record() {
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let staying = thread(true);
    let shared = ios();
    lifecycle
        .boot(&shared, &staying, &Cancel::default())
        .unwrap();
    let named = |id: &str| {
        lifecycle
            .read()
            .devices
            .values()
            .any(|entry| entry.owners.contains(id))
    };
    for way in ["retire empty", "close", "retire then delete"] {
        let id = thread(way == "retire then delete");
        let own = ios();
        lifecycle.boot(&own, &id, &Cancel::default()).unwrap();
        lifecycle.acquire(&shared, &id, &Cancel::default()).unwrap();
        assert!(named(&id));
        match way {
            "retire empty" => act(&core, retire(&id)).await,
            "close" => {
                act(
                    &core,
                    crate::action::Action::CloseThread {
                        id: id.clone(),
                        if_untitled: false,
                    },
                )
                .await;
            }
            _ => {
                act(&core, retire(&id)).await;
                act(
                    &core,
                    crate::action::Action::DeleteThread { id: id.clone() },
                )
                .await;
            }
        }
        wait_for("drop the gone thread from the record", || !named(&id));
        fake.wait_until("shut down the gone thread's own simulator", |state| {
            state.shut.contains(&own)
        });
        assert_eq!(
            owners(&lifecycle, &shared),
            Some(BTreeSet::from([staying.clone()])),
            "{way}"
        );
    }
    assert!(!fake.shut().contains(&shared));
}

/// What a test's subscriber saw: each event's level, target and fields.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<(tracing::Level, String, String)>>>);

impl tracing::Subscriber for Logged {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields<'a>(&'a mut String);
        impl tracing::field::Visit for Fields<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={value:?} ", field.name()));
            }
        }
        let mut fields = String::new();
        event.record(&mut Fields(&mut fields));
        let metadata = event.metadata();
        self.0
            .lock()
            .push((*metadata.level(), metadata.target().to_owned(), fields));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// A boot River Pilot started whose boot cannot be told is never recorded, and says so at `info`,
/// naming the device and why; a device someone else started says nothing.
#[test]
fn simulator_a_boot_that_cannot_be_recorded_says_why() {
    let (_dir, fake, lifecycle) = setup();
    let (started, elsewhere) = (ios(), ios());
    fake.started_elsewhere(&elsewhere);
    {
        let mut state = fake.state.lock();
        state.unreadable.insert(started.clone());
        state.unreadable.insert(elsewhere.clone());
    }
    let logged = Logged::default();
    tracing::subscriber::with_default(logged.clone(), || {
        lifecycle
            .boot(&started, "thread-a", &Cancel::default())
            .unwrap();
        lifecycle
            .boot(&elsewhere, "thread-a", &Cancel::default())
            .unwrap();
    });
    assert_eq!(owners(&lifecycle, &started), None);
    let said: Vec<_> = logged
        .0
        .lock()
        .iter()
        .filter(|(level, target, _)| {
            *level == tracing::Level::INFO && target == "river_pilot_core::simulator::lifecycle"
        })
        .map(|(_, _, fields)| fields.clone())
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&format!("udid=\"{started}\"")), "{said:?}");
    assert!(
        said[0].contains("reason=\"CoreSimulator keeps no time for its boot\""),
        "{said:?}"
    );
    assert!(
        said[0].contains("never shuts it down on its own"),
        "{said:?}"
    );
}

/// A device only the pane's window owns is shut down `DETACH_SHUTDOWN_DELAY` after the pane
/// detaches from it, on the clock the timer waits on, not a moment before.
#[test]
fn simulator_a_detached_device_is_shut_down_ten_minutes_later() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle.boot(&udid, &window, &Cancel::default()).unwrap();
    lifecycle.detach(&udid, &window, Some(1)).unwrap();
    fake.wait_until("wait for the Detach timer", |state| {
        state.waits == [DETACH_SHUTDOWN_DELAY] && state.seen == state.epoch
    });
    assert_eq!(DETACH_SHUTDOWN_DELAY, Duration::from_secs(600));
    fake.advance(DETACH_SHUTDOWN_DELAY - Duration::from_secs(1));
    fake.wait_until("look at the clock", |state| state.seen == state.epoch);
    assert!(fake.shut().is_empty(), "shut down before ten minutes");
    assert!(owners(&lifecycle, &udid).is_some());
    fake.advance(Duration::from_secs(1));
    fake.wait_until("shut down the detached simulator", |state| {
        !state.shut.is_empty()
    });
    assert_eq!(fake.shut(), vec![udid.clone()]);
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// Attaching again, or a thread using the device, stops the Detach timer; a thread that joins
/// a detached device makes the window let go, and its retiring shuts the device down.
#[test]
fn simulator_attaching_again_or_an_agent_stops_the_detach_timer() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle.boot(&udid, &window, &Cancel::default()).unwrap();
    lifecycle.detach(&udid, &window, Some(1)).unwrap();
    fake.wait_until("wait for the Detach timer", |state| state.waits.len() == 1);
    lifecycle.attach(&udid, &window, Some(2)).unwrap();
    fake.wait_until("end the Detach timer", |state| state.seen == state.epoch);
    fake.advance(DETACH_SHUTDOWN_DELAY * 2);
    assert!(lifecycle.timers.lock().is_empty());
    assert!(fake.shut().is_empty());

    lifecycle.detach(&udid, &window, Some(3)).unwrap();
    fake.wait_until("wait for the Detach timer", |state| state.waits.len() == 2);
    lifecycle
        .acquire(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert!(lifecycle.timers.lock().is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    fake.advance(DETACH_SHUTDOWN_DELAY * 2);
    assert!(fake.shut().is_empty());
    assert_eq!(lifecycle.release(&["thread-a".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A window's attaches and detaches of a device take effect in the order it asked: one that
/// arrives after a newer one does nothing.
#[test]
fn simulator_an_attach_or_detach_older_than_the_latest_does_nothing() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle.boot(&udid, &window, &Cancel::default()).unwrap();
    lifecycle.detach(&udid, &window, Some(6)).unwrap();
    lifecycle.attach(&udid, &window, Some(5)).unwrap();
    assert_eq!(
        lifecycle.timers.lock().len(),
        1,
        "an older attach stopped the timer"
    );
    fake.wait_until("wait for the Detach timer", |state| state.waits.len() == 1);
    fake.advance(DETACH_SHUTDOWN_DELAY);
    fake.wait_until("shut down the detached simulator", |state| {
        !state.shut.is_empty()
    });

    let other = ios();
    lifecycle.boot(&other, &window, &Cancel::default()).unwrap();
    lifecycle.attach(&other, &window, Some(8)).unwrap();
    lifecycle.detach(&other, &window, Some(7)).unwrap();
    assert!(
        lifecycle.timers.lock().is_empty(),
        "an older detach set a timer"
    );
    let entry = lifecycle.read().devices[&other].clone();
    assert_eq!(entry.detach_token, None);
    assert!(entry.owners.contains(&window));
}

/// Where another owner has the device too, a window that detaches lets go of it, and no timer
/// is set.
#[test]
fn simulator_detaching_from_a_shared_device_only_lets_the_window_go() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    lifecycle.attach(&udid, &window, Some(1)).unwrap();
    lifecycle.detach(&udid, &window, Some(2)).unwrap();
    assert!(lifecycle.timers.lock().is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    assert!(lifecycle.window_exit(&window).is_empty());
    assert!(fake.shut().is_empty());
}

/// Where the boot a device is in cannot be read, nothing proves it is still in the boot River Pilot
/// started, and it is never shut down on its own; once it reads the same boot, it is.
#[test]
fn simulator_a_device_whose_boot_cannot_be_read_is_never_shut_down() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert!(owners(&lifecycle, &udid).is_some());
    fake.state.lock().unreadable.insert(udid.clone());
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    assert!(fake.shut().is_empty(), "shut down without its boot");
    assert_eq!(owners(&lifecycle, &udid), None);

    fake.state.lock().unreadable.remove(&udid);
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(lifecycle.release(&["thread-a".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A boot whose boot cannot be read right after it started is never River Pilot's to shut down.
#[test]
fn simulator_a_boot_whose_boot_cannot_be_read_is_not_recorded() {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.state.lock().unreadable.insert(udid.clone());
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(!dir.path().join(OWNED_FILE).exists());
}

/// The record outlives the daemon: one started again (no timers, no locks, nothing under way)
/// still shuts down what a retired thread booted, but not a device started again since.
#[test]
fn simulator_after_a_restart_retiring_the_owner_still_shuts_its_device_down() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path());
    let (kept, restarted) = (ios(), ios());
    {
        let before = Arc::new(Lifecycle::new(dir.path(), fake.clone()));
        before.boot(&kept, "thread-a", &Cancel::default()).unwrap();
        before
            .boot(&restarted, "thread-a", &Cancel::default())
            .unwrap();
    }
    fake.restarted(&restarted);
    let after = Arc::new(Lifecycle::new(dir.path(), fake.clone()));
    assert!(after.owned());
    assert_eq!(after.sweep(|id| id == "thread-a"), vec![kept.clone()]);
    assert_eq!(fake.shut(), vec![kept]);
    assert!(!dir.path().join(OWNED_FILE).exists());
}

/// While a window that does not report what its pane shows (one from before this) is
/// connected, nothing is shut down on its own: not by a retirement, nor a Detach timer. Once it
/// goes, shutdowns come back.
#[test]
fn simulator_a_window_from_before_this_holds_off_every_automatic_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let older = legacy_window(root.path());
    let (retired, detached) = (ios(), ios());
    lifecycle
        .boot(&retired, "thread-a", &Cancel::default())
        .unwrap();
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    let window = window();
    lifecycle
        .boot(&detached, &window, &Cancel::default())
        .unwrap();
    lifecycle.detach(&detached, &window, Some(1)).unwrap();
    fake.wait_until("wait for the Detach timer", |state| state.waits.len() == 1);
    fake.advance(DETACH_SHUTDOWN_DELAY);
    wait_for("the Detach timer to run out", || {
        lifecycle.timers.lock().is_empty()
    });
    assert!(fake.shut().is_empty());
    drop(older);

    let after = ios();
    lifecycle
        .boot(&after, "thread-b", &Cancel::default())
        .unwrap();
    assert_eq!(lifecycle.release(&["thread-b".into()]), vec![after.clone()]);
    assert_eq!(fake.shut(), vec![after]);
}

/// A window that quits while its boot runs cancels the boot, which shuts down what it started,
/// and records nothing.
#[test]
fn simulator_a_window_quitting_during_its_boot_cancels_it() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.state.lock().held = true;
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("start the boot", |state| state.holding == 1);
    assert!(exit_within(&lifecycle, &window).is_empty());
    assert_eq!(
        booting
            .recv_timeout(EVENT_WAIT)
            .expect("the thread never finished"),
        Err(Error::Canceled)
    );
    assert_eq!(fake.shut(), vec![format!("canceled {udid}")]);
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// `window_exit` of `window`, on a thread of its own: fails at `EVENT_WAIT` rather than hang
/// where it waits on a boot it never ended (the test's folder then goes, which ends that boot).
fn exit_within(lifecycle: &Arc<Lifecycle>, window: &str) -> Vec<String> {
    let (done, exited) = std::sync::mpsc::channel();
    let lifecycle = Arc::clone(lifecycle);
    let window = window.to_owned();
    std::thread::spawn(move || {
        let _ = done.send(lifecycle.window_exit(&window));
    });
    exited
        .recv_timeout(EVENT_WAIT)
        .expect("the window's exit never ended the boot it waited for")
}

/// A boot that finishes all the same after its window quit (`simctl boot` runs to its end)
/// says it was canceled, records nothing, and shuts down what it started.
#[test]
fn simulator_a_boot_its_window_quit_during_is_shut_down_and_not_recorded() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    {
        let mut state = fake.state.lock();
        state.held = true;
        state.completes = true;
    }
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("start the boot", |state| state.holding == 1);
    exit_within(&lifecycle, &window);
    assert_eq!(
        booting
            .recv_timeout(EVENT_WAIT)
            .expect("the thread never finished"),
        Err(Error::Canceled)
    );
    assert_eq!(fake.shut(), vec![udid.clone()]);
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// A boot, shutdown or use waiting for another on the same device ends as soon as it is
/// canceled; another device never waits.
#[test]
fn simulator_a_wait_for_a_device_ends_when_canceled() {
    let (_dir, _fake, lifecycle) = setup();
    let udid = ios();
    let lock = lifecycle.device(&udid);
    let _held = lock.lock();
    let cancel = Cancel::default();
    let waiting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, cancel) = (udid.clone(), cancel.clone());
        spawned(move || lifecycle.boot(&udid, "thread-a", &cancel))
    };
    lifecycle
        .boot(&ios(), "thread-b", &Cancel::default())
        .unwrap();
    let canceled = std::time::Instant::now();
    cancel.cancel();
    assert_eq!(
        waiting
            .recv_timeout(EVENT_WAIT)
            .expect("the thread never finished"),
        Err(Error::Canceled)
    );
    assert!(canceled.elapsed() < Duration::from_secs(1));
}

/// The record is private (0600), names devices by their canonical ids, and goes once River Pilot
/// owns nothing.
#[test]
fn simulator_the_ownership_record_is_private_and_goes_when_empty() {
    let (dir, _fake, lifecycle) = setup();
    let udid = ios();
    lifecycle
        .boot(&udid.to_ascii_lowercase(), "thread-a", &Cancel::default())
        .unwrap();
    let file = dir.path().join(OWNED_FILE);
    let mode = std::fs::symlink_metadata(&file)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        record["devices"][&udid]["owners"],
        serde_json::json!(["thread-a"])
    );
    lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
    assert!(!file.exists());
    assert!(!lifecycle.owned());
}

/// What a window may ask: only as `pane:<uuid>`, of one concrete device, and only the ops
/// there are.
#[tokio::test]
async fn simulator_a_window_asks_as_itself_about_one_device() {
    let root = tempfile::tempdir().unwrap();
    let fake = Fake::new(root.path());
    install(root.path(), fake.clone());
    let ask = |op: &str, udid: Option<&str>, owner: &str| {
        answer(
            root.path(),
            op.to_owned(),
            udid.map(str::to_owned),
            owner.to_owned(),
            Some(1),
            None,
            Arc::new(|_| true),
        )
    };
    let udid = ios();
    let window = window();
    for owner in ["thread-a", "pane:", "pane:window"] {
        assert!(ask("boot", Some(&udid), owner).await.is_err(), "{owner}");
    }
    assert!(ask("boot", Some("booted"), &window).await.is_err());
    assert!(ask("boot", None, &window).await.is_err());
    assert!(ask("reboot", Some(&udid), &window).await.is_err());
    assert!(fake.state.lock().instances.is_empty());
    ask("boot", Some(&udid), &window).await.unwrap();
    assert!(fake.state.lock().instances.contains_key(&udid));
    ask("window_exit", None, &window).await.unwrap();
    fake.wait_until("shut down what the window booted", |state| {
        !state.shut.is_empty()
    });
    assert_eq!(fake.shut(), vec![udid]);
}

/// iOS: a boot claims a device only where `simctl boot` moved it from Shutdown; a device
/// already Booting or Booted is someone else's, and a canceled boot shuts down only its own.
#[test]
fn simulator_an_ios_boot_claims_only_a_device_it_started() {
    let device = |state: &str| {
        Err(Error::Device(format!(
            "simctl boot X failed: Unable to boot device in current state: {state}"
        )))
    };
    let cleaned = std::cell::Cell::new(0);
    let ready = |_: &Cancel| Ok(());
    for state in ["Booted", "Booting"] {
        let booted = super::super::boot_ios_with(
            || device(state),
            ready,
            || cleaned.set(cleaned.get() + 1),
            &Cancel::default(),
        );
        assert_eq!(booted, Ok(false));
    }
    assert_eq!(
        super::super::boot_ios_with(
            || Ok(()),
            ready,
            || cleaned.set(cleaned.get() + 1),
            &Cancel::default()
        ),
        Ok(true)
    );
    assert_eq!(cleaned.get(), 0);
    let canceled = Cancel::default();
    let waiting = |_: &Cancel| {
        canceled.cancel();
        Err(Error::Canceled)
    };
    assert_eq!(
        super::super::boot_ios_with(
            || device("Booting"),
            waiting,
            || cleaned.set(cleaned.get() + 1),
            &Cancel::default()
        ),
        Err(Error::Canceled)
    );
    assert_eq!(cleaned.get(), 0, "shut down a device someone else started");
    assert_eq!(
        super::super::boot_ios_with(
            || Ok(()),
            waiting,
            || cleaned.set(cleaned.get() + 1),
            &Cancel::default()
        ),
        Err(Error::Canceled)
    );
    assert_eq!(cleaned.get(), 1);
    assert_eq!(
        super::super::boot_ios_with(|| device("Shutdown"), ready, || (), &Cancel::default()),
        Err(Error::Device(
            "simctl boot X failed: Unable to boot device in current state: Shutdown".into()
        ))
    );
}

/// A device's id is one concrete device: `simctl` selectors and names are refused, an iOS UDID
/// is kept upper case, an AVD's name as it is.
#[test]
fn simulator_a_device_id_names_one_device() {
    let udid = "6f1d3e52-8e3c-4c5d-9f00-abcdef012345";
    assert_eq!(
        super::super::validate_device_id(udid).unwrap(),
        udid.to_ascii_uppercase()
    );
    assert_eq!(
        super::super::validate_device_id("android:Pixel_10").unwrap(),
        "android:Pixel_10"
    );
    for refused in [
        "booted",
        "all",
        "iPhone 17",
        "",
        "android:",
        "android:a/b",
        "android:a b",
        "android:..\\x",
    ] {
        assert!(
            matches!(
                super::super::validate_device_id(refused),
                Err(Error::Input(_))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(
        super::super::canonical_udid(udid),
        udid.to_ascii_uppercase()
    );
    assert_eq!(
        super::super::canonical_udid("android:Pixel"),
        "android:Pixel"
    );
    let mut operation: crate::simulator::tool::Operation = serde_json::from_value(
        serde_json::json!({"action": "tap", "udid": "booted", "x": 1.0, "y": 1.0}),
    )
    .unwrap();
    assert!(operation.normalize_udid().is_err());
    let mut operation: crate::simulator::tool::Operation =
        serde_json::from_value(serde_json::json!({"action": "boot", "udid": udid})).unwrap();
    operation.normalize_udid().unwrap();
    assert_eq!(operation.udid(), Some(udid.to_ascii_uppercase().as_str()));
}

/// A thread retiring never shuts down a device a window booted: a window is not a thread, and
/// is never taken for one that is gone.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_a_thread_retiring_leaves_a_windows_device_on() {
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let (shown, booted) = (ios(), ios());
    let window = window();
    lifecycle.boot(&shown, &window, &Cancel::default()).unwrap();
    let retiring = thread(true);
    lifecycle
        .boot(&booted, &retiring, &Cancel::default())
        .unwrap();
    act(&core, retire(&retiring)).await;
    fake.wait_until("shut down the retired thread's simulator", |state| {
        state.shut.contains(&booted)
    });
    // Sweeps run one at a time: one that looks at nothing returns once the retirement's is done.
    assert!(lifecycle.sweep(|_| false).is_empty());
    assert_eq!(fake.shut(), vec![booted]);
    assert_eq!(
        owners(&lifecycle, &shown),
        Some(BTreeSet::from([window.clone()]))
    );
}

/// A thread whose agent retires it after its reply (`retire_on_idle`, settled as its turn ends)
/// lets go of what it booted.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_a_thread_retired_as_its_turn_ends_shuts_its_simulator_down() {
    use crate::model::{RuntimeEvent, Status};
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let id = thread(true);
    let udid = ios();
    crate::agent::emit(
        &core,
        &id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    let retiring = core.state.store.lock().retire_after_reply(&id).unwrap();
    assert!(retiring.retire_on_idle, "retires after its reply");
    lifecycle.boot(&udid, &id, &Cancel::default()).unwrap();
    crate::agent::emit(
        &core,
        &id,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );
    assert_eq!(
        core.state.store.lock().thread(&id).unwrap().placement,
        crate::model::Placement::Retired
    );
    fake.wait_until("shut down the retired thread's simulator", |state| {
        state.shut.contains(&udid)
    });
    wait_for("forget it", || owners(&lifecycle, &udid).is_none());
}

/// An agent retiring an idle thread retires it at once (no reply to wait for), and that lets go
/// of what it booted too.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_an_agent_retiring_an_idle_thread_at_once_shuts_its_simulator_down() {
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let id = thread(true);
    let udid = ios();
    lifecycle.boot(&udid, &id, &Cancel::default()).unwrap();
    crate::action::dispatch(&core, crate::action::Actor::Agent(id.clone()), retire(&id))
        .await
        .unwrap();
    assert_eq!(
        core.state.store.lock().thread(&id).unwrap().placement,
        crate::model::Placement::Retired
    );
    fake.wait_until("shut down the retired thread's simulator", |state| {
        state.shut.contains(&udid)
    });
}

/// Deleting a retired thread lets go of what the record still names for it (here a boot that
/// finished after it retired).
#[tokio::test(flavor = "multi_thread")]
async fn simulator_deleting_a_thread_lets_go_of_what_it_still_names() {
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let id = thread(true);
    act(&core, retire(&id)).await;
    let udid = ios();
    lifecycle.boot(&udid, &id, &Cancel::default()).unwrap();
    assert!(owners(&lifecycle, &udid).is_some());
    act(
        &core,
        crate::action::Action::DeleteThread { id: id.clone() },
    )
    .await;
    fake.wait_until("shut down the deleted thread's simulator", |state| {
        state.shut.contains(&udid)
    });
    wait_for("forget it", || owners(&lifecycle, &udid).is_none());
}

/// Only a local user session asks about the simulators' lifecycle: a linked daemon's, a phone's
/// or an agent's request is refused and boots nothing.
#[tokio::test(flavor = "multi_thread")]
async fn simulator_only_a_user_session_asks_about_the_lifecycle() {
    use crate::action::Actor;
    let root = tempfile::tempdir().unwrap();
    let (core, thread) = core_in(root.path());
    let fake = Fake::new(root.path());
    let lifecycle = install(root.path(), fake.clone());
    let udid = ios();
    let ask = || crate::session::Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some(udid.clone()),
        owner: window(),
        generation: None,
        local_probe: None,
        thread: None,
    };
    for actor in [
        Actor::Peer("peer-host".into()),
        Actor::RemoteControl,
        Actor::Agent(thread(true)),
    ] {
        let described = actor.describe();
        assert!(
            crate::session::handle(&core, actor, ask()).await.is_err(),
            "{described} was let ask"
        );
    }
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(
        fake.state.lock().instances.is_empty(),
        "booted for a refused ask"
    );
    crate::session::handle(&core, Actor::User, ask())
        .await
        .unwrap();
    assert!(owners(&lifecycle, &udid).is_some());
}

/// An agent's call on a device during the first boot River Pilot records of it waits for that boot,
/// and then joins its owners, so the device is not shut down from under it.
#[test]
fn simulator_an_agent_call_during_a_first_boot_waits_and_joins() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.state.lock().gated = true;
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("start the boot", |state| state.holding == 1);
    assert!(!lifecycle.owned(), "nothing recorded yet");
    // A call canceled while the boot is under way was waiting for it.
    let cancel = Cancel::default();
    let waiting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, cancel) = (udid.clone(), cancel.clone());
        spawned(move || lifecycle.acquire(&udid, "thread-a", &cancel))
    };
    cancel.cancel();
    assert_eq!(
        waiting
            .recv_timeout(EVENT_WAIT)
            .expect("the thread never finished"),
        Err(Error::Canceled),
        "the call did not wait for the boot under way"
    );
    let using = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        spawned(move || lifecycle.acquire(&udid, "thread-a", &Cancel::default()))
    };
    fake.state.lock().gated = false;
    booting
        .recv_timeout(EVENT_WAIT)
        .expect("the thread never finished")
        .unwrap();
    using
        .recv_timeout(EVENT_WAIT)
        .expect("the thread never finished")
        .unwrap();
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window, "thread-a".into()]))
    );
}

/// Runs `call` on a thread of its own and fails if it has not finished within `EVENT_WAIT`.
fn finishes<T: Send + 'static>(what: &str, call: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(call());
    });
    finished
        .recv_timeout(EVENT_WAIT)
        .unwrap_or_else(|_| panic!("{what} waited behind a read of the device's boot"))
}

/// While a boot's read of the boot it started stalls, the device's lock is not held: Attach,
/// Detach and Off of that device go ahead. A device River Pilot shut down meanwhile is not recorded.
#[test]
fn simulator_off_detach_and_attach_never_wait_behind_a_boots_read() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let (booting, other) = (window(), window());
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, booting) = (udid.clone(), booting.clone());
        spawned(move || lifecycle.boot(&udid, &booting, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, other) = (udid.clone(), other.clone());
        finishes("Attach", move || {
            lifecycle.attach(&udid, &other, Some(1)).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, other) = (udid.clone(), other.clone());
        finishes("Detach", move || {
            lifecycle.detach(&udid, &other, Some(2)).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    assert_eq!(fake.shut(), vec![udid.clone()]);
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("the thread never finished")
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None, "recorded a boot Off ended");
}

/// While a retirement's read of a device's boot stalls, Attach, Detach and Off of that device go
/// ahead; one Off made meanwhile is not followed by a second shutdown.
#[test]
fn simulator_off_detach_and_attach_never_wait_behind_a_shutdowns_read() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let other = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, other) = (udid.clone(), other.clone());
        finishes("Attach", move || {
            lifecycle.attach(&udid, &other, Some(1)).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, other) = (udid.clone(), other.clone());
        finishes("Detach", move || {
            lifecycle.detach(&udid, &other, Some(2)).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    fake.hold_reads(false);
    assert!(
        release
            .recv_timeout(EVENT_WAIT)
            .expect("the thread never finished")
            .is_empty()
    );
    assert_eq!(fake.shut(), vec![udid], "shut down twice");
}

/// A device started again outside River Pilot while River Pilot read the boot it started is in a boot of its
/// own, which is never recorded: River Pilot never shuts it down on its own.
#[test]
fn simulator_a_device_started_again_during_the_read_is_not_recorded() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    // Begun after River Pilot's boot returned: a second later, as CoreSimulator keeps whole seconds.
    fake.restarted(&udid);
    fake.state
        .lock()
        .booted_at
        .insert(udid.clone(), SystemTime::now() + Duration::from_secs(1));
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("the thread never finished")
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    assert!(fake.shut().is_empty());
}

/// A boot that began while River Pilot's ran is River Pilot's, to the whole second CoreSimulator keeps; one
/// begun before it asked, or after it was done, is rejected with distinct reasons; one whose
/// start is not known passes. `ios_boot_from_secs` truncates fractional seconds and rejects
/// invalid timestamps.
#[test]
fn simulator_a_boot_is_river_pilot_only_where_it_began_during_river_pilot_boot() {
    let asked = UNIX_EPOCH + Duration::from_millis(100_400);
    let done = UNIX_EPOCH + Duration::from_millis(104_900);
    let at = |millis| Booted {
        id: "ios-boot:x".into(),
        at: Some(UNIX_EPOCH + Duration::from_millis(millis)),
    };
    assert_eq!(
        at(100_000).began_within(asked, done),
        Ok(()),
        "the second it asked in"
    );
    assert_eq!(at(103_000).began_within(asked, done), Ok(()));
    assert_eq!(at(104_900).began_within(asked, done), Ok(()));
    let before = at(99_000).began_within(asked, done).unwrap_err();
    assert!(before.contains("before River Pilot asked"), "{before}");
    let after = at(105_000).began_within(asked, done).unwrap_err();
    assert!(after.contains("after River Pilot's boot"), "{after}");
    assert_eq!(
        Booted {
            id: "android-pid:1".into(),
            at: None
        }
        .began_within(asked, done),
        Ok(())
    );
    let (id, time) = super::super::ios_boot_from_secs(1_796_136_033.75).unwrap();
    assert_eq!(id, "ios-boot:1796136033");
    assert_eq!(time, UNIX_EPOCH + Duration::from_secs(1_796_136_033));
    for bad in [-1.0, f64::NAN, f64::INFINITY, 1e19, 1e20, f64::MAX] {
        assert!(super::super::ios_boot_from_secs(bad).is_err(), "{bad}");
    }
}

/// A boot River Pilot shut down while its boot was read, and that came up again in a boot that seems
/// to fall in River Pilot's own, is still not recorded: River Pilot changed the device in between.
#[test]
fn simulator_a_boot_river_pilot_ended_during_the_read_is_not_recorded() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    let began = fake.state.lock().booted_at[&udid];
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    fake.restarted(&udid);
    fake.state.lock().booted_at.insert(udid.clone(), began);
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("the thread never finished")
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(lifecycle.release(&["thread-a".into()]).is_empty());
    assert_eq!(fake.shut(), vec![udid.clone()]);

    // And if a new River Pilot boot replaced it during the first boot's read, the stale read never
    // overwrites the new boot's `boot_instance`.
    let udid2 = ios();
    let win = window();
    {
        let mut state = fake.state.lock();
        state.hold_next_after = true;
        state.held_after = true;
    }
    let first = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid2.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake.wait_until("read the first boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid2.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win) = (udid2.clone(), win.clone());
        finishes("second boot", move || {
            lifecycle.boot(&udid, &win, &Cancel::default()).unwrap();
        });
    }
    let second_id = lifecycle.read().devices[&udid2]
        .boot_instance
        .clone()
        .unwrap();
    fake.state.lock().held_after = false;
    fake.changed.notify_all();
    first
        .recv_timeout(EVENT_WAIT)
        .expect("the first boot never finished")
        .unwrap();
    assert_eq!(
        lifecycle.read().devices[&udid2].boot_instance.as_deref(),
        Some(second_id.as_str()),
        "stale boot read overwrote the newer boot's identity"
    );
    assert_eq!(lifecycle.window_exit(&win), vec![udid2]);
}

/// A device River Pilot shut down and booted again after a retirement read its boot, and before the
/// retirement went on, is left on: what the retirement read is no longer the device's boot.
#[test]
fn simulator_a_device_river_pilot_booted_again_after_a_shutdowns_read_stays_on() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    {
        let mut state = fake.state.lock();
        state.hold_next_after = true;
        state.held_after = true;
    }
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        finishes("the pane's boot", move || {
            lifecycle.boot(&udid, &window, &Cancel::default()).unwrap();
        });
    }
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window.clone()]))
    );
    fake.state.lock().held_after = false;
    fake.changed.notify_all();
    assert!(
        release
            .recv_timeout(EVENT_WAIT)
            .expect("the retirement never finished")
            .is_empty()
    );
    assert_eq!(fake.shut(), vec![udid.clone()], "shut down the pane's boot");
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window.clone()]))
    );

    // Even if a stale shutdown's read failed and a new boot happened to land in the same whole
    // second (the same `ios-boot:<secs>` id), the epoch mismatch keeps the new boot's entry.
    let same_id = lifecycle.read().devices[&udid]
        .boot_instance
        .clone()
        .unwrap();
    {
        let mut state = fake.state.lock();
        state.unreadable.insert(udid.clone());
        state.hold_next_after = true;
        state.held_after = true;
    }
    let stale_release = {
        let lifecycle = Arc::clone(&lifecycle);
        let window = window.clone();
        spawned(move || lifecycle.release(&[window]))
    };
    fake.wait_until("read the boot again", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    {
        let mut state = fake.state.lock();
        state.unreadable.remove(&udid);
        state.next_id = Some(same_id);
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("the thread's boot", move || {
            lifecycle
                .boot(&udid, "thread-b", &Cancel::default())
                .unwrap();
        });
    }
    fake.state.lock().held_after = false;
    fake.changed.notify_all();
    assert!(
        stale_release
            .recv_timeout(EVENT_WAIT)
            .expect("the stale retirement never finished")
            .is_empty()
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-b".into()])),
        "a stale retirement erased the later boot's record"
    );
}

// ---- Unlocked-gap regression tests (boot's read and shutdown's read) ----

/// A window that attaches while a retirement reads the device's boot keeps the device on, and
/// later quitting that window shuts it down.
#[test]
fn simulator_an_attach_during_a_shutdowns_read_keeps_the_device_on() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        finishes("Attach", move || {
            lifecycle.attach(&udid, &window, Some(1)).unwrap();
        });
    }
    fake.hold_reads(false);
    let shut = release.recv_timeout(EVENT_WAIT).expect("never finished");
    assert!(
        shut.is_empty() && fake.shut().is_empty(),
        "shut down a device a window attached to during the read: {:?}",
        fake.shut()
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window.clone()]))
    );
    assert_eq!(lifecycle.window_exit(&window), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A thread whose call joins while a retirement reads the device's boot keeps the device on, and
/// later retiring that thread shuts it down.
#[test]
fn simulator_an_agent_call_during_a_shutdowns_read_keeps_the_device_on() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("acquire", move || {
            lifecycle
                .acquire(&udid, "thread-b", &Cancel::default())
                .unwrap();
        });
    }
    fake.hold_reads(false);
    let shut = release.recv_timeout(EVENT_WAIT).expect("never finished");
    assert!(
        shut.is_empty() && fake.shut().is_empty(),
        "shut down a device thread-b acquired during the read: {:?}",
        fake.shut()
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-b".into()]))
    );
    assert_eq!(lifecycle.release(&["thread-b".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A thread whose call takes the device's lock while a boot reads the boot it started joins;
/// the incomplete pending boot is not written to disk until its boot identity is known.
#[test]
fn simulator_an_agent_call_during_a_boots_read_joins() {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    assert!(
        !dir.path().join(OWNED_FILE).exists(),
        "incomplete pending boot must not be written to disk"
    );
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("acquire", move || {
            lifecycle
                .acquire(&udid, "thread-a", &Cancel::default())
                .unwrap();
        });
    }
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("never finished")
        .unwrap();
    assert!(dir.path().join(OWNED_FILE).exists());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window, "thread-a".into()])),
        "the thread's call during the boot's read did not join"
    );
}

/// A window that attaches while an agent's boot reads the boot it started joins, so the thread
/// retiring leaves the shown device on.
#[test]
fn simulator_an_attach_during_a_boots_read_joins() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        finishes("Attach", move || {
            lifecycle.attach(&udid, &window, Some(1)).unwrap();
        });
    }
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("never finished")
        .unwrap();
    let shut = lifecycle.release(&["thread-a".into()]);
    assert!(
        shut.is_empty(),
        "the thread retiring shut down the device the window attached to: owners were {:?}",
        owners(&lifecycle, &udid)
    );
    assert_eq!(owners(&lifecycle, &udid), Some(BTreeSet::from([window])));
}

/// Two boots of one device at once (the pane's and an agent's): the second sees the device is
/// already on (`started == false`), does not bump the epoch or read the boot, joins the pending
/// entry immediately, and both owners are recorded once the first boot's read finishes.
#[test]
fn simulator_a_second_boot_during_a_boots_read_keeps_the_record() {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.hold_reads(true);
    let first = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    // The device is on now: a second boot finds it so (`simctl boot` says Booted).
    fake.state.lock().external.insert(udid.clone());
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("second boot", move || {
            lifecycle
                .boot(&udid, "thread-b", &Cancel::default())
                .unwrap();
        });
    }
    fake.hold_reads(false);
    first
        .recv_timeout(EVENT_WAIT)
        .expect("never finished")
        .unwrap();
    assert!(
        dir.path().join(OWNED_FILE).exists(),
        "a boot River Pilot started was never persisted to disk"
    );
    assert!(
        lifecycle.read().devices[&udid].boot_instance.is_some(),
        "a boot River Pilot started never got its boot identity"
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([window.clone(), "thread-b".into()]))
    );
    assert!(lifecycle.release(&["thread-b".into()]).is_empty());
    assert_eq!(lifecycle.window_exit(&window), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A window that quits during its boot's read never shuts down a later boot River Pilot started in
/// the gap (Off + another thread's boot), and never corrupts that later boot's record.
#[test]
fn simulator_a_quit_during_boot_never_shuts_down_a_later_boot() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    {
        let mut state = fake.state.lock();
        state.hold_next_after = true;
        state.held_after = true;
    }
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    let exiting = {
        let lifecycle = Arc::clone(&lifecycle);
        let window = window.clone();
        spawned(move || lifecycle.window_exit(&window))
    };
    wait_for("window_exit to mark the window exited", || {
        lifecycle.exited(&window)
    });
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("Off", move || {
            lifecycle.shutdown(&udid, &Cancel::default()).unwrap();
        });
    }
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("thread boot", move || {
            lifecycle
                .boot(&udid, "thread-a", &Cancel::default())
                .unwrap();
        });
    }
    assert_eq!(fake.shut(), vec![udid.clone()]);
    fake.state.lock().held_after = false;
    fake.changed.notify_all();
    assert_eq!(
        booting
            .recv_timeout(EVENT_WAIT)
            .expect("boot never finished"),
        Err(Error::Canceled)
    );
    assert!(
        exiting
            .recv_timeout(EVENT_WAIT)
            .expect("window_exit never finished")
            .is_empty()
    );
    assert_eq!(
        fake.shut(),
        vec![udid.clone()],
        "quit cleanup shut down thread-a's new boot"
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    assert_eq!(lifecycle.release(&["thread-a".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid.clone(), udid]);
}

/// A window that quits during its boot's read does NOT shut the device down if another owner
/// joined in the gap; the joined owner keeps the device on and still shuts it down later.
#[test]
fn simulator_a_quit_during_boot_keeps_the_device_when_another_owner_joined() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.hold_reads(true);
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    let exiting = {
        let lifecycle = Arc::clone(&lifecycle);
        let window = window.clone();
        spawned(move || lifecycle.window_exit(&window))
    };
    wait_for("window_exit to mark the window exited", || {
        lifecycle.exited(&window)
    });
    {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        finishes("acquire", move || {
            lifecycle
                .acquire(&udid, "thread-b", &Cancel::default())
                .unwrap();
        });
    }
    fake.hold_reads(false);
    assert_eq!(
        booting
            .recv_timeout(EVENT_WAIT)
            .expect("boot never finished"),
        Err(Error::Canceled)
    );
    assert!(
        exiting
            .recv_timeout(EVENT_WAIT)
            .expect("window_exit never finished")
            .is_empty()
    );
    assert!(
        fake.shut().is_empty(),
        "quit cleanup shut down a device thread-b joined in the gap"
    );
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-b".into()]))
    );
    assert_eq!(lifecycle.release(&["thread-b".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// A window that quits during its boot's read never shuts down a device that was rebooted
/// outside River Pilot in the gap.
#[test]
fn simulator_a_quit_during_boot_never_shuts_down_an_external_reboot() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.hold_reads(true);
    let booting = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    let exiting = {
        let lifecycle = Arc::clone(&lifecycle);
        let window = window.clone();
        spawned(move || lifecycle.window_exit(&window))
    };
    wait_for("window_exit to mark the window exited", || {
        lifecycle.exited(&window)
    });
    fake.restarted(&udid);
    fake.state
        .lock()
        .booted_at
        .insert(udid.clone(), SystemTime::now() + Duration::from_secs(1));
    fake.hold_reads(false);
    assert_eq!(
        booting
            .recv_timeout(EVENT_WAIT)
            .expect("boot never finished"),
        Err(Error::Canceled)
    );
    assert!(
        exiting
            .recv_timeout(EVENT_WAIT)
            .expect("window_exit never finished")
            .is_empty()
    );
    assert!(fake.shut().is_empty());
    assert_eq!(owners(&lifecycle, &udid), None);
}

/// Detaching from a device during its own boot's read arms the Detach timer immediately and
/// preserves the detach state once the boot's read completes (whether the timer fires after the
/// read, or even while the read is still stalled).
#[test]
fn simulator_a_detach_during_a_boots_read_preserves_its_timer() {
    // Case 1: timer fires after the boot's read finishes.
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win1 = window();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win1) = (udid.clone(), win1.clone());
        spawned(move || lifecycle.boot(&udid, &win1, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win1) = (udid.clone(), win1.clone());
        finishes("Detach", move || {
            lifecycle.detach(&udid, &win1, Some(1)).unwrap();
        });
    }
    fake.wait_until("arm the Detach timer", |state| state.waits.len() == 1);
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert!(
        lifecycle.read().devices[&udid].detach_token.is_some(),
        "boot completion clobbered the Detach timer armed in the gap"
    );
    fake.advance(DETACH_SHUTDOWN_DELAY);
    fake.wait_until("shut down detached simulator", |state| {
        state.shut.contains(&udid)
    });

    // Case 2: timer fires while the boot's read is STILL stalled -> boot finishes and shuts down.
    let (_dir2, fake2, lifecycle2) = setup();
    let udid2 = ios();
    let win2 = window();
    fake2.hold_reads(true);
    let boot2 = {
        let lifecycle = Arc::clone(&lifecycle2);
        let (udid, win2) = (udid2.clone(), win2.clone());
        spawned(move || lifecycle.boot(&udid, &win2, &Cancel::default()))
    };
    fake2.wait_until("read the boot", |state| state.reading == 1);
    lifecycle2.detach(&udid2, &win2, Some(1)).unwrap();
    fake2.wait_until("arm the Detach timer", |state| state.waits.len() == 1);
    fake2.advance(DETACH_SHUTDOWN_DELAY);
    wait_for("timer to clear during the boot read", || {
        lifecycle2.timers.lock().is_empty()
    });
    assert!(fake2.shut().is_empty());
    fake2.hold_reads(false);
    boot2
        .recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert_eq!(fake2.shut(), vec![udid2.clone()]);
    assert_eq!(owners(&lifecycle2, &udid2), None);

    // Case 3: second owner joined in the gap, then the booting window detaches -> drops booting
    // window without a timer and preserves the joined owner once the boot finishes.
    let (_dir3, fake3, lifecycle3) = setup();
    let udid3 = ios();
    let (win3a, win3b) = (window(), window());
    fake3.hold_reads(true);
    let boot3 = {
        let lifecycle = Arc::clone(&lifecycle3);
        let (udid, win3a) = (udid3.clone(), win3a.clone());
        spawned(move || lifecycle.boot(&udid, &win3a, &Cancel::default()))
    };
    fake3.wait_until("read the boot", |state| state.reading == 1);
    lifecycle3.attach(&udid3, &win3b, Some(1)).unwrap();
    lifecycle3.detach(&udid3, &win3a, Some(1)).unwrap();
    assert!(lifecycle3.timers.lock().is_empty());
    fake3.hold_reads(false);
    boot3
        .recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert_eq!(owners(&lifecycle3, &udid3), Some(BTreeSet::from([win3b])));
}

/// If a boot's read fails after a window detached in the gap, the armed Detach timer is
/// canceled, the pending entry is forgotten, and nothing is ever shut down.
#[test]
fn simulator_a_failed_boot_read_cancels_a_detach_armed_in_the_gap() {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    let window = window();
    fake.state.lock().unreadable.insert(udid.clone());
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, window) = (udid.clone(), window.clone());
        spawned(move || lifecycle.boot(&udid, &window, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    lifecycle.detach(&udid, &window, Some(1)).unwrap();
    fake.wait_until("arm the Detach timer", |state| state.waits.len() == 1);
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(lifecycle.timers.lock().is_empty());
    assert!(!dir.path().join(OWNED_FILE).exists());
    fake.advance(DETACH_SHUTDOWN_DELAY);
    assert!(fake.shut().is_empty());
}

/// Retiring an agent thread while its own boot's read is stalled shuts the device down once the
/// read finishes, unless another owner joined meanwhile.
#[test]
fn simulator_retiring_during_a_boots_read_shuts_down_unless_joined() {
    // Retired alone during its boot read -> shuts down when the read completes.
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let udid = udid.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        finishes("retire", move || {
            assert!(lifecycle.release(&["thread-a".into()]).is_empty());
        });
    }
    assert!(fake.shut().is_empty());
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert_eq!(fake.shut(), vec![udid.clone()]);
    assert_eq!(owners(&lifecycle, &udid), None);

    // Retired during its boot read, then a window attaches before the read finishes -> stays on!
    let (_dir2, fake2, lifecycle2) = setup();
    let udid2 = ios();
    let window = window();
    fake2.hold_reads(true);
    let boot2 = {
        let lifecycle = Arc::clone(&lifecycle2);
        let udid = udid2.clone();
        spawned(move || lifecycle.boot(&udid, "thread-a", &Cancel::default()))
    };
    fake2.wait_until("read the boot", |state| state.reading == 1);
    assert!(lifecycle2.release(&["thread-a".into()]).is_empty());
    lifecycle2.attach(&udid2, &window, Some(1)).unwrap();
    fake2.hold_reads(false);
    boot2
        .recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    assert!(fake2.shut().is_empty());
    assert_eq!(owners(&lifecycle2, &udid2), Some(BTreeSet::from([window])));
}

/// Systematic operations landing during a Detach timer's unlocked identity read:
/// Attach, acquire, a second boot, or Attach+Detach keep the device on; if the device was
/// actually rebooted outside River Pilot, even an Attach in the gap forgets the stale entry and never
/// shuts down the external boot.
#[test]
fn simulator_operations_during_a_detach_timers_read_are_never_lost() {
    // 1. Attach during a Detach timer's read keeps the device on (and returns false from
    //    `detach_timer_fired`, waiting deterministically for `shut_if_ours` to finish).
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win1 = window();
    lifecycle.boot(&udid, &win1, &Cancel::default()).unwrap();
    let (token, cancel) = lifecycle.arm(&udid, &win1).unwrap();
    fake.hold_reads(true);
    let fired = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win1) = (udid.clone(), win1.clone());
        spawned(move || lifecycle.detach_timer_fired(&udid, &win1, &token, &cancel))
    };
    fake.wait_until("Detach timer reads boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win1) = (udid.clone(), win1.clone());
        finishes("Attach", move || {
            lifecycle.attach(&udid, &win1, Some(2)).unwrap();
        });
    }
    fake.hold_reads(false);
    assert!(
        !fired
            .recv_timeout(EVENT_WAIT)
            .expect("detach_timer_fired never finished"),
        "Detach timer shut down a device Attach reclaimed during its read"
    );
    assert!(fake.shut().is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([win1.clone()]))
    );

    // 1b. acquire during a real spawned Detach timer's read also keeps the device on.
    let (_dir1b, fake1b, lifecycle1b) = setup();
    let udid1b = ios();
    let win1b = window();
    lifecycle1b
        .boot(&udid1b, &win1b, &Cancel::default())
        .unwrap();
    let (token1b, cancel1b) = lifecycle1b.arm(&udid1b, &win1b).unwrap();
    fake1b.hold_reads(true);
    let fired1b = {
        let lifecycle = Arc::clone(&lifecycle1b);
        let (udid, win1b) = (udid1b.clone(), win1b.clone());
        spawned(move || lifecycle.detach_timer_fired(&udid, &win1b, &token1b, &cancel1b))
    };
    fake1b.wait_until("Detach timer reads boot", |state| state.reading == 1);
    {
        let lifecycle = Arc::clone(&lifecycle1b);
        let udid = udid1b.clone();
        finishes("acquire", move || {
            lifecycle
                .acquire(&udid, "thread-c", &Cancel::default())
                .unwrap();
        });
    }
    fake1b.hold_reads(false);
    assert!(
        !fired1b
            .recv_timeout(EVENT_WAIT)
            .expect("detach_timer_fired never finished")
    );
    assert!(fake1b.shut().is_empty());
    assert_eq!(
        owners(&lifecycle1b, &udid1b),
        Some(BTreeSet::from(["thread-c".into()]))
    );

    // 2. Attach + Detach both landing during a shutdown's read keep the device on and arm a
    //    fresh Detach timer.
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        let win1 = win1.clone();
        spawned(move || lifecycle.release(&[win1]))
    };
    fake.wait_until("retirement reads boot", |state| state.reading == 1);
    let other = window();
    lifecycle.attach(&udid, &other, Some(1)).unwrap();
    lifecycle.detach(&udid, &other, Some(2)).unwrap();
    fake.wait_until("new Detach timer armed", |state| state.waits.len() == 1);
    fake.hold_reads(false);
    assert!(
        release
            .recv_timeout(EVENT_WAIT)
            .expect("release never finished")
            .is_empty()
    );
    assert!(fake.shut().is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from([other.clone()]))
    );
    fake.advance(DETACH_SHUTDOWN_DELAY);
    fake.wait_until("fresh Detach timer shuts down", |state| {
        state.shut.contains(&udid)
    });

    // 3. A second boot (`started == false`) landing during a shutdown's read joins and keeps on.
    let (_dir2, fake2, lifecycle2) = setup();
    let udid2 = ios();
    lifecycle2
        .boot(&udid2, "thread-a", &Cancel::default())
        .unwrap();
    fake2.hold_reads(true);
    let release2 = {
        let lifecycle = Arc::clone(&lifecycle2);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake2.wait_until("retirement reads boot", |state| state.reading == 1);
    fake2.state.lock().external.insert(udid2.clone());
    {
        let lifecycle = Arc::clone(&lifecycle2);
        let udid = udid2.clone();
        finishes("second boot", move || {
            lifecycle
                .boot(&udid, "thread-b", &Cancel::default())
                .unwrap();
        });
    }
    fake2.hold_reads(false);
    assert!(
        release2
            .recv_timeout(EVENT_WAIT)
            .expect("release never finished")
            .is_empty()
    );
    assert!(fake2.shut().is_empty());
    assert_eq!(
        owners(&lifecycle2, &udid2),
        Some(BTreeSet::from(["thread-b".into()]))
    );

    // 4. Attach during a shutdown's read of an externally-rebooted device: forgets the stale
    //    entry and never shuts it down, even when that window later quits.
    let (_dir3, fake3, lifecycle3) = setup();
    let udid3 = ios();
    let win3 = window();
    lifecycle3
        .boot(&udid3, "thread-a", &Cancel::default())
        .unwrap();
    fake3.restarted(&udid3);
    fake3.hold_reads(true);
    let release3 = {
        let lifecycle = Arc::clone(&lifecycle3);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake3.wait_until("retirement reads boot", |state| state.reading == 1);
    lifecycle3.attach(&udid3, &win3, Some(1)).unwrap();
    fake3.hold_reads(false);
    assert!(
        release3
            .recv_timeout(EVENT_WAIT)
            .expect("release never finished")
            .is_empty()
    );
    assert_eq!(owners(&lifecycle3, &udid3), None);
    assert!(lifecycle3.window_exit(&win3).is_empty());
    assert!(fake3.shut().is_empty());

    // 5. acquire + retire BOTH landing during a shutdown's read: shuts down once, never twice.
    let (_dir4, fake4, lifecycle4) = setup();
    let udid4 = ios();
    lifecycle4
        .boot(&udid4, "thread-a", &Cancel::default())
        .unwrap();
    fake4.hold_reads(true);
    let r1 = {
        let lifecycle = Arc::clone(&lifecycle4);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake4.wait_until("first release reads", |state| state.reading == 1);
    lifecycle4
        .acquire(&udid4, "thread-b", &Cancel::default())
        .unwrap();
    let r2 = {
        let lifecycle = Arc::clone(&lifecycle4);
        spawned(move || lifecycle.release(&["thread-b".into()]))
    };
    fake4.wait_until("second release reads", |state| state.reading == 2);
    fake4.hold_reads(false);
    let s1 = r1.recv_timeout(EVENT_WAIT).expect("r1 never finished");
    let s2 = r2.recv_timeout(EVENT_WAIT).expect("r2 never finished");
    assert_eq!(s1.len() + s2.len(), 1);
    assert_eq!(fake4.shut(), vec![udid4]);

    // 6. A pre-lifecycle window connecting DURING a shutdown's read holds off the shutdown.
    let dir5 = tempfile::tempdir().unwrap();
    let fake5 = Fake::new(dir5.path());
    let lifecycle5 = install(dir5.path(), fake5.clone());
    let udid5 = ios();
    lifecycle5
        .boot(&udid5, "thread-a", &Cancel::default())
        .unwrap();
    fake5.hold_reads(true);
    let release5 = {
        let lifecycle = Arc::clone(&lifecycle5);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake5.wait_until("retirement reads boot", |state| state.reading == 1);
    let _older = legacy_window(dir5.path());
    fake5.hold_reads(false);
    assert!(
        release5
            .recv_timeout(EVENT_WAIT)
            .expect("release never finished")
            .is_empty()
    );
    assert!(fake5.shut().is_empty());
    assert_eq!(owners(&lifecycle5, &udid5), None);
}

/// An incomplete entry left on disk (no `bootInstance` or empty `owners`) is ignored on reload
/// and can never cause an automatic shutdown.
#[test]
fn simulator_a_reloaded_incomplete_record_never_shuts_down() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path());
    let (no_boot, no_owner) = (ios(), ios());
    fake.started_elsewhere(&no_boot);
    fake.started_elsewhere(&no_owner);
    let raw = serde_json::json!({
        "devices": {
            &no_boot: { "owners": ["thread-a"] },
            &no_owner: { "owners": [], "bootInstance": "ios-boot:999" },
        }
    });
    crate::private_file::write(
        &dir.path().join(OWNED_FILE),
        &serde_json::to_vec(&raw).unwrap(),
        LABEL,
    )
    .unwrap();
    let lifecycle = Arc::new(Lifecycle::new(dir.path(), fake.clone()));
    assert!(lifecycle.sweep(|_| true).is_empty());
    assert!(fake.shut().is_empty());
    assert_eq!(owners(&lifecycle, &no_boot), None);
    assert_eq!(owners(&lifecycle, &no_owner), None);
}

/// A failed or canceled Off during a boot's unlocked read drops the transient pending entry and
/// its Detach timer (so nothing is stranded once the boot reader walks away on the bumped epoch),
/// while a failed Off on a settled owned device keeps its record so retirement still shuts it down.
#[test]
fn simulator_a_failed_shutdown_during_a_boots_read_does_not_strand_pending_entry() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win = window();
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win) = (udid.clone(), win.clone());
        spawned(move || lifecycle.boot(&udid, &win, &Cancel::default()))
    };
    fake.wait_until("read the boot", |state| state.reading == 1);
    lifecycle.detach(&udid, &win, Some(1)).unwrap();
    fake.wait_until("arm Detach timer", |state| state.waits.len() == 1);
    fake.state.lock().fail_shutdown = true;
    assert!(lifecycle.shutdown(&udid, &Cancel::default()).is_err());
    fake.state.lock().fail_shutdown = false;
    fake.hold_reads(false);
    boot.recv_timeout(EVENT_WAIT)
        .expect("boot never finished")
        .unwrap();
    lifecycle.window_exit(&win);
    assert_eq!(
        lifecycle.read().devices.get(&udid),
        None,
        "failed Off during boot read stranded a permanent pending entry in memory"
    );
    assert!(
        !lifecycle.owned(),
        "failed Off during boot read left lifecycle.owned == true forever"
    );
    assert!(
        lifecycle.timers.lock().is_empty(),
        "failed Off during boot read leaked the Detach timer"
    );

    // Settled owned device: a failed Off keeps its record so retiring its owner still shuts it down.
    let settled = ios();
    lifecycle
        .boot(&settled, "thread-a", &Cancel::default())
        .unwrap();
    fake.state.lock().fail_shutdown = true;
    assert!(lifecycle.shutdown(&settled, &Cancel::default()).is_err());
    fake.state.lock().fail_shutdown = false;
    assert_eq!(
        owners(&lifecycle, &settled),
        Some(BTreeSet::from(["thread-a".into()]))
    );
    assert_eq!(
        lifecycle.release(&["thread-a".into()]),
        vec![settled.clone()]
    );
    assert_eq!(fake.shut(), vec![settled]);
}

/// A failed or canceled Off during a shutdown's unlocked read drops the transient empty-owner
/// entry in memory and the prior retired-thread entry on disk.
#[test]
fn simulator_a_failed_shutdown_during_a_shutdowns_read_does_not_strand_empty_entry() {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    assert!(dir.path().join(OWNED_FILE).exists());
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("shutdown reads boot", |state| state.reading == 1);
    fake.state.lock().fail_shutdown = true;
    assert!(lifecycle.shutdown(&udid, &Cancel::default()).is_err());
    fake.state.lock().fail_shutdown = false;
    fake.hold_reads(false);
    let _ = release
        .recv_timeout(EVENT_WAIT)
        .expect("release never finished");
    assert_eq!(
        lifecycle.read().devices.get(&udid),
        None,
        "failed Off during shutdown read stranded an empty-owner entry in memory"
    );
    assert!(
        !lifecycle.owned(),
        "failed Off during shutdown read left lifecycle.owned == true forever"
    );
    assert!(
        !dir.path().join(OWNED_FILE).exists(),
        "failed Off during shutdown read stranded the prior retired-thread entry on disk"
    );
}

/// Forgetting a mismatched/unreadable entry in `shut_if_ours` also cancels any Detach timer
/// armed during the unlocked read.
#[test]
fn simulator_a_mismatched_shutdown_read_cancels_a_detach_timer_armed_in_the_gap() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.restarted(&udid);
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("shutdown reads boot", |state| state.reading == 1);
    lifecycle.attach(&udid, &win, Some(1)).unwrap();
    lifecycle.detach(&udid, &win, Some(2)).unwrap();
    fake.wait_until("arm Detach timer", |state| state.waits.len() == 1);
    fake.hold_reads(false);
    assert!(
        release
            .recv_timeout(EVENT_WAIT)
            .expect("release never finished")
            .is_empty()
    );
    assert_eq!(owners(&lifecycle, &udid), None);
    assert!(
        lifecycle.timers.lock().is_empty(),
        "forgetting a mismatched entry in shut_if_ours leaked the Detach timer armed in the gap"
    );
}

/// Multi-device disk writes preserve a pending-shutdown device's prior disk entry (so a restart
/// mid-read recovers it) while still excluding an incomplete pending-boot device from disk.
#[test]
fn simulator_multi_device_persistence_keeps_pending_shutdown_and_skips_pending_boot() {
    let (dir, fake, lifecycle) = setup();
    let (dev_a, dev_b, dev_c) = (ios(), ios(), ios());
    lifecycle
        .boot(&dev_a, "thread-a", &Cancel::default())
        .unwrap();
    lifecycle
        .boot(&dev_b, "thread-b", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let rel_a = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("A reads boot for shutdown", |state| state.reading == 1);
    let boot_c = {
        let lifecycle = Arc::clone(&lifecycle);
        let dev_c = dev_c.clone();
        spawned(move || lifecycle.boot(&dev_c, "thread-c", &Cancel::default()))
    };
    fake.wait_until("C reads boot for boot", |state| state.reading == 2);
    // Trigger a disk write via device B while A has a pending shutdown and C has a pending boot.
    lifecycle
        .acquire(&dev_b, "thread-d", &Cancel::default())
        .unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(OWNED_FILE)).unwrap()).unwrap();
    assert_eq!(
        saved["devices"][&dev_b]["owners"],
        serde_json::json!(["thread-b", "thread-d"])
    );
    assert_eq!(
        saved["devices"][&dev_a]["owners"],
        serde_json::json!(["thread-a"]),
        "disk write for B dropped or emptied pending-shutdown device A: {saved}"
    );
    assert!(
        saved["devices"][&dev_a]["bootInstance"].is_string(),
        "disk write for B lost bootInstance of A: {saved}"
    );
    assert!(
        saved["devices"].get(&dev_c).is_none(),
        "disk write for B persisted incomplete pending-boot device C: {saved}"
    );
    let restart_dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        dir.path().join(OWNED_FILE),
        restart_dir.path().join(OWNED_FILE),
    )
    .unwrap();
    let fake_after = Fake::new(restart_dir.path());
    fake_after.state.lock().instances.insert(
        dev_a.clone(),
        saved["devices"][&dev_a]["bootInstance"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    let restarted = Arc::new(Lifecycle::new(restart_dir.path(), fake_after));
    assert_eq!(
        restarted.sweep(|id| id == "thread-a"),
        vec![dev_a],
        "restarted daemon failed to recover pending-shutdown device A"
    );
    fake.hold_reads(false);
    let _ = rel_a.recv_timeout(EVENT_WAIT).expect("rel_a finished");
    boot_c
        .recv_timeout(EVENT_WAIT)
        .expect("boot_c finished")
        .unwrap();
}

/// A pre-lifecycle window connecting during a shutdown's unlocked read leaves an owner that
/// joined in the gap recorded, so retiring that owner after the old window leaves still shuts down.
#[test]
fn simulator_legacy_window_during_shutdown_read_keeps_joined_owner() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path());
    let lifecycle = install(dir.path(), fake.clone());
    let udid = ios();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let release = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("shutdown reads boot", |state| state.reading == 1);
    lifecycle
        .acquire(&udid, "thread-b", &Cancel::default())
        .unwrap();
    let older = legacy_window(dir.path());
    fake.hold_reads(false);
    assert!(
        release
            .recv_timeout(EVENT_WAIT)
            .expect("release finished")
            .is_empty()
    );
    assert!(fake.shut().is_empty());
    assert_eq!(
        owners(&lifecycle, &udid),
        Some(BTreeSet::from(["thread-b".into()])),
        "legacy window connecting during shutdown read forgot thread-b that joined in the gap"
    );
    drop(older);
    assert_eq!(lifecycle.release(&["thread-b".into()]), vec![udid.clone()]);
    assert_eq!(fake.shut(), vec![udid]);
}

/// Attach+Detach and Attach+window_exit both landing during a shutdown's unlocked read:
/// the first does not shut down before the 10-minute timer expires; the second shuts down once.
#[test]
fn simulator_attach_detach_and_window_exit_during_shutdown_read() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win = window();
    lifecycle
        .boot(&udid, "thread-a", &Cancel::default())
        .unwrap();
    fake.hold_reads(true);
    let r1 = {
        let lifecycle = Arc::clone(&lifecycle);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake.wait_until("r1 reads boot", |state| state.reading == 1);
    lifecycle.attach(&udid, &win, Some(1)).unwrap();
    lifecycle.detach(&udid, &win, Some(2)).unwrap();
    fake.wait_until("Detach timer armed", |state| state.waits.len() == 1);
    fake.hold_reads(false);
    assert!(
        r1.recv_timeout(EVENT_WAIT).expect("r1 finished").is_empty(),
        "r1 shut down newly-detached device before its 10-minute timer expired"
    );
    assert!(fake.shut().is_empty());
    fake.advance(DETACH_SHUTDOWN_DELAY - Duration::from_secs(1));
    assert!(fake.shut().is_empty());
    fake.advance(Duration::from_secs(1));
    fake.wait_until("Detach timer shuts down", |state| {
        state.shut.contains(&udid)
    });

    let (_dir2, fake2, lifecycle2) = setup();
    let udid2 = ios();
    let win2 = window();
    lifecycle2
        .boot(&udid2, "thread-a", &Cancel::default())
        .unwrap();
    fake2.hold_reads(true);
    let r2 = {
        let lifecycle = Arc::clone(&lifecycle2);
        spawned(move || lifecycle.release(&["thread-a".into()]))
    };
    fake2.wait_until("r2 reads boot", |state| state.reading == 1);
    lifecycle2.attach(&udid2, &win2, Some(1)).unwrap();
    let exit2 = {
        let lifecycle = Arc::clone(&lifecycle2);
        let win2 = win2.clone();
        spawned(move || lifecycle.window_exit(&win2))
    };
    fake2.wait_until("window_exit reads boot", |state| state.reading == 2);
    fake2.hold_reads(false);
    let s1 = r2.recv_timeout(EVENT_WAIT).expect("r2 finished");
    let s2 = exit2.recv_timeout(EVENT_WAIT).expect("exit2 finished");
    assert_eq!(s1.len() + s2.len(), 1);
    assert_eq!(fake2.shut(), vec![udid2]);
}

/// Pane boot -> win1 detaches -> win2 attaches (replaces win1) -> win2 detaches (arms T2) ->
/// win1 quits, all inside the boot's unlocked read: win2's ownership and T2 survive.
#[test]
fn simulator_pane_boot_detach_attach_detach_and_quit_in_gap() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let (win1, win2) = (window(), window());
    fake.hold_reads(true);
    let boot = {
        let lifecycle = Arc::clone(&lifecycle);
        let (udid, win1) = (udid.clone(), win1.clone());
        spawned(move || lifecycle.boot(&udid, &win1, &Cancel::default()))
    };
    fake.wait_until("boot reads", |state| state.reading == 1);
    lifecycle.detach(&udid, &win1, Some(1)).unwrap();
    fake.wait_until("T1 armed", |state| state.waits.len() == 1);
    lifecycle.attach(&udid, &win2, Some(1)).unwrap();
    lifecycle.detach(&udid, &win2, Some(2)).unwrap();
    fake.wait_until("T2 armed", |state| state.waits.len() == 2);
    let exit1 = {
        let lifecycle = Arc::clone(&lifecycle);
        let win1 = win1.clone();
        spawned(move || lifecycle.window_exit(&win1))
    };
    wait_for("win1 marked exited", || lifecycle.exited(&win1));
    fake.hold_reads(false);
    assert_eq!(
        boot.recv_timeout(EVENT_WAIT).expect("boot finished"),
        Err(Error::Canceled)
    );
    assert!(
        exit1
            .recv_timeout(EVENT_WAIT)
            .expect("exit1 finished")
            .is_empty()
    );
    assert!(fake.shut().is_empty(), "win1 quit shut down win2's device");
    assert_eq!(owners(&lifecycle, &udid), Some(BTreeSet::from([win2])));
    assert!(
        lifecycle.read().devices[&udid].detach_token.is_some(),
        "win2's Detach timer token was clobbered"
    );
    fake.advance(DETACH_SHUTDOWN_DELAY);
    fake.wait_until("T2 shuts down", |state| state.shut.contains(&udid));
}

/// A `release` that collected a device before a Detach timer emptied its `owners` does not launch
/// a redundant `shut_if_ours` (nor erase the entry under `suppressed()` while the timer is still
/// reading).
#[test]
fn simulator_release_does_not_recheck_a_device_already_emptied_by_detach_timer() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path());
    let lifecycle = install(dir.path(), fake.clone());
    // Order lexicographically so `release`'s BTreeMap pass visits `dev_a` first and `dev_b` second.
    let (mut dev_a, mut dev_b) = (ios(), ios());
    if dev_a > dev_b {
        std::mem::swap(&mut dev_a, &mut dev_b);
    }
    let win = window();
    lifecycle.boot(&dev_a, &win, &Cancel::default()).unwrap();
    lifecycle.boot(&dev_b, &win, &Cancel::default()).unwrap();
    let (token, cancel) = lifecycle.arm(&dev_b, &win).unwrap();
    let before_b_reads = fake.state.lock().reads_on.get(&dev_b).copied().unwrap_or(0);
    {
        let mut state = fake.state.lock();
        state.gated_reads.insert(dev_a.clone());
        state.gated_reads.insert(dev_b.clone());
    }
    // `release` collects `[dev_a, dev_b]` and stalls reading `dev_a`.
    let rel = {
        let lifecycle = Arc::clone(&lifecycle);
        let win = win.clone();
        spawned(move || lifecycle.release(&[win]))
    };
    fake.wait_until("release reading dev_a", |state| state.reading == 1);
    // Detach timer fires on `dev_b`, empties `owners`, and stalls reading `dev_b`.
    let fired = {
        let lifecycle = Arc::clone(&lifecycle);
        let (dev_b, win) = (dev_b.clone(), win.clone());
        spawned(move || lifecycle.detach_timer_fired(&dev_b, &win, &token, &cancel))
    };
    fake.wait_until("detach timer reading dev_b", |state| state.reading == 2);
    // Release `dev_a`'s gate while `dev_b` stays gated: `release` finishes `dev_a`, sees it
    // removed nothing from `dev_b`, and finishes immediately without starting a second read.
    {
        let mut state = fake.state.lock();
        state.gated_reads.remove(&dev_a);
        fake.changed.notify_all();
    }
    assert_eq!(
        rel.recv_timeout(EVENT_WAIT)
            .expect("release started a redundant shut_if_ours on dev_b"),
        vec![dev_a]
    );
    assert_eq!(
        fake.state.lock().reads_on.get(&dev_b).copied().unwrap_or(0),
        before_b_reads + 1,
        "release started a second boot read for dev_b"
    );
    // Now release `dev_b`'s gate: the Detach timer alone shuts `dev_b` down.
    {
        let mut state = fake.state.lock();
        state.gated_reads.remove(&dev_b);
        fake.changed.notify_all();
    }
    assert!(fired.recv_timeout(EVENT_WAIT).expect("fired finished"));
    assert_eq!(owners(&lifecycle, &dev_b), None);

    // Subcase with a legacy window connecting mid-read: `release` still does not erase `dev_b`
    // while `detach_timer_fired` is reading, so an agent call joining afterwards is kept.
    let (mut dev_c, mut dev_d) = (ios(), ios());
    if dev_c > dev_d {
        std::mem::swap(&mut dev_c, &mut dev_d);
    }
    let win2 = window();
    lifecycle.boot(&dev_c, &win2, &Cancel::default()).unwrap();
    lifecycle.boot(&dev_d, &win2, &Cancel::default()).unwrap();
    let (token2, cancel2) = lifecycle.arm(&dev_d, &win2).unwrap();
    {
        let mut state = fake.state.lock();
        state.gated_reads.insert(dev_c.clone());
        state.gated_reads.insert(dev_d.clone());
    }
    let rel2 = {
        let lifecycle = Arc::clone(&lifecycle);
        let win2 = win2.clone();
        spawned(move || lifecycle.release(&[win2]))
    };
    fake.wait_until("rel2 reading dev_c", |state| state.reading == 1);
    let fired2 = {
        let lifecycle = Arc::clone(&lifecycle);
        let (dev_d, win2) = (dev_d.clone(), win2.clone());
        spawned(move || lifecycle.detach_timer_fired(&dev_d, &win2, &token2, &cancel2))
    };
    fake.wait_until("fired2 reading dev_d", |state| state.reading == 2);
    let _older = legacy_window(dir.path());
    {
        let mut state = fake.state.lock();
        state.gated_reads.remove(&dev_c);
        fake.changed.notify_all();
    }
    assert!(
        rel2.recv_timeout(EVENT_WAIT)
            .expect("rel2 finished")
            .is_empty()
    );
    // `dev_d` is still tracked in memory for `fired2`, so `thread-x` can still join it.
    lifecycle
        .acquire(&dev_d, "thread-x", &Cancel::default())
        .unwrap();
    {
        let mut state = fake.state.lock();
        state.gated_reads.remove(&dev_d);
        fake.changed.notify_all();
    }
    assert!(!fired2.recv_timeout(EVENT_WAIT).expect("fired2 finished"));
    assert_eq!(
        owners(&lifecycle, &dev_d),
        Some(BTreeSet::from(["thread-x".into()])),
        "racing release erased dev_d under suppressed() while detach_timer_fired was reading"
    );
}

#[test]
fn simulator_isolated_thread_owns_ios_and_android_refuses_other_threads_and_allows_child_borrow() {
    let (_dir, fake, lifecycle) = setup();
    let ios_udid = ios();
    let android_udid = "android:Pixel_10".to_owned();
    let live_threads = Arc::new(Mutex::new(HashSet::from([
        "thread-a".to_owned(),
        "thread-b".to_owned(),
        "reviewer-c".to_owned(),
    ])));
    let is_live = |id: &str| live_threads.lock().contains(id);

    let busy_threads = Arc::new(Mutex::new(HashSet::from(["thread-a".to_owned()])));
    let is_busy = |id: &str| busy_threads.lock().contains(id);

    let access_a = AgentAccess {
        owner: "thread-a",
        ancestors: &[],
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &is_busy,
    };
    let access_b = AgentAccess {
        owner: "thread-b",
        ancestors: &[],
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &is_busy,
    };
    let ancestors_c = vec!["thread-a".to_owned()];
    let access_c = AgentAccess {
        owner: "reviewer-c",
        ancestors: &ancestors_c,
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &is_busy,
    };

    // Thread A leases both an iOS simulator (booted by River Pilot) and an externally-booted Android AVD.
    fake.started_elsewhere(&android_udid);
    assert_eq!(
        lifecycle
            .boot_for_agent(&ios_udid, &access_a, &Cancel::default(), || Ok(()))
            .unwrap(),
        LeaseKind::Direct
    );
    assert_eq!(
        lifecycle
            .acquire_for_agent(&android_udid, &access_a, &Cancel::default(), || Ok(()))
            .unwrap(),
        LeaseKind::Direct
    );
    let snap = lifecycle.snapshot(is_live);
    assert_eq!(snap[&ios_udid].thread_owners, vec!["thread-a"]);
    assert!(snap[&ios_udid].booted_by_pilot);
    assert_eq!(snap[&android_udid].thread_owners, vec!["thread-a"]);
    assert!(!snap[&android_udid].booted_by_pilot);

    // Unrelated Thread B is refused on both iOS and Android (boot, acquire, shutdown).
    for target in [&ios_udid, &android_udid] {
        let err = lifecycle
            .acquire_for_agent(target, &access_b, &Cancel::default(), || Ok(()))
            .unwrap_err();
        assert!(err.to_string().contains("thread-a"), "{err}");
        assert!(
            lifecycle
                .boot_for_agent(target, &access_b, &Cancel::default(), || Ok(()))
                .is_err()
        );
        assert!(
            lifecycle
                .shutdown_for_agent(target, &access_b, &Cancel::default(), || Ok(()))
                .is_err()
        );
    }
    assert!(fake.shut().is_empty());

    // Delegated child/reviewer C borrows both iOS and Android without taking ownership, and cannot
    // shut down its parent's simulator.
    for target in [&ios_udid, &android_udid] {
        assert_eq!(
            lifecycle
                .acquire_for_agent(target, &access_c, &Cancel::default(), || Ok(()))
                .unwrap(),
            LeaseKind::Borrowed {
                ancestor: "thread-a".into()
            }
        );
        let shut_err = lifecycle
            .shutdown_for_agent(target, &access_c, &Cancel::default(), || Ok(()))
            .unwrap_err();
        assert!(
            shut_err.to_string().contains("parent thread thread-a"),
            "{shut_err}"
        );
    }

    // Retiring reviewer C leaves Thread A's iOS and Android simulators untouched and running.
    live_threads.lock().remove("reviewer-c");
    assert!(lifecycle.sweep(|id| !is_live(id)).is_empty());
    assert!(fake.shut().is_empty());
    assert_eq!(
        lifecycle.snapshot(is_live)[&ios_udid].thread_owners,
        vec!["thread-a"]
    );

    // Once Thread A becomes completely idle (`!is_busy`), Thread B automatically takes over
    // Android without needing manual Release or shutting anything down!
    busy_threads.lock().remove("thread-a");
    assert_eq!(
        lifecycle
            .acquire_for_agent(&android_udid, &access_b, &Cancel::default(), || Ok(()))
            .unwrap(),
        LeaseKind::Takeover {
            previous: vec!["thread-a".into()]
        }
    );
    assert_eq!(
        lifecycle.snapshot(is_live)[&android_udid].thread_owners,
        vec!["thread-b"]
    );

    // Retiring Thread A shuts down the iOS simulator booted by River Pilot (which A still owned),
    // leaves taken-over Android owned by Thread B, and keeps Android running!
    live_threads.lock().remove("thread-a");
    assert_eq!(lifecycle.sweep(|id| !is_live(id)), vec![ios_udid]);
    assert!(!fake.shut().contains(&android_udid));
    assert_eq!(
        lifecycle.snapshot(is_live)[&android_udid].thread_owners,
        vec!["thread-b"]
    );
}

#[test]
fn simulator_window_boot_binds_thread_release_frees_without_shutdown_and_external_off_clears_lease()
{
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let win = window();

    let preds = ThreadPredicates {
        is_live: &|_| true,
        is_busy: &|_| false,
    };
    lifecycle
        .boot_for_window(
            &udid,
            &win,
            Some("thread-a"),
            true,
            &preds,
            &Cancel::default(),
        )
        .unwrap();
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-a"]
    );

    // Thread B is blocked while Thread A is busy holding the lease from manual Start.
    let access_b = AgentAccess {
        owner: "thread-b",
        ancestors: &[],
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|id| id == "thread-a",
    };
    assert!(
        lifecycle
            .acquire_for_agent(&udid, &access_b, &Cancel::default(), || Ok(()))
            .is_err()
    );

    // Clicking Release clears Thread A's lease without shutting the simulator down, preserves
    // `booted_by_pilot`, and lets Thread B claim it.
    lifecycle
        .release_thread(&udid, Some("thread-a"), Some(&win))
        .unwrap();
    assert!(fake.shut().is_empty());
    let released_snap = lifecycle.snapshot(|_| true);
    assert!(released_snap[&udid].thread_owners.is_empty());
    assert!(released_snap[&udid].booted_by_pilot);

    // Also verify releasing an agent-booted simulator with no window open arms the idle timer and
    // preserves `booted_by_pilot`, shutting it down on window exit!
    let agent_only_udid = "99999999-AAAA-BBBB-CCCC-DDDDDDDDDDDD".to_owned();
    let win_2 = window();
    let access_a_idle = AgentAccess {
        owner: "thread-a",
        ancestors: &[],
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|_| false,
    };
    lifecycle
        .boot_for_agent(&agent_only_udid, &access_a_idle, &Cancel::default(), || {
            Ok(())
        })
        .unwrap();
    lifecycle
        .release_thread(&agent_only_udid, Some("thread-a"), Some(&win_2))
        .unwrap();
    assert!(lifecycle.snapshot(|_| true)[&agent_only_udid].booted_by_pilot);
    assert!(
        lifecycle.snapshot(|_| true)[&agent_only_udid]
            .thread_owners
            .is_empty()
    );
    assert_eq!(lifecycle.window_exit(&win_2), vec![agent_only_udid]);

    lifecycle
        .acquire_for_agent(&udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-b"]
    );

    // An unreadable boot identity (`lastBootedAt` missing / discovery inconclusive) on a still-running
    // simulator owned by a busy thread MUST preserve isolation instead of wiping Thread B's lease!
    let access_c = AgentAccess {
        owner: "thread-c",
        ancestors: &[],
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|_| true,
    };
    fake.state.lock().unreadable.insert(udid.clone());
    assert!(
        lifecycle
            .boot_for_agent(&udid, &access_c, &Cancel::default(), || Ok(()))
            .is_err()
    );
    assert!(
        lifecycle
            .acquire_for_agent(&udid, &access_c, &Cancel::default(), || Ok(()))
            .is_err()
    );
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-b"],
        "unreadable boot identity on a running simulator must preserve busy owner's lease"
    );

    // Once the simulator is positively confirmed off (`Shutdown`), a stale lease clears cleanly.
    fake.state.lock().unreadable.remove(&udid);
    fake.state.lock().instances.remove(&udid);
    lifecycle
        .boot_for_agent(&udid, &access_c, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-c"]
    );
}

#[test]
fn simulator_in_flight_takeover_and_borrow_survive_owner_retirement_and_timer_expiry_and_rollback_cleanly()
 {
    let (dir, fake, lifecycle) = setup();
    let udid = ios();
    let other_udid = "22222222-3333-4444-5555-666666666666".to_owned();
    let live_threads: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(
        ["thread-a", "thread-b", "child-a"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    ));
    let lt = Arc::clone(&live_threads);
    let is_live = move |id: &str| lt.lock().contains(id);

    // Thread A boots `udid` (idle), and Thread B boots its own `other_udid`.
    let access_a = AgentAccess {
        owner: "thread-a",
        ancestors: &[],
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &|_| false,
    };
    let access_b = AgentAccess {
        owner: "thread-b",
        ancestors: &[],
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &|_| false,
    };
    lifecycle
        .boot_for_agent(&udid, &access_a, &Cancel::default(), || Ok(()))
        .unwrap();
    lifecycle
        .boot_for_agent(&other_udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();

    // 1. Provisional takeover that FAILS rolls back ONLY `udid` (restoring `thread-a`, leaving `other_udid`
    //    owned by `thread-b` and never shutting down either simulator).
    let (kind, guard) = lifecycle
        .begin_agent_action(&udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        kind,
        LeaseKind::Takeover {
            previous: vec!["thread-a".into()]
        }
    );
    guard.rollback(&is_live);
    assert!(fake.shut().is_empty());
    assert_eq!(
        lifecycle.snapshot(&is_live)[&udid].thread_owners,
        vec!["thread-a"]
    );
    assert_eq!(
        lifecycle.snapshot(&is_live)[&other_udid].thread_owners,
        vec!["thread-b"]
    );

    // 2. Borrowed action in flight when Parent A retires AND when detach timer fires:
    //    neither retirement nor timer expiry shuts down `udid` while `child-a`'s action is active!
    let ancestors_a = vec!["thread-a".to_owned()];
    let access_child = AgentAccess {
        owner: "child-a",
        ancestors: &ancestors_a,
        isolated: true,
        is_live_thread: &is_live,
        is_busy_thread: &|_| false,
    };
    let (borrow_kind, borrow_guard) = lifecycle
        .begin_agent_action(&udid, &access_child, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        borrow_kind,
        LeaseKind::Borrowed {
            ancestor: "thread-a".into()
        }
    );
    live_threads.lock().remove("thread-a");
    assert!(
        lifecycle.sweep(|id| !is_live(id)).is_empty(),
        "retiring parent while borrowed action is in flight must not shut down the simulator"
    );
    assert!(fake.shut().is_empty());
    // Advancing past DETACH_SHUTDOWN_DELAY while `borrow_guard` is still active re-arms the timer
    // instead of shutting down mid-action!
    fake.wait_until("release timer armed for active borrow", |s| {
        s.waits.len() == 1
    });
    fake.advance(DETACH_SHUTDOWN_DELAY);
    fake.wait_until("release timer re-armed while borrow still active", |s| {
        s.waits.len() == 2
    });
    assert!(fake.shut().is_empty());

    // Now Thread B starts an in-flight takeover on `udid`, commits it, and the simulator stays on!
    borrow_guard.commit();
    let (_take_kind, take_guard) = lifecycle
        .begin_agent_action(&udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();
    fake.advance(DETACH_SHUTDOWN_DELAY);
    assert!(fake.shut().is_empty());
    take_guard.commit();
    assert_eq!(
        lifecycle.snapshot(&is_live)[&udid].thread_owners,
        vec!["thread-b"]
    );

    // 3. Failed provisional action on a completely untracked root removes `simulator-devices.json`.
    let clean_dir = dir.path().join("clean-sub");
    std::fs::create_dir_all(&clean_dir).unwrap();
    let clean_lc = Arc::new(Lifecycle::new(&clean_dir, Arc::clone(&fake) as _));
    let (_k, fail_guard) = clean_lc
        .begin_agent_action(&udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();
    fail_guard.rollback(&is_live);
    assert_eq!(
        std::fs::read_dir(&clean_dir).unwrap().count(),
        0,
        "rolling back a provisional lease on an otherwise empty root must remove simulator-devices.json"
    );
}

#[test]
fn simulator_list_reconcile_preserves_android_lease_on_inconclusive_discovery_and_prunes_confirmed_off()
 {
    let (dir, fake, lifecycle) = setup();
    let android_udid = "android:Pixel_10".to_owned();
    fake.started_elsewhere(&android_udid);

    let access_a = AgentAccess {
        owner: "thread-a",
        ancestors: &[],
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|id| id == "thread-a",
    };
    let access_b = AgentAccess {
        owner: "thread-b",
        ancestors: &[],
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|id| id == "thread-a",
    };
    lifecycle
        .boot_for_agent(&android_udid, &access_a, &Cancel::default(), || Ok(()))
        .unwrap();

    // Simulate best-effort `devices_with_cancel` reporting `"Shutdown"` while Android discovery is
    // incomplete (`unreadable`): `reconcile_listed_devices` must NOT prune `thread-a`'s lease and
    // must keep advertising `InUse` / `["thread-a"]`.
    fake.state.lock().unreadable.insert(android_udid.clone());
    let pre = lifecycle.pre_list_leases();
    let mut listed = vec![super::super::Device {
        udid: android_udid.clone(),
        name: "Pixel 10".into(),
        runtime: "Android API 36".into(),
        state: "Shutdown".into(),
        screen: None,
        uptime_secs: None,
        foldable: None,
        owner_thread_ids: None,
        isolated: None,
        usage_state: None,
        active_thread_id: None,
    }];
    super::super::tool::reconcile_listed_devices(
        &lifecycle,
        dir.path(),
        &pre,
        &mut listed,
        &access_b,
        &Cancel::default(),
    );
    assert_eq!(listed[0].owner_thread_ids, Some(vec!["thread-a".into()]));
    assert_eq!(
        listed[0].usage_state,
        Some(super::super::SimulatorUsageState::InUse)
    );
    assert_eq!(
        lifecycle.snapshot(|_| true)[&android_udid].thread_owners,
        vec!["thread-a"],
        "inconclusive Android discovery during list must preserve busy thread's lease"
    );
    // When discovery recovers, unrelated Thread B is still blocked from taking over busy Thread A!
    fake.state.lock().unreadable.remove(&android_udid);
    assert!(
        lifecycle
            .acquire_for_agent(&android_udid, &access_b, &Cancel::default(), || Ok(()))
            .is_err()
    );

    // Once the emulator is positively confirmed off, `reconcile_listed_devices` prunes the stale lease.
    fake.state.lock().instances.remove(&android_udid);
    let pre_off = lifecycle.pre_list_leases();
    listed[0].owner_thread_ids = None;
    listed[0].usage_state = None;
    super::super::tool::reconcile_listed_devices(
        &lifecycle,
        dir.path(),
        &pre_off,
        &mut listed,
        &access_b,
        &Cancel::default(),
    );
    assert_eq!(listed[0].owner_thread_ids, Some(Vec::new()));
    assert_eq!(
        listed[0].usage_state,
        Some(super::super::SimulatorUsageState::Off)
    );
    assert!(!lifecycle.snapshot(|_| true).contains_key(&android_udid));
}

#[test]
fn simulator_parent_pending_boot_cancellation_preserves_active_borrowed_child_action() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    fake.hold_reads(true);

    let cancel_parent = Cancel::default();
    let lc_parent = Arc::clone(&lifecycle);
    let udid_parent = udid.clone();
    let cp = cancel_parent.clone();
    let parent_handle = std::thread::spawn(move || {
        let access_parent = AgentAccess {
            owner: "thread-parent",
            ancestors: &[],
            isolated: true,
            is_live_thread: &|_| true,
            is_busy_thread: &|_| false,
        };
        lc_parent.boot_for_agent(&udid_parent, &access_parent, &cp, || Ok(()))
    });

    // Wait until Parent's `boot_checked` has started `udid` and is parked in its unlocked `instance` read.
    fake.wait_until("parent boot parked in unlocked instance read", |s| {
        s.reading == 1
    });

    // Child begins a borrowed runtime action while Parent's boot is still pending its identity read.
    let ancestors = vec!["thread-parent".to_owned()];
    let access_child = AgentAccess {
        owner: "thread-child",
        ancestors: &ancestors,
        isolated: true,
        is_live_thread: &|_| true,
        is_busy_thread: &|_| false,
    };
    let (kind, child_guard) = lifecycle
        .begin_agent_action(&udid, &access_child, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        kind,
        LeaseKind::Borrowed {
            ancestor: "thread-parent".into()
        }
    );

    // Cancel Parent's pending boot and release the unlocked `instance` read: the simulator MUST NOT
    // be shut down underneath Child's active borrowed action!
    cancel_parent.cancel();
    fake.hold_reads(false);
    let parent_res = parent_handle.join().unwrap();
    assert_eq!(parent_res, Err(Error::Canceled));
    assert!(
        fake.shut().is_empty(),
        "canceling parent's pending boot must not shut down simulator while borrowed child action is active"
    );

    // Once Child finishes and the 10-minute idle detach timer expires, the unowned simulator shuts down cleanly.
    fake.wait_until("idle timer armed after canceled parent boot", |s| {
        s.waits.len() == 1
    });
    child_guard.commit();
    fake.advance(DETACH_SHUTDOWN_DELAY);
    wait_for(
        "idle timer shuts down simulator after child finishes",
        || fake.shut() == vec![udid.clone()],
    );
}

#[test]
fn simulator_shared_mode_allows_multiple_threads_and_detaches_caller_on_partial_shutdown() {
    let (_dir, fake, lifecycle) = setup();
    let udid = ios();
    let access_a = AgentAccess {
        owner: "thread-a",
        ancestors: &[],
        isolated: false,
        is_live_thread: &|_| true,
        is_busy_thread: &|_| true,
    };
    let access_b = AgentAccess {
        owner: "thread-b",
        ancestors: &[],
        isolated: false,
        is_live_thread: &|_| true,
        is_busy_thread: &|_| true,
    };

    lifecycle
        .boot_for_agent(&udid, &access_a, &Cancel::default(), || Ok(()))
        .unwrap();
    lifecycle
        .acquire_for_agent(&udid, &access_b, &Cancel::default(), || Ok(()))
        .unwrap();
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-a".to_owned(), "thread-b".to_owned()]
    );

    // Thread B shutting down while Thread A still shares it releases B without killing A's session.
    assert_eq!(
        lifecycle
            .shutdown_for_agent(&udid, &access_b, &Cancel::default(), || Ok(()))
            .unwrap(),
        ShutdownOutcome::KeptForOthers(vec!["thread-a".into()])
    );
    assert!(fake.shut().is_empty());
    assert_eq!(
        lifecycle.snapshot(|_| true)[&udid].thread_owners,
        vec!["thread-a".to_owned()]
    );

    // When the last live thread shuts it down, the simulator actually shuts down.
    assert_eq!(
        lifecycle
            .shutdown_for_agent(&udid, &access_a, &Cancel::default(), || Ok(()))
            .unwrap(),
        ShutdownOutcome::ShutDown
    );
    assert_eq!(fake.shut(), vec![udid]);
}
