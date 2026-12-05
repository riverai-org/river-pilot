//! Who may take a place while a connection is not yet welcomed, and how
//! many may wait at once.
//!
//! In order, as a connection arrives:
//!
//! 1. **QUIC handshakes in flight**, sorted before the handshake by what
//!    is known of the peer then: a relayed connection names its endpoint id,
//!    authenticated by the relay, so a paired phone's transport id gets a
//!    share of its own, at most [`PAIRED_HANDSHAKES`] at once per id.
//!    Everyone else shares [`HANDSHAKES`]. One more is refused at once,
//!    never queued.
//! 2. **Direct sources**: a connection that comes straight from an IP
//!    address counts against its source (an IPv4 address, or an IPv6 /64)
//!    from its first packet until it is welcomed: at most
//!    [`SOURCE_HANDSHAKES`] at once, and a source with [`STRIKES`] failures
//!    is refused for [`COOL_OFF`]. A relayed connection is not counted: every
//!    one comes from the relay's address, and the relay limits its own
//!    clients.
//! 3. **Pools**, sorted once the handshake has authenticated the peer's
//!    endpoint id: a transport id a protocol already knows (a paired
//!    phone's) waits in the paired pool, at most [`UNWELCOMED_PER_ID`] at
//!    once per id; everyone else waits in the stranger pool, at most
//!    [`STRANGERS`] at once. So strangers cannot crowd paired phones out.
//!
//! Every place here is held by a guard, given back when the connection is
//! welcomed or ends, whichever comes first.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};

use iroh::EndpointId;
use parking_lot::Mutex;
use tokio::time::Instant;

/// QUIC handshakes in flight at once, across every source and relay. The
/// next is refused at once, not queued; the phone retries on its backoff.
///
/// Confirmed by the maintainer, 2026-11-28: connections still in their
/// handshake cannot flood the daemon.
pub const HANDSHAKES: usize = 16;

/// Handshakes in flight at once from one paired phone's transport id, over
/// a relay, outside [`HANDSHAKES`], so strangers holding every shared place
/// cannot keep paired phones out. A fifth is refused at once; the phone
/// retries on its backoff. (With relays configured, a direct connection
/// that finds no place is also dropped unanswered rather than refused, so
/// the relayed copy of the same dial can still take one of these:
/// `endpoint::admit`.)
///
/// Confirmed by the maintainer, 2026-11-30: a stolen transport key alone
/// holds at most this many handshakes, as it holds at most
/// [`UNWELCOMED_PER_ID`] places after them.
pub const PAIRED_HANDSHAKES: usize = 4;

/// Connections from one direct source (an IPv4 address, or an IPv6 /64)
/// not yet welcomed at once. Another from that source is refused at once.
/// Relayed connections are not counted.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24), and confirmed by the maintainer for direct sources only,
/// 2026-11-28: one source cannot take every handshake place.
pub const SOURCE_HANDSHAKES: usize = 4;

/// Failures from one direct source before it is turned away for
/// [`COOL_OFF`]: a handshake that fails, or a connection that ends, or is
/// refused, before its welcome.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24), and confirmed by the maintainer for direct sources only,
/// 2026-11-28: a source whose attempts keep failing is turned away before
/// admission.
pub const STRIKES: u32 = 8;

/// How long a direct source with [`STRIKES`] failures is refused.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24), and confirmed by the maintainer for direct sources only,
/// 2026-11-28: a source whose attempts keep failing waits before it may try
/// again.
pub const COOL_OFF: Duration = Duration::from_secs(60);

/// The direct sources the strike table holds; when it is full, a new
/// source's first failure drops the oldest entry.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24), as part of the per-source rule confirmed by the
/// maintainer for direct sources, 2026-11-28: a flood of sources cannot
/// grow the strike table without end.
pub const STRIKE_TABLE: usize = 1024;

/// Connections from strangers (any transport id no protocol knows) that
/// have finished their handshake but are not yet welcomed, at once. The
/// next is closed with [`crate::CloseCode::RETRY`]; paired phones wait in
/// their own pool and are not affected.
///
/// Confirmed by the maintainer, 2026-11-28: today's value, now counted
/// per QUIC connection.
pub const STRANGERS: usize = 16;

/// Connections not yet welcomed from one known transport id (a paired
/// phone's), at once. A fifth is closed with [`crate::CloseCode::RETRY`].
///
/// Confirmed by the maintainer, 2026-11-28: a stolen transport key alone
/// holds at most this many places, and no access.
pub const UNWELCOMED_PER_ID: usize = 4;

/// Where a connection comes from, for the per-source rule: an IPv4
/// address, or an IPv6 /64, which one machine can rotate addresses within.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Source {
    V4(Ipv4Addr),
    V6([u16; 4]),
}

impl Source {
    pub fn of(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Self::V4(v4),
                None => {
                    let segments = v6.segments();
                    Self::V6([segments[0], segments[1], segments[2], segments[3]])
                }
            },
        }
    }
}

/// Failures, and connections not yet welcomed, by direct source.
#[derive(Default)]
pub(crate) struct Sources {
    strikes: HashMap<Source, (u32, Instant)>,
    waiting: HashMap<Source, usize>,
}

impl Sources {
    /// Whether `source` may start another connection now; counts it if so.
    fn admit(&mut self, source: Source) -> bool {
        match self.strikes.get(&source) {
            Some((count, at)) if *count >= STRIKES && at.elapsed() < COOL_OFF => return false,
            Some((_, at)) if at.elapsed() >= COOL_OFF => {
                self.strikes.remove(&source);
            }
            _ => {}
        }
        let waiting = self.waiting.entry(source).or_default();
        if *waiting >= SOURCE_HANDSHAKES {
            return false;
        }
        *waiting += 1;
        true
    }

    /// Whether `source` could start another connection now, counting
    /// nothing.
    fn has_room(&self, source: Source) -> bool {
        let cooling = self
            .strikes
            .get(&source)
            .is_some_and(|(count, at)| *count >= STRIKES && at.elapsed() < COOL_OFF);
        !cooling && self.waiting.get(&source).copied().unwrap_or(0) < SOURCE_HANDSHAKES
    }

    fn done(&mut self, source: Source) {
        if let Some(count) = self.waiting.get_mut(&source) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.waiting.remove(&source);
            }
        }
    }

    fn strike(&mut self, source: Source) {
        if self.strikes.len() >= STRIKE_TABLE && !self.strikes.contains_key(&source) {
            let oldest = self
                .strikes
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(source, _)| *source);
            if let Some(oldest) = oldest {
                self.strikes.remove(&oldest);
            }
        }
        let entry = self.strikes.entry(source).or_insert((0, Instant::now()));
        entry.0 += 1;
        entry.1 = Instant::now();
    }

    #[cfg(test)]
    pub(crate) fn strikes(&self, source: Source) -> u32 {
        self.strikes.get(&source).map_or(0, |(count, _)| *count)
    }

    #[cfg(test)]
    pub(crate) fn waiting(&self, source: Source) -> usize {
        self.waiting.get(&source).copied().unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn waiting_anywhere(&self) -> usize {
        self.waiting.values().sum()
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> usize {
        self.strikes.len()
    }
}

/// A direct source's place, held from the connection's first packet until
/// its welcome. Dropped without [`SourcePlace::welcomed`], it counts as a
/// failure.
pub(crate) struct SourcePlace {
    sources: Arc<Mutex<Sources>>,
    source: Source,
    failed: bool,
}

impl SourcePlace {
    /// Takes a place for `source`, if the per-source rule allows one.
    pub(crate) fn take(sources: &Arc<Mutex<Sources>>, source: Source) -> Option<Self> {
        sources.lock().admit(source).then(|| Self {
            sources: sources.clone(),
            source,
            failed: true,
        })
    }

    /// Whether [`SourcePlace::take`] would find a place for `source` now.
    /// Takes nothing.
    pub(crate) fn room(sources: &Arc<Mutex<Sources>>, source: Source) -> bool {
        sources.lock().has_room(source)
    }

    /// Gives the place back with no failure counted: the connection was
    /// welcomed.
    pub(crate) fn welcomed(mut self) {
        self.failed = false;
    }

    /// Gives the place back with no failure counted: the connection was
    /// turned away for want of room, not for anything it did.
    pub(crate) fn no_room(mut self) {
        self.failed = false;
    }

    /// Keeps the place, but its connection's hello passed: however the
    /// connection ends now (refused, replaced, dropped), it is no failure of
    /// its source.
    pub(crate) fn passed(&mut self) {
        self.failed = false;
    }
}

impl Drop for SourcePlace {
    fn drop(&mut self) {
        let mut sources = self.sources.lock();
        sources.done(self.source);
        if self.failed {
            sources.strike(self.source);
        }
    }
}

/// Handshakes in flight from paired phones' transport ids, by id.
#[derive(Default)]
pub(crate) struct PairedHandshakes {
    by_id: HashMap<EndpointId, usize>,
}

impl PairedHandshakes {
    #[cfg(test)]
    pub(crate) fn of(&self, id: &EndpointId) -> usize {
        self.by_id.get(id).copied().unwrap_or(0)
    }
}

/// A paired phone's handshake place, given back when dropped.
pub(crate) struct PairedHandshake {
    places: Arc<Mutex<PairedHandshakes>>,
    id: EndpointId,
}

impl PairedHandshake {
    /// Takes a handshake place for `id`, if it holds fewer than
    /// [`PAIRED_HANDSHAKES`].
    pub(crate) fn take(places: &Arc<Mutex<PairedHandshakes>>, id: EndpointId) -> Option<Self> {
        let mut guard = places.lock();
        let held = guard.by_id.entry(id).or_default();
        if *held >= PAIRED_HANDSHAKES {
            return None;
        }
        *held += 1;
        drop(guard);
        Some(Self {
            places: places.clone(),
            id,
        })
    }
}

impl Drop for PairedHandshake {
    fn drop(&mut self) {
        let mut places = self.places.lock();
        if let Some(held) = places.by_id.get_mut(&self.id) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                places.by_id.remove(&self.id);
            }
        }
    }
}

/// Which pool a connection waits for its welcome in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pool {
    /// A transport id a protocol knows: a paired phone's.
    Paired,
    /// Anyone else.
    Stranger,
}

/// Connections waiting for their welcome, by pool.
#[derive(Default)]
pub(crate) struct Pools {
    paired: HashMap<EndpointId, usize>,
    strangers: usize,
}

impl Pools {
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.paired.values().sum(), self.strangers)
    }
}

/// A place in a pool, given back when dropped.
pub(crate) struct PoolPlace {
    pools: Arc<Mutex<Pools>>,
    pool: Pool,
    id: EndpointId,
}

impl PoolPlace {
    /// Takes a place for `id` in `pool`, if the pool has room.
    pub(crate) fn take(pools: &Arc<Mutex<Pools>>, pool: Pool, id: EndpointId) -> Option<Self> {
        let mut guard = pools.lock();
        match pool {
            Pool::Paired => {
                let waiting = guard.paired.entry(id).or_default();
                if *waiting >= UNWELCOMED_PER_ID {
                    return None;
                }
                *waiting += 1;
            }
            Pool::Stranger => {
                if guard.strangers >= STRANGERS {
                    return None;
                }
                guard.strangers += 1;
            }
        }
        drop(guard);
        Some(Self {
            pools: pools.clone(),
            pool,
            id,
        })
    }

    pub(crate) fn pool(&self) -> Pool {
        self.pool
    }
}

impl Drop for PoolPlace {
    fn drop(&mut self) {
        let mut pools = self.pools.lock();
        match self.pool {
            Pool::Paired => {
                if let Some(count) = pools.paired.get_mut(&self.id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        pools.paired.remove(&self.id);
                    }
                }
            }
            Pool::Stranger => pools.strangers = pools.strangers.saturating_sub(1),
        }
    }
}
