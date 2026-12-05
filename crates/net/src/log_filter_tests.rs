use std::sync::Arc;

use parking_lot::Mutex;
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    Layer,
    layer::{Context, SubscriberExt},
};

use crate::log_filter::{IrohLogFilter, RelayHealth, clear_duplicate_key, duplicate_key};

/// Serializes tests in this module that install scoped `tracing` subscribers
/// or mutate the process-global duplicate-key latch. `Dispatch::new` rebuilds
/// callsite interest under `LOCKED_DISPATCHERS.write()`, so we avoid calling
/// `tracing::callsite::rebuild_interest_cache()` (which runs lockless under
/// `Rebuilder::JustOne` and could race `endpoint_tests::capture()`).
static SUBSCRIBER_LOCK: Mutex<()> = Mutex::new(());

fn with_isolated_subscriber<S, R>(make: impl FnOnce() -> S, body: impl FnOnce() -> R) -> R
where
    S: Subscriber + Send + Sync + 'static,
{
    let _guard = SUBSCRIBER_LOCK.lock();
    let dispatch = tracing::Dispatch::new(make());
    let result = tracing::dispatcher::with_default(&dispatch, body);
    drop(dispatch);
    result
}

/// Keeps each event's target and message.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<(String, String)>>>);

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for Captured {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut text = Text(String::new());
        event.record(&mut text);
        self.0
            .lock()
            .push((event.metadata().target().to_owned(), text.0));
    }
}

#[test]
fn iroh_writes_only_warnings_and_errors_less_the_routine_nat_warning() {
    let captured = Captured::default();
    with_isolated_subscriber(
        || {
            tracing_subscriber::registry()
                .with(captured.clone().with_filter(IrohLogFilter::default()))
        },
        || {
            tracing::warn!(target: "iroh::net_report::report", "IPv4 address detected by QAD varies by destination");
            tracing::warn!(target: "iroh::net_report::report", "IPv6 address detected by QAD varies by destination");
            tracing::warn!(target: "iroh::net_report::report", "net report failed");
            tracing::info!(target: "iroh::socket", "routine iroh information");
            tracing::debug!(target: "noq_proto::connection", "packet details");
            tracing::warn!(target: "iroh_relay::client", "Relay server reports problem");
            tracing::error!(target: "portmapper", "mapping failed");
            tracing::info!(target: "river_pilot_net::endpoint", "connection closed");
            tracing::info!(target: "irohx", "a crate that only looks like iroh");
            tracing::warn!(target: "river_pilot_core::phones", "varies by destination, but not iroh's");
            tracing::error!(target: "iroh::socket::remote_map", "Failed to convert addr to transport addr: Unknown relay mapped addr");
            tracing::error!(target: "iroh::endpoint::connection", mapped_addr = "[fd15:70a:510b::1]:7", "Incoming::remote_addr: invalid mapped address");
            tracing::error!(target: "iroh::socket::remote_map", "Failed to convert addr to transport addr: Mixed mapped addr has no transport address");
        },
    );
    let kept: Vec<(String, String)> = captured.0.lock().clone();
    let messages: Vec<&str> = kept.iter().map(|(_, message)| message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "net report failed",
            "Relay server reports problem",
            "mapping failed",
            "connection closed",
            "a crate that only looks like iroh",
            "varies by destination, but not iroh's",
            "Failed to convert addr to transport addr: Mixed mapped addr has no transport address",
        ],
        "{kept:?}"
    );
}

#[test]
fn at_debug_the_lines_dropped_at_the_usual_level_are_kept() {
    let captured = Captured::default();
    with_isolated_subscriber(
        || {
            tracing_subscriber::registry()
                .with(captured.clone().with_filter(IrohLogFilter::debug()))
        },
        || {
            tracing::error!(target: "iroh::endpoint::connection", mapped_addr = "[fd15:70a:510b::1]:7", "Incoming::remote_addr: invalid mapped address");
            tracing::error!(target: "iroh::socket::remote_map", "Failed to convert addr to transport addr: Unknown relay mapped addr");
            tracing::warn!(target: "iroh::net_report::report", "IPv4 address detected by QAD varies by destination");
            tracing::debug!(target: "noq_proto::connection", "packet details");
            tracing::trace!(target: "noq_proto::connection", "every byte");
        },
    );
    let kept: Vec<String> = captured
        .0
        .lock()
        .iter()
        .map(|(_, message)| message.clone())
        .collect();
    assert_eq!(
        kept,
        [
            "Incoming::remote_addr: invalid mapped address",
            "Failed to convert addr to transport addr: Unknown relay mapped addr",
            "IPv4 address detected by QAD varies by destination",
            "packet details",
        ]
    );
}

/// A callsite's interest, known from its target and level: always outside
/// iroh's stack (a filter that tracks spans beside this one needs it),
/// never for iroh's lines below the filter's floor, sometimes where a
/// routine warning is told apart by its message, and always for the rest.
#[test]
fn each_callsite_gets_the_interest_its_target_and_level_decide() {
    macro_rules! callsite {
        ($target:literal, $level:expr) => {{
            static CALLSITE: tracing::callsite::DefaultCallsite =
                tracing::callsite::DefaultCallsite::new(&META);
            static META: tracing::Metadata<'static> = tracing::Metadata::new(
                "a line",
                $target,
                $level,
                None,
                None,
                None,
                tracing::field::FieldSet::new(&[], tracing::callsite::Identifier(&CALLSITE)),
                tracing::metadata::Kind::EVENT,
            );
            &META
        }};
    }
    let interest = |filter: IrohLogFilter, meta: &'static tracing::Metadata<'static>| {
        <IrohLogFilter as tracing_subscriber::layer::Filter<tracing_subscriber::Registry>>::callsite_enabled(&filter, meta)
    };
    let usual = IrohLogFilter::default();
    let ours = callsite!("river_pilot_daemon::run", tracing::Level::TRACE);
    assert!(interest(usual, ours).is_always());
    assert!(interest(IrohLogFilter::debug(), ours).is_always());
    let iroh_debug = callsite!("iroh::socket", tracing::Level::DEBUG);
    assert!(interest(usual, iroh_debug).is_never());
    assert!(interest(IrohLogFilter::debug(), iroh_debug).is_always());
    let iroh_warn = callsite!("iroh::socket", tracing::Level::WARN);
    assert!(interest(usual, iroh_warn).is_always());
    let routine = callsite!("iroh::net_report::report", tracing::Level::WARN);
    assert!(interest(usual, routine).is_sometimes());
    assert!(interest(IrohLogFilter::debug(), routine).is_always());
}

/// iroh only logs what a relay says about this endpoint's connection: the
/// layer latches another endpoint taking this id, invokes the registered
/// hook, and does not clear on a subsequent healthy message (only an explicit
/// `clear_duplicate_key` clears it).
#[test]
fn a_relay_saying_another_endpoint_took_this_id_raises_the_warning() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let _guard = SUBSCRIBER_LOCK.lock();
    clear_duplicate_key();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_hook = fired.clone();
    crate::log_filter::on_duplicate_key(move || {
        fired_hook.fetch_add(1, Ordering::SeqCst);
    });
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry().with(RelayHealth.with_filter(RelayHealth::filter())),
    );
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::warn!(target: "river_pilot_core::phones", "Another endpoint connected with the same endpoint id. No more messages will be received.");
        tracing::debug!(target: "iroh::socket::transports::relay::actor", "Relay server reports problem: Another endpoint connected with the same endpoint id. No more messages will be received.");
    });
    assert!(
        !duplicate_key(),
        "only the relay client's own lines, at info and above"
    );
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::warn!(target: "iroh::socket::transports::relay::actor", "Relay server reports problem: Another endpoint connected with the same endpoint id. No more messages will be received.");
    });
    assert!(duplicate_key());
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "iroh::socket::transports::relay::actor", "Relay server reports: The connection is healthy and has recovered from previous problems");
    });
    drop(dispatch);
    assert!(
        duplicate_key(),
        "Status::Healthy must not clear a latched duplicate-key warning"
    );
    clear_duplicate_key();
    assert!(!duplicate_key());
}
