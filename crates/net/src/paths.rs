//! Which network path a connection takes, and how much it carried on each.
//!
//! A connection can run on several paths at once (a relay, and a direct
//! address once hole punching gets through) and moves between them. The
//! endpoint follows iroh's path events for every connection, so the path in
//! use is always known, without polling, and writes one line per connection
//! when it ends: the paths it used, by kind, and the bytes each kind
//! carried.

use std::{collections::HashMap, hash::Hash, net::SocketAddr};

use futures_util::StreamExt;
use iroh::{
    RelayUrl, TransportAddr,
    endpoint::{Connection, PathEvent, PathEventStream, PathId, WeakConnectionHandle},
};
use tokio::sync::watch;

/// The path a connection is using.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathKind {
    /// Straight to and from this address, as this side sees it.
    Direct(SocketAddr),
    /// Through this relay.
    Relay(RelayUrl),
}

impl PathKind {
    fn of(address: &TransportAddr) -> Option<Self> {
        match address {
            TransportAddr::Ip(address) => Some(Self::Direct(*address)),
            TransportAddr::Relay(url) => Some(Self::Relay(url.clone())),
            _ => None,
        }
    }

    pub fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_))
    }
}

/// The path `connection` uses now: the one selected for its data, or, before
/// iroh has selected one, the first path it opened.
pub fn current(connection: &Connection) -> Option<PathKind> {
    let paths = connection.paths();
    let selected = paths
        .iter()
        .find(|path| path.is_selected())
        .or_else(|| paths.iter().next());
    selected.and_then(|path| PathKind::of(path.remote_addr()))
}

/// What one connection carried, by kind of path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub direct_paths: u32,
    pub relay_paths: u32,
    pub direct_sent: u64,
    pub direct_received: u64,
    pub relay_sent: u64,
    pub relay_received: u64,
    /// Path events missed because they came faster than they were read;
    /// the byte counts then leave out the paths whose close was missed.
    pub missed: u64,
}

/// Follows `events` until the connection ends, keeping `path` on the path
/// in use, and returns what each kind of path carried.
///
/// `events` must be subscribed before `path` was first read, so no change
/// between the two is missed. After events were missed, the path in use is
/// read again from `connection`, if it is still open.
pub async fn follow(
    mut events: PathEventStream,
    connection: WeakConnectionHandle,
    path: watch::Sender<Option<PathKind>>,
) -> Usage {
    let set = |now: Option<PathKind>| {
        path.send_if_modified(|current| {
            let changed = *current != now && now.is_some();
            if changed {
                current.clone_from(&now);
            }
            changed
        });
    };
    let mut tracker: Tracker<PathId> = Tracker::default();
    while let Some(event) = events.next().await {
        match event {
            PathEvent::Opened {
                id, remote_addr, ..
            } => {
                if let Some(kind) = PathKind::of(&remote_addr) {
                    tracker.opened(id, kind.is_direct());
                }
            }
            PathEvent::Closed {
                id,
                remote_addr,
                last_stats,
                ..
            } => {
                if let Some(kind) = PathKind::of(&remote_addr) {
                    tracker.closed(
                        id,
                        kind.is_direct(),
                        last_stats.udp_tx.bytes,
                        last_stats.udp_rx.bytes,
                    );
                }
            }
            PathEvent::Selected { remote_addr, .. } => set(PathKind::of(&remote_addr)),
            PathEvent::Lagged { missed, .. } => {
                let live = connection.upgrade().map(|connection| {
                    set(current(&connection));
                    connection
                        .paths()
                        .iter()
                        .filter_map(|path| {
                            PathKind::of(path.remote_addr())
                                .map(|kind| (path.id(), kind.is_direct()))
                        })
                        .collect::<Vec<_>>()
                });
                tracker.lagged(missed, live);
            }
            _ => {}
        }
    }
    tracker.finish()
}

/// Tracks only the currently open paths of a connection so memory stays
/// bounded to live paths across long-lived sessions with path churn.
struct Tracker<K> {
    active: HashMap<K, bool>,
    usage: Usage,
}

impl<K> Default for Tracker<K> {
    fn default() -> Self {
        Self {
            active: HashMap::new(),
            usage: Usage::default(),
        }
    }
}

impl<K: Eq + Hash> Tracker<K> {
    fn count(&mut self, direct: bool) {
        if direct {
            self.usage.direct_paths = self.usage.direct_paths.saturating_add(1);
        } else {
            self.usage.relay_paths = self.usage.relay_paths.saturating_add(1);
        }
    }

    fn opened(&mut self, id: K, direct: bool) {
        self.active.insert(id, direct);
    }

    fn closed(&mut self, id: K, direct: bool, sent: u64, received: u64) {
        self.active.remove(&id);
        self.count(direct);
        if direct {
            self.usage.direct_sent += sent;
            self.usage.direct_received += received;
        } else {
            self.usage.relay_sent += sent;
            self.usage.relay_received += received;
        }
    }

    fn lagged(&mut self, missed: u64, live: Option<Vec<(K, bool)>>) {
        self.usage.missed += missed;
        let Some(live) = live else {
            return;
        };
        let live: HashMap<K, bool> = live.into_iter().collect();
        let mut departed_direct = 0u32;
        let mut departed_relay = 0u32;
        self.active.retain(|id, direct| {
            if live.contains_key(id) {
                true
            } else {
                if *direct {
                    departed_direct = departed_direct.saturating_add(1);
                } else {
                    departed_relay = departed_relay.saturating_add(1);
                }
                false
            }
        });
        self.usage.direct_paths = self.usage.direct_paths.saturating_add(departed_direct);
        self.usage.relay_paths = self.usage.relay_paths.saturating_add(departed_relay);
        for (id, direct) in live {
            self.active.entry(id).or_insert(direct);
        }
    }

    fn finish(mut self) -> Usage {
        for direct in self.active.into_values() {
            if direct {
                self.usage.direct_paths = self.usage.direct_paths.saturating_add(1);
            } else {
                self.usage.relay_paths = self.usage.relay_paths.saturating_add(1);
            }
        }
        self.usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_paths_are_pruned_and_still_counted() {
        let mut tracker = Tracker::default();
        for id in 0..1_000u32 {
            let direct = id % 2 == 0;
            tracker.opened(id, direct);
            assert_eq!(tracker.active.len(), 1);
            tracker.closed(id, direct, 10, 20);
            assert!(
                tracker.active.is_empty(),
                "closed path {id} stayed in active"
            );
        }
        // A path opened before subscription shows up only when it closes.
        tracker.closed(9_999, true, 5, 7);
        assert!(tracker.active.is_empty());
        // A path still open when the stream ends is counted at finish.
        tracker.opened(10_000, false);
        assert_eq!(tracker.active.len(), 1);
        let usage = tracker.finish();
        assert_eq!(usage.direct_paths, 501);
        assert_eq!(usage.relay_paths, 501);
        assert_eq!(usage.direct_sent, 500 * 10 + 5);
        assert_eq!(usage.direct_received, 500 * 20 + 7);
        assert_eq!(usage.relay_sent, 500 * 10);
        assert_eq!(usage.relay_received, 500 * 20);
    }

    #[test]
    fn lagged_prunes_departed_paths_and_keeps_live_ones() {
        let mut tracker = Tracker::default();
        tracker.opened(1u32, true);
        tracker.opened(2u32, false);
        tracker.opened(3u32, true);
        // Paths 1 and 2 closed during lag; path 4 opened during lag; path 3 stayed live.
        tracker.lagged(5, Some(vec![(3, true), (4, false)]));
        assert_eq!(tracker.active.len(), 2);
        assert!(tracker.active.contains_key(&3));
        assert!(tracker.active.contains_key(&4));
        assert_eq!(tracker.usage.missed, 5);
        assert_eq!(tracker.usage.direct_paths, 1);
        assert_eq!(tracker.usage.relay_paths, 1);
        // Closing path 3 later counts it once and leaves only path 4.
        tracker.closed(3, true, 100, 200);
        assert_eq!(tracker.active.len(), 1);
        let usage = tracker.finish();
        assert_eq!(usage.direct_paths, 2);
        assert_eq!(usage.relay_paths, 2);
        assert_eq!(usage.direct_sent, 100);
        assert_eq!(usage.direct_received, 200);
    }
}
