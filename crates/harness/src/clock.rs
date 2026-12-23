//! The clock retry waits run on.
//!
//! Real time, except in a desktop scenario's build (feature `desktop-test`,
//! with `RIVER_PILOT_TEST_MODE=1`) that sets `RIVER_PILOT_TEST_CLOCK_SCALE`:
//! there each real second counts as that many, up to 1,000, so a scenario can
//! live through a twenty-minute outage in seconds.
//! Waits run on `tokio::time`, so unit tests that pause it stay exact.

use std::{sync::OnceLock, time::Duration};

use tokio::time::Instant;

fn scale() -> Option<(Instant, f64)> {
    static SCALE: OnceLock<Option<(Instant, f64)>> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let set = |name| std::env::var(name).ok();
        let scale = set("RIVER_PILOT_TEST_CLOCK_SCALE")?.parse::<f64>().ok()?;
        (cfg!(feature = "desktop-test")
            && set("RIVER_PILOT_TEST_MODE").as_deref() == Some("1")
            && (1.0..=1000.0).contains(&scale))
        .then(|| (Instant::now(), scale))
    })
}

pub(crate) fn now() -> Instant {
    let now = Instant::now();
    match scale() {
        Some((origin, scale)) => origin + now.saturating_duration_since(origin).mul_f64(scale),
        None => now,
    }
}

pub(crate) async fn sleep(wait: Duration) {
    tokio::time::sleep(scale().map_or(wait, |(_, scale)| wait.div_f64(scale))).await;
}
