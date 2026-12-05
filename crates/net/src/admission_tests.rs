use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
};

use iroh::SecretKey;
use parking_lot::Mutex;

use crate::admission::{
    COOL_OFF, Pool, PoolPlace, Pools, SOURCE_HANDSHAKES, STRANGERS, STRIKE_TABLE, STRIKES, Source,
    SourcePlace, Sources, UNWELCOMED_PER_ID,
};

fn v4(last: u8) -> Source {
    Source::of(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)))
}

#[test]
fn a_source_is_an_ipv4_address_or_an_ipv6_slash_64() {
    let mapped: Ipv6Addr = "::ffff:192.0.2.7".parse().unwrap();
    assert_eq!(Source::of(IpAddr::V6(mapped)), v4(7));
    let a: Ipv6Addr = "2001:db8:1:2::1".parse().unwrap();
    let b: Ipv6Addr = "2001:db8:1:2:ffff::9".parse().unwrap();
    let c: Ipv6Addr = "2001:db8:1:3::1".parse().unwrap();
    assert_eq!(Source::of(IpAddr::V6(a)), Source::of(IpAddr::V6(b)));
    assert_ne!(Source::of(IpAddr::V6(a)), Source::of(IpAddr::V6(c)));
    assert_ne!(v4(1), v4(2));
}

#[tokio::test(start_paused = true)]
async fn one_source_holds_at_most_four_places_at_once() {
    let sources = Arc::new(Mutex::new(Sources::default()));
    let places: Vec<SourcePlace> = (0..SOURCE_HANDSHAKES)
        .map(|_| SourcePlace::take(&sources, v4(1)).expect("a place"))
        .collect();
    assert!(
        SourcePlace::take(&sources, v4(1)).is_none(),
        "a fifth at once is refused"
    );
    assert!(
        SourcePlace::take(&sources, v4(2)).is_some(),
        "another source is not affected"
    );
    let mut places = places.into_iter();
    places.next().unwrap().welcomed();
    assert_eq!(sources.lock().strikes(v4(1)), 0, "a welcome is no failure");
    let again = SourcePlace::take(&sources, v4(1)).expect("a place given back is free");
    again.no_room();
    assert_eq!(sources.lock().strikes(v4(1)), 0, "no room is no failure");
    drop(places);
    assert_eq!(sources.lock().waiting(v4(1)), 0);
    assert_eq!(
        sources.lock().strikes(v4(1)),
        3,
        "a place dropped unwelcomed is a failure"
    );
}

#[tokio::test(start_paused = true)]
async fn eight_failures_send_a_source_away_for_sixty_seconds() {
    let sources = Arc::new(Mutex::new(Sources::default()));
    for _ in 0..STRIKES {
        drop(SourcePlace::take(&sources, v4(1)).expect("a place before the strikes"));
    }
    assert_eq!(sources.lock().waiting(v4(1)), 0);
    assert!(
        SourcePlace::take(&sources, v4(1)).is_none(),
        "turned away with nothing waiting"
    );
    assert!(SourcePlace::take(&sources, v4(2)).is_some());
    tokio::time::advance(COOL_OFF - std::time::Duration::from_secs(1)).await;
    assert!(SourcePlace::take(&sources, v4(1)).is_none(), "still away");
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    let place = SourcePlace::take(&sources, v4(1)).expect("back after the cool-off");
    assert_eq!(
        sources.lock().strikes(v4(1)),
        0,
        "its strikes are forgotten"
    );
    place.welcomed();
}

#[tokio::test(start_paused = true)]
async fn the_strike_table_drops_its_oldest_source_when_full() {
    let sources = Arc::new(Mutex::new(Sources::default()));
    let source = |n: usize| Source::of(IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n as u32)));
    for n in 0..=STRIKE_TABLE {
        drop(SourcePlace::take(&sources, source(n)).unwrap());
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
    }
    let guard = sources.lock();
    assert_eq!(guard.tracked(), STRIKE_TABLE);
    assert_eq!(guard.strikes(source(0)), 0, "the oldest went first");
    assert_eq!(guard.strikes(source(STRIKE_TABLE)), 1);
}

#[test]
fn a_paired_id_waits_in_its_own_pool_four_at_a_time() {
    let pools = Arc::new(Mutex::new(Pools::default()));
    let phone = SecretKey::generate().public();
    let other = SecretKey::generate().public();
    let held: Vec<PoolPlace> = (0..UNWELCOMED_PER_ID)
        .map(|_| PoolPlace::take(&pools, Pool::Paired, phone).expect("a place"))
        .collect();
    assert!(
        PoolPlace::take(&pools, Pool::Paired, phone).is_none(),
        "a fifth from one id is refused"
    );
    let other_place =
        PoolPlace::take(&pools, Pool::Paired, other).expect("other ids are not affected");
    assert_eq!(pools.lock().counts(), (UNWELCOMED_PER_ID + 1, 0));
    drop(held);
    drop(other_place);
    assert_eq!(pools.lock().counts(), (0, 0));
    assert!(PoolPlace::take(&pools, Pool::Paired, phone).is_some());
}

#[test]
fn strangers_share_sixteen_places_and_never_take_a_paired_one() {
    let pools = Arc::new(Mutex::new(Pools::default()));
    let strangers: Vec<PoolPlace> = (0..STRANGERS)
        .map(|_| {
            PoolPlace::take(&pools, Pool::Stranger, SecretKey::generate().public())
                .expect("a place")
        })
        .collect();
    assert!(
        PoolPlace::take(&pools, Pool::Stranger, SecretKey::generate().public()).is_none(),
        "the seventeenth stranger is refused"
    );
    let phone = PoolPlace::take(&pools, Pool::Paired, SecretKey::generate().public())
        .expect("a paired phone still gets in");
    assert_eq!(phone.pool(), Pool::Paired);
    drop(strangers);
    assert_eq!(pools.lock().counts(), (1, 0));
}
