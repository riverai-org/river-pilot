//! The daemon's side of a link: the control and data connections a client
//! opened with a `Hello`, each with its own writer, and the forwarder that
//! paces and coalesces broadcast frames for one client.

use std::panic::AssertUnwindSafe;
use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::FutureExt;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines, ReadBuf},
    sync::{broadcast, mpsc, oneshot, watch},
};
use tracing::{debug, error, info, warn};

use super::{
    LINK_ERROR, Lane,
    client::REPLAY_UNKNOWN,
    delta::Encoder,
    wire::{CallId, ClientId, ControlMsg, DataMsg, Hello, Line, Outcome, encode},
};
use crate::{
    action::Actor,
    app::{Core, Events, Platform},
    peers,
    session::{self, Frame, PlatformFrame, RESYNC, Request, Watches},
};

pub const BROADCAST_CAPACITY: usize = 4096;

/// What every session of this daemon is fed: the frames its core emits,
/// and the window focus the attached app's session stands in with.
pub struct Broadcast {
    pub frames: broadcast::Sender<Arc<str>>,
    focused: AtomicBool,
    /// The attached session the window focus belongs to. A session clears
    /// focus only while it is this one, so a slow teardown of the session
    /// before cannot clear what its replacement set.
    pub focus_owner: AtomicU64,
    /// Held across every ownership check and focus change.
    pub focus_transition: parking_lot::Mutex<()>,
    /// The thread the focused client window shows, or `None` for a client
    /// that predates saying so and is taken to show the selection.
    shown: parking_lot::Mutex<Option<Option<String>>>,
    /// The focus of the window attached to this daemon itself, apart from
    /// any a linked host relays here, and the window session it belongs
    /// to: what this daemon relays to the hosts it dials.
    own_focused: AtomicBool,
    pub own_owner: AtomicU64,
    /// The daemon's runtime, which this machine's sleep assertion releases
    /// on (`keep_awake::set`) whichever thread reports agents' activity: a
    /// settings reload reports it from the config watcher's thread, which
    /// runs none. `None` for a broadcast that is not a daemon's (`default`,
    /// a test's), which holds no assertion.
    runtime: Option<tokio::runtime::Handle>,
    /// Whether this daemon is in shared mode (`shared-daemon.toml`); suppresses
    /// daemon-pushed `open_path` frames and gates `open_url` to a sole isolated
    /// `SHARED_CLIENT` session.
    shared: AtomicBool,
    /// Attached app clients (Control + Data, isolated or standard), keyed by
    /// `ClientId` so shared-mode `open_url` can verify there is exactly one
    /// attached window and deliver directly to that window without entering
    /// `self.frames`.
    app_clients: Mutex<HashMap<ClientId, AppClient>>,
    next_data_session: AtomicU64,
}

#[derive(Default)]
struct AppClient {
    shared_client: bool,
    connections: usize,
    data_urls: Option<(u64, mpsc::UnboundedSender<Arc<str>>)>,
}

/// A broadcast that is not a daemon's: it holds no sleep assertion
/// (`Broadcast::for_daemon`).
impl Default for Broadcast {
    fn default() -> Self {
        Self {
            frames: broadcast::channel(BROADCAST_CAPACITY).0,
            focused: AtomicBool::new(false),
            focus_owner: AtomicU64::new(0),
            focus_transition: parking_lot::Mutex::new(()),
            shown: parking_lot::Mutex::new(None),
            own_focused: AtomicBool::new(false),
            own_owner: AtomicU64::new(0),
            runtime: None,
            shared: AtomicBool::new(false),
            app_clients: Mutex::default(),
            next_data_session: AtomicU64::new(0),
        }
    }
}

pub struct AppConnectionGuard {
    broadcast: Arc<Broadcast>,
    client: ClientId,
    data_session: Option<u64>,
}

impl Drop for AppConnectionGuard {
    fn drop(&mut self) {
        let mut clients = self.broadcast.app_clients.lock();
        if let Some(entry) = clients.get_mut(&self.client) {
            if let Some(session) = self.data_session
                && entry
                    .data_urls
                    .as_ref()
                    .is_some_and(|(current, _)| *current == session)
            {
                entry.data_urls = None;
            }
            entry.connections = entry.connections.saturating_sub(1);
            if entry.connections == 0 {
                clients.remove(&self.client);
            }
        }
    }
}

impl Broadcast {
    pub fn track_app_control(
        self: &Arc<Self>,
        client: ClientId,
        shared_client: bool,
    ) -> AppConnectionGuard {
        let mut clients = self.app_clients.lock();
        let entry = clients.entry(client.clone()).or_insert_with(|| AppClient {
            shared_client,
            connections: 0,
            data_urls: None,
        });
        entry.shared_client &= shared_client;
        entry.connections += 1;
        AppConnectionGuard {
            broadcast: self.clone(),
            client,
            data_session: None,
        }
    }

    pub fn track_app_data(
        self: &Arc<Self>,
        client: ClientId,
        shared_client: bool,
    ) -> (
        AppConnectionGuard,
        Option<mpsc::UnboundedReceiver<Arc<str>>>,
    ) {
        let mut clients = self.app_clients.lock();
        let entry = clients.entry(client.clone()).or_insert_with(|| AppClient {
            shared_client,
            connections: 0,
            data_urls: None,
        });
        entry.shared_client &= shared_client;
        entry.connections += 1;
        let (data_session, rx) = if entry.shared_client {
            let session = self.next_data_session.fetch_add(1, Ordering::Relaxed) + 1;
            let (tx, rx) = mpsc::unbounded_channel();
            entry.data_urls = Some((session, tx));
            (Some(session), Some(rx))
        } else {
            entry.data_urls = None;
            (None, None)
        };
        (
            AppConnectionGuard {
                broadcast: self.clone(),
                client,
                data_session,
            },
            rx,
        )
    }
}

impl Broadcast {
    /// The daemon's broadcast: it also holds this machine's sleep
    /// assertion, released on `runtime`, the daemon's.
    pub fn for_daemon(runtime: tokio::runtime::Handle) -> Self {
        Self {
            runtime: Some(runtime),
            ..Self::default()
        }
    }

    /// The attached window's focus and what it shows: `None` from a
    /// client that predates saying which thread.
    pub fn set_shown(&self, focused: bool, thread: Option<Option<String>>) {
        *self.shown.lock() = thread;
        self.focused.store(focused, Ordering::Relaxed);
    }

    /// Whether the window attached to this daemon itself is focused, as
    /// against a window a linked host relays the focus of.
    pub fn own_focused(&self) -> bool {
        self.own_focused.load(Ordering::Relaxed)
    }

    pub fn set_own_focused(&self, focused: bool) {
        self.own_focused.store(focused, Ordering::Relaxed);
    }

    pub fn send(&self, frame: &Frame) {
        match serde_json::to_string(frame) {
            Ok(line) => {
                let _ = self.frames.send(line.into());
            }
            Err(error) => warn!(error = %format!("{error:#}"), "serializing a session frame"),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.frames.subscribe()
    }
}

impl Events for Broadcast {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        debug!(event = name, kind = ?payload.get("kind"), "event");
        self.send(&Frame::Event {
            event: name.to_owned(),
            payload,
            from: None,
        });
        Ok(())
    }

    fn emit_from(&self, from: &str, name: &str, payload: Value) -> Result<()> {
        debug!(event = name, from, kind = ?payload.get("kind"), "replica event");
        self.send(&Frame::Event {
            event: name.to_owned(),
            payload,
            from: Some(from.to_owned()),
        });
        Ok(())
    }
}

/// Validates a URL before opening it in the user's browser or relaying an
/// `open_url` frame: rejects whitespace, control characters, unparseable URLs,
/// missing hosts, and any scheme other than `http` or `https` (e.g. `file://`,
/// `smb://`, `ssh://`, `javascript:`, or custom OS protocol handlers).
pub fn validate_open_url(url: &str) -> Result<()> {
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        bail!("Refusing to open URL containing whitespace or control characters");
    }
    let parsed = reqwest::Url::parse(url).with_context(|| format!("Invalid URL: {url}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => bail!(
            "Refusing to open URL with unsupported scheme {scheme:?}; only http and https are allowed"
        ),
    }
    if parsed.host_str().is_none() {
        bail!("Refusing to open URL without a host: {url}");
    }
    Ok(())
}

impl Platform for Broadcast {
    fn show_notification(
        &self,
        title: &str,
        body: &str,
        sound: &str,
        target: Option<&crate::notify::NotificationTarget>,
    ) {
        self.send(&Frame::Platform(PlatformFrame::Notification {
            title: title.to_owned(),
            body: body.to_owned(),
            sound: sound.to_owned(),
            from: None,
            target: target.cloned(),
        }));
    }

    fn set_badge(&self, count: Option<i64>) {
        self.send(&Frame::Platform(PlatformFrame::Badge { count }));
    }

    fn keep_awake(&self, busy: bool, enabled: bool) {
        if let Some(runtime) = &self.runtime {
            crate::keep_awake::set(runtime, busy, enabled);
        }
        self.send(&Frame::Platform(PlatformFrame::KeepAwake { busy, enabled }));
    }

    fn open_url(&self, url: &str) -> Result<()> {
        validate_open_url(url)?;
        if self.shared.load(Ordering::Acquire) {
            let tx = {
                let clients = self.app_clients.lock();
                match clients.len() {
                    0 => bail!(
                        "Opening browser URLs automatically from a shared daemon requires an isolated shared-client window"
                    ),
                    1 => {
                        let sole = clients.values().next().expect("checked len == 1");
                        if !sole.shared_client {
                            bail!(
                                "Opening browser URLs automatically from a shared daemon requires an isolated shared-client window"
                            );
                        }
                        let Some((_, tx)) = &sole.data_urls else {
                            bail!(
                                "No isolated shared-client data connection is attached to open {url} in"
                            );
                        };
                        tx.clone()
                    }
                    _ => bail!(
                        "Opening browser URLs automatically from a shared daemon is disabled while multiple windows are attached"
                    ),
                }
            };
            let line: Arc<str> = encode(&Line::Msg(DataMsg::Platform(PlatformFrame::OpenUrl {
                url: url.to_owned(),
                from: None,
            })))
            .into();
            tx.send(line).map_err(|_| {
                anyhow::anyhow!("No isolated shared-client window is attached to open {url} in")
            })?;
            return Ok(());
        }
        if self.frames.receiver_count() == 0 {
            bail!("No app is attached to open {url} in")
        }
        self.send(&Frame::Platform(PlatformFrame::OpenUrl {
            url: url.to_owned(),
            from: None,
        }));
        Ok(())
    }

    fn open_path(&self, path: &std::path::Path) -> Result<()> {
        if self.shared.load(Ordering::Acquire) {
            bail!("Opening local paths from a shared daemon is disabled");
        }
        if self.frames.receiver_count() == 0 {
            bail!("No app is attached to open {} in", path.display())
        }
        self.send(&Frame::Platform(PlatformFrame::OpenPath {
            path: path.to_string_lossy().into_owned(),
            from: None,
        }));
        Ok(())
    }

    fn is_focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }

    fn window_focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }

    /// Only a window from before the split link reports focus this way:
    /// `Request::Focus`, which a linked daemon is refused.
    fn set_focused(&self, focused: bool, thread: Option<&str>) {
        *self.shown.lock() = thread.map(|thread| Some(thread.to_owned()));
        self.focused.store(focused, Ordering::Relaxed);
        self.set_own_focused(focused);
    }

    fn shows(&self, thread: &str) -> bool {
        match &*self.shown.lock() {
            None => true,
            Some(shown) => shown.as_deref() == Some(thread),
        }
    }

    fn set_shared_daemon(&self, shared: bool) {
        self.shared.store(shared, Ordering::Release);
    }
}

/// Who a connection's other end is, which decides what it is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// An app: every frame, relayed ones included.
    App,
    /// A peer daemon: this daemon's own frames only, so nothing is relayed
    /// twice; the badge and the sleep assertion are this machine's.
    Peer,
}

/// Filters platform opener frames on a shared daemon's shared broadcast bus:
/// `open_path` and broadcast `open_url` are never forwarded from the shared
/// bus; allowed shared-mode `open_url` callbacks are delivered directly to the
/// sole isolated `SHARED_CLIENT` session's private channel instead.
pub(crate) fn allow_platform_frame(shared_daemon: bool, line: &str) -> bool {
    if !shared_daemon {
        return true;
    }
    !line.starts_with(r#"{"platform":"open_path""#)
        && !line.starts_with(r#"{"platform":"open_url""#)
}

/// Suppresses `river-pilot-shares-changed` and `river-pilot-team-shares-changed`
/// broadcast events on shared daemons and `shared_client` sessions.
pub(crate) fn allow_share_event(shared: bool, line: &str) -> bool {
    !shared
        || (!line.starts_with(r#"{"event":"river-pilot-shares-changed""#)
            && !line.starts_with(r#"{"event":"river-pilot-team-shares-changed""#))
}

/// Suppresses module-declared host-only latest events whenever this daemon runs
/// in shared mode (`core.state.peers.is_shared()`) or the session is a
/// `shared_client`. Enforced server-side so a teammate's personal daemon
/// reconnecting to a shared host with an empty `Hello.host` and no
/// `SHARED_CLIENT` capability still never receives host-private telemetry.
pub(crate) fn allow_host_only_module_event(
    shared_daemon: bool,
    shared_client: bool,
    line: &str,
) -> bool {
    (!shared_daemon && !shared_client)
        || crate::modules::host_only_latest_event_in_frame(line).is_none()
}

/// Withholds team-sharing capabilities from `Hello.capabilities` for shared
/// daemons and `shared_client` sessions.
pub(crate) fn filter_hello_capabilities(mut hello: Hello, shared_client: bool) -> Hello {
    if shared_client || hello.shared {
        hello.capabilities.retain(|c| {
            c != crate::github_cli::METHOD
                && c != super::TEAM_SHARING
                && c != super::TEAM_SHARING_HUMAN_APPROVAL
                && c != super::TEAM_SHARING_MANAGEMENT
                && c != super::TEAM_SHARING_PEERS
        });
    }
    hello
}

/// Only the frame's own `from` says where it came from; a payload with a
/// `from` of its own (a peer message names its sender) is this daemon's
/// event like any other.
pub fn wanted(line: &str, audience: Audience) -> bool {
    let own = || {
        !line.contains(r#""from":"#)
            || serde_json::from_str::<FromHead>(line).is_ok_and(|head| head.from.is_none())
    };
    let host_only = line.starts_with(r#"{"event":"river-pilot-phones""#)
        || line.starts_with(r#"{"event":"river-pilot-notices""#)
        || line.starts_with(r#"{"event":"river-pilot-warp-budgets""#)
        || line.starts_with(r#"{"event":"river-pilot-min-client-version""#)
        || crate::modules::host_only_latest_event_in_frame(line).is_some();
    if audience == Audience::App {
        // Every frame but the repository URLs `repo_urls::publish` sends peers,
        // and never a peer's phones status or Needs-you notices.
        if host_only {
            return own();
        }
        return !line.starts_with(r#"{"event":"river-pilot-repo-urls""#) || !own();
    }
    if host_only
        || line.starts_with(r#"{"platform":"badge""#)
        || line.starts_with(r#"{"platform":"keep_awake""#)
    {
        return false;
    }
    own()
}

/// How often a hub that tails this daemon's log hears its head even when
/// it did not move, so a notice lost on the way is never the last.
const PEER_HEAD_REPEAT: Duration = Duration::from_secs(30);
/// How long commits gather before the next notice.
const PEER_HEAD_SETTLE: Duration = Duration::from_millis(50);
/// How long commits gather after a look that found nothing to announce:
/// most commits are rows of other hosts' threads, which move no head here.
const PEER_HEAD_IDLE: Duration = Duration::from_millis(250);

#[derive(Deserialize)]
struct TailHead<'a> {
    #[serde(borrow)]
    payload: Option<TailPayload<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailPayload<'a> {
    #[serde(borrow)]
    thread_id: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    kind: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    item: Option<TailItem<'a>>,
}

#[derive(Deserialize)]
struct TailItem<'a> {
    #[serde(borrow)]
    kind: Option<std::borrow::Cow<'a, str>>,
}

/// Whether a hub that tails this daemon's log (`link::wire::PEER_TAIL`) is
/// sent broadcast frame `line`. It reads the threads and warps from the
/// log, so it is sent the runtime events of the thread its window `shows`
/// alone, and of every other thread only what no row holds (its running
/// tools, whether it compacts) and the questions, approvals and alerts the
/// user may answer at once. Every frame that is not a thread's row passes.
pub(crate) fn tail_peer_wants(line: &str, shows: impl Fn(&str) -> bool) -> bool {
    if line.starts_with(r#"{"event":"river-pilot-warps""#) {
        return false;
    }
    if !line.starts_with(r#"{"event":"river-pilot-event""#) {
        return true;
    }
    let Ok(TailHead {
        payload: Some(payload),
    }) = serde_json::from_str::<TailHead>(line)
    else {
        return true;
    };
    let Some(thread) = payload.thread_id else {
        return true;
    };
    if shows(&thread) {
        return true;
    }
    match payload.kind.as_deref() {
        Some("tools" | "compacting" | "threadDeleted") => true,
        Some("item") => payload
            .item
            .and_then(|item| item.kind)
            .is_some_and(|kind| matches!(&*kind, "approval" | "question" | "system")),
        _ => false,
    }
}

/// Sends a hub that tails this daemon's log a `peers::PEER_HEAD` notice
/// each time this daemon's own rows it follows change, and every
/// `PEER_HEAD_REPEAT` regardless, for as long as its data connection lasts.
async fn peer_heads(core: Core, frames: mpsc::Sender<Arc<str>>) {
    let mut announcer = Some(crate::sync::Announcer::peer());
    let mut repeat = tokio::time::interval_at(
        tokio::time::Instant::now() + PEER_HEAD_REPEAT,
        PEER_HEAD_REPEAT,
    );
    repeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut again = true;
    loop {
        let wake = crate::log::COMMITTED.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();
        let Some(mut looking) = announcer.take() else {
            return;
        };
        let reading = core.clone();
        let looked = core
            .runtime()
            .spawn_blocking(move || {
                let due = looking.due(&reading.state.reader.lock().conn, again);
                (looking, due)
            })
            .await;
        let Ok((looked, due)) = looked else {
            return;
        };
        announcer = Some(looked);
        let settle = match &due {
            Ok(Some(_)) => PEER_HEAD_SETTLE,
            _ => PEER_HEAD_IDLE,
        };
        match due {
            Ok(Some(payload)) => {
                let Ok(payload) = serde_json::value::to_raw_value(&payload) else {
                    return;
                };
                let line = encode(&Line::Msg(DataMsg::Event {
                    name: crate::peers::PEER_HEAD.to_owned(),
                    payload,
                }));
                if frames.send(line.into()).await.is_err() {
                    return;
                }
            }
            Ok(None) => {}
            Err(error) => {
                debug!(error = %format!("{error:#}"), "reading the log head for a linked hub")
            }
        }
        again = tokio::select! {
            () = &mut wake => false,
            _ = repeat.tick() => true,
        };
        tokio::time::sleep(settle).await;
    }
}

/// A daemon that dialed this one, reached over the connections it opened:
/// this daemon's calls go down control and their replies come back by id.
/// A call whose `Request::lane` is data goes down the data connection
/// instead while that connection answers calls (`link::DATA_CALLS`), as the
/// dialer's own calls do, so a large one never holds up control.
pub struct Calls {
    name: String,
    out: Mutex<Option<mpsc::UnboundedSender<Arc<str>>>>,
    /// The data connection's line sender, while that connection's hello
    /// named `link::DATA_CALLS`.
    data: Mutex<Option<mpsc::UnboundedSender<Arc<str>>>>,
    /// What the peer's latest hello said it can run.
    capabilities: Mutex<Vec<String>>,
    /// The `INSTANCE` the peer's latest hello named.
    instance: Mutex<String>,
    /// The OS and home directory the peer named in its latest hello, if any.
    os: Mutex<Option<String>>,
    home: Mutex<Option<String>>,
    next_id: AtomicU64,
    /// The calls waiting for a reply, by id, each until it is answered,
    /// fails or its caller stops waiting (`Waiting`).
    pending: Mutex<HashMap<u64, Pending>>,
    /// When the peer last sent a line on either of its connections. It
    /// pings both every second, so a long silence means its end is gone
    /// even while the connections stay open.
    heard: Mutex<tokio::time::Instant>,
    /// Bumped by `close`; every connection the peer has open ends on it.
    closing: watch::Sender<u64>,
    /// Counts the control connections the peer opened.
    opens: AtomicU64,
}

impl Calls {
    pub fn new(name: String) -> Self {
        Self {
            name,
            out: Mutex::new(None),
            data: Mutex::new(None),
            capabilities: Mutex::new(Vec::new()),
            instance: Mutex::new(String::new()),
            os: Mutex::new(None),
            home: Mutex::new(None),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            heard: Mutex::new(tokio::time::Instant::now()),
            closing: watch::Sender::new(0),
            opens: AtomicU64::new(0),
        }
    }

    /// Records what the peer said it can run in its latest hello.
    pub fn set_capabilities(&self, capabilities: &[String]) {
        *self.capabilities.lock() = capabilities.to_vec();
    }

    /// Whether the peer's latest hello named `capability`.
    pub fn can(&self, capability: &str) -> bool {
        self.capabilities.lock().iter().any(|c| c == capability)
    }

    /// Thread flags the peer's latest hello advertised support for.
    pub fn supported_flags(&self) -> std::collections::BTreeSet<String> {
        crate::link::supported_flags(&self.capabilities.lock())
    }

    /// Records the `INSTANCE` the peer named in its latest hello.
    pub fn set_instance(&self, instance: &str) {
        *self.instance.lock() = instance.to_owned();
    }

    /// Records the OS and home directory the peer named in its latest hello.
    pub fn set_host_env(&self, os: Option<&str>, home: Option<&str>) {
        *self.os.lock() = os.map(str::to_owned);
        *self.home.lock() = home.map(str::to_owned);
    }

    /// Why the peer cannot take `request`, when it lacks the capability
    /// `request` needs.
    fn unsupported(&self, request: &Request) -> Option<anyhow::Error> {
        if request
            .cwd()
            .is_some_and(crate::legacy::is_windows_local_path)
            && !self.can(crate::link::WINDOWS_PATHS)
        {
            warn!(
                host = %self.name,
                call = request.name(),
                capability = crate::link::WINDOWS_PATHS,
                "refusing a Windows-path call to a peer that lacks windows_paths"
            );
            return Some(anyhow::anyhow!(
                "The daemon on {} cannot run {}; update it with `river-pilot daemon install {}`",
                self.name,
                crate::link::WINDOWS_PATHS,
                self.name
            ));
        }
        if request.requires_no_trace() && !self.can(crate::link::THREAD_NO_TRACE) {
            warn!(
                host = %self.name,
                call = request.name(),
                capability = crate::link::THREAD_NO_TRACE,
                "refusing a locked no-trace handoff to a peer that lacks thread_no_trace"
            );
            return Some(anyhow::anyhow!(
                "Update River Pilot on {} before moving this thread there.",
                self.name
            ));
        }
        let needed = request.requires()?;
        if self.can(needed) {
            return None;
        }
        if needed == crate::link::WARP_TOKEN_BUDGETS {
            return Some(anyhow::anyhow!(
                "Update River Pilot on {} to use token budgets.",
                self.name
            ));
        }
        Some(anyhow::anyhow!(
            "The daemon on {} cannot run {needed}; update it with `river-pilot daemon install {}`",
            self.name,
            self.name
        ))
    }

    /// The peer sent a line on one of its connections.
    fn heard(&self) {
        *self.heard.lock() = tokio::time::Instant::now();
    }

    fn opened(&self, out: mpsc::UnboundedSender<Arc<str>>) {
        self.opens.fetch_add(1, Ordering::Relaxed);
        *self.out.lock() = Some(out);
    }

    /// The connection that opened with `out` ended. One that ended after
    /// its replacement opened leaves the replacement's sender and calls
    /// alone.
    fn closed(&self, out: &mpsc::UnboundedSender<Arc<str>>) {
        {
            let mut current = self.out.lock();
            if !current
                .as_ref()
                .is_some_and(|sender| sender.same_channel(out))
            {
                return;
            }
            *current = None;
        }
        for (_, call) in self.pending.lock().drain() {
            let _ = call.reply.send(Err(anyhow::anyhow!(
                "{LINK_ERROR}{} disconnected",
                self.name
            )));
        }
    }

    /// A data connection that answers calls opened with `out`.
    fn data_opened(&self, out: mpsc::UnboundedSender<Arc<str>>) {
        *self.data.lock() = Some(out);
    }

    /// The data connection that opened with `out` ended: the calls that
    /// went on it fail, as control's do when it ends, whether or not a
    /// replacement opened since; the replacement and its calls go on.
    fn data_closed(&self, out: &mpsc::UnboundedSender<Arc<str>>) {
        let mut current = self.data.lock();
        if current
            .as_ref()
            .is_some_and(|sender| sender.same_channel(out))
        {
            *current = None;
        }
        let mut pending = self.pending.lock();
        let dropped: Vec<u64> = pending
            .iter()
            .filter(|(_, call)| {
                call.data
                    .as_ref()
                    .is_some_and(|data| data.same_channel(out))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in dropped {
            if let Some(call) = pending.remove(&id) {
                let _ = call.reply.send(Err(anyhow::anyhow!(
                    "{LINK_ERROR}the data connection to {} dropped",
                    self.name
                )));
            }
        }
    }

    /// How many calls wait for a reply.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.pending.lock().len()
    }

    fn resolve(&self, id: CallId, outcome: Outcome) {
        if let Some(call) = self.pending.lock().remove(&id.0) {
            let _ = call.reply.send(match outcome {
                Outcome::Ok(raw) => serde_json::from_str(raw.get()).map_err(Into::into),
                Outcome::Refused(reason) => Err(anyhow::anyhow!(reason)),
            });
        }
    }
}

/// A call waiting for its reply: where the reply goes, and the data
/// connection it went on, if any, whose drop fails it.
struct Pending {
    reply: oneshot::Sender<Result<Value>>,
    data: Option<mpsc::UnboundedSender<Arc<str>>>,
}

/// A request's entry in `Calls::pending`, removed however the request
/// ends: answered, failed, timed out, or dropped by its caller.
struct Waiting<'a> {
    calls: &'a Calls,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.calls.pending.lock().remove(&self.id);
    }
}

impl peers::Session for Calls {
    fn data_calls(&self) -> bool {
        self.data.lock().is_some()
    }

    fn request(
        &self,
        request: Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let lane_open =
                self.connected() || (request.lane() == Lane::Data && self.data.lock().is_some());
            if !lane_open {
                bail!("{LINK_ERROR}{} disconnected", self.name);
            }
            if let Some(refused) = self.unsupported(&request) {
                return Err(refused);
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let deadline = request.peer_timeout();
            let (reply, replied) = oneshot::channel();
            // Entered under the data lock, so a drop of that connection
            // either comes first, and the call goes on control, or fails it.
            let data = {
                let data_lock = (request.lane() == Lane::Data).then(|| self.data.lock());
                let data = data_lock.as_ref().and_then(|data| (**data).clone());
                self.pending.lock().insert(
                    id,
                    Pending {
                        reply,
                        data: data.clone(),
                    },
                );
                data
            };
            let _waiting = Waiting { calls: self, id };
            let sent = match data {
                Some(data) => data
                    .send(
                        encode(&Line::Msg(DataMsg::Call {
                            id: CallId(id),
                            request,
                        }))
                        .into(),
                    )
                    .is_ok(),
                None => {
                    let line: Arc<str> = encode(&Line::Msg(ControlMsg::Call {
                        id: CallId(id),
                        request,
                        replay: false,
                    }))
                    .into();
                    self.out
                        .lock()
                        .as_ref()
                        .is_some_and(|out| out.send(line).is_ok())
                }
            };
            if !sent {
                bail!("{LINK_ERROR}{} disconnected", self.name);
            }
            let Some(deadline) = deadline else {
                return match replied.await {
                    Ok(result) => result,
                    Err(_) => bail!("{LINK_ERROR}{} disconnected", self.name),
                };
            };
            match tokio::time::timeout(deadline, replied).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => bail!("{LINK_ERROR}{} disconnected", self.name),
                Err(_) => bail!(
                    "{LINK_ERROR}{} did not answer within {}s",
                    self.name,
                    deadline.as_secs()
                ),
            }
        })
    }

    fn connected(&self) -> bool {
        self.out.lock().is_some()
    }

    fn state(&self) -> Value {
        let mut daemon = serde_json::json!({
            "capabilities": *self.capabilities.lock(),
        });
        if let Some(os) = self.os.lock().as_deref() {
            daemon["os"] = serde_json::json!(os);
        }
        if let Some(home) = self.home.lock().as_deref() {
            daemon["home"] = serde_json::json!(home);
        }
        serde_json::json!({
            "state": if self.connected() { "connected" } else { "reconnecting" },
            "host": self.name,
            "inbound": true,
            // As a dialed peer's link state carries its hello, so a window
            // offers only what the thread's owner runs.
            "daemon": daemon,
        })
    }

    fn instance(&self) -> String {
        self.instance.lock().clone()
    }

    fn connection(&self) -> u64 {
        self.opens.load(Ordering::Relaxed)
    }

    fn silent_for(&self) -> Option<Duration> {
        Some(self.heard.lock().elapsed())
    }

    fn close(&self) {
        self.closing.send_modify(|closes| *closes += 1);
    }
}

/// A connection's reader that counts every byte read, mid-line included,
/// as hearing from the peer once `HeardBy::set` names its calls: a peer
/// sending one long line is still there.
pub struct Hearing<R> {
    inner: R,
    by: HeardBy,
}

impl<R> Hearing<R> {
    pub fn new(inner: R, by: HeardBy) -> Self {
        Self { inner, by }
    }
}

/// The calls a `Hearing` reader reports to, named once its hello says
/// which peer it is; an app's connection never names one.
#[derive(Clone, Default)]
pub struct HeardBy(Arc<Mutex<Option<Arc<Calls>>>>);

impl HeardBy {
    pub fn set(&self, calls: Arc<Calls>) {
        *self.0.lock() = Some(calls);
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Hearing<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        if buf.filled().len() > before
            && let Some(calls) = &*this.by.0.lock()
        {
            calls.heard();
        }
        polled
    }
}

/// Who is on the other end of a link's connections and what this daemon
/// does with what they send up: an app sends calls; a peer daemon also
/// takes this daemon's calls on its control connection and sends its own
/// frames up its data connection.
pub struct Inbound {
    pub actor: Actor,
    pub audience: Audience,
    pub calls: Option<Arc<Calls>>,
    pub on_event: Option<Arc<dyn Fn(DataMsg) + Send + Sync>>,
    /// The peer's hello named `link::DATA_CALLS`: on its data connection it
    /// answers calls (`Calls`).
    pub answers_on_data: bool,
    /// Its hello named `link::PARKS_MAY_HAVE_RUN` (`parks`): it is told a
    /// call that failed inside this daemon may have run.
    pub parks: bool,
    /// Whether `Request::SimulatorLifecycle` requires a verified `local_probe`
    /// on this connection (`SHARED_CLIENT`, `CONSENT_CAPABILITY`, or shared
    /// daemon).
    pub require_simulator_probe: bool,
    /// Whether this connection is a remote shared-daemon client (either a
    /// one-way personal daemon dialing a shared daemon or an isolated
    /// `SHARED_CLIENT` window): refuses host-admin and peer-only RPCs.
    pub shared_client: bool,
    /// Whether the far end negotiated `link::DELTA_REV`, permitting running
    /// deltas to carry advancing `item.rev` and `emitSeq` metadata.
    pub delta_rev: bool,
    /// Whether the far end negotiated `link::wire::DELTA_TOOL`, permitting
    /// running `"tool"` items to travel as deltas.
    pub delta_tool: bool,
    /// Whether the attached window negotiated `link::TRANSCRIPT_STALE_RESET`,
    /// allowing surgical `river-pilot-transcript-stale` invalidations for
    /// inherited fork history instead of falling back to `DataMsg::Rebase`.
    pub stale_reset: bool,
    /// Whether the far end's data hello offered `link::DATA_ZSTD`: this
    /// daemon accepts, and the connection is zstd past each end's hello.
    pub data_zstd: bool,
    /// Whether an incoming peer advertised `link::WINDOWS_PATHS` in its hello
    /// (populated for both bidirectional peers and `one_way_peer` shared links).
    pub peer_supports_windows_paths: bool,
    /// Whether the peer on this connection advertised `link::THREAD_FLAGS`.
    pub peer_supports_thread_flags: bool,
    /// Specific thread flags the peer advertised support for in its hello.
    pub peer_supported_flags: std::collections::BTreeSet<String>,
    pub peer_supports_warp_orders: bool,
    pub peer_supports_no_trace: bool,
    /// Per-session direct frames (e.g. shared-mode `open_url` bound to a sole
    /// isolated `SHARED_CLIENT` session so no broadcast subscriber can receive it).
    pub direct_frames: Mutex<Option<mpsc::UnboundedReceiver<Arc<str>>>>,
    /// When a flavor registers `RemoteDaemonFallback` and the peer's hello
    /// lacks `RIVER_PILOT_EVENTS`, translate wire event names between this
    /// prefix and `"river-pilot-"` in both directions.
    pub fallback_event_prefix: Option<&'static str>,
    /// A peer link's closes (`Calls::close`) as of this connection's hello;
    /// one after that ends the connection.
    closing: Option<watch::Receiver<u64>>,
}

impl Inbound {
    pub fn app() -> Self {
        Self {
            actor: Actor::User,
            audience: Audience::App,
            calls: None,
            on_event: None,
            answers_on_data: false,
            parks: false,
            require_simulator_probe: false,
            shared_client: false,
            delta_rev: false,
            delta_tool: false,
            stale_reset: false,
            data_zstd: false,
            peer_supports_windows_paths: true,
            peer_supports_thread_flags: false,
            peer_supported_flags: std::collections::BTreeSet::new(),
            peer_supports_warp_orders: false,
            peer_supports_no_trace: false,
            direct_frames: Mutex::new(None),
            fallback_event_prefix: None,
            closing: None,
        }
    }

    /// One connection of the peer daemon `host`, whose calls are `calls`.
    /// Made when its hello arrives, before the peer is listed, so a link
    /// replaced at any point after that closes this connection, even
    /// before it is served.
    pub fn peer(host: &str, calls: Arc<Calls>) -> Self {
        let peer_supports_windows_paths = calls.can(crate::link::WINDOWS_PATHS);
        let peer_supports_thread_flags = calls.can(crate::link::THREAD_FLAGS);
        let peer_supported_flags = calls.supported_flags();
        let peer_supports_warp_orders = calls.can(crate::warps::WARP_STANDING_ORDERS_CAPABILITY);
        let peer_supports_no_trace = calls.can(crate::link::THREAD_NO_TRACE);
        Self {
            actor: Actor::Peer(host.to_owned()),
            audience: Audience::Peer,
            closing: Some(calls.closing.subscribe()),
            calls: Some(calls),
            on_event: None,
            answers_on_data: false,
            parks: false,
            require_simulator_probe: false,
            shared_client: false,
            delta_rev: false,
            delta_tool: false,
            stale_reset: false,
            data_zstd: false,
            peer_supports_windows_paths,
            peer_supports_thread_flags,
            peer_supported_flags,
            peer_supports_warp_orders,
            peer_supports_no_trace,
            direct_frames: Mutex::new(None),
            fallback_event_prefix: None,
        }
    }

    /// The peer sent a line on one of its connections.
    fn heard(&self) {
        if let Some(calls) = &self.calls {
            calls.heard();
        }
    }

    /// Resolves once this daemon has closed the peer's link since this
    /// connection's hello; never for an app.
    fn closed(&self) -> impl Future<Output = ()> + use<> {
        let closing = self.closing.clone();
        async move {
            let Some(mut closing) = closing else {
                return std::future::pending().await;
            };
            // An error means the link itself is gone, which closes it too.
            let _ = closing.changed().await;
        }
    }
}

/// How long a settled call's reply is kept for a redelivered copy.
pub const REPLY_CACHE: Duration = Duration::from_secs(120);
/// A link a peer opened is closed after this long without a byte on either
/// of its connections (`Hearing`). The peer pings both every second and
/// gives up on its end after `DATA_SILENCE`, so a link this quiet has
/// nobody on the far side: a machine asleep, or an ssh session that
/// outlived its client.
pub const PEER_GONE: Duration = Duration::from_secs(40);
/// How often a peer's control connection checks for `PEER_GONE`.
const PEER_GONE_CHECK: Duration = Duration::from_secs(1);
/// The client credits data bytes back in steps of a quarter of this.
pub const DATA_WINDOW: usize = 32 * 1024;
/// The smallest and largest number of data bytes a session keeps in flight.
pub const WINDOW_MIN: usize = 64 * 1024;
pub const WINDOW_MAX: usize = 1024 * 1024;
/// Minimum jitter headroom above the link's best round trip before the data
/// window shrinks (`max(best / 2, QUEUE_TARGET)`).
pub const QUEUE_TARGET: Duration = Duration::from_millis(200);

/// How many data bytes may be in flight: grown while credits come back as
/// fast as the link's best round trip, shrunk when they come back slower,
/// so data fills the link without queueing in front of control.
struct Window {
    size: usize,
    in_flight: usize,
    sent: u64,
    credited: u64,
    /// The end offset of each line written, and when.
    writes: VecDeque<(u64, Instant)>,
    /// The fastest credit round trip seen lately, and when.
    best: Option<(Duration, Instant)>,
}

impl Window {
    fn new() -> Self {
        Self {
            size: DATA_WINDOW.max(WINDOW_MIN),
            in_flight: 0,
            sent: 0,
            credited: 0,
            writes: VecDeque::new(),
            best: None,
        }
    }

    fn open(&self) -> bool {
        self.in_flight < self.size
    }

    fn wrote(&mut self, bytes: usize) {
        self.in_flight += bytes;
        self.sent += bytes as u64;
        self.writes.push_back((self.sent, Instant::now()));
    }

    fn credit(&mut self, bytes: usize) {
        let now = Instant::now();
        self.in_flight = self.in_flight.saturating_sub(bytes);
        self.credited += bytes as u64;
        let mut written = None;
        while let Some(&(end, at)) = self.writes.front()
            && end <= self.credited
        {
            written = Some(at);
            self.writes.pop_front();
        }
        let Some(written) = written else {
            return;
        };
        let rtt = now.duration_since(written);
        let best = match self.best {
            Some((best, seen))
                if now.duration_since(seen) < Duration::from_secs(10) && best <= rtt =>
            {
                best
            }
            _ => {
                self.best = Some((rtt, now));
                rtt
            }
        };
        let jitter_budget = (best / 2).max(QUEUE_TARGET);
        self.size = if rtt <= best + jitter_budget {
            (self.size + bytes).min(WINDOW_MAX)
        } else {
            (self.size * 4 / 5).max(WINDOW_MIN)
        };
    }
}

/// State the daemon keeps per client across its connections: replies to
/// calls a reconnecting client may send again, and its document watches.
#[derive(Default)]
pub struct Clients {
    replies: Mutex<HashMap<(ClientId, CallId), Reply>>,
    watches: Mutex<HashMap<ClientId, Arc<Watches>>>,
    /// Open data connections per client; a stale one that ends after its
    /// replacement opened must not release the replacement's watches.
    data: Mutex<HashMap<ClientId, usize>>,
    /// A peer daemon's calls, shared by both of its connections.
    peers: Mutex<HashMap<ClientId, Arc<Calls>>>,
    /// Each client's newest control connection by number, and the thread
    /// it last said the window shows.
    shown: Mutex<HashMap<ClientId, (u64, Option<String>)>>,
}

impl Clients {
    /// The calls of the peer daemon `client` is, made on first use. Asked
    /// for at each hello of the peer's, which counts as hearing from it.
    pub fn peer_calls(&self, client: &ClientId, name: &str) -> Arc<Calls> {
        let mut peers = self.peers.lock();
        peers.retain(|existing, calls| existing == client || Arc::strong_count(calls) > 1);
        let calls = peers
            .entry(client.clone())
            .or_insert_with(|| Arc::new(Calls::new(name.to_owned())))
            .clone();
        calls.heard();
        calls
    }

    pub(crate) fn prune_peers(&self) {
        self.peers
            .lock()
            .retain(|_, calls| Arc::strong_count(calls) > 1);
    }
}

enum Reply {
    Running(watch::Sender<Option<Arc<str>>>),
    Done(Arc<str>, Instant),
}

enum Claim {
    New(Claimed),
    Running(watch::Receiver<Option<Arc<str>>>),
    Done(Arc<str>),
}

/// A call this connection claimed to run, which settles it however it
/// ends: with its outcome (`settle`), or, dropped unsettled, with the
/// refusal a panicked call gets. A redelivered copy waits on the claim
/// (`Claim::Running`), so it must settle even when what settles it
/// panics past the handler's catch, in encoding, settling or sending.
struct Claimed {
    clients: Arc<Clients>,
    /// `None` once settled.
    key: Option<(ClientId, CallId)>,
    name: &'static str,
    /// The client parks a call that may have run (`Inbound::parks`).
    parks: bool,
    out: mpsc::UnboundedSender<Arc<str>>,
}

impl Claimed {
    /// Settles the call with `outcome` and sends its reply.
    fn settle(mut self, outcome: Outcome) {
        self.reply(outcome);
    }

    fn reply(&mut self, outcome: Outcome) {
        let Some(key) = &self.key else {
            return;
        };
        let line: Arc<str> = encode(&Line::Msg(ControlMsg::Reply { id: key.1, outcome })).into();
        self.clients.settle(key.clone(), line.clone());
        self.key = None;
        let _ = self.out.send(line);
    }
}

impl Drop for Claimed {
    fn drop(&mut self) {
        let Some((client, id)) = &self.key else {
            return;
        };
        if std::thread::panicking() {
            // The panic unwinds through here, its text out of reach.
            error!(call = self.name, client = %client.0, id = id.0, "a link call panicked before it was settled");
        } else {
            // Its task was dropped: the runtime is shutting down.
            warn!(call = self.name, client = %client.0, id = id.0, "a link call ended before it was settled");
        }
        self.reply(may_have_run(self.name, Uncertain::Failed, self.parks));
    }
}

impl Clients {
    /// Claims call `key` named `name` to run here, unless it runs or ran
    /// already; a new claim is answered on `out`, as a client that does or
    /// does not park (`parks`) is.
    fn claim(
        self: &Arc<Self>,
        key: (ClientId, CallId),
        name: &'static str,
        parks: bool,
        out: &mpsc::UnboundedSender<Arc<str>>,
    ) -> Claim {
        let mut replies = self.replies.lock();
        let now = Instant::now();
        replies.retain(|_, reply| match reply {
            Reply::Done(_, at) => now.duration_since(*at) < REPLY_CACHE,
            Reply::Running(_) => true,
        });
        match replies.get(&key) {
            Some(Reply::Done(line, _)) => Claim::Done(line.clone()),
            Some(Reply::Running(sender)) => Claim::Running(sender.subscribe()),
            None => {
                replies.insert(key.clone(), Reply::Running(watch::Sender::new(None)));
                Claim::New(Claimed {
                    clients: self.clone(),
                    key: Some(key),
                    name,
                    parks,
                    out: out.clone(),
                })
            }
        }
    }

    fn settle(&self, key: (ClientId, CallId), line: Arc<str>) {
        let mut replies = self.replies.lock();
        if let Some(Reply::Running(sender)) =
            replies.insert(key, Reply::Done(line.clone(), Instant::now()))
        {
            sender.send_replace(Some(line));
        }
    }

    fn watches(&self, client: &ClientId) -> Arc<Watches> {
        let _data = self.data.lock();
        self.watches
            .lock()
            .entry(client.clone())
            .or_default()
            .clone()
    }

    /// Control connection `connection` says the window shows `thread`, as a
    /// test's peer link would say it.
    #[cfg(test)]
    pub(crate) fn show_for_test(&self, client: &ClientId, thread: Option<String>) {
        self.show(client, 0, thread);
    }

    /// Control connection `connection` says the window shows `thread`. A
    /// connection older than the client's newest is not heard.
    fn show(&self, client: &ClientId, connection: u64, thread: Option<String>) {
        let mut shown = self.shown.lock();
        if shown
            .get(client)
            .is_some_and(|(newest, _)| *newest > connection)
        {
            return;
        }
        shown.insert(client.clone(), (connection, thread));
    }

    /// The control connection numbered `connection` ended; what it said the
    /// window shows goes, unless a newer connection has spoken since.
    fn unshow(&self, client: &ClientId, connection: u64) {
        let mut shown = self.shown.lock();
        if shown.get(client).is_some_and(|(at, _)| *at == connection) {
            shown.remove(client);
        }
    }

    /// Whether `client`'s window shows `thread`.
    fn shows(&self, client: &ClientId, thread: &str) -> bool {
        self.shown
            .lock()
            .get(client)
            .is_some_and(|(_, shown)| shown.as_deref() == Some(thread))
    }

    fn data_opened(&self, client: &ClientId) {
        *self.data.lock().entry(client.clone()).or_default() += 1;
    }

    /// Whether `client` has a data connection open now.
    pub fn data_open(&self, client: &ClientId) -> bool {
        self.data.lock().get(client).is_some_and(|open| *open > 0)
    }

    /// One of the client's data connections ended. With none left, what it
    /// watched is no longer delivered; its next data connection resyncs and
    /// watches again.
    fn data_closed(&self, client: &ClientId, core: &Core) {
        let released = {
            let mut data = self.data.lock();
            let open = data.entry(client.clone()).or_default();
            *open = open.saturating_sub(1);
            if *open > 0 {
                return;
            }
            data.remove(client);
            self.watches.lock().remove(client)
        };
        if let Some(watches) = released {
            watches.close(core);
        }
    }
}

pub(crate) async fn next_line<R: AsyncRead + Unpin>(
    lines: &mut Lines<BufReader<R>>,
    buf: &mut Vec<u8>,
    inbound: &Inbound,
) -> std::io::Result<Option<String>> {
    next_line_with_limit(lines, buf, inbound, super::conn::max_line_bytes()).await
}

async fn next_line_with_limit<R: AsyncRead + Unpin>(
    lines: &mut Lines<BufReader<R>>,
    buf: &mut Vec<u8>,
    inbound: &Inbound,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    use tokio::io::AsyncBufReadExt;
    let reader = lines.get_mut();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_bytes {
                buf.clear();
                reader.consume(pos + 1);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("link line exceeded {} bytes", max_bytes),
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len().saturating_add(available.len()) > max_bytes {
            buf.clear();
            let n = available.len();
            reader.consume(n);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("link line exceeded {} bytes", max_bytes),
            ));
        }
        buf.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    let bytes = std::mem::take(buf);
    let line = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    inbound.heard();
    Ok(Some(line))
}

static CONTROL_CONNECTIONS: AtomicU64 = AtomicU64::new(0);

/// Serves one control connection: calls, their replies, focus and pings,
/// written by a writer of its own that nothing else feeds. `focus` applies
/// the window focus in receive order.
/// Enforces at the Windows-host link boundary that any linked peer advertises
/// `WINDOWS_PATHS` before Windows workspaces or snapshots are exposed.
/// Older daemons (for example `261130-ac5ca101`) misclassify Windows `C:\...`
/// paths as obsolete SSH locations before routing, so rejecting their peer
/// link at the boundary yields a clear upgrade path and recovers cleanly on
/// reconnect after upgrade (or re-enforces on rollback).
pub fn require_windows_host_peer_capability(
    host_is_windows: bool,
    is_peer: bool,
    peer_supports_windows_paths: bool,
    peer_label: &str,
) -> Result<()> {
    if host_is_windows && is_peer && !peer_supports_windows_paths {
        anyhow::bail!(
            "Peer {peer_label} does not support Windows paths (missing capability '{}'); update the peer daemon before linking to a Windows host",
            crate::link::WINDOWS_PATHS
        );
    }
    Ok(())
}

pub async fn control<R, W>(
    mut lines: Lines<BufReader<R>>,
    mut writer: W,
    hello: Hello,
    core: &Core,
    clients: &Arc<Clients>,
    inbound: &Inbound,
    focus: impl Fn(bool, Option<String>),
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    if let Actor::Peer(host) = &inbound.actor {
        let supports = inbound.peer_supports_windows_paths
            || inbound
                .calls
                .as_ref()
                .is_some_and(|calls| calls.can(crate::link::WINDOWS_PATHS));
        require_windows_host_peer_capability(cfg!(windows), true, supports, host)?;
    }
    let client = hello.client.clone();
    let connection = CONTROL_CONNECTIONS.fetch_add(1, Ordering::Relaxed);
    clients.show(&client, connection, None);
    let closed = inbound.closed();
    tokio::pin!(closed);
    let (out, mut outgoing) = mpsc::unbounded_channel::<Arc<str>>();
    let hello = filter_hello_capabilities(hello, inbound.shared_client);
    // Queue Hello before exposing `out` to peer calls so the peer establishes our
    // host identity (`daemon_host()`) before answering any reconnect calls.
    let _ = out.send(encode(&Line::<ControlMsg>::Hello(hello)).into());
    if let Some(calls) = &inbound.calls {
        calls.opened(out.clone());
        // A connection a newer one replaced before it was served is no
        // longer its peer's session, and leaves that session's backoff alone.
        if let Actor::Peer(host) = &inbound.actor
            && let Some(peer) =
                peers::serving(core, host, &(calls.clone() as Arc<dyn peers::Session>))
        {
            peers::control_opened(core, peer, clients.data_open(&client));
        }
    }
    let mut writing = tokio::spawn(async move {
        while let Some(line) = outgoing.recv().await {
            writer.write_all(line.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.shutdown().await
    });
    let mut calls = tokio::task::JoinSet::new();
    let mut gone_check = tokio::time::interval(PEER_GONE_CHECK);
    gone_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut line_buf = Vec::new();
    let read = loop {
        tokio::select! {
            next = next_line(&mut lines, &mut line_buf, inbound) => match next {
                Ok(Some(line)) => match serde_json::from_str::<Line<ControlMsg>>(&line) {
                    Ok(Line::Ping { seq }) => {
                        let _ = out.send(encode(&Line::<ControlMsg>::Pong { seq }).into());
                    }
                    Ok(Line::Msg(ControlMsg::Focus { focused, thread })) => {
                        clients.show(&client, connection, thread.clone());
                        focus(focused, thread);
                    }
                    Ok(Line::Msg(ControlMsg::Reply { id, outcome })) => {
                        if let Some(calls) = &inbound.calls {
                            calls.resolve(id, outcome);
                        }
                    }
                    Ok(Line::Msg(ControlMsg::Call { id, request, replay })) => {
                        let key = (client.clone(), id);
                        let core = core.clone();
                        let actor = inbound.actor.clone();
                        let parks = inbound.parks;
                        let policy = session::CallPolicy {
                            require_simulator_probe: inbound.require_simulator_probe,
                            peer_supports_thread_flags: inbound.peer_supports_thread_flags,
                            peer_supported_flags: inbound.peer_supported_flags.clone(),
                            peer_supports_warp_orders: inbound.peer_supports_warp_orders,
                        };
                        let shared_client = inbound.shared_client;
                        let peer_supports_no_trace = inbound.peer_supports_no_trace;
                        match clients.claim(key.clone(), request.name(), parks, &out) {
                            Claim::New(claimed) if replay && !request.replay_safe() => {
                                warn!(call = request.name(), client = %client.0, id = id.0, "a repeated call may have run already; not running it again");
                                claimed.settle(may_have_run(request.name(), Uncertain::Repeated, parks));
                            }
                            Claim::Done(line) => {
                                // In the words the call was first answered
                                // in, as is a copy waiting on it: a client id
                                // is one client's, whose hello, parking
                                // included, does not change; a client that
                                // says otherwise is a new process, with a new
                                // id.
                                debug!(id = id.0, "answering a redelivered call from the cache");
                                let _ = out.send(line);
                            }
                            Claim::Running(mut settled) => {
                                let out = out.clone();
                                calls.spawn(async move {
                                    if let Ok(line) = settled.wait_for(Option::is_some).await
                                        && let Some(line) = line.clone()
                                    {
                                        let _ = out.send(line);
                                    }
                                });
                            }
                            Claim::New(claimed) => {
                                // Runs to the end even if this connection
                                // drops: a redelivered copy waits on it.
                                let watches = clients.watches(&key.0);
                                core.runtime().spawn(async move {
                                    let name = request.name();
                                    // A handler that panics still answers:
                                    // otherwise the call stays claimed, and its
                                    // caller and every redelivered copy wait on
                                    // it for good.
                                    let outcome = match AssertUnwindSafe(answer(
                                        &core,
                                        actor,
                                        request,
                                        &watches,
                                        &key.0,
                                        id,
                                        AnswerPolicy {
                                            parks,
                                            policy,
                                            shared_client,
                                            peer_supports_no_trace,
                                        },
                                    ))
                                    .catch_unwind()
                                    .await
                                    {
                                        Ok(outcome) => outcome,
                                        Err(panic) => {
                                            panicked(name, &key.0, id, panic.as_ref(), parks)
                                        }
                                    };
                                    #[cfg(test)]
                                    panic_hook::settling(name, &key.0).await;
                                    // A panic from here on still settles it,
                                    // as the claim drops (`Claimed`).
                                    claimed.settle(outcome);
                                });
                            }
                        }
                    }
                    Ok(other) => debug!(?other, "ignoring a line on the control connection"),
                    Err(error) => warn!(%error, "undecodable control line"),
                },
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            },
            Some(_) = calls.join_next() => {}
            written = &mut writing => match written {
                Ok(Ok(())) => break Ok(()),
                Ok(Err(error)) => break Err(error),
                Err(error) => break Err(std::io::Error::other(error)),
            },
            () = &mut closed => break Ok(()),
            _ = gone_check.tick(), if inbound.calls.is_some() => {
                if let Some(peer) = &inbound.calls {
                    let silent = peer.heard.lock().elapsed();
                    if silent >= PEER_GONE {
                        info!(peer = %peer.name, silent_ms = silent.as_millis() as u64, "a peer link went silent; closing it");
                        peers::Session::close(peer.as_ref());
                    }
                }
            }
        }
    };
    calls.abort_all();
    clients.unshow(&client, connection);
    if let Some(calls) = &inbound.calls {
        calls.closed(&out);
    }
    drop(out);
    writing.abort();
    clients.prune_peers();
    read.context("reading the control connection")
}

/// What a data connection carries besides replies: broadcast frames for a
/// peer, or for an app the change log and the live lane (`tail`).
pub enum Feed<S> {
    /// Broadcast frames. A thread `selected` names, or the one the client's
    /// window shows, streams at `SELECTED_FRAME`.
    Events { selected: S },
    /// The change log; with `turns`, its `turns` rows too (`tail::TURNS`),
    /// and with `skip_fork_items` (`FORK_COPY_FILTER`), bulk-copied fork items
    /// are omitted and replaced by `river-pilot-transcript-stale` on completion.
    Tail { turns: bool, skip_fork_items: bool },
}

/// Serves one data connection: broadcast frames through the forwarder,
/// streaming items as deltas, and bulk calls both ways, all behind a byte
/// window the client credits back; pongs alone go around it. `opened` runs
/// once this daemon's own calls can travel on it.
#[expect(clippy::too_many_arguments, reason = "one connection's whole context")]
pub async fn data<R, W>(
    lines: Lines<BufReader<R>>,
    writer: W,
    hello: Hello,
    core: &Core,
    clients: &Arc<Clients>,
    inbound: &Inbound,
    events: broadcast::Receiver<Arc<str>>,
    feed: Feed<impl Fn(&str) -> bool + Send + 'static>,
    opened: impl FnOnce(),
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    if let Actor::Peer(host) = &inbound.actor {
        let supports = inbound.peer_supports_windows_paths
            || inbound
                .calls
                .as_ref()
                .is_some_and(|calls| calls.can(crate::link::WINDOWS_PATHS));
        require_windows_host_peer_capability(cfg!(windows), true, supports, host)?;
    }
    let zstd = inbound.data_zstd;
    // The client writes nothing past its hello until it reads this one.
    let mut lines = super::conn::zstd_lines(lines, zstd)
        .context("starting the data connection's zstd stream")?;
    let client = hello.client.clone();
    let closed = inbound.closed();
    tokio::pin!(closed);
    clients.data_opened(&client);
    let (pongs, mut pong_lines) = mpsc::unbounded_channel::<Arc<str>>();
    let (replies, mut reply_lines) = mpsc::unbounded_channel::<Arc<str>>();
    let (credits, mut credited) = mpsc::unbounded_channel::<usize>();
    let (frames, mut frame_lines) = mpsc::channel::<Arc<str>>(1);
    // This daemon's calls to a peer that answers on data go with the
    // replies, behind the same window.
    let calls_here = inbound.calls.clone().filter(|_| inbound.answers_on_data);
    if let Some(calls) = &calls_here {
        calls.data_opened(replies.clone());
    }
    opened();
    // Frames are edge-triggered: tell this client whether agents work now,
    // so a window that attaches mid-turn holds its sleep lock.
    crate::keep_awake::refresh(core);
    let stats_enabled = std::env::var_os("RIVER_PILOT_LINK_STATS").is_some();
    let reply_labels: Arc<Mutex<HashMap<u64, String>>> = Arc::default();
    let labels = reply_labels.clone();
    let mut direct_frames = inbound.direct_frames.lock().take();
    let fallback_prefix = inbound.fallback_event_prefix;
    let mut hello = filter_hello_capabilities(hello, inbound.shared_client);
    if zstd {
        hello.capabilities.push(super::DATA_ZSTD.to_owned());
    }
    let hello_line = encode(&Line::<DataMsg>::Hello(hello));
    let writing = tokio::spawn(async move {
        let mut writer = super::conn::ZstdWriter::new(writer);
        writer.write_all(hello_line.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
        if zstd {
            writer.start()?;
        }
        let mut window = Window::new();
        let mut stats = stats_enabled.then(LaneStats::default);
        let mut prefer_frames = false;
        loop {
            let open = window.open();
            let has_direct = direct_frames.is_some();
            // After writing a bulk reply, give a ready live frame one turn
            // ahead of the next reply (while still keeping pongs and credits
            // strictly highest priority via `try_recv`) so large catch-ups do
            // not starve live events.
            let line = if open && prefer_frames && pong_lines.is_empty() && credited.is_empty() {
                if let Ok(line) = frame_lines.try_recv() {
                    let line = match fallback_prefix {
                        Some(prefix) => rewrite_data_event_prefix(&line, "river-pilot-", prefix),
                        None => line,
                    };
                    prefer_frames = false;
                    window.wrote(line.len() + 1);
                    Some(line)
                } else {
                    None
                }
            } else {
                None
            };
            let line = match line {
                Some(line) => line,
                None => tokio::select! {
                    biased;
                    Some(line) = pong_lines.recv() => line,
                    Some(bytes) = credited.recv() => {
                        window.credit(bytes);
                        continue;
                    }
                    Some(line) = reply_lines.recv(), if open => {
                        prefer_frames = true;
                        window.wrote(line.len() + 1);
                        line
                    }
                    direct = async {
                        match &mut direct_frames {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if open && has_direct => match direct {
                        Some(line) => {
                            let line = match fallback_prefix {
                                Some(prefix) => rewrite_data_event_prefix(&line, "river-pilot-", prefix),
                                None => line,
                            };
                            window.wrote(line.len() + 1);
                            line
                        }
                        None => {
                            direct_frames = None;
                            continue;
                        }
                    },
                    Some(line) = frame_lines.recv(), if open => {
                        let line = match fallback_prefix {
                            Some(prefix) => rewrite_data_event_prefix(&line, "river-pilot-", prefix),
                            None => line,
                        };
                        prefer_frames = false;
                        window.wrote(line.len() + 1);
                        line
                    }
                    else => break,
                },
            };
            if let Some(stats) = &mut stats {
                stats.record(&line, &labels);
            }
            writer.write_all(line.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
        writer.shutdown().await
    });
    let (cursor, cursor_changes) = watch::channel(None);
    // A hub that dialed this daemon and tails its log (`PEER_TAIL`) hears the
    // log's head as it moves, so it pulls the rows that changed.
    let peer_tail = matches!(inbound.actor, Actor::Peer(_))
        && inbound.audience == Audience::Peer
        && !core.state.peers.is_shared()
        && inbound
            .calls
            .as_ref()
            .is_some_and(|calls| calls.can(crate::link::wire::PEER_TAIL));
    let heads = (peer_tail && matches!(feed, Feed::Events { .. }))
        .then(|| tokio::spawn(peer_heads(core.clone(), frames.clone())));
    // The broadcast is cut down only once the hub reads the log on this
    // connection: a hub that never does (`peers::tails` said no) keeps
    // hearing every thread.
    let tailing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tails = tailing.clone();
    let mut forwarder = match feed {
        Feed::Events { selected } => {
            let (shown, client) = (clients.clone(), client.clone());
            let shows = {
                let (shown, client) = (shown.clone(), client.clone());
                move |thread: &str| shown.shows(&client, thread)
            };
            let selected = move |thread: &str| selected(thread) || shown.shows(&client, thread);
            let mut encoder = Encoder::new(inbound.delta_rev, inbound.delta_tool);
            let audience = inbound.audience;
            let shared_client = inbound.shared_client;
            let is_peer = audience == Audience::Peer || matches!(inbound.actor, Actor::Peer(_));
            let peer_supports_flags = inbound.peer_supports_thread_flags;
            let peer_supported_flags = inbound.peer_supported_flags.clone();
            let peer_supports_warp_orders = inbound.peer_supports_warp_orders;
            let calls = inbound.calls.clone();
            let core = core.clone();
            let mut flag_filter = PeerFlagFilter::new(core.state.host.clone());
            tokio::spawn(async move {
                forward_events(events, frames, selected, move |line| {
                    let suppress_share = shared_client || (is_peer && core.state.peers.is_shared());
                    if !wanted(&line, audience)
                        || (crate::github_cli::health_frame(&line)
                            && (suppress_share
                                || !is_peer
                                || !calls
                                    .as_ref()
                                    .is_some_and(|peer| peer.can(crate::github_cli::METHOD))))
                        || !allow_platform_frame(core.state.peers.is_shared(), &line)
                        || !allow_share_event(suppress_share, &line)
                        || !allow_host_only_module_event(
                            core.state.peers.is_shared(),
                            shared_client,
                            &line,
                        )
                        || (peer_tail
                            && tails.load(std::sync::atomic::Ordering::Acquire)
                            && !tail_peer_wants(&line, &shows))
                    {
                        return None;
                    }
                    let line = for_peer(line, || {
                        calls
                            .as_ref()
                            .is_none_or(|calls| calls.can(crate::link::FORK_COMPLETION))
                    })?;
                    let line = if is_peer {
                        flag_filter.filter(line, peer_supports_flags, &peer_supported_flags)?
                    } else {
                        line
                    };
                    let line = if audience == Audience::Peer {
                        let line = strip_shared_warps(line);
                        if !peer_supports_warp_orders {
                            strip_ordered_warps(line)
                        } else {
                            line
                        }
                    } else {
                        line
                    };
                    if audience == Audience::App
                        && let Some(shown) = crate::client_view::line(&line)
                    {
                        data_line(&mut encoder, &shown)
                    } else {
                        data_line(&mut encoder, &line)
                    }
                })
                .await;
                Ok(())
            })
        }
        Feed::Tail {
            turns,
            skip_fork_items,
        } => tokio::spawn(super::tail::feed(
            core.clone(),
            cursor_changes,
            events,
            frames,
            turns,
            skip_fork_items,
            inbound.delta_rev,
            inbound.delta_tool,
            inbound.stale_reset,
            inbound.shared_client,
        )),
    };
    let mut calls = tokio::task::JoinSet::new();
    // The call each task in `calls` answers, by the task's id, until it
    // ends: one that panics past its catch is still refused.
    let mut running: HashMap<tokio::task::Id, (CallId, &'static str)> = HashMap::new();
    let mut line_buf = Vec::new();
    let read = loop {
        tokio::select! {
            next = next_line(&mut lines, &mut line_buf, inbound) => match next {
                Ok(Some(line)) => match serde_json::from_str::<Line<DataMsg>>(&line) {
                    Ok(Line::Ping { seq }) => {
                        let _ = pongs.send(encode(&Line::<DataMsg>::Pong { seq }).into());
                    }
                    Ok(Line::Msg(DataMsg::Credit { bytes })) => {
                        let _ = credits.send(bytes as usize);
                    }
                    Ok(Line::Msg(DataMsg::Tail { after, generation })) => {
                        let _ = cursor.send(Some(super::tail::Cursor { after, generation }));
                    }
                    Ok(Line::Msg(
                        mut msg @ (DataMsg::Event { .. }
                        | DataMsg::Delta { .. }
                        | DataMsg::Platform(_)
                        | DataMsg::Resync),
                    )) => match &inbound.on_event {
                        Some(on_event) => {
                            if let (
                                Some(prefix),
                                DataMsg::Event { name, .. },
                            ) = (inbound.fallback_event_prefix, &mut msg)
                                && let Some(suffix) = name.strip_prefix(prefix)
                            {
                                *name = format!("river-pilot-{suffix}");
                            }
                            on_event(msg);
                        }
                        None => debug!("ignoring a frame an app sent up its data connection"),
                    },
                    Ok(Line::Msg(DataMsg::Reply { id, outcome })) => match &calls_here {
                        Some(calls) => calls.resolve(id, outcome),
                        None => debug!(id = id.0, "a reply to a call this daemon never sent on data"),
                    },
                    Ok(Line::Msg(DataMsg::Call { id, request })) => {
                        if peer_tail
                            && matches!(&request, Request::Pull { args, .. } if args["replica"] == true)
                        {
                            tailing.store(true, std::sync::atomic::Ordering::Release);
                        }
                        if stats_enabled {
                            reply_labels.lock().insert(id.0, call_label(&request));
                        }
                        let (replies, core, client) = (replies.clone(), core.clone(), client.clone());
                        let watches = clients.watches(&client);
                        // Registered now, before the next line is read, so
                        // the cancel behind it on this connection finds it.
                        let hashing = crate::files::register_hash(watches.id(), &request);
                        let actor = inbound.actor.clone();
                        let parks = inbound.parks;
                        let policy = session::CallPolicy {
                            require_simulator_probe: inbound.require_simulator_probe,
                            peer_supports_thread_flags: inbound.peer_supports_thread_flags,
                            peer_supported_flags: inbound.peer_supported_flags.clone(),
                            peer_supports_warp_orders: inbound.peer_supports_warp_orders,
                        };
                        let shared_client = inbound.shared_client;
                        let peer_supports_no_trace = inbound.peer_supports_no_trace;
                        let runtime = core.runtime();
                        let name = request.name();
                        let task = calls.spawn_on(
                            async move {
                                let _hashing = hashing;
                                // A handler that panics still answers, as on
                                // control: its caller waits for this reply.
                                let outcome = match AssertUnwindSafe(answer(
                                    &core,
                                    actor,
                                    request,
                                    &watches,
                                    &client,
                                    id,
                                    AnswerPolicy {
                                        parks,
                                        policy,
                                        shared_client,
                                        peer_supports_no_trace,
                                    },
                                ))
                                .catch_unwind()
                                .await
                                {
                                    Ok(outcome) => outcome,
                                    Err(panic) => panicked(name, &client, id, panic.as_ref(), parks),
                                };
                                #[cfg(test)]
                                panic_hook::settling(name, &client).await;
                                let _ = replies
                                    .send(encode(&Line::Msg(DataMsg::Reply { id, outcome })).into());
                            },
                            &runtime,
                        );
                        running.insert(task.id(), (id, name));
                    }
                    Ok(other) => debug!(?other, "ignoring a line on the data connection"),
                    Err(error) => warn!(%error, "undecodable data line"),
                },
                Ok(None) => break Ok(()),
                Err(error) => break Err(anyhow::Error::from(error).context("reading the data connection")),
            },
            Some(joined) = calls.join_next_with_id() => match joined {
                Ok((task, ())) => {
                    running.remove(&task);
                }
                Err(failed) => {
                    // A call whose task panicked past its catch is refused
                    // here, not left unanswered.
                    if let Some((id, name)) = running.remove(&failed.id())
                        && failed.is_panic()
                    {
                        let panic = failed.into_panic();
                        let outcome = panicked(name, &client, id, panic.as_ref(), inbound.parks);
                        let _ = replies.send(encode(&Line::Msg(DataMsg::Reply { id, outcome })).into());
                    }
                }
            },
            () = &mut closed => break Ok(()),
            fed = &mut forwarder => {
                break fed
                    .context("joining the data connection's feed")
                    .and_then(|fed| fed)
                    .context("feeding the data connection; it closes so the client resumes");
            }
        }
    };
    if let Some(calls) = &calls_here {
        calls.data_closed(&replies);
    }
    calls.abort_all();
    forwarder.abort();
    if let Some(heads) = heads {
        heads.abort();
    }
    drop((pongs, replies, credits));
    writing.abort();
    let released = (core.clone(), clients.clone());
    core.runtime()
        .spawn_blocking(move || released.1.data_closed(&client, &released.0))
        .await
        .context("releasing the client's watches")?;
    read
}

/// Bytes and lines a data connection wrote per kind of line, and its
/// longest reply line, logged every `LANE_STATS_EVERY` when
/// `RIVER_PILOT_LINK_STATS` is set.
struct LaneStats {
    since: Instant,
    kinds: HashMap<String, (u64, u64)>,
    longest_reply: (u64, String),
}

const LANE_STATS_EVERY: Duration = Duration::from_secs(10);

impl Default for LaneStats {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            kinds: HashMap::new(),
            longest_reply: (0, String::new()),
        }
    }
}

impl LaneStats {
    fn record(&mut self, line: &str, labels: &Mutex<HashMap<u64, String>>) {
        let mut kind = lane_kind(line);
        if kind == "reply"
            && let Some(id) = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|value| value["msg"]["reply"]["id"].as_u64())
            && let Some(label) = labels.lock().remove(&id)
        {
            kind = format!("reply:{label}");
        }
        let bytes = line.len() as u64 + 1;
        if kind.starts_with("reply") && bytes > self.longest_reply.0 {
            self.longest_reply = (bytes, kind.clone());
        }
        let entry = self.kinds.entry(kind).or_default();
        entry.0 += 1;
        entry.1 += bytes;
        if self.since.elapsed() < LANE_STATS_EVERY {
            return;
        }
        let mut kinds: Vec<_> = self.kinds.drain().collect();
        kinds.sort_by_key(|kind| std::cmp::Reverse(kind.1.1));
        let total: u64 = kinds.iter().map(|(_, (_, bytes))| bytes).sum();
        let mix = kinds
            .iter()
            .take(12)
            .map(|(kind, (lines, bytes))| format!("{kind}={lines}/{bytes}B"))
            .collect::<Vec<_>>()
            .join(" ");
        let seconds = self.since.elapsed().as_secs_f64();
        let (longest, longest_kind) = std::mem::take(&mut self.longest_reply);
        info!(
            bytes_per_second = (total as f64 / seconds) as u64,
            seconds = seconds as u64,
            longest_reply = longest,
            longest_reply_kind = longest_kind,
            mix,
            "data lane written"
        );
        self.since = Instant::now();
    }
}

/// The request a data call made, for its reply's `LaneStats` bucket.
fn call_label(request: &session::Request) -> String {
    match request {
        session::Request::Workflow {
            thread_id,
            operation,
            ..
        } => format!(
            "workflow:{operation}:{}",
            thread_id.get(..8).unwrap_or(thread_id)
        ),
        session::Request::Backend { method, .. } => format!("backend:{method}"),
        session::Request::TranscriptPage { thread_id, .. } => format!(
            "transcript_page:{}",
            thread_id.get(..8).unwrap_or(thread_id)
        ),
        other => other.name().to_owned(),
    }
}

/// `msg` key, event name and payload kind of a data line, for `LaneStats`.
fn lane_kind(line: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return "undecodable".to_owned();
    };
    let Some((key, body)) = value
        .get("msg")
        .and_then(|msg| msg.as_object())
        .and_then(|msg| msg.iter().next())
    else {
        return value
            .as_object()
            .and_then(|object| object.keys().next().cloned())
            .unwrap_or_default();
    };
    let name = body["name"].as_str().unwrap_or("");
    let kind = body["payload"]["kind"].as_str().unwrap_or("");
    [key.as_str(), name, kind]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(":")
}

/// A reply at least this long is logged with what was asked.
const LARGE_REPLY: usize = 1024 * 1024;

#[derive(Clone)]
struct AnswerPolicy {
    parks: bool,
    policy: session::CallPolicy,
    shared_client: bool,
    peer_supports_no_trace: bool,
}

/// Settles one call. A refusal is logged at `warn` with what was asked, so
/// a send or an answer the daemon turned down is in the journal.
async fn answer(
    core: &Core,
    actor: Actor,
    request: session::Request,
    watches: &Watches,
    client: &ClientId,
    id: CallId,
    options: AnswerPolicy,
) -> Outcome {
    let AnswerPolicy {
        parks,
        policy,
        shared_client,
        peer_supports_no_trace,
    } = options;
    let name = request.name();
    #[cfg(test)]
    panic_hook::run(name, client);
    let (thread, request_id) = match &request {
        session::Request::Act { action } => (
            action.thread_id().map(str::to_owned),
            match action {
                crate::action::Action::Send { request, .. } => request.clone(),
                crate::action::Action::SendQueued { request, .. } => Some(request.clone()),
                _ => None,
            },
        ),
        session::Request::Workflow { thread_id, .. }
        | session::Request::TranscriptPage { thread_id, .. } => (Some(thread_id.clone()), None),
        _ => (None, None),
    };
    let operation = match &request {
        session::Request::Act { action } => action.name(),
        session::Request::Workflow { operation, .. } => operation.clone(),
        session::Request::Backend { method, .. } => method.clone(),
        _ => String::new(),
    };
    let started = Instant::now();
    match session::handle_in_with_peer_no_trace(
        core,
        actor,
        request,
        Some(watches),
        policy,
        shared_client,
        peer_supports_no_trace,
    )
    .await
    {
        Ok(ok) => match serde_json::value::to_raw_value(&ok) {
            Ok(raw) => {
                let bytes = raw.get().len();
                if bytes >= LARGE_REPLY {
                    info!(
                        call = name,
                        operation,
                        thread = thread.as_deref().unwrap_or(""),
                        client = %client.0,
                        id = id.0,
                        bytes,
                        ms = started.elapsed().as_millis(),
                        "large reply"
                    );
                }
                Outcome::Ok(raw)
            }
            Err(error) => Outcome::Refused(format!("encoding the {name} reply: {error}")),
        },
        Err(error) => {
            // A linked host's refusal passed on, told as this client is
            // told one of this daemon's own.
            let error = as_told(crate::errors::refusal(&error), parks);
            warn!(
                call = name,
                operation,
                thread = thread.as_deref().unwrap_or(""),
                request = request_id.as_deref().unwrap_or(""),
                client = %client.0,
                id = id.0,
                %error,
                "a link call was refused"
            );
            Outcome::Refused(error)
        }
    }
}

/// What a call whose handler panicked is answered with, after logging it.
/// It fails closed: the caller, which may be a linked host, learns only
/// which call failed. The log names the call, its client and id; the
/// panic's own text goes in only as text, and only through the redaction
/// every other error text gets, since a panic can carry anything. No panic
/// hook is installed for this: a process-wide hook is more than a log line
/// is worth. (The daemon's one hook, `river_pilot_daemon::panic_hook`, changes
/// only what Rust itself prints for a panic, before it is caught here.)
/// `client` names the caller: a client of this daemon, or, for a
/// call a daemon this one dialed makes, that daemon's host; `parks`, whether
/// it parks a call that may have run (`may_have_run`).
pub(super) fn panicked(
    name: &str,
    client: &ClientId,
    id: CallId,
    panic: &(dyn std::any::Any + Send),
    parks: bool,
) -> Outcome {
    let message = panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .map(|message| crate::credentials::scrub(&message));
    error!(
        call = name,
        client = %client.0,
        id = id.0,
        message = message.as_deref().unwrap_or("not text"),
        "a link call's handler panicked"
    );
    may_have_run(name, Uncertain::Failed, parks)
}

/// Why this daemon cannot say whether call `name` ran (`may_have_run`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uncertain {
    /// Sent again after its link dropped, to a daemon with no reply left
    /// to repeat, and not safe to run twice (`Request::replay_safe`).
    Repeated,
    /// It failed inside the daemon partway, as a handler that panicked does.
    Failed,
}

/// The refusal of call `name`, which may have run, to a client that does
/// or does not park such a call (`parks`, `link::PARKS_MAY_HAVE_RUN`):
/// every one this daemon sends is made here. One carrying `REPLAY_UNKNOWN`
/// is how a client tells a call that may have run from one that was
/// refused: the desktop keeps a create it answers as uncertain rather than
/// deleting the thread, a send as unconfirmed rather than not sent, and an
/// edit waiting until something changes.
///
/// A call sent again after its link dropped (`Repeated`) carries it for
/// every client: each sends it again once, as a new call, which runs. One
/// that failed inside the daemon (`Failed`) carries it only for a client
/// that parks: one that does not, a window from before parking, would send
/// it again at once, and a handler that fails every time would run again
/// and again. That client is told the call failed, which it takes as a
/// refusal. Either names only the call, never what made it fail.
pub fn may_have_run(name: &str, why: Uncertain, parks: bool) -> Outcome {
    Outcome::Refused(match why {
        Uncertain::Repeated => format!(
            "{name} {REPLAY_UNKNOWN}, and this daemon can no longer tell; it was not run again"
        ),
        Uncertain::Failed => format!("{name} {}", failed_inside(parks)),
    })
}

/// What `may_have_run` says of a call that failed inside the daemon, after
/// its name, to a client that does or does not park.
fn failed_inside(parks: bool) -> String {
    if parks {
        format!(
            "failed inside the daemon and may have run in part; treat it as a call that {REPLAY_UNKNOWN}"
        )
    } else {
        "failed inside the daemon; it may have run in part".to_owned()
    }
}

/// `refusal`, a call's refusal text, as a client that does or does not park
/// (`parks`) is told it: a call that failed inside a daemon, refused in the
/// words for a client that parks, as a linked host may pass one on, is
/// told to one that does not in the words for it (`may_have_run`). Every
/// other refusal is unchanged.
pub fn as_told(refusal: String, parks: bool) -> String {
    let parking = failed_inside(true);
    if parks || !refusal.contains(&parking) {
        return refusal;
    }
    refusal.replace(&parking, &failed_inside(false))
}

/// Whether a client whose hello named `capabilities` parks a call that may
/// have run (`link::PARKS_MAY_HAVE_RUN`).
pub fn parks(capabilities: &[String]) -> bool {
    capabilities
        .iter()
        .any(|capability| capability == super::wire::PARKS_MAY_HAVE_RUN)
}

/// Whether a client whose hello named `capabilities` must supply a verified
/// `local_probe` on `Request::SimulatorLifecycle` (`SHARED_CLIENT` or
/// `CONSENT_CAPABILITY`).
pub fn requires_simulator_probe(capabilities: &[String]) -> bool {
    capabilities.iter().any(|capability| {
        capability == super::SHARED_CLIENT
            || capability == crate::simulator::permissions::CONSENT_CAPABILITY
    })
}

/// Whether `outcome` refuses call `name` as one that failed inside the
/// daemon (`may_have_run`), as a client that does or does not park
/// (`parks`) is told: with `REPLAY_UNKNOWN` in it for one that does, which
/// takes it for a call that may have run, and without for one that does
/// not, which takes it for a refusal.
#[cfg(test)]
pub(crate) fn failed_partway(outcome: &Outcome, name: &str, parks: bool) -> bool {
    let Outcome::Refused(failed) = may_have_run(name, Uncertain::Failed, parks) else {
        return false;
    };
    matches!(outcome, Outcome::Refused(reason) if *reason == failed && reason.contains(REPLAY_UNKNOWN) == parks)
}

/// Makes a call panic, in its handler or past the handler's catch, so a
/// test can check that the daemon still answers it.
#[cfg(test)]
pub(crate) mod panic_hook {
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    use crate::link::wire::ClientId;

    /// Where in a call an armed panic happens.
    #[derive(PartialEq)]
    enum Stage {
        /// In its handler (`answer`), under the catch.
        Handler,
        /// Once its handler answered, before it is settled and its reply
        /// sent: past the catch.
        Settling,
    }

    struct Armed {
        client: String,
        call: &'static str,
        stage: Stage,
        release: Option<oneshot::Receiver<()>>,
    }

    static ARMED: Mutex<Vec<Armed>> = Mutex::new(Vec::new());

    /// Makes the next call named `call` from `client` panic in its handler.
    pub(crate) fn arm(client: &ClientId, call: &'static str) {
        push(client, call, Stage::Handler, None);
    }

    /// Makes the next call named `call` from `client` panic once its
    /// handler answered, before it is settled; with `release`, once that
    /// fires, so a test can send a copy while the call runs.
    pub(crate) fn arm_settling(
        client: &ClientId,
        call: &'static str,
        release: Option<oneshot::Receiver<()>>,
    ) {
        push(client, call, Stage::Settling, release);
    }

    fn push(
        client: &ClientId,
        call: &'static str,
        stage: Stage,
        release: Option<oneshot::Receiver<()>>,
    ) {
        ARMED.lock().unwrap().push(Armed {
            client: client.0.clone(),
            call,
            stage,
            release,
        });
    }

    fn take(call: &str, client: &ClientId, stage: Stage) -> Option<Armed> {
        let mut armed = ARMED.lock().unwrap();
        armed
            .iter()
            .position(|armed| {
                armed.client == client.0 && armed.call == call && armed.stage == stage
            })
            .map(|at| armed.remove(at))
    }

    pub(super) fn run(call: &str, client: &ClientId) {
        if take(call, client, Stage::Handler).is_some() {
            panic!(
                "a test made the {call} handler panic at https://review:REVIEW_ONLY_SECRET@example.invalid/repo"
            );
        }
    }

    pub(super) async fn settling(call: &str, client: &ClientId) {
        let Some(armed) = take(call, client, Stage::Settling) else {
            return;
        };
        if let Some(release) = armed.release {
            let _ = release.await;
        }
        panic!(
            "a test made the {call} call panic before it was settled, at https://review:REVIEW_ONLY_SECRET@example.invalid/repo"
        );
    }
}

#[derive(Deserialize)]
struct BroadcastEvent<'a> {
    event: String,
    #[serde(borrow)]
    payload: &'a RawValue,
}

/// Returns the configured legacy wire event prefix when the active flavor
/// registers a `RemoteDaemonFallback` and the peer's hello identifies a
/// pre-rename legacy endpoint — lacking `RIVER_PILOT_EVENTS` as well as the
/// capabilities already present on every released River Pilot build
/// (`PARKS_MAY_HAVE_RUN` on both desktop and daemon; `CHECK_PROVIDER` on daemons).
/// Always `None` in open-source builds.
pub fn fallback_event_prefix(capabilities: &[String]) -> Option<&'static str> {
    let fb = crate::flavor::current().installer.fallback_remote_daemon?;
    if is_native_river_pilot_capabilities(capabilities) {
        None
    } else {
        Some(fb.event_prefix)
    }
}

/// True when `capabilities` identifies a native River Pilot endpoint (either
/// advertising `RIVER_PILOT_EVENTS` directly, or advertising `PARKS_MAY_HAVE_RUN`
/// / `CHECK_PROVIDER` which ship on every released River Pilot build including
/// pre-bridge releases, and on no legacy pre-rename build).
pub fn is_native_river_pilot_capabilities(capabilities: &[String]) -> bool {
    capabilities.iter().any(|c| {
        c == super::wire::RIVER_PILOT_EVENTS
            || c == super::wire::PARKS_MAY_HAVE_RUN
            || c == super::wire::CHECK_PROVIDER
    })
}

/// Rewrites `Line::Msg(DataMsg::Event { name, payload })` event names from
/// `from_prefix` to `to_prefix` without deserializing `payload`. Non-event
/// lines or events not starting with `from_prefix` pass through unchanged.
pub fn rewrite_data_event_prefix(line: &str, from_prefix: &str, to_prefix: &str) -> Arc<str> {
    if !line.contains(from_prefix) {
        return Arc::from(line);
    }
    if let Ok(Line::Msg(DataMsg::Event { name, payload })) =
        serde_json::from_str::<Line<DataMsg>>(line)
        && let Some(suffix) = name.strip_prefix(from_prefix)
    {
        let rewritten = DataMsg::Event {
            name: format!("{to_prefix}{suffix}"),
            payload,
        };
        return Arc::from(encode(&Line::Msg(rewritten)));
    }
    Arc::from(line)
}

/// One broadcast frame as the line a data connection carries, whole: what
/// a dialing daemon sends up, where nothing holds the other end's text.
pub fn data_line_plain(line: &str) -> Option<Arc<str>> {
    let msg = if line.starts_with(r#"{"platform":"#) {
        DataMsg::Platform(serde_json::from_str::<PlatformFrame>(line).ok()?)
    } else {
        let frame = serde_json::from_str::<BroadcastEvent>(line).ok()?;
        if frame.event == RESYNC {
            DataMsg::Resync
        } else {
            DataMsg::Event {
                name: frame.event,
                payload: frame.payload.to_owned(),
            }
        }
    };
    Some(encode(&Line::Msg(msg)).into())
}

/// One broadcast frame as the line a data connection carries: a streaming
/// item becomes a delta when its text extends what the client holds.
pub fn data_line(encoder: &mut Encoder, line: &str) -> Option<Arc<str>> {
    let msg = if line.starts_with(r#"{"platform":"#) {
        DataMsg::Platform(serde_json::from_str::<PlatformFrame>(line).ok()?)
    } else {
        let frame = serde_json::from_str::<BroadcastEvent>(line).ok()?;
        if frame.event == RESYNC {
            encoder.clear();
            DataMsg::Resync
        } else {
            let delta = (frame.event == "river-pilot-event")
                .then(|| encoder.encode(frame.payload.get()))
                .flatten();
            match delta {
                Some(delta) => DataMsg::Delta {
                    thread: delta.thread,
                    item: delta.item,
                    from: delta.from,
                    append: delta.append,
                    done: delta.done,
                    rev: delta.rev,
                    emit_seq: delta.emit_seq,
                },
                None => DataMsg::Event {
                    name: frame.event,
                    payload: frame.payload.to_owned(),
                },
            }
        }
    };
    Some(encode(&Line::Msg(msg)).into())
}

/// Frames a session may hold back for a slow client before it is told to
/// resync instead.
const COALESCE_LIMIT: usize = 20_000;
/// The most often a session sends one streaming item of the thread its
/// client has selected.
const SELECTED_FRAME: Duration = Duration::from_millis(100);
/// The most often a session sends one streaming item of any other thread,
/// or of any thread while the client catches up after a resync.
const BACKGROUND_FRAME: Duration = Duration::from_secs(1);
/// How long after a resync a client is taken to be reloading.
const CATCH_UP: Duration = Duration::from_secs(10);

/// Copies broadcast frames to one client, never blocking the broadcast on
/// the client's link. A streaming item (`kind: item`, `state: running`)
/// carries its whole text, so a session sends each one at most every
/// `SELECTED_FRAME` for the selected thread and every `BACKGROUND_FRAME`
/// for the rest, holding only the newest copy in between; a thread's held
/// copies go out before that thread's next other frame. Frames that carry
/// a whole state (usage, context, tools, Needs you, warps, badges, ...)
/// replace an older queued copy in place, as does a thread's row (`kind:
/// thread` without `items`) while it is the last frame of that thread queued. Every
/// other frame waits in order.
/// Only a queue past `COALESCE_LIMIT` asks the client to resync. `encode`
/// turns each frame into the line this session's client reads.
pub async fn forward_events(
    mut events: broadcast::Receiver<Arc<str>>,
    out: mpsc::Sender<Arc<str>>,
    selected: impl Fn(&str) -> bool,
    mut encode: impl FnMut(Arc<str>) -> Option<Arc<str>>,
) {
    let mut outbox = Outbox::default();
    let mut closed = false;
    loop {
        if closed && outbox.queue.is_empty() {
            break;
        }
        let due = outbox.next_due();
        tokio::select! {
            received = events.recv(), if !closed => match received {
                Ok(line) => outbox.push(line, Instant::now(), &selected),
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    warn!(missed, "an attached client fell behind the broadcast; asking it to resync");
                    outbox.resync();
                }
                Err(broadcast::error::RecvError::Closed) => {
                    closed = true;
                    outbox.release_due(None);
                }
            },
            () = tokio::time::sleep_until(due.map_or_else(tokio::time::Instant::now, tokio::time::Instant::from_std)), if due.is_some() => {
                outbox.release_due(Some(Instant::now()));
            }
            permit = out.reserve(), if !outbox.queue.is_empty() => {
                let Ok(permit) = permit else { break };
                if let Some(line) = outbox.pop().and_then(&mut encode) {
                    permit.send(line);
                }
            }
        }
    }
}

/// One session's frames waiting for its client.
#[derive(Default)]
struct Outbox {
    queue: VecDeque<Queued>,
    /// The newest copy of each keyed frame in `queue`, taken when sent.
    latest: HashMap<String, Arc<str>>,
    /// Streaming items waiting for their next turn, by key.
    held: HashMap<String, Held>,
    /// When each streaming item last entered `queue`.
    released: HashMap<String, Instant>,
    /// Until `CATCH_UP` after a resync, every thread streams at
    /// `BACKGROUND_FRAME`.
    catching_up_until: Option<Instant>,
    /// Per thread, a globally unique monotonic epoch assigned on every ordered
    /// frame. Keys of coalesced frames include it so a newer copy never moves
    /// ahead of an ordered frame, and removing an entry on `threadDeleted`
    /// never collides with still-queued pre-delete keys if the ID reappears.
    epochs: HashMap<String, u64>,
    next_epoch: u64,
    /// Per thread, the key in `latest` of its row and what a newer row must
    /// share to replace it, while no other frame of that thread was queued
    /// after it.
    snapshots: HashMap<String, (String, Snapshot)>,
}

/// What a thread row may replace a queued row of the same thread across:
/// the host it came from (`from`), and the threads and warp it names, which
/// a peer that has not stored them yet drops (`sanitize_shared_thread_links`).
#[derive(PartialEq)]
struct Snapshot {
    from: String,
    links: LinksHead,
}

enum Queued {
    Line(Arc<str>),
    /// The newest copy of a keyed frame, taken from `latest` when sent.
    Latest(String),
}

struct Held {
    thread: String,
    line: Arc<str>,
    due: Instant,
}

impl Outbox {
    fn push(&mut self, line: Arc<str>, now: Instant, selected: &impl Fn(&str) -> bool) {
        if self.queue.len() >= COALESCE_LIMIT {
            self.resync();
            return;
        }
        match classify(&line) {
            Class::Streaming { thread, key } => {
                if let Some(held) = self.held.get_mut(&key) {
                    held.line = line;
                    return;
                }
                let catching_up = self.catching_up_until.is_some_and(|until| now < until);
                let interval = if !catching_up && selected(&thread) {
                    SELECTED_FRAME
                } else {
                    BACKGROUND_FRAME
                };
                let due = self.released.get(&key).map_or(now, |at| *at + interval);
                if due <= now {
                    self.release(&thread, key, line, now);
                } else {
                    self.held.insert(key, Held { thread, line, due });
                }
            }
            Class::Latest(key) => self.enqueue(Some(key), line),
            Class::ThreadState { thread, key } => {
                self.snapshots.remove(&thread);
                let key = self.epoch_key(&thread, &key);
                self.enqueue(Some(key), line);
            }
            Class::Thread {
                thread,
                item,
                deleted,
                snapshot,
            } => {
                let tail = self.snapshots.remove(&thread);
                // The item's final copy supersedes its held streaming copy;
                // one still queued takes the newest text in place.
                if let Some(key) = item
                    && let Some(held) = self.held.remove(&key)
                {
                    let epoch_key = self.epoch_key(&thread, &key);
                    if let Some(queued) = self.latest.get_mut(&epoch_key) {
                        *queued = held.line;
                    }
                }
                let waiting: Vec<String> = self
                    .held
                    .iter()
                    .filter(|(_, held)| held.thread == thread)
                    .map(|(key, _)| key.clone())
                    .collect();
                if let Some((tail, queued_snapshot)) = tail
                    && snapshot.as_ref() == Some(&queued_snapshot)
                    && waiting.is_empty()
                    && let Some(queued) = self.latest.get_mut(&tail)
                {
                    *queued = line;
                    self.snapshots.insert(thread, (tail, queued_snapshot));
                    return;
                }
                for key in waiting {
                    let held = self.held.remove(&key).expect("a held key");
                    self.release(&thread, key, held.line, now);
                }
                if let Some(snapshot) = snapshot {
                    let key = self.epoch_key(&thread, &format!("thread\0{thread}"));
                    self.enqueue(Some(key.clone()), line);
                    self.snapshots.insert(thread.clone(), (key, snapshot));
                } else {
                    self.enqueue(None, line);
                }
                if deleted {
                    self.epochs.remove(&thread);
                } else {
                    self.next_epoch += 1;
                    self.epochs.insert(thread, self.next_epoch);
                }
            }
            Class::Other => self.enqueue(None, line),
        }
    }

    fn release(&mut self, thread: &str, key: String, line: Arc<str>, now: Instant) {
        self.snapshots.remove(thread);
        let queued = self.epoch_key(thread, &key);
        self.released.insert(key, now);
        self.enqueue(Some(queued), line);
    }

    fn epoch_key(&mut self, thread: &str, key: &str) -> String {
        let epoch = *self.epochs.entry(thread.to_owned()).or_insert_with(|| {
            self.next_epoch += 1;
            self.next_epoch
        });
        format!("{key}\0{epoch}")
    }

    /// Queues every held copy due by `now`, or all of them for `None`.
    fn release_due(&mut self, now: Option<Instant>) {
        let due: Vec<String> = self
            .held
            .iter()
            .filter(|(_, held)| now.is_none_or(|now| held.due <= now))
            .map(|(key, _)| key.clone())
            .collect();
        let at = now.unwrap_or_else(Instant::now);
        for key in due {
            let held = self.held.remove(&key).expect("a held key");
            self.release(&held.thread, key, held.line, at);
        }
        self.released
            .retain(|_, released| *released + BACKGROUND_FRAME > at);
    }

    fn next_due(&self) -> Option<Instant> {
        self.held.values().map(|held| held.due).min()
    }

    fn enqueue(&mut self, key: Option<String>, line: Arc<str>) {
        match key {
            Some(key) => {
                if self.latest.insert(key.clone(), line).is_none() {
                    self.queue.push_back(Queued::Latest(key));
                }
            }
            None => self.queue.push_back(Queued::Line(line)),
        }
    }

    fn pop(&mut self) -> Option<Arc<str>> {
        match self.queue.pop_front()? {
            Queued::Line(line) => Some(line),
            Queued::Latest(key) => self.latest.remove(&key),
        }
    }

    fn resync(&mut self) {
        let mut mix: HashMap<String, usize> = HashMap::new();
        for queued in &self.queue {
            let label = match queued {
                Queued::Line(line) => label(line),
                Queued::Latest(key) => self
                    .latest
                    .get(key)
                    .map_or_else(String::new, |line| label(line)),
            };
            *mix.entry(label).or_default() += 1;
        }
        let mut mix: Vec<(String, usize)> = mix.into_iter().collect();
        mix.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
        mix.truncate(8);
        warn!(
            queued = self.queue.len(),
            held = self.held.len(),
            mix = ?mix,
            "an attached client fell far behind; asking it to resync"
        );
        self.queue.clear();
        self.latest.clear();
        self.held.clear();
        self.epochs.clear();
        self.snapshots.clear();
        self.queue.push_back(Queued::Line(resync_line()));
        self.catching_up_until = Some(Instant::now() + CATCH_UP);
    }
}

/// Stateful per-connection filter that withholds broadcast frames belonging to
/// threads carrying flags unsupported by a peer connection, and emits a
/// non-tombstone `threadDeleted` event once when a thread transitions to an
/// unsupported flag so previously replicated copies are purged immediately.
pub struct PeerFlagFilter {
    host: String,
    emitted_delete: std::collections::HashSet<String>,
}

impl PeerFlagFilter {
    pub fn new(host: String) -> Self {
        Self {
            host,
            emitted_delete: std::collections::HashSet::new(),
        }
    }

    pub fn filter(
        &mut self,
        line: Arc<str>,
        peer_supports_flags: bool,
        peer_supported_flags: &std::collections::BTreeSet<String>,
    ) -> Option<Arc<str>> {
        if !crate::store::host_has_flagged_threads(&self.host)
            && !line.contains(r#""flags":"#)
            && !line.starts_with(r#"{"event":"river-pilot-shares-changed""#)
        {
            return Some(line);
        }
        let Ok(mut frame) = serde_json::from_str::<Frame>(&line) else {
            return Some(line);
        };
        let allowed_flags = |flags: &std::collections::BTreeSet<String>| {
            flags.is_empty()
                || (peer_supports_flags
                    && crate::link::peer_allows_flags(peer_supported_flags, flags))
        };
        let mut line = line;
        if let Frame::Event { payload, .. } = &mut frame
            && crate::waiting::for_peer(&self.host, allowed_flags, payload)
        {
            line = serde_json::to_string(&frame).ok()?.into();
        }
        let thread_allowed = |thread_id: &str, embedded_flags: Option<&Value>| {
            if let Some(flags_val) = embedded_flags
                && let Some(arr) = flags_val.as_array()
            {
                let flags: std::collections::BTreeSet<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if !allowed_flags(&flags) {
                    return false;
                }
            }
            if let Some(cached) = crate::store::cached_thread_flags(&self.host, thread_id)
                && !allowed_flags(&cached)
            {
                return false;
            }
            true
        };
        match frame {
            Frame::Platform(PlatformFrame::Notification {
                target: Some(ref target),
                ..
            }) => {
                if !thread_allowed(&target.thread_id, None) {
                    return None;
                }
                Some(line)
            }
            Frame::Platform(_) => Some(line),
            Frame::Event {
                event,
                mut payload,
                from,
            } => match event.as_str() {
                "river-pilot-event" => {
                    let Some(thread_id) = payload["threadId"].as_str().map(str::to_owned) else {
                        return Some(line);
                    };
                    let embedded_flags =
                        payload.get("thread").and_then(|thread| thread.get("flags"));
                    if !thread_allowed(&thread_id, embedded_flags) {
                        let is_thread_update = payload["kind"] == "thread"
                            || payload
                                .get("thread")
                                .is_some_and(|thread| !thread.is_null());
                        if is_thread_update && self.emitted_delete.insert(thread_id.clone()) {
                            let purge = Frame::Event {
                                event,
                                payload: serde_json::json!({
                                    "kind": "threadDeleted",
                                    "threadId": thread_id,
                                }),
                                from,
                            };
                            return serde_json::to_string(&purge).ok().map(Into::into);
                        }
                        return None;
                    }
                    if payload["kind"] == "thread"
                        || payload
                            .get("thread")
                            .is_some_and(|thread| !thread.is_null())
                    {
                        self.emitted_delete.remove(&thread_id);
                    }
                    if let Some(outstanding) = payload["outstandingRequests"].as_array_mut() {
                        let before = outstanding.len();
                        outstanding.retain(|req| {
                            req["threadId"]
                                .as_str()
                                .is_none_or(|id| thread_allowed(id, None))
                                && req["callerId"]
                                    .as_str()
                                    .is_none_or(|id| thread_allowed(id, None))
                        });
                        if outstanding.len() != before {
                            let rewritten = Frame::Event {
                                event,
                                payload,
                                from,
                            };
                            return serde_json::to_string(&rewritten).ok().map(Into::into);
                        }
                    }
                    Some(line)
                }
                "river-pilot-needs-human" => {
                    let Some(entries) = payload.as_array_mut() else {
                        return Some(line);
                    };
                    let before = entries.len();
                    entries.retain(|entry| {
                        entry["threadId"]
                            .as_str()
                            .is_none_or(|id| thread_allowed(id, None))
                    });
                    if entries.len() == before {
                        return Some(line);
                    }
                    serde_json::to_string(&Frame::Event {
                        event,
                        payload,
                        from,
                    })
                    .ok()
                    .map(Into::into)
                }
                "river-pilot-repo-urls" | "river-pilot-activity" => {
                    let Some(map) = payload.as_object_mut() else {
                        return Some(line);
                    };
                    let before = map.len();
                    map.retain(|id, _| thread_allowed(id, None));
                    if map.len() == before {
                        return Some(line);
                    }
                    serde_json::to_string(&Frame::Event {
                        event,
                        payload,
                        from,
                    })
                    .ok()
                    .map(Into::into)
                }
                "river-pilot-open-document" => {
                    if let Some(thread_id) = payload.as_str()
                        && !thread_allowed(thread_id, None)
                    {
                        return None;
                    }
                    Some(line)
                }
                crate::artifact_shares::EVENT => {
                    if let Some(thread_id) = payload["threadId"].as_str().filter(|s| !s.is_empty())
                    {
                        if !thread_allowed(thread_id, None) {
                            return None;
                        }
                    } else if payload["shareId"].as_str().is_some_and(|s| !s.is_empty()) {
                        // Unthreaded shares are local-only and invisible to peers.
                        return None;
                    }
                    Some(line)
                }
                _ => Some(line),
            },
            Frame::Call(_) | Frame::Reply { .. } => Some(line),
        }
    }
}

/// `line` as a peer takes it: an event of a fork still copying its history
/// is withheld from a peer that lacks `FORK_COMPLETION`.
pub fn for_peer(line: Arc<str>, fork_completion: impl FnOnce() -> bool) -> Option<Arc<str>> {
    if crate::fork::hidden_in(&line) && !fork_completion() {
        return None;
    }
    Some(line)
}

/// A `river-pilot-warps` broadcast as a personal peer takes it: without the
/// warps a shared daemon owns, which are that host's, not this daemon's to
/// pass on, and which a peer from before shared hosts would take as its own.
pub fn strip_shared_warps(line: Arc<str>) -> Arc<str> {
    if !line.starts_with(r#"{"event":"river-pilot-warps""#) || !line.contains(r#""sharedHost":"#) {
        return line;
    }
    let Ok(mut frame) = serde_json::from_str::<Frame>(&line) else {
        return line;
    };
    if let Frame::Event { payload, .. } = &mut frame
        && let Some(warps) = payload.as_array_mut()
    {
        warps.retain(|warp| warp["sharedHost"].is_null());
        if let Ok(encoded) = serde_json::to_string(&frame) {
            return encoded.into();
        }
    }
    line
}

pub fn strip_ordered_warps(line: Arc<str>) -> Arc<str> {
    if !line.starts_with(r#"{"event":"river-pilot-warps""#)
        || !line.contains(r#""standingOrders":"#)
    {
        return line;
    }
    let Ok(mut frame) = serde_json::from_str::<Frame>(&line) else {
        return line;
    };
    if let Frame::Event { payload, .. } = &mut frame
        && let Some(warps) = payload.as_array_mut()
    {
        warps.retain(|warp| {
            warp["standingOrders"]
                .as_str()
                .is_none_or(|orders| orders.trim().is_empty())
        });
        if let Ok(encoded) = serde_json::to_string(&frame) {
            return encoded.into();
        }
    }
    line
}

pub fn resync_line() -> Arc<str> {
    serde_json::to_string(&Frame::Event {
        event: RESYNC.to_owned(),
        payload: Value::Null,
        from: None,
    })
    .expect("a static frame serializes")
    .into()
}

enum Class {
    /// A running item: `key` names it, a newer copy replaces it.
    Streaming {
        thread: String,
        key: String,
    },
    /// A frame carrying a whole state, which a newer copy with the same key
    /// replaces.
    Latest(String),
    /// A frame carrying a whole state of one thread, which a newer copy
    /// replaces until the thread's next ordered frame.
    ThreadState {
        thread: String,
        key: String,
    },
    /// Any other frame about one thread; `item` keys a finished item, and
    /// `snapshot` is set for the thread's whole row (`kind: thread` without
    /// `items`, which also resets the transcript).
    Thread {
        thread: String,
        item: Option<String>,
        deleted: bool,
        snapshot: Option<Snapshot>,
    },
    Other,
}

/// Events whose payload is the whole of what they report, so only the newest
/// matters.
pub(crate) const WHOLE_STATE_EVENTS: &[&str] = &[
    "river-pilot-needs-human",
    "river-pilot-warps",
    crate::warps::DISSOLVED_WARPS,
    "river-pilot-repo-urls",
    crate::warp_budgets::WARP_BUDGETS_EVENT,
    "river-pilot-phones",
    "river-pilot-notices",
    crate::provider_billing::VERSION_EVENT,
];
/// `river-pilot-event` kinds whose payload is the whole of a thread's state of
/// that kind and does not overlap with fields carried by other coalescible
/// kinds (`thread` remains an ordered barrier so `tools`/`compacting` updates
/// never reorder across a full thread snapshot).
const WHOLE_STATE_KINDS: &[&str] = &["usage", "context", "tools", "compacting", "inbox"];

#[derive(serde::Deserialize)]
struct EventHead {
    event: String,
    #[serde(default)]
    payload: Option<PayloadHead>,
    #[serde(default)]
    from: Option<String>,
}

#[derive(serde::Deserialize)]
struct FromHead {
    #[serde(default)]
    from: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PayloadHead {
    kind: Option<String>,
    thread_id: Option<String>,
    item: Option<ItemHead>,
    thread: Option<LinksHead>,
    items: Option<serde::de::IgnoredAny>,
    estimated: Option<bool>,
}

#[derive(serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct LinksHead {
    parent: Option<String>,
    reports_to: Option<String>,
    warp: Option<String>,
}

#[derive(serde::Deserialize)]
struct ItemHead {
    id: Option<String>,
    state: Option<String>,
}

fn classify(line: &str) -> Class {
    if line.starts_with(r#"{"platform":"badge""#) {
        return Class::Latest("badge".to_owned());
    }
    if line.starts_with(r#"{"event":"river-pilot-changed""#) {
        return Class::Latest(line.to_owned());
    }
    if let Some(event) = WHOLE_STATE_EVENTS
        .iter()
        .copied()
        .find(|event| line.starts_with(&format!(r#"{{"event":"{event}""#)))
        .or_else(|| crate::modules::host_only_latest_event_in_frame(line))
    {
        let from = serde_json::from_str::<FromHead>(line)
            .ok()
            .and_then(|head| head.from)
            .unwrap_or_default();
        return Class::Latest(format!("{event}\0{from}"));
    }
    if !line.starts_with(r#"{"event":"river-pilot-event""#) {
        return Class::Other;
    }
    let Ok(EventHead {
        payload: Some(payload),
        from,
        ..
    }) = serde_json::from_str::<EventHead>(line)
    else {
        return Class::Other;
    };
    let (Some(kind), Some(thread)) = (payload.kind, payload.thread_id) else {
        return Class::Other;
    };
    let item = payload
        .item
        .and_then(|item| Some((item.id?, item.state)))
        .filter(|_| kind == "item");
    match item {
        Some((id, state)) => {
            let key = format!("item\0{thread}\0{id}");
            if state.as_deref() == Some("running") {
                Class::Streaming { thread, key }
            } else {
                Class::Thread {
                    thread,
                    item: Some(key),
                    deleted: false,
                    snapshot: None,
                }
            }
        }
        None if WHOLE_STATE_KINDS.contains(&kind.as_str()) => Class::ThreadState {
            key: format!("{kind}\0{thread}\0{}", payload.estimated.unwrap_or(false)),
            thread,
        },
        None => Class::Thread {
            deleted: kind == "threadDeleted",
            snapshot: payload
                .thread
                .filter(|_| kind == "thread" && payload.items.is_none())
                .map(|links| Snapshot {
                    from: from.unwrap_or_default(),
                    links,
                }),
            thread,
            item: None,
        },
    }
}

/// `event kind` of a frame, for the overflow log.
fn label(line: &str) -> String {
    match serde_json::from_str::<EventHead>(line) {
        Ok(head) => match head.payload.and_then(|payload| payload.kind) {
            Some(kind) => format!("{} {kind}", head.event),
            None => head.event,
        },
        Err(_) => line.chars().take(24).collect(),
    }
}

#[cfg(test)]
pub(crate) mod panic_report_tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Every event's fields, as text.
    pub(crate) struct Logged(pub(crate) Arc<Mutex<Vec<String>>>);

    struct Fields<'a>(&'a mut String);

    impl tracing::field::Visit for Fields<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={value:?} ", field.name()));
        }
    }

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
            let mut fields = String::new();
            event.record(&mut Fields(&mut fields));
            self.0.lock().unwrap().push(fields);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn report(panic: &(dyn std::any::Any + Send), parks: bool) -> (Outcome, String) {
        let logged = Arc::new(Mutex::new(Vec::new()));
        let outcome = tracing::subscriber::with_default(Logged(logged.clone()), || {
            panicked("act", &ClientId("client".into()), CallId(7), panic, parks)
        });
        let logged = logged.lock().unwrap().join("\n");
        (outcome, logged)
    }

    /// A panic carrying a URL's credentials leaves them out of both the
    /// refusal and the log, which names the call.
    #[test]
    fn a_panics_credentials_reach_neither_the_caller_nor_the_log() {
        for parks in [true, false] {
            let panic: Box<dyn std::any::Any + Send> = Box::new(String::from(
                "cloning https://review:REVIEW_ONLY_SECRET@example.invalid/repo failed",
            ));
            let (outcome, logged) = report(panic.as_ref(), parks);
            assert!(failed_partway(&outcome, "act", parks), "{outcome:?}");
            assert!(!format!("{outcome:?}").contains("cloning"), "{outcome:?}");
            assert!(!logged.contains("REVIEW_ONLY_SECRET"), "{logged}");
            assert!(logged.contains("call=\"act\""), "{logged}");
            assert!(logged.contains("id=7"), "{logged}");
            assert!(logged.contains("example.invalid/repo"), "{logged}");
        }
    }

    /// A call that failed inside the daemon is refused with `REPLAY_UNKNOWN`
    /// only to a client that parks a call that may have run; any other is
    /// told it failed, which it takes for a refusal, and does not send it
    /// again at once. These are the answers the window's own tests are
    /// given (`apps/desktop/tests/fixtures/failed-inside.json`). A call
    /// sent again after a dropped link is refused alike to both.
    #[test]
    fn a_call_that_failed_may_have_run_only_for_a_client_that_parks() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../apps/desktop/tests/fixtures/failed-inside.json"
        ))
        .unwrap();
        let refused = |why, parks| match may_have_run("act", why, parks) {
            Outcome::Refused(reason) => reason,
            other => panic!("{other:?}"),
        };
        let parking = refused(Uncertain::Failed, true);
        assert!(parking.contains(REPLAY_UNKNOWN), "{parking}");
        assert_eq!(parking, fixture["parks"]);
        let not_parking = refused(Uncertain::Failed, false);
        assert!(!not_parking.contains(REPLAY_UNKNOWN), "{not_parking}");
        assert_eq!(
            not_parking,
            "act failed inside the daemon; it may have run in part"
        );
        assert_eq!(not_parking, fixture["doesNotPark"]);
        let repeated = refused(Uncertain::Repeated, false);
        assert!(repeated.contains(REPLAY_UNKNOWN), "{repeated}");
        assert_eq!(repeated, refused(Uncertain::Repeated, true));
    }

    /// A failed call's refusal a linked host passes on in the words for a
    /// client that parks, wrapped in what this daemon adds, reaches a
    /// client that does not in the words for it; one that parks gets it as
    /// it came. A dropped link's refusal, and any other, reach both as they
    /// came.
    #[test]
    fn a_refusal_passed_on_is_told_as_its_client_is_told_one() {
        let Outcome::Refused(failed) = may_have_run("act", Uncertain::Failed, true) else {
            unreachable!()
        };
        let passed = format!("asking devbox: {failed}");
        assert_eq!(as_told(passed.clone(), true), passed);
        let told = as_told(passed, false);
        assert_eq!(
            told,
            "asking devbox: act failed inside the daemon; it may have run in part"
        );
        assert!(!told.contains(REPLAY_UNKNOWN), "{told}");
        let Outcome::Refused(repeated) = may_have_run("act", Uncertain::Repeated, true) else {
            unreachable!()
        };
        assert_eq!(as_told(repeated.clone(), false), repeated);
        assert_eq!(
            as_told("Thread is archived".into(), false),
            "Thread is archived"
        );
        assert!(parks(&[crate::link::PARKS_MAY_HAVE_RUN.to_owned()]));
        assert!(!parks(&[crate::session::HOSTS_CAPABILITY.to_owned()]));
        // A daemon passes a refusal on this way, and acts on one itself
        // only once (`linked_sign_in`): its hello says it parks.
        assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PARKS_MAY_HAVE_RUN));
    }

    /// A panic that is not text is left out of the log, not shown in some
    /// other form.
    #[test]
    fn a_panic_that_is_not_text_is_left_out_of_the_log() {
        let panic: Box<dyn std::any::Any + Send> = Box::new(42_u64);
        let (_, logged) = report(panic.as_ref(), true);
        assert!(logged.contains("message=\"not text\""), "{logged}");
        assert!(!logged.contains("42"), "{logged}");
    }
}

#[cfg(test)]
mod forward_tests {
    use serde_json::json;

    use super::*;

    const STREAM_TICK: Duration = Duration::from_millis(33);

    fn item_frame(thread: &str, id: &str, text: &str, state: &str) -> Arc<str> {
        serde_json::to_string(&Frame::Event {
            event: "river-pilot-event".to_owned(),
            payload: json!({
                "kind": "item",
                "threadId": thread,
                "item": {"id": id, "threadId": thread, "kind": "assistant", "state": state, "text": text},
            }),
            from: None,
        })
        .unwrap()
        .into()
    }

    fn event(payload: Value) -> Arc<str> {
        serde_json::to_string(&Frame::Event {
            event: "river-pilot-event".to_owned(),
            payload,
            from: None,
        })
        .unwrap()
        .into()
    }

    #[test]
    fn outbox_preserves_fork_announce_items_and_delete_epoch_ordering() {
        let mut outbox = Outbox::default();
        let now = Instant::now();
        let none = |_: &str| false;

        // 1. A `kind: "thread"` carrying `"items": []` (fork::announce) must not
        // be overwritten by a subsequent metadata `kind: "thread"` update.
        outbox.push(
            event(json!({
                "kind": "thread",
                "threadId": "t1",
                "thread": {"id": "t1", "title": "Forked"},
                "items": []
            })),
            now,
            &none,
        );
        outbox.push(
            event(json!({
                "kind": "thread",
                "threadId": "t1",
                "thread": {"id": "t1", "title": "Renamed"}
            })),
            now,
            &none,
        );
        let mut drained = Vec::new();
        while let Some(line) = outbox.pop() {
            drained.push(line);
        }
        assert_eq!(
            drained.len(),
            2,
            "fork announce and follow-up thread must both emit"
        );
        assert!(
            drained[0].contains("\"items\":[]"),
            "first must keep fork items: {}",
            drained[0]
        );

        // 2. Removing epoch on `threadDeleted` must never collide with a still-queued
        // pre-delete `thread` frame if the same thread ID reappears immediately.
        outbox.push(
            event(json!({
                "kind": "thread",
                "threadId": "t2",
                "thread": {"id": "t2", "title": "Before Delete"}
            })),
            now,
            &none,
        );
        outbox.push(
            event(json!({
                "kind": "threadDeleted",
                "threadId": "t2"
            })),
            now,
            &none,
        );
        outbox.push(
            event(json!({
                "kind": "thread",
                "threadId": "t2",
                "thread": {"id": "t2", "title": "After Reimport"}
            })),
            now,
            &none,
        );
        let mut order = Vec::new();
        while let Some(line) = outbox.pop() {
            order.push(line);
        }
        assert_eq!(
            order.len(),
            3,
            "all three ordered events must remain distinct: {order:?}"
        );
        assert!(order[0].contains("Before Delete"));
        assert!(order[1].contains("threadDeleted"));
        assert!(order[2].contains("After Reimport"));

        // 3. Full `thread` snapshot must act as an ordering barrier against
        // overlapping `tools` / `compacting` updates: `tools([A]) -> thread([A])
        // -> tools([])` must never reorder into `tools([]) -> thread([A])`.
        outbox.push(
            event(json!({
                "kind": "tools",
                "threadId": "t3",
                "running": ["call-A"],
                "waiting": true
            })),
            now,
            &none,
        );
        outbox.push(
            event(json!({
                "kind": "thread",
                "threadId": "t3",
                "thread": {"id": "t3", "runningTools": ["call-A"]}
            })),
            now,
            &none,
        );
        outbox.push(
            event(json!({
                "kind": "tools",
                "threadId": "t3",
                "running": [],
                "waiting": false
            })),
            now,
            &none,
        );
        let mut tool_order = Vec::new();
        while let Some(line) = outbox.pop() {
            tool_order.push(line);
        }
        assert_eq!(
            tool_order.len(),
            3,
            "tools -> thread -> tools must keep all three frames in order: {tool_order:?}"
        );
        assert!(tool_order[0].contains("\"running\":[\"call-A\"]"));
        assert!(tool_order[1].contains("\"runningTools\":[\"call-A\"]"));
        assert!(tool_order[2].contains("\"running\":[]"));
    }

    #[test]
    fn a_thread_row_replaces_its_queued_copy_only_while_it_is_the_threads_last_frame() {
        let mut outbox = Outbox::default();
        let now = Instant::now();
        let none = |_: &str| false;
        let row = |thread: &str, title: &str| {
            event(
                json!({"kind": "thread", "threadId": thread, "thread": {"id": thread, "title": title}}),
            )
        };
        for line in [
            row("a", "a1"),
            row("b", "b1"),
            row("a", "a2"),
            item_frame("b", "i", "done", "complete"),
            row("b", "b2"),
            event(json!({"kind": "tools", "threadId": "a", "running": []})),
            row("a", "a3"),
            event(json!({"kind": "threadDeleted", "threadId": "b"})),
            row("b", "b3"),
            row("b", "b4"),
        ] {
            outbox.push(line, now, &none);
        }
        let mut drained = Vec::new();
        while let Some(line) = outbox.pop() {
            let frame: Value = serde_json::from_str(&line).unwrap();
            let payload = &frame["payload"];
            drained.push(match payload["kind"].as_str().unwrap() {
                "thread" => payload["thread"]["title"].as_str().unwrap().to_owned(),
                kind => format!("{kind} {}", payload["threadId"].as_str().unwrap()),
            });
        }
        assert_eq!(
            drained,
            [
                "a2",
                "b1",
                "item b",
                "b2",
                "tools a",
                "a3",
                "threadDeleted b",
                "b4"
            ],
        );
    }

    /// A peer drops rows relayed from another host (`wanted`), so a row
    /// never replaces a queued row that came from another host.
    #[test]
    fn a_thread_row_replaces_only_a_queued_row_from_the_same_host() {
        let mut outbox = Outbox::default();
        let now = Instant::now();
        let none = |_: &str| false;
        let row = |from: Option<&str>, title: &str| -> Arc<str> {
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-event".to_owned(),
                payload: json!({"kind": "thread", "threadId": "t", "thread": {"id": "t", "title": title}}),
                from: from.map(str::to_owned),
            })
            .unwrap()
            .into()
        };
        for line in [
            row(None, "own 1"),
            row(Some("peer"), "relayed 1"),
            row(Some("peer"), "relayed 2"),
            row(None, "own 2"),
            row(None, "own 3"),
        ] {
            outbox.push(line, now, &none);
        }
        let mut drained = Vec::new();
        while let Some(line) = outbox.pop() {
            let frame: Value = serde_json::from_str(&line).unwrap();
            drained.push(
                frame["payload"]["thread"]["title"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
        }
        assert_eq!(drained, ["own 1", "relayed 2", "own 3"]);
    }

    /// A peer drops a row's reference to a thread it has not stored yet, so
    /// a row that names other threads differently from its queued copy never
    /// moves ahead of the rows that create them.
    #[test]
    fn a_thread_row_that_changes_its_links_stays_behind_the_threads_it_names() {
        let mut outbox = Outbox::default();
        let now = Instant::now();
        let none = |_: &str| false;
        let row = |thread: &str, title: &str, links: Value| {
            let mut row = json!({"id": thread, "title": title});
            row.as_object_mut()
                .unwrap()
                .extend(links.as_object().unwrap().clone());
            event(json!({"kind": "thread", "threadId": thread, "thread": row}))
        };
        for line in [
            row("a", "a1", json!({})),
            row("b", "b created", json!({})),
            row("a", "a2", json!({"reportsTo": "b"})),
            row("a", "a3", json!({"reportsTo": "b"})),
            row("c", "c created", json!({})),
            row("a", "a4", json!({"reportsTo": "b", "parent": "c"})),
            row(
                "a",
                "a5",
                json!({"reportsTo": "b", "parent": "c", "warp": "w"}),
            ),
        ] {
            outbox.push(line, now, &none);
        }
        let mut drained = Vec::new();
        while let Some(line) = outbox.pop() {
            let frame: Value = serde_json::from_str(&line).unwrap();
            drained.push(
                frame["payload"]["thread"]["title"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
        }
        assert_eq!(drained, ["a1", "b created", "a3", "c created", "a4", "a5"]);
    }

    /// A burst of thread rows larger than `COALESCE_LIMIT` reaches a client
    /// that reads nothing meanwhile as each thread's newest row, with no
    /// resync.
    #[tokio::test]
    async fn a_burst_of_thread_rows_coalesces_without_a_resync() {
        const THREADS: usize = 2_500;
        const ROUNDS: usize = 10;
        const { assert!(THREADS * ROUNDS > COALESCE_LIMIT) };
        let (events, receiver) = broadcast::channel::<Arc<str>>(BROADCAST_CAPACITY);
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let forwarder = tokio::spawn(forward_events(receiver, out, |_: &str| false, Some));
        for round in 0..ROUNDS {
            for thread in 0..THREADS {
                let id = format!("t{thread}");
                events
                    .send(event(
                        json!({"kind": "thread", "threadId": id, "thread": {"id": id, "round": round}}),
                    ))
                    .unwrap();
                while events.len() >= BROADCAST_CAPACITY / 2 {
                    tokio::task::yield_now().await;
                }
            }
        }
        while !events.is_empty() {
            tokio::task::yield_now().await;
        }
        drop(events);
        let drain = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(line) = lines.recv().await {
                received.push(line);
            }
            received
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), forwarder)
            .await
            .unwrap()
            .unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(30), drain)
            .await
            .unwrap()
            .unwrap();
        assert!(!received.iter().any(|line| line.contains(RESYNC)));
        let mut newest = HashMap::new();
        for line in &received {
            let frame: Value = serde_json::from_str(line).unwrap();
            let thread = &frame["payload"]["thread"];
            newest.insert(
                thread["id"].as_str().unwrap().to_owned(),
                thread["round"].as_u64().unwrap(),
            );
        }
        assert_eq!(newest.len(), THREADS);
        assert!(newest.values().all(|round| *round == ROUNDS as u64 - 1));
        assert!(received.len() < 2 * THREADS, "{} frames", received.len());
    }

    #[test]
    fn frames_are_classified_by_what_a_newer_copy_supersedes() {
        assert!(matches!(
            classify(&item_frame("t", "i", "hello", "running")),
            Class::Streaming { thread, .. } if thread == "t"
        ));
        assert!(matches!(
            classify(&item_frame("t", "i", "hello", "complete")),
            Class::Thread {
                thread,
                item: Some(_),
                ..
            } if thread == "t"
        ));
        assert!(matches!(
            classify(&event(
                json!({"kind": "status", "threadId": "t", "status": "running"})
            )),
            Class::Thread { item: None, .. }
        ));
        let usage = |estimated| {
            classify(&event(
                json!({"kind": "usage", "threadId": "t", "used": 1, "estimated": estimated}),
            ))
        };
        let (Class::ThreadState { key: estimate, .. }, Class::ThreadState { key: measured, .. }) =
            (usage(true), usage(false))
        else {
            panic!("usage is a whole state");
        };
        assert_ne!(estimate, measured);
        let needs: Arc<str> = serde_json::to_string(&Frame::Event {
            event: "river-pilot-needs-human".to_owned(),
            payload: json!([]),
            from: None,
        })
        .unwrap()
        .into();
        assert!(matches!(classify(&needs), Class::Latest(_)));
        let needs = |from: Option<&str>| -> Arc<str> {
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-needs-human".to_owned(),
                from: from.map(str::to_owned),
                payload: serde_json::json!([]),
            })
            .unwrap()
            .into()
        };
        let (Class::Latest(mine), Class::Latest(theirs)) =
            (classify(&needs(None)), classify(&needs(Some("peer"))))
        else {
            panic!("needs is a whole state");
        };
        assert_ne!(
            mine, theirs,
            "each host's needs list is its own newest copy"
        );
        assert!(wanted(&needs(None), Audience::Peer));
        assert!(!wanted(&needs(Some("peer")), Audience::Peer));
        assert!(wanted(&needs(Some("peer")), Audience::App));
        let repo_urls = |from: Option<&str>| -> Arc<str> {
            serde_json::to_string(&Frame::Event {
                event: "river-pilot-repo-urls".to_owned(),
                from: from.map(str::to_owned),
                payload: serde_json::json!({"t": "https://github.com/o/a"}),
            })
            .unwrap()
            .into()
        };
        assert!(wanted(&repo_urls(None), Audience::Peer));
        assert!(
            !wanted(&repo_urls(None), Audience::App),
            "the map for peers"
        );
        assert!(wanted(&repo_urls(Some("mac")), Audience::App));
        assert!(!wanted(&repo_urls(Some("mac")), Audience::Peer));
        let message: Arc<str> = serde_json::to_string(&Frame::Event {
            event: "river-pilot-peer-event".into(),
            payload: serde_json::json!({"threadId": "t", "from": "another-thread", "kind": "message", "text": "hi"}),
            from: None,
        })
        .unwrap()
        .into();
        assert!(wanted(&message, Audience::Peer), "{message}");
        let replicated: Arc<str> = serde_json::to_string(&Frame::Event {
            event: "river-pilot-peer-event".into(),
            payload: serde_json::json!({"threadId": "t", "from": "another-thread"}),
            from: Some("peer".into()),
        })
        .unwrap()
        .into();
        assert!(!wanted(&replicated, Audience::Peer), "{replicated}");
        let badge: Arc<str> =
            serde_json::to_string(&Frame::Platform(PlatformFrame::Badge { count: Some(1) }))
                .unwrap()
                .into();
        assert!(matches!(classify(&badge), Class::Latest(_)));
        assert!(!wanted(&badge, Audience::Peer));
        let notification = |from: Option<&str>| -> Arc<str> {
            serde_json::to_string(&Frame::Platform(PlatformFrame::Notification {
                title: "t".into(),
                body: "b".into(),
                sound: String::new(),
                from: from.map(str::to_owned),
                target: None,
            }))
            .unwrap()
            .into()
        };
        assert!(wanted(&notification(None), Audience::Peer));
        assert!(!wanted(&notification(Some("peer")), Audience::Peer));
        assert!(wanted(&notification(Some("peer")), Audience::App));
        for event in ["river-pilot-phones", "river-pilot-notices"] {
            let host_event = |from: Option<&str>| -> Arc<str> {
                serde_json::to_string(&Frame::Event {
                    event: event.to_owned(),
                    from: from.map(str::to_owned),
                    payload: serde_json::json!([]),
                })
                .unwrap()
                .into()
            };
            assert!(
                matches!(classify(&host_event(None)), Class::Latest(_)),
                "{event} carries whole state"
            );
            assert!(
                wanted(&host_event(None), Audience::App),
                "local {event} goes to app"
            );
            assert!(
                !wanted(&host_event(Some("peer")), Audience::App),
                "peer {event} must not go to app"
            );
            assert!(
                !wanted(&host_event(None), Audience::Peer),
                "local {event} must not go to peers"
            );
            assert!(
                !wanted(&host_event(Some("peer")), Audience::Peer),
                "peer {event} must not go to peers"
            );
        }
        let _mod_event_guard =
            crate::modules::register_test_host_only_latest_event("test-module-serve-host-only");
        let mod_event = |from: Option<&str>| -> Arc<str> {
            serde_json::to_string(&Frame::Event {
                event: "test-module-serve-host-only".to_owned(),
                from: from.map(str::to_owned),
                payload: serde_json::json!({"level": 0.5}),
            })
            .unwrap()
            .into()
        };
        assert!(
            matches!(classify(&mod_event(None)), Class::Latest(_)),
            "module host-only event must coalesce under Class::Latest"
        );
        assert!(
            wanted(&mod_event(None), Audience::App),
            "local module host-only event goes to local app"
        );
        assert!(
            !wanted(&mod_event(Some("peer")), Audience::App),
            "peer module host-only event must not go to app"
        );
        assert!(
            !wanted(&mod_event(None), Audience::Peer),
            "local module host-only event must never leak to linked peers"
        );
        assert!(
            !wanted(&mod_event(Some("peer")), Audience::Peer),
            "peer module host-only event must not go to peers"
        );
        assert!(
            allow_host_only_module_event(false, false, &mod_event(None)),
            "owner session on personal daemon receives local module host-only event"
        );
        assert!(
            !allow_host_only_module_event(false, true, &mod_event(None)),
            "shared_client session must never receive local module host-only events"
        );
        assert!(
            !allow_host_only_module_event(true, false, &mod_event(None)),
            "shared daemon must block local module host-only events even when client omits SHARED_CLIENT"
        );
        assert!(matches!(classify(&resync_line()), Class::Other));
    }

    #[test]
    fn window_tolerates_wifi_jitter_and_floors_at_64kib() {
        let mut window = Window::new();
        assert_eq!(window.size, WINDOW_MIN);
        assert_eq!(WINDOW_MIN, 64 * 1024);
        assert_eq!(QUEUE_TARGET, Duration::from_millis(200));
        assert_eq!(PEER_GONE, Duration::from_secs(40));

        let now = Instant::now();
        window.best = Some((Duration::from_millis(40), now));
        window.in_flight = 8192;
        window.sent = 8192;
        window
            .writes
            .push_back((8192, now - Duration::from_millis(180)));
        window.credit(8192);
        assert_eq!(
            window.size,
            WINDOW_MIN + 8192,
            "180ms RTT (< 40ms + 200ms jitter budget) must grow the window instead of throttling"
        );

        let grown = window.size;
        window.in_flight = 8192;
        window.sent += 8192;
        window
            .writes
            .push_back((window.sent, now - Duration::from_millis(400)));
        window.credit(8192);
        assert_eq!(
            window.size,
            (grown * 4 / 5).max(WINDOW_MIN),
            "400ms RTT (> 40ms + 200ms jitter budget) must shrink toward WINDOW_MIN"
        );
    }

    /// A notification keeps its click target across the link, and a frame
    /// from a daemon from before targets still reads, with none.
    #[test]
    fn notification_frames_carry_an_optional_target() {
        let target = crate::notify::NotificationTarget {
            thread_id: "thread".into(),
            item_id: Some("question".into()),
        };
        let line = serde_json::to_string(&Frame::Platform(PlatformFrame::Notification {
            title: "t".into(),
            body: "b".into(),
            sound: String::new(),
            from: None,
            target: Some(target.clone()),
        }))
        .unwrap();
        let Frame::Platform(PlatformFrame::Notification { target: read, .. }) =
            serde_json::from_str(&line).unwrap()
        else {
            panic!("{line}");
        };
        assert_eq!(read, Some(target));
        let legacy = r#"{"platform":"notification","title":"t","body":"b","sound":""}"#;
        let Ok(PlatformFrame::Notification { target, .. }) = serde_json::from_str(legacy) else {
            panic!("{legacy}");
        };
        assert_eq!(target, None);
    }

    #[test]
    fn shared_daemon_filters_open_path_for_all_and_binds_open_url_to_sole_shared_client() {
        let open_path = serde_json::to_string(&Frame::Platform(PlatformFrame::OpenPath {
            path: "/tmp/a".into(),
            from: None,
        }))
        .unwrap();
        let open_url = serde_json::to_string(&Frame::Platform(PlatformFrame::OpenUrl {
            url: "https://example.com".into(),
            from: None,
        }))
        .unwrap();
        assert!(allow_platform_frame(false, &open_path));
        assert!(allow_platform_frame(false, &open_url));
        assert!(!allow_platform_frame(true, &open_path));
        assert!(!allow_platform_frame(true, &open_url));

        let broadcast = Arc::new(Broadcast::default());
        // Simulates a second connection whose socket subscribed to broadcasts
        // before completing Hello (pending handshake).
        let mut pending_broadcast_rx = broadcast.subscribe();
        broadcast.set_shared_daemon(true);

        // 0 attached windows -> refused.
        assert!(broadcast.open_path(std::path::Path::new("/tmp/a")).is_err());
        assert!(broadcast.open_url("https://example.com").is_err());

        // 1 standard/older window -> refused.
        let standard_id = ClientId("standard".into());
        {
            let (_guard, rx) = broadcast.track_app_data(standard_id.clone(), false);
            assert!(rx.is_none());
            assert!(broadcast.open_url("https://example.com").is_err());
        }

        // 1 sole isolated shared-client window (control + data) -> allowed,
        // delivered ONLY on that window's private direct channel (never onto
        // broadcast.frames, so pending_broadcast_rx receives nothing).
        let client_a = ClientId("isolated-a".into());
        let _ctl_a = broadcast.track_app_control(client_a.clone(), true);
        let (_data_a, mut direct_a) = broadcast.track_app_data(client_a.clone(), true);
        let direct_a = direct_a
            .as_mut()
            .expect("isolated data gets direct channel");
        assert!(broadcast.open_path(std::path::Path::new("/tmp/a")).is_err());
        assert!(broadcast.open_url("https://example.com").is_ok());
        let delivered = direct_a
            .try_recv()
            .expect("sole isolated client receives open_url");
        assert!(delivered.contains("https://example.com"), "{delivered}");
        assert!(
            pending_broadcast_rx.try_recv().is_err(),
            "pending broadcast subscriber must never receive shared-mode open_url"
        );

        // 1 isolated window + 1 standard/older window (even Control-only before
        // its Data finishes Hello) -> refused so the other window's request
        // cannot open a browser on the isolated desktop.
        {
            let _other_ctl = broadcast.track_app_control(standard_id, false);
            assert!(broadcast.open_url("https://example.com").is_err());
        }

        // 2 isolated shared-client windows -> refused.
        {
            let client_b = ClientId("isolated-b".into());
            let (_data_b, _direct_b) = broadcast.track_app_data(client_b, true);
            assert!(broadcast.open_url("https://example.com").is_err());
        }

        // Back to sole isolated window -> allowed again.
        assert!(broadcast.open_url("https://example.com/again").is_ok());
        let again = direct_a
            .try_recv()
            .expect("sole isolated client receives open_url");
        assert!(again.contains("https://example.com/again"), "{again}");
        assert!(pending_broadcast_rx.try_recv().is_err());

        // Even with a sole isolated shared-client window, non-http(s) schemes
        // and control characters are refused and never delivered.
        for bad in [
            "file:///etc/passwd",
            "smb://evil.example/share/payload.app",
            "ssh://evil.example",
            "javascript:alert(1)",
            "river-pilot://open?x=1",
            "https://example.com/a\nb",
            "https://example.com/a\rb",
            "https://example.com/a\tb",
            "https://example.com/\x00",
        ] {
            assert!(
                broadcast.open_url(bad).is_err(),
                "shared Broadcast::open_url must reject {bad:?}"
            );
            assert!(direct_a.try_recv().is_err());
        }
    }

    #[test]
    fn validate_open_url_allows_only_http_and_https_without_control_chars() {
        for good in [
            "https://example.com",
            "https://example.com/oauth/authorize?client_id=1&state=abc",
            "http://127.0.0.1:8765/callback?code=xyz",
            "HTTPS://Example.COM/path",
        ] {
            assert!(validate_open_url(good).is_ok(), "must accept {good:?}");
        }
        for bad in [
            "",
            "not a url",
            "file:///etc/passwd",
            "FILE:///Applications/Calculator.app",
            "smb://attacker.invalid/share/run.app",
            "ssh://user@host",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "mailto:user@example.com",
            "vscode://file/etc/passwd",
            "https://example.com/ok\nnewline",
            "https://example.com/ok\rcarriage",
            "ht\ttp://example.com/",
            "https://example.com/\x7f",
            " https://example.com",
            "https://example.com ",
            "https://example.com/a b",
        ] {
            assert!(validate_open_url(bad).is_err(), "must reject {bad:?}");
        }

        // Personal broadcast rejects disallowed schemes even when a window listens.
        let broadcast = Arc::new(Broadcast::default());
        let mut rx = broadcast.subscribe();
        assert!(broadcast.open_url("file:///etc/passwd").is_err());
        assert!(broadcast.open_url("smb://evil/share").is_err());
        assert!(rx.try_recv().is_err());
        assert!(broadcast.open_url("https://example.com/ok").is_ok());
        let frame = rx.try_recv().expect("https URL relayed");
        assert!(frame.contains("https://example.com/ok"), "{frame}");
    }

    /// A slow client gets a thread's coalesced state no earlier than the
    /// ordered frames queued before it: `usage → compaction → usage` keeps
    /// the newest usage after the compaction that clears it.
    #[tokio::test]
    async fn coalescing_never_moves_a_state_ahead_of_an_ordered_frame() {
        let (events, receiver) = broadcast::channel::<Arc<str>>(64);
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let forwarder = tokio::spawn(forward_events(receiver, out, |_: &str| false, Some));
        events
            .send(event(
                json!({"kind": "status", "threadId": "t", "status": "running"}),
            ))
            .unwrap();
        tokio::task::yield_now().await;
        let usage = |used: u64| event(json!({"kind": "usage", "threadId": "t", "used": used}));
        events.send(usage(1)).unwrap();
        events.send(usage(2)).unwrap();
        events
            .send(event(json!({"kind": "compacted", "threadId": "t"})))
            .unwrap();
        events.send(usage(3)).unwrap();
        events.send(usage(4)).unwrap();
        drop(events);
        let drain = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(line) = lines.recv().await {
                received.push(line);
            }
            received
        });
        tokio::time::timeout(Duration::from_secs(5), forwarder)
            .await
            .unwrap()
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), drain)
            .await
            .unwrap()
            .unwrap();
        let kinds: Vec<String> = received
            .iter()
            .skip(1)
            .map(|line| {
                let frame: Value = serde_json::from_str(line).unwrap();
                format!(
                    "{} {}",
                    frame["payload"]["kind"].as_str().unwrap(),
                    frame["payload"]["used"]
                )
            })
            .collect();
        assert_eq!(kinds, ["usage 2", "compacted null", "usage 4"]);
    }

    /// Ten threads stream long replies while the client drains at 128 KB/s:
    /// the session never asks for a resync, sends the selected thread's
    /// stream more often than the others', and delivers every final copy.
    #[tokio::test(flavor = "multi_thread")]
    async fn ten_streaming_threads_on_a_thin_link_never_resync() {
        let (events, receiver) = broadcast::channel::<Arc<str>>(BROADCAST_CAPACITY);
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let forwarder = tokio::spawn(forward_events(
            receiver,
            out,
            |thread: &str| thread == "t0",
            Some,
        ));
        let drain = tokio::spawn(async move {
            let started = Instant::now();
            let (mut received, mut bytes) = (Vec::new(), 0usize);
            while let Some(line) = lines.recv().await {
                bytes += line.len();
                let paced = Duration::from_secs_f64(bytes as f64 / (128.0 * 1024.0));
                tokio::time::sleep_until(tokio::time::Instant::from_std(started + paced)).await;
                received.push(line);
            }
            (received, bytes, started.elapsed())
        });
        let mut text = String::new();
        for frame in 0..90 {
            text.push_str(&"x".repeat(200));
            for thread in 0..10 {
                let thread = format!("t{thread}");
                events
                    .send(item_frame(&thread, "reply", &text, "running"))
                    .unwrap();
                if frame % 15 == 0 {
                    events
                        .send(event(
                            json!({"kind": "usage", "threadId": thread, "used": frame}),
                        ))
                        .unwrap();
                    events
                        .send(event(json!({"kind": "tools", "threadId": thread, "running": [], "waiting": false})))
                        .unwrap();
                }
            }
            tokio::time::sleep(STREAM_TICK).await;
        }
        for thread in 0..10 {
            events
                .send(item_frame(
                    &format!("t{thread}"),
                    "reply",
                    &text,
                    "complete",
                ))
                .unwrap();
        }
        drop(events);
        tokio::time::timeout(Duration::from_secs(60), forwarder)
            .await
            .unwrap()
            .unwrap();
        let (received, bytes, took) = tokio::time::timeout(Duration::from_secs(60), drain)
            .await
            .unwrap()
            .unwrap();
        assert!(!received.iter().any(|line| line.contains(RESYNC)));
        let running = |thread: &str| {
            let needle = format!(r#""threadId":"{thread}""#);
            received
                .iter()
                .filter(|line| line.contains(&needle) && line.contains(r#""state":"running""#))
                .count()
        };
        assert!(
            running("t0") > running("t1"),
            "t0 {} t1 {}",
            running("t0"),
            running("t1")
        );
        for thread in 0..10 {
            let needle = format!(r#""threadId":"t{thread}""#);
            let last = received
                .iter()
                .rposition(|line| line.contains(&needle) && line.contains(r#""kind":"assistant""#))
                .unwrap();
            assert!(
                received[last].contains(r#""state":"complete""#),
                "t{thread}"
            );
        }
        let offered = 10 * 90 * text.len() / 2;
        assert!(
            bytes * 4 < offered,
            "sent {bytes} of {offered} offered bytes in {took:?}"
        );
    }

    #[tokio::test]
    async fn a_slow_client_gets_each_streaming_item_once_with_its_latest_text_in_order() {
        let (events, receiver) = broadcast::channel::<Arc<str>>(64);
        // A writer with room for one frame: the first send lands at once,
        // everything after it queues in the forwarder.
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let forwarder = tokio::spawn(forward_events(receiver, out, |_: &str| false, Some));
        let first = item_frame("t", "other", "first", "complete");
        events.send(first.clone()).unwrap();
        tokio::task::yield_now().await;
        for text in ["h", "he", "hel", "hello"] {
            events
                .send(item_frame("t", "stream", text, "running"))
                .unwrap();
        }
        let status: Arc<str> = serde_json::to_string(&Frame::Event {
            event: "river-pilot-event".to_owned(),
            payload: json!({"kind": "status", "threadId": "t", "status": "running"}),
            from: None,
        })
        .unwrap()
        .into();
        events.send(status.clone()).unwrap();
        events
            .send(item_frame("t", "stream", "hello world", "running"))
            .unwrap();
        events
            .send(item_frame("t", "stream", "hello world", "complete"))
            .unwrap();
        drop(events);
        let drain = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(line) = lines.recv().await {
                received.push(line);
            }
            received
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), forwarder)
            .await
            .unwrap()
            .unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), drain)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received[0], first);
        // The stream's copies before the status collapsed into one, holding
        // the newest text sent before it; the copy after it is superseded by
        // the final one and never jumps the status.
        let stream: Vec<&Arc<str>> = received
            .iter()
            .filter(|line| {
                line.contains(r#""id":"stream""#) && line.contains(r#""state":"running""#)
            })
            .collect();
        assert_eq!(stream.len(), 1, "{received:?}");
        assert!(stream[0].contains(r#""text":"hello""#), "{}", stream[0]);
        let position = |needle: &str| {
            received
                .iter()
                .position(|line| line.contains(needle))
                .unwrap()
        };
        assert!(position(r#""id":"stream""#) < position(r#""kind":"status""#));
        assert!(received.last().unwrap().contains(r#""state":"complete""#));
        assert!(!received.iter().any(|line| line.contains(RESYNC)));
    }

    #[test]
    fn rewrite_data_event_prefix_translates_wire_events_without_mutating_payload() {
        let encoded = encode(&Line::Msg(DataMsg::Event {
            name: "river-pilot-warps".to_owned(),
            payload: serde_json::value::RawValue::from_string(
                r#"[{"id":"w1","note":"river-pilot-warps literal"}]"#.to_owned(),
            )
            .unwrap(),
        }));
        let legacy = rewrite_data_event_prefix(&encoded, "river-pilot-", "legacy-");
        let parsed: serde_json::Value = serde_json::from_str(&legacy).unwrap();
        assert_eq!(parsed["msg"]["event"]["name"], "legacy-warps");
        assert_eq!(
            parsed["msg"]["event"]["payload"][0]["note"],
            "river-pilot-warps literal"
        );
        let back = rewrite_data_event_prefix(&legacy, "legacy-", "river-pilot-");
        assert_eq!(back.as_ref(), encoded);
        assert!(fallback_event_prefix(&[]).is_none());
        // Pre-bridge released River Pilot builds advertise PARKS_MAY_HAVE_RUN / CHECK_PROVIDER
        // and must be recognized as native River Pilot (never misidentified as legacy).
        assert!(is_native_river_pilot_capabilities(&[
            crate::link::RIVER_PILOT_EVENTS.to_owned()
        ]));
        assert!(is_native_river_pilot_capabilities(&[
            crate::link::PARKS_MAY_HAVE_RUN.to_owned()
        ]));
        assert!(is_native_river_pilot_capabilities(&[
            crate::link::CHECK_PROVIDER.to_owned()
        ]));
        assert!(!is_native_river_pilot_capabilities(&[
            crate::session::HOSTS_CAPABILITY.to_owned()
        ]));
    }

    #[tokio::test]
    async fn falling_behind_the_broadcast_asks_for_one_resync() {
        let (events, receiver) = broadcast::channel::<Arc<str>>(2);
        let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
        let forwarder = tokio::spawn(forward_events(receiver, out, |_: &str| false, Some));
        for n in 0..10 {
            events
                .send(item_frame("t", &format!("i{n}"), "x", "complete"))
                .unwrap();
        }
        drop(events);
        let drain = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(line) = lines.recv().await {
                received.push(line);
            }
            received
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), forwarder)
            .await
            .unwrap()
            .unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), drain)
            .await
            .unwrap()
            .unwrap();
        assert!(received.iter().any(|line| line.contains(RESYNC)));
    }

    /// A peer that dialed in is held to the capabilities its hello carried,
    /// as a peer that was dialed is to its own: `Kill thread and tools` goes
    /// to a daemon that advertised it and is refused by one that did not,
    /// whichever side opened the link.
    #[tokio::test]
    async fn an_inbound_peer_is_refused_a_call_its_hello_did_not_cover() {
        use crate::action::Action;
        use crate::peers::Session;
        let kill = || Request::Act {
            action: Action::KillThreadAndTools { id: "t".into() },
        };
        let calls = Calls::new("laptop".into());
        let (out, mut sent) = mpsc::unbounded_channel();
        calls.opened(out);
        calls.set_capabilities(&[crate::session::HOSTS_CAPABILITY.to_owned()]);
        let refused = calls.request(kill()).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains(crate::link::KILL_THREAD_AND_TOOLS),
            "{refused:#}"
        );
        assert!(
            sent.try_recv().is_err(),
            "nothing was sent for a refused call"
        );

        calls.set_capabilities(
            &crate::peers::DIAL_CAPABILITIES
                .iter()
                .map(|c| (*c).to_owned())
                .collect::<Vec<_>>(),
        );
        let pending = tokio::spawn(async move { calls.request(kill()).await });
        let line = tokio::time::timeout(Duration::from_secs(5), sent.recv())
            .await
            .expect("the call went out")
            .expect("sender alive");
        assert!(line.contains("kill_thread_and_tools"), "{line}");
        pending.abort();
    }

    /// A hub forwarding `kill_request` to a host that dialed in holds it to
    /// that host's hello too.
    #[tokio::test]
    async fn an_inbound_peer_without_kill_request_is_refused_it() {
        use crate::action::Action;
        use crate::peers::Session;
        let calls = Calls::new("laptop".into());
        let (out, mut sent) = mpsc::unbounded_channel();
        calls.opened(out);
        calls.set_capabilities(&[crate::link::KILL_THREAD_AND_TOOLS.to_owned()]);
        let kill = Request::Act {
            action: Action::KillRequest {
                id: "t".into(),
                kill: "k".into(),
                tools: true,
                at: 0,
            },
        };
        let refused = calls.request(kill).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains(crate::link::KILL_REQUEST),
            "{refused:#}"
        );
        assert!(
            sent.try_recv().is_err(),
            "nothing was sent for a refused call"
        );
    }

    /// A window reads what a peer runs from its `river-pilot-hosts` entry, where
    /// a dialed peer's state carries its hello; an inbound one's must too.
    #[test]
    fn an_inbound_peers_state_lists_what_its_hello_said_it_runs() {
        use crate::peers::Session;
        let calls = Calls::new("laptop".into());
        assert_eq!(calls.state()["daemon"]["capabilities"], json!([]));
        calls.set_capabilities(&[crate::link::DISMISS_QUESTION.to_owned()]);
        assert_eq!(
            calls.state()["daemon"]["capabilities"],
            json!([crate::link::DISMISS_QUESTION])
        );
    }

    /// A daemon that dialed in carries data calls on its data connection
    /// while that connection answers them, and on control otherwise.
    #[test]
    fn an_inbound_peer_carries_data_calls_while_its_data_connection_answers() {
        use crate::peers::Session;
        let calls = Calls::new("laptop".into());
        assert!(!calls.data_calls());
        let (out, _lines) = mpsc::unbounded_channel();
        calls.data_opened(out.clone());
        assert!(calls.data_calls());
        calls.data_closed(&out);
        assert!(!calls.data_calls());
        assert!(!calls.data_lane());
    }

    #[test]
    fn a_dialing_daemon_names_its_instance() {
        use crate::peers::Session;
        let calls = Calls::new("laptop".into());
        assert_eq!(calls.instance(), "");
        calls.set_instance("dialer");
        assert_eq!(calls.instance(), "dialer");
        calls.set_instance("");
        assert_eq!(calls.instance(), "", "an older dialer names none");
    }

    #[tokio::test]
    async fn data_closed_terminally_closes_retired_watches_against_late_local_and_routed_installs()
    -> Result<()> {
        use std::future::Future;
        use std::pin::Pin;
        use tokio::sync::oneshot;

        let (root_a, core_a) = crate::session_tests::core()?;
        let (_root_b, core_b) = crate::session_tests::core()?;
        let workspace_b = tempfile::tempdir()?;
        core_b.state.store.lock().create(
            &uuid::Uuid::new_v4().to_string(),
            "Watched",
            crate::model::Workspace {
                cwd: workspace_b.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let local_doc = root_a.path().join("local.md");
        let remote_doc = workspace_b.path().join("remote.md");
        fs_err::write(&local_doc, "# local\n")?;
        fs_err::write(&remote_doc, "# remote\n")?;

        let watches_b = Arc::new(crate::session::Watches::default());
        let (installed_tx, installed_rx) = oneshot::channel::<()>();
        let (reply_tx, reply_rx) = oneshot::channel::<()>();
        let installed_tx = Arc::new(parking_lot::Mutex::new(Some(installed_tx)));
        let reply_rx = Arc::new(tokio::sync::Mutex::new(Some(reply_rx)));

        struct GatedReplyPeer {
            core_b: Core,
            watches_b: Arc<crate::session::Watches>,
            installed: Arc<parking_lot::Mutex<Option<oneshot::Sender<()>>>>,
            reply: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<()>>>>,
        }

        impl crate::peers::Session for GatedReplyPeer {
            fn request(
                &self,
                request: crate::session::Request,
            ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
                let core_b = self.core_b.clone();
                let watches_b = self.watches_b.clone();
                let installed = self.installed.clone();
                let reply = self.reply.clone();
                Box::pin(async move {
                    if matches!(request, crate::session::Request::WatchDocument { .. }) {
                        let answer = crate::session::handle_in(
                            &core_b,
                            Actor::Peer("hub".into()),
                            request,
                            Some(&watches_b),
                        )
                        .await?;
                        if let Some(tx) = installed.lock().take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = reply.lock().await.take() {
                            let _ = rx.await;
                        }
                        Ok(answer)
                    } else {
                        crate::session::handle_in(
                            &core_b,
                            Actor::Peer("hub".into()),
                            request,
                            Some(&watches_b),
                        )
                        .await
                    }
                })
            }
            fn connected(&self) -> bool {
                true
            }
            fn state(&self) -> Value {
                json!({"state": "connected"})
            }
        }

        core_a
            .state
            .peers
            .register(Arc::new(crate::peers::Peer::new(
                "peer-b".into(),
                "peer-b".into(),
                Arc::new(GatedReplyPeer {
                    core_b: core_b.clone(),
                    watches_b: watches_b.clone(),
                    installed: installed_tx,
                    reply: reply_rx,
                }),
            )))?;

        let clients = Clients::default();
        let client = ClientId::fresh();
        clients.data_opened(&client);
        let retired = clients.watches(&client);

        // Start a routed WatchDocument whose reply will arrive AFTER data_closed
        // (without the task being aborted beforehand).
        let mut routed_task = {
            let core_a = core_a.clone();
            let retired = retired.clone();
            let path = remote_doc.display().to_string();
            let cwd = workspace_b.path().display().to_string();
            tokio::spawn(async move {
                crate::session::handle_in(
                    &core_a,
                    Actor::User,
                    crate::session::Request::WatchDocument {
                        path,
                        cwd,
                        host: Some("peer-b".into()),
                        token: "tok-routed-late".into(),
                    },
                    Some(&retired),
                )
                .await
            })
        };
        tokio::select! {
            res = installed_rx => {
                res.expect("routed watch signal dropped before installing remote watch");
            }
            early = &mut routed_task => {
                panic!("routed watch task exited before installing remote watch: {early:?}");
            }
        }
        assert_eq!(core_b.state.files.active_watches(), 1);

        // Data disconnects: removes and terminally closes `retired`.
        clients.data_closed(&client, &core_a);

        // 1. Late routed WatchDocument reply finishes after data_closed -> must
        // unwatch on peer-b and return Err("Session closed").
        let _ = reply_tx.send(());
        let routed_err = routed_task
            .await
            .unwrap()
            .expect_err("routed watch completing after data_closed must fail");
        assert!(
            format!("{routed_err:#}").contains("closed"),
            "{routed_err:#}"
        );
        assert_eq!(core_b.state.files.active_watches(), 0);

        // 2. Late local WatchDocument poll running against `retired` after
        // data_closed -> must fail and leave 0 active local watchers.
        let local_err = crate::session::handle_in(
            &core_a,
            Actor::User,
            crate::session::Request::WatchDocument {
                path: local_doc.display().to_string(),
                cwd: root_a.path().display().to_string(),
                host: None,
                token: "tok-local-late".into(),
            },
            Some(&retired),
        )
        .await
        .expect_err("local watch against retired registry must fail");
        assert!(format!("{local_err:#}").contains("closed"), "{local_err:#}");
        assert_eq!(core_a.state.files.active_watches(), 0);

        // 3. A subsequent data connection for the same client gets a fresh open registry.
        clients.data_opened(&client);
        let fresh = clients.watches(&client);
        assert!(
            crate::session::handle_in(
                &core_a,
                Actor::User,
                crate::session::Request::WatchDocument {
                    path: local_doc.display().to_string(),
                    cwd: root_a.path().display().to_string(),
                    host: None,
                    token: "tok-fresh".into(),
                },
                Some(&fresh),
            )
            .await
            .is_ok()
        );
        assert_eq!(core_a.state.files.active_watches(), 1);
        clients.data_closed(&client, &core_a);
        assert_eq!(core_a.state.files.active_watches(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn windows_host_enforces_windows_paths_across_upgrade_reconnect_and_rollback() {
        use crate::peers::Session;

        // 1. Older hub without `WINDOWS_PATHS` is refused at the Windows-host
        //    boundary (preventing older hubs from discovering Windows workspaces
        //    they would reject as obsolete SSH paths).
        let err = require_windows_host_peer_capability(true, true, false, "old-hub")
            .expect_err("Windows host must refuse peer lacking windows_paths");
        assert!(
            format!("{err:#}").contains(crate::link::WINDOWS_PATHS),
            "{err:#}"
        );

        // 2. After the hub upgrades and reconnects advertising `WINDOWS_PATHS`,
        //    the Windows-host boundary accepts the link.
        require_windows_host_peer_capability(true, true, true, "old-hub")
            .expect("Windows host accepts upgraded peer");

        // 3. If the hub rolls back and reconnects without `WINDOWS_PATHS`, the
        //    Windows-host boundary rejects it again cleanly.
        assert!(require_windows_host_peer_capability(true, true, false, "old-hub").is_err());

        // 4. Unix-to-Unix links (and non-peer local UI clients) are unaffected.
        require_windows_host_peer_capability(false, true, false, "old-hub")
            .expect("Unix host stays compatible with older hubs");
        require_windows_host_peer_capability(true, false, false, "local-ui")
            .expect("local UI client is not blocked by peer check");

        // 5. Dialed-in peer `Calls::unsupported` blocks Windows-path requests
        //    before upgrade, allows them after upgrade, and blocks them again
        //    after rollback.
        let calls = Calls::new("old-hub".into());
        let (out, mut sent) = mpsc::unbounded_channel();
        calls.opened(out);
        let win_list = Request::ListWorkspaceFiles {
            cwd: r"C:\Users\ada\repo".into(),
            host: None,
            known: None,
        };
        calls.set_capabilities(&[crate::session::HOSTS_CAPABILITY.to_owned()]);
        let refused = calls.request(win_list.clone()).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains(crate::link::WINDOWS_PATHS),
            "{refused:#}"
        );

        // Simulate reconnect after upgrade: advertises DIAL_CAPABILITIES (which includes WINDOWS_PATHS).
        calls.set_capabilities(
            &crate::peers::DIAL_CAPABILITIES
                .iter()
                .map(|c| (*c).to_owned())
                .collect::<Vec<_>>(),
        );
        let pending = calls.request(win_list.clone());
        let sent_line = tokio::select! {
            line = sent.recv() => line.expect("upgraded peer receives call"),
            _ = pending => unreachable!("call awaits reply"),
        };
        assert!(
            sent_line.contains("C:\\\\Users\\\\ada\\\\repo"),
            "{sent_line}"
        );

        // Simulate rollback reconnect: WINDOWS_PATHS disappears -> refused again.
        calls.set_capabilities(&[crate::session::HOSTS_CAPABILITY.to_owned()]);
        assert!(calls.request(win_list).await.is_err());
    }

    #[tokio::test]
    async fn disconnected_inbound_peer_returns_link_error_before_capability_check() {
        use crate::action::Action;
        use crate::peers::Session;

        let kill = || Request::Act {
            action: Action::KillThreadAndTools { id: "t".into() },
        };
        let calls = Calls::new("vm-inbound".into());
        // Disconnected before any hello: must return a [link] error, not an update message.
        let err = calls.request(kill()).await.unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.starts_with(LINK_ERROR),
            "expected [link] error while disconnected, got: {text}"
        );
        assert!(
            !text.contains("update it"),
            "disconnected inbound peer must not blame an old daemon, got: {text}"
        );

        // Connected then closed: must again return a [link] error.
        let (out, _sent) = mpsc::unbounded_channel();
        calls.opened(out.clone());
        calls.set_capabilities(&[crate::session::HOSTS_CAPABILITY.to_owned()]);
        calls.closed(&out);
        let closed_err = calls.request(kill()).await.unwrap_err();
        assert!(
            format!("{closed_err:#}").starts_with(LINK_ERROR),
            "expected [link] error after close, got: {closed_err:#}"
        );

        // With control closed but data still open, a data-lane cancel still
        // reaches the peer over data (e.g. `ForwardedHash::drop`), while a
        // control-lane call still returns a [link] error.
        let (data_out, mut data_sent) = mpsc::unbounded_channel();
        calls.set_capabilities(&[
            crate::session::HOSTS_CAPABILITY.to_owned(),
            crate::link::PATH_HASH.to_owned(),
        ]);
        calls.data_opened(data_out.clone());
        let control_err = calls.request(kill()).await.unwrap_err();
        assert!(
            format!("{control_err:#}").starts_with(LINK_ERROR),
            "expected [link] error on control lane while control is closed, got: {control_err:#}"
        );
        let cancel = Request::CancelPathHash {
            call: "hash-1".into(),
            host: None,
        };
        let pending = calls.request(cancel.clone());
        let line = tokio::select! {
            line = data_sent.recv() => line.expect("cancel travels over live data connection"),
            _ = pending => unreachable!("cancel awaits reply"),
        };
        assert!(line.contains("hash-1"), "{line}");

        // Once data also closes, the data-lane request fails with a [link] error.
        calls.data_closed(&data_out);
        let both_closed_err = calls.request(cancel).await.unwrap_err();
        assert!(
            format!("{both_closed_err:#}").starts_with(LINK_ERROR),
            "expected [link] error once both lanes are closed, got: {both_closed_err:#}"
        );
    }
}

#[cfg(test)]
mod line_limit_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn fragmented_lines_and_eof_enforce_the_receive_limit() -> Result<()> {
        for (payload, expected) in [
            (&b"12345678\n"[..], Some("12345678")),
            (&b"12345678"[..], Some("12345678")),
            (&b"123456789\n"[..], None),
            (&b"123456789"[..], None),
        ] {
            let (mut writer, reader) = tokio::io::duplex(2);
            let writing = tokio::spawn(async move { writer.write_all(payload).await });
            let mut lines = BufReader::new(reader).lines();
            let mut partial = Vec::new();
            let result = next_line_with_limit(&mut lines, &mut partial, &Inbound::app(), 8).await;
            match expected {
                Some(expected) => assert_eq!(result?, Some(expected.to_owned())),
                None => assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData),
            }
            let _ = writing.await?;
        }
        Ok(())
    }

    /// On a zstd data connection the limit holds on the decoded lines: a
    /// small frame that expands past it fails the read at the limit.
    #[tokio::test]
    async fn a_zstd_frame_expanding_past_the_receive_limit_fails_at_the_limit() -> Result<()> {
        let limit = 64 * 1024;
        let bomb = zstd::encode_all(&vec![b'x'; 256 * limit][..], 1)?;
        assert!(bomb.len() < limit, "{} bytes", bomb.len());
        let mut lines = super::super::conn::zstd_lines(BufReader::new(&bomb[..]).lines(), true)?;
        let mut partial = Vec::new();
        let result = next_line_with_limit(&mut lines, &mut partial, &Inbound::app(), limit).await;
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert!(partial.is_empty());
        Ok(())
    }
}
