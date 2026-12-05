use anyhow::Result;
use river_pilot_harness::disk::{Level, Space};

use crate::low_disk::{NOTICE, check};

const GIB: u64 = 1 << 30;

fn space(free: u64) -> Result<Space> {
    Ok(Space {
        free,
        total: 1000 * GIB,
    })
}

fn notices(core: &crate::app::Core) -> Vec<crate::errors::Notice> {
    core.state.notices.lock().clone()
}

#[tokio::test]
async fn a_low_disk_shows_one_card_that_follows_the_level_and_goes_once_space_recovers()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;

    let level = check(&core, space(100 * GIB), Level::Plenty);
    assert_eq!(level, Level::Plenty);
    assert!(notices(&core).is_empty());

    let level = check(&core, space(20 * GIB), level);
    assert_eq!(level, Level::Low);
    let low = notices(&core);
    assert_eq!(low.len(), 1, "{low:?}");
    assert_eq!(low[0].title, NOTICE);
    assert!(low[0].text.contains("20.0 GiB free"), "{}", low[0].text);

    let level = check(&core, space(19 * GIB), level);
    assert_eq!(
        notices(&core),
        low,
        "a check at the same level shows the card it showed"
    );

    let level = check(&core, Err(anyhow::anyhow!("statvfs failed")), level);
    assert_eq!(level, Level::Low, "a failed reading keeps the last level");
    assert_eq!(notices(&core), low);

    let level = check(&core, space(GIB), level);
    assert_eq!(level, Level::Floor);
    let floor = notices(&core);
    assert_eq!(floor.len(), 1, "{floor:?}");
    assert!(
        floor[0]
            .text
            .contains("1.0 GiB free, under River Pilot's floor"),
        "{}",
        floor[0].text
    );

    let level = check(&core, space(200 * GIB), level);
    assert_eq!(level, Level::Plenty);
    assert!(
        notices(&core).is_empty(),
        "the card goes once space recovers"
    );
    Ok(())
}
