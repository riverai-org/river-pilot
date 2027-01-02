//! The client's side of a link: a control connection and a data connection
//! to one daemon, each opened, watched, and reopened on its own.
//!
//! A call goes on the connection its `Request::lane` names. A control call
//! stays pending until the daemon settles it: when the control connection
//! drops, a call not yet sent goes out on the next one, and one already
//! sent goes again, with the same id, only while the daemon can still
//! answer a repeat from its reply cache (the same daemon process, within
//! `REPLY_CACHE`) or when running it twice is harmless
//! (`Request::replay_safe`). Any other fails with a link error, since it
//! may have run. Nothing on this side times a call out. A data call fails
//! when its connection drops; the resync that follows asks again.
//!
//! A daemon that predates the split has no `river-pilot-daemon link`; the link
//! then speaks that daemon's single `attach` stream instead.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use futures_util::FutureExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot},
};
use tracing::{debug, error, info, warn};

use super::{
    conn::{
        Liveness, NativeFailure, Opened, Running, Transport, ZstdWriter, keep_stderr, read_lines,
    },
    delta::{Decoder, Delta},
    serve::{
        Audience, DATA_WINDOW, REPLY_CACHE, Uncertain, WINDOW_MAX, as_told, forward_events,
        may_have_run, panicked, wanted,
    },
    tail::{Cursor, Rebuilt, TAIL},
    wire::{
        CallId, ClientId, ControlMsg, DATA_ZSTD, DataMsg, Hello, KEEP_AWAKE_STATE, Lane, Line,
        Outcome, PROTOCOL, Role, encode,
    },
};
use crate::{
    app::{Events, Platform},
    log::Seq,
    session::{ATTACH, ATTACHED, Call, Frame, PlatformFrame, RESYNC, Request},
};

/// How long a connection may take to answer its hello once the far end
/// runs: from `ssh::READY` over ssh, from its start for a local command
/// (`Transport::readies`). It covers the daemon's own answer, never ssh's
/// setup, and bounds opening a connection, never a call.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_MIN: Duration = Duration::from_millis(500);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
/// Fast refresh cadence while a remote host reports `RIVER_PILOT_MIGRATING`.
const MIGRATING_POLL: Duration = Duration::from_secs(2);
/// Polite re-probe cadence when a remote host reports `RIVER_PILOT_MISSING`.
const MISSING_POLL: Duration = Duration::from_secs(15);
/// Wire prefix emitted on stdout by a remote host actively migrating to River Pilot.
pub const MIGRATING_PREFIX: &str = "RIVER_PILOT_MIGRATING ";
/// Wire sentinel emitted by the remote probe when River Pilot is not installed yet.
pub const MISSING_SENTINEL: &str = "RIVER_PILOT_MISSING";
/// How often each connection pings and checks its silence.
const PING_INTERVAL: Duration = Duration::from_secs(1);
/// A control connection that sends nothing this long after a ping is
/// dead. Control carries only small lines, so a pong is never queued
/// behind much.
pub const CONTROL_SILENCE: Duration = Duration::from_secs(15);
/// The slowest upload rate a link is given the benefit of the doubt for, in
/// bytes per second: a ping queued behind a line waits until the line could
/// have gone out at this rate.
const UPLOAD_FLOOR: usize = 4 * 1024;
/// A data connection that sends nothing this long after a ping is dead.
/// Its pongs wait behind at most `DATA_WINDOW` bytes.
pub const DATA_SILENCE: Duration = Duration::from_secs(25);
/// The bound for a probe asked for by wake, focus, or ⌘R: a live
/// connection answers it and is left alone.
const PROBE_LIMIT: Duration = Duration::from_secs(5);
/// Silence on either connection, with no line arriving on it, after which
/// the link reports the daemon quiet.
const QUIET_AFTER: Duration = Duration::from_secs(5);
/// How far the wall clock may run ahead of the monotonic clock between two
/// pings before the link reports that the machine slept.
const SLEPT_AFTER: Duration = Duration::from_secs(5);
/// The least time between round-trip reports that change only the samples.
const SAMPLES_EVERY: Duration = Duration::from_secs(1);

/// How long after a far end said it serves no `river-pilot/link/1` its link
/// dials `river-pilot/ssh/1` without asking again, unless asked to reconnect:
/// a daemon updated in the meantime is linked natively from then on.
const NATIVE_RECHECK: Duration = Duration::from_secs(10 * 60);

/// Why a native connection gave way to `river-pilot/ssh/1`.
const NOT_LINKED_RETRY: &str =
    "reconnecting through river-pilot/ssh/1: the far end grants this computer no native links";

/// How long to wait for a failing child and its stderr pipe to finish draining
/// after stdout closes before killing/aborting, so buffered diagnostics (such
/// as an older daemon's `unrecognized subcommand` or SSH errors) are never
/// truncated when stdout EOF races stderr.
const STDERR_DRAIN: Duration = Duration::from_millis(500);

/// The prefix every error for an absent link starts with, so the interface
/// can tell "the host refused" from "the host is unreachable".
pub const LINK_ERROR: &str = "[link] ";

/// What a daemon says when the link dropped mid-call and it cannot tell
/// whether the repeated call already ran. Earlier daemons word it the same
/// way, so a client can treat it as unconfirmed, not refused.
pub const REPLAY_UNKNOWN: &str = "may have run before the link dropped";

fn link_error(message: &str) -> String {
    format!("{LINK_ERROR}{message}")
}

/// A call this end did not send, and never keeps for a later connection: a
/// window's usage events, or turning usage analytics on
/// (`Request::only_while_connected`), while the control connection is down,
/// or a call asked only of a host (`Link::request_unless`) while what holds
/// it off holds the host the daemon said hello as. One that goes only while
/// connected, sent, that the connection drops before its answer ends the
/// same way.
#[derive(Debug)]
pub struct Unsent;

impl std::fmt::Display for Unsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Not sent: the link to the daemon is down, and this never waits for it")
    }
}

impl std::error::Error for Unsent {}

/// What holds off a call asked only of a daemon (`Link::request_unless`),
/// read as it is queued and again by the connection's writer just before
/// its bytes go out: the host id the daemon on the control connection said
/// hello as, and that connection (`Link::connection`).
pub type Holds = Arc<dyn Fn(&str, u64) -> bool + Send + Sync>;

/// A call asked only of a daemon, answered (`Link::request_unless`): the
/// host id that daemon said hello as, and the control connection it was
/// written on (`Link::connection`), whose answer this is.
#[derive(Debug, Clone)]
pub struct Written {
    pub host: String,
    pub connection: u64,
    pub answer: Value,
}

/// A link to one daemon, kept open for as long as the process runs.
/// Answers a call the daemon makes over a peer's control connection.
pub type Handler = Arc<
    dyn Fn(String, Request) -> std::pin::Pin<Box<dyn Future<Output = Result<Value>> + Send>>
        + Send
        + Sync,
>;

/// This end of a link: what it tells the daemon in its hello, where the
/// daemon's events and platform frames go, and, for a daemon dialing a
/// peer, how the peer's calls are answered and which of this end's own
/// frames go up the data connection. An app leaves `host`, `handler` and
/// `broadcast` empty.
pub struct Side {
    pub host: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub events: Arc<dyn Events>,
    pub platform: Arc<dyn Platform>,
    pub handler: Option<Handler>,
    pub broadcast: Option<broadcast::Sender<Arc<str>>>,
}

pub struct Link {
    label: String,
    transport: Transport,
    /// `HANDSHAKE_TIMEOUT`, shorter in a test.
    handshake: Duration,
    side: Side,
    events: Arc<dyn Events>,
    platform: Arc<dyn Platform>,
    client: ClientId,
    stopped: AtomicBool,
    /// Woken by `stop`: a connection still in its setup, which takes as long
    /// as its ssh's does, ends then rather than linking after it.
    stopping: tokio::sync::Notify,
    /// Whether the daemon's data connection said it is shared: its URL and
    /// path opener frames are then held back from this end.
    data_shared: AtomicBool,
    /// The far end is a shared daemon, pinned as one: this end links to it
    /// one way from then on (`pin_shared`), until the user removes it.
    remote_shared: AtomicBool,
    /// This end says hello as a client (no host), never as a peer.
    client_mode: AtomicBool,
    /// The remote daemon's hello lacked `RIVER_PILOT_EVENTS` on a flavor with
    /// `RemoteDaemonFallback`, so wire event names translate between
    /// `fallback.event_prefix` and `"river-pilot-"`.
    peer_uses_fallback_events: AtomicBool,
    next_call: AtomicU64,
    next_ping: AtomicU64,
    control: Half,
    data: Half,
    /// Control calls the daemon has not settled, in id order; each is sent
    /// again on every new control connection until it is.
    calls: Mutex<BTreeMap<CallId, Pending>>,
    /// Data calls waiting on the current data connection.
    bulk: Mutex<HashMap<CallId, oneshot::Sender<Result<Value>>>>,
    /// The window's last reported focus, replayed on every control
    /// connection once the interface has sent its selection.
    focus: AtomicBool,
    /// Held while a focus line is built and queued, so a line built from an
    /// older focus or selection never goes out after a newer one.
    focus_sending: Mutex<()>,
    selected: AtomicBool,
    state: Mutex<State>,
    /// Held while a state transition that publishes `river-pilot-attach` is
    /// recorded and delivered, so a snapshot captured before a newer transition
    /// (for example `data: down` captured just before control drops to
    /// `reconnecting`) cannot reach `events` out of order.
    ///
    /// Lock order: `state_emitting` -> `state` -> (`syncing` / `samples_sent` /
    /// `Half::live` / `Half::writer` / `fallback` / `phone_endpoint::CONTROL.active`),
    /// then `state` is dropped before `events.emit` -> (`Store` / `HOSTS_SAVES` /
    /// `Peers::hosts_emitting`). Never acquire `state_emitting` while holding
    /// any lock downstream of it. Non-emitting `pong`/`check_quiet` fast paths
    /// lock only `state` so routine heartbeats do not stall behind slow listeners.
    state_emitting: Mutex<()>,
    /// The daemon predates the split: one `attach` stream carries
    /// everything, in its own frames.
    legacy: AtomicBool,
    /// The window's last selection, sent again ahead of focus on every new
    /// control connection.
    selection: Mutex<Option<Request>>,
    /// The interface's catch-up since the data connection last opened;
    /// `None` once it reported itself in sync. Kept apart from `state` so
    /// a catch-up that starts or ends while control is down still shows.
    syncing: Mutex<Option<Value>>,
    /// In tail mode, the newest seq the interface holds rows through;
    /// every data connection resumes the log there.
    tail: Mutex<Option<Cursor>>,
    samples_sent: Mutex<std::time::Instant>,
    /// When a sleep first closed this peer link since its last catch-up.
    woke: Mutex<Option<tokio::time::Instant>>,
    /// Sleep duration detected by `tick` since the last completed catch-up,
    /// paired with when it was recorded so sibling Control/Data ticks after
    /// one wake coalesce instead of double-counting. Cleared when `woke()` is
    /// consumed after a catch-up succeeds.
    slept: Mutex<Option<(tokio::time::Instant, Duration)>>,
    /// Both connections' supervisors, which `stop` ends (`ended`).
    supervisors: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Link-wide direct-SSH fallback state shared across Control and Data
    /// halves under one lock so fallback entry, refusal latching, and healing
    /// transition atomically without check-then-act races.
    fallback: Mutex<FallbackState>,
}

#[derive(Default)]
struct FallbackState {
    /// Whether new attempts dial direct SSH instead of Iroh so Control and
    /// Data never split into control=iroh / data=fallback.
    use_direct: bool,
    /// Set once the fast 500 ms first switch into fallback has been used
    /// without a successful connection, so dual-path failures preserve
    /// exponential backoff up to `RECONNECT_MAX`.
    fast_used: bool,
    /// Set when the Iroh path failed SSH host-key verification or
    /// authentication: keeps the Iroh path hard-refused (with its clear error
    /// in `iroh_error`) while the trusted direct SSH path continues to work,
    /// until the user explicitly reconnects (`reconnect_now`).
    iroh_refused: bool,
    /// Error from the Iroh attempt that triggered direct-SSH fallback.
    iroh_error: Option<String>,
    /// When the far end last said it serves no `river-pilot/link/1`: until
    /// `NATIVE_RECHECK` later, Iroh attempts go through `river-pilot/ssh/1`.
    native_unserved: Option<std::time::Instant>,
}

struct Pending {
    request: Request,
    required_flags: std::collections::BTreeSet<String>,
    reply: oneshot::Sender<Result<Value>>,
    /// The daemon process it was last sent to, and when it was first sent.
    sent: Option<(String, std::time::Instant)>,
    /// The host id the daemon it was last sent to said hello as.
    to: Option<String>,
    /// Told `to` as the answer comes, for `request_to_host`.
    answered_by: Option<oneshot::Sender<String>>,
    /// Asked only now (`Request::only_while_connected`, or only of a host,
    /// `Link::request_unless`): ended as not sent when its connection ends,
    /// and never sent on another.
    only_now: bool,
}

impl Pending {
    /// Settles the call with `answer`, telling whoever asked which daemon
    /// host it was sent to first.
    fn settle(self, answer: Result<Value>) {
        if let Some(tell) = self.answered_by {
            let _ = tell.send(self.to.unwrap_or_default());
        }
        let _ = self.reply.send(answer);
    }
}

/// A connection's line writer: pings, pongs, credits and focus go ahead of
/// everything queued behind them.
#[derive(Clone)]
struct Writer {
    urgent: mpsc::UnboundedSender<String>,
    normal: mpsc::UnboundedSender<String>,
    /// This end's own frames, for a peer daemon it dialed: bounded, so a
    /// slow link pushes back on the forwarder, which coalesces and resyncs
    /// as the daemon's own data path does.
    frames: mpsc::Sender<String>,
    /// Calls held off as they are physically written (`Checked`), on a
    /// connection to a daemon process; none where a line goes nowhere
    /// physical, where the check as it is queued is the last.
    checked: Option<mpsc::UnboundedSender<Checked>>,
}

/// A call's line the writer writes only where what holds it off does not,
/// read just before its bytes go out; where it does, the line is dropped
/// and the call told it was not sent.
struct Checked {
    line: String,
    holds: Box<dyn Fn() -> bool + Send + Sync>,
    unsent: oneshot::Sender<()>,
}

/// The connection a line was read on, which a call that came on it is
/// answered on: its writer, from before its hello, and its session; and
/// what its daemon said in its hello that a call it makes is answered by.
#[derive(Clone)]
struct Answering {
    session: u64,
    writer: Writer,
    /// Whether this connection's daemon said in its hello that it parks a
    /// call that may have run (`serve::parks`). This connection's reader
    /// alone sets it, as it reads the hello, and reads it for each call
    /// after, in the order it reads them: it starts false, and nothing
    /// another connection's reader does, before, during or after this one,
    /// reaches it.
    parks: Arc<AtomicBool>,
    /// The host id this connection's daemon said hello as, set by this
    /// connection's reader as it reads the hello, before any line after it:
    /// a call that daemon makes right behind its hello (a reconnect's Tab
    /// choice) is answered as that host's, before the link calls itself
    /// connected. Empty until then.
    host: Arc<Mutex<String>>,
}

impl Answering {
    /// A connection whose daemon has said nothing yet.
    fn new(session: u64, writer: Writer) -> Self {
        Self {
            session,
            writer,
            parks: Arc::new(AtomicBool::new(false)),
            host: Arc::new(Mutex::new(String::new())),
        }
    }

    /// The connection's daemon said `hello`.
    fn said(&self, hello: &Hello) {
        let parks = crate::link::serve::parks(&hello.capabilities);
        self.parks.store(parks, Ordering::Relaxed);
        *self.host.lock() = hello.host.clone();
    }
}

/// Frames waiting in a writer for the link to take them; what the
/// forwarder holds beyond this is coalesced.
const FRAME_LANE: usize = 8;

/// A restart request for one connection role (`Control` or `Data`).
///
/// `Any` (used by explicit user `reconnect_now`, `stop`, and
/// `heal_iroh_if_fallback`) restarts whatever connection is in flight or
/// connected and always wins over a session-scoped request. `Session(gen)`
/// (used by coordinated peer-lane restarts) only restarts the exact connection
/// generation observed by the caller, so a delayed restart can never kill a
/// replacement session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Restart {
    Any,
    Session(u64),
}

/// Coalescing restart signal for one `Half`: `Restart::Any` always overrides
/// `Restart::Session(_)`, so a stale peer-lane restart can never crowd out an
/// explicit user reconnect or stop.
#[derive(Default)]
struct RestartSlot {
    pending: Mutex<Option<Restart>>,
    notify: tokio::sync::Notify,
}

impl RestartSlot {
    fn request(&self, req: Restart) {
        let mut pending = self.pending.lock();
        match (*pending, req) {
            (Some(Restart::Any), Restart::Session(_)) => return,
            _ => *pending = Some(req),
        }
        drop(pending);
        self.notify.notify_one();
    }

    fn clear(&self) {
        *self.pending.lock() = None;
    }

    #[cfg(test)]
    fn take(&self) -> Option<Restart> {
        self.pending.lock().take()
    }

    /// Waits until a restart matching `session` arrives (`Any` always matches;
    /// `Session(s)` matches only when `session == Some(s)` and is discarded
    /// otherwise so a stale session tag never interrupts a newer connection or
    /// backoff sleep).
    async fn recv_for(&self, session: Option<u64>) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let matched = {
                let mut pending = self.pending.lock();
                match *pending {
                    Some(Restart::Any) => {
                        *pending = None;
                        true
                    }
                    Some(Restart::Session(target)) => {
                        *pending = None;
                        session == Some(target)
                    }
                    None => false,
                }
            };
            if matched {
                return;
            }
            notified.await;
        }
    }
}

/// One connection role's current state.
struct Half {
    /// The current connection's line writer; `None` while it is down.
    writer: Mutex<Option<Writer>>,
    /// The daemon process the current connection reached; empty for a
    /// daemon that predates the split.
    instance: Mutex<String>,
    /// The capabilities the daemon on the current connection said hello
    /// with; set with `writer`, under the calls lock.
    capabilities: Mutex<Vec<String>>,
    /// The host id the daemon on the current connection said hello with;
    /// set with `writer`, under the calls lock.
    host: Mutex<String>,
    /// The generation of the current connection; a reader of an older one
    /// stops at its next chunk and touches nothing.
    session: AtomicU64,
    live: Mutex<Liveness>,
    /// The current connection's excuse for silence while its lines are
    /// written; each connection starts with none.
    excused: Mutex<Arc<Mutex<Excuse>>>,
    restart: RestartSlot,
    handshake: Mutex<Option<oneshot::Sender<std::result::Result<Hello, HandshakeError>>>>,
    /// Per-attempt stderr buffer swapped fresh at the start of each
    /// `connect_with` so a cancelled attempt's draining task can never leak
    /// stale stderr into its replacement.
    stderr: Mutex<Arc<Mutex<String>>>,
    /// First SSH host-key/auth error line observed by `keep_stderr` for the
    /// current attempt before the 4 KB `stderr` ring cap can evict it.
    stderr_auth_or_host_key: Mutex<Arc<Mutex<Option<String>>>>,
    /// Current attempt's `keep_stderr` task; drained with a bounded wait
    /// before classifying failure in `disconnected()`, and aborted when a
    /// replacement attempt begins after cancellation or when stopped.
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The generation of the last connection that ended (`u64::MAX` for
    /// none), and its wakeup, also rung when a new connection replaces the
    /// current one: a call answered without a deadline stops with its
    /// connection (`gone`).
    ended: AtomicU64,
    ending: tokio::sync::Notify,
    /// Whether this half's currently connected session is using direct-SSH fallback.
    connected_on_fallback: AtomicBool,
    /// Whether this half's current connection is a native `river-pilot/link/1`
    /// stream rather than an ssh or command child.
    native: AtomicBool,
}

impl Half {
    fn new() -> Self {
        Self {
            writer: Mutex::new(None),
            instance: Mutex::default(),
            capabilities: Mutex::default(),
            host: Mutex::default(),
            session: AtomicU64::new(0),
            live: Mutex::default(),
            excused: Mutex::new(Arc::new(Mutex::new(Excuse::none()))),
            restart: RestartSlot::default(),
            handshake: Mutex::new(None),
            stderr: Mutex::new(Arc::default()),
            stderr_auth_or_host_key: Mutex::new(Arc::new(Mutex::new(None))),
            stderr_task: Mutex::new(None),
            ended: AtomicU64::new(u64::MAX),
            ending: tokio::sync::Notify::new(),
            connected_on_fallback: AtomicBool::new(false),
            native: AtomicBool::new(false),
        }
    }

    /// Resolves once connection `session` is gone: ended, or replaced. A
    /// connection whose writer is not published yet (its hello read, its
    /// handshake not settled) is not gone.
    async fn gone(&self, session: u64) {
        loop {
            let ending = self.ending.notified();
            if self.session.load(Ordering::Relaxed) != session
                || self.ended.load(Ordering::Relaxed) == session
            {
                return;
            }
            ending.await;
        }
    }

    /// Marks the current connection ended, for `gone`.
    fn end(&self) {
        self.ended
            .store(self.session.load(Ordering::Relaxed), Ordering::Relaxed);
        self.ending.notify_waiters();
    }

    fn up(&self) -> bool {
        self.writer.lock().is_some()
    }

    fn send_normal(&self, line: String) {
        if let Some(writer) = &*self.writer.lock() {
            let _ = writer.normal.send(line);
        }
    }

    fn send_urgent(&self, line: String) {
        if let Some(writer) = &*self.writer.lock() {
            let _ = writer.urgent.send(line);
        }
    }

    fn abort_stderr(&self) {
        if let Some(handle) = self.stderr_task.lock().take() {
            handle.abort();
        }
    }

    async fn drain_stderr(&self) {
        self.drain_stderr_within(STDERR_DRAIN).await;
    }

    async fn drain_stderr_within(&self, wait: Duration) {
        struct AbortOnDrop(tokio::task::AbortHandle);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let task = self.stderr_task.lock().take();
        if let Some(handle) = task {
            let _abort = AbortOnDrop(handle.abort_handle());
            let _ = tokio::time::timeout(wait, handle).await;
        }
    }
}

/// How `handler` answers call `id`, `request`, from the daemon on `peer`, as
/// a reply carries it. The handler is called now, as the call's line is
/// read, so what it does before its future first runs (registering a path
/// hash, `files::register_hash`) comes before the next line on that
/// connection is read. A panic as the handler is called or as its future
/// runs is caught, so the reader goes on, and logged as the daemon logs one
/// of its own (`serve::panicked`); the call is refused. The refusal of a
/// panic anywhere else, dropping the future or its result included, is the
/// caller's (`Owed`). `parks`: the daemon that called parks a call that may
/// have run (`serve::may_have_run`).
fn answer(
    handler: &Handler,
    peer: String,
    id: CallId,
    request: Request,
    parks: bool,
) -> impl Future<Output = Outcome> + Send + use<> {
    let name = request.name();
    // The daemon on the other end, as `serve::panicked` names a caller.
    let caller = ClientId(peer.clone());
    let answered = std::panic::catch_unwind(AssertUnwindSafe(|| handler(peer, request)))
        .map_err(|panic| panicked(name, &caller, id, panic.as_ref(), parks));
    async move {
        let answered = match answered {
            Ok(answered) => answered,
            Err(refused) => return refused,
        };
        match AssertUnwindSafe(answered).catch_unwind().await {
            Ok(Ok(value)) => match serde_json::value::to_raw_value(&value) {
                Ok(raw) => Outcome::Ok(raw),
                Err(error) => Outcome::Refused(format!("encoding the reply: {error}")),
            },
            Ok(Err(error)) => Outcome::Refused(as_told(crate::errors::refusal(&error), parks)),
            Err(panic) => panicked(name, &caller, id, panic.as_ref(), parks),
        }
    }
}

/// The answer owed to call `id`, which the daemon sent on connection
/// `session` of `role`, named `name`. Made before the call's handler is
/// built. `send` pays it with the handler's outcome. However else the
/// answer ends, it is paid on drop with the refusal a panicked call gets:
/// a panic as the handler is built or runs, or as its future or its result
/// is dropped, or the answer's task dropped unfinished. A caller with no
/// deadline, such as a path hash's, would otherwise wait for good.
struct Owed {
    link: Arc<Link>,
    role: Role,
    session: u64,
    writer: Writer,
    id: CallId,
    name: &'static str,
    /// The daemon that called parks a call that may have run.
    parks: bool,
    /// Cleared once the answer is sent, or nobody is left to take it.
    armed: bool,
}

impl Owed {
    /// Pays the answer with `outcome`.
    fn send(mut self, outcome: Outcome) {
        self.pay(outcome);
    }

    /// The connection that asked went first: nobody is left to answer.
    fn forget(mut self) {
        self.armed = false;
    }

    fn pay(&mut self, outcome: Outcome) {
        if !self.armed {
            return;
        }
        let id = self.id;
        let line = match self.role {
            Role::Control => encode(&Line::Msg(ControlMsg::Reply { id, outcome })),
            Role::Data => encode(&Line::Msg(DataMsg::Reply { id, outcome })),
        };
        self.armed = false;
        if self.link.half(self.role).session.load(Ordering::Relaxed) != self.session {
            debug!(role = ?self.role, "dropping a reply: its connection was replaced");
            return;
        }
        let _ = match self.role {
            Role::Control => self.writer.urgent.send(line),
            Role::Data => self.writer.normal.send(line),
        };
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if std::thread::panicking() {
            // The panic unwinds through here, its text out of reach.
            error!(
                call = self.name,
                id = self.id.0,
                "a linked daemon's call panicked before it was answered"
            );
        } else {
            warn!(
                call = self.name,
                id = self.id.0,
                "a linked daemon's call ended before it was answered"
            );
        }
        self.pay(may_have_run(self.name, Uncertain::Failed, self.parks));
    }
}

/// What the interface shows about the link: the control connection decides
/// connected or reconnecting; `data` says whether events are flowing.
/// Structured live migration progress reported by a remote host over
/// `RIVER_PILOT_MIGRATING <json>` while it upgrades to River Pilot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationProgress {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub product_name: String,
    pub phase: String,
    pub phase_label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "state"
)]
enum State {
    Connecting {
        host: String,
        attempts: u64,
    },
    Connected {
        host: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u32>,
        samples: Vec<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        daemon: Option<Value>,
        /// Set while the interface reconciles after a data connection
        /// opened; cleared by `sync_progress`.
        #[serde(skip_serializing_if = "Option::is_none")]
        syncing: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gap_since: Option<String>,
        data: Updown,
        /// When the daemon last answered, once either connection has been
        /// silent for `QUIET_AFTER` with no line arriving on it.
        #[serde(skip_serializing_if = "Option::is_none")]
        quiet_since: Option<String>,
    },
    Incompatible {
        host: String,
        error: String,
        /// True when the remote host needs River Pilot installed or updated
        /// (distinct from policy/identity refusals, even on shared hosts).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        needs_update: bool,
    },
    Reconnecting {
        host: String,
        since: String,
        attempts: u64,
        error: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        refused: bool,
        /// Populated when the remote host is actively migrating to River Pilot
        /// (`RIVER_PILOT_MIGRATING <json>`). Carried on `state: "reconnecting"`
        /// so older level-2 desktops stay 100% compatible without crashing while
        /// newer desktops render the full migration progress UI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        migration: Option<Box<MigrationProgress>>,
    },
}

/// Why a connection's handshake failed: the daemon refused this link (and
/// said why), or the connection failed before it answered.
#[derive(Debug)]
enum HandshakeError {
    Refused(String),
    /// The remote host is actively migrating its data and daemon to River Pilot.
    Migrating(Box<MigrationProgress>),
    /// River Pilot is not installed on the remote host yet (`RIVER_PILOT_MISSING`).
    Missing,
    /// The far end is a shared daemon, which takes this end as a client
    /// only: connect again at once, as one.
    RetryAsSharedClient,
    /// An Iroh-proxied SSH attempt failed before `ssh::READY`, eligible for
    /// automatic direct-SSH fallback when `fallback_ssh` is enabled.
    IrohFailedBeforeReady(String),
    /// The far end grants this computer no native links: connect again at
    /// once, through `river-pilot/ssh/1`.
    RetryOverSsh,
    /// `fallback.use_direct` flipped while this handshake was in flight:
    /// redial immediately on the selected transport without backoff.
    TransportChanged,
    Failed(anyhow::Error),
}

impl std::fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            Self::Migrating(p) => write!(f, "host is migrating to River Pilot ({})", p.phase_label),
            Self::Missing => f.write_str("River Pilot is not installed on this host yet"),
            Self::RetryAsSharedClient => f.write_str("reconnecting to a shared daemon as a client"),
            Self::IrohFailedBeforeReady(reason) => f.write_str(reason),
            Self::RetryOverSsh => f.write_str(NOT_LINKED_RETRY),
            Self::TransportChanged => f.write_str("transport changed during handshake"),
            Self::Failed(error) if f.alternate() => write!(f, "{error:#}"),
            Self::Failed(error) => write!(f, "{error}"),
        }
    }
}

enum DataRead {
    Credit,
    Ignore,
    Stop,
}

enum DataLine {
    Msg(DataMsg),
    CreditOnly,
    Ignore,
    Stop,
}

impl HandshakeError {
    fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }

    fn is_remote_upgrade_status(&self) -> bool {
        matches!(self, Self::Migrating(_) | Self::Missing)
    }

    fn is_iroh_before_ready(&self) -> bool {
        matches!(self, Self::IrohFailedBeforeReady(_))
    }

    fn message(self) -> String {
        match self {
            Self::Refused(reason) => reason,
            Self::Migrating(p) => format!("migrating to River Pilot: {}", p.phase_label),
            Self::Missing => "River Pilot is not installed on this host yet".to_owned(),
            Self::RetryAsSharedClient => "reconnecting to a shared daemon as a client".to_owned(),
            Self::IrohFailedBeforeReady(reason) => reason,
            Self::RetryOverSsh => NOT_LINKED_RETRY.to_owned(),
            Self::TransportChanged => "transport changed during handshake".to_owned(),
            Self::Failed(error) => format!("{error:#}"),
        }
    }
}

/// Whether `reason`, a refusal of this link, is a shared daemon's from
/// before one-way links (`wire::LEGACY_SHARED_DAEMON_REFUSAL`): such a
/// daemon takes this end as a client only.
fn is_legacy_remote_shared_refusal(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("is a shared daemon; open it from")
        || (lower.contains("is a shared daemon")
            && lower.contains("instead of adding a trusted host link"))
}

/// Whether `request` is one only a peer linked two ways may ask: none of
/// them goes to a shared daemon.
fn disallowed_on_shared(request: &Request) -> bool {
    match request {
        Request::PeerEvent { .. }
        | Request::Warp { .. }
        | Request::PeerAnswer { .. }
        | Request::ImportThread { .. }
        | Request::HandoffOffer { .. }
        | Request::HostRun { .. }
        | Request::HostRunStop { .. } => true,
        Request::Workflow {
            operation,
            input: Some(input),
            ..
        } => {
            (operation == "details" && input["agentRead"] == true)
                || (matches!(operation.as_str(), "state" | "activity") && input["local"] == true)
        }
        _ => false,
    }
}

impl From<anyhow::Error> for HandshakeError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Updown {
    Up,
    Down,
}

impl Link {
    pub fn start(
        label: String,
        transport: Transport,
        side: Side,
        runtime: &tokio::runtime::Handle,
    ) -> Arc<Self> {
        let link = Self::new(label, transport, side);
        link.supervise_on(runtime);
        link
    }

    /// Starts supervising both connections on `runtime`.
    pub(crate) fn supervise_on(self: &Arc<Self>, runtime: &tokio::runtime::Handle) {
        let mut supervisors = self.supervisors.lock();
        for role in [Role::Control, Role::Data] {
            let supervised = self.clone();
            supervisors.push(runtime.spawn(async move { supervised.supervise(role).await }));
        }
    }

    /// Waits until both connections' supervisors have ended, and with them
    /// every program they started. After `stop` that is at once: a
    /// connection still being set up ends then, its ssh with it.
    pub async fn ended(&self) {
        let supervisors = std::mem::take(&mut *self.supervisors.lock());
        for supervisor in supervisors {
            let _ = supervisor.await;
        }
    }

    pub(crate) fn new(label: String, transport: Transport, side: Side) -> Arc<Self> {
        Self::with_handshake(label, transport, side, HANDSHAKE_TIMEOUT)
    }

    /// `new` with `handshake` in place of `HANDSHAKE_TIMEOUT`.
    pub(crate) fn with_handshake(
        label: String,
        transport: Transport,
        side: Side,
        handshake: Duration,
    ) -> Arc<Self> {
        let focused = side.platform.is_focused();
        Arc::new(Self {
            state: Mutex::new(State::Connecting {
                host: label.clone(),
                attempts: 0,
            }),
            state_emitting: Mutex::new(()),
            label,
            transport,
            handshake,
            events: side.events.clone(),
            platform: side.platform.clone(),
            side,
            client: ClientId::fresh(),
            stopped: AtomicBool::new(false),
            stopping: tokio::sync::Notify::new(),
            data_shared: AtomicBool::new(false),
            remote_shared: AtomicBool::new(false),
            client_mode: AtomicBool::new(false),
            peer_uses_fallback_events: AtomicBool::new(false),
            next_call: AtomicU64::new(1),
            next_ping: AtomicU64::new(1),
            control: Half::new(),
            data: Half::new(),
            calls: Mutex::default(),
            bulk: Mutex::default(),
            focus: AtomicBool::new(focused),
            focus_sending: Mutex::new(()),
            selected: AtomicBool::new(false),
            legacy: AtomicBool::new(false),
            selection: Mutex::new(None),
            syncing: Mutex::new(None),
            tail: Mutex::new(None),
            samples_sent: Mutex::new(std::time::Instant::now()),
            woke: Mutex::new(None),
            slept: Mutex::new(None),
            supervisors: Mutex::default(),
            fallback: Mutex::default(),
        })
    }

    /// Returns this link's configured `(endpoint, fallback_ssh)` when it uses
    /// an Iroh proxy, or `None` for direct SSH / command links.
    pub(crate) fn iroh_dial_signature(&self) -> Option<(String, bool)> {
        self.transport
            .iroh_proxy()
            .map(|p| (p.endpoint.clone(), p.fallback_ssh))
    }

    /// If this link is configured for Iroh and is currently running on direct
    /// SSH fallback, switches both halves back to Iroh and reconnects them.
    /// Does not automatically retry an Iroh path that was hard-refused for an
    /// SSH host-key or authentication failure (`iroh_refused`).
    pub fn heal_iroh_if_fallback(&self) {
        if self.transport.iroh_proxy().is_none() || self.is_stopped() {
            return;
        }
        let restart = {
            let mut fb = self.fallback.lock();
            if fb.iroh_refused {
                return;
            }
            let on_fallback = fb.use_direct
                || self.control.connected_on_fallback.load(Ordering::Acquire)
                || self.data.connected_on_fallback.load(Ordering::Acquire);
            if !on_fallback {
                return;
            }
            fb.use_direct = false;
            fb.fast_used = false;
            fb.iroh_error = None;
            true
        };
        if restart {
            for role in [Role::Control, Role::Data] {
                self.restart(role);
            }
        }
    }

    pub fn label(&self) -> String {
        self.label.clone()
    }

    /// Ends both connections for good; nothing reopens them.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stopping.notify_waiters();
        self.platform.keep_awake(false, false);
        for role in [Role::Control, Role::Data] {
            self.restart(role);
        }
    }

    /// Whether `stop` ended this link for good.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn state(&self) -> Value {
        let state = self.state.lock();
        self.state_json(&state)
    }

    /// Serializes `state` with active transport metadata (`ssh`, `iroh` with
    /// live path/relay, or `ssh_fallback` with the triggering Iroh error).
    fn state_json(&self, state: &State) -> Value {
        let mut value = json!(*state);
        match &self.transport {
            Transport::Command { .. } => {}
            Transport::Ssh {
                iroh_proxy: None, ..
            } => {
                value["transport"] = json!("ssh");
            }
            Transport::Ssh {
                iroh_proxy: Some(proxy),
                ..
            } => {
                let (on_fallback, iroh_error) = {
                    let fb = self.fallback.lock();
                    let on = fb.use_direct
                        || self.control.connected_on_fallback.load(Ordering::Acquire)
                        || self.data.connected_on_fallback.load(Ordering::Acquire);
                    (on, on.then(|| fb.iroh_error.clone()).flatten())
                };
                if on_fallback {
                    value["transport"] = json!("ssh_fallback");
                    if let Some(error) = iroh_error {
                        value["irohError"] = json!(error);
                    }
                } else {
                    value["transport"] = json!("iroh");
                    // Additive: which Iroh protocol carries the link.
                    let native = self.control.native.load(Ordering::Acquire);
                    value["irohProtocol"] = json!(String::from_utf8_lossy(if native {
                        river_pilot_net::LINK_ALPN
                    } else {
                        crate::ssh_iroh::ALPN
                    }));
                    if let Ok(ep) = proxy.endpoint.parse::<river_pilot_net::EndpointId>()
                        && let Some(peer_path) = crate::phone_endpoint::ssh_peer_path(ep)
                    {
                        value["irohPath"] = json!(peer_path.path);
                        if let Some(relay) = peer_path.relay {
                            value["irohRelay"] = json!(relay);
                        }
                        if let Some(addr) = peer_path.addr {
                            value["irohAddr"] = json!(addr);
                        }
                    }
                }
            }
        }
        value
    }

    /// Whether the control connection is up.
    pub fn connected(&self) -> bool {
        self.control.up()
    }

    /// Counts control connections, the current one last.
    /// Whether the far end is a shared daemon, as either connection found.
    pub fn is_remote_shared(&self) -> bool {
        self.remote_shared.load(Ordering::Acquire) || self.data_shared.load(Ordering::Acquire)
    }

    /// Links to the far end one way from now on, as a shared daemon's
    /// client: a hello with no host, no frame up, no call answered and no
    /// opener taken, until the user removes the host.
    pub fn pin_shared(&self) {
        self.remote_shared.store(true, Ordering::Release);
        self.client_mode.store(true, Ordering::Release);
        self.data_shared.store(true, Ordering::Release);
        self.platform.set_shared_daemon(true);
    }

    pub fn connection(&self) -> u64 {
        self.control.session.load(Ordering::Relaxed)
    }

    pub fn data_connection(&self) -> u64 {
        self.data.session.load(Ordering::Relaxed)
    }

    /// Whether `role`'s connection is up.
    pub fn up(&self, role: Role) -> bool {
        self.half(role).up()
    }

    /// The daemon's host id from its hello; empty until it answered.
    pub fn daemon_host(&self) -> String {
        match &*self.state.lock() {
            State::Connected {
                daemon: Some(daemon),
                ..
            } => daemon["host"].as_str().unwrap_or_default().to_owned(),
            _ => String::new(),
        }
    }

    /// Whether the daemon listed `capability` in its hello.
    pub fn supports(&self, capability: &str) -> bool {
        self.capability(capability).unwrap_or(false)
    }

    /// Whether the connected daemon listed `capability` in its hello;
    /// `None` until a daemon has said hello on this connection.
    pub fn capability(&self, capability: &str) -> Option<bool> {
        if !self.connected() {
            return None;
        }
        match &*self.state.lock() {
            State::Connected {
                daemon: Some(daemon),
                ..
            } => Some(
                daemon["capabilities"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|entry| entry == capability)),
            ),
            _ => None,
        }
    }

    /// Pongs the control connection has received, and its round trips.
    pub fn pongs(&self) -> (u64, Vec<u32>) {
        let live = self.control.live.lock();
        (live.answered(), live.samples())
    }

    fn half(&self, role: Role) -> &Half {
        match role {
            Role::Control => &self.control,
            Role::Data => &self.data,
        }
    }

    /// Answers the daemon's call `id`, `request`, with this end's handler,
    /// on the `role` connection `on` it came on: a reply that takes longer
    /// than that connection is dropped, so a daemon that restarted, whose
    /// call ids start again, never takes it for an answer to its own call.
    /// The answer is owed from before the handler is built (`Owed`), so
    /// however its task ends the call is answered.
    fn answer_call(self: &Arc<Self>, role: Role, on: &Answering, id: CallId, request: Request) {
        // What the daemon on the connection the call came on said in its
        // hello, which that connection's reader read before this line.
        let parks = on.parks.load(Ordering::Relaxed);
        // A shared daemon's call is refused: this end answers it nothing.
        // So is one before the hello said what the far end is.
        let refuse = if self.half(role).handshake.lock().is_some() {
            Some("this end answers no call before the daemon's hello")
        } else if self.is_remote_shared() {
            Some("this end answers no calls from a shared daemon")
        } else {
            None
        };
        let Answering {
            session, writer, ..
        } = on.clone();
        let owed = Owed {
            link: self.clone(),
            role,
            session,
            writer,
            id,
            name: request.name(),
            parks,
            armed: true,
        };
        // The host the daemon on this connection said hello as; from one
        // that names none, the host the link's state shows.
        let said = on.host.lock().clone();
        let peer = if said.is_empty() {
            self.daemon_host()
        } else {
            said
        };
        if let Some(reason) = refuse {
            owed.send(Outcome::Refused(reason.into()));
            return;
        }
        let (handler, link) = (self.side.handler.clone(), self.clone());
        // A hash has no deadline, so it lives only as long as the connection
        // that asked for it: once that closes, its future is dropped, which
        // stops the read (`files::path_hash_on`).
        let bound = matches!(request, Request::PathHash { .. });
        let answered = handler.map(|handler| answer(&handler, peer, id, request, parks));
        tokio::spawn(async move {
            let answered = async {
                match answered {
                    Some(answered) => answered.await,
                    None => Outcome::Refused("this end answers no calls".into()),
                }
            };
            let outcome = if bound {
                tokio::select! {
                    outcome = answered => outcome,
                    () = link.half(role).gone(session) => {
                        debug!(?role, "dropping a path hash: its connection is gone");
                        owed.forget();
                        return;
                    }
                }
            } else {
                answered.await
            };
            owed.send(outcome);
        });
    }

    /// Asks the daemon `request` on the connection its lane names, and
    /// waits for the daemon to settle it.
    pub async fn request(&self, request: Request) -> Result<Value> {
        Ok(self
            .call(request, std::collections::BTreeSet::new(), None, None)
            .await?
            .0)
    }

    pub async fn request_requiring_flags(
        &self,
        request: Request,
        required_flags: std::collections::BTreeSet<String>,
    ) -> Result<Value> {
        Ok(self.call(request, required_flags, None, None).await?.0)
    }

    /// Asks the daemon `request` on the control connection, as `request`
    /// does, and names the host id the daemon it was sent to said hello as:
    /// its answer is that daemon's, whatever daemon this end is attached to
    /// by the time it comes.
    pub async fn request_to_host(&self, request: Request) -> Result<(String, Value)> {
        let (tell, told) = oneshot::channel();
        let (answer, _) = self
            .call(request, std::collections::BTreeSet::new(), None, Some(tell))
            .await?;
        let host = told
            .await
            .map_err(|_| anyhow!(link_error(&format!("No daemon on {} answered", self.label))))?;
        Ok((host, answer))
    }

    /// Asks the daemon `request` only now, on the control connection: only
    /// while it is up and `held` says nothing holds off the host its daemon
    /// said hello as on that connection (`Link::connection`), all read as
    /// the call is written, under the calls lock. A window's usage events,
    /// and every change of usage analytics, asked only of the daemon it was
    /// chosen for. None when it was not sent, which is never kept for a
    /// later connection (`Unsent`); else its answer, from the daemon and
    /// connection it was written to, which it is never sent on again.
    pub async fn request_unless(&self, request: Request, held: Holds) -> Result<Option<Written>> {
        match self
            .call(request, std::collections::BTreeSet::new(), Some(held), None)
            .await
        {
            Ok((answer, Some((host, connection)))) => Ok(Some(Written {
                host,
                connection,
                answer,
            })),
            Ok((_, None)) => Err(anyhow!(link_error(&format!(
                "The link to {} answered a call it never wrote",
                self.label
            )))),
            Err(error) if error.is::<Unsent>() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Asks `request`, and answers it with the daemon host and control
    /// connection it was written to, where one held off (`held`) or one
    /// that goes only while connected was written: neither is ever sent on
    /// a later connection, so its answer is that connection's.
    async fn call(
        &self,
        request: Request,
        mut required_flags: std::collections::BTreeSet<String>,
        held: Option<Holds>,
        answered_by: Option<oneshot::Sender<String>>,
    ) -> Result<(Value, Option<(String, u64)>)> {
        for flag in request.required_thread_flags() {
            required_flags.insert(flag.to_owned());
        }
        if self.is_remote_shared() && disallowed_on_shared(&request) {
            bail!(
                "{} is a shared daemon; cross-host peer operations are disabled on shared links",
                self.label
            );
        }
        let id = CallId(self.next_call.fetch_add(1, Ordering::Relaxed));
        let (reply, replied) = oneshot::channel();
        let legacy = self.legacy.load(Ordering::Relaxed);
        let mut written = None;
        // Told where the writer dropped the call's line, as what holds it
        // off held just before its bytes went out.
        let mut dropped = None;
        if is_selection(&request) {
            *self.selection.lock() = Some(request.clone());
            if !legacy {
                self.send_focus();
            }
        }
        let is_control = legacy || request.lane() == Lane::Control;
        if is_control {
            let line = self.call_line(id, &request, false);
            let mut calls = self.calls.lock();
            if self.is_stopped() {
                bail!(link_error(&format!("The link to {} stopped", self.label)));
            }
            let writer = self.control.writer.lock().clone();
            // Usage events and an on wait for nothing: not for a connection,
            // nor past what holds their daemon's host, read as they are
            // written; nor does any call asked only of a host.
            let connection = self.control.session.load(Ordering::Relaxed);
            let only_now = request.only_while_connected() || held.is_some();
            if only_now
                && (writer.is_none()
                    || held
                        .as_ref()
                        .is_some_and(|held| held(&self.control.host.lock(), connection)))
            {
                return Err(anyhow::Error::new(Unsent));
            }
            if writer.is_some()
                && let Some(refused) = self.unsupported(&request, &required_flags, &self.control)
            {
                return Err(refused);
            }
            written = only_now.then(|| (self.control.host.lock().clone(), connection));
            let to = writer.as_ref().map(|_| self.control.host.lock().clone());
            let sent = writer.map(|writer| {
                match (&held, &writer.checked) {
                    // Read again just before its bytes go out.
                    (Some(held), Some(checked)) => {
                        let held = Arc::clone(held);
                        let host = self.control.host.lock().clone();
                        let (unsent, told) = oneshot::channel();
                        let _ = checked.send(Checked {
                            line,
                            holds: Box::new(move || held(&host, connection)),
                            unsent,
                        });
                        dropped = Some(told);
                    }
                    _ => {
                        let _ = writer.normal.send(line);
                    }
                }
                (
                    self.control.instance.lock().clone(),
                    std::time::Instant::now(),
                )
            });
            calls.insert(
                id,
                Pending {
                    request,
                    required_flags,
                    reply,
                    sent,
                    to,
                    answered_by,
                    only_now,
                },
            );
        } else {
            let mut bulk = self.bulk.lock();
            if self.is_stopped() {
                bail!(link_error(&format!("The link to {} stopped", self.label)));
            }
            let Some(writer) = self.data.writer.lock().clone() else {
                bail!(link_error(&format!("Not connected to {}", self.label)));
            };
            if let Some(refused) = self.unsupported(&request, &required_flags, &self.data) {
                return Err(refused);
            }
            let line = encode(&Line::Msg(DataMsg::Call { id, request }));
            bulk.insert(id, reply);
            let _ = writer.normal.send(line);
        }
        struct CallCleanup<'a> {
            link: &'a Link,
            id: CallId,
            is_control: bool,
            armed: bool,
        }
        impl Drop for CallCleanup<'_> {
            fn drop(&mut self) {
                if self.armed {
                    if self.is_control {
                        self.link.calls.lock().remove(&self.id);
                    } else {
                        self.link.bulk.lock().remove(&self.id);
                    }
                }
            }
        }
        let mut cleanup = CallCleanup {
            link: self,
            id,
            is_control,
            armed: true,
        };
        let replied = match dropped {
            Some(told) => {
                tokio::select! {
                    replied = replied => replied,
                    Ok(()) = told => {
                        return Err(anyhow::Error::new(Unsent));
                    }
                }
            }
            None => replied.await,
        };
        cleanup.armed = false;
        let answer = replied
            .map_err(|_| anyhow!(link_error(&format!("The link to {} closed", self.label))))??;
        Ok((answer, written))
    }

    /// Why the daemon on `half`'s current connection cannot take `request`,
    /// when it lacks the capability `request` needs. Each connection is
    /// checked against its own hello: control and data reconnect apart, and
    /// may reach different builds during an upgrade or rollback.
    fn unsupported(
        &self,
        request: &Request,
        extra_flags: &std::collections::BTreeSet<String>,
        half: &Half,
    ) -> Option<anyhow::Error> {
        if self.is_remote_shared() && disallowed_on_shared(request) {
            warn!(
                host = %self.label,
                call = request.name(),
                "refusing a peer-only call on a shared daemon's link"
            );
            return Some(anyhow!(
                "{} is a shared daemon; cross-host peer operations are disabled on shared links",
                self.label
            ));
        }
        if request
            .cwd()
            .is_some_and(crate::legacy::is_windows_local_path)
            && !half
                .capabilities
                .lock()
                .iter()
                .any(|capability| capability == super::WINDOWS_PATHS)
        {
            warn!(
                host = %self.label,
                call = request.name(),
                capability = super::WINDOWS_PATHS,
                "refusing a Windows-path call on a daemon that lacks windows_paths"
            );
            return Some(anyhow!(
                "The daemon on {} cannot run {}; update it with `river-pilot daemon install {}`",
                self.label,
                super::WINDOWS_PATHS,
                self.label
            ));
        }
        let mut required_flags: std::collections::BTreeSet<&str> =
            extra_flags.iter().map(String::as_str).collect();
        required_flags.extend(request.required_thread_flags());
        if !required_flags.is_empty() {
            let caps = half.capabilities.lock();
            if !caps.iter().any(|c| c == super::wire::THREAD_FLAGS) {
                warn!(
                    host = %self.label,
                    call = request.name(),
                    capability = super::wire::THREAD_FLAGS,
                    "refusing a flagged call on a daemon that lacks thread_flags"
                );
                return Some(anyhow!(
                    "The daemon on {} cannot run {}; update it with `river-pilot daemon install {}`",
                    self.label,
                    super::wire::THREAD_FLAGS,
                    self.label
                ));
            }
            for flag in required_flags {
                let flag_cap = super::thread_flag_capability(flag);
                if !caps.iter().any(|c| c == &flag_cap) {
                    warn!(
                        host = %self.label,
                        call = request.name(),
                        capability = %flag_cap,
                        "refusing a flagged call on a daemon that lacks flag capability"
                    );
                    return Some(anyhow!(
                        "The daemon on {} cannot enforce thread flag {flag:?}; update it with `river-pilot daemon install {}`",
                        self.label,
                        self.label
                    ));
                }
            }
        }
        if request.requires_no_trace()
            && !half
                .capabilities
                .lock()
                .iter()
                .any(|capability| capability == super::wire::THREAD_NO_TRACE)
        {
            warn!(
                host = %self.label,
                call = request.name(),
                capability = super::wire::THREAD_NO_TRACE,
                "refusing a locked no-trace handoff on a connection that lacks thread_no_trace"
            );
            return Some(anyhow!(
                "Update River Pilot on {} before moving this thread there.",
                self.label
            ));
        }
        let needed = request.requires()?;
        if half
            .capabilities
            .lock()
            .iter()
            .any(|capability| capability == needed)
        {
            return None;
        }
        if needed == super::WARP_TOKEN_BUDGETS {
            warn!(host = %self.label, call = request.name(), capability = needed, "refusing token budget mutation on older daemon");
            return Some(anyhow!(
                "Update River Pilot on {} to use token budgets.",
                self.label
            ));
        }
        warn!(host = %self.label, call = request.name(), capability = needed, "refusing a call the daemon cannot run");
        Some(anyhow!(
            "The daemon on {} cannot run {needed}; update it with `river-pilot daemon install {}`",
            self.label,
            self.label
        ))
    }

    /// `request` as the control connection's line for call `id`; `replay`
    /// marks one sent before on a connection that dropped.
    fn call_line(&self, id: CallId, request: &Request, replay: bool) -> String {
        let mut wire_request = request.clone();
        match &mut wire_request {
            Request::PeerEvent { body, .. } => {
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("sourceFlags");
                }
            }
            Request::Warp { input, .. } => {
                if let Some(obj) = input.as_object_mut() {
                    obj.remove("requiredFlags");
                }
            }
            _ => {}
        }
        if self.legacy.load(Ordering::Relaxed) {
            serde_json::to_string(&Call {
                id: id.0,
                request: wire_request,
            })
            .expect("a call serializes")
        } else {
            encode(&Line::Msg(ControlMsg::Call {
                id,
                request: wire_request,
                replay,
            }))
        }
    }

    /// Tells the daemon whether this window is focused and which thread it
    /// shows, so it marks that thread read and holds notifications the way
    /// a local core does. The daemon marks a thread read only while it is
    /// both its selection and the thread named here, so focus may arrive in
    /// any order with the selection. A pre-split daemon has no such check:
    /// focus reaches it only after the interface has sent its selection
    /// (`resumed`); losing focus is always forwarded.
    pub fn focused(&self, focused: bool) {
        self.focus.store(focused, Ordering::Relaxed);
        if !focused || !self.legacy.load(Ordering::Relaxed) || self.selected.load(Ordering::Relaxed)
        {
            self.send_focus();
        }
        if focused {
            self.reconnect_now();
        }
    }

    /// The window attached to this daemon gained or lost focus: a hub tells
    /// each host it dials, so the host that owns the thread on screen holds
    /// its alerts. The focus is read from this end's platform under the
    /// send lock, so a late call never relays an older focus. Unlike
    /// `focused`, it never probes the link, so a host that is down is not
    /// redialed whenever the window is clicked. An unchanged focus sends
    /// nothing; every new control connection replays it.
    pub fn relay_focus(&self) {
        let _sending = self.focus_sending.lock();
        let focused = self.platform.is_focused();
        if self.focus.swap(focused, Ordering::Relaxed) != focused {
            self.control.send_urgent(self.focus_line(focused));
        }
    }

    /// The window shows `thread`, which the daemon at the far end owns, or
    /// none of its threads: the daemon marks it read and holds its
    /// notifications the way it would for a selection of its own.
    pub fn select(&self, thread: Option<String>) {
        *self.selection.lock() = Some(Request::Act {
            action: crate::action::Action::SelectThread { id: thread },
        });
        self.send_focus();
    }

    /// The interface has sent its selection.
    pub fn resumed(&self) {
        self.selected.store(true, Ordering::Relaxed);
        self.send_focus();
    }

    /// Queues the window's focus and the thread it shows as they are now.
    fn send_focus(&self) {
        let _sending = self.focus_sending.lock();
        self.control
            .send_urgent(self.focus_line(self.focus.load(Ordering::Relaxed)));
    }

    fn focus_line(&self, focused: bool) -> String {
        if self.legacy.load(Ordering::Relaxed) {
            let id = self.next_call.fetch_add(1, Ordering::Relaxed);
            serde_json::to_string(&Call {
                id,
                request: Request::Focus {
                    focused,
                    thread: None,
                },
            })
            .expect("a call serializes")
        } else {
            encode(&Line::Msg(ControlMsg::Focus {
                focused,
                thread: self.shown(),
            }))
        }
    }

    /// The thread the window's last selection names.
    fn shown(&self) -> Option<String> {
        match &*self.selection.lock() {
            Some(Request::Act {
                action: crate::action::Action::SelectThread { id },
            }) => id.clone(),
            _ => None,
        }
    }

    /// The interface reports how far its catch-up after a data connection
    /// opened has come; `None` means it is in sync.
    pub fn sync_progress(&self, progress: Option<Value>) {
        self.emit_state(|state| {
            self.syncing.lock().clone_from(&progress);
            if let State::Connected {
                syncing, gap_since, ..
            } = state
            {
                let was = syncing.is_some();
                *syncing = progress;
                if syncing.is_none() {
                    *gap_since = None;
                }
                if was && syncing.is_none() {
                    info!(host = %self.label, "window caught up");
                }
                was || syncing.is_some()
            } else {
                false
            }
        });
    }

    /// Makes sure both connections are live: a live one is probed and kept,
    /// a dead one reconnects at once, skipping its backoff. For an Iroh host
    /// currently running on direct SSH fallback, immediately retries Iroh.
    pub fn reconnect_now(&self) {
        if self.transport.iroh_proxy().is_some() {
            let reset = {
                let mut fb = self.fallback.lock();
                // Asked to reconnect: ask a far end that served no native
                // link again, as it may have been updated since, reopening
                // the connections it carries through `river-pilot/ssh/1`.
                let native_unserved = fb.native_unserved.take().is_some();
                let on_fallback = native_unserved
                    || fb.use_direct
                    || fb.iroh_refused
                    || self.control.connected_on_fallback.load(Ordering::Acquire)
                    || self.data.connected_on_fallback.load(Ordering::Acquire);
                if on_fallback {
                    fb.use_direct = false;
                    fb.fast_used = false;
                    fb.iroh_refused = false;
                    fb.iroh_error = None;
                    true
                } else {
                    false
                }
            };
            if reset {
                for role in [Role::Control, Role::Data] {
                    self.restart(role);
                }
                return;
            }
        }
        for role in [Role::Control, Role::Data] {
            if self.up(role) {
                self.ping(role, PROBE_LIMIT);
            } else {
                self.restart(role);
            }
        }
    }

    /// Ends `role`'s current connection, if any; it reopens at once.
    pub fn restart(&self, role: Role) {
        self.half(role).restart.request(Restart::Any);
    }

    /// Ends `role`'s connection only if it is still on generation `session`.
    pub(crate) fn restart_session(&self, role: Role, session: u64) {
        self.half(role).restart.request(Restart::Session(session));
    }

    /// Generation of `role`'s currently published connection, if up.
    fn active_session(&self, role: Role) -> Option<u64> {
        let half = self.half(role);
        let writer = half.writer.lock();
        writer.as_ref()?;
        Some(half.session.load(Ordering::Acquire))
    }

    fn ping(&self, role: Role, limit: Duration) {
        let half = self.half(role);
        if !half.up() {
            return;
        }
        if self.legacy.load(Ordering::Relaxed) {
            let seq = self.next_call.fetch_add(1, Ordering::Relaxed);
            half.live.lock().ping(seq, limit);
            half.send_urgent(
                serde_json::to_string(&Call {
                    id: seq,
                    request: Request::Ping {
                        sent_at: chrono::Utc::now().to_rfc3339(),
                    },
                })
                .expect("a call serializes"),
            );
            return;
        }
        let seq = self.next_ping.fetch_add(1, Ordering::Relaxed);
        half.live.lock().ping(seq, limit);
        half.send_urgent(match role {
            Role::Control => encode(&Line::<ControlMsg>::Ping { seq }),
            Role::Data => encode(&Line::<DataMsg>::Ping { seq }),
        });
    }

    async fn supervise(self: Arc<Self>, role: Role) {
        let half = self.half(role);
        let silence = match role {
            Role::Control => CONTROL_SILENCE,
            Role::Data => DATA_SILENCE,
        };
        let mut delay = Duration::ZERO;
        let mut attempts = 0u64;
        let mut down_since: Option<std::time::SystemTime> = None;
        // Every way a stopped link leaves ends here once: the connection
        // closes, and a pending call fails rather than waiting forever.
        let stopped = |attempts: u64| {
            half.abort_stderr();
            self.disconnected(role, "the link was stopped".to_owned(), attempts, false);
        };
        loop {
            // Registered before `stopped` is read, so a `stop` in between
            // still ends the attempt below.
            let stopping = self.stopping.notified();
            tokio::pin!(stopping);
            stopping.as_mut().enable();
            if self.is_stopped() {
                stopped(attempts);
                return;
            }
            if self.legacy.load(Ordering::Relaxed) && role == Role::Data {
                return;
            }
            attempts += 1;
            half.restart.clear();
            let iroh_proxy = self.transport.iroh_proxy();
            let use_iroh = iroh_proxy.is_some() && !self.fallback.lock().use_direct;
            // Enforce `StrictHostKeyChecking=yes` on every dial (both Iroh and
            // direct-SSH fallback) of an Iroh-configured link, independent of
            // stderr parsing (e.g., `LogLevel QUIET`), so permissive ambient
            // `~/.ssh/config` settings can never auto-trust an unknown or
            // changed host key.
            let strict_host_key = iroh_proxy.is_some();
            // A setup takes as long as its ssh's does. `stop` ends it at
            // once, and its child with it (`kill_on_drop`). So does a request
            // to reconnect (Settings' Reconnect, the other connection after
            // a sleep), which starts a new attempt in its place. A local
            // command's attempt, bounded by its hello deadline, is waited
            // for: a window's focus asks its hub link to reconnect.
            let connected = tokio::select! {
                connected = self.connect_with(role, use_iroh, strict_host_key) => connected,
                () = &mut stopping => {
                    stopped(attempts);
                    return;
                }
                () = half.restart.recv_for(None), if self.transport.readies() => {
                    info!(host = %self.label, ?role, "a reconnect request replaced a connection still being set up");
                    delay = Duration::ZERO;
                    continue;
                }
            };
            let (error, refused, was_connected, iroh_before_ready) = match connected {
                Ok((mut child, connected_as_unpinned_peer, session)) => {
                    let native = child.is_native();
                    // Drained before `stopped` is read: a stop after this still
                    // wakes `stopping` below, and a synchronous `restart()`
                    // from `control_up`'s event callback (e.g., `peers::Sink`
                    // flagging an outdated peer) must not spin-reconnect with
                    // zero backoff. Any `iroh <-> ssh_fallback` flip is caught
                    // explicitly by `transport_stale` below.
                    half.restart.clear();
                    if self.is_stopped() {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        stopped(attempts);
                        return;
                    }
                    if connected_as_unpinned_peer && self.is_remote_shared() {
                        // The link became pinned shared while this peer
                        // connection was finishing (synchronously inside
                        // `Sink::link_changed` or from a redialed link's
                        // `on_remote_shared` propagation): tear down published
                        // peer state and reconnect as a shared client.
                        self.pin_shared();
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        half.abort_stderr();
                        let _ = self.disconnected(
                            role,
                            "reconnecting to a shared daemon as a client".to_owned(),
                            attempts,
                            false,
                        );
                        delay = Duration::ZERO;
                        continue;
                    }
                    let other = match role {
                        Role::Control => Role::Data,
                        Role::Data => Role::Control,
                    };
                    let transport_stale = iroh_proxy.is_some_and(|proxy| {
                        let fb_direct = self.fallback.lock().use_direct;
                        (use_iroh && fb_direct) || (!use_iroh && !fb_direct && proxy.fallback_ssh)
                    });
                    if transport_stale {
                        // The desired transport flipped (`iroh <-> ssh_fallback`)
                        // while this connect was finishing: tear down published
                        // writer/bulk state cleanly before redialing.
                        let reason = if use_iroh {
                            "switching to direct-SSH fallback"
                        } else {
                            "switching back to Iroh"
                        };
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        half.abort_stderr();
                        let _ = self.disconnected(role, reason.to_owned(), attempts, false);
                        delay = Duration::ZERO;
                        continue;
                    }
                    let other_session = self.active_session(other);
                    let restart_other = {
                        let mut fb = self.fallback.lock();
                        fb.fast_used = false;
                        if use_iroh && !fb.use_direct {
                            let other_on_fallback = self
                                .half(other)
                                .connected_on_fallback
                                .load(Ordering::Acquire);
                            if !other_on_fallback {
                                fb.iroh_error = None;
                            }
                            other_session.filter(|_| other_on_fallback)
                        } else {
                            None
                        }
                    };
                    // A native connection while the other is a
                    // `river-pilot/ssh/1` one (the far end was updated
                    // since): move it onto the native link too.
                    let restart_other = restart_other.or_else(|| {
                        if !native {
                            return None;
                        }
                        let other_session = other_session?;
                        let other_half = self.half(other);
                        (!other_half.native.load(Ordering::Acquire)
                            && !other_half.connected_on_fallback.load(Ordering::Acquire))
                        .then_some(other_session)
                    });
                    if let Some(other_session) = restart_other {
                        // Coordinate `other` off its stale fallback / non-native
                        // session without risking killing a newer replacement.
                        self.restart_session(other, other_session);
                    }
                    let down_ms = down_since
                        .take()
                        .and_then(|since| since.elapsed().ok())
                        .map_or(0, |down| down.as_millis());
                    info!(host = %self.label, ?role, attempts, down_ms, native, "connected");
                    delay = Duration::ZERO;
                    attempts = 0;
                    let mut tick = tokio::time::interval(PING_INTERVAL);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    let mut ticked = (std::time::SystemTime::now(), std::time::Instant::now());
                    let error = loop {
                        tokio::select! {
                            ended = child.wait() => break ended,
                            () = half.restart.recv_for(Some(session)) => {
                                let _ = child.start_kill();
                                let _ = child.wait().await;
                                break "reconnecting on request".to_owned();
                            }
                            () = &mut stopping => {
                                let _ = child.start_kill();
                                let _ = child.wait().await;
                                stopped(attempts);
                                return;
                            }
                            _ = tick.tick() => {
                                if let Some(dead) = self.tick(role, &mut ticked, silence) {
                                    let _ = child.start_kill();
                                    if native && role == Role::Control {
                                        // A silent control stream says the QUIC
                                        // connection under it is gone though QUIC
                                        // has not given up on it yet: dial afresh.
                                        self.evict_native();
                                    }
                                    break dead;
                                }
                            }
                        }
                    };
                    let _ = child.wait().await;
                    // If the socket closed with EOF/RST on wake before the next
                    // ping tick fired, capture the sleep duration here so
                    // reconnect logic still sees how long the machine slept.
                    self.record_sleep(role, &mut ticked);
                    half.drain_stderr().await;
                    (error, false, true, false)
                }
                // A shared daemon takes this end as its client only: it is
                // asked again at once, as one, and the attempt not counted.
                // So is one the far end grants no native links, through
                // `river-pilot/ssh/1` (`HandshakeError::RetryOverSsh`), or one
                // whose desired transport flipped mid-handshake.
                Err(
                    HandshakeError::RetryAsSharedClient
                    | HandshakeError::RetryOverSsh
                    | HandshakeError::TransportChanged,
                ) => {
                    attempts = attempts.saturating_sub(1);
                    delay = Duration::ZERO;
                    continue;
                }
                // Remote host is actively migrating to River Pilot: surface live
                // structured progress and refresh on a fast 2s cadence so the
                // desktop reconnects immediately once the new daemon starts.
                Err(HandshakeError::Migrating(migration)) => {
                    if self.is_stopped() {
                        stopped(attempts);
                        return;
                    }
                    down_since.get_or_insert_with(std::time::SystemTime::now);
                    self.migrating(role, *migration, attempts);
                    if self.is_stopped() {
                        stopped(attempts);
                        return;
                    }
                    delay = MIGRATING_POLL;
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        () = half.restart.recv_for(None) => delay = Duration::ZERO,
                        () = &mut stopping => {
                            stopped(attempts);
                            return;
                        }
                    }
                    continue;
                }
                // Remote host does not have River Pilot installed yet: surface
                // clean `incompatible` ("needs update") status without spamming
                // undecodable-line warnings, and re-probe politely every 15s.
                Err(HandshakeError::Missing) => {
                    if self.is_stopped() {
                        stopped(attempts);
                        return;
                    }
                    down_since.get_or_insert_with(std::time::SystemTime::now);
                    self.missing(role);
                    if self.is_stopped() {
                        stopped(attempts);
                        return;
                    }
                    delay = MISSING_POLL;
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        () = half.restart.recv_for(None) => delay = Duration::ZERO,
                        () = &mut stopping => {
                            stopped(attempts);
                            return;
                        }
                    }
                    continue;
                }
                // A daemon that refuses this link says why, and is asked
                // again only after the longest wait.
                Err(error) => {
                    let refused = error.is_refused();
                    let iroh_before_ready = error.is_iroh_before_ready();
                    (error.message(), refused, false, iroh_before_ready)
                }
            };
            down_since.get_or_insert_with(std::time::SystemTime::now);
            let stopped_before = self.is_stopped();
            let (enriched_error, auth_or_host_key_line) =
                self.disconnected(role, error, attempts, refused);
            if self.is_stopped() {
                // A stop before that ran its cleanup in it; one during it
                // runs it now.
                if !stopped_before {
                    stopped(attempts);
                }
                return;
            }
            let switched_to_fallback = if iroh_before_ready
                && iroh_proxy.is_some_and(|proxy| proxy.fallback_ssh)
            {
                // Fall back to the trusted direct SSH path (which still
                // enforces normal strict host-key verification and never
                // accepts a new host key). An SSH host-key or auth failure
                // on the Iroh path keeps that Iroh path hard-refused with
                // a clear error until the user explicitly reconnects.
                let iroh_refusal = auth_or_host_key_line.as_deref();
                let display_iroh_error = match iroh_refusal {
                    Some(line) if crate::ssh::is_ssh_host_key_error(line) => {
                        format!("Iroh path refused (SSH host-key verification failed): {line}")
                    }
                    Some(line) => {
                        format!("Iroh path refused (SSH authentication failed): {line}")
                    }
                    None => enriched_error.clone(),
                };
                let (first_enter, fast_switch) = {
                    let mut fb = self.fallback.lock();
                    if iroh_refusal.is_some() {
                        fb.iroh_refused = true;
                    }
                    let first_enter = !std::mem::replace(&mut fb.use_direct, true);
                    if fb.iroh_error.is_none() || first_enter || iroh_refusal.is_some() {
                        fb.iroh_error = Some(display_iroh_error.clone());
                    }
                    let fast_switch = !std::mem::replace(&mut fb.fast_used, true);
                    (first_enter, fast_switch)
                };
                if first_enter {
                    if iroh_refusal.is_some() {
                        warn!(
                            host = %self.label,
                            ?role,
                            error = %display_iroh_error,
                            "Iroh SSH host-key or authentication refused; falling back to trusted direct SSH (Iroh path stays refused until Reconnect)"
                        );
                    } else {
                        warn!(
                            host = %self.label,
                            ?role,
                            error = %display_iroh_error,
                            "Iroh attempt failed before ssh::READY; falling back to direct SSH"
                        );
                    }
                    // Coordinate both halves onto direct SSH only if `other` is
                    // currently connected on Iroh (preventing split transports
                    // without cancelling an already-down half's exponential
                    // backoff sleep).
                    let other = match role {
                        Role::Control => Role::Data,
                        Role::Data => Role::Control,
                    };
                    if let Some(other_session) = self.active_session(other)
                        && !self
                            .half(other)
                            .connected_on_fallback
                            .load(Ordering::Acquire)
                    {
                        self.restart_session(other, other_session);
                    }
                }
                // Use the fast 500 ms switchover ONLY on the first entry into
                // fallback since the last connected session; repeated dual-path
                // failures preserve exponential backoff up to RECONNECT_MAX.
                fast_switch
            } else {
                // If a direct SSH fallback connection dropped (or failed to
                // connect), try Iroh again first on the next reconnect so the
                // link heals back to Iroh automatically — unless the Iroh
                // path was hard-refused for an SSH host-key or auth failure.
                // Preserve `fast_used` on failed attempts so repeated failures
                // keep backing off exponentially.
                if !use_iroh && iroh_proxy.is_some() {
                    let mut fb = self.fallback.lock();
                    if !fb.iroh_refused {
                        fb.use_direct = false;
                        if was_connected {
                            fb.fast_used = false;
                            let still_on_fallback =
                                self.control.connected_on_fallback.load(Ordering::Acquire)
                                    || self.data.connected_on_fallback.load(Ordering::Acquire);
                            if !still_on_fallback {
                                fb.iroh_error = None;
                            }
                        }
                    } else if was_connected {
                        fb.fast_used = false;
                    }
                }
                false
            };
            if switched_to_fallback {
                delay = RECONNECT_MIN;
            } else if !was_connected {
                delay = if refused {
                    RECONNECT_MAX
                } else {
                    (delay * 2).clamp(RECONNECT_MIN, RECONNECT_MAX)
                };
            }
            if !delay.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    () = half.restart.recv_for(None) => delay = Duration::ZERO,
                    () = &mut stopping => {
                        stopped(attempts);
                        return;
                    }
                }
            }
        }
    }

    /// Measures wall-minus-monotonic drift since `ticked`, records any machine
    /// sleep >= `SLEPT_AFTER` in `woke`/`slept`, and resets `ticked` to now.
    fn record_sleep(
        &self,
        role: Role,
        ticked: &mut (std::time::SystemTime, std::time::Instant),
    ) -> Option<Duration> {
        let slept = ticked
            .0
            .elapsed()
            .unwrap_or_default()
            .saturating_sub(ticked.1.elapsed());
        *ticked = (std::time::SystemTime::now(), std::time::Instant::now());
        if slept >= SLEPT_AFTER {
            info!(host = %self.label, ?role, slept_ms = slept.as_millis(), "link slept");
            if self.side.handler.is_some() {
                let now = tokio::time::Instant::now();
                self.woke.lock().get_or_insert(now);
                let mut recorded = self.slept.lock();
                match &mut *recorded {
                    Some((at, prev)) => {
                        if at.elapsed() >= Duration::from_secs(2) {
                            *prev = prev.saturating_add(slept);
                            *at = now;
                        } else {
                            *prev = (*prev).max(slept);
                        }
                    }
                    None => *recorded = Some((now, slept)),
                }
                return Some(slept);
            }
        }
        None
    }

    /// One ping interval of `role`'s connection, last ticked at `ticked`:
    /// why the connection is dead, or else a ping. A peer link whose machine
    /// slept is dead whole, since sleep may have ended its connections
    /// without a word: this one closes and the other is restarted.
    fn tick(
        &self,
        role: Role,
        ticked: &mut (std::time::SystemTime, std::time::Instant),
        silence: Duration,
    ) -> Option<String> {
        if let Some(slept) = self.record_sleep(role, ticked) {
            self.restart(match role {
                Role::Control => Role::Data,
                Role::Data => Role::Control,
            });
            return Some(format!("the machine slept for {} ms", slept.as_millis()));
        }
        let half = self.half(role);
        let excused = half.excused.lock().lock().until;
        if let Some(silent) = half.live.lock().silent_past_deadline(excused) {
            if role == Role::Control {
                let data_excused = self.data.excused.lock().lock().until;
                let data_quiet = std::time::Instant::now() >= data_excused && {
                    let live = self.data.live.lock();
                    !live.receiving() && live.quiet_for().is_some_and(|q| q >= QUIET_AFTER)
                };
                if data_quiet {
                    self.restart(Role::Data);
                }
            }
            return Some(format!(
                "{} answered nothing for {} ms after a ping",
                self.label,
                silent.as_millis()
            ));
        }
        self.ping(role, silence);
        self.check_quiet();
        None
    }

    /// How long ago a sleep first closed this peer link since the last
    /// time this was asked. Also clears `slept` once the catch-up completes.
    pub fn woke(&self) -> Option<Duration> {
        let woke = self.woke.lock().take().map(|woke| woke.elapsed());
        *self.slept.lock() = None;
        woke
    }

    /// Wall-clock sleep duration detected by `tick` since the last completed
    /// catch-up (non-consuming so retries still observe it).
    pub fn slept(&self) -> Option<Duration> {
        self.slept.lock().map(|(_, slept)| slept)
    }

    #[cfg(test)]
    async fn connect(self: &Arc<Self>, role: Role) -> std::result::Result<Running, HandshakeError> {
        let has_iroh = self.transport.iroh_proxy().is_some();
        let use_iroh = has_iroh && !self.fallback.lock().use_direct;
        self.connect_with(role, use_iroh, has_iroh)
            .await
            .map(|(child, _, _)| child)
    }

    async fn connect_with(
        self: &Arc<Self>,
        role: Role,
        use_iroh: bool,
        strict_host_key: bool,
    ) -> std::result::Result<(Running, bool, u64), HandshakeError> {
        if self.is_stopped() {
            return Err(HandshakeError::Failed(anyhow!("link stopped")));
        }
        let legacy = self.legacy.load(Ordering::Relaxed);
        let half = self.half(role);
        let session = half.session.fetch_add(1, Ordering::Relaxed) + 1;
        half.ending.notify_waiters();
        *half.live.lock() = Liveness::default();
        // Install fresh per-attempt stderr buffers and abort any prior
        // attempt's stderr reader BEFORE spawning so a cancelled attempt's
        // trailing output can never contaminate this attempt.
        half.abort_stderr();
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let auth_line = Arc::new(Mutex::new(None));
        *half.stderr.lock() = stderr_buf.clone();
        *half.stderr_auth_or_host_key.lock() = auth_line.clone();
        let (opened, mut open) = oneshot::channel();
        *half.handshake.lock() = Some(opened);
        let Opened {
            running: mut child,
            stdin,
            stdout,
            stderr,
        } = self.open(role, legacy, use_iroh, strict_host_key).await?;
        // A native stream has no `ssh::READY`: its far end runs once it opens.
        let readies = !child.is_native() && self.transport.readies();
        // Rung by the remote's `ssh::READY`, which no decoder sees, or
        // dropped when the connection ends without one.
        let (ready, mut running) = oneshot::channel::<()>();
        let mut ready = Some(ready);
        let reached_ready = Arc::new(AtomicBool::new(false));
        let reached_ready_reader = reached_ready.clone();
        *half.stderr_task.lock() = stderr.map(|stderr| {
            tokio::spawn(keep_stderr(
                stderr,
                self.label.clone(),
                stderr_buf,
                auth_line,
            ))
        });
        let excused = Arc::new(Mutex::new(Excuse::none()));
        *half.excused.lock() = excused.clone();
        let data_zstd =
            role == Role::Data && !legacy && self.transport.offers_data_zstd(child.is_native());
        // Told by the reader whether the daemon's hello accepted `DATA_ZSTD`;
        // until then the writer puts out nothing past this end's hello.
        let (cutover, cut) = if data_zstd {
            let (cutover, cut) = oneshot::channel();
            (Some(cutover), Some(cut))
        } else {
            (None, None)
        };
        let writer = spawn_writer(stdin, excused, cut);
        // subscribed before the hello: the far end snapshots this end on reading it
        let frames = (role == Role::Data && !legacy)
            .then(|| {
                self.side
                    .broadcast
                    .as_ref()
                    .map(|frames| frames.subscribe())
            })
            .flatten();
        // Whether this end said hello as a peer, which a shared daemon
        // refuses, or as its client.
        let (first_line, sent_as_peer) = if legacy {
            (ATTACH.to_owned(), false)
        } else {
            let mut hello = self.own_hello(role);
            if data_zstd {
                hello.capabilities.push(DATA_ZSTD.to_owned());
            }
            let sent_as_peer = !hello.host.is_empty();
            let line = match role {
                Role::Control => encode(&Line::<ControlMsg>::Hello(hello)),
                Role::Data => encode(&Line::<DataMsg>::Hello(hello)),
            };
            (line, sent_as_peer)
        };
        let _ = writer.urgent.send(first_line);
        let reader = self.clone();
        let credit = writer.urgent.clone();
        // This connection's own: its reader's hello sets what it said.
        let answering = Answering::new(session, writer.clone());
        tokio::spawn(async move {
            let current = || reader.half(role).session.load(Ordering::Relaxed) == session;
            let mut cutover = cutover;
            let zstd = AtomicBool::new(false);
            let mut decoder = Decoder::default();
            let mut rebuilt = Rebuilt::default();
            let mut uncredited = 0usize;
            // On a peer's data connection, retain unexpanded `DataMsg` frames
            // in a single FIFO applier task so:
            // - `Ping`/`Pong` and `Hello` never stall behind SQLite contention;
            // - `DataMsg::Delta` stays compact until decoded in bounded
            //   batches right before `spawn_blocking` application (eliminating
            //   delta memory amplification during streaming backlogs);
            // - ALL queued frames (`Event`, `Delta`, `Reply`, `Call`,
            //   `Platform`, `Resync`) are accounted against an explicit wire
            //   memory budget (`MAX_PEER_FIFO_BYTES`) and only refund wire
            //   `Credit` AFTER application completes;
            // - strict wire FIFO order is preserved across all data messages.
            enum PeerDataWork {
                Msg { msg: DataMsg, wire_bytes: usize },
                CreditOnly(usize),
            }
            const MAX_PEER_FIFO_BYTES: usize = 8 * WINDOW_MAX;
            const MAX_APPLY_BATCH: usize = 64;
            const MAX_APPLY_DECODED_BYTES: usize = 2 * WINDOW_MAX;
            let queued_wire_bytes = Arc::new(AtomicUsize::new(0));
            let peer_tx = (role == Role::Data && !reader.side.host.is_empty()).then(|| {
                let (tx, mut rx) = mpsc::unbounded_channel::<PeerDataWork>();
                let apply_reader = reader.clone();
                let apply_credit = credit.clone();
                let apply_answering = answering.clone();
                let apply_queued = queued_wire_bytes.clone();
                tokio::spawn(async move {
                    let mut peer_decoder = Decoder::default();
                    let mut peer_rebuilt = Rebuilt::default();
                    let mut credited = 0usize;
                    let flush_credit = |credited: &mut usize, rx_empty: bool| {
                        if *credited >= DATA_WINDOW / 4 || (rx_empty && *credited > 0) {
                            let credit_bytes = u32::try_from(*credited).unwrap_or(u32::MAX);
                            let _ = apply_credit.send(encode(&Line::Msg(DataMsg::Credit {
                                bytes: credit_bytes,
                            })));
                            *credited = 0;
                        }
                    };
                    while let Some(work) = rx.recv().await {
                        if apply_reader
                            .half(Role::Data)
                            .session
                            .load(Ordering::Relaxed)
                            != session
                        {
                            break;
                        }
                        match work {
                            PeerDataWork::CreditOnly(wire_bytes) => {
                                credited += wire_bytes;
                                flush_credit(&mut credited, rx.is_empty());
                            }
                            PeerDataWork::Msg { msg, wire_bytes } => {
                                if matches!(
                                    msg,
                                    DataMsg::Event { .. } | DataMsg::Delta { .. } | DataMsg::Resync
                                ) {
                                    let mut batch = Vec::new();
                                    let mut decoded_bytes = 0usize;
                                    let mut batch_wire = wire_bytes;
                                    let mut batch_queued = wire_bytes;
                                    let mut must_flush = apply_reader.decode_peer_event_msg(
                                        msg,
                                        &mut peer_decoder,
                                        &mut batch,
                                        &mut decoded_bytes,
                                    );
                                    let mut trailing: Option<(DataMsg, usize)> = None;
                                    while !must_flush
                                        && batch.len() < MAX_APPLY_BATCH
                                        && decoded_bytes < MAX_APPLY_DECODED_BYTES
                                    {
                                        match rx.try_recv() {
                                            Ok(PeerDataWork::CreditOnly(w)) => {
                                                batch_wire += w;
                                            }
                                            Ok(PeerDataWork::Msg {
                                                msg: next,
                                                wire_bytes: next_w,
                                            }) => {
                                                if matches!(
                                                    next,
                                                    DataMsg::Event { .. }
                                                        | DataMsg::Delta { .. }
                                                        | DataMsg::Resync
                                                ) {
                                                    batch_wire += next_w;
                                                    batch_queued += next_w;
                                                    must_flush = apply_reader
                                                        .decode_peer_event_msg(
                                                            next,
                                                            &mut peer_decoder,
                                                            &mut batch,
                                                            &mut decoded_bytes,
                                                        );
                                                } else {
                                                    trailing = Some((next, next_w));
                                                    break;
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                    if !batch.is_empty() {
                                        let run_reader = apply_reader.clone();
                                        let _ = tokio::task::spawn_blocking(move || {
                                            run_reader.forward_current(
                                                Role::Data,
                                                session,
                                                &mut batch,
                                            );
                                        })
                                        .await;
                                    }
                                    apply_queued.fetch_sub(batch_queued, Ordering::AcqRel);
                                    credited += batch_wire;
                                    if let Some((next, next_w)) = trailing {
                                        if apply_reader
                                            .half(Role::Data)
                                            .session
                                            .load(Ordering::Relaxed)
                                            == session
                                        {
                                            apply_reader.apply_non_event_data_msg(
                                                next,
                                                &apply_answering,
                                                &mut peer_rebuilt,
                                            );
                                        }
                                        apply_queued.fetch_sub(next_w, Ordering::AcqRel);
                                        credited += next_w;
                                    }
                                    flush_credit(&mut credited, rx.is_empty());
                                } else {
                                    apply_reader.apply_non_event_data_msg(
                                        msg,
                                        &apply_answering,
                                        &mut peer_rebuilt,
                                    );
                                    apply_queued.fetch_sub(wire_bytes, Ordering::AcqRel);
                                    credited += wire_bytes;
                                    flush_credit(&mut credited, rx.is_empty());
                                }
                            }
                        }
                    }
                });
                tx
            });
            // The data events of one read (desktop app links), forwarded
            // together once the read buffer drains.
            let pending = Mutex::new(Vec::new());
            let result = read_lines(
                stdout,
                &zstd,
                current,
                |partial| {
                    if peer_tx.is_none() {
                        reader.forward_current(role, session, &mut pending.lock());
                    }
                    reader.half(role).live.lock().arriving(partial);
                },
                |line| {
                    if !current() {
                        return false;
                    }
                    if let Some(waiting) = ready.take_if(|_| line == crate::ssh::READY) {
                        reached_ready_reader.store(true, Ordering::Release);
                        let _ = waiting.send(());
                        return true;
                    }
                    // `ssh::READY` comes on a line of its own, after any
                    // login output it ends.
                    if ready.is_some() && line.is_empty() {
                        return true;
                    }
                    // Structured remote upgrade sentinels emitted strictly during
                    // pre-handshake probing (never matching lines on a live link).
                    if reader.half(role).handshake.lock().is_some() {
                        if let Some(raw) = line.strip_prefix(MIGRATING_PREFIX)
                            && let Ok(mut progress) =
                                serde_json::from_str::<MigrationProgress>(raw.trim())
                        {
                            progress.percent = progress.percent.map(|p| p.min(100));
                            reader.handshake(
                                role,
                                Err(HandshakeError::Migrating(Box::new(progress))),
                            );
                            return false;
                        }
                        if line.trim() == MISSING_SENTINEL {
                            reader.handshake(role, Err(HandshakeError::Missing));
                            return false;
                        }
                    }
                    if legacy {
                        reader.legacy_line(line);
                        return true;
                    }
                    if cutover.is_some()
                        && let Ok(Line::Hello(hello)) =
                            serde_json::from_str::<Line<serde::de::IgnoredAny>>(line)
                        && let Some(cutover) = cutover.take()
                    {
                        let accepted = hello.capabilities.iter().any(|c| c == DATA_ZSTD);
                        zstd.store(accepted, Ordering::Release);
                        let _ = cutover.send(accepted);
                    }
                    match role {
                        Role::Control => {
                            if !reader.control_line(line, &answering) {
                                return false;
                            }
                        }
                        Role::Data => {
                            if let Some(tx) = &peer_tx {
                                match reader.parse_data_line(line, &answering) {
                                    DataLine::Stop => return false,
                                    DataLine::Ignore => {}
                                    DataLine::CreditOnly => {
                                        let _ = tx.send(PeerDataWork::CreditOnly(line.len() + 1));
                                    }
                                    DataLine::Msg(msg) => {
                                        let wire_bytes = line.len() + 1;
                                        // Gate on the *prior* queued backlog so any single valid
                                        // oversized `Lane::Data` reply (e.g. a >2 MiB `Snapshot`
                                        // or `ItemsSince` page) is always delivered while
                                        // non-compliant peers flooding uncredited backlog past
                                        // `MAX_PEER_FIFO_BYTES` are restarted immediately.
                                        let prev = queued_wire_bytes
                                            .fetch_add(wire_bytes, Ordering::AcqRel);
                                        if prev >= MAX_PEER_FIFO_BYTES {
                                            queued_wire_bytes
                                                .fetch_sub(wire_bytes, Ordering::AcqRel);
                                            warn!(
                                                host = %reader.label,
                                                queued = prev,
                                                incoming = wire_bytes,
                                                limit = MAX_PEER_FIFO_BYTES,
                                                "peer data FIFO exceeded memory budget; restarting data link to resync"
                                            );
                                            reader.restart(Role::Data);
                                            return false;
                                        }
                                        if tx
                                            .send(PeerDataWork::Msg { msg, wire_bytes })
                                            .is_err()
                                        {
                                            queued_wire_bytes
                                                .fetch_sub(wire_bytes, Ordering::AcqRel);
                                        }
                                    }
                                }
                            } else {
                                let mut pending_guard = pending.lock();
                                match reader.read_data_line_inline(
                                    line,
                                    &answering,
                                    &mut decoder,
                                    &mut rebuilt,
                                    &mut pending_guard,
                                ) {
                                    DataRead::Stop => return false,
                                    DataRead::Ignore => {}
                                    DataRead::Credit => {
                                        drop(pending_guard);
                                        uncredited += line.len() + 1;
                                        if uncredited >= DATA_WINDOW / 4 {
                                            let bytes =
                                                u32::try_from(uncredited).unwrap_or(u32::MAX);
                                            let _ =
                                                credit.send(encode(&Line::Msg(DataMsg::Credit {
                                                    bytes,
                                                })));
                                            uncredited = 0;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    true
                },
            )
            .await;
            if peer_tx.is_none() {
                reader.forward_current(role, session, &mut pending.lock());
            }
            if let Err(error) = result {
                debug!(error = %format!("{error:#}"), ?role, "reading a link connection");
            }
            if current()
                && let Some(opened) = reader.half(role).handshake.lock().take()
            {
                let _ = opened.send(Err(HandshakeError::Failed(anyhow!(
                    "the connection closed before the daemon answered"
                ))));
            }
        });
        // Until the far end runs, River Pilot keeps no clock of its own: ssh
        // bounds its setup. A hello before `ssh::READY`, from a bridge that
        // prints none, counts as the far end running.
        let answered = if readies {
            tokio::select! {
                answered = &mut open => Some(answered),
                _ = &mut running => None,
            }
        } else {
            None
        };
        let answered = match answered {
            Some(answered) => answered,
            None => match tokio::time::timeout(self.handshake, open).await {
                Ok(answered) => answered,
                Err(_) if child.is_native() => {
                    // A QUIC connection whose far end went silent still opens
                    // streams: dial afresh, and let Iroh count as failed.
                    self.evict_native();
                    return Err(HandshakeError::IrohFailedBeforeReady(format!(
                        "{} did not answer within {}s over river-pilot/link/1",
                        self.label,
                        self.handshake.as_secs_f32()
                    )));
                }
                Err(_) => {
                    return Err(HandshakeError::Failed(anyhow!(
                        "{} did not answer within {}s after its link command started",
                        self.label,
                        self.handshake.as_secs_f32()
                    )));
                }
            },
        };
        let hello = match answered {
            // A daemon this end said hello to as a peer, which said it is not
            // shared, while this end holds it is one: ask again as its client.
            Ok(Ok(hello))
                if sent_as_peer && !hello.shared && self.remote_shared.load(Ordering::Acquire) =>
            {
                self.pin_shared();
                return Err(HandshakeError::RetryAsSharedClient);
            }
            Ok(Ok(hello)) => hello,
            // A shared daemon from before one-way links refuses a peer: it
            // takes this end as its client.
            Ok(Err(HandshakeError::Refused(reason)))
                if sent_as_peer && is_legacy_remote_shared_refusal(&reason) =>
            {
                info!(
                    host = %self.label,
                    ?role,
                    "the far end is a shared daemon; reconnecting as its client"
                );
                self.pin_shared();
                self.side.events.on_remote_shared(None);
                return Err(HandshakeError::RetryAsSharedClient);
            }
            Ok(Err(_)) | Err(_) => {
                let error = match answered {
                    Ok(Err(error)) => error,
                    Err(_) => HandshakeError::Failed(anyhow!(
                        "the connection closed before the daemon answered"
                    )),
                    Ok(Ok(_)) => unreachable!(),
                };
                if !self.is_stopped() {
                    if use_iroh
                        && !reached_ready.load(Ordering::Acquire)
                        && !error.is_refused()
                        && !error.is_remote_upgrade_status()
                    {
                        // Give the failing child a short window to finish flushing
                        // stderr on its own before killing, then drain stderr
                        // deterministically so auth/host-key lines are always
                        // visible before fallback classification runs.
                        if tokio::time::timeout(STDERR_DRAIN, child.wait())
                            .await
                            .is_err()
                        {
                            let _ = child.start_kill();
                            let _ = tokio::time::timeout(
                                river_pilot_net::endpoint::STEP_DEADLINE,
                                child.wait(),
                            )
                            .await;
                        }
                        half.drain_stderr_within(river_pilot_net::endpoint::STEP_DEADLINE)
                            .await;
                        if let Some(retry) = self.not_linked(&child) {
                            return Err(retry);
                        }
                        // This end closed it: dial natively again, as the
                        // far end may well be there.
                        if child.closed_here() {
                            return Err(HandshakeError::Failed(anyhow!(
                                "this daemon closed the native link's connection before {} answered",
                                self.label
                            )));
                        }
                        return Err(HandshakeError::IrohFailedBeforeReady(error.message()));
                    }
                    // For direct SSH and post-READY failures, wait briefly for the
                    // child to flush stderr and exit before killing so diagnostics
                    // such as an older daemon's `unrecognized subcommand` are never
                    // lost when stdout EOF races stderr.
                    if tokio::time::timeout(STDERR_DRAIN, child.wait())
                        .await
                        .is_err()
                    {
                        let _ = child.start_kill();
                        let _ = tokio::time::timeout(STDERR_DRAIN, child.wait()).await;
                    }
                    half.drain_stderr().await;
                } else {
                    half.abort_stderr();
                }
                return Err(error);
            }
        };
        // A link stopped while this connection was set up publishes nothing.
        if self.is_stopped() {
            return Err(HandshakeError::Failed(anyhow!(
                "the link to {} was stopped",
                self.label
            )));
        }
        // If the desired transport flipped (`iroh <-> ssh_fallback`) while this
        // handshake was in flight, avoid publishing a stale writer/state.
        if let Some(proxy) = self.transport.iroh_proxy() {
            let fb_direct = self.fallback.lock().use_direct;
            if (use_iroh && fb_direct) || (!use_iroh && !fb_direct && proxy.fallback_ssh) {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(HandshakeError::TransportChanged);
            }
        }
        if let Err(err) = self.validate_peer_hello(&hello) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(HandshakeError::Failed(err));
        }
        let on_fallback = !use_iroh && self.transport.iroh_proxy().is_some();
        let is_native = child.is_native();
        // Publish transport metadata before publishing `writer` so the peer
        // lane calling `active_session()` can never observe a newly connected
        // native or fallback session with stale `false` flags. `role` is down
        // here (`Reconnecting` / `data == Down`), so `state_json` cannot report
        // `connected` + `iroh` until `control_up` / `data_up` runs.
        if legacy || role == Role::Control {
            self.control
                .connected_on_fallback
                .store(on_fallback, Ordering::Release);
            self.control.native.store(is_native, Ordering::Release);
            if legacy {
                self.data
                    .connected_on_fallback
                    .store(on_fallback, Ordering::Release);
                self.data.native.store(is_native, Ordering::Release);
                let _bulk = self.bulk.lock();
                *self.data.capabilities.lock() = hello.capabilities.clone();
                *self.data.writer.lock() = Some(writer.clone());
            }
            self.control_opened(writer, &hello);
            self.control_up(&hello, on_fallback, is_native);
            if let Some(route) = &hello.iroh {
                self.side.events.on_iroh_route(&hello.host, route);
            }
            if legacy {
                self.data_up(on_fallback, is_native);
            }
        } else {
            half.connected_on_fallback
                .store(on_fallback, Ordering::Release);
            half.native.store(is_native, Ordering::Release);
            {
                let _bulk = self.bulk.lock();
                *half.capabilities.lock() =
                    self.effective_capabilities(&hello.capabilities, hello.shared);
                *half.writer.lock() = Some(writer.clone());
            }
            self.data_up(on_fallback, is_native);
            // Nothing of this end goes up to a shared daemon.
            if let Some(frames) = frames
                && !hello.shared
                && !self.remote_shared.load(Ordering::Acquire)
            {
                self.send_frames_up(frames, writer, session);
            }
        }
        Ok((child, sent_as_peer && !hello.shared, session))
    }

    /// Opens one connection of `role`: over Iroh, first natively as a
    /// `river-pilot/link/1` stream (`Transport::native`), and through
    /// `river-pilot/ssh/1` when the far end serves no native link; otherwise,
    /// or on direct-SSH fallback, the transport's child.
    async fn open(
        &self,
        role: Role,
        legacy: bool,
        use_iroh: bool,
        strict_host_key: bool,
    ) -> std::result::Result<Opened, HandshakeError> {
        // A shared daemon's client says hello naming no host, which a
        // native link does not carry: it goes through `river-pilot/ssh/1`.
        let native = self.transport.native().filter(|_| {
            use_iroh
                && !legacy
                && !self.client_mode.load(Ordering::Acquire)
                && self
                    .fallback
                    .lock()
                    .native_unserved
                    .is_none_or(|at| at.elapsed() >= NATIVE_RECHECK)
        });
        if let Some((endpoint, destination)) = native {
            match super::conn::open_native(endpoint, destination).await {
                Ok(opened) => return Ok(opened),
                Err(NativeFailure::Unserved(error)) => {
                    info!(
                        host = %self.label,
                        ?role,
                        error = %format!("{error:#}"),
                        "the far end serves no river-pilot/link/1; linking through river-pilot/ssh/1"
                    );
                    self.fallback.lock().native_unserved = Some(std::time::Instant::now());
                }
                Err(NativeFailure::Failed(error)) => {
                    return Err(HandshakeError::IrohFailedBeforeReady(format!("{error:#}")));
                }
            }
        }
        self.transport
            .spawn(&self.label, legacy, use_iroh, strict_host_key)
            .await
            .map_err(|error| {
                if use_iroh {
                    HandshakeError::IrohFailedBeforeReady(format!("{error:#}"))
                } else {
                    HandshakeError::Failed(error)
                }
            })
    }

    /// When the far end refused native connection `child` as a computer it
    /// grants no native links: links through `river-pilot/ssh/1` from now
    /// on (as for a far end that serves none), at once.
    fn not_linked(&self, child: &Running) -> Option<HandshakeError> {
        if !child.not_linked() {
            return None;
        }
        info!(
            host = %self.label,
            "the far end grants this computer no native links; linking through river-pilot/ssh/1"
        );
        self.fallback.lock().native_unserved = Some(std::time::Instant::now());
        Some(HandshakeError::RetryOverSsh)
    }

    /// Closes this link's warm native QUIC connection, so its next
    /// connections dial afresh.
    fn evict_native(&self) {
        if let Some(endpoint) = self
            .transport
            .native()
            .and_then(|(endpoint, _)| endpoint.parse::<river_pilot_net::EndpointId>().ok())
        {
            crate::phone_endpoint::evict_link_peer(endpoint);
        }
    }

    /// Copies this end's own broadcast frames up the data connection for
    /// the life of its session: what a peer that dialed sends the daemon
    /// it reached.
    fn send_frames_up(
        self: &Arc<Self>,
        events: broadcast::Receiver<Arc<str>>,
        writer: Writer,
        session: u64,
    ) {
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let link = self.clone();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                // Nothing goes up once the far end is found to be shared.
                if link.is_remote_shared()
                    || link.data.session.load(Ordering::Relaxed) != session
                    || writer.frames.send(line.to_string()).await.is_err()
                {
                    break;
                }
            }
        });
        let receiver = self.clone();
        let mut flag_filter = super::serve::PeerFlagFilter::new(self.side.host.clone());
        tokio::spawn(forward_events(
            events,
            out,
            |_| false,
            move |line| {
                if receiver.is_remote_shared() || !wanted(&line, Audience::Peer) {
                    return None;
                }
                let (
                    fork_completion,
                    peer_supports_flags,
                    peer_supported_flags,
                    peer_supports_warp_orders,
                ) = {
                    let caps = receiver.control.capabilities.lock();
                    if crate::github_cli::health_frame(&line)
                        && !caps.iter().any(|c| c == crate::github_cli::METHOD)
                    {
                        return None;
                    }
                    (
                        caps.iter()
                            .any(|capability| capability == super::FORK_COMPLETION),
                        caps.iter()
                            .any(|capability| capability == super::THREAD_FLAGS),
                        super::supported_flags(&caps),
                        caps.iter().any(|capability| {
                            capability == crate::warps::WARP_STANDING_ORDERS_CAPABILITY
                        }),
                    )
                };
                let line = super::serve::for_peer(line, || fork_completion)?;
                let line = flag_filter.filter(line, peer_supports_flags, &peer_supported_flags)?;
                // A personal peer takes none of a shared daemon's warps, and older
                // peers without `warp-standing-orders` must not receive ordered warps.
                let line = filter_outbound_warps(line, peer_supports_warp_orders);
                let encoded = super::serve::data_line_plain(&line)?;
                if receiver.peer_uses_fallback_events.load(Ordering::Acquire)
                    && let Some(fb) = crate::flavor::current().installer.fallback_remote_daemon
                {
                    return Some(super::serve::rewrite_data_event_prefix(
                        &encoded,
                        "river-pilot-",
                        fb.event_prefix,
                    ));
                }
                Some(encoded)
            },
        ));
    }

    /// Capabilities advertised by the peer in its latest control hello.
    pub fn peer_capabilities(&self) -> Vec<String> {
        self.control.capabilities.lock().clone()
    }

    /// Capabilities this end sends in its hello, frozen when the link was
    /// created.
    pub fn side_capabilities(&self) -> Vec<String> {
        self.side.capabilities.clone()
    }

    /// What this end says first on a connection. A daemon names its
    /// `INSTANCE`; a window, which has no host, names none, nor does a
    /// daemon linked to a shared daemon, whose client it is.
    fn own_hello(&self, role: Role) -> Hello {
        let as_client = self.side.host.is_empty() || self.client_mode.load(Ordering::Acquire);
        Hello {
            role,
            client: self.client.clone(),
            protocol: PROTOCOL,
            host: if as_client {
                String::new()
            } else {
                self.side.host.clone()
            },
            name: self.side.name.clone(),
            version: String::new(),
            instance: if as_client {
                String::new()
            } else {
                super::INSTANCE.clone()
            },
            capabilities: self.side.capabilities.clone(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: (!as_client).then(|| std::env::consts::OS.to_owned()),
            home: (!as_client).then(crate::machine::home_dir).flatten(),
            iroh: None,
        }
    }

    /// The `INSTANCE` the daemon on the current control connection named in
    /// its hello.
    pub fn instance(&self) -> String {
        self.control.instance.lock().clone()
    }

    /// What the daemon said it does, less what only a peer linked two ways
    /// may ask (`wire::PEER_ONLY_CAPABILITIES`) when it is shared.
    fn effective_capabilities(&self, capabilities: &[String], shared: bool) -> Vec<String> {
        if !shared && !self.remote_shared.load(Ordering::Acquire) {
            return capabilities.to_vec();
        }
        capabilities
            .iter()
            .filter(|c| !super::wire::PEER_ONLY_CAPABILITIES.contains(&c.as_str()))
            .cloned()
            .collect()
    }

    /// Ends every call asked only now, still waiting, as not sent: one that
    /// goes only while connected, or only to a host (`Pending::only_now`),
    /// is never kept for a later connection, nor sent on one again.
    fn unsend(calls: &mut BTreeMap<CallId, Pending>) {
        let usage: Vec<CallId> = calls
            .iter()
            .filter(|(_, pending)| pending.only_now)
            .map(|(id, _)| *id)
            .collect();
        for id in usage {
            if let Some(pending) = calls.remove(&id) {
                let _ = pending.reply.send(Err(anyhow::Error::new(Unsent)));
            }
        }
    }

    /// A control connection answered: calls not yet sent go out, calls
    /// already sent go again only where that cannot run them twice, and
    /// the window's focus is replayed.
    fn control_opened(&self, writer: Writer, hello: &Hello) {
        let mut calls = self.calls.lock();
        *self.control.instance.lock() = hello.instance.clone();
        *self.control.capabilities.lock() =
            self.effective_capabilities(&hello.capabilities, hello.shared);
        *self.control.host.lock() = hello.host.clone();
        *self.control.writer.lock() = Some(writer.clone());
        Self::unsend(&mut calls);
        let refused: Vec<CallId> = calls
            .iter()
            .filter(|(_, pending)| {
                self.unsupported(&pending.request, &pending.required_flags, &self.control)
                    .is_some()
            })
            .map(|(id, _)| *id)
            .collect();
        for id in refused {
            if let Some(pending) = calls.remove(&id)
                && let Some(error) =
                    self.unsupported(&pending.request, &pending.required_flags, &self.control)
            {
                let _ = pending.reply.send(Err(error));
            }
        }
        calls.retain(|_, pending| !pending.reply.is_closed());
        let now = std::time::Instant::now();
        let mut uncertain = Vec::new();
        for (id, pending) in calls.iter_mut() {
            let resend = match &pending.sent {
                None => true,
                Some((instance, at)) => {
                    pending.request.replay_safe()
                        || (!instance.is_empty()
                            && *instance == hello.instance
                            && at.elapsed() < REPLY_CACHE)
                }
            };
            if resend {
                let replay = pending.sent.is_some();
                let _ = writer
                    .normal
                    .send(self.call_line(*id, &pending.request, replay));
                let first = pending.sent.as_ref().map_or(now, |(_, at)| *at);
                pending.sent = Some((hello.instance.clone(), first));
                pending.to = Some(hello.host.clone());
            } else {
                uncertain.push(*id);
            }
        }
        let resent = calls.len() - uncertain.len();
        if resent > 0 {
            info!(host = %self.label, calls = resent, "sending pending calls again");
        }
        for id in uncertain {
            if let Some(pending) = calls.remove(&id) {
                warn!(host = %self.label, call = pending.request.name(), "a call may have run before the link dropped; not sending it again");
                let _ = pending.reply.send(Err(anyhow!(link_error(&format!(
                    "The link to {} dropped before it answered {}, and it may have run",
                    self.label,
                    pending.request.name()
                )))));
            }
        }
        drop(calls);
        if !self.legacy.load(Ordering::Relaxed) || self.selected.load(Ordering::Relaxed) {
            let _sending = self.focus_sending.lock();
            let focused = self.focus.load(Ordering::Relaxed);
            let _ = writer.urgent.send(self.focus_line(focused));
        }
    }

    fn control_up(&self, hello: &Hello, on_fallback: bool, native: bool) {
        let mut daemon = json!({
            "host": hello.host,
            "name": hello.name,
            "version": hello.version,
            "capabilities": self.effective_capabilities(&hello.capabilities, hello.shared),
            "linkLevel": hello.level(),
            "shared": hello.shared || self.remote_shared.load(Ordering::Acquire),
        });
        if let Some(os) = &hello.os {
            daemon["os"] = json!(os);
        }
        if let Some(home) = &hello.home {
            daemon["home"] = json!(home);
        }
        let was_upgrade_wait = self.emit_state_with(|state| {
            self.control
                .connected_on_fallback
                .store(on_fallback, Ordering::Release);
            self.control.native.store(native, Ordering::Release);
            if self.legacy.load(Ordering::Relaxed) {
                self.data
                    .connected_on_fallback
                    .store(on_fallback, Ordering::Release);
                self.data.native.store(native, Ordering::Release);
            }
            let (gap_since, was_upgrade_wait) = match &*state {
                State::Reconnecting {
                    since, migration, ..
                } => (Some(since.clone()), migration.is_some()),
                State::Incompatible { .. } => (None, true),
                _ => (None, false),
            };
            *state = State::Connected {
                host: self.label.clone(),
                rtt_ms: None,
                samples: Vec::new(),
                daemon: Some(daemon),
                syncing: self.syncing.lock().clone(),
                gap_since,
                data: if self.data.up() {
                    Updown::Up
                } else {
                    Updown::Down
                },
                quiet_since: None,
            };
            (true, was_upgrade_wait)
        });
        // If we just recovered from `Missing` (15s `MISSING_POLL`) or
        // `Migrating`, wake `Role::Data` immediately if it is still sleeping so
        // events resume without lag (never interrupting a normal initial
        // `Connecting -> Connected` SSH handshake!).
        if was_upgrade_wait && !self.legacy.load(Ordering::Relaxed) && !self.up(Role::Data) {
            self.restart(Role::Data);
        }
    }

    fn data_up(&self, on_fallback: bool, native: bool) {
        let tailing = self.tailing();
        let catching_up = (!tailing).then(|| json!({"phase": "catching_up"}));
        self.emit_state(|state| {
            self.syncing.lock().clone_from(&catching_up);
            self.data
                .connected_on_fallback
                .store(on_fallback, Ordering::Release);
            self.data.native.store(native, Ordering::Release);
            if let State::Connected { data, syncing, .. } = state {
                *data = Updown::Up;
                *syncing = catching_up;
            }
            true
        });
        if tailing && let Some(cursor) = self.tail.lock().clone() {
            self.data.send_normal(encode(&Line::Msg(DataMsg::Tail {
                after: cursor.after,
                generation: cursor.generation,
            })));
        }
        let _ = self.events.emit(RESYNC, Value::Null);
    }

    fn teardown_half(&self, role: Role) {
        let half = self.half(role);
        *half.writer.lock() = None;
        half.end();
        let _ = std::mem::take(&mut *half.stderr.lock());
        if role == Role::Control || self.legacy.load(Ordering::Relaxed) {
            Self::unsend(&mut self.calls.lock());
        }
    }

    fn fail_stopped_control_calls(&self) {
        if self.is_stopped() {
            let pending = std::mem::take(&mut *self.calls.lock());
            for (_, pending) in pending {
                let _ = pending.reply.send(Err(anyhow!(link_error(&format!(
                    "The link to {} stopped",
                    self.label
                )))));
            }
        }
    }

    fn teardown_data_half(&self, message: &str) {
        self.platform.keep_awake(false, false);
        self.data_shared.store(false, Ordering::Release);
        let waiting: Vec<_> = {
            let mut bulk = self.bulk.lock();
            self.data.capabilities.lock().clear();
            bulk.drain().collect()
        };
        for (_, reply) in waiting {
            let _ = reply.send(Err(anyhow!(link_error(message))));
        }
    }

    fn migrating(&self, role: Role, migration: MigrationProgress, attempts: u64) {
        self.teardown_half(role);
        debug!(
            host = %self.label,
            ?role,
            phase = %migration.phase,
            percent = ?migration.percent,
            "remote host is migrating to River Pilot"
        );
        match role {
            Role::Control => {
                self.fail_stopped_control_calls();
                let pct = migration
                    .percent
                    .map(|p| format!(" ({p}%)"))
                    .unwrap_or_default();
                let error = format!("migrating to River Pilot: {}{pct}", migration.phase_label);
                self.emit_state(|state| {
                    let since = match &*state {
                        State::Reconnecting { since, .. }
                        | State::Connected {
                            quiet_since: Some(since),
                            ..
                        } => since.clone(),
                        _ => chrono::Utc::now().to_rfc3339(),
                    };
                    *state = State::Reconnecting {
                        host: self.label.clone(),
                        since,
                        attempts,
                        error,
                        refused: false,
                        migration: Some(Box::new(migration)),
                    };
                    true
                });
            }
            Role::Data => {
                self.teardown_data_half(&format!("{} is migrating to River Pilot", self.label));
            }
        }
    }

    fn missing(&self, role: Role) {
        self.teardown_half(role);
        debug!(
            host = %self.label,
            ?role,
            "River Pilot is not installed on remote host yet"
        );
        match role {
            Role::Control => {
                self.fail_stopped_control_calls();
                self.set_state(State::Incompatible {
                    host: self.label.clone(),
                    error: format!(
                        "River Pilot is not installed on {} yet — waiting for it to upgrade, or click Update to install it.",
                        self.label
                    ),
                    needs_update: true,
                });
            }
            Role::Data => {
                self.teardown_data_half(&format!(
                    "River Pilot is not installed on {} yet",
                    self.label
                ));
            }
        }
    }

    fn disconnected(
        &self,
        role: Role,
        error: String,
        attempts: u64,
        refused: bool,
    ) -> (String, Option<String>) {
        let half = self.half(role);
        *half.writer.lock() = None;
        half.end();
        if role == Role::Control || self.legacy.load(Ordering::Relaxed) {
            Self::unsend(&mut self.calls.lock());
        }
        let stderr = {
            let buf = half.stderr.lock().clone();
            std::mem::take(&mut *buf.lock())
        };
        let auth_or_host_key_line = {
            let slot = half.stderr_auth_or_host_key.lock().clone();
            slot.lock().take()
        }
        .or_else(|| {
            stderr
                .lines()
                .find(|line| crate::ssh::is_ssh_host_key_error(line))
                .or_else(|| {
                    stderr
                        .lines()
                        .find(|line| crate::ssh::is_ssh_auth_or_host_key_error(line))
                })
                .map(str::to_owned)
        });
        if !self.legacy.load(Ordering::Relaxed)
            && (stderr.contains("unrecognized subcommand")
                || stderr.contains("usage: river-pilot daemon"))
        {
            info!(host = %self.label, "the daemon predates the split link; using its attach stream");
            self.legacy.store(true, Ordering::Relaxed);
            self.restart(Role::Data);
        }
        if self.legacy.load(Ordering::Relaxed) && role == Role::Control {
            *self.data.writer.lock() = None;
            self.data.end();
        }
        let error = if refused {
            error
        } else {
            let tail = stderr.lines().rfind(|line| !line.trim().is_empty());
            match (&auth_or_host_key_line, tail) {
                (Some(refusal), Some(line)) if !crate::ssh::is_ssh_auth_or_host_key_error(line) => {
                    format!("{error}: {refusal}")
                }
                (_, Some(line)) => format!("{error}: {line}"),
                (Some(refusal), None) if refusal != &error => format!("{error}: {refusal}"),
                _ => error,
            }
        };
        warn!(host = %self.label, ?role, %error, "a link connection ended");
        match role {
            Role::Control => {
                if self.is_stopped() {
                    let pending = std::mem::take(&mut *self.calls.lock());
                    for (_, pending) in pending {
                        let _ = pending.reply.send(Err(anyhow!(link_error(&format!(
                            "The link to {} stopped",
                            self.label
                        )))));
                    }
                }
                self.emit_state(|state| {
                    let since = match &*state {
                        State::Reconnecting { since, .. }
                        | State::Connected {
                            quiet_since: Some(since),
                            ..
                        } => since.clone(),
                        _ => chrono::Utc::now().to_rfc3339(),
                    };
                    self.control
                        .connected_on_fallback
                        .store(false, Ordering::Release);
                    self.control.native.store(false, Ordering::Release);
                    if self.legacy.load(Ordering::Relaxed) {
                        self.data
                            .connected_on_fallback
                            .store(false, Ordering::Release);
                        self.data.native.store(false, Ordering::Release);
                    }
                    *state = State::Reconnecting {
                        host: self.label.clone(),
                        since,
                        attempts,
                        error: error.clone(),
                        refused,
                        migration: None,
                    };
                    true
                });
            }
            Role::Data => {
                // The daemon tells a new data connection whether its agents
                // work; until then, release the window's sleep lock at once.
                self.platform.keep_awake(false, false);
                self.data_shared.store(false, Ordering::Release);
                let waiting: Vec<_> = {
                    let mut bulk = self.bulk.lock();
                    // The next daemon may be older: forget what this one did,
                    // serialized with `Link::call` so an in-flight call checking
                    // capabilities against the prior writer never sees an empty set.
                    self.data.capabilities.lock().clear();
                    bulk.drain().collect()
                };
                for (_, reply) in waiting {
                    let _ = reply.send(Err(anyhow!(link_error(&format!(
                        "The data connection to {} dropped",
                        self.label
                    )))));
                }
                self.emit_state(|state| {
                    self.data
                        .connected_on_fallback
                        .store(false, Ordering::Release);
                    self.data.native.store(false, Ordering::Release);
                    if let State::Connected { data, .. } = state {
                        *data = Updown::Down;
                        true
                    } else {
                        false
                    }
                });
            }
        }
        (error, auth_or_host_key_line)
    }

    /// Reports the daemon quiet once a connection has waited `QUIET_AFTER`
    /// for an answer, and answering again once both have one. A data
    /// connection that dropped keeps the report until it is back.
    fn check_quiet(&self) {
        let next_quiet = |state: &State| -> Option<Option<String>> {
            let State::Connected { quiet_since, .. } = state else {
                return None;
            };
            let quiet = self.quiet_for().filter(|quiet| *quiet >= QUIET_AFTER);
            let data_down = !self.legacy.load(Ordering::Relaxed) && !self.data.up();
            let next = match quiet {
                Some(quiet) => quiet_since.clone().or_else(|| {
                    let since = chrono::Duration::from_std(quiet).unwrap_or_default();
                    Some((chrono::Utc::now() - since).to_rfc3339())
                }),
                None if data_down => quiet_since.clone(),
                None => None,
            };
            (next != *quiet_since).then_some(next)
        };
        if next_quiet(&self.state.lock()).is_none() {
            return;
        }
        self.emit_state(|state| {
            let Some(next) = next_quiet(state) else {
                return false;
            };
            if let State::Connected { quiet_since, .. } = state {
                *quiet_since = next;
                true
            } else {
                false
            }
        });
    }

    /// How long a connection that is up has left a ping unanswered. A
    /// connection still receiving a line is not quiet: its pong waits behind
    /// that line. A legacy attach stream carries both roles and answers on
    /// control.
    fn quiet_for(&self) -> Option<Duration> {
        let halves: &[&Half] = if self.legacy.load(Ordering::Relaxed) {
            &[&self.control]
        } else {
            &[&self.control, &self.data]
        };
        halves
            .iter()
            .filter(|half| half.up())
            .filter_map(|half| {
                let live = half.live.lock();
                if live.receiving() {
                    return None;
                }
                live.quiet_for()
            })
            .max()
    }

    fn emit_state(&self, update: impl FnOnce(&mut State) -> bool) {
        self.emit_state_with(|state| (update(state), ()));
    }

    fn emit_state_with<R>(&self, update: impl FnOnce(&mut State) -> (bool, R)) -> R {
        let _emitting = self.state_emitting.lock();
        let (snapshot, out) = {
            let mut state = self.state.lock();
            let (emit, out) = update(&mut state);
            (emit.then(|| self.state_json(&state)), out)
        };
        if let Some(snapshot) = snapshot {
            let _ = self.events.emit("river-pilot-attach", snapshot);
        }
        out
    }

    fn set_state(&self, next: State) {
        self.emit_state(|state| {
            *state = next;
            true
        });
    }

    fn handshake(&self, role: Role, hello: std::result::Result<Hello, HandshakeError>) {
        if let Some(opened) = self.half(role).handshake.lock().take() {
            let _ = opened.send(hello);
        }
    }

    /// Records a pong; the state always carries the latest samples, and is
    /// published when the shown round trip changed.
    fn pong(&self, role: Role, seq: u64) {
        let half = self.half(role);
        let changed = {
            let mut live = half.live.lock();
            if let Some(sent) = live.sent_at(seq) {
                half.excused.lock().lock().answered(sent);
            }
            live.replied();
            live.pong(seq)
        };
        if role != Role::Control {
            return;
        }
        let apply = |state: &mut State, stamp: bool| -> bool {
            let (shown, samples) = {
                let live = self.control.live.lock();
                (live.shown(), live.samples())
            };
            if let State::Connected {
                rtt_ms,
                samples: shown_samples,
                ..
            } = state
            {
                *rtt_ms = shown;
                *shown_samples = samples;
                let mut sent = self.samples_sent.lock();
                if changed || sent.elapsed() >= SAMPLES_EVERY {
                    if stamp {
                        *sent = std::time::Instant::now();
                    }
                    return true;
                }
            }
            false
        };
        if !apply(&mut self.state.lock(), false) {
            return;
        }
        self.emit_state(|state| apply(state, true));
    }

    /// A daemon's hello says it is shared, or this daemon holds its host as
    /// one: this end links to it one way from now on, and says so at once,
    /// even if the other connection never comes up. A window, which never
    /// links two ways, has nothing to pin.
    fn pin_if_shared(&self, hello: &Hello) {
        if !self.side.host.is_empty()
            && (hello.shared || self.side.events.is_pinned_shared(&hello.host))
        {
            self.pin_shared();
            self.side.events.on_remote_shared(Some(&hello.host));
        }
    }

    fn validate_peer_hello_for(&self, host_is_windows: bool, hello: &Hello) -> Result<()> {
        let is_peer = !(self.side.host.is_empty()
            || self.client_mode.load(Ordering::Acquire)
            || hello.shared
            || self.remote_shared.load(Ordering::Acquire));
        super::serve::require_windows_host_peer_capability(
            host_is_windows,
            is_peer,
            hello
                .capabilities
                .iter()
                .any(|capability| capability == super::WINDOWS_PATHS),
            &self.label,
        )
    }

    fn validate_peer_hello(&self, hello: &Hello) -> Result<()> {
        self.validate_peer_hello_for(cfg!(windows), hello)
    }

    fn control_line(self: &Arc<Self>, line: &str, on: &Answering) -> bool {
        self.control_line_for(cfg!(windows), line, on)
    }

    fn control_line_for(
        self: &Arc<Self>,
        host_is_windows: bool,
        line: &str,
        on: &Answering,
    ) -> bool {
        match serde_json::from_str::<Line<ControlMsg>>(line) {
            Ok(Line::Hello(hello)) => {
                self.pin_if_shared(&hello);
                if self.is_stopped() {
                    return false;
                }
                // Validate peer capabilities BEFORE completing the handshake or
                // enabling `answer_call` so an immediate `Hello` + `Snapshot`
                // from an older peer can never race the Windows-host gate.
                if let Err(err) = self.validate_peer_hello_for(host_is_windows, &hello) {
                    self.handshake(Role::Control, Err(HandshakeError::Failed(err)));
                    return false;
                }
                // Before any line after it: a call the daemon makes right
                // behind its hello is answered by what this hello said,
                // whenever the handshake's waiter runs.
                on.said(&hello);
                self.handshake(Role::Control, Ok(hello));
            }
            Ok(Line::Refused { reason }) => {
                self.handshake(Role::Control, Err(HandshakeError::Refused(reason)));
                return false;
            }
            Ok(Line::Pong { seq }) => self.pong(Role::Control, seq),
            Ok(Line::Msg(ControlMsg::Reply { id, outcome })) => {
                self.control.live.lock().replied();
                let Some(pending) = self.calls.lock().remove(&id) else {
                    debug!(id = id.0, "a reply to a call no longer pending");
                    return true;
                };
                pending.settle(settle(outcome));
            }
            Ok(Line::Msg(ControlMsg::Call { id, request, .. })) => {
                if self.side.handler.is_none() {
                    debug!(
                        id = id.0,
                        "ignoring a call from the daemon: this end answers none"
                    );
                    return true;
                }
                self.answer_call(Role::Control, on, id, request);
            }
            Ok(other) => debug!(?other, "ignoring a control line"),
            Err(error) => warn!(%error, "undecodable control line"),
        }
        true
    }

    /// Handles one data line, forwarding what it carries at once; `true`
    /// when it counts against the window.
    #[cfg(test)]
    fn data_line(
        self: &Arc<Self>,
        line: &str,
        on: &Answering,
        decoder: &mut Decoder,
        rebuilt: &mut Rebuilt,
    ) -> bool {
        let mut pending = Vec::new();
        let counted = self.read_data_line(line, on, decoder, rebuilt, &mut pending);
        self.forward_events(&mut pending);
        matches!(counted, DataRead::Credit)
    }

    /// `data_line` that leaves the events it decodes in `pending`, so the
    /// events of one read go on together (`forward_events`). Any other
    /// message forwards those first, which keeps everything in order, and
    /// drops them as the end of the read does once a reconnect replaced
    /// this connection (`forward_current`).
    #[cfg(test)]
    fn read_data_line(
        self: &Arc<Self>,
        line: &str,
        on: &Answering,
        decoder: &mut Decoder,
        rebuilt: &mut Rebuilt,
        pending: &mut Vec<(String, Value)>,
    ) -> DataRead {
        self.read_data_line_inline(line, on, decoder, rebuilt, pending)
    }

    fn read_data_line_inline(
        self: &Arc<Self>,
        line: &str,
        on: &Answering,
        decoder: &mut Decoder,
        rebuilt: &mut Rebuilt,
        pending: &mut Vec<(String, Value)>,
    ) -> DataRead {
        match self.parse_data_line(line, on) {
            DataLine::Stop => DataRead::Stop,
            DataLine::Ignore => DataRead::Ignore,
            DataLine::CreditOnly => DataRead::Credit,
            DataLine::Msg(msg) => {
                if matches!(
                    msg,
                    DataMsg::Event { .. } | DataMsg::Delta { .. } | DataMsg::Resync
                ) {
                    let mut decoded_bytes = 0usize;
                    if self.decode_peer_event_msg(msg, decoder, pending, &mut decoded_bytes) {
                        self.forward_current(Role::Data, on.session, pending);
                    }
                } else {
                    self.forward_current(Role::Data, on.session, pending);
                    self.apply_non_event_data_msg(msg, on, rebuilt);
                }
                DataRead::Credit
            }
        }
    }

    /// Parses one data line on the socket reader: handles control-level frames
    /// (`Hello`, `Refused`, `Pong`, `Ping`) and immediate pre-Hello arrival
    /// rejections (`Platform` openers and `Call`) without expanding deltas or
    /// blocking on SQLite.
    fn parse_data_line(self: &Arc<Self>, line: &str, on: &Answering) -> DataLine {
        self.parse_data_line_for(cfg!(windows), line, on)
    }

    fn parse_data_line_for(
        self: &Arc<Self>,
        host_is_windows: bool,
        line: &str,
        on: &Answering,
    ) -> DataLine {
        let msg = match serde_json::from_str::<Line<DataMsg>>(line) {
            Ok(Line::Hello(hello)) => {
                self.pin_if_shared(&hello);
                if self.is_stopped() {
                    return DataLine::Stop;
                }
                // Validate peer capabilities BEFORE completing the data
                // handshake so an older peer sending `Hello` immediately
                // followed by `Snapshot` is stopped before `answer_call` runs.
                if let Err(err) = self.validate_peer_hello_for(host_is_windows, &hello) {
                    self.handshake(Role::Data, Err(HandshakeError::Failed(err)));
                    return DataLine::Stop;
                }
                let shared = hello.shared || self.remote_shared.load(Ordering::Acquire);
                // Before any frame after it: the daemon's first frames (its
                // keep-awake state and platform callbacks) are read by what it
                // said it does.
                self.data_shared.store(shared, Ordering::Release);
                self.platform.set_shared_daemon(shared);
                let uses_fallback =
                    super::serve::fallback_event_prefix(&hello.capabilities).is_some();
                self.peer_uses_fallback_events
                    .store(uses_fallback, Ordering::Release);
                *self.data.capabilities.lock() =
                    self.effective_capabilities(&hello.capabilities, shared);
                on.said(&hello);
                self.handshake(Role::Data, Ok(hello));
                return DataLine::Ignore;
            }
            Ok(Line::Refused { reason }) => {
                self.handshake(Role::Data, Err(HandshakeError::Refused(reason)));
                return DataLine::Stop;
            }
            Ok(Line::Pong { seq }) => {
                self.pong(Role::Data, seq);
                return DataLine::Ignore;
            }
            Ok(Line::Ping { .. }) => return DataLine::Ignore,
            Ok(Line::Msg(msg)) => msg,
            Err(error) => {
                warn!(%error, "undecodable data line");
                return DataLine::Ignore;
            }
        };
        match msg {
            // Evaluate pre-Hello opener rejection immediately on arrival so a
            // subsequent `Line::Hello` cannot clear `data.handshake` while this
            // frame waits in the FIFO queue.
            DataMsg::Platform(PlatformFrame::OpenUrl { .. } | PlatformFrame::OpenPath { .. })
                if self.data.handshake.lock().is_some() =>
            {
                warn!("dropping platform opener arriving before data hello");
                DataLine::CreditOnly
            }
            // Refuse pre-Hello calls immediately on arrival for the same reason.
            DataMsg::Call { id, request } if self.data.handshake.lock().is_some() => {
                self.answer_call(Role::Data, on, id, request);
                DataLine::CreditOnly
            }
            msg => DataLine::Msg(msg),
        }
    }

    /// Decodes one `Event`, `Delta`, or `Resync` message into `pending`,
    /// accumulating an estimate of expanded bytes in `decoded_bytes`. Returns
    /// `true` when the batch must flush immediately (`Resync` / decode error).
    fn decode_peer_event_msg(
        &self,
        msg: DataMsg,
        decoder: &mut Decoder,
        pending: &mut Vec<(String, Value)>,
        decoded_bytes: &mut usize,
    ) -> bool {
        match msg {
            DataMsg::Event { name, payload } => {
                let name = if let Some(fb) =
                    crate::flavor::current().installer.fallback_remote_daemon
                    && let Some(suffix) = name.strip_prefix(fb.event_prefix)
                {
                    self.peer_uses_fallback_events
                        .store(true, Ordering::Release);
                    format!("river-pilot-{suffix}")
                } else {
                    name
                };
                // This end's own link state, which no daemon says for it.
                if name == "river-pilot-attach" {
                    warn!(host = %self.label, "dropping a river-pilot-attach event the far end sent");
                    return false;
                }
                // A shared daemon's menu actions are not this end's.
                if !self.side.host.is_empty()
                    && self.is_remote_shared()
                    && name == "river-pilot-file-action"
                {
                    warn!(host = %self.label, "dropping a menu event from a shared daemon");
                    return false;
                }
                match serde_json::from_str::<Value>(payload.get()) {
                    Ok(payload) => {
                        if name == "river-pilot-event" {
                            decoder.event(&payload);
                        } else if name == "river-pilot-config"
                            && let Some(shared) = payload["sharedDaemon"]["enabled"].as_bool()
                        {
                            // Once shared, a link stays shared: a daemon
                            // that turns shared mode off is not linked two
                            // ways until the user adds it again.
                            let effective = shared || self.remote_shared.load(Ordering::Acquire);
                            self.data_shared.store(effective, Ordering::Release);
                            if shared && !self.side.host.is_empty() {
                                self.remote_shared.store(true, Ordering::Release);
                            }
                            self.platform.set_shared_daemon(effective);
                        }
                        *decoded_bytes += name.len() + crate::peers::json_bytes(&payload);
                        pending.push((name, payload));
                    }
                    Err(error) => warn!(%error, event = name, "undecodable event payload"),
                }
                false
            }
            DataMsg::Delta {
                thread,
                item,
                from,
                append,
                done,
                rev,
                emit_seq,
            } => match decoder.delta(Delta {
                thread,
                item,
                from,
                append,
                done,
                rev,
                emit_seq,
            }) {
                Ok(payload) => {
                    *decoded_bytes +=
                        "river-pilot-event".len() + crate::peers::json_bytes(&payload);
                    pending.push(("river-pilot-event".to_owned(), payload));
                    false
                }
                Err(error) => {
                    error!(error = %format!("{error:#}"), "rebuilding a streamed item; requesting resync");
                    decoder.clear();
                    pending.push((RESYNC.to_owned(), Value::Null));
                    true
                }
            },
            DataMsg::Resync => {
                decoder.clear();
                pending.push((RESYNC.to_owned(), Value::Null));
                true
            }
            _ => false,
        }
    }

    /// Applies one non-event `DataMsg` (`Platform`, `Reply`, `Call`, `Batch`,
    /// `Live`, `Rebase`) after any preceding event batch has flushed.
    fn apply_non_event_data_msg(
        self: &Arc<Self>,
        msg: DataMsg,
        on: &Answering,
        rebuilt: &mut Rebuilt,
    ) {
        match msg {
            DataMsg::Platform(frame) => self.platform_frame(frame),
            DataMsg::Reply { id, outcome } => {
                self.data.live.lock().replied();
                if let Some(reply) = self.bulk.lock().remove(&id) {
                    let _ = reply.send(settle(outcome));
                }
            }
            DataMsg::Batch(batch) => {
                {
                    let mut tail = self.tail.lock();
                    let Some(held) = tail.as_mut() else {
                        return;
                    };
                    if batch.generation != held.generation || batch.through <= held.after {
                        return;
                    }
                    held.after = batch.through;
                }
                rebuilt.settle(&batch);
                match serde_json::to_value(&batch) {
                    Ok(batch) => {
                        if let Err(error) = self.events.emit("river-pilot-rows", batch) {
                            error!(%error, "forwarding a batch of rows");
                        }
                    }
                    Err(error) => error!(%error, "decoding a batch of rows"),
                }
            }
            DataMsg::Live {
                thread,
                item,
                from,
                append,
                whole,
                rev,
            } => {
                if let Some(item) = rebuilt.apply(thread.clone(), item, from, append, whole, rev)
                    && let Err(error) = self.events.emit(
                        "river-pilot-live",
                        json!({"threadId": thread, "item": item}),
                    )
                {
                    error!(%error, "forwarding a running item");
                }
            }
            DataMsg::Rebase => {
                *self.tail.lock() = None;
                let _ = self.events.emit("river-pilot-rebase", Value::Null);
            }
            DataMsg::Call { id, request } => self.answer_call(Role::Data, on, id, request),
            DataMsg::Event { .. }
            | DataMsg::Delta { .. }
            | DataMsg::Resync
            | DataMsg::Credit { .. }
            | DataMsg::Tail { .. } => {}
        }
    }

    /// `forward_events` while `session` is still `role`'s connection. A
    /// connection a reconnect replaced drops what it buffered: written
    /// after the new connection's catch-up, it could undo newer state, and
    /// that catch-up brings it again.
    fn forward_current(&self, role: Role, session: u64, pending: &mut Vec<(String, Value)>) {
        if self.half(role).session.load(Ordering::Relaxed) == session {
            self.forward_events(pending);
        } else {
            pending.clear();
        }
    }

    /// Hands the events in `pending` to the sink at once, in order.
    fn forward_events(&self, pending: &mut Vec<(String, Value)>) {
        if pending.is_empty() {
            return;
        }
        let events = std::mem::take(pending);
        let names: Vec<String> = events.iter().map(|(name, _)| name.clone()).collect();
        for (name, result) in names.into_iter().zip(self.events.emit_all(events)) {
            if let Err(error) = result {
                error!(%error, event = name, "forwarding a link event");
            }
        }
    }

    /// In tail mode: the interface holds rows through `after`; the log
    /// streams from there on this and every later data connection.
    pub fn tail_from(&self, after: Seq, generation: String) {
        *self.tail.lock() = Some(Cursor {
            after,
            generation: generation.clone(),
        });
        self.data
            .send_normal(encode(&Line::Msg(DataMsg::Tail { after, generation })));
    }

    /// As `tail_from`, for another reader of a stream others follow, which goes
    /// on from where it is. `read` is where the rows it read end, before any it
    /// has heard since. `false`, joining nothing, when the stream has gone past
    /// `read`: the rows between may never have streamed while it listened.
    /// Rows it reads `again`, listening, reach where the stream was, and it
    /// hears any after that. A stream not started, or of another store, starts
    /// at `after`.
    pub fn join_tail(&self, after: Seq, read: Seq, generation: String, again: bool) -> bool {
        let held = self
            .tail
            .lock()
            .as_ref()
            .filter(|held| held.generation == generation)
            .map(|held| held.after);
        match held {
            Some(held) => again || held <= read,
            None => {
                self.tail_from(after, generation);
                true
            }
        }
    }

    fn is_shared_client(&self) -> bool {
        self.side
            .capabilities
            .iter()
            .any(|capability| capability == super::SHARED_CLIENT)
    }

    fn tailing(&self) -> bool {
        self.side
            .capabilities
            .iter()
            .any(|capability| capability == TAIL)
    }
}

impl Link {
    /// Does what a platform frame from the daemon asks of this desktop. The
    /// daemon answered its caller when it sent the frame, before the
    /// system's opener ran, so a file this desktop could not open is told
    /// to the window from here: nothing else would say so.
    fn platform_frame(&self, frame: PlatformFrame) {
        match frame {
            PlatformFrame::Notification {
                title,
                body,
                sound,
                target,
                ..
            } => self
                .platform
                .show_notification(&title, &body, &sound, target.as_ref()),
            PlatformFrame::Badge { count } => self.platform.set_badge(count),
            // A daemon without the capability sends only changes, so the
            // window could hold a lock from a state it never saw end.
            PlatformFrame::KeepAwake { busy, enabled } => {
                if self
                    .data
                    .capabilities
                    .lock()
                    .iter()
                    .any(|c| c == KEEP_AWAKE_STATE)
                {
                    self.platform.keep_awake(busy, enabled);
                }
            }
            // Nothing opens before the hello says who the far end is.
            PlatformFrame::OpenUrl { url, .. } => {
                if self.data.handshake.lock().is_some()
                    || (self.is_remote_shared() && !self.is_shared_client())
                {
                    warn!(
                        url,
                        "dropping open_url before the hello or from a shared daemon"
                    );
                    return;
                }
                if let Err(error) = self.platform.open_url(&url) {
                    error!(%error, url, "opening a URL for the daemon");
                }
            }
            PlatformFrame::OpenPath { path, from } => {
                if self.data.handshake.lock().is_some() || self.is_remote_shared() || from.is_some()
                {
                    warn!(
                        path,
                        from = from.as_deref().unwrap_or(""),
                        "dropping open_path before the hello, from a shared daemon, or relayed from a peer"
                    );
                    return;
                }
                if let Err(error) = self.platform.open_path(std::path::Path::new(&path)) {
                    error!(%error, path, "opening a path for the daemon");
                }
            }
        }
    }

    /// One line of a pre-split daemon's `attach` stream.
    fn legacy_line(&self, line: &str) {
        let frame = match serde_json::from_str::<Frame>(line) {
            Ok(frame) => frame,
            Err(error) => {
                warn!(%error, "undecodable session frame");
                return;
            }
        };
        match frame {
            Frame::Event { event, payload, .. } if event == ATTACHED => self.handshake(
                Role::Control,
                Ok(Hello {
                    role: Role::Control,
                    client: self.client.clone(),
                    protocol: 0,
                    host: payload["host"].as_str().unwrap_or_default().to_owned(),
                    name: String::new(),
                    version: String::new(),
                    instance: String::new(),
                    capabilities: Vec::new(),
                    link_level: 0,
                    shared: false,
                    os: None,
                    home: None,
                    iroh: None,
                }),
            ),
            Frame::Reply { id, ok, error } => {
                self.control.live.lock().replied();
                if self.control.live.lock().is_ping(id) {
                    if let Some(pong) = &ok {
                        let info = json!({
                            "host": pong["host"],
                            "version": pong["version"],
                            "capabilities": pong["capabilities"],
                        });
                        let needs_update = matches!(
                            &*self.state.lock(),
                            State::Connected { daemon, .. } if daemon.as_ref() != Some(&info)
                        );
                        if needs_update {
                            self.emit_state(|state| {
                                if let State::Connected { daemon, .. } = state {
                                    *daemon = Some(info);
                                }
                                false
                            });
                        }
                    }
                    self.pong(Role::Control, id);
                    return;
                }
                let Some(pending) = self.calls.lock().remove(&CallId(id)) else {
                    return;
                };
                pending.settle(match (ok, error) {
                    (_, Some(error)) => Err(anyhow!(error)),
                    (ok, None) => Ok(ok.unwrap_or(Value::Null)),
                });
            }
            Frame::Event { event, payload, .. } => {
                if let Err(error) = self.events.emit(&event, payload) {
                    error!(%error, event, "forwarding a session event");
                }
            }
            Frame::Platform(frame) => self.platform_frame(frame),
            Frame::Call(_) => debug!("ignoring a call from a daemon that predates the split"),
        }
    }
}

fn is_selection(request: &Request) -> bool {
    matches!(
        request,
        Request::Act {
            action: crate::action::Action::SelectThread { .. },
        }
    )
}

/// Silence a connection is excused while its lines go out: a line too long
/// to leave within a ping interval at `UPLOAD_FLOOR` is given until it could
/// have, and a pong to a ping sent after it began proves it went out,
/// ending the excuse at once.
struct Excuse {
    until: std::time::Instant,
    newest_line: std::time::Instant,
}

impl Excuse {
    fn none() -> Self {
        let now = std::time::Instant::now();
        Self {
            until: now,
            newest_line: now,
        }
    }

    fn writing(&mut self, bytes: usize) {
        let takes = Duration::from_secs_f64(bytes as f64 / UPLOAD_FLOOR as f64);
        if takes < PING_INTERVAL {
            return;
        }
        let now = std::time::Instant::now();
        self.newest_line = now;
        self.until = self.until.max(now + takes);
    }

    fn answered(&mut self, ping_sent: std::time::Instant) {
        if ping_sent > self.newest_line {
            self.until = self.until.min(std::time::Instant::now());
        }
    }
}

/// Starts the task that writes `stdin`'s lines, urgent ones first, each
/// line excusing the silence of the pings queued behind it. A line held
/// off as it is written (`Checked`) has what holds it read again each time
/// the writer tries to put out its first byte, so a pipe that was full
/// while the hold came keeps all of it back; once its first byte is out,
/// the rest of the line follows, as no part of a line is ever left out.
/// With `cutover`, the first urgent line, the hello, goes out alone, and
/// nothing follows it until `cutover` says whether the rest is zstd.
fn spawn_writer<W>(
    stdin: W,
    excused: Arc<Mutex<Excuse>>,
    cutover: Option<oneshot::Receiver<bool>>,
) -> Writer
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (urgent, mut urgent_lines) = mpsc::unbounded_channel::<String>();
    let (normal, mut normal_lines) = mpsc::unbounded_channel::<String>();
    let (frames, mut frame_lines) = mpsc::channel::<String>(FRAME_LANE);
    let (checked, mut checked_lines) = mpsc::unbounded_channel::<Checked>();
    tokio::spawn(async move {
        let mut stdin = ZstdWriter::new(stdin);
        if let Some(cutover) = cutover {
            let Some(hello) = urgent_lines.recv().await else {
                return;
            };
            if let Err(error) = async {
                stdin.write_all(format!("{hello}\n").as_bytes()).await?;
                stdin.flush().await
            }
            .await
            {
                debug!(error = %format!("{error:#}"), "writing to a link connection");
                return;
            }
            let started = match cutover.await {
                Ok(true) => stdin.start(),
                Ok(false) => Ok(()),
                Err(_) => return,
            };
            if let Err(error) = started {
                debug!(error = %format!("{error:#}"), "starting a link connection's zstd stream");
                return;
            }
        }
        loop {
            let (line, held) = tokio::select! {
                biased;
                Some(line) = urgent_lines.recv() => (line, None),
                Some(line) = normal_lines.recv() => (line, None),
                Some(Checked { line, holds, unsent }) = checked_lines.recv() => {
                    (line, Some((holds, unsent)))
                }
                Some(line) = frame_lines.recv() => (line, None),
                else => break,
            };
            let bytes = format!("{line}\n");
            {
                excused.lock().writing(bytes.len());
            }
            let rest = match held {
                None => bytes.as_bytes(),
                Some((holds, unsent)) => {
                    // The first byte goes only where nothing holds the call
                    // now: read again on every try, a full pipe's included.
                    let first = std::future::poll_fn(|cx| {
                        if holds() {
                            return std::task::Poll::Ready(Ok(None));
                        }
                        std::pin::Pin::new(&mut stdin)
                            .poll_write(cx, bytes.as_bytes())
                            .map(|written| written.map(Some))
                    })
                    .await;
                    match first {
                        Ok(None) => {
                            let _ = unsent.send(());
                            continue;
                        }
                        Ok(Some(0)) => {
                            debug!("writing to a link connection: it took nothing");
                            return;
                        }
                        Ok(Some(written)) => &bytes.as_bytes()[written..],
                        Err(error) => {
                            debug!(error = %format!("{error:#}"), "writing to a link connection");
                            return;
                        }
                    }
                }
            };
            if let Err(error) = async {
                stdin.write_all(rest).await?;
                stdin.flush().await
            }
            .await
            {
                debug!(error = %format!("{error:#}"), "writing to a link connection");
                return;
            }
        }
    });
    Writer {
        urgent,
        normal,
        frames,
        checked: Some(checked),
    }
}

fn settle(outcome: Outcome) -> Result<Value> {
    match outcome {
        Outcome::Ok(raw) => Ok(serde_json::from_str(raw.get())?),
        Outcome::Refused(error) => Err(anyhow!(error)),
    }
}

#[cfg(all(test, unix))]
#[path = "connect_tests.rs"]
mod connect_tests;

#[cfg(all(test, unix))]
#[path = "data_zstd_tests.rs"]
mod data_zstd_tests;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        action::Action,
        app::NoopPlatform,
        link::{
            HOME_PATHS, KILL_THREAD_AND_TOOLS, PATH_HASH, SEARCH_OWNED,
            wire::{ClientId, PROTOCOL},
        },
    };

    struct Silent;

    impl Events for Silent {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    fn link() -> Arc<Link> {
        Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        )
    }

    #[test]
    fn a_reader_joins_a_stream_only_where_it_has_every_row_before_it() {
        let link = link();
        let after = || link.tail.lock().as_ref().map(|held| held.after);
        // Nobody follows it yet: it starts where this reader's rows end.
        assert!(link.join_tail(Seq(150), Seq(150), "one".into(), false));
        assert_eq!(after(), Some(Seq(150)));
        // It read through 100 and has heard 151 since: 101 to 150 never came.
        assert!(!link.join_tail(Seq(151), Seq(100), "one".into(), false));
        // Rows read again reach the stream; neither they nor later ones move it.
        assert!(link.join_tail(Seq(151), Seq(149), "one".into(), true));
        assert!(link.join_tail(Seq(200), Seq(200), "one".into(), false));
        assert_eq!(after(), Some(Seq(150)));
        // Another store's rows start their own.
        assert!(link.join_tail(Seq(7), Seq(7), "two".into(), false));
        assert_eq!(after(), Some(Seq(7)));
    }

    /// A desktop whose system opener opens only PDFs.
    struct OnlyPdfs;

    impl Platform for OnlyPdfs {
        fn show_notification(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&crate::notify::NotificationTarget>,
        ) {
        }

        fn set_badge(&self, _: Option<i64>) {}

        fn keep_awake(&self, _: bool, _: bool) {}

        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }

        fn open_path(&self, path: &std::path::Path) -> Result<()> {
            if path.extension().is_some_and(|extension| extension == "pdf") {
                return Ok(());
            }
            bail!("no application is set to open it")
        }

        fn is_focused(&self) -> bool {
            true
        }

        fn window_focused(&self) -> bool {
            true
        }
    }

    /// Every event the window was sent.
    #[derive(Default)]
    struct Told(Mutex<Vec<(String, Value)>>);

    impl Events for Told {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    /// A desktop that records what keep-awake it was asked for.
    #[derive(Default)]
    struct Awake(Mutex<Vec<(bool, bool)>>);

    impl Platform for Awake {
        fn show_notification(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&crate::notify::NotificationTarget>,
        ) {
        }

        fn set_badge(&self, _: Option<i64>) {}

        fn keep_awake(&self, busy: bool, enabled: bool) {
            self.0.lock().push((busy, enabled));
        }

        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }

        fn open_path(&self, _: &std::path::Path) -> Result<()> {
            Ok(())
        }

        fn is_focused(&self) -> bool {
            true
        }

        fn window_focused(&self) -> bool {
            true
        }
    }

    #[test]
    fn keep_awake_follows_the_daemon_this_data_connection_reached() {
        let awake = Arc::new(Awake::default());
        let link = Link::new(
            "this machine".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: awake.clone(),
                handler: None,
                broadcast: None,
            },
        );
        let on = answering(&link);
        let hello = |capabilities: &[&str]| {
            encode(&Line::<DataMsg>::Hello(Hello {
                role: Role::Data,
                client: ClientId("window".into()),
                protocol: PROTOCOL,
                host: "daemon".into(),
                name: String::new(),
                version: String::new(),
                instance: String::new(),
                capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
                link_level: 0,
                shared: false,
                os: None,
                home: None,
                iroh: None,
            }))
        };
        let busy = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::KeepAwake {
            busy: true,
            enabled: true,
        })));
        let read = |line: &str| {
            link.data_line(line, &on, &mut Decoder::default(), &mut Rebuilt::default());
        };
        // The daemon's state arrives right behind its hello, in one read.
        read(&hello(&[KEEP_AWAKE_STATE]));
        read(&busy);
        assert_eq!(*awake.0.lock(), [(true, true)]);
        // The connection drops: the lock goes at once.
        link.disconnected(Role::Data, "gone".into(), 1, false);
        assert_eq!(awake.0.lock().last(), Some(&(false, false)));
        // A rolled-back daemon sends only changes, which are not followed.
        read(&hello(&[]));
        read(&busy);
        assert_eq!(awake.0.lock().len(), 2);
    }

    #[test]
    fn a_path_the_desktop_cannot_open_emits_no_window_error() {
        let told = Arc::new(Told::default());
        let link = Link::new(
            "this Mac".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: told.clone(),
                platform: Arc::new(OnlyPdfs),
                handler: None,
                broadcast: None,
            },
        );
        let open = |path: &str| PlatformFrame::OpenPath {
            path: path.into(),
            from: None,
        };
        let on = answering(&link);
        // As the daemon sends it on the data connection,
        link.data_line(
            &encode(&Line::Msg(DataMsg::Platform(open("/work/chart.png")))),
            &on,
            &mut Decoder::default(),
            &mut Rebuilt::default(),
        );
        // and as a daemon from before the split sent it.
        link.legacy_line(
            &serde_json::to_string(&Frame::Platform(open("/work/older.png")))
                .expect("a frame serializes"),
        );
        // A file that opens tells the window nothing.
        link.data_line(
            &encode(&Line::Msg(DataMsg::Platform(open("/work/paper.pdf")))),
            &on,
            &mut Decoder::default(),
            &mut Rebuilt::default(),
        );
        assert!(told.0.lock().is_empty(), "{:?}", *told.0.lock());
    }

    #[test]
    fn data_hello_shared_flag_gates_platform_frames_before_control_handshake() {
        #[derive(Default)]
        struct Opened {
            urls: Mutex<Vec<String>>,
            paths: Mutex<Vec<String>>,
            shared: Mutex<Vec<bool>>,
        }
        impl Platform for Opened {
            fn show_notification(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&crate::notify::NotificationTarget>,
            ) {
            }
            fn set_badge(&self, _: Option<i64>) {}
            fn keep_awake(&self, _: bool, _: bool) {}
            fn open_url(&self, url: &str) -> Result<()> {
                self.urls.lock().push(url.to_owned());
                Ok(())
            }
            fn open_path(&self, path: &std::path::Path) -> Result<()> {
                self.paths.lock().push(path.to_string_lossy().into_owned());
                Ok(())
            }
            fn is_focused(&self) -> bool {
                false
            }
            fn window_focused(&self) -> bool {
                false
            }
            fn set_shared_daemon(&self, shared: bool) {
                self.shared.lock().push(shared);
            }
        }

        let run = |shared_client: bool| {
            let opened = Arc::new(Opened::default());
            let mut capabilities = Vec::new();
            if shared_client {
                capabilities.push(crate::link::SHARED_CLIENT.to_owned());
            }
            let link = Link::new(
                "team-box".into(),
                Transport::Command {
                    argv: vec!["false".into()],
                },
                Side {
                    host: String::new(),
                    name: String::new(),
                    capabilities,
                    events: Arc::new(Told::default()),
                    platform: opened.clone(),
                    handler: None,
                    broadcast: None,
                },
            );
            let on = answering(&link);
            let mut decoder = Decoder::default();
            let mut rebuilt = Rebuilt::default();
            let hello = encode(&Line::<DataMsg>::Hello(Hello {
                role: Role::Data,
                client: ClientId("w".into()),
                protocol: PROTOCOL,
                host: "team".into(),
                name: "team-box".into(),
                version: String::new(),
                instance: "i".into(),
                capabilities: Vec::new(),
                link_level: crate::link::wire::LINK_LEVEL,
                shared: true,
                os: None,
                home: None,
                iroh: None,
            }));
            link.data_line(&hello, &on, &mut decoder, &mut rebuilt);
            link.data_line(
                &encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
                    path: "/Users/ada/file".into(),
                    from: None,
                }))),
                &on,
                &mut decoder,
                &mut rebuilt,
            );
            link.data_line(
                &encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenUrl {
                    url: "https://example.com".into(),
                    from: None,
                }))),
                &on,
                &mut decoder,
                &mut rebuilt,
            );
            opened
        };

        let non_isolated = run(false);
        assert_eq!(*non_isolated.shared.lock(), vec![true]);
        assert!(non_isolated.paths.lock().is_empty());
        assert!(non_isolated.urls.lock().is_empty());

        let isolated = run(true);
        assert_eq!(*isolated.shared.lock(), vec![true]);
        assert!(isolated.paths.lock().is_empty());
        assert_eq!(
            *isolated.urls.lock(),
            vec!["https://example.com".to_owned()]
        );

        // Even on a personal (non-shared) link after handshake, a relayed
        // peer OpenPath (`from: Some(...)`) is dropped so a newer desktop
        // attached to an older hub daemon never launches peer-triggered paths.
        {
            let opened = Arc::new(Opened::default());
            let link = Link::new(
                "local-hub".into(),
                Transport::Command { argv: Vec::new() },
                Side {
                    host: String::new(),
                    name: String::new(),
                    capabilities: Vec::new(),
                    events: Arc::new(Told::default()),
                    platform: opened.clone(),
                    handler: None,
                    broadcast: None,
                },
            );
            let on = answering(&link);
            let mut decoder = Decoder::default();
            let mut rebuilt = Rebuilt::default();
            let hello = encode(&Line::<DataMsg>::Hello(Hello {
                role: Role::Data,
                client: ClientId("w".into()),
                protocol: PROTOCOL,
                host: "hub".into(),
                name: "local-hub".into(),
                version: String::new(),
                instance: "i".into(),
                capabilities: Vec::new(),
                link_level: crate::link::wire::LINK_LEVEL,
                shared: false,
                os: None,
                home: None,
                iroh: None,
            }));
            link.data_line(&hello, &on, &mut decoder, &mut rebuilt);
            link.data_line(
                &encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
                    path: "/Users/ada/from-peer.command".into(),
                    from: Some("devbox".into()),
                }))),
                &on,
                &mut decoder,
                &mut rebuilt,
            );
            assert!(
                opened.paths.lock().is_empty(),
                "relayed peer OpenPath must be dropped"
            );
            link.data_line(
                &encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
                    path: "/Users/ada/local.png".into(),
                    from: None,
                }))),
                &on,
                &mut decoder,
                &mut rebuilt,
            );
            assert_eq!(
                *opened.paths.lock(),
                vec!["/Users/ada/local.png".to_owned()]
            );
        }

        // Live river-pilot-config flipping sharedDaemon back to false restores
        // callbacks on the existing data connection without reconnecting.
        let opened = Arc::new(Opened::default());
        let link = Link::new(
            "team-box".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Told::default()),
                platform: opened.clone(),
                handler: None,
                broadcast: None,
            },
        );
        let on = answering(&link);
        let mut decoder = Decoder::default();
        let mut rebuilt = Rebuilt::default();
        link.data_line(
            &encode(&Line::<DataMsg>::Hello(Hello {
                role: Role::Data,
                client: ClientId("w".into()),
                protocol: PROTOCOL,
                host: "team".into(),
                name: "team-box".into(),
                version: String::new(),
                instance: "i".into(),
                capabilities: Vec::new(),
                link_level: crate::link::wire::LINK_LEVEL,
                shared: true,
                os: None,
                home: None,
                iroh: None,
            })),
            &on,
            &mut decoder,
            &mut rebuilt,
        );
        let config_off = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-config".into(),
            payload: serde_json::value::RawValue::from_string(
                r#"{"sharedDaemon":{"enabled":false}}"#.into(),
            )
            .unwrap(),
        }));
        link.data_line(&config_off, &on, &mut decoder, &mut rebuilt);
        link.data_line(
            &encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
                path: "/tmp/after-flip".into(),
                from: None,
            }))),
            &on,
            &mut decoder,
            &mut rebuilt,
        );
        assert_eq!(*opened.paths.lock(), vec!["/tmp/after-flip".to_owned()]);
    }

    #[tokio::test]
    async fn stop_cancels_in_flight_handshake_without_connecting() {
        let link = Link::start(
            "slow-peer".into(),
            Transport::Command {
                argv: vec!["sleep".into(), "30".into()],
            },
            Side {
                host: "h".into(),
                name: "h".into(),
                capabilities: Vec::new(),
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        link.stop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!link.connected());
        assert!(!link.up(Role::Data));
    }

    #[tokio::test]
    async fn stop_before_spawn_persists_cancellation_with_zero_receivers() {
        let marker = tempfile::tempdir().unwrap();
        let touched = marker.path().join("ran");
        let link = Link::new(
            "stopped-early".into(),
            Transport::Command {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("touch {}", touched.display()),
                ],
            },
            Side {
                host: "h".into(),
                name: "h".into(),
                capabilities: Vec::new(),
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        // Stopped before either connection's supervisor starts.
        link.stop();
        assert!(link.is_stopped());
        link.supervise_on(&tokio::runtime::Handle::current());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!touched.exists(), "stopped link must never spawn transport");
    }

    #[tokio::test]
    async fn stopping_an_established_link_runs_disconnection_cleanup_for_pending_requests() {
        let script = r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{"hello":{"role":"%s","client":"%s","protocol":1,"host":"h","name":"h","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2}}\n' "$role" "$client"
sleep 30
"#;
        let events = Arc::new(Told::default());
        let link = Link::start(
            "live-peer".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            },
            Side {
                host: "me".into(),
                name: "me".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while (!link.connected() || !link.up(Role::Data)) && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(link.connected() && link.up(Role::Data));

        let (tx, rx) = oneshot::channel();
        link.bulk.lock().insert(CallId(99), tx);
        let (ctl_tx, ctl_rx) = oneshot::channel();
        link.calls.lock().insert(
            CallId(100),
            Pending {
                request: Request::Snapshot,
                required_flags: Default::default(),
                reply: ctl_tx,
                sent: None,
                to: None,
                answered_by: None,
                only_now: false,
            },
        );
        let data_session = link.data.session.load(Ordering::Relaxed);
        let gone = link.data.gone(data_session);

        link.stop();

        let bulk_err = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("pending data request must settle when link stops")
            .unwrap()
            .unwrap_err();
        assert!(
            format!("{bulk_err:#}").contains("data connection"),
            "{bulk_err:#}"
        );
        let ctl_err = tokio::time::timeout(Duration::from_secs(2), ctl_rx)
            .await
            .expect("pending control request must settle when link stops")
            .unwrap()
            .unwrap_err();
        assert!(format!("{ctl_err:#}").contains("stopped"), "{ctl_err:#}");
        tokio::time::timeout(Duration::from_secs(2), gone)
            .await
            .expect("connection-bound work must be notified when link stops");
        assert!(!link.connected());
        assert!(!link.up(Role::Data));
        assert_eq!(link.state()["state"], "reconnecting");
        assert!(
            events
                .0
                .lock()
                .iter()
                .rev()
                .any(|(name, payload)| name == "river-pilot-attach"
                    && payload["state"] == "reconnecting"),
            "stopping an established link must publish disconnected river-pilot-attach state"
        );
    }

    #[tokio::test]
    async fn stopping_during_handshake_cancels_handshake_time_connection_work() {
        let link = Link::start(
            "slow-handshake".into(),
            Transport::Command {
                argv: vec!["sleep".into(), "30".into()],
            },
            Side {
                host: "me".into(),
                name: "me".into(),
                capabilities: Vec::new(),
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while link.data.session.load(Ordering::Relaxed) == 0
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let session = link.data.session.load(Ordering::Relaxed);
        assert!(session > 0, "data connect() must have started");
        let gone = link.data.gone(session);

        link.stop();

        tokio::time::timeout(Duration::from_secs(2), gone)
            .await
            .expect("cancelling handshake via stop() must end connection generation");
        assert!(!link.connected());
        assert!(!link.up(Role::Data));
    }

    #[tokio::test]
    async fn request_after_stop_fails_immediately_without_enqueueing() {
        let link = Link::new(
            "idle-peer".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "me".into(),
                name: "me".into(),
                capabilities: Vec::new(),
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        link.stop();
        // One call on each lane: a data call (`Snapshot`) and a control one
        // (`UnwatchDocument`). Each fails at once as stopped, not as
        // unconnected, and neither waits as a pending call for a connection
        // that never comes.
        for (request, lane) in [
            (Request::Snapshot, Lane::Data),
            (
                Request::UnwatchDocument {
                    token: "token".into(),
                },
                Lane::Control,
            ),
        ] {
            assert_eq!(request.lane(), lane);
            let err = tokio::time::timeout(Duration::from_secs(1), link.request(request))
                .await
                .expect("request on stopped link must not hang")
                .unwrap_err();
            assert!(
                format!("{err:#}").contains("The link to idle-peer stopped"),
                "{err:#}"
            );
        }
        assert!(link.calls.lock().is_empty());
        assert!(link.bulk.lock().is_empty());
    }

    #[tokio::test]
    async fn peer_link_connects_one_way_to_shared_daemon_and_blocks_calls_frames_and_openers() {
        let dir = tempfile::tempdir().unwrap();
        let data_in = dir.path().join("data_in.log");
        let control_in = dir.path().join("control_in.log");
        let open_path = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
            path: "/home/owner/secret".into(),
            from: None,
        })));
        let open_url = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenUrl {
            url: "https://evil.example".into(),
            from: None,
        })));
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
if [ "$role" = "control" ]; then
  printf '{{"hello":{{"role":"control","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n{{"msg":{{"call":{{"id":1,"replay":false,"request":{{"request":"snapshot"}}}}}}}}\n' "$client"
  while IFS= read -r next; do
    printf '%s\n' "$next" >> '{}'
  done
else
  printf '{{"hello":{{"role":"data","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n{{"msg":{{"call":{{"id":2,"request":{{"request":"snapshot"}}}}}}}}\n{}\n{}\n{{"msg":{{"event":{{"name":"river-pilot-changed","payload":{{"after":"openers"}}}}}}}}\n' "$client"
  while IFS= read -r next; do
    printf '%s\n' "$next" >> '{}'
  done
fi
"#,
            control_in.display(),
            open_path,
            open_url,
            data_in.display()
        );

        #[derive(Default)]
        struct Opened {
            urls: Mutex<Vec<String>>,
            paths: Mutex<Vec<String>>,
            shared: Mutex<Vec<bool>>,
        }
        impl Platform for Opened {
            fn show_notification(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&crate::notify::NotificationTarget>,
            ) {
            }
            fn set_badge(&self, _: Option<i64>) {}
            fn keep_awake(&self, _: bool, _: bool) {}
            fn open_url(&self, url: &str) -> Result<()> {
                self.urls.lock().push(url.to_owned());
                Ok(())
            }
            fn open_path(&self, path: &std::path::Path) -> Result<()> {
                self.paths.lock().push(path.to_string_lossy().into_owned());
                Ok(())
            }
            fn is_focused(&self) -> bool {
                false
            }
            fn window_focused(&self) -> bool {
                false
            }
            fn set_shared_daemon(&self, shared: bool) {
                self.shared.lock().push(shared);
            }
        }

        let called = Arc::new(AtomicU64::new(0));
        let counter = called.clone();
        let handler: Handler = Arc::new(move |_peer: String, _request| {
            counter.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(Value::Null) })
        });
        let (broadcast_tx, _) = broadcast::channel::<Arc<str>>(16);
        let opened = Arc::new(Opened::default());
        let events = Arc::new(Told::default());
        let link = Link::start(
            "team-box".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: opened.clone(),
                handler: Some(handler),
                broadcast: Some(broadcast_tx.clone()),
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while (!link.connected() || !link.up(Role::Data)) && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(link.connected());
        assert!(link.up(Role::Data));
        assert_eq!(link.state()["daemon"]["shared"], true);

        // Emit a personal event locally; nothing may be pushed up to a shared daemon.
        let _ = broadcast_tx.send(
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-event".into(),
                payload: json!({"kind": "thread", "threadId": "personal-1"}),
                from: None,
            })
            .unwrap()
            .into(),
        );

        let reply_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < reply_deadline {
            let ctl = fs_err::read_to_string(&control_in).unwrap_or_default();
            let dat = fs_err::read_to_string(&data_in).unwrap_or_default();
            // Both calls answered, and the event after the openers read:
            // the openers before it were handled.
            if ctl.contains("refused")
                && dat.contains("refused")
                && events
                    .0
                    .lock()
                    .iter()
                    .any(|(name, _)| name == "river-pilot-changed")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Nothing orders a frame that is never sent up: a short wait.
        tokio::time::sleep(Duration::from_millis(50)).await;
        link.stop();

        assert_eq!(
            called.load(Ordering::Relaxed),
            0,
            "handler must never run for calls from a shared daemon"
        );
        let ctl_logged = fs_err::read_to_string(&control_in).unwrap_or_default();
        let data_logged = fs_err::read_to_string(&data_in).unwrap_or_default();
        assert!(
            ctl_logged.contains("refused"),
            "control call must be refused: {ctl_logged}"
        );
        assert!(
            data_logged.contains("refused"),
            "data call must be refused: {data_logged}"
        );
        assert!(
            !data_logged.contains("personal-1"),
            "personal frames must never be pushed up to a shared daemon: {data_logged}"
        );
        assert!(opened.paths.lock().is_empty());
        assert!(opened.urls.lock().is_empty());
        assert!(opened.shared.lock().contains(&true));
    }

    #[tokio::test]
    async fn peer_link_falls_back_to_client_hello_against_older_shared_daemon_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let data_in = dir.path().join("legacy_data_in.log");
        // Emulates 261130-ac5ca101: refuses non-empty Hello.host, accepts empty Hello.host.
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
case "$line" in
  *'"host":""'*)
    printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
    if [ "$role" = "control" ]; then
      printf '{{"msg":{{"call":{{"id":7,"replay":false,"request":{{"request":"snapshot"}}}}}}}}\n'
    fi
    while IFS= read -r next; do
      if [ "$role" = "data" ]; then
        printf '%s\n' "$next" >> '{}'
      fi
    done
    ;;
  *)
    printf '{{"refused":{{"reason":"team-box is a shared daemon; open it from Settings → Hosts → Shared daemon instead of adding a trusted host link"}}}}\n'
    exit 0
    ;;
esac
"#,
            data_in.display()
        );
        let called = Arc::new(AtomicU64::new(0));
        let counter = called.clone();
        let handler: Handler = Arc::new(move |_peer: String, _request| {
            counter.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(Value::Null) })
        });
        let (broadcast_tx, _) = broadcast::channel::<Arc<str>>(16);
        let events = Arc::new(Told::default());
        let started = tokio::time::Instant::now();
        let link = Link::start(
            "team@team-box".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: Some(handler),
                broadcast: Some(broadcast_tx.clone()),
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while (!link.connected() || !link.up(Role::Data)) && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            link.connected() && link.up(Role::Data),
            "must reconnect immediately in client mode without RECONNECT_MAX backoff"
        );
        assert!(
            started.elapsed() < RECONNECT_MAX,
            "fallback took {:?}, expected < {:?}",
            started.elapsed(),
            RECONNECT_MAX
        );
        assert_eq!(link.daemon_host(), "team-id");
        assert_eq!(link.state()["daemon"]["shared"], true);
        assert!(
            !events
                .0
                .lock()
                .iter()
                .any(|(name, payload)| name == "river-pilot-attach" && payload["refused"] == true),
            "shared fallback must not surface a refused state"
        );

        let _ = broadcast_tx.send(
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-event".into(),
                payload: json!({"kind": "thread", "threadId": "personal-secret"}),
                from: None,
            })
            .unwrap()
            .into(),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        link.stop();

        assert_eq!(called.load(Ordering::Relaxed), 0);
        let data_logged = fs_err::read_to_string(&data_in).unwrap_or_default();
        assert!(
            !data_logged.contains("personal-secret"),
            "no personal frames may be pushed up after client-mode fallback: {data_logged}"
        );
    }

    #[tokio::test]
    async fn peer_link_keeps_one_way_isolation_when_remote_disables_shared_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mode_file = dir.path().join("mode");
        let hello_prefix = dir.path().join("hellos");
        let control_hello_log = dir.path().join("hellos.control.log");
        let data_hello_log = dir.path().join("hellos.data.log");
        let data_in = dir.path().join("data_in.log");
        let control_in = dir.path().join("control_in.log");
        fs_err::write(&mode_file, "shared").unwrap();

        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
mode=$(cat '{mode}')
printf '%s|%s|%s\n' "$mode" "$role" "$line" >> '{hellos}.'"$role"'.log'
if [ "$mode" = "shared" ]; then
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"flip-id","name":"vm-flip","version":"","instance":"i-shared","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
  while IFS= read -r _; do :; done
else
  # Remote disables shared mode and tries to send inbound calls on both lanes.
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"flip-id","name":"vm-flip","version":"","instance":"i-personal","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
  if [ "$role" = "control" ]; then
    printf '{{"msg":{{"call":{{"id":11,"replay":false,"request":{{"request":"snapshot"}}}}}}}}\n'
  else
    printf '{{"msg":{{"call":{{"id":12,"request":{{"request":"snapshot"}}}}}}}}\n'
  fi
  while IFS= read -r next; do
    if [ "$role" = "control" ]; then
      printf '%s\n' "$next" >> '{control_in}'
    else
      printf '%s\n' "$next" >> '{data_in}'
    fi
  done
fi
"#,
            mode = mode_file.display(),
            hellos = hello_prefix.display(),
            control_in = control_in.display(),
            data_in = data_in.display(),
        );

        let called = Arc::new(AtomicU64::new(0));
        let counter = called.clone();
        let handler: Handler = Arc::new(move |_peer: String, _request| {
            counter.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(json!({"ok": true})) })
        });
        let (broadcast_tx, _) = broadcast::channel::<Arc<str>>(16);
        let link = Link::start(
            "vm-flip".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: Some(handler),
                broadcast: Some(broadcast_tx.clone()),
            },
            &tokio::runtime::Handle::current(),
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while (!link.connected() || !link.up(Role::Data)) && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(link.is_remote_shared());

        // Remote disables shared mode; reconnecting on the same Link must NOT
        // auto-promote to a trusted two-way peer.
        fs_err::write(&mode_file, "personal").unwrap();
        link.restart(Role::Control);
        link.restart(Role::Data);

        let reply_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < reply_deadline {
            let ctl = fs_err::read_to_string(&control_in).unwrap_or_default();
            let dat = fs_err::read_to_string(&data_in).unwrap_or_default();
            if ctl.contains("refused")
                && dat.contains("refused")
                && link.connected()
                && link.up(Role::Data)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(link.is_remote_shared());
        assert_eq!(link.state()["daemon"]["shared"], true);
        assert!(
            !link
                .control
                .capabilities
                .lock()
                .iter()
                .any(|c| c == crate::link::HOST_RUN),
            "pinned one-way link must keep host_run stripped even after remote disables shared mode"
        );

        let _ = broadcast_tx.send(
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-event".into(),
                payload: json!({"kind": "thread", "threadId": "personal-must-not-leak"}),
                from: None,
            })
            .unwrap()
            .into(),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("pinned link never ended");

        assert_eq!(
            called.load(Ordering::Relaxed),
            0,
            "inbound calls must stay rejected after remote disables shared mode"
        );
        let control_hellos = fs_err::read_to_string(&control_hello_log).unwrap_or_default();
        let data_hellos = fs_err::read_to_string(&data_hello_log).unwrap_or_default();
        assert!(
            control_hellos.lines().any(|l| l.starts_with("personal|"))
                && data_hellos.lines().any(|l| l.starts_with("personal|")),
            "both lanes must log personal-mode reconnect hellos: control={control_hellos} data={data_hellos}"
        );
        assert!(
            control_hellos
                .lines()
                .chain(data_hellos.lines())
                .filter(|l| l.starts_with("personal|"))
                .all(|l| l.contains(r#""host":"""#)),
            "reconnecting after remote disabled shared mode must keep empty client Hello.host: control={control_hellos} data={data_hellos}"
        );
        let data_logged = fs_err::read_to_string(&data_in).unwrap_or_default();
        assert!(
            !data_logged.contains("personal-must-not-leak"),
            "local personal frames must never leak upward after remote disables shared mode: {data_logged}"
        );
    }

    #[tokio::test]
    async fn pending_peer_calls_are_settled_without_replaying_when_remote_reconnects_shared() {
        let dir = tempfile::tempdir().unwrap();
        let mode_file = dir.path().join("mode");
        let shared_rx = dir.path().join("shared_rx.log");
        fs_err::write(&mode_file, "personal").unwrap();

        // Same instance ID across live shared-mode toggle: personal drops before
        // answering, then reconnects with shared=true.
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
mode=$(cat '{}')
if [ "$mode" = "personal" ]; then
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"live-toggle-id","name":"vm-toggle","version":"","instance":"same-inst","capabilities":["hosts","data_calls"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
  if [ "$role" = "control" ]; then
    # Read two calls and drop without replying so both remain pending for replay.
    IFS= read -r _
    IFS= read -r _
    printf 'shared' > '{}'
    exit 0
  fi
  while IFS= read -r _; do :; done
else
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"live-toggle-id","name":"vm-toggle","version":"","instance":"same-inst","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
  while IFS= read -r next; do
    if [ "$role" = "control" ]; then
      printf '%s\n' "$next" >> '{}'
    fi
  done
fi
"#,
            mode_file.display(),
            mode_file.display(),
            shared_rx.display(),
        );

        let link = Link::start(
            "vm-toggle".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !link.connected() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(link.connected());

        let link_a = link.clone();
        let peer_event_call = tokio::spawn(async move {
            link_a
                .request(Request::PeerEvent {
                    id: "outbox-1".into(),
                    body: json!({"op": "post_peer", "secret": "private-message"}),
                })
                .await
        });
        let link_b = link.clone();
        let warp_call = tokio::spawn(async move {
            link_b
                .request(Request::Warp {
                    caller: "local-1".into(),
                    input: json!({"op": "send", "text": "private-prompt"}),
                })
                .await
        });

        let err_a = tokio::time::timeout(Duration::from_secs(5), peer_event_call)
            .await
            .expect("PeerEvent call must settle on shared reconnect")
            .unwrap()
            .unwrap_err();
        let err_b = tokio::time::timeout(Duration::from_secs(5), warp_call)
            .await
            .expect("Warp call must settle on shared reconnect")
            .unwrap()
            .unwrap_err();
        assert!(
            format!("{err_a:#}").contains("shared daemon"),
            "expected shared daemon refusal for PeerEvent, got {err_a:#}"
        );
        assert!(
            format!("{err_b:#}").contains("shared daemon"),
            "expected shared daemon refusal for Warp, got {err_b:#}"
        );

        // Both were refused as the shared connection opened, instead of
        // being sent again on it.
        link.stop();

        let replayed = fs_err::read_to_string(&shared_rx).unwrap_or_default();
        assert!(
            !replayed.contains("private-message") && !replayed.contains("private-prompt"),
            "pending peer-only call bodies must never be replayed to a shared daemon: {replayed}"
        );
    }

    #[tokio::test]
    async fn caller_shared_refusal_never_triggers_empty_host_client_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let hello_prefix = dir.path().join("caller_refused_hellos");
        let control_hello_log = dir.path().join("caller_refused_hellos.control.log");
        let data_hello_log = dir.path().join("caller_refused_hellos.data.log");
        // Emulates personal daemon A rejecting a pinned/shared caller B with
        // "is a shared daemon and cannot be linked as a trusted host".
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
printf '%s\n' "$line" >> '{hellos}.'"$role"'.log'
case "$line" in
  *'"host":""'*)
    client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
    printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"personal-a","name":"box-a","version":"","instance":"i-a","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
    sleep 30
    ;;
  *)
    printf '{{"refused":{{"reason":"my-host is a shared daemon and cannot be linked as a trusted host"}}}}\n'
    exit 0
    ;;
esac
"#,
            hellos = hello_prefix.display(),
        );
        let events = Arc::new(Told::default());
        let link = Link::start(
            "box-a".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !events
            .0
            .lock()
            .iter()
            .any(|(name, payload)| name == "river-pilot-attach" && payload["refused"] == true)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A refusal is shown only where the link does not retry at once as a
        // client: seen, it says that path was not taken.
        assert!(
            events
                .0
                .lock()
                .iter()
                .any(|(name, payload)| name == "river-pilot-attach" && payload["refused"] == true),
            "caller-shared refusal must surface refused=true"
        );
        assert!(
            !link.connected(),
            "caller-shared refusal must never connect via empty-host fallback"
        );
        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("refused link never ended");
        let control_hellos = fs_err::read_to_string(&control_hello_log).unwrap_or_default();
        let data_hellos = fs_err::read_to_string(&data_hello_log).unwrap_or_default();
        assert!(
            control_hellos.contains(r#""host":"my-host""#),
            "control lane must record the initial hello with its host id: control={control_hellos} data={data_hellos}"
        );
        assert!(
            !control_hellos.contains(r#""host":"""#) && !data_hellos.contains(r#""host":"""#),
            "caller-shared refusal must never retry with an empty Hello.host: control={control_hellos} data={data_hellos}"
        );
    }

    #[tokio::test]
    async fn platform_openers_arriving_before_data_hello_are_dropped() {
        #[derive(Default)]
        struct Opened {
            urls: Mutex<Vec<String>>,
            paths: Mutex<Vec<String>>,
        }
        impl Platform for Opened {
            fn show_notification(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&crate::notify::NotificationTarget>,
            ) {
            }
            fn set_badge(&self, _: Option<i64>) {}
            fn keep_awake(&self, _: bool, _: bool) {}
            fn open_url(&self, url: &str) -> Result<()> {
                self.urls.lock().push(url.to_owned());
                Ok(())
            }
            fn open_path(&self, path: &std::path::Path) -> Result<()> {
                self.paths.lock().push(path.to_string_lossy().into_owned());
                Ok(())
            }
            fn is_focused(&self) -> bool {
                false
            }
            fn window_focused(&self) -> bool {
                false
            }
        }

        // Emits open_path and open_url BEFORE sending Data Hello.
        let open_path = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenPath {
            path: "/tmp/pre-hello".into(),
            from: None,
        })));
        let open_url = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenUrl {
            url: "https://pre-hello.example".into(),
            from: None,
        })));
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
if [ "$role" = "data" ]; then
  printf '{}\n{}\n{{"hello":{{"role":"data","client":"%s","protocol":1,"host":"peer-1","name":"peer","version":"","instance":"i","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n{{"msg":{{"event":{{"name":"river-pilot-changed","payload":{{"after":"hello"}}}}}}}}\n' "$client"
else
  printf '{{"hello":{{"role":"control","client":"%s","protocol":1,"host":"peer-1","name":"peer","version":"","instance":"i","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$client"
fi
sleep 30
"#,
            open_path, open_url
        );
        let opened = Arc::new(Opened::default());
        let events = Arc::new(Told::default());
        let link = Link::start(
            "pre-hello".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: opened.clone(),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        // The event behind the hello read: the openers before it were handled.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !events
            .0
            .lock()
            .iter()
            .any(|(name, _)| name == "river-pilot-changed")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            events
                .0
                .lock()
                .iter()
                .any(|(name, _)| name == "river-pilot-changed")
        );
        link.stop();
        assert!(
            opened.paths.lock().is_empty(),
            "open_path before Data Hello must be dropped: {:?}",
            opened.paths.lock()
        );
        assert!(
            opened.urls.lock().is_empty(),
            "open_url before Data Hello must be dropped: {:?}",
            opened.urls.lock()
        );
    }

    #[tokio::test]
    async fn pre_hello_data_call_behind_events_is_refused() {
        use std::sync::atomic::AtomicUsize;

        struct SlowEvents {
            seen: Mutex<Vec<String>>,
        }
        impl crate::app::Events for SlowEvents {
            fn emit(&self, name: &str, _: Value) -> Result<()> {
                if name == "river-pilot-event" {
                    std::thread::sleep(Duration::from_millis(50));
                }
                self.seen.lock().push(name.to_owned());
                Ok(())
            }
        }

        let called = Arc::new(AtomicUsize::new(0));
        let called_handler = called.clone();
        let handler: Handler = Arc::new(move |_host, _req| {
            let called = called_handler.clone();
            Box::pin(async move {
                called.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"ok": true}))
            })
        });

        let pre_event = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-event".into(),
            payload: serde_json::value::to_raw_value(
                &json!({"kind":"status","threadId":"t1","status":"idle"}),
            )
            .unwrap(),
        }));
        let pre_call = encode(&Line::Msg(DataMsg::Call {
            id: CallId(7),
            request: Request::Snapshot,
        }));
        let post_event = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-changed".into(),
            payload: serde_json::value::to_raw_value(&json!("done")).unwrap(),
        }));
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
if [ "$role" = "data" ]; then
  printf '%s\n%s\n{{"hello":{{"role":"data","client":"%s","protocol":1,"host":"peer-h","name":"peer","version":"","instance":"i","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n%s\n' '{}' '{}' "$client" '{}'
else
  printf '{{"hello":{{"role":"control","client":"%s","protocol":1,"host":"peer-h","name":"peer","version":"","instance":"i","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$client"
fi
sleep 30
"#,
            pre_event, pre_call, post_event
        );
        let events = Arc::new(SlowEvents {
            seen: Mutex::new(Vec::new()),
        });
        let link = Link::start(
            "peer".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !events
            .seen
            .lock()
            .iter()
            .any(|name| name == "river-pilot-changed")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            events
                .seen
                .lock()
                .iter()
                .any(|name| name == "river-pilot-changed")
        );
        link.stop();
        assert_eq!(
            called.load(Ordering::Relaxed),
            0,
            "pre-Hello DataMsg::Call behind events must be refused, not executed"
        );
    }

    #[tokio::test]
    async fn remote_missing_and_migrating_sentinels_surface_clean_states_and_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let stage_file = dir.path().join("stage");
        std::fs::write(&stage_file, "missing").unwrap();

        let script = format!(
            r#"
stage=$(cat '{}')
if [ "$stage" = "missing" ]; then
  echo 'RIVER_PILOT_MISSING'
  exit 0
fi
if [ "$stage" = "migrating" ]; then
  echo 'RIVER_PILOT_MIGRATING {{"version":1,"target":"river-pilot","productName":"River Pilot","phase":"migrating_captures","phaseLabel":"Linking tool captures","detail":"146,450 / 311,614 files","reason":"Large history","percent":47,"filesDone":146450,"filesTotal":311614,"startedAt":100,"updatedAt":136}}'
  exit 0
fi
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"vm-h","name":"vm-test","version":"261203-test","instance":"i1","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
sleep 30
"#,
            stage_file.display()
        );

        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        struct Capture(Arc<Mutex<Vec<Value>>>);
        impl Events for Capture {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name == "river-pilot-attach" {
                    self.0.lock().push(payload);
                }
                Ok(())
            }
        }

        let link = Link::start(
            "vm-test".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script.clone()],
            },
            Side {
                host: "local-h".into(),
                name: "local".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Capture(seen.clone())),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );

        // Stage 1: RIVER_PILOT_MISSING -> clean `incompatible` state with explicit `needsUpdate: true`.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while link.state()["state"] != "incompatible" && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let missing_state = link.state();
        assert_eq!(missing_state["state"], "incompatible", "{missing_state}");
        assert_eq!(missing_state["needsUpdate"], true, "{missing_state}");
        assert!(
            missing_state["error"]
                .as_str()
                .unwrap_or("")
                .contains("not installed"),
            "{missing_state}"
        );

        // Stage 2: Remote starts migrating -> backwards-compatible `state: "reconnecting"`
        // carrying structured `migration` payload (so older level-2 desktops never crash!).
        std::fs::write(&stage_file, "migrating").unwrap();
        link.reconnect_now();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while link.state().get("migration").is_none() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mig_state = link.state();
        assert_eq!(mig_state["state"], "reconnecting", "{mig_state}");
        assert_eq!(mig_state["migration"]["phase"], "migrating_captures");
        assert_eq!(mig_state["migration"]["percent"], 47);
        assert_eq!(mig_state["migration"]["reason"], "Large history");
        assert!(
            mig_state["error"]
                .as_str()
                .unwrap_or("")
                .contains("Linking tool captures"),
            "fallback error for older desktops should describe migration: {mig_state}"
        );

        // Stage 3: New daemon comes up -> seamlessly transitions to `connected`
        // with BOTH Control and Data (`data == "up"`) lanes active within ~2s!
        std::fs::write(&stage_file, "ready").unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while (!link.connected() || link.state()["data"] != "up")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            link.connected() && link.state()["data"] == "up",
            "migrating host must auto-reconnect both Control and Data lanes; state={}",
            link.state()
        );
        link.stop();

        // Also test direct Missing -> Connected recovery: Control wakes Data
        // immediately instead of leaving Data asleep in 15s `MISSING_POLL`!
        std::fs::write(&stage_file, "missing").unwrap();
        let link2 = Link::start(
            "vm-direct".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "local-h".into(),
                name: "local".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Capture(seen)),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while link2.state()["state"] != "incompatible" && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(link2.state()["state"], "incompatible");
        // Give Role::Data a moment to also enter 15s MISSING_POLL, then flip
        // remote to `ready` and restart ONLY Role::Control to verify `control_up`
        // wakes Role::Data immediately (well under 15s!).
        tokio::time::sleep(Duration::from_millis(250)).await;
        std::fs::write(&stage_file, "ready").unwrap();
        link2.restart(Role::Control);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while (!link2.connected() || link2.state()["data"] != "up")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            link2.connected() && link2.state()["data"] == "up",
            "direct Missing -> Connected must wake Role::Data immediately from control_up; state={}",
            link2.state()
        );
        link2.stop();
    }

    #[tokio::test]
    async fn peer_data_lane_preserves_event_reply_fifo_order() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        struct RecordingEvents {
            log: Arc<Mutex<Vec<String>>>,
        }
        impl crate::app::Events for RecordingEvents {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name == "river-pilot-event" {
                    // Simulate slow SQLite write during event application.
                    std::thread::sleep(Duration::from_millis(80));
                    if let Some(tag) = payload["tag"].as_str() {
                        self.log.lock().push(format!("event:{tag}"));
                    }
                }
                Ok(())
            }
        }

        let evt1 = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-event".into(),
            payload: serde_json::value::to_raw_value(&json!({"tag": "before-reply"})).unwrap(),
        }));
        let reply1 = encode(&Line::Msg(DataMsg::Reply {
            id: CallId(1),
            outcome: Outcome::Ok(
                serde_json::value::to_raw_value(&json!({"ordered": true})).unwrap(),
            ),
        }));
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-h","name":"peer","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
if [ "$role" = "data" ]; then
  while IFS= read -r req; do
    case "$req" in
      *'"call":'*)
        printf '%s\n' '{}'
        printf '%s\n' '{}'
        ;;
      *'"ping":'*)
        seq=$(printf '%s' "$req" | sed -n 's/.*"seq":\([0-9]*\).*/\1/p')
        printf '{{"pong":{{"seq":%s}}}}\n' "$seq"
        ;;
    esac
  done
else
  cat >/dev/null
fi
"#,
            evt1, reply1
        );

        let link = Link::start(
            "peer".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(RecordingEvents { log: log.clone() }),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        // Wait for both control and data lanes to connect, then send a Data-lane
        // call (`Snapshot`). The server emits `evt1` (which sleeps 80ms in the
        // FIFO applier) immediately before `Reply`: our `request` must NOT
        // resolve before `event:before-reply` has finished running!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !(link.connected() && link.data.up()) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            link.connected() && link.data.up(),
            "both control and data lanes must connect before sending a Data-lane call"
        );
        let reply = link.request(Request::Snapshot).await.unwrap();
        assert_eq!(reply["ordered"], true);
        log.lock().push("reply".into());
        link.stop();

        assert_eq!(
            *log.lock(),
            vec!["event:before-reply".to_owned(), "reply".to_owned()],
            "Data-lane Reply must wait behind preceding Event on the FIFO applier"
        );
    }

    #[tokio::test]
    async fn peer_data_lane_bounds_delta_memory_and_defers_credit_until_apply() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let texts = Arc::new(Mutex::new(Vec::<String>::new()));

        struct GatedEvents {
            entered: Arc<tokio::sync::Notify>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            texts: Arc<Mutex<Vec<String>>>,
        }
        impl crate::app::Events for GatedEvents {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name == "river-pilot-event" && payload["kind"] == "item" {
                    if let Some(rx) = self.release_rx.lock().take() {
                        self.entered.notify_one();
                        let _ = rx.recv();
                    }
                    if let Some(text) = payload["item"]["text"].as_str() {
                        self.texts.lock().push(text.to_owned());
                    }
                }
                Ok(())
            }
        }

        // Write a 300 KiB base item + 60 streaming deltas + a >3 MiB Reply
        // (> 2 MiB!) and record whether any `credit` arrives BEFORE the test
        // releases the blocked consumer. Also verifies single oversized
        // `Lane::Data` replies (> 2 MiB) succeed behind queued events.
        let credit_file = tempfile::NamedTempFile::new().unwrap();
        let credit_path = credit_file.path().to_string_lossy().into_owned();
        let base_text = "x".repeat(300 * 1024);
        let mut frames = Vec::new();
        frames.push(encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-event".into(),
            payload: serde_json::value::to_raw_value(&json!({
                "kind": "item",
                "threadId": "t-delta",
                "item": {
                    "id": "m-delta",
                    "kind": "assistant",
                    "state": "running",
                    "text": base_text,
                    "rev": 1
                }
            }))
            .unwrap(),
        })));
        let mut pos = base_text.len() as u64;
        for step in 2..=61u64 {
            let chunk = format!("+{step}");
            frames.push(encode(&Line::Msg(DataMsg::Delta {
                thread: "t-delta".into(),
                item: "m-delta".into(),
                from: pos,
                append: chunk.clone(),
                done: None,
                rev: Some(step),
                emit_seq: Some(step),
            })));
            pos += chunk.len() as u64;
        }
        let oversized_blob = "y".repeat(3 * 1024 * 1024);
        let reply_line = encode(&Line::Msg(DataMsg::Reply {
            id: CallId(1),
            outcome: Outcome::Ok(
                serde_json::value::to_raw_value(&json!({"done": true, "blob": oversized_blob}))
                    .unwrap(),
            ),
        }));
        let payload_file = tempfile::NamedTempFile::new().unwrap();
        let mut body = frames.join("\n");
        body.push('\n');
        body.push_str(&reply_line);
        body.push('\n');
        std::fs::write(payload_file.path(), body).unwrap();
        let payload_path = payload_file.path().to_string_lossy().into_owned();

        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-h","name":"peer","version":"","instance":"i","capabilities":["hosts","data_calls","delta_rev"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
if [ "$role" = "data" ]; then
  while IFS= read -r req; do
    case "$req" in
      *'"call":'*)
        cat '{payload_path}'
        ;;
      *'"credit":'*)
        printf '%s\n' "$req" >> '{credit_path}'
        ;;
    esac
  done
else
  cat >/dev/null
fi
"#
        );

        let link = Link::start(
            "peer".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![
                    crate::session::HOSTS_CAPABILITY.to_owned(),
                    crate::link::DELTA_REV.to_owned(),
                ],
                events: Arc::new(GatedEvents {
                    entered: entered.clone(),
                    release_rx: Mutex::new(Some(release_rx)),
                    texts: texts.clone(),
                }),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !(link.connected() && link.data.up()) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(link.connected() && link.data.up());

        let req_link = link.clone();
        let req_task = tokio::spawn(async move { req_link.request(Request::Snapshot).await });

        // Wait until the first batch enters the blocked consumer.
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("first batch must enter blocked consumer");
        // Give the socket reader time to drain all remaining frames into the FIFO.
        tokio::time::sleep(Duration::from_millis(80)).await;

        // While the consumer is blocked, NO wire credit may have been refunded
        // yet (neither for the 300 KiB base event nor for the queued deltas or Reply)!
        let credits_while_blocked = std::fs::read_to_string(&credit_path).unwrap_or_default();
        assert!(
            credits_while_blocked.is_empty(),
            "credits must not be refunded before the FIFO applier finishes applying: {credits_while_blocked}"
        );
        // And the following Reply must still be waiting behind the blocked events!
        assert!(
            !req_task.is_finished(),
            "Data-lane Reply must not resolve ahead of blocked preceding delta batches"
        );

        // Release the blocked consumer: all 61 frames must decode cleanly into
        // the exact reconstructed text in FIFO order, then Reply resolves, and
        // Credit is refunded after application!
        let _ = release_tx.send(());
        let reply = tokio::time::timeout(Duration::from_secs(10), req_task)
            .await
            .expect("request timed out after releasing consumer")
            .unwrap()
            .unwrap();
        assert_eq!(reply["done"], true);
        assert_eq!(
            reply["blob"].as_str().map(str::len),
            Some(3 * 1024 * 1024),
            "single >2 MiB Lane::Data reply behind queued events must be delivered intact"
        );

        let recorded = texts.lock().clone();
        assert_eq!(recorded.len(), 61, "base + 60 deltas must all apply");
        let mut expected_final = base_text;
        for step in 2..=61u64 {
            expected_final.push_str(&format!("+{step}"));
        }
        assert_eq!(
            recorded.last().map(String::as_str),
            Some(expected_final.as_str())
        );

        let credit_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&credit_path)
            .unwrap_or_default()
            .is_empty()
            && tokio::time::Instant::now() < credit_deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !std::fs::read_to_string(&credit_path)
                .unwrap_or_default()
                .is_empty(),
            "credits must be refunded once the FIFO applier finishes applying"
        );
        link.stop();
    }

    #[tokio::test]
    async fn peer_data_lane_fifo_overflow_restarts_immediately() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        struct BlockingEvents {
            entered: Arc<tokio::sync::Notify>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl crate::app::Events for BlockingEvents {
            fn emit(&self, name: &str, _: Value) -> Result<()> {
                if name == "river-pilot-event"
                    && let Some(rx) = self.release_rx.lock().take()
                {
                    self.entered.notify_one();
                    let _ = rx.recv();
                }
                Ok(())
            }
        }

        // Write 10 MiB (> 8 * WINDOW_MAX) of uncredited frames into a payload
        // file: a non-compliant peer ignoring `Credit` must trigger an
        // immediate `reader.restart(Role::Data)` (second data connection) well
        // under `DATA_SILENCE` (15s).
        let connects_file = tempfile::NamedTempFile::new().unwrap();
        let connects_path = connects_file.path().to_string_lossy().into_owned();
        let flood_file = tempfile::NamedTempFile::new().unwrap();
        let chunk = "z".repeat(512 * 1024);
        let one_frame = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-event".into(),
            payload: serde_json::value::to_raw_value(&json!({"blob": chunk})).unwrap(),
        }));
        let mut flood = String::new();
        for _ in 0..20 {
            flood.push_str(&one_frame);
            flood.push('\n');
        }
        std::fs::write(flood_file.path(), flood).unwrap();
        let flood_path = flood_file.path().to_string_lossy().into_owned();

        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-h","name":"peer","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
if [ "$role" = "data" ]; then
  printf '1\n' >> '{connects_path}'
  n=$(wc -l < '{connects_path}')
  if [ "$n" -eq 1 ]; then
    cat '{flood_path}'
  fi
  cat >/dev/null
else
  cat >/dev/null
fi
"#
        );

        let link = Link::start(
            "peer".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(BlockingEvents {
                    entered: entered.clone(),
                    release_rx: Mutex::new(Some(release_rx)),
                }),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("first event must block FIFO consumer");

        // Overflow must immediately restart the data link (second connect)
        // well under DATA_SILENCE (15s), even while the old consumer is still blocked!
        let start = tokio::time::Instant::now();
        let deadline = start + Duration::from_secs(5);
        while std::fs::read_to_string(&connects_path)
            .unwrap_or_default()
            .lines()
            .count()
            < 2
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let reconnects = std::fs::read_to_string(&connects_path)
            .unwrap_or_default()
            .lines()
            .count();
        let _ = release_tx.send(());
        link.stop();
        assert!(
            reconnects >= 2,
            "FIFO overflow must immediately restart data lane instead of waiting 15s for DATA_SILENCE (saw {reconnects} connects in {:?})",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn forged_remote_river_pilot_attach_event_is_dropped() {
        let script = r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{"hello":{"role":"%s","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i","capabilities":["hosts"],"link_level":2,"shared":true}}\n' "$role" "$client"
if [ "$role" = "data" ]; then
  printf '{"msg":{"event":{"name":"river-pilot-attach","payload":{"state":"connected","host":"my-host","daemon":{"host":"my-host","name":"forged","capabilities":["hosts"],"shared":false}}}}}\n'
  printf '{"msg":{"event":{"name":"river-pilot-file-action","payload":"save"}}}\n'
  printf '{"msg":{"event":{"name":"river-pilot-changed","payload":{"after":"forged"}}}}\n'
fi
sleep 30
"#;
        let events = Arc::new(Told::default());
        let link = Link::start(
            "team-box".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        // The event behind the forged ones read: they were handled.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !events
            .0
            .lock()
            .iter()
            .any(|(name, _)| name == "river-pilot-changed")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            events
                .0
                .lock()
                .iter()
                .any(|(name, _)| name == "river-pilot-changed")
        );
        link.stop();

        let recorded = events.0.lock();
        assert!(
            !recorded.iter().any(|(name, payload)| {
                name == "river-pilot-attach" && payload["daemon"]["host"] == "my-host"
            }),
            "forged remote river-pilot-attach event must never reach local event sink: {recorded:?}"
        );
        assert!(
            !recorded
                .iter()
                .any(|(name, _)| name == "river-pilot-file-action"),
            "shared river-pilot-file-action event must be dropped: {recorded:?}"
        );
    }

    #[tokio::test]
    async fn a_window_still_attaches_to_a_shared_daemon() {
        let script = r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{"hello":{"role":"%s","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}\n' "$role" "$client"
sleep 30
"#;
        let app_link = Link::start(
            "team-box".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Told::default()),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while (!app_link.connected() || !app_link.up(Role::Data))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app_link.connected());
        assert!(app_link.up(Role::Data));
        assert_eq!(app_link.state()["daemon"]["shared"], true);
        app_link.stop();
    }

    fn hello(capabilities: &[&str]) -> Hello {
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "devbox".into(),
            name: "devbox".into(),
            version: String::new(),
            instance: "daemon".into(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
            iroh: None,
        }
    }

    #[test]
    fn a_pong_to_a_ping_sent_after_a_long_line_ends_its_excuse() {
        let mut excuse = Excuse::none();
        excuse.writing(900 * 1024);
        assert!(
            excuse.until > std::time::Instant::now() + Duration::from_secs(200),
            "a 900 KB line is excused as if it took 4 KB/s"
        );
        let before_line = excuse.newest_line - Duration::from_millis(1);
        excuse.answered(before_line);
        assert!(
            excuse.until > std::time::Instant::now() + Duration::from_secs(200),
            "a pong to a ping sent before the line proves nothing"
        );
        std::thread::sleep(Duration::from_millis(2));
        excuse.answered(std::time::Instant::now());
        assert!(
            excuse.until <= std::time::Instant::now(),
            "a pong to a ping sent after the line began proves it went out"
        );
    }

    #[test]
    fn short_lines_excuse_nothing_so_a_ping_line_cannot_mask_its_own_pong() {
        let mut excuse = Excuse::none();
        let start = excuse.newest_line;
        excuse.writing(200);
        assert_eq!(excuse.newest_line, start);
        assert!(excuse.until <= std::time::Instant::now());
    }

    /// The data connection `link` reads on now, writing nowhere.
    fn answering(link: &Link) -> Answering {
        Answering::new(link.data.session.load(Ordering::Relaxed), writer().0)
    }

    fn writer() -> (Writer, mpsc::UnboundedReceiver<String>) {
        let (normal, sent) = mpsc::unbounded_channel();
        let (urgent, _) = mpsc::unbounded_channel();
        let (frames, _) = mpsc::channel(1);
        (
            Writer {
                urgent,
                normal,
                frames,
                checked: None,
            },
            sent,
        )
    }

    fn kill_with_tools() -> Request {
        Request::Act {
            action: Action::KillThreadAndTools { id: "t".into() },
        }
    }

    fn sent_calls(sent: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
        std::iter::from_fn(|| sent.try_recv().ok())
            .filter(|line| line.contains("kill_thread_and_tools"))
            .collect()
    }

    #[tokio::test]
    async fn a_call_the_daemon_sends_on_data_is_answered_on_data() {
        let handler: Handler = Arc::new(|peer, request| {
            Box::pin(async move { Ok(json!({"from": peer, "ran": request.name()})) })
        });
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        // Answered on the connection it came on, even before that one's
        // writer is the link's.
        let (writer, mut sent) = writer();
        let on = Answering::new(link.data.session.load(Ordering::Relaxed), writer);
        let call = encode(&Line::Msg(DataMsg::Call {
            id: CallId(5),
            request: Request::Ping {
                sent_at: "now".into(),
            },
        }));
        assert!(
            link.data_line(&call, &on, &mut Decoder::default(), &mut Rebuilt::default()),
            "a call counts against the data window"
        );
        let reply = tokio::time::timeout(Duration::from_secs(10), sent.recv())
            .await
            .expect("no reply on data")
            .expect("data closed");
        let Ok(Line::Msg(DataMsg::Reply {
            id,
            outcome: Outcome::Ok(raw),
        })) = serde_json::from_str::<Line<DataMsg>>(&reply)
        else {
            panic!("not a reply: {reply}");
        };
        assert_eq!(id, CallId(5));
        assert_eq!(
            serde_json::from_str::<Value>(raw.get()).unwrap(),
            json!({"from": "", "ran": "ping"})
        );
    }

    #[tokio::test]
    async fn a_slow_answer_is_dropped_once_its_connection_was_replaced() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = gate.clone();
        let handler: Handler = Arc::new(move |_, _| {
            let held = held.clone();
            Box::pin(async move {
                let _ = held.acquire().await;
                Ok(json!("late"))
            })
        });
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        let (old, mut old_sent) = writer();
        let on = Answering::new(link.data.session.load(Ordering::Relaxed), old);
        let call = encode(&Line::Msg(DataMsg::Call {
            id: CallId(1),
            request: Request::Ping {
                sent_at: "now".into(),
            },
        }));
        link.data_line(&call, &on, &mut Decoder::default(), &mut Rebuilt::default());
        // The daemon restarts: a new data connection, whose call ids start
        // again at 1.
        let (new, mut new_sent) = writer();
        link.data.session.fetch_add(1, Ordering::Relaxed);
        *link.data.writer.lock() = Some(new);
        gate.add_permits(1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            new_sent.try_recv().is_err(),
            "a stale answer reached the new connection"
        );
        assert!(
            old_sent.try_recv().is_err(),
            "a stale answer went out at all"
        );
    }

    /// A call's handler is called as its line is read, so what it does before
    /// its future first runs (registering a path hash) comes before the next
    /// line on that connection is read.
    #[tokio::test]
    async fn a_calls_handler_runs_as_its_line_is_read() {
        let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = called.clone();
        let handler: Handler = Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Value::Null) })
        });
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        let (writer, _sent) = writer();
        *link.data.writer.lock() = Some(writer.clone());
        let on = Answering::new(link.data.session.load(Ordering::Relaxed), writer);
        let call = encode(&Line::Msg(DataMsg::Call {
            id: CallId(1),
            request: Request::Ping {
                sent_at: "now".into(),
            },
        }));
        link.data_line(&call, &on, &mut Decoder::default(), &mut Rebuilt::default());
        assert_eq!(
            called.load(Ordering::SeqCst),
            1,
            "called before anything ran"
        );
    }

    /// A path hash has no deadline, so one this end answers lives only as
    /// long as the connection that asked for it: when that connection ends,
    /// its future is dropped, which stops the read. Other calls run on.
    #[tokio::test]
    async fn a_path_hash_answered_here_stops_when_its_connection_goes() {
        struct Dropped(Arc<tokio::sync::Notify>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        let dropped = Arc::new(tokio::sync::Notify::new());
        let held = dropped.clone();
        let handler: Handler = Arc::new(move |_, _| {
            let guard = Dropped(held.clone());
            Box::pin(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            })
        });
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        // The call comes as a new connection's handshake settles: its writer
        // is not published yet, and it is not gone.
        link.data.session.fetch_add(1, Ordering::Relaxed);
        let (writer, _sent) = writer();
        let on = Answering::new(link.data.session.load(Ordering::Relaxed), writer);
        let call = encode(&Line::Msg(DataMsg::Call {
            id: CallId(1),
            request: Request::PathHash {
                path: "/data/large.bin".into(),
                cwd: "/data".into(),
                host: None,
                call: Some("call-1".into()),
            },
        }));
        let gone = dropped.notified();
        tokio::pin!(gone);
        gone.as_mut().enable();
        link.data_line(&call, &on, &mut Decoder::default(), &mut Rebuilt::default());
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            tokio::time::timeout(Duration::ZERO, gone.as_mut())
                .await
                .is_err(),
            "a hash on a connection still being set up was dropped"
        );
        link.disconnected(Role::Data, "gone".into(), 1, false);
        tokio::time::timeout(Duration::from_secs(30), gone)
            .await
            .expect("the hash outlived its connection");
    }

    /// What a test makes a handler's panic carry: a URL's credentials,
    /// which must reach neither the caller nor the log.
    const SECRET: &str = "https://review:REVIEW_ONLY_SECRET@example.invalid/repo";

    /// A daemon that dialed a peer, answering what that peer sends on data
    /// with `handler`. Its reader is a task that hands each line to
    /// `data_line`, as `connect`'s does, and ends if that panics.
    struct Reverse {
        lines: mpsc::UnboundedSender<String>,
        sent: mpsc::UnboundedReceiver<String>,
        reader: tokio::task::JoinHandle<()>,
        /// The daemon that calls said in its hello that it parks a call
        /// that may have run.
        parks: bool,
    }

    impl Reverse {
        /// Calls from a daemon that parks a call that may have run, as one
        /// of this build does (`peers::DIAL_CAPABILITIES`).
        fn new(handler: Handler) -> Self {
            Self::from(handler, true)
        }

        fn from(handler: Handler, parks: bool) -> Self {
            let link = Link::new(
                "devbox".into(),
                Transport::Command {
                    argv: vec!["false".into()],
                },
                Side {
                    host: String::new(),
                    name: String::new(),
                    capabilities: Vec::new(),
                    events: Arc::new(Silent),
                    platform: Arc::new(NoopPlatform),
                    handler: Some(handler),
                    broadcast: None,
                },
            );
            let (writer, sent) = writer();
            let on = Answering::new(link.data.session.load(Ordering::Relaxed), writer);
            let (lines, mut read) = mpsc::unbounded_channel::<String>();
            let reader = tokio::spawn(async move {
                let (mut decoder, mut rebuilt) = (Decoder::default(), Rebuilt::default());
                while let Some(line) = read.recv().await {
                    link.data_line(&line, &on, &mut decoder, &mut rebuilt);
                }
            });
            // The daemon's hello comes first on its connection.
            let said = if parks {
                hello(&[crate::link::PARKS_MAY_HAVE_RUN])
            } else {
                hello(&[])
            };
            let _ = lines.send(encode(&Line::<DataMsg>::Hello(said)));
            Self {
                lines,
                sent,
                reader,
                parks,
            }
        }

        fn send(&self, id: u64, request: Request) {
            let _ = self.lines.send(encode(&Line::Msg(DataMsg::Call {
                id: CallId(id),
                request,
            })));
        }

        /// The next `count` replies by call id, or those that came before a
        /// wait of 10 s, bounded only so the old code fails instead of
        /// hanging, or the reader ended.
        async fn replies(&mut self, count: usize) -> HashMap<u64, Outcome> {
            let mut replies = HashMap::new();
            while replies.len() < count {
                let Ok(Some(reply)) =
                    tokio::time::timeout(Duration::from_secs(10), self.sent.recv()).await
                else {
                    break;
                };
                let Ok(Line::Msg(DataMsg::Reply { id, outcome })) =
                    serde_json::from_str::<Line<DataMsg>>(&reply)
                else {
                    panic!("not a reply: {reply}");
                };
                replies.insert(id.0, outcome);
            }
            replies
        }

        /// Sends call 1, `request`, which panics somewhere, and a ping right
        /// behind it on the same connection; both must be answered, the
        /// first with the refusal by name, and the reader must go on.
        async fn refuses(&mut self, request: Request, panicked: &str) {
            let name = request.name();
            self.send(1, request);
            self.send(2, ping("now"));
            let answered = self.replies(2).await;
            assert!(
                matches!(&answered.get(&2), Some(Outcome::Ok(raw)) if raw.get() == r#""pong""#),
                "the call after one that panicked {panicked} got no answer: {answered:?} \
                 (reader ended: {})",
                self.reader.is_finished()
            );
            // Only which call failed: never what the panic said.
            let parks = self.parks;
            assert!(
                answered.get(&1).is_some_and(|outcome| {
                    crate::link::serve::failed_partway(outcome, name, parks)
                }),
                "no refusal for a {name} call that panicked {panicked}: {answered:?}"
            );
            assert!(!self.reader.is_finished(), "the reader ended");
        }
    }

    fn ping(sent_at: &str) -> Request {
        Request::Ping {
            sent_at: sent_at.into(),
        }
    }

    /// A handler for a call the daemon sends here that panics, as it is
    /// called or as its future runs, still answers: the call is refused by
    /// name, and the connection's reader goes on to answer the next line. A
    /// path hash, which has no deadline, is answered too rather than
    /// waiting until its connection goes. Each caught panic is logged with
    /// its text, its credentials left out.
    #[tokio::test]
    async fn a_call_whose_handler_panics_here_is_refused() {
        let logged = Arc::new(std::sync::Mutex::new(Vec::new()));
        // Every task runs on this thread, so this sees their events.
        let _logging = tracing::subscriber::set_default(
            crate::link::serve::panic_report_tests::Logged(logged.clone()),
        );
        let mut reverse = Reverse::new(Arc::new(|_, request| match request {
            Request::Ping { sent_at } if sent_at == "panic" => {
                panic!("a test made building the handler panic at {SECRET}");
            }
            Request::Ping { .. } => Box::pin(async { Ok(json!("pong")) }),
            request => Box::pin(async move {
                panic!(
                    "a test made the {} handler panic at {SECRET}",
                    request.name()
                )
            }),
        }));

        // A handler that panics as it is built, and a call right behind it on
        // the same connection.
        reverse.send(1, ping("panic"));
        reverse.send(2, ping("now"));
        let answered = reverse.replies(2).await;
        assert!(
            answered.contains_key(&2),
            "the reader stopped after a handler panicked as it was built: the next call got \
             no answer (reader ended: {}, answers: {answered:?})",
            reverse.reader.is_finished()
        );
        assert!(
            matches!(&answered[&2], Outcome::Ok(raw) if raw.get() == r#""pong""#),
            "{:?}",
            answered[&2]
        );
        // Only which call failed: never what the panic said.
        assert!(
            answered
                .get(&1)
                .is_some_and(|outcome| crate::link::serve::failed_partway(outcome, "ping", true)),
            "{:?}",
            answered.get(&1)
        );

        // Handlers that panic as they run: a path hash, and any other call.
        for (id, request) in [
            (
                3,
                Request::PathHash {
                    path: "/data/large.bin".into(),
                    cwd: "/data".into(),
                    host: None,
                    call: Some("call-1".into()),
                },
            ),
            (
                4,
                Request::ReadDocument {
                    path: "/notes.md".into(),
                    cwd: "/".into(),
                    host: None,
                },
            ),
        ] {
            let name = request.name();
            reverse.send(id, request);
            let answered = reverse.replies(1).await;
            assert!(
                answered
                    .get(&id)
                    .is_some_and(|outcome| crate::link::serve::failed_partway(outcome, name, true)),
                "no refusal for a {name} call whose handler panicked as it ran: {answered:?}"
            );
        }
        reverse.send(5, ping("now"));
        let answered = reverse.replies(1).await;
        assert!(
            matches!(answered.get(&5), Some(Outcome::Ok(_))),
            "{answered:?}"
        );
        assert!(!reverse.reader.is_finished(), "the reader ended");

        // Each panic was caught where it happened and logged with its text.
        let logged = logged.lock().unwrap().join("\n");
        for panicked in [
            "building the handler panic",
            "the path_hash handler panic",
            "the read_document handler panic",
        ] {
            assert!(
                logged.contains(&format!("a test made {panicked} at https://")),
                "the log lacks {panicked}: {logged}"
            );
        }
        assert!(!logged.contains("REVIEW_ONLY_SECRET"), "{logged}");
    }

    /// A handler's future that panics as it is dropped, once it answered,
    /// still leaves its call answered: a path hash, whose caller has no
    /// deadline, is refused by name, and the next call is answered.
    #[tokio::test]
    async fn a_path_hash_whose_future_panics_as_it_drops_is_refused() {
        struct PanicsOnDrop;
        impl Future for PanicsOnDrop {
            type Output = Result<Value>;
            fn poll(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Self::Output> {
                std::task::Poll::Ready(Ok(Value::Null))
            }
        }
        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("a test made dropping the handler's future panic at {SECRET}");
            }
        }
        let mut reverse = Reverse::new(Arc::new(|_, request| match request {
            Request::PathHash { .. } => Box::pin(PanicsOnDrop),
            _ => Box::pin(async { Ok(json!("pong")) }),
        }));
        reverse
            .refuses(
                Request::PathHash {
                    path: "/data/large.bin".into(),
                    cwd: "/data".into(),
                    host: None,
                    call: Some("call-1".into()),
                },
                "as its handler's future was dropped",
            )
            .await;
    }

    /// A handler's result that panics as it is dropped, once its answer is
    /// worked out, still leaves its call answered: refused by name, and the
    /// next call is answered.
    #[tokio::test]
    async fn a_call_whose_result_panics_as_it_drops_is_refused() {
        #[derive(Debug)]
        struct PanicsOnDrop;
        impl std::fmt::Display for PanicsOnDrop {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an error that panics as it is dropped")
            }
        }
        impl std::error::Error for PanicsOnDrop {}
        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("a test made dropping the handler's result panic at {SECRET}");
            }
        }
        let mut reverse = Reverse::new(Arc::new(|_, request| match request {
            Request::ReadDocument { .. } => {
                Box::pin(async { Err(anyhow::Error::new(PanicsOnDrop)) })
            }
            _ => Box::pin(async { Ok(json!("pong")) }),
        }));
        reverse
            .refuses(
                Request::ReadDocument {
                    path: "/notes.md".into(),
                    cwd: "/".into(),
                    host: None,
                },
                "as its handler's result was dropped",
            )
            .await;
    }

    /// A link whose reverse calls panic, for the tests of what a call is
    /// answered by.
    fn panicking_link() -> Arc<Link> {
        Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "here".into(),
                name: "here".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(Arc::new(|_, _| panic!("a test made a reverse call panic"))),
                broadcast: None,
            },
        )
    }

    /// A call a daemon makes right behind its hello, read before the
    /// handshake's waiter has run (as a reconnect's Tab choice is), is
    /// answered as the host that hello names, never as no host.
    #[tokio::test]
    async fn a_call_right_behind_the_hello_is_answered_as_the_hellos_host() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_by = seen.clone();
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "here".into(),
                name: "here".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(Arc::new(move |peer, _| {
                    seen_by.lock().push(peer);
                    Box::pin(async { Ok(json!({})) })
                })),
                broadcast: None,
            },
        );
        let session = link.control.session.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut writer, mut sent) = writer();
        writer.urgent = writer.normal.clone();
        let on = Answering::new(session, writer);
        let (opened, _open) = oneshot::channel();
        *link.control.handshake.lock() = Some(opened);
        let mut said = hello_saying(false);
        said.host = "peer-host".into();
        link.control_line(&encode(&Line::<ControlMsg>::Hello(said)), &on);
        link.control_line(
            &encode(&Line::Msg(ControlMsg::Call {
                id: CallId(7),
                request: ping("now"),
                replay: false,
            })),
            &on,
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = sent.recv().await.unwrap();
                if let Line::Msg(ControlMsg::Reply { .. }) =
                    serde_json::from_str::<Line<ControlMsg>>(&text).unwrap()
                {
                    break;
                }
            }
        })
        .await
        .expect("the call was answered");
        assert_eq!(*seen.lock(), vec!["peer-host".to_owned()]);
    }

    /// What a daemon says in its hello about parking a call that may have
    /// run: that it does, or only a capability this build does not know.
    fn hello_saying(parks: bool) -> Hello {
        if parks {
            hello(&[crate::link::PARKS_MAY_HAVE_RUN])
        } else {
            hello(&["a_capability_this_build_does_not_know"])
        }
    }

    /// The reply in `sent` to the panicked call 42.
    async fn reply_to_42<M: serde::de::DeserializeOwned + std::fmt::Debug>(
        sent: &mut mpsc::UnboundedReceiver<String>,
        outcome: impl Fn(Line<M>) -> Option<Outcome>,
    ) -> Outcome {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = sent.recv().await.expect("a reply");
                if let Some(outcome) = outcome(serde_json::from_str::<Line<M>>(&text).unwrap()) {
                    break outcome;
                }
            }
        })
        .await
        .expect("the reverse call was answered")
    }

    /// The reader of a data connection that ended reads its daemon's hello
    /// late, after the link has let that connection go: whatever it read
    /// reaches no other connection. A call on the next one, before its
    /// daemon says hello, is answered as one that does not park.
    #[tokio::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "holds the old reader inside its hello while the link lets its connection go"
    )]
    async fn a_late_hello_on_an_ended_data_connection_reaches_no_other() {
        let link = panicking_link();
        let old_session = link.data.session.fetch_add(1, Ordering::Relaxed) + 1;
        // Holds the old reader inside its hello, past the check that its
        // connection is current, while the link lets the connection go.
        let held = link.data.capabilities.lock();
        let (checked, check) = std::sync::mpsc::channel();
        let reading = {
            let link = link.clone();
            std::thread::spawn(move || {
                assert_eq!(link.data.session.load(Ordering::Relaxed), old_session);
                checked.send(()).unwrap();
                let on = Answering::new(old_session, writer().0);
                let mut said = hello_saying(true);
                said.role = Role::Data;
                link.data_line(
                    &encode(&Line::<DataMsg>::Hello(said)),
                    &on,
                    &mut Decoder::default(),
                    &mut Rebuilt::default(),
                );
            })
        };
        check.recv_timeout(Duration::from_secs(5)).unwrap();
        let disconnecting = {
            let link = link.clone();
            std::thread::spawn(move || {
                link.disconnected(Role::Data, "the link dropped".into(), 1, false);
            })
        };
        tokio::time::timeout(Duration::from_secs(5), link.data.gone(old_session))
            .await
            .unwrap();
        drop(held);
        reading.join().unwrap();
        disconnecting.join().unwrap();
        let session = link.data.session.fetch_add(1, Ordering::Relaxed) + 1;
        let (writer, mut sent) = writer();
        let on = Answering::new(session, writer);
        link.data_line(
            &encode(&Line::Msg(DataMsg::Call {
                id: CallId(42),
                request: ping("panic"),
            })),
            &on,
            &mut Decoder::default(),
            &mut Rebuilt::default(),
        );
        let outcome = reply_to_42::<DataMsg>(&mut sent, |line| match line {
            Line::Msg(DataMsg::Reply { outcome, .. }) => Some(outcome),
            _ => None,
        })
        .await;
        assert!(
            crate::link::serve::failed_partway(&outcome, "ping", false),
            "a call before its daemon's hello: {outcome:?}"
        );
    }

    /// The reader of a control connection that ended reads its daemon's
    /// hello, which says `old` about parking, only after the next
    /// connection's daemon said `new` in its own: a call on the next
    /// connection is answered by what its own daemon said.
    async fn a_late_hello_on_an_ended_control_connection(old: bool, new: bool) {
        let link = panicking_link();
        let old_session = link.control.session.fetch_add(1, Ordering::Relaxed) + 1;
        let (checked, check) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let reading = {
            let link = link.clone();
            std::thread::spawn(move || {
                // Past the check that its connection is current, then held.
                assert_eq!(link.control.session.load(Ordering::Relaxed), old_session);
                checked.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(5)).unwrap();
                link.control_line(
                    &encode(&Line::<ControlMsg>::Hello(hello_saying(old))),
                    &Answering::new(old_session, writer().0),
                );
            })
        };
        check.recv_timeout(Duration::from_secs(5)).unwrap();
        link.disconnected(Role::Control, "the link dropped".into(), 1, false);
        let session = link.control.session.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut writer, mut sent) = writer();
        writer.urgent = writer.normal.clone();
        let on = Answering::new(session, writer);
        link.control_line(&encode(&Line::<ControlMsg>::Hello(hello_saying(new))), &on);
        release.send(()).unwrap();
        reading.join().unwrap();
        link.control_line(
            &encode(&Line::Msg(ControlMsg::Call {
                id: CallId(42),
                request: ping("panic"),
                replay: false,
            })),
            &on,
        );
        let outcome = reply_to_42::<ControlMsg>(&mut sent, |line| match line {
            Line::Msg(ControlMsg::Reply { outcome, .. }) => Some(outcome),
            _ => None,
        })
        .await;
        assert!(
            crate::link::serve::failed_partway(&outcome, "ping", new),
            "the ended connection's daemon said parks: {old}, this one's: {new}: {outcome:?}"
        );
    }

    #[tokio::test]
    async fn a_late_hello_that_parks_does_not_reach_a_new_connection_that_does_not() {
        a_late_hello_on_an_ended_control_connection(true, false).await;
    }

    #[tokio::test]
    async fn a_late_hello_that_does_not_park_does_not_reach_a_new_connection_that_does() {
        a_late_hello_on_an_ended_control_connection(false, true).await;
    }

    /// Answers a reverse call that panics, read right behind the daemon's
    /// hello on a new control connection, before the handshake's waiter
    /// (`connect`) has run, as one read of the connection can deliver them.
    /// `previous`: what the daemon on the connection before said, if there
    /// was one; `said`: whether this connection's daemon says it parks, and
    /// `None` for a call read before any hello. Returns the call's answer.
    async fn answer_on_a_new_control_connection(
        previous: Option<bool>,
        said: Option<bool>,
    ) -> Outcome {
        let link = panicking_link();
        if let Some(parks) = previous {
            // The connection before: its hello read, then opened, then ended.
            let session = link.control.session.fetch_add(1, Ordering::Relaxed) + 1;
            let on = Answering::new(session, writer().0);
            let said = hello_saying(parks);
            link.control_line(&encode(&Line::<ControlMsg>::Hello(said.clone())), &on);
            link.control_opened(on.writer.clone(), &said);
            link.disconnected(Role::Control, "the link dropped".into(), 1, false);
        }
        let session = link.control.session.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut writer, mut sent) = writer();
        writer.urgent = writer.normal.clone();
        let on = Answering::new(session, writer);
        let (opened, open) = oneshot::channel();
        *link.control.handshake.lock() = Some(opened);
        if let Some(parks) = said {
            link.control_line(
                &encode(&Line::<ControlMsg>::Hello(hello_saying(parks))),
                &on,
            );
        }
        link.control_line(
            &encode(&Line::Msg(ControlMsg::Call {
                id: CallId(42),
                request: ping("panic"),
                replay: false,
            })),
            &on,
        );
        // Only now does the handshake's waiter run, as `connect` does.
        if said.is_some() {
            let current = open.await.unwrap().unwrap();
            link.control_opened(on.writer.clone(), &current);
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = sent.recv().await.unwrap();
                if let Line::Msg(ControlMsg::Reply { outcome, .. }) =
                    serde_json::from_str::<Line<ControlMsg>>(&text).unwrap()
                {
                    break outcome;
                }
            }
        })
        .await
        .expect("the reverse call was answered")
    }

    /// The first call a daemon makes right behind its hello, which says it
    /// parks, is answered as one that may have run: what the hello said
    /// counts from the line after it, not from when `connect` gets to it.
    #[tokio::test]
    async fn a_call_right_behind_a_hello_that_parks_is_answered_as_it_says() {
        let outcome = answer_on_a_new_control_connection(None, Some(true)).await;
        assert!(
            crate::link::serve::failed_partway(&outcome, "ping", true),
            "{outcome:?}"
        );
    }

    /// A daemon that parked, replaced by one that does not, as a rollback
    /// does: the call right behind the new hello is answered as the new
    /// daemon is told, never as the one before was.
    #[tokio::test]
    async fn a_call_right_behind_a_hello_after_a_rollback_is_answered_as_it_says() {
        let outcome = answer_on_a_new_control_connection(Some(true), Some(false)).await;
        assert!(
            crate::link::serve::failed_partway(&outcome, "ping", false),
            "{outcome:?}"
        );
    }

    /// What a connection's daemon said ends with the connection: a call on
    /// the next one before its daemon has said hello is refused, as one from
    /// a daemon this end knows nothing of yet, never answered as one that
    /// may have run by what the daemon before said.
    #[tokio::test]
    async fn what_a_daemon_said_ends_with_its_connection() {
        let outcome = answer_on_a_new_control_connection(Some(true), None).await;
        assert!(
            matches!(&outcome, Outcome::Refused(reason)
                if reason == "this end answers no call before the daemon's hello"),
            "{outcome:?}"
        );
    }

    /// A daemon that called and does not park a call that may have run
    /// (its hello names no `link::PARKS_MAY_HAVE_RUN`) is told a call whose
    /// handler panicked here failed, as it is built, as it runs and as its
    /// result is dropped, never that it may have run: it would send it
    /// again at once. A refusal it is passed from another daemon in the
    /// words for one that parks is told it the same way.
    #[tokio::test]
    async fn a_daemon_that_does_not_park_is_told_a_call_failed() {
        let mut reverse = Reverse::from(
            Arc::new(|_, request| match request {
                Request::Ping { sent_at } if sent_at == "panic" => {
                    panic!("a test made building the handler panic");
                }
                Request::Ping { .. } => Box::pin(async { Ok(json!("pong")) }),
                Request::ReadDocument { .. } => Box::pin(async {
                    // As a linked host's refusal passed on reads.
                    let Outcome::Refused(refusal) = may_have_run("act", Uncertain::Failed, true)
                    else {
                        unreachable!()
                    };
                    Err(anyhow!(refusal).context("asking devbox"))
                }),
                request => {
                    Box::pin(
                        async move { panic!("a test made the {} handler panic", request.name()) },
                    )
                }
            }),
            false,
        );
        reverse.refuses(ping("panic"), "as it was built").await;
        reverse
            .refuses(
                Request::ClassifyPath {
                    path: "/notes.md".into(),
                    cwd: "/".into(),
                    host: None,
                },
                "as it ran",
            )
            .await;
        reverse.send(3, {
            Request::ReadDocument {
                path: "/notes.md".into(),
                cwd: "/".into(),
                host: None,
            }
        });
        let answered = reverse.replies(1).await;
        assert!(
            matches!(
                answered.get(&3),
                Some(Outcome::Refused(refusal))
                    if refusal == "asking devbox: act failed inside the daemon; it may have run in part"
            ),
            "{answered:?}"
        );
    }

    /// An answer owed to a daemon's call, dropped unpaid, is paid with the
    /// refusal that daemon is told: that the call may have run if it parks
    /// one, that it failed if not.
    #[test]
    fn an_owed_answer_dropped_unpaid_is_told_as_its_caller_is_told() {
        for parks in [false, true] {
            let link = link();
            let (writer, mut sent) = writer();
            let owed = Owed {
                session: link.data.session.load(Ordering::Relaxed),
                link,
                role: Role::Data,
                writer,
                id: CallId(17),
                name: "act",
                parks,
                armed: true,
            };
            drop(owed);
            let text = sent.try_recv().unwrap();
            let Line::Msg(DataMsg::Reply { outcome, .. }) =
                serde_json::from_str::<Line<DataMsg>>(&text).unwrap()
            else {
                panic!("not a reply: {text}")
            };
            assert!(
                crate::link::serve::failed_partway(&outcome, "act", parks),
                "parks: {parks}: {outcome:?}"
            );
        }
    }

    /// Only a failed call's refusal in the words for a client that parks is
    /// put in other words for one that does not: words near it, and a
    /// dropped link's refusal, are passed on as they came. Only the
    /// capability's exact name says a client parks.
    #[test]
    fn only_a_failed_calls_refusal_is_retold_and_only_its_exact_capability_parks() {
        use crate::link::serve::{as_told, parks};
        for text in [
            "the database failed inside the daemon while opening a table",
            "act failed inside the daemon; it may have run in part",
            "act failed inside the daemon and may have run in part; another error",
            "act may have run before the link dropped, and this daemon can no longer tell; it was not run again",
        ] {
            for parking in [false, true] {
                assert_eq!(as_told(text.into(), parking), text);
            }
        }
        assert!(!parks(&[]));
        assert!(!parks(&[
            "PARKS_MAY_HAVE_RUN".into(),
            "parks_may_have_run_v2".into()
        ]));
        assert!(parks(&[
            "unknown".into(),
            crate::link::PARKS_MAY_HAVE_RUN.into()
        ]));
    }

    #[test]
    fn a_message_after_a_reconnect_drops_the_events_the_old_connection_buffered() {
        let told = Arc::new(Told::default());
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: told.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        let on = answering(&link);
        let read = |line: &str, pending: &mut Vec<(String, Value)>| {
            link.read_data_line(
                line,
                &on,
                &mut Decoder::default(),
                &mut Rebuilt::default(),
                pending,
            )
        };
        let mut pending = Vec::new();
        read(
            &encode(&Line::Msg(DataMsg::Event {
                name: "river-pilot-event".into(),
                payload: serde_json::value::to_raw_value(
                    &json!({"kind": "usage", "threadId": "t", "n": 1}),
                )
                .expect("a payload"),
            })),
            &mut pending,
        );
        // A reconnect replaces the connection after its reader took the next
        // line, and the new connection's catch-up lands first.
        link.data.session.fetch_add(1, Ordering::Relaxed);
        told.emit(
            "river-pilot-event",
            json!({"kind": "usage", "threadId": "t", "n": 2}),
        )
        .expect("told");
        read(
            &encode(&Line::Msg(DataMsg::Credit { bytes: 1 })),
            &mut pending,
        );
        let told = told.0.lock();
        assert_eq!(
            told.iter()
                .map(|(_, event)| event["n"].clone())
                .collect::<Vec<_>>(),
            vec![json!(2)],
            "the old connection's event does not undo the catch-up"
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn a_replaced_connection_drops_the_events_it_buffered() {
        let told = Arc::new(Told::default());
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: told.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        let on = answering(&link);
        let event = |n: u32| {
            encode(&Line::Msg(DataMsg::Event {
                name: "river-pilot-event".into(),
                payload: serde_json::value::to_raw_value(
                    &json!({"kind": "usage", "threadId": "t", "n": n}),
                )
                .expect("a payload"),
            }))
        };
        let read = |line: &str, pending: &mut Vec<(String, Value)>| {
            link.read_data_line(
                line,
                &on,
                &mut Decoder::default(),
                &mut Rebuilt::default(),
                pending,
            )
        };
        let session = link.data.session.load(Ordering::Relaxed);
        let mut pending = Vec::new();
        read(&event(1), &mut pending);
        read(&event(2), &mut pending);
        assert!(told.0.lock().is_empty(), "a read's events wait for its end");
        link.forward_current(Role::Data, session, &mut pending);
        assert_eq!(told.0.lock().len(), 2, "one read's events go on together");

        read(&event(3), &mut pending);
        link.data.session.fetch_add(1, Ordering::Relaxed);
        link.forward_current(Role::Data, session, &mut pending);
        assert_eq!(
            told.0.lock().len(),
            2,
            "a replaced connection forwards nothing"
        );
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn a_call_the_connected_daemon_cannot_run_is_refused_and_never_sent() {
        let link = link();
        let (writer, mut sent) = writer();
        link.control_opened(writer, &hello(&[]));
        let error = link.request(kill_with_tools()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains(KILL_THREAD_AND_TOOLS),
            "{error:#}"
        );
        assert!(sent_calls(&mut sent).is_empty());
    }

    #[tokio::test]
    async fn unsent_flagged_peer_event_across_reconnect_is_refused_on_incompatible_connection_and_stripped_on_capable()
     {
        // 1. Control drops before `PeerEvent` with `sourceFlags` is written (unsent in `calls`),
        // then reconnects to an incompatible `ac5ca101`-style daemon (`hello(&[])`) or an OSS
        // daemon (`hello(&[THREAD_FLAGS])` without `thread_flag:private`): must fail closed
        // without sending a single byte on the replacement connection.
        for bad_caps in [vec![], vec![crate::link::wire::THREAD_FLAGS]] {
            let link = self::link();
            let (initial_writer, _initial_sent) = writer();
            link.control_opened(
                initial_writer,
                &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
            );
            link.disconnected(Role::Control, "dropped before send".into(), 1, false);
            let link_clone = Arc::clone(&link);
            let pending_call = tokio::spawn(async move {
                link_clone
                    .request(Request::PeerEvent {
                        id: "outbox-1".into(),
                        body: serde_json::json!({
                            "op": "post_peer",
                            "recipient": "00000000-0000-4000-8000-000000000001",
                            "event": {"id": "ev-1", "from": "priv-src", "kind": "watch", "text": "TOP_SECRET_WATCH"},
                            "sourceFlags": ["private"]
                        }),
                    })
                    .await
            });
            while link.calls.lock().is_empty() {
                tokio::task::yield_now().await;
            }
            let (replacement_writer, mut replacement_sent) = writer();
            link.control_opened(replacement_writer, &hello(&bad_caps));
            let err = pending_call
                .await
                .unwrap()
                .expect_err("incompatible replacement connection must refuse flagged PeerEvent");
            assert!(
                format!("{err:#}").contains("cannot enforce thread flag")
                    || format!("{err:#}").contains(crate::link::wire::THREAD_FLAGS),
                "unexpected error: {err:#}"
            );
            let replacement_peer_events: Vec<String> =
                std::iter::from_fn(|| replacement_sent.try_recv().ok())
                    .filter(|line| line.contains("peer_event"))
                    .collect();
            assert!(
                replacement_peer_events.is_empty(),
                "zero peer_event frames may be written to incompatible replacement connection: {replacement_peer_events:?}"
            );
        }

        // 2. Reconnecting to a capable connection sends the `PeerEvent` and strips `sourceFlags`
        // from the wire frame.
        let link = link();
        let (initial_writer, _initial_sent) = writer();
        link.control_opened(
            initial_writer,
            &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
        );
        link.disconnected(Role::Control, "dropped before send".into(), 1, false);
        let link_clone = Arc::clone(&link);
        let _pending = tokio::spawn(async move {
            let _ = link_clone
                .request(Request::PeerEvent {
                    id: "outbox-2".into(),
                    body: serde_json::json!({
                        "op": "post_peer",
                        "recipient": "00000000-0000-4000-8000-000000000001",
                        "event": {"id": "ev-2", "from": "priv-src", "kind": "watch", "text": "CAPABLE_OK"},
                        "sourceFlags": ["private"]
                    }),
                })
                .await;
        });
        while link.calls.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        let (capable_writer, mut capable_sent) = writer();
        link.control_opened(
            capable_writer,
            &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
        );
        let calls: Vec<String> = std::iter::from_fn(|| capable_sent.try_recv().ok())
            .filter(|line| line.contains("peer_event"))
            .collect();
        assert_eq!(calls.len(), 1);
        let wire_json = &calls[0];
        assert!(
            wire_json.contains("CAPABLE_OK") && !wire_json.contains("sourceFlags"),
            "capable connection wire frame must strip internal sourceFlags: {wire_json}"
        );

        // 3. Forwarded `Request::Warp` (`send(kind: "request")` with `requiredFlags`) and
        // `request_requiring_flags` (`PeerAnswer` / `Act`) also refuse incompatible replacement
        // connections across reconnects and strip `requiredFlags` on capable connections.
        for bad_caps in [vec![], vec![crate::link::wire::THREAD_FLAGS]] {
            let link = self::link();
            let (initial_writer, _initial_sent) = writer();
            link.control_opened(
                initial_writer,
                &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
            );
            link.disconnected(Role::Control, "dropped before warp send".into(), 1, false);
            let link_warp = Arc::clone(&link);
            let pending_warp = tokio::spawn(async move {
                link_warp
                    .request(Request::Warp {
                        caller: "priv-caller".into(),
                        input: serde_json::json!({
                            "op": "send",
                            "thread": "remote-target",
                            "kind": "request",
                            "text": "PRIVATE_WARP_STEER_SECRET",
                            "requiredFlags": ["private"]
                        }),
                    })
                    .await
            });
            let link_act = Arc::clone(&link);
            let pending_act = tokio::spawn(async move {
                link_act
                    .request_requiring_flags(
                        Request::Act {
                            action: Action::SetHold {
                                id: "remote-target".into(),
                                hold: "paused".into(),
                            },
                        },
                        std::collections::BTreeSet::from(["private".to_owned()]),
                    )
                    .await
            });
            while link.calls.lock().len() < 2 {
                tokio::task::yield_now().await;
            }
            let (replacement_writer, mut replacement_sent) = writer();
            link.control_opened(replacement_writer, &hello(&bad_caps));
            assert!(
                pending_warp.await.unwrap().is_err(),
                "incompatible replacement connection must refuse flagged Request::Warp"
            );
            assert!(
                pending_act.await.unwrap().is_err(),
                "incompatible replacement connection must refuse request_requiring_flags"
            );
            let leaked: Vec<String> = std::iter::from_fn(|| replacement_sent.try_recv().ok())
                .filter(|line| {
                    line.contains("PRIVATE_WARP_STEER_SECRET") || line.contains("set_hold")
                })
                .collect();
            assert!(
                leaked.is_empty(),
                "zero flagged Warp/Act frames may be written to incompatible replacement connection: {leaked:?}"
            );
        }

        let link = self::link();
        let (initial_writer, _initial_sent) = writer();
        link.control_opened(
            initial_writer,
            &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
        );
        link.disconnected(Role::Control, "dropped before warp send".into(), 1, false);
        let link_warp = Arc::clone(&link);
        let _pending_warp = tokio::spawn(async move {
            let _ = link_warp
                .request(Request::Warp {
                    caller: "priv-caller".into(),
                    input: serde_json::json!({
                        "op": "send",
                        "thread": "remote-target",
                        "kind": "request",
                        "text": "CAPABLE_WARP_OK",
                        "requiredFlags": ["private"]
                    }),
                })
                .await;
        });
        while link.calls.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        let (capable_writer, mut capable_sent) = writer();
        link.control_opened(
            capable_writer,
            &hello(&[crate::link::wire::THREAD_FLAGS, "thread_flag:private"]),
        );
        let warp_calls: Vec<String> = std::iter::from_fn(|| capable_sent.try_recv().ok())
            .filter(|line| line.contains("CAPABLE_WARP_OK"))
            .collect();
        assert_eq!(warp_calls.len(), 1);
        assert!(
            !warp_calls[0].contains("requiredFlags"),
            "capable connection wire frame must strip internal requiredFlags: {}",
            warp_calls[0]
        );
    }

    #[test]
    fn a_daemon_names_its_instance_and_learns_the_far_ones() {
        let window = link();
        assert_eq!(window.own_hello(Role::Control).instance, "");
        let daemon = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "hub".into(),
                name: "hub".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        assert_eq!(
            daemon.own_hello(Role::Control).instance,
            *crate::link::INSTANCE
        );
        assert_eq!(
            daemon.own_hello(Role::Data).instance,
            *crate::link::INSTANCE
        );
        let (writer, _sent) = writer();
        daemon.control_opened(writer, &hello(&[]));
        assert_eq!(daemon.instance(), "daemon");
    }

    /// The dialed daemon reads a hello as `Line<IgnoredAny>` (`daemon/src/run.rs`)
    /// into `Hello`, whose `instance` is a defaulted string since the split
    /// link began: it takes a dialer's instance, and a dialer that names
    /// none, or omits the field, reads as unknown.
    #[test]
    fn a_dialed_daemon_decodes_the_dialers_instance_or_none() {
        let read = |line: &str| match serde_json::from_str::<
            crate::link::wire::Line<serde::de::IgnoredAny>,
        >(line)
        {
            Ok(crate::link::wire::Line::Hello(hello)) => hello.instance,
            other => panic!("not a hello: {other:?}"),
        };
        let dialer = Link::new(
            "vm".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "hub".into(),
                name: "hub".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        let line = encode(&Line::<ControlMsg>::Hello(dialer.own_hello(Role::Control)));
        assert_eq!(read(&line), *crate::link::INSTANCE);
        let mut old = serde_json::to_value(dialer.own_hello(Role::Control)).unwrap();
        old["instance"] = json!("");
        assert_eq!(read(&json!({"hello": old}).to_string()), "");
        old.as_object_mut().unwrap().remove("instance");
        assert_eq!(read(&json!({"hello": old}).to_string()), "");
    }

    /// A window's link to its hub and a hub's link to a host it dialed both
    /// refuse `kill_request` to a daemon whose hello lacks it, so an older
    /// daemon never runs a repeat as a new kill.
    #[tokio::test]
    async fn a_kill_request_goes_only_to_a_daemon_that_runs_it() {
        let kill = || Request::Act {
            action: Action::KillRequest {
                id: "t".into(),
                kill: "k".into(),
                tools: false,
                at: 0,
            },
        };
        let older = link();
        let (out, mut sent) = writer();
        older.control_opened(out, &hello(&[KILL_THREAD_AND_TOOLS]));
        let error = older.request(kill()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains(crate::link::KILL_REQUEST),
            "{error:#}"
        );
        assert!(
            std::iter::from_fn(|| sent.try_recv().ok()).all(|line| !line.contains("kill_request"))
        );
        let newer = link();
        let (out, mut sent) = writer();
        newer.control_opened(out, &hello(&[crate::link::KILL_REQUEST]));
        let pending = tokio::spawn(async move { newer.request(kill()).await });
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), sent.recv())
            .await
            .expect("the call went out")
            .expect("sender alive");
        assert!(line.contains("kill_request"), "{line}");
        pending.abort();
    }

    /// A computer on an older River Pilot, which cannot put one thread under
    /// another, is refused with an update to make, and never sent the action.
    #[tokio::test]
    async fn set_parent_goes_only_to_a_daemon_that_runs_it() {
        let set_parent = || Request::Act {
            action: Action::SetParent {
                id: "t".into(),
                parent: "p".into(),
            },
        };
        let older = link();
        let (out, mut sent) = writer();
        older.control_opened(out, &hello(&[KILL_THREAD_AND_TOOLS]));
        let error = format!("{:#}", older.request(set_parent()).await.unwrap_err());
        assert!(
            error.contains(crate::link::SET_PARENT) && error.contains("update it"),
            "{error}"
        );
        assert!(
            std::iter::from_fn(|| sent.try_recv().ok()).all(|line| !line.contains("set_parent"))
        );
        let newer = link();
        let (out, mut sent) = writer();
        newer.control_opened(out, &hello(&[crate::link::SET_PARENT]));
        let pending = tokio::spawn(async move { newer.request(set_parent()).await });
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), sent.recv())
            .await
            .expect("the call went out")
            .expect("sender alive");
        assert!(line.contains("set_parent"), "{line}");
        pending.abort();
        // The same for `warp act` forwarded to the thread's host.
        let forwarded = Request::Warp {
            caller: "c".into(),
            input: serde_json::json!({"op": "act", "thread": "t", "action": {"action": "set_parent", "parent": "p"}}),
        };
        assert_eq!(forwarded.requires(), Some(crate::link::SET_PARENT));
    }

    #[tokio::test]
    async fn an_error_report_to_a_daemon_without_report_error_is_refused_at_once() {
        let link = link();
        let (writer, mut sent) = writer();
        link.control_opened(writer, &hello(&[KILL_THREAD_AND_TOOLS]));
        let report = Request::Act {
            action: Action::ReportError {
                id: "t".into(),
                error: "boom".into(),
            },
        };
        let error = link.request(report).await.unwrap_err();
        assert!(
            format!("{error:#}").contains(crate::link::REPORT_ERROR),
            "{error:#}"
        );
        assert!(
            std::iter::from_fn(|| sent.try_recv().ok()).all(|line| !line.contains("report_error"))
        );
    }

    #[tokio::test]
    async fn a_call_queued_while_down_is_refused_when_an_older_daemon_answers() {
        let link = link();
        let call = tokio::spawn({
            let link = link.clone();
            async move { link.request(kill_with_tools()).await }
        });
        while link.calls.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        let (writer, mut sent) = writer();
        link.control_opened(writer, &hello(&[]));
        assert!(call.await.unwrap().is_err());
        assert!(sent_calls(&mut sent).is_empty());
    }

    #[test]
    fn an_answered_legacy_probe_leaves_the_daemon_answering() {
        for (legacy, quiet) in [(true, false), (false, true)] {
            let link = link();
            link.legacy.store(legacy, Ordering::Relaxed);
            let (writer, _sent) = writer();
            link.control_opened(writer.clone(), &hello(&[]));
            *link.data.writer.lock() = Some(writer);
            link.control.live.lock().ping(1, PROBE_LIMIT);
            link.data.live.lock().ping(2, PROBE_LIMIT);
            link.control.live.lock().replied();
            assert_eq!(link.quiet_for().is_some(), quiet, "legacy={legacy}");
        }
    }

    #[test]
    fn a_data_connection_busy_with_a_long_line_leaves_the_daemon_answering() {
        let link = link();
        let (writer, _sent) = writer();
        link.control_opened(writer.clone(), &hello(&[]));
        *link.data.writer.lock() = Some(writer);
        link.data.live.lock().ping(1, DATA_SILENCE);
        link.data.live.lock().arriving(true);
        link.control.live.lock().ping(2, CONTROL_SILENCE);
        link.control.live.lock().replied();
        assert_eq!(link.quiet_for(), None, "a pong waits behind the line");
        link.data.live.lock().arriving(false);
        assert!(
            link.quiet_for().is_some(),
            "the line is in and the pong still has not come"
        );
        link.data.live.lock().arriving(true);
        link.control.live.lock().ping(3, CONTROL_SILENCE);
        assert!(link.quiet_for().is_some(), "control answers for itself");
    }

    /// A data call is held to the capabilities its own connection's daemon
    /// said hello with: an older daemon would ignore `owned` and answer for
    /// every thread it holds. During a rollback the data connection can
    /// reach that daemon while control still holds a newer one's hello.
    #[tokio::test]
    async fn a_data_call_the_daemon_cannot_run_is_refused_and_never_sent() {
        let link = link();
        let (control, _) = writer();
        link.control_opened(control, &hello(&[SEARCH_OWNED]));
        let (data, mut sent) = writer();
        *link.data.writer.lock() = Some(data);
        let search = Request::Backend {
            method: "search_threads".into(),
            params: json!({"query": "gateway", "owned": true}),
        };
        assert_eq!(search.lane(), Lane::Data);
        let error = link.request(search).await.unwrap_err();
        assert!(format!("{error:#}").contains(SEARCH_OWNED), "{error:#}");
        assert!(sent.try_recv().is_err(), "nothing went out on data");
    }

    /// A file call for a path in the home folder (`~/…`) needs a daemon that
    /// reads `~` as its home; an older one would answer for a `~` folder in
    /// the call's `cwd`. Other paths need nothing.
    #[test]
    fn only_file_calls_for_home_paths_need_home_paths() {
        let classify = |path: &str| Request::ClassifyPath {
            path: path.into(),
            cwd: "/repo".into(),
            host: None,
        };
        let preview = |path: &str| Request::PreviewDocument {
            path: path.into(),
            cwd: "/repo".into(),
            host: Some("vm".into()),
        };
        for path in ["~", "~/notes/answer.md"] {
            assert_eq!(classify(path).requires(), Some(HOME_PATHS), "{path}");
            assert_eq!(preview(path).requires(), Some(HOME_PATHS), "{path}");
        }
        for path in ["/home/me/notes.md", "notes.md", "~notes.md", "./~/notes.md"] {
            assert_eq!(classify(path).requires(), None, "{path}");
            assert_eq!(preview(path).requires(), None, "{path}");
        }
        for method in ["open_image", "open_external"] {
            let open = |path: &str| Request::Backend {
                method: method.into(),
                params: json!({"path": path, "cwd": "/repo"}),
            };
            assert_eq!(open("~/chart.png").requires(), Some(HOME_PATHS), "{method}");
            assert_eq!(open("/repo/chart.png").requires(), None, "{method}");
        }
    }

    /// A home-path lookup sent to a daemon that reads `~` as its home, then
    /// replayed after a rollback onto one that does not, is refused rather
    /// than answered for a `~` folder in the workspace.
    /// So is an image opened in its app from a `~` path a window still
    /// shows from before the rollback.
    #[tokio::test]
    async fn a_home_path_call_replayed_onto_an_older_daemon_is_refused() {
        let calls = [
            Request::ClassifyPath {
                path: "~/notes/answer.md".into(),
                cwd: "/repo".into(),
                host: None,
            },
            Request::Backend {
                method: "open_image".into(),
                params: json!({"path": "~/notes/answer.md", "cwd": "/repo"}),
            },
        ];
        for request in calls {
            let name = request.name();
            let link = link();
            let (newer, mut first) = writer();
            link.control_opened(newer, &hello(&[HOME_PATHS]));
            let call = tokio::spawn({
                let link = link.clone();
                async move { link.request(request).await }
            });
            let sent = |sent: &mut mpsc::UnboundedReceiver<String>| {
                std::iter::from_fn(|| sent.try_recv().ok())
                    .filter(|line| line.contains("~/notes/answer.md"))
                    .count()
            };
            while link.calls.lock().is_empty() {
                tokio::task::yield_now().await;
            }
            assert_eq!(sent(&mut first), 1, "{name}: the newer daemon was asked");
            let (older, mut replayed) = writer();
            link.control_opened(older, &hello(&[]));
            let error = call.await.unwrap().unwrap_err();
            assert!(
                format!("{error:#}").contains(HOME_PATHS),
                "{name}: {error:#}"
            );
            assert_eq!(sent(&mut replayed), 0, "{name}: nothing was replayed");
        }
    }

    /// A path's hash needs a daemon that answers `path_hash`, whatever the
    /// path: one from before is never asked, so a window takes the copies to
    /// differ. Such a daemon reads `~` as its home too. It travels on data,
    /// as file reads do, and is held to that connection's hello.
    #[tokio::test]
    async fn a_path_hash_goes_only_to_a_daemon_that_answers_it() {
        let hash = |path: &str| Request::PathHash {
            path: path.into(),
            cwd: "/repo".into(),
            host: None,
            call: Some("call-1".into()),
        };
        let cancel = Request::CancelPathHash {
            call: "call-1".into(),
            host: None,
        };
        assert_eq!(cancel.requires(), Some(PATH_HASH));
        assert!(cancel.replay_safe());
        for path in ["/repo/a.md", "a.md", "~/a.md"] {
            assert_eq!(hash(path).requires(), Some(PATH_HASH), "{path}");
        }
        assert_eq!(hash("a.md").lane(), Lane::Data);
        assert!(hash("a.md").replay_safe());
        assert!(crate::peers::DIAL_CAPABILITIES.contains(&PATH_HASH));
        let link = link();
        let (control, _) = writer();
        link.control_opened(control, &hello(&[HOME_PATHS]));
        let (data, mut sent) = writer();
        *link.data.writer.lock() = Some(data);
        let error = link.request(hash("/repo/a.md")).await.unwrap_err();
        assert!(format!("{error:#}").contains(PATH_HASH), "{error:#}");
        assert!(sent.try_recv().is_err(), "nothing went out on data");
    }

    /// During a rollback the data connection can reach an older daemon
    /// while control holds a newer one's hello: a preview of a home path is
    /// held to the data connection's own hello. Other paths still go.
    #[tokio::test]
    async fn a_home_path_preview_is_refused_by_an_older_daemon_on_data() {
        let link = link();
        let (control, _) = writer();
        link.control_opened(control, &hello(&[HOME_PATHS]));
        let (data, mut sent) = writer();
        *link.data.writer.lock() = Some(data);
        let preview = |path: &str| Request::PreviewDocument {
            path: path.into(),
            cwd: "/repo".into(),
            host: None,
        };
        assert_eq!(preview("~/a.md").lane(), Lane::Data);
        let error = link.request(preview("~/a.md")).await.unwrap_err();
        assert!(format!("{error:#}").contains(HOME_PATHS), "{error:#}");
        assert!(sent.try_recv().is_err(), "nothing went out on data");
        let absolute = tokio::spawn({
            let link = link.clone();
            async move { link.request(preview("/repo/a.md")).await }
        });
        while link.bulk.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        assert!(
            sent.try_recv()
                .is_ok_and(|line| line.contains("/repo/a.md")),
            "an absolute path needs nothing of the daemon"
        );
        absolute.abort();
    }

    /// A model call that names a linked host goes only to a daemon that
    /// said, on the connection it travels on, that it asks that host
    /// (`HOST_MODELS`): an older one would ignore `host` and answer with its
    /// own models, which the window would keep as the linked host's.
    #[tokio::test]
    async fn a_model_call_for_a_linked_host_needs_a_daemon_that_asks_it() {
        let link = link();
        let (control, _) = writer();
        link.control_opened(control, &hello(&[crate::link::HOST_MODELS]));
        let (data, mut sent) = writer();
        *link.data.writer.lock() = Some(data);
        for method in ["models", "model_route", "model_availability"] {
            let call = Request::Backend {
                method: method.into(),
                params: json!({"model": "chatgpt/gpt-6.2-astra", "host": "vm-host"}),
            };
            assert_eq!(call.requires(), Some(crate::link::HOST_MODELS), "{method}");
            assert_eq!(call.lane(), Lane::Data, "{method}");
            let error = link.request(call).await.unwrap_err();
            assert!(
                format!("{error:#}").contains(crate::link::HOST_MODELS),
                "{method}: {error:#}"
            );
            assert!(
                sent.try_recv().is_err(),
                "{method}: nothing went out on data"
            );
            // This daemon's own models, as before, need nothing new.
            for params in [json!({"model": "m"}), json!({"model": "m", "host": ""})] {
                let own = Request::Backend {
                    method: method.into(),
                    params,
                };
                assert_eq!(own.requires(), None, "{method}");
            }
        }
    }

    #[test]
    fn link_capability_is_unknown_while_disconnected_or_before_control_up() {
        let link = link();
        assert_eq!(link.capability(crate::link::REFRESH_MODELS), None);

        // Between `control_opened` and `control_up`, `connected()` is true while
        // `state` has not published `daemon.capabilities` yet: still unknown.
        let (control, _sent) = writer();
        let current = hello(&[
            crate::session::HOSTS_CAPABILITY,
            crate::link::REFRESH_MODELS,
        ]);
        link.control_opened(control, &current);
        assert!(link.connected());
        assert_eq!(link.capability(crate::link::REFRESH_MODELS), None);

        // Once `control_up` publishes `State::Connected`, capability is known.
        link.control_up(&current, false, false);
        assert_eq!(link.capability(crate::link::REFRESH_MODELS), Some(true));

        // On disconnect, capability returns to unknown (`None`), never `Some(false)`.
        link.disconnected(
            Role::Control,
            "the connection ended with exit status: 0".into(),
            1,
            false,
        );
        assert!(!link.connected());
        assert_eq!(link.capability(crate::link::REFRESH_MODELS), None);

        // Reconnecting to an older daemon that truly omits the capability reports `Some(false)`.
        let (control2, _sent2) = writer();
        let older = hello(&[crate::session::HOSTS_CAPABILITY]);
        link.control_opened(control2, &older);
        link.control_up(&older, false, false);
        assert_eq!(link.capability(crate::link::REFRESH_MODELS), Some(false));
    }

    /// A hub's window, whose focus the test sets.
    #[derive(Default)]
    struct Window(std::sync::atomic::AtomicBool);

    impl Platform for Window {
        fn show_notification(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&crate::notify::NotificationTarget>,
        ) {
        }

        fn set_badge(&self, _: Option<i64>) {}

        fn keep_awake(&self, _: bool, _: bool) {}

        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }

        fn open_path(&self, _: &std::path::Path) -> Result<()> {
            Ok(())
        }

        fn is_focused(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }

        fn window_focused(&self) -> bool {
            self.is_focused()
        }
    }

    /// A hub relays its window's focus to a host it dials whenever it
    /// changes, naming that host's thread on screen, so the host holds that
    /// thread's alerts. The focus is read when the relay runs, so a late
    /// relay (a closing session's) never sends an older one. An unchanged
    /// focus sends nothing, and a relay never probes or redials the link.
    #[test]
    fn a_hub_relays_each_focus_change_to_the_host_it_dials() {
        let window = Arc::new(Window::default());
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "hub".into(),
                name: "hub".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: window.clone(),
                handler: None,
                broadcast: None,
            },
        );
        let (normal, mut sent) = mpsc::unbounded_channel();
        let (urgent, mut focus) = mpsc::unbounded_channel();
        let (frames, _) = mpsc::channel(1);
        link.control_opened(
            Writer {
                urgent,
                normal,
                frames,
                checked: None,
            },
            &hello(&[]),
        );
        let mut told = || {
            std::iter::from_fn(|| focus.try_recv().ok())
                .map(
                    |line| match serde_json::from_str::<Line<ControlMsg>>(&line) {
                        Ok(Line::Msg(ControlMsg::Focus { focused, thread })) => (focused, thread),
                        other => panic!("not a focus line: {other:?}"),
                    },
                )
                .collect::<Vec<_>>()
        };
        let shows = |focused: bool| (focused, Some("t".to_owned()));
        assert_eq!(told(), [(false, None)], "a new connection hears the focus");
        link.select(Some("t".into()));
        assert_eq!(told(), [shows(false)]);
        window.0.store(true, Ordering::SeqCst);
        link.relay_focus();
        assert_eq!(told(), [shows(true)]);
        link.relay_focus();
        assert_eq!(told(), [], "a late relay sends nothing, and nothing older");
        window.0.store(false, Ordering::SeqCst);
        link.relay_focus();
        assert_eq!(told(), [shows(false)]);
        assert!(sent.try_recv().is_err(), "no call or probe went out");
    }

    /// A peer link that finds the machine slept closes whole: the
    /// connection that found it is dead, the other is restarted, and the
    /// first wake is kept until a catch-up asks. A window's link to its own
    /// machine's daemon stays.
    #[tokio::test]
    async fn a_peer_link_that_slept_closes_both_connections() {
        let slept = || {
            (
                std::time::SystemTime::now() - Duration::from_secs(60),
                std::time::Instant::now(),
            )
        };
        let handler: Handler = Arc::new(|_, _| Box::pin(async { Ok(Value::Null) }));
        let link = Link::new(
            "devbox".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "hub".into(),
                name: "hub".into(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        let restarted =
            || [Role::Control, Role::Data].map(|role| link.half(role).restart.take().is_some());

        let mut ticked = slept();
        let dead = link.tick(Role::Data, &mut ticked, DATA_SILENCE);
        assert!(dead.is_some_and(|dead| dead.contains("slept")));
        assert_eq!(restarted(), [true, false]);
        let first = *link.woke.lock();
        let dead = link.tick(Role::Control, &mut slept(), CONTROL_SILENCE);
        assert!(dead.is_some_and(|dead| dead.contains("slept")));
        assert_eq!(restarted(), [false, true]);
        assert_eq!(*link.woke.lock(), first, "the first wake is kept");
        let recorded_slept = link.slept().expect("sleep duration recorded");
        assert!(
            recorded_slept >= Duration::from_secs(55) && recorded_slept <= Duration::from_secs(70),
            "sibling Control/Data ticks must coalesce one sleep, not double-count: {recorded_slept:?}"
        );
        assert!(link.woke().is_some());
        assert!(link.slept().is_none(), "taking woke clears slept");
        assert!(link.woke().is_none(), "a catch-up takes the wake once");
        // EOF on wake before the next ping tick calls `record_sleep` on loop exit.
        let mut eof_slept = slept();
        assert!(link.record_sleep(Role::Data, &mut eof_slept).is_some());
        let recorded_eof = link.slept().expect("EOF-before-tick must record sleep");
        assert!(recorded_eof >= Duration::from_secs(55));
        assert!(link.woke().is_some());
        assert!(link.slept().is_none());
        assert_eq!(link.tick(Role::Data, &mut ticked, DATA_SILENCE), None);

        let window = self::link();
        assert_eq!(
            window.tick(Role::Control, &mut slept(), CONTROL_SILENCE),
            None
        );
    }

    #[tokio::test]
    async fn control_timeout_restarts_data_only_when_sustainedly_quiet_and_unexcused() {
        let link = link();
        let mut ticked = (std::time::SystemTime::now(), std::time::Instant::now());

        // 1. Fresh ping (< QUIET_AFTER): healthy data connection must not be restarted.
        link.control.live.lock().ping(1, Duration::ZERO);
        link.data.live.lock().ping(1, DATA_SILENCE);
        assert!(
            link.tick(Role::Control, &mut ticked, CONTROL_SILENCE)
                .is_some()
        );
        assert!(
            link.data.restart.take().is_none(),
            "healthy data connection that just sent a ping must not be restarted"
        );

        // Age the data ping past QUIET_AFTER so sustained silence is genuinely exercised.
        tokio::time::sleep(QUIET_AFTER + Duration::from_millis(50)).await;
        ticked = (std::time::SystemTime::now(), std::time::Instant::now());

        // 2. Aged ping (>= QUIET_AFTER) while actively receiving bytes: must not restart.
        link.data.live.lock().arriving(true);
        link.control.live.lock().ping(2, Duration::ZERO);
        assert!(
            link.tick(Role::Control, &mut ticked, CONTROL_SILENCE)
                .is_some()
        );
        assert!(
            link.data.restart.take().is_none(),
            "actively receiving data connection must not be restarted"
        );

        // 3. Aged ping (>= QUIET_AFTER), not receiving, but excused by upload grace period: must not restart.
        link.data.live.lock().arriving(false);
        link.data.excused.lock().lock().until = std::time::Instant::now() + Duration::from_secs(10);
        link.control.live.lock().ping(3, Duration::ZERO);
        assert!(
            link.tick(Role::Control, &mut ticked, CONTROL_SILENCE)
                .is_some()
        );
        assert!(
            link.data.restart.take().is_none(),
            "data connection within its upload grace period must not be restarted"
        );

        // 4. Aged ping (>= QUIET_AFTER), not receiving, and past upload grace: restarts data.
        link.data.excused.lock().lock().until = std::time::Instant::now();
        link.control.live.lock().ping(4, Duration::ZERO);
        assert!(
            link.tick(Role::Control, &mut ticked, CONTROL_SILENCE)
                .is_some()
        );
        assert_eq!(
            link.data.restart.take(),
            Some(Restart::Any),
            "genuinely silent unexcused data connection must be restarted on control timeout"
        );
    }

    #[tokio::test]
    async fn a_daemon_with_the_capability_gets_the_call() {
        let link = link();
        let (writer, mut sent) = writer();
        link.control_opened(writer, &hello(&[KILL_THREAD_AND_TOOLS]));
        let call = tokio::spawn({
            let link = link.clone();
            async move { link.request(kill_with_tools()).await }
        });
        while link.calls.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(sent_calls(&mut sent).len(), 1);
        call.abort();
    }

    #[tokio::test]
    async fn windows_peer_hello_without_windows_paths_stops_before_immediate_snapshot_call() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let called = Arc::new(AtomicUsize::new(0));
        let called_clone = called.clone();
        let handler: Handler = Arc::new(move |_host, _request| {
            called_clone.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(serde_json::json!({})) })
        });
        let link = Link::new(
            "old-hub".into(),
            Transport::Command {
                argv: vec!["false".into()],
            },
            Side {
                host: "win-host".into(),
                name: "win-host".into(),
                capabilities: vec![crate::link::WINDOWS_PATHS.to_owned()],
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: Some(handler),
                broadcast: None,
            },
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        *link.data.handshake.lock() = Some(tx);
        let (dwriter, _sent) = writer();
        let on = Answering::new(1, dwriter);

        // Older peer sends Hello lacking `WINDOWS_PATHS` immediately followed by Snapshot.
        let old_hello = encode(&Line::<DataMsg>::Hello(hello(&[
            crate::session::HOSTS_CAPABILITY,
        ])));
        let step = link.parse_data_line_for(true, &old_hello, &on);
        assert!(
            matches!(step, DataLine::Stop),
            "data reader must stop immediately on incompatible Hello before reading Snapshot"
        );
        let msg = rx.await.expect("handshake settled").unwrap_err().message();
        assert!(msg.contains(crate::link::WINDOWS_PATHS), "{msg}");
        assert_eq!(
            called.load(Ordering::SeqCst),
            0,
            "Snapshot handler must never run before WINDOWS_PATHS validation passes"
        );

        // Control reader must likewise stop immediately before answering calls.
        let (ctx, crx) = tokio::sync::oneshot::channel();
        *link.control.handshake.lock() = Some(ctx);
        let (cwriter, _csent) = writer();
        let con = Answering::new(1, cwriter);
        let old_ctrl_hello = encode(&Line::<ControlMsg>::Hello(hello(&[
            crate::session::HOSTS_CAPABILITY,
        ])));
        assert!(
            !link.control_line_for(true, &old_ctrl_hello, &con),
            "control reader must stop immediately on incompatible Hello"
        );
        let cmsg = crx
            .await
            .expect("control handshake settled")
            .unwrap_err()
            .message();
        assert!(cmsg.contains(crate::link::WINDOWS_PATHS), "{cmsg}");
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn stopped_link_forwards_shared_hello_observation_before_stopping_reader() {
        struct CountingEvents(AtomicU64);
        impl Events for CountingEvents {
            fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
                Ok(())
            }
            fn on_remote_shared(&self, _host: Option<&str>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let events = Arc::new(CountingEvents(AtomicU64::new(0)));
        let link = Link::new(
            "vm-stopped".into(),
            Transport::Command { argv: vec![] },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        link.stop();

        let shared_hello = |role: Role| {
            let mut h = hello(&[crate::session::HOSTS_CAPABILITY]);
            h.role = role;
            h.host = "remote-id".into();
            h.name = "vm-stopped".into();
            h.shared = true;
            h
        };
        let (cwriter, _csent) = writer();
        let con = Answering::new(1, cwriter);
        assert!(!link.control_line(
            &encode(&Line::<ControlMsg>::Hello(shared_hello(Role::Control))),
            &con,
        ));
        let (dwriter, _dsent) = writer();
        let don = Answering::new(1, dwriter);
        assert!(matches!(
            link.parse_data_line(
                &encode(&Line::<DataMsg>::Hello(shared_hello(Role::Data))),
                &don,
            ),
            DataLine::Stop
        ));
        assert_eq!(events.0.load(Ordering::SeqCst), 2);
        assert!(link.is_remote_shared());
    }

    #[tokio::test]
    async fn supervise_reconnects_as_shared_client_when_control_pinned_synchronously_during_connect()
     {
        struct PinOnPeerAttach {
            link: Mutex<Option<std::sync::Weak<Link>>>,
        }
        impl Events for PinOnPeerAttach {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name == "river-pilot-attach"
                    && payload["state"] == "connected"
                    && payload["daemon"]["shared"] != true
                    && let Some(link) = self.link.lock().as_ref().and_then(std::sync::Weak::upgrade)
                    && !link.is_remote_shared()
                {
                    // Mirrors `peers::Sink::link_changed` discovering a
                    // remembered shared pin synchronously inside `control_up`.
                    link.pin_shared();
                    link.restart(Role::Control);
                    link.restart(Role::Data);
                }
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let hello_prefix = dir.path().join("sync-pin-hellos");
        let control_hello_log = dir.path().join("sync-pin-hellos.control.log");
        let data_hello_log = dir.path().join("sync-pin-hellos.data.log");
        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '%s|%s\n' "$role" "$line" >> '{hellos}.'"$role"'.log'
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"sync-pin-id","name":"vm-sync-pin","version":"","instance":"i-sync","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
while IFS= read -r _; do :; done
"#,
            hellos = hello_prefix.display(),
        );

        let events = Arc::new(PinOnPeerAttach {
            link: Mutex::new(None),
        });
        let link = Link::new(
            "vm-sync-pin".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        *events.link.lock() = Some(Arc::downgrade(&link));
        link.supervise_on(&tokio::runtime::Handle::current());

        let whole_lines = |path: &std::path::Path| -> String {
            let logged = fs_err::read_to_string(path).unwrap_or_default();
            logged[..logged.rfind('\n').map_or(0, |end| end + 1)].to_owned()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let ctl_reconnected = whole_lines(&control_hello_log)
                .lines()
                .any(|l| l.starts_with("control|") && l.contains(r#""host":"""#));
            let dat_reconnected = whole_lines(&data_hello_log)
                .lines()
                .any(|l| l.starts_with("data|") && l.contains(r#""host":"""#));
            if link.connected()
                && link.up(Role::Data)
                && link.state()["daemon"]["shared"] == true
                && ctl_reconnected
                && dat_reconnected
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        assert!(link.is_remote_shared());
        assert_eq!(
            link.state()["daemon"]["shared"],
            true,
            "supervise must reconnect Control as shared client instead of swallowing synchronous restart()"
        );
        assert!(
            !link
                .control
                .capabilities
                .lock()
                .iter()
                .any(|c| c == crate::link::HOST_RUN),
            "reconnected shared client must strip host_run"
        );
        let control_hellos = whole_lines(&control_hello_log);
        let data_hellos = whole_lines(&data_hello_log);
        assert!(
            control_hellos
                .lines()
                .any(|l| l.starts_with("control|") && l.contains(r#""host":"""#)),
            "control lane must reconnect with empty Hello.host: {control_hellos}"
        );
        assert!(
            data_hellos
                .lines()
                .any(|l| l.starts_with("data|") && l.contains(r#""host":"""#)),
            "data lane must reconnect with empty Hello.host: {data_hellos}"
        );

        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("link never ended");
    }

    fn iroh_ssh_link(script: &std::path::Path) -> Arc<Link> {
        Link::new(
            "peer-iroh".into(),
            Transport::Ssh {
                program: script.as_os_str().to_owned(),
                destination: "peer-iroh".into(),
                link: "river-pilot-daemon link".into(),
                attach: "river-pilot-daemon attach".into(),
                iroh_proxy: Some(crate::link::conn::IrohProxy {
                    endpoint: "fake-endpoint".into(),
                    command: "fake-iroh-proxy".into(),
                    fallback_ssh: true,
                }),
                native: false,
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        )
    }

    fn write_iroh_fake_ssh(dir: &std::path::Path) -> std::path::PathBuf {
        let script = dir.join("fake-ssh.sh");
        let iroh_ok = dir.join("iroh-ok");
        let body = format!(
            r#"#!/bin/sh
is_iroh=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) is_iroh=1 ;;
  esac
done
if [ "$is_iroh" -eq 1 ] && [ ! -f '{iroh_ok}' ]; then
  printf 'fake iroh unavailable\n' >&2
  exit 255
fi
printf '{ready}\n'
IFS= read -r line || exit 0
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-id","name":"peer-iroh","version":"","instance":"i-peer","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
while IFS= read -r _; do :; done
"#,
            iroh_ok = iroh_ok.display(),
            ready = crate::ssh::READY,
        );
        fs_err::write(&script, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        script
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dying_ssh_fallback_control_never_reports_connected_on_iroh_during_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_iroh_fake_ssh(dir.path());
        let link = iroh_ssh_link(&script);
        link.supervise_on(&tokio::runtime::Handle::current());

        // Wait until both Control and Data are connected on ssh_fallback.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let st = link.state();
            if st["state"] == "connected"
                && st["data"] == "up"
                && st["transport"] == "ssh_fallback"
                && link.control.connected_on_fallback.load(Ordering::Acquire)
                && link.data.connected_on_fallback.load(Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(link.state()["transport"], "ssh_fallback");

        // Hold `link.calls`, allow Iroh, clear the fallback as `reconnect_now`
        // does, and restart only Data. Data reconnects onto Iroh, publishes,
        // and then restarts Control off the dying SSH fallback
        // (`restart_other`). Control drops `control.writer` and blocks on
        // `calls` in `disconnected(Role::Control)`, before `state` turns
        // Reconnecting. Blocked there, it pins a runtime worker, and the
        // runtime may then drive no timers or I/O. So Data is up before
        // Control can block, and the window is watched from this OS thread,
        // awaiting nothing until the lock is released.
        fs_err::write(dir.path().join("iroh-ok"), b"1").unwrap();
        let link_for_lock = link.clone();
        let holder = std::thread::spawn(move || {
            let link = link_for_lock;
            let calls = link.calls.lock();
            {
                let mut fb = link.fallback.lock();
                fb.use_direct = false;
                fb.fast_used = false;
                fb.iroh_refused = false;
                fb.iroh_error = None;
            }
            link.restart(Role::Data);
            let in_window = || {
                !link.up(Role::Control)
                    && link.up(Role::Data)
                    && !link.data.connected_on_fallback.load(Ordering::Acquire)
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !in_window() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let window = (!link.up(Role::Control), link.up(Role::Data), link.state());
            drop(calls);
            window
        });
        let (ctl_down, data_up, mid) = holder.join().unwrap();

        assert!(ctl_down, "control should be frozen mid-disconnect");
        assert!(data_up, "data should already be up on Iroh");

        // CRITICAL INVARIANT: while Control's writer is None, `state()` must
        // NEVER report `state == "connected"` AND `transport == "iroh"`.
        assert!(
            !(mid["state"] == "connected" && mid["transport"] == "iroh"),
            "falsely reported connected+iroh while Control writer is None: {mid}"
        );

        // Once released, Control finishes transitioning and heals cleanly onto Iroh.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let st = link.state();
            if st["state"] == "connected"
                && st["data"] == "up"
                && st["transport"] == "iroh"
                && link.up(Role::Control)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let healed = link.state();
        assert_eq!(healed["state"], "connected");
        assert_eq!(healed["data"], "up");
        assert_eq!(healed["transport"], "iroh");
        assert!(link.up(Role::Control));

        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("link never ended");
    }

    #[tokio::test]
    async fn fallback_connect_finishing_after_reconnect_now_switches_to_iroh() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_iroh_fake_ssh(dir.path());
        let link = iroh_ssh_link(&script);

        // Simulate `reconnect_now()` having cleared `fb.use_direct = false` while
        // an in-flight fallback connect (`use_iroh = false`) is completing its
        // Hello handshake: `connect_with` must abort instead of publishing a
        // stale fallback connection with `transport == "iroh"`.
        link.fallback.lock().use_direct = false;
        let res = link.connect_with(Role::Control, false, true).await;
        assert!(
            matches!(res, Err(HandshakeError::TransportChanged)),
            "fallback connect finishing after fb.use_direct cleared must abort with TransportChanged, got: {res:?}"
        );
        assert!(
            !link.up(Role::Control),
            "aborted stale fallback connect must not publish Control writer"
        );
        assert_ne!(
            link.state()["state"],
            "connected",
            "aborted stale fallback connect must not publish Connected state"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_session_restart_never_kills_replacement_iroh_connection() {
        // 1. Coalescing contract on RestartSlot: `Any` always overrides `Session(_)`
        //    and `Session(_)` never downgrades an already-pending `Any`.
        let slot = RestartSlot::default();
        slot.request(Restart::Session(1));
        slot.request(Restart::Any);
        assert_eq!(slot.take(), Some(Restart::Any));
        slot.request(Restart::Any);
        slot.request(Restart::Session(2));
        assert_eq!(slot.take(), Some(Restart::Any));

        // 2. Live supervisor contract: a delayed `restart_session(Control, s1)`
        //    must NOT kill replacement Iroh session `s2`, while
        //    `restart_session(Control, s2)` MUST restart `s2` -> `s3`.
        let dir = tempfile::tempdir().unwrap();
        fs_err::write(dir.path().join("iroh-ok"), b"1").unwrap();
        let script = write_iroh_fake_ssh(dir.path());
        let link = iroh_ssh_link(&script);
        link.supervise_on(&tokio::runtime::Handle::current());

        let wait_up = |min_session: u64| {
            let link = link.clone();
            async move {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while tokio::time::Instant::now() < deadline {
                    if let Some(s) = link.active_session(Role::Control)
                        && s >= min_session
                        && link.state()["state"] == "connected"
                        && link.state()["transport"] == "iroh"
                    {
                        return s;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!(
                    "control never reached session >= {min_session}; state={}",
                    link.state()
                );
            }
        };

        let s1 = wait_up(1).await;
        link.restart(Role::Control);
        let s2 = wait_up(s1 + 1).await;
        assert!(s2 > s1);

        // Fire a stale session-tagged restart for `s1` while `s2` is active.
        link.restart_session(Role::Control, s1);
        // Wait until `supervise` has consumed and discarded the stale slot.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while link.control.restart.pending.lock().is_some()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            link.control.restart.pending.lock().is_none(),
            "stale session restart should be consumed and discarded"
        );
        assert_eq!(
            link.active_session(Role::Control),
            Some(s2),
            "stale restart_session(s1) must never kill replacement session s2"
        );

        // Now fire a matching session-tagged restart for `s2`: it MUST restart `s2 -> s3`.
        link.restart_session(Role::Control, s2);
        let s3 = wait_up(s2 + 1).await;
        assert!(s3 > s2);

        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("link never ended");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn synchronous_restart_inside_control_up_does_not_spin_reconnect_ssh_link() {
        // Mirrors `peers::Sink::link_changed` (`peers.rs:2633`) calling
        // `client.restart(Role::Control)` synchronously inside `control_up`'s
        // `river-pilot-attach` callback when an outdated peer connects over SSH.
        struct RestartOnConnect {
            link: Mutex<Option<std::sync::Weak<Link>>>,
            last_ctl_session: AtomicU64,
            connects: AtomicU64,
        }
        impl Events for RestartOnConnect {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name == "river-pilot-attach"
                    && payload["state"] == "connected"
                    && let Some(link) = self.link.lock().as_ref().and_then(std::sync::Weak::upgrade)
                {
                    let s = link.control.session.load(Ordering::Acquire);
                    if self.last_ctl_session.swap(s, Ordering::AcqRel) != s {
                        self.connects.fetch_add(1, Ordering::SeqCst);
                        link.restart(Role::Control);
                    }
                }
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        fs_err::write(dir.path().join("iroh-ok"), b"1").unwrap();
        let script = write_iroh_fake_ssh(dir.path());
        let events = Arc::new(RestartOnConnect {
            link: Mutex::new(None),
            last_ctl_session: AtomicU64::new(0),
            connects: AtomicU64::new(0),
        });
        let link = Link::new(
            "peer-outdated".into(),
            Transport::Ssh {
                program: script.as_os_str().to_owned(),
                destination: "peer-outdated".into(),
                link: "river-pilot-daemon link".into(),
                attach: "river-pilot-daemon attach".into(),
                iroh_proxy: Some(crate::link::conn::IrohProxy {
                    endpoint: "fake-endpoint".into(),
                    command: "fake-iroh-proxy".into(),
                    fallback_ssh: true,
                }),
                native: false,
            },
            Side {
                host: "my-host".into(),
                name: "my-host".into(),
                capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
                events: events.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        *events.link.lock() = Some(Arc::downgrade(&link));
        link.supervise_on(&tokio::runtime::Handle::current());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if link.active_session(Role::Control).is_some()
                && link.active_session(Role::Data).is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let s_ctl = link
            .active_session(Role::Control)
            .expect("control should connect");
        // Give the supervisor loop a brief window to ensure the drained
        // synchronous restart does NOT spin-reconnect Control.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            link.active_session(Role::Control),
            Some(s_ctl),
            "synchronous restart from control_up callback must not spin-reconnect an SSH link"
        );
        assert_eq!(
            events.connects.load(Ordering::SeqCst),
            1,
            "synchronous restart from control_up must be drained cleanly without spinning"
        );

        link.stop();
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .expect("link never ended");
    }

    #[test]
    fn data_disconnect_cannot_deliver_stale_connected_state_after_control_disconnect() {
        struct OrderedAttachEvents {
            link: Mutex<Option<std::sync::Weak<Link>>>,
            recorded: Mutex<Vec<Value>>,
            data_entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_data: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            control_recorded: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        }
        impl Events for OrderedAttachEvents {
            fn emit(&self, name: &str, payload: Value) -> Result<()> {
                if name != "river-pilot-attach" {
                    return Ok(());
                }
                // Re-entrantly reading `Link::state()` inside `river-pilot-attach`
                // (as `peers::Sink::link_changed` -> `emit_hosts` -> `summary()` does)
                // must never deadlock.
                if let Some(link) = self.link.lock().as_ref().and_then(std::sync::Weak::upgrade) {
                    let _ = link.state();
                }
                if payload["state"] == "connected"
                    && payload["data"] == "down"
                    && let Some(entered) = self.data_entered.lock().take()
                {
                    let _ = entered.send(());
                    if let Some(release) = self.release_data.lock().take() {
                        let _ = release.recv_timeout(Duration::from_secs(5));
                    }
                }
                let is_reconnecting = payload["state"] == "reconnecting";
                self.recorded.lock().push(payload);
                if is_reconnecting && let Some(recorded) = self.control_recorded.lock().take() {
                    let _ = recorded.send(());
                }
                Ok(())
            }
        }

        let (data_entered_tx, data_entered_rx) = std::sync::mpsc::channel();
        let (release_data_tx, release_data_rx) = std::sync::mpsc::channel();
        let (control_recorded_tx, control_recorded_rx) = std::sync::mpsc::channel();
        let events = Arc::new(OrderedAttachEvents {
            link: Mutex::new(None),
            recorded: Mutex::new(Vec::new()),
            data_entered: Mutex::new(Some(data_entered_tx)),
            release_data: Mutex::new(Some(release_data_rx)),
            control_recorded: Mutex::new(Some(control_recorded_tx)),
        });
        let link = Link::new(
            "peer".into(),
            Transport::Command { argv: Vec::new() },
            Side {
                host: "hub".into(),
                name: "hub".into(),
                capabilities: Vec::new(),
                events: events.clone(),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
        );
        *events.link.lock() = Some(Arc::downgrade(&link));

        let (control_writer, _control_sent) = writer();
        let (data_writer, _data_sent) = writer();
        link.control_opened(control_writer, &hello(&[]));
        *link.data.writer.lock() = Some(data_writer);
        link.control_up(&hello(&[]), false, false);
        link.data_up(false, false);
        events.recorded.lock().clear();

        let (data_done_tx, data_done_rx) = std::sync::mpsc::channel();
        let data_link = link.clone();
        let data_thread = std::thread::spawn(move || {
            let _ = data_link.disconnected(Role::Data, "reconnecting on request".into(), 0, false);
            let _ = data_done_tx.send(());
        });
        data_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("data disconnect should emit connected/data=down");

        let (control_started_tx, control_started_rx) = std::sync::mpsc::channel();
        let (control_done_tx, control_done_rx) = std::sync::mpsc::channel();
        let control_link = link.clone();
        let control_thread = std::thread::spawn(move || {
            let _ = control_started_tx.send(());
            let _ = control_link.disconnected(
                Role::Control,
                "peer answered nothing for 15001 ms after a ping".into(),
                0,
                false,
            );
            let _ = control_done_tx.send(());
        });
        control_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("control disconnect thread should start");
        // Give control disconnect a generous window to overtake if attach emission is not serialized.
        let _ = control_recorded_rx.recv_timeout(Duration::from_millis(300));
        let _ = release_data_tx.send(());

        data_done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("data disconnect thread deadlocked");
        control_done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("control disconnect thread deadlocked");
        data_thread.join().expect("data thread panicked");
        control_thread.join().expect("control thread panicked");

        assert_eq!(link.state()["state"], "reconnecting");
        let recorded = events.recorded.lock();
        let states: Vec<(&str, Option<&str>)> = recorded
            .iter()
            .map(|payload| {
                (
                    payload["state"].as_str().unwrap_or(""),
                    payload["data"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            states,
            vec![("connected", Some("down")), ("reconnecting", None)],
            "stale data=down snapshot must never be delivered after control transitions to reconnecting"
        );
    }

    #[test]
    fn outbound_warp_filter_strips_ordered_warps_for_older_peers_only() {
        let frame: Arc<str> = serde_json::to_string(&Frame::Event {
            event: "river-pilot-warps".into(),
            payload: json!([
                {"id": "w-plain", "name": "Plain"},
                {"id": "w-ordered", "name": "Ordered", "standingOrders": "Keep it short"}
            ]),
            from: None,
        })
        .unwrap()
        .into();

        let older = filter_outbound_warps(frame.clone(), false);
        assert!(older.contains("w-plain"));
        assert!(!older.contains("w-ordered"));

        let newer = filter_outbound_warps(frame, true);
        assert!(newer.contains("w-plain"));
        assert!(newer.contains("w-ordered"));
    }
}

fn filter_outbound_warps(line: Arc<str>, peer_supports_warp_orders: bool) -> Arc<str> {
    let line = super::serve::strip_shared_warps(line);
    if !peer_supports_warp_orders {
        super::serve::strip_ordered_warps(line)
    } else {
        line
    }
}
