//! A welcomed connection: relay frames both ways, the `river-pilot/phone/1`
//! ping, path changes, and the computer's changed settings.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use parking_lot::Mutex;
use river_pilot_net::{
    frame::{read_frame, write_frame},
    iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream},
    paths,
};
use river_pilot_relay_protocol::phone::{DaemonControl, PhoneControl, frame_type};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    cancel::Cancel,
    client::Inner,
    dial::{Reported, close_saying, reading_ended_into},
    error::PhoneError,
    records::{Lookup, PathInfo},
};

/// What a session hears next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// A relay frame from the computer, as JSON.
    Frame { text: String },
    /// The session moved to another path.
    PathChanged { path: PathInfo },
    /// The computer's relays, lookup or direct addresses changed; the phone
    /// keeps these from now on.
    SettingsChanged {
        relays: Vec<String>,
        lookup: Lookup,
        addrs: Vec<String>,
    },
}

/// One welcomed connection to the computer.
///
/// The computer's frames are read as the app asks for them. The session
/// reads its stream itself, so a pong is answered at once, but it reads past
/// a frame for the app (a relay frame, or new settings) only once the app
/// has taken the one before: it holds at most two (one waiting for
/// [`Session::recv`], one in hand), and QUIC's flow control holds the
/// computer to the stream's window beyond them. A computer whose phone stops
/// taking frames waits, and closes the connection with 1013 once its own
/// wait runs out; the phone resyncs as it comes back.
///
/// So the app keeps calling `recv()` for as long as it holds a session,
/// also while a [`crate::Race`] on it runs: its ping's answer comes behind
/// frames not taken yet, and a race whose ping waits on them takes a fresh
/// session, leaving those frames with the old one.
pub struct Session {
    connection: Connection,
    send: tokio::sync::Mutex<SendStream>,
    /// What `recv()` hands over.
    inbox: tokio::sync::Mutex<Inbox>,
    /// The place for the app's next frame, which `recv()` frees.
    room: Arc<Room>,
    /// Why it is over, for every call after: set by the reader before it
    /// closes the connection, or once heard.
    over: Arc<Mutex<Option<PhoneError>>>,
    /// The end `recv()` has answered: every later `recv()` answers it at
    /// once, so nothing queued after the end (a path change racing the
    /// close) comes out after it.
    said: Mutex<Option<PhoneError>>,
    /// Lets a test queue an event after the end.
    #[cfg(test)]
    events_tx: mpsc::UnboundedSender<Result<SessionEvent, PhoneError>>,
    pings: Arc<Mutex<HashMap<u64, oneshot::Sender<()>>>>,
    next_ping: AtomicU64,
    path: watch::Receiver<Option<river_pilot_net::PathKind>>,
    /// Lets a test change the path as the connection's paths would.
    #[cfg(test)]
    path_tx: watch::Sender<Option<river_pilot_net::PathKind>>,
    cancel: Cancel,
    /// Stops reading new frames from the network while letting `recv()` drain
    /// frames already accepted into `inbox`.
    sealed: Cancel,
}

/// What `recv()` reads: the reader's events, and the session's path, which
/// it tells as one change, the latest, however many came since it last did.
struct Inbox {
    /// What the session hears, and, last, why it is over.
    events: mpsc::UnboundedReceiver<Result<SessionEvent, PhoneError>>,
    path: watch::Receiver<Option<river_pilot_net::PathKind>>,
    /// False once the path can change no more.
    path_open: bool,
}

impl Session {
    pub(crate) fn start(
        inner: Arc<Inner>,
        connection: Connection,
        send: SendStream,
        recv: RecvStream,
        cancel: Cancel,
        mut reported: Reported,
    ) -> Arc<Self> {
        let (events_tx, events) = mpsc::unbounded_channel();
        let over = Arc::new(Mutex::new(None));
        let room = Arc::new(Room::default());
        // A client's shutdown closes the session's connection at once.
        inner.on_shutdown(&cancel, {
            let connection = connection.clone();
            Arc::new(move || connection.close(0u32.into(), b"done"))
        });
        let pings: Arc<Mutex<HashMap<u64, oneshot::Sender<()>>>> = Arc::default();
        // Subscribed before the first read of the path, so no change is
        // missed.
        let path_events = connection.path_events();
        let (path_tx, path) = watch::channel(paths::current(&connection));
        let sealed = Cancel::default();
        let session = Arc::new(Self {
            connection: connection.clone(),
            send: tokio::sync::Mutex::new(send),
            inbox: tokio::sync::Mutex::new(Inbox {
                events,
                path: path.clone(),
                path_open: true,
            }),
            room: room.clone(),
            over: over.clone(),
            said: Mutex::new(None),
            #[cfg(test)]
            events_tx: events_tx.clone(),
            pings: pings.clone(),
            next_ping: AtomicU64::new(1),
            path,
            #[cfg(test)]
            path_tx: path_tx.clone(),
            cancel: cancel.clone(),
            sealed: sealed.clone(),
        });
        let runtime = inner.runtime.clone();
        runtime.spawn(read(
            recv,
            connection.clone(),
            events_tx.clone(),
            room,
            pings,
            cancel.clone(),
            sealed,
            inner.frame_limit,
            over,
        ));
        runtime.spawn(paths::follow(
            path_events,
            connection.weak_handle(),
            path_tx,
        ));
        let weak = Arc::downgrade(&session);
        runtime.spawn(async move {
            // Tells the computer the phone's own public address whenever
            // its network check finds another than the one its hello
            // carried. (The dial registers the transport key first.)
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = reported.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let ip = *reported.borrow_and_update();
                        let Some(session) = weak.upgrade() else { return };
                        if session.control(&PhoneControl::ReportedIp { ip }).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        session
    }

    /// The next frame, path change or settings change; once the session is
    /// over, why, and the same at every call after.
    ///
    /// Taking a frame lets the session read the computer's next one: until
    /// the app calls this, the computer is held back (see [`Session`]).
    pub async fn recv(&self) -> Result<SessionEvent, PhoneError> {
        let mut inbox = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
            inbox = self.inbox.lock() => inbox,
        };
        if let Some(said) = self.said.lock().clone() {
            return Err(said);
        }
        let Inbox {
            events,
            path,
            path_open,
        } = &mut *inbox;
        // Everything the computer sent before the end comes first, even
        // once the reader has recorded why the session ended: that record
        // is for `send()` and `ping()`, which have nothing queued.
        let end = loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
                event = events.recv() => break match event {
                    Some(Ok(event)) => {
                        if !matches!(event, SessionEvent::PathChanged { .. }) {
                            self.room.taken();
                        }
                        return Ok(event);
                    }
                    Some(Err(over)) => {
                        *self.over.lock() = Some(over.clone());
                        over
                    }
                    None => {
                        let over = self.over.lock().clone();
                        match over {
                            Some(over) => over,
                            None => self.ended().await,
                        }
                    }
                },
                changed = path.changed(), if *path_open && !self.sealed.is_cancelled() => match changed {
                    Ok(()) => {
                        let now = PathInfo::of(path.borrow_and_update().as_ref());
                        return Ok(SessionEvent::PathChanged { path: now });
                    }
                    Err(_) => *path_open = false,
                },
            }
        };
        *self.said.lock() = Some(end.clone());
        Err(end)
    }

    /// Queues `event` as though it came after the end.
    #[cfg(test)]
    pub(crate) fn queue_after_the_end(&self, event: SessionEvent) {
        let _ = self.events_tx.send(Ok(event));
    }

    /// Changes the path, as the connection's paths would.
    #[cfg(test)]
    pub(crate) fn change_path(&self, path: Option<river_pilot_net::PathKind>) {
        self.path_tx.send_replace(path);
    }

    /// What waits for `recv()`, besides the path: the reader's events.
    #[cfg(test)]
    pub(crate) async fn events_waiting(&self) -> usize {
        self.inbox.lock().await.events.len()
    }

    /// The frames the session holds for the app: read from the stream, and
    /// not yet taken by `recv()`.
    #[cfg(test)]
    pub(crate) fn frames_held(&self) -> usize {
        self.room.held.load(Ordering::SeqCst)
    }

    /// Waits until the reader holds a frame it has no place for, and reads
    /// no further.
    #[cfg(test)]
    pub(crate) async fn reader_waits(&self) {
        self.room.waiting.notified().await;
    }

    /// Waits until the connection has ended, whoever ended it.
    #[cfg(test)]
    pub(crate) async fn connection_closed(&self) {
        self.connection.closed().await;
    }

    /// Sends a relay frame, as JSON.
    pub async fn send(&self, text: String) -> Result<(), PhoneError> {
        self.write(text.into_bytes()).await
    }

    /// The `river-pilot/phone/1` ping: resolves once the computer answers, or
    /// fails once the connection has ended. An answer behind frames the app
    /// has not taken waits for them: the session reads up to the first
    /// frame it has no place for.
    pub async fn ping(&self) -> Result<(), PhoneError> {
        let id = self.next_ping.fetch_add(1, Ordering::Relaxed);
        let (answered, answer) = oneshot::channel();
        self.pings.lock().insert(id, answered);
        if let Err(error) = self.control(&PhoneControl::Ping { id }).await {
            self.pings.lock().remove(&id);
            return Err(error);
        }
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(PhoneError::Cancelled),
            answer = answer => match answer {
                Ok(()) => Ok(()),
                Err(_) => Err(self.ended().await),
            },
            // The reader may be waiting for the app with the answer behind
            // frames not taken: the connection's end ends the ping itself.
            _ = self.connection.closed() => {
                self.pings.lock().remove(&id);
                Err(self.ended().await)
            }
        }
    }

    /// The path the session uses now. Never blocks.
    pub fn path(&self) -> PathInfo {
        PathInfo::of(self.path.borrow().as_ref())
    }

    /// Its connection, for tests that close it from this side.
    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Whether the connection has ended, for any reason: closed by the
    /// computer (1013 for a phone that stopped taking frames, say) or by
    /// this phone, gone idle, or this session's own end. Never blocks and
    /// reads nothing, so frames the app has not taken stay for `recv()`.
    /// The app asks before it swaps onto a session that waited unread.
    pub fn is_closed(&self) -> bool {
        self.cancel.is_cancelled()
            || self.sealed.is_cancelled()
            || self.connection.close_reason().is_some()
    }

    /// Seals the session so no new frames are read from the network while
    /// letting `recv()` drain frames already accepted into the inbox.
    /// Never blocks.
    pub fn seal(&self) {
        if self.sealed.cancel() {
            self.connection.close(0u32.into(), b"done");
        }
    }

    /// Ends the session and closes its connection. Never blocks; nothing
    /// more happens once it returns.
    pub fn shutdown(&self) {
        let sealed = self.sealed.cancel();
        let cancelled = self.cancel.cancel();
        if sealed || cancelled {
            self.connection.close(0u32.into(), b"done");
        }
    }

    pub(crate) async fn control(&self, control: &PhoneControl) -> Result<(), PhoneError> {
        let frame =
            serde_json::to_vec(control).map_err(|error| PhoneError::protocol(error.to_string()))?;
        self.write(frame).await
    }

    async fn write(&self, frame: Vec<u8>) -> Result<(), PhoneError> {
        if self.cancel.is_cancelled() {
            return Err(PhoneError::Cancelled);
        }
        let written = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
            written = async {
                let mut send = self.send.lock().await;
                write_frame(&mut *send, &frame).await
            } => written,
        };
        match written {
            Ok(()) => Ok(()),
            Err(_) => Err(self.ended().await),
        }
    }

    /// Why the session is over. Only the session's own cancel reads as
    /// `Cancelled`: a close this side made for any other reason is a lost
    /// connection, which the app dials again after.
    async fn ended(&self) -> PhoneError {
        let settled = self.cancel.is_cancelled() || self.over.lock().is_some();
        let closed = if settled {
            None
        } else {
            Some(self.connection.closed().await)
        };
        let over = self.over.lock().clone();
        end_of(self.cancel.is_cancelled(), over, closed.as_ref())
    }
}

/// Why a session is over, in this order: its own end (`cancelled`), what
/// its reader recorded as it closed the connection (`over`), then how the
/// connection closed (`closed`), where this side's close that was not the
/// session's own end reads as a lost connection, never as the app's cancel.
pub(crate) fn end_of(
    cancelled: bool,
    over: Option<PhoneError>,
    closed: Option<&ConnectionError>,
) -> PhoneError {
    if cancelled {
        return PhoneError::Cancelled;
    }
    if let Some(over) = over {
        return over;
    }
    match closed.map(PhoneError::of_connection) {
        Some(PhoneError::Cancelled) | None => PhoneError::unreachable("the connection closed"),
        Some(other) => other,
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The place for the app's next frame: one, which the reader takes for each
/// frame it queues for the app and `recv()` frees as it hands one over.
struct Room {
    free: tokio::sync::Semaphore,
    /// Frames read and not yet taken by the app, for tests.
    #[cfg(test)]
    held: std::sync::atomic::AtomicUsize,
    /// Told when the reader waits for the place, for tests.
    #[cfg(test)]
    waiting: tokio::sync::Notify,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            free: tokio::sync::Semaphore::new(1),
            #[cfg(test)]
            held: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            waiting: tokio::sync::Notify::new(),
        }
    }
}

impl Room {
    /// Takes the place for a frame the reader holds, waiting for the app to
    /// free it. False once the session is cancelled.
    async fn take(&self, cancel: &Cancel) -> bool {
        #[cfg(test)]
        {
            self.held.fetch_add(1, Ordering::SeqCst);
            if self.free.available_permits() == 0 {
                self.waiting.notify_one();
            }
        }
        tokio::select! {
            () = cancel.cancelled() => false,
            place = self.free.acquire() => {
                if let Ok(place) = place {
                    place.forget();
                }
                true
            }
        }
    }

    /// Frees the place: the app took the frame in it.
    fn taken(&self) {
        #[cfg(test)]
        self.held.fetch_sub(1, Ordering::SeqCst);
        self.free.add_permits(1);
    }
}

/// Reads the computer's frames until the stream ends: answers to pings at
/// once, and changed settings and relay frames for the app, each only once
/// the app has taken the one before (see [`Session`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the reader's state, each part shared with the session"
)]
async fn read(
    mut recv: RecvStream,
    connection: Connection,
    events: mpsc::UnboundedSender<Result<SessionEvent, PhoneError>>,
    room: Arc<Room>,
    pings: Arc<Mutex<HashMap<u64, oneshot::Sender<()>>>>,
    cancel: Cancel,
    sealed: Cancel,
    limit: usize,
    over: Arc<Mutex<Option<PhoneError>>>,
) {
    loop {
        if sealed.is_cancelled() {
            pings.lock().clear();
            let _ = events.send(Err(PhoneError::Cancelled));
            return;
        }
        let frame = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = sealed.cancelled() => {
                pings.lock().clear();
                let _ = events.send(Err(PhoneError::Cancelled));
                return;
            }
            frame = read_frame(&mut recv, limit) => frame,
        };
        let frame = match frame {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                if sealed.is_cancelled() {
                    pings.lock().clear();
                    let _ = events.send(Err(PhoneError::Cancelled));
                    return;
                }
                // The computer finished its stream: it sends nothing more,
                // and closes the connection once this phone has it all,
                // saying why (a restart, say). That close, not the stream's
                // end, is how the session ends; the connection itself, or
                // this session's own end, bounds the wait.
                let closed = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    () = sealed.cancelled() => {
                        pings.lock().clear();
                        let _ = events.send(Err(PhoneError::Cancelled));
                        return;
                    }
                    closed = connection.closed() => closed,
                };
                let why = end_of(cancel.is_cancelled(), None, Some(&closed));
                over.lock().get_or_insert_with(|| why.clone());
                pings.lock().clear();
                let _ = events.send(Err(why));
                return;
            }
            Err(_) => {
                if sealed.is_cancelled() {
                    pings.lock().clear();
                    let _ = events.send(Err(PhoneError::Cancelled));
                    return;
                }
                let why =
                    reading_ended_into(&connection, frame.as_ref().err(), Some(&over), &|closed| {
                        end_of(cancel.is_cancelled(), None, Some(closed))
                    });
                // Unanswered pings learn the session is over, and the next
                // `recv()` hears why.
                pings.lock().clear();
                let _ = events.send(Err(why));
                return;
            }
        };
        match frame_type(&frame).as_deref() {
            Some("pong" | "settings") => match serde_json::from_slice::<DaemonControl>(&frame) {
                Ok(DaemonControl::Pong { id }) => {
                    if let Some(answered) = pings.lock().remove(&id) {
                        let _ = answered.send(());
                    }
                }
                Ok(DaemonControl::Settings {
                    relays,
                    lookup,
                    addrs,
                }) => {
                    if !room.take(&cancel).await {
                        return;
                    }
                    let _ = events.send(Ok(SessionEvent::SettingsChanged {
                        relays: crate::records::sanitize_relays(relays),
                        lookup: Lookup::from_wire(&lookup),
                        addrs: crate::records::sanitize_addrs(addrs),
                    }));
                }
                _ => {}
            },
            _ => match String::from_utf8(frame) {
                Ok(text) => {
                    if !room.take(&cancel).await {
                        return;
                    }
                    let _ = events.send(Ok(SessionEvent::Frame { text }));
                }
                Err(_) => {
                    // Like a frame too large: a plain end the app dials
                    // again after, never read back as its own cancel.
                    let why = close_saying(
                        &connection,
                        PhoneError::unreachable("a frame from the computer was not text"),
                        b"a frame is not text",
                        Some(&over),
                    );
                    pings.lock().clear();
                    let _ = events.send(Err(why));
                    return;
                }
            },
        }
    }
}
