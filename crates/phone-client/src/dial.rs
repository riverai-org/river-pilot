//! A dial: the connection, the signed hello, waiting for Allow on a first
//! pairing, and the welcome.

use std::sync::Arc;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_net::{
    CloseCode,
    endpoint::keying_material,
    frame::{FrameError, read_frame, write_frame},
    iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream},
};
use river_pilot_relay_protocol::phone::{
    ALPN, CHECK_BYTES, CHECK_EXPORTER_LABEL, DaemonControl, EKM_BYTES, HELLO_EXPORTER_LABEL,
    PhoneControl, ReportedIp, check_digits, hello_message,
};
use tokio::sync::{Mutex, mpsc};

use crate::{
    cancel::Cancel,
    client::Inner,
    error::PhoneError,
    records::{DaemonAddress, Lookup, PairingClaim, Welcome, WssAddress},
    session::Session,
    signer::sign_hello,
};

/// What a dial says next.
// The welcome makes this variant large only where pointers are 64 bits: on
// a 32-bit target (armeabi-v7a) the lint does not fire.
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::large_enum_variant,
        reason = "one event per dial step, handed over once: a box would cost an allocation to save a move"
    )
)]
pub enum DialEvent {
    /// The pairing waits for Allow on the computer, which shows the same
    /// six digits. Comes again, with new digits, after a reattach.
    AwaitingApproval { digits: String },
    /// The phone is in.
    Welcomed {
        session: Arc<Session>,
        welcome: Welcome,
    },
}

/// One dial of a computer.
///
/// `cancel()`, or dropping the last reference, while the dial's connection
/// is open closes it with 4007 (`cancelled`): a pairing that waits ends on
/// the computer, and its code closes. Once `next()` has ended the dial
/// (welcomed, refused, or unreachable), neither sends anything: the
/// connection is gone or the session's, and a pairing that only dropped
/// stays for the next dial with the same code to come back to.
///
/// A pairing dial can end with `Closed { code: 4001 }` (`revoked` or
/// `reset`) when the computer unpairs every phone while it waits. Like a
/// 4005, the pairing is over: the app asks for a new code.
pub struct Dial {
    events: Mutex<mpsc::Receiver<Result<Step, PhoneError>>>,
    cancel: Cancel,
    open: Open,
    /// A test's pause inside `cancel()`, between setting the end and
    /// looking in the slot: told on the first, waits for the second.
    #[cfg(test)]
    pause: parking_lot::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

/// What the dial's task tells `next()`. A welcome waits in [`Open`] for
/// `next()` to take it.
enum Step {
    AwaitingApproval { digits: String },
    Welcomed,
}

/// What a cancel of the dial must end, held under one lock with the checks
/// of the end: the connection while it is open and still the dial's, then
/// the welcomed session until `next()` hands it to the app.
#[derive(Default)]
enum Held {
    #[default]
    Nothing,
    Connection(Connection),
    Welcome(Arc<Session>, Welcome),
}

type Open = Arc<parking_lot::Mutex<Held>>;

/// Ends what `open` still holds, as the phone's own cancel: an open
/// connection is closed with 4007, a session not yet handed over is shut
/// down. The lock is held throughout, so a `next()` waiting on it finds
/// nothing once this returns.
fn end_held(open: &Open) {
    let mut held = open.lock();
    match std::mem::take(&mut *held) {
        Held::Connection(connection) => {
            connection.close(CloseCode::CANCELLED.var_int(), b"cancelled");
        }
        Held::Welcome(session, _) => session.shutdown(),
        Held::Nothing => {}
    }
}

/// The largest frame the computer may send this phone: a quarter of the
/// device's physical memory, read with `sysconf`, so a computer that
/// misbehaves cannot take all of it. It is the rule iOS's `wss://` path
/// keeps today (`NetworkWebSocketOpener.maximumMessageSize`, a quarter of
/// `ProcessInfo.physicalMemory`). Android had no such cap: on Android it is
/// new. Confirmed by the maintainer, Nov 30, 2026. When the system will not
/// say how much memory it has, there is no cap (`usize::MAX`).
///
/// At the limit the phone closes the connection itself (code 0, a reason
/// for logs) and the session or dial ends `Unreachable`, so the app dials
/// again on its backoff, as after any lost connection ([`reading_ended`]).
pub(crate) static FRAME_LIMIT: std::sync::LazyLock<usize> =
    std::sync::LazyLock::new(|| frame_limit_for(physical_memory(), usize::MAX as u64));

/// A quarter of `physical_memory`, capped to a quarter of the platform's
/// `usize` address space so 32-bit targets with >= 16 GiB RAM never overflow
/// `usize::try_from` and fall back to an unbounded `usize::MAX` limit.
pub(crate) fn frame_limit_for(physical_memory: Option<u64>, usize_max: u64) -> usize {
    let Some(bytes) = physical_memory else {
        return usize::MAX;
    };
    let cap = bytes.min(usize_max) / 4;
    usize::try_from(cap).unwrap_or(usize::MAX / 4)
}

/// The device's physical memory in bytes, or `None` when the system will not
/// say.
pub(crate) fn physical_memory() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: `sysconf` only reads the system's configuration.
        let (pages, page) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        let pages = u64::try_from(pages).ok().filter(|pages| *pages > 0)?;
        let page = u64::try_from(page).ok().filter(|page| *page > 0)?;
        pages.checked_mul(page)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).ok()?;
        // SAFETY: `status.dwLength` is initialized to the struct size.
        let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
        (ok != 0 && status.ullTotalPhys > 0).then_some(status.ullTotalPhys)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

pub(crate) fn start(
    inner: Arc<Inner>,
    daemon: DaemonAddress,
    claim: Option<PairingClaim>,
    cancel: Cancel,
) -> Arc<Dial> {
    // Structural bound: a dial produces at
    // most one `AwaitingApproval` event followed by one terminal event
    // (`Welcomed` or `Err`), so capacity 2 is never exceeded by a valid dial.
    let (events, received) = mpsc::channel(2);
    let task_cancel = cancel.clone();
    let open = Open::default();
    let task_open = open.clone();
    // A client's shutdown closes what the dial holds at once, as its own
    // cancel does.
    inner.on_shutdown(&cancel, {
        let open = open.clone();
        Arc::new(move || end_held(&open))
    });
    inner.clone().runtime.spawn(async move {
        let dialled = tokio::select! {
            biased;
            () = task_cancel.cancelled() => Err(PhoneError::Cancelled),
            dialled = run(&inner, &daemon, claim, &task_cancel, &events, &task_open) => dialled,
        };
        // However the dial ended, its connection is no longer its own: a
        // cancel that ended it closes it as the phone's cancel (whichever of
        // `cancel()` and this reaches it first), and any other end leaves
        // it to close as it is, so a cancel or a drop from here sends
        // nothing.
        if task_cancel.is_cancelled() {
            end_held(&task_open);
        } else {
            let mut held = task_open.lock();
            if matches!(*held, Held::Connection(_)) {
                *held = Held::Nothing;
            }
        }
        if let Err(error) = dialled {
            inner.note_error(&error);
            let _ = events.try_send(Err(error));
        }
    });
    Arc::new(Dial {
        events: Mutex::new(received),
        cancel,
        open,
        #[cfg(test)]
        pause: parking_lot::Mutex::new(None),
    })
}

impl Dial {
    /// What the dial says next: waiting for Allow, or the welcome. Once
    /// cancelled, `Cancelled`.
    pub async fn next(&self) -> Result<DialEvent, PhoneError> {
        let mut events = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
            events = self.events.lock() => events,
        };
        let step = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(PhoneError::Cancelled),
            step = events.recv() => step.unwrap_or_else(|| Err(PhoneError::invalid("the dial is over")))?,
        };
        match step {
            Step::AwaitingApproval { digits } => Ok(DialEvent::AwaitingApproval { digits }),
            Step::Welcomed => {
                // Taken under the lock a cancel ends it under: a cancel
                // either came first and shut the session down, or comes
                // after the app has it.
                let mut held = self.open.lock();
                if self.cancel.is_cancelled() {
                    return Err(PhoneError::Cancelled);
                }
                match std::mem::take(&mut *held) {
                    Held::Welcome(session, welcome) => Ok(DialEvent::Welcomed { session, welcome }),
                    _ => Err(PhoneError::Cancelled),
                }
            }
        }
    }

    /// Whether the dial has ended; for tests.
    #[cfg(test)]
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Ends the dial. Never blocks; nothing more happens once it returns.
    /// While its connection is open, closes it with 4007; a welcome not yet
    /// taken by `next()` is shut down.
    pub fn cancel(&self) {
        self.cancel.cancel();
        #[cfg(test)]
        if let Some((reached, go)) = self.pause.lock().take() {
            let _ = reached.send(());
            let _ = go.recv();
        }
        end_held(&self.open);
    }

    /// Makes the next `cancel()` stop after setting the end, say so on the
    /// first channel, and go on once the test sends on its own; for tests.
    #[cfg(test)]
    pub(crate) fn pause_next_cancel(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel();
        *self.pause.lock() = Some((reached_tx, go_rx));
        (reached, go)
    }
}

impl Dial {
    /// Whether the dial still holds a connection or a welcomed session;
    /// for tests.
    #[cfg(test)]
    pub(crate) fn holds_something(&self) -> bool {
        !matches!(*self.open.lock(), Held::Nothing)
    }
}

impl Drop for Dial {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The dial itself. Dropped when cancelled, which drops the connection.
async fn run(
    inner: &Arc<Inner>,
    daemon: &DaemonAddress,
    claim: Option<PairingClaim>,
    cancel: &Cancel,
    events: &mpsc::Sender<Result<Step, PhoneError>>,
    open: &Open,
) -> Result<(), PhoneError> {
    let pairing = claim.is_some();
    let (connection, mut send, mut recv, reported) =
        hello(inner, daemon, claim, cancel, open).await?;
    let mut awaiting_approval = false;
    loop {
        let control = next_control(&connection, &mut recv, inner.frame_limit).await?;
        match control {
            DaemonControl::AwaitingApproval { .. } => {
                if !pairing {
                    return Err(PhoneError::protocol("awaiting approval on a key-only dial"));
                }
                if awaiting_approval {
                    return Err(PhoneError::protocol("duplicate awaiting approval"));
                }
                awaiting_approval = true;
                let exporter = keying_material::<CHECK_BYTES>(&connection, CHECK_EXPORTER_LABEL)
                    .map_err(|_| PhoneError::protocol("no keying material"))?;
                let digits = check_digits(&exporter);
                let _ = events.try_send(Ok(Step::AwaitingApproval { digits }));
            }
            DaemonControl::Welcome {
                device,
                host,
                relays,
                lookup,
                addrs,
                wss,
                fallback,
                transport_known,
            } => {
                // A pin is a SHA-256, 32 bytes, as a version 1 link's is: one
                // of another length is no pin, so no path the app could
                // pin against.
                let wss = match wss {
                    Some(wss) => Some(WssAddress {
                        url: wss.url,
                        pin: URL_SAFE_NO_PAD
                            .decode(wss.pin.trim_end_matches('='))
                            .map_err(|_| PhoneError::protocol("the welcome's pin does not read"))?,
                    }),
                    None => None,
                }
                .filter(|wss| wss.pin.len() == crate::link::PIN_BYTES);
                // Unlike `wss`, nothing waits on it: a pin that does not
                // read leaves no fallback, and the welcome stands.
                let fallback = fallback.and_then(|fallback| {
                    let fallback = *fallback;
                    let pin = URL_SAFE_NO_PAD
                        .decode(fallback.pin.trim_end_matches('='))
                        .ok()
                        .filter(|pin| pin.len() == crate::link::PIN_BYTES)?;
                    Some(WssAddress {
                        url: fallback.url,
                        pin,
                    })
                });
                let welcome = Welcome {
                    device,
                    host_id: host.id,
                    host_name: host.name,
                    relays: crate::records::sanitize_relays(relays),
                    lookup: Lookup::from_wire(&lookup),
                    addrs: crate::records::sanitize_addrs(addrs),
                    wss,
                    fallback,
                };
                let session_cancel = inner.adopt();
                let session = Session::start(
                    inner.clone(),
                    connection,
                    send,
                    recv,
                    session_cancel,
                    reported.clone(),
                );
                // The computer learns this connection's transport key
                // before anything the app sends on it, so a call answered
                // after the welcome means the key is registered.
                if !transport_known {
                    let _ = session.control(&PhoneControl::TransportKey {}).await;
                }
                {
                    // The connection becomes the session's, which waits in
                    // the slot for `next()`: a cancel from here shuts it
                    // down, and a cancel that came first does so now.
                    let mut held = open.lock();
                    if cancel.is_cancelled() {
                        drop(held);
                        session.shutdown();
                        return Err(PhoneError::Cancelled);
                    }
                    *held = Held::Welcome(session, welcome);
                }
                let _ = events.try_send(Ok(Step::Welcomed));
                return Ok(());
            }
            _ => {
                return Err(PhoneError::protocol(
                    "an unexpected message before the welcome",
                ));
            }
        }
        // Keeps `send` alive while the pairing waits.
        let _ = &mut send;
    }
}

/// Connects, opens the stream and sends the signed hello. The connection
/// goes into `open` as it connects, unless the dial was cancelled first, in
/// which case it is closed with 4007 here.
async fn hello(
    inner: &Arc<Inner>,
    daemon: &DaemonAddress,
    claim: Option<PairingClaim>,
    cancel: &Cancel,
    open: &Open,
) -> Result<(Connection, SendStream, RecvStream, Reported), PhoneError> {
    let checked = daemon.check()?;
    let endpoint = inner.endpoint(cancel).await?;
    inner.prepare(&endpoint, &checked).await;
    let connection = endpoint
        .connect(checked.endpoint_addr(), ALPN)
        .await
        .map_err(PhoneError::unreachable)?;
    {
        // `cancel()` sets the end before it looks here, so either it finds
        // the connection or this sees the end.
        let mut slot = open.lock();
        if cancel.is_cancelled() {
            drop(slot);
            connection.close(CloseCode::CANCELLED.var_int(), b"cancelled");
            return Err(PhoneError::Cancelled);
        }
        *slot = Held::Connection(connection.clone());
    }
    let (mut send, recv) = connection
        .open_bi()
        .await
        .map_err(|error| PhoneError::of_connection(&error))?;
    let ekm = keying_material::<EKM_BYTES>(&connection, HELLO_EXPORTER_LABEL)
        .map_err(|_| PhoneError::protocol("no keying material"))?;
    let (public_key, signature) =
        sign_hello(inner.signer.clone(), cancel, hello_message(&ekm)).await?;
    let mut device = river_pilot_relay_protocol::phone::DeviceInfo {
        model: inner.device.model.clone(),
        os: inner.device.os.clone(),
        app_version: inner.device.app_version.clone(),
        reported_ip: None,
    };
    // The address the hello carries is the one the computer has: taken
    // with the receiver the session goes on watching, so any change after
    // it reaches the computer.
    let mut reported = inner.reported.clone();
    device.reported_ip = *reported.borrow_and_update();
    let hello = PhoneControl::Hello {
        public_key: URL_SAFE_NO_PAD.encode(public_key),
        signature: URL_SAFE_NO_PAD.encode(signature),
        device,
        pairing: claim.map(|claim| river_pilot_relay_protocol::phone::PairingClaim {
            code: claim.code,
            name: claim.name,
            platform: inner.device.platform,
        }),
    };
    if cancel.is_cancelled() {
        return Err(PhoneError::Cancelled);
    }
    let frame =
        serde_json::to_vec(&hello).map_err(|error| PhoneError::protocol(error.to_string()))?;
    if write_frame(&mut send, &frame).await.is_err() {
        return Err(PhoneError::of_connection(&connection.closed().await));
    }
    Ok((connection, send, recv, reported))
}

/// The address the phone reports for itself, as a session follows it.
pub(crate) type Reported = tokio::sync::watch::Receiver<Option<ReportedIp>>;

/// Why reading the computer's frames stopped. A connection already closed
/// says so itself, with the computer's code. Otherwise the phone closes it
/// with code 0 and a reason for logs: a frame larger than it takes, or a
/// stream that ended while the connection lived. The computer takes that as
/// a plain end (a pairing that waits stays), and the app, told
/// `Unreachable`, dials again on its backoff.
pub(crate) fn reading_ended(connection: &Connection, error: Option<&FrameError>) -> PhoneError {
    reading_ended_into(connection, error, None, &PhoneError::of_connection)
}

/// [`reading_ended`], saying why in `over` before the connection closes,
/// so every call that finds it closed, not only the next read, says why
/// rather than taking the phone's own close for a cancel. A connection
/// already closed reads as `closed` says: a session's rule
/// ([`crate::session::end_of`]) or a dial's.
pub(crate) fn reading_ended_into(
    connection: &Connection,
    error: Option<&FrameError>,
    over: Option<&parking_lot::Mutex<Option<PhoneError>>>,
    closed: &dyn Fn(&ConnectionError) -> PhoneError,
) -> PhoneError {
    if let Some(reason) = connection.close_reason() {
        return closed(&reason);
    }
    let (why, reason): (PhoneError, &[u8]) = if matches!(error, Some(FrameError::TooLarge { .. })) {
        (
            PhoneError::unreachable("a frame from the computer was larger than this phone takes"),
            b"frame larger than this phone takes",
        )
    } else {
        (
            PhoneError::unreachable("the computer's stream ended"),
            b"the computer's stream ended",
        )
    };
    close_saying(connection, why, reason, over)
}

/// Closes `connection` with code 0 and `reason`, for logs, after putting
/// `why` in `over`; says `why`.
pub(crate) fn close_saying(
    connection: &Connection,
    why: PhoneError,
    reason: &[u8],
    over: Option<&parking_lot::Mutex<Option<PhoneError>>>,
) -> PhoneError {
    if let Some(over) = over {
        over.lock().get_or_insert_with(|| why.clone());
    }
    connection.close(0u32.into(), reason);
    why
}

/// The computer's next control message before the welcome, or why the
/// connection ended.
async fn next_control(
    connection: &Connection,
    recv: &mut RecvStream,
    limit: usize,
) -> Result<DaemonControl, PhoneError> {
    let frame = tokio::select! {
        frame = read_frame(recv, limit) => frame,
        closed = connection.closed() => return Err(PhoneError::of_connection(&closed)),
    };
    match frame {
        Ok(Some(frame)) => serde_json::from_slice(&frame)
            .map_err(|_| PhoneError::protocol("a message before the welcome does not read")),
        Ok(None) => Err(reading_ended(connection, None)),
        Err(error) => Err(reading_ended(connection, Some(&error))),
    }
}
