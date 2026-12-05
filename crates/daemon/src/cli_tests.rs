use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use tracing::level_filters::LevelFilter;
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

use crate::cli::{log_filter, loggable, logger_with, subscriber_with};

/// Serializes tests in this crate that register `tracing::Dispatch` instances.
/// `tracing-subscriber`'s `EnvFilter::enabled` checks `self.dynamics.max_level >= *level`,
/// which rejects `debug_span!("detail")` under `[detail]=info` (`INFO >= DEBUG` is
/// false). When `[detail]=info` is the sole registered `Dispatch`, its
/// `register_callsite` returns `Interest::always()` and `enabled()` is bypassed;
/// when another test concurrently holds a `Dispatch` whose `register_callsite`
/// returns `never`/`sometimes`, the merged callsite interest degrades to
/// `Interest::sometimes()`, invoking `enabled()` and dropping the span.
static DISPATCH_LOCK: Mutex<()> = Mutex::new(());

/// Runs `body` with the `Dispatch` built by `make` installed on this thread,
/// holding `DISPATCH_LOCK` across `Dispatch::new` (which rebuilds callsite
/// interest under `LOCKED_DISPATCHERS.write()`), execution, and drop so only
/// one `Dispatch` is registered at a time.
fn with_logger<R>(make: impl FnOnce() -> tracing::Dispatch, body: impl FnOnce() -> R) -> R {
    let _guard = DISPATCH_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dispatch = make();
    let result = tracing::dispatcher::with_default(&dispatch, body);
    drop(dispatch);
    result
}

/// What the daemon's log wrote, kept for the test to read.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'writer> MakeWriter<'writer> for Captured {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self {
        self.clone()
    }
}

/// tungstenite logs each frame it reads at trace, a phone's hello and its
/// pairing code among them. However much `RIVER_PILOT_DAEMON_LOG` asks for, the
/// socket libraries log nothing below info.
#[test]
fn the_log_never_records_what_a_socket_carries_even_at_trace() {
    let captured = Captured::default();
    with_logger(
        || logger_with(captured.clone(), log_filter(Some("trace"))),
        || {
            tracing::trace!(target: "tungstenite::protocol", "received frame code=SENTINEL-CODE");
            tracing::debug!(target: "tokio_tungstenite", "frame SENTINEL-DEBUG");
            tracing::trace!(target: "rustls::conn", "SENTINEL-TLS");
            tracing::info!(target: "tungstenite::protocol", "a socket closed");
            tracing::trace!(target: "river_pilot_core::phones", "listening");
            tracing::trace!(target: "tungstenite_like", "another crate's trace");
        },
    );
    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("SENTINEL"), "{text}");
    assert!(text.contains("a socket closed"), "{text}");
    assert!(text.contains("listening"), "{text}");
    assert!(text.contains("another crate's trace"), "{text}");
}

/// The daemon's log as it was before its level filter went outermost, for
/// `RIVER_PILOT_DAEMON_LOG` holding `value`: `loggable` outside the filter, and
/// the filter read as it was, with the default it had.
fn logger_before(writer: Captured, value: Option<&str>) -> tracing::Dispatch {
    use tracing_subscriber::{Layer, filter::filter_fn, layer::SubscriberExt};
    let filter = value
        .and_then(|value| EnvFilter::builder().parse(value).ok())
        .unwrap_or_else(|| EnvFilter::new("info,river_pilot_core=info"));
    let format = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .log_internal_errors(false)
        .with_filter(filter)
        .with_filter(filter_fn(loggable));
    tracing_subscriber::registry().with(format).into()
}

/// Logs at every level to `target`.
macro_rules! every_level {
    ($target:literal) => {
        tracing::error!(target: $target, field = 1, "an error");
        tracing::warn!(target: $target, field = 2, "a warning");
        tracing::info!(target: $target, field = 3, "some info");
        tracing::debug!(target: $target, field = 4, "a detail");
        tracing::trace!(target: $target, field = 5, "a trace");
    };
}

/// Everything the comparison logs: each level to the daemon's own targets,
/// the socket libraries, a crate whose name starts with one of theirs, and
/// another library; and events in spans of each kind a filter can pick out.
fn log_everything() {
    every_level!("river_pilot_core");
    every_level!("river_pilot_core::phones");
    every_level!("river_pilot_daemon::run");
    every_level!("tungstenite");
    every_level!("tungstenite::protocol");
    every_level!("tokio_tungstenite");
    every_level!("rustls::conn");
    every_level!("tungstenite_like");
    every_level!("hyper::proto");
    tracing::info_span!(target: "river_pilot_core::queue", "work", job = 7).in_scope(|| {
        every_level!("river_pilot_core::queue");
        every_level!("hyper::proto");
        every_level!("tungstenite::protocol");
    });
    tracing::info_span!(target: "river_pilot_core::queue", "work", job = 8).in_scope(|| {
        every_level!("river_pilot_core::queue");
    });
    tracing::debug_span!(target: "river_pilot_daemon::run", "detail").in_scope(|| {
        every_level!("river_pilot_daemon::run");
    });
    tracing::trace_span!(target: "river_pilot_core::queue", "quiet").in_scope(|| {
        every_level!("river_pilot_core::queue");
    });
    tracing::debug_span!(target: "tungstenite::protocol", "socket", job = 7).in_scope(|| {
        every_level!("river_pilot_core::phones");
        every_level!("tungstenite::protocol");
    });
    let socket = tracing::debug_span!(
        target: "tungstenite::protocol",
        "socket",
        job = tracing::field::Empty
    );
    socket.record("job", 7);
    socket.in_scope(|| {
        every_level!("river_pilot_core::queue");
    });
}

/// What `dispatch` writes for `log_everything`, each line without its time.
fn recorded(dispatch: impl FnOnce(Captured) -> tracing::Dispatch) -> Vec<String> {
    let captured = Captured::default();
    with_logger(|| dispatch(captured.clone()), log_everything);
    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    text.lines()
        .map(|line| {
            line.split_once(' ')
                .map_or(line, |(_, rest)| rest)
                .to_owned()
        })
        .collect()
}

/// The order of the log's filters changes only what an unrecorded `trace!`
/// costs: with `RIVER_PILOT_DAEMON_LOG` unset, empty, unreadable, or asking for
/// levels, targets, the socket libraries below info, or spans and fields
/// (among them a span below the level asked for, a socket library's span,
/// and a field recorded after its span began), the log records the same
/// lines as it did with `loggable` outermost and the default it had.
#[test]
fn the_log_records_the_same_lines_with_its_level_filter_outermost() {
    for value in [
        None,
        Some(""),
        Some("off"),
        Some("river_pilot_core=loud"),
        Some("error"),
        Some("warn"),
        Some("debug"),
        Some("trace"),
        Some("river_pilot_core=trace"),
        Some("info,river_pilot_daemon=debug,hyper=off"),
        Some("info,tungstenite=trace,rustls=debug,tungstenite_like=trace"),
        Some("warn,[work]=trace"),
        Some("info,[work{job=7}]=debug"),
        Some("[detail]=info"),
        Some("off,[detail]=info"),
        Some("info,[detail]=info"),
        Some("info,[detail]=off"),
        Some("[socket]=trace"),
        Some("[socket{job=7}]=debug"),
        Some("info,[socket{job=7}]=debug"),
        Some("info,river_pilot_core[{field}]=trace"),
    ] {
        let before = recorded(|writer| logger_before(writer, value));
        let after = recorded(|writer| logger_with(writer, log_filter(value)));
        assert_eq!(after, before, "RIVER_PILOT_DAEMON_LOG={value:?}");
        // An empty value asks for nothing, as does `off`; the socket ones
        // only for what is logged in the tungstenite spans, which `loggable`
        // keeps from the filter.
        if !matches!(
            value,
            Some("" | "off" | "[socket]=trace" | "[socket{job=7}]=debug")
        ) {
            assert!(
                !after.is_empty(),
                "RIVER_PILOT_DAEMON_LOG={value:?} logged nothing"
            );
        }
    }
    let by_default = recorded(|writer| logger_with(writer, log_filter(None)));
    for target in [
        "river_pilot_core::phones",
        "river_pilot_daemon::run",
        "hyper::proto",
        "tungstenite::protocol",
    ] {
        let line = format!(" INFO {target}: some info field=3");
        assert!(by_default.contains(&line), "{line} in {by_default:#?}");
    }
    assert!(
        !by_default
            .iter()
            .any(|line| line.contains("a detail") || line.contains("a trace")),
        "{by_default:#?}"
    );
}

/// The daemon's log gives tracing the most verbose level its filter lets
/// through, so a `trace!` or `debug!` the log never records stops at its
/// callsite's level check rather than running the filters on every call.
/// A filter on spans or fields gives none, as before: a span below the
/// level that a `[span]` directive asks about must still be made.
///
/// Never quieter than info: the relay-health layer beside the log reads
/// the relay client's info lines (a relay saying the connection is healthy
/// again), so a log at warn hints info. What the log at warn never records,
/// such as an info line anywhere else, is still turned off at its callsite.
#[test]
fn the_log_lets_tracing_skip_what_it_never_records_at_the_callsite() {
    let hint = |value: Option<&str>| {
        tracing::Subscriber::max_level_hint(&subscriber_with(std::io::sink, log_filter(value)))
    };
    assert_eq!(hint(None), Some(LevelFilter::INFO));
    assert_eq!(hint(Some("warn")), Some(LevelFilter::INFO));
    static CALLSITE: tracing::callsite::DefaultCallsite =
        tracing::callsite::DefaultCallsite::new(&META);
    static META: tracing::Metadata<'static> = tracing::Metadata::new(
        "an info line",
        "river_pilot_core::queue",
        tracing::Level::INFO,
        None,
        None,
        None,
        tracing::field::FieldSet::new(&[], tracing::callsite::Identifier(&CALLSITE)),
        tracing::metadata::Kind::EVENT,
    );
    let at_warn = subscriber_with(std::io::sink, log_filter(Some("warn")));
    assert!(
        tracing::Subscriber::register_callsite(&at_warn, &META).is_never(),
        "an info line outside the relay client stays off at its callsite"
    );
    assert_eq!(
        hint(Some("info,river_pilot_core=debug")),
        Some(LevelFilter::DEBUG)
    );
    assert_eq!(hint(Some("trace")), Some(LevelFilter::TRACE));
    assert_eq!(hint(Some("[detail]=info")), None);
    assert_eq!(hint(Some("info,[socket{job=7}]=debug")), None);
    assert_eq!(hint(Some("info,river_pilot_core[{field}]=trace")), None);
}

/// A `[span]` directive in `RIVER_PILOT_DAEMON_LOG` logs what its span holds: the
/// lines inside a span it picks, at the level it asks for, and none below
/// that level, while iroh's own filter is part of the log.
#[test]
fn a_span_directive_records_the_lines_inside_its_span() {
    let captured = Captured::default();
    with_logger(
        || logger_with(captured.clone(), log_filter(Some("[detail]=info"))),
        || {
            tracing::debug_span!(target: "river_pilot_daemon::run", "detail").in_scope(|| {
                tracing::info!(target: "river_pilot_daemon::run", "SENTINEL-INSIDE");
                tracing::debug!(target: "river_pilot_daemon::run", "SENTINEL-BELOW");
            });
        },
    );
    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("SENTINEL-INSIDE"), "{text}");
    assert!(!text.contains("SENTINEL-BELOW"), "{text}");
}

/// iroh's lines follow the log's level: at its usual level only warnings
/// and errors, without the routine NAT warning; once the log runs at debug,
/// iroh's debug lines too, that warning among them.
#[test]
fn iroh_logs_follow_the_daemons_log_level() {
    let usual = Captured::default();
    let emit = || {
        tracing::debug!(target: "iroh::socket", "SENTINEL-IROH-DEBUG");
        tracing::info!(target: "iroh::socket", "SENTINEL-IROH-INFO");
        tracing::warn!(target: "iroh::net_report::report", "IPv4 address detected by QAD varies by destination");
        tracing::warn!(target: "iroh::socket", "SENTINEL-IROH-WARN");
    };
    with_logger(
        || logger_with(usual.clone(), EnvFilter::new("info,river_pilot_core=info")),
        emit,
    );
    let text = String::from_utf8(usual.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("SENTINEL-IROH-WARN"), "{text}");
    assert!(!text.contains("SENTINEL-IROH-INFO"), "{text}");
    assert!(!text.contains("SENTINEL-IROH-DEBUG"), "{text}");
    assert!(!text.contains("varies by destination"), "{text}");

    let debug = Captured::default();
    with_logger(|| logger_with(debug.clone(), EnvFilter::new("debug")), emit);
    let text = String::from_utf8(debug.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("SENTINEL-IROH-DEBUG"), "{text}");
    assert!(text.contains("varies by destination"), "{text}");
}
