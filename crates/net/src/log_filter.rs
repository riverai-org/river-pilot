//! What iroh and the libraries under it may write to the daemon's log.
//!
//! At the log's usual level: warnings and errors only, less two kinds of
//! line that say nothing to fix:
//! - the warning iroh gives whenever a NAT maps this machine to a different
//!   address for each destination;
//! - the two errors iroh logs for a packet whose source address falls in
//!   the private prefix iroh uses inside for relayed paths. iroh treats such
//!   a packet as the direct source it says it is, the cautious reading; but
//!   since a packet from that prefix may be spoofing it, these lines are
//!   kept for a log at debug ([`IrohLogFilter::debug`]), never thrown away
//!   there.
//!
//! At debug, every line of iroh's stack at debug and above passes, those
//! included.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;

use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    subscriber::Interest,
};
use tracing_subscriber::layer::{Context, Filter, Layer};

/// The crates of iroh's stack, by their log targets.
const IROH_STACK: &[&str] = &[
    "iroh",
    "iroh_base",
    "iroh_dns",
    "iroh_metrics",
    "iroh_relay",
    "igd_next",
    "n0_dns_resolver",
    "n0_error",
    "n0_future",
    "n0_watcher",
    "netdev",
    "netwatch",
    "noq",
    "noq_proto",
    "noq_udp",
    "portmapper",
];

/// The routine lines dropped, by where each comes from and what it says.
const ROUTINE: &[(&str, &str)] = &[
    ("iroh::net_report", "varies by destination"),
    ("iroh::socket::remote_map", "Unknown relay mapped addr"),
    (
        "iroh::endpoint::connection",
        "remote_addr: invalid mapped address",
    ),
];

fn under(target: &str, module: &str) -> bool {
    target
        .strip_prefix(module)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

fn in_stack(target: &str) -> bool {
    IROH_STACK.iter().any(|crate_name| {
        target
            .strip_prefix(crate_name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

/// A per-layer filter: everything outside iroh's stack passes; inside it,
/// what the module comment says, for a log at its usual level (the
/// default) or at debug.
#[derive(Clone, Copy, Debug, Default)]
pub struct IrohLogFilter {
    debug: bool,
}

impl IrohLogFilter {
    /// For a log at debug: iroh's lines at debug and above, all of them.
    pub fn debug() -> Self {
        Self { debug: true }
    }

    /// The quietest level of iroh's lines it keeps.
    fn floor(self) -> Level {
        if self.debug {
            Level::DEBUG
        } else {
            Level::WARN
        }
    }
}

impl<S> Filter<S> for IrohLogFilter {
    fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        !in_stack(metadata.target()) || *metadata.level() <= self.floor()
    }

    /// What each callsite will always get, known from its target and level
    /// alone. A filter that left every callsite "sometimes" (the default)
    /// kept the log from honouring `[span]` directives: tracing's per-layer
    /// filtering then never let the span filter beside this one track the
    /// spans it picks, and their lines were lost.
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        if !in_stack(metadata.target()) {
            return Interest::always();
        }
        if *metadata.level() > self.floor() {
            return Interest::never();
        }
        // A routine warning is told apart by its message, event by event.
        if !self.debug
            && ROUTINE
                .iter()
                .any(|(module, _)| under(metadata.target(), module))
        {
            return Interest::sometimes();
        }
        Interest::always()
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        if self.debug {
            return true;
        }
        let target = event.metadata().target();
        let Some(text) = ROUTINE
            .iter()
            .find(|(module, _)| under(target, module))
            .map(|(_, text)| *text)
        else {
            return true;
        };
        let mut message = Message { text, found: false };
        event.record(&mut message);
        !message.found
    }
}

/// Whether an event's message holds `text`.
struct Message {
    text: &'static str,
    found: bool,
}

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" && value.contains(self.text) {
            self.found = true;
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" && format!("{value:?}").contains(self.text) {
            self.found = true;
        }
    }
}

/// Where iroh's relay client logs what a relay server tells it.
const RELAY_CLIENT: &str = "iroh::socket::transports::relay";

/// What a relay server says when another endpoint connects with this one's
/// id: a copied data directory, a cloned VM, or a stolen key.
const SAME_ID: &str = "Another endpoint connected with the same endpoint id";

static DUPLICATE_KEY: AtomicBool = AtomicBool::new(false);

type DuplicateKeyHook = Arc<dyn Fn() + Send + Sync>;

static ON_DUPLICATE_KEY: Mutex<Option<DuplicateKeyHook>> = Mutex::new(None);

/// Whether a relay reported that another endpoint connected with this
/// daemon's id ([`RelayHealth`]). Once set, stays latched across relay
/// recovery (`Status::Healthy`) and restarts until explicitly cleared by a
/// connection-key reset ([`clear_duplicate_key`]).
pub fn duplicate_key() -> bool {
    DUPLICATE_KEY.load(Ordering::Acquire)
}

/// Records a duplicate-key report from a relay, latching [`duplicate_key`]
/// and invoking the registered hook (if any).
pub fn note_duplicate_key() {
    // Latch until an explicit key reset; never clear on a subsequent
    // Status::Healthy message from the relay.
    DUPLICATE_KEY.store(true, Ordering::Release);
    let hook = ON_DUPLICATE_KEY.lock().clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// Restores the latched duplicate-key flag at startup when a persisted
/// marker is present on disk, without re-triggering the live relay hook.
pub fn mark_duplicate_key() {
    DUPLICATE_KEY.store(true, Ordering::Release);
}

/// Clears the latched duplicate-key flag, called only on an explicit
/// connection-key reset (`phone_reset`).
pub fn clear_duplicate_key() {
    DUPLICATE_KEY.store(false, Ordering::Release);
}

/// Registers a lightweight callback invoked whenever [`RelayHealth`] observes
/// a duplicate-key report from a relay server. The callback runs inside a
/// tracing layer so it must not perform blocking I/O or log synchronously.
pub fn on_duplicate_key(hook: impl Fn() + Send + Sync + 'static) {
    *ON_DUPLICATE_KEY.lock() = Some(Arc::new(hook));
}

/// A layer that hears what relay servers tell iroh's relay client about
/// another endpoint connecting with this daemon's id ([`duplicate_key`]).
/// iroh only logs these, so this is where the daemon learns of them. Give it
/// [`RelayHealth::filter`], so it sees nothing else.
#[derive(Clone, Copy, Debug, Default)]
pub struct RelayHealth;

impl RelayHealth {
    /// The events this layer reads: the relay client's, at info and above,
    /// with that level as its hint.
    pub fn filter<S>() -> impl Filter<S> {
        tracing_subscriber::filter::filter_fn(|metadata| {
            under(metadata.target(), RELAY_CLIENT) && *metadata.level() <= Level::INFO
        })
        .with_max_level_hint(Level::INFO)
    }

    /// [`RelayHealth::filter`] beside a log that filters by span (a
    /// `[span]` directive): the same events, and every span, which this
    /// layer never reads, with no hint. A layer filter beside the log that
    /// turns a span off keeps the log's span filter from following it, and
    /// the lines inside it are lost; such a log gives no hint either.
    pub fn filter_with_spans<S>() -> impl Filter<S> {
        tracing_subscriber::filter::filter_fn(|metadata| {
            metadata.is_span()
                || (under(metadata.target(), RELAY_CLIENT) && *metadata.level() <= Level::INFO)
        })
    }
}

impl<S: Subscriber> Layer<S> for RelayHealth {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if !under(event.metadata().target(), RELAY_CLIENT) {
            return;
        }
        let mut same = Message {
            text: SAME_ID,
            found: false,
        };
        event.record(&mut same);
        if same.found {
            note_duplicate_key();
        }
    }
}
