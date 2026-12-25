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

#[tokio::test]
async fn free_space_jitter_near_low_threshold_does_not_flap_or_reprompt_after_dismiss() -> Result<()>
{
    let (_root, core) = crate::session_tests::core()?;

    let level = check(&core, space(29 * GIB), Level::Plenty);
    assert_eq!(level, Level::Low);
    let shown = notices(&core);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let first_id = shown[0].id.clone();

    // Hovering just above the 30 GiB low mark stays Low until the +10%
    // recovery band (33 GiB) is cleared, keeping the exact same card.
    let level = check(&core, space(30 * GIB), level);
    assert_eq!(level, Level::Low);
    assert_eq!(notices(&core), shown);

    let level = check(&core, space(33 * GIB - 1), level);
    assert_eq!(level, Level::Low);
    assert_eq!(notices(&core), shown);

    let level = check(&core, space(29 * GIB), level);
    assert_eq!(level, Level::Low);
    assert_eq!(notices(&core), shown);

    // Dismissing the card stays dismissed across jitter inside the band.
    crate::errors::dismiss(&core, &first_id)?;
    assert!(notices(&core).is_empty());

    let level = check(&core, space(31 * GIB), level);
    assert_eq!(level, Level::Low);
    assert!(notices(&core).is_empty());

    let level = check(&core, space(29 * GIB), level);
    assert_eq!(level, Level::Low);
    assert!(
        notices(&core).is_empty(),
        "jitter near the low mark must not re-prompt a dismissed card"
    );

    // Once free space clears the recovery threshold, state resets to Plenty
    // so a later real drop below low alerts again.
    let level = check(&core, space(33 * GIB), level);
    assert_eq!(level, Level::Plenty);
    assert!(notices(&core).is_empty());

    let level = check(&core, space(29 * GIB), level);
    assert_eq!(level, Level::Low);
    let reopened = notices(&core);
    assert_eq!(reopened.len(), 1, "{reopened:?}");
    assert_ne!(reopened[0].id, first_id);
    Ok(())
}

#[tokio::test]
async fn free_space_jitter_near_floor_threshold_does_not_flap_and_deescalation_respects_dismiss()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;

    let level = check(&core, space(4 * GIB), Level::Plenty);
    assert_eq!(level, Level::Floor);
    let floor_card = notices(&core);
    assert_eq!(floor_card.len(), 1, "{floor_card:?}");

    // Hovering just above the 5 GiB floor stays Floor until the +10% recovery
    // band (5.5 GiB) is cleared, keeping the same card.
    let level = check(&core, space(5 * GIB), level);
    assert_eq!(level, Level::Floor);
    assert_eq!(notices(&core), floor_card);

    let level = check(&core, space(5 * GIB + GIB / 2 - 1), level);
    assert_eq!(level, Level::Floor);
    assert_eq!(notices(&core), floor_card);

    // Clearing the floor recovery band while the card is still visible updates
    // its wording from Floor to Low.
    let level = check(&core, space(6 * GIB), level);
    assert_eq!(level, Level::Low);
    let low_card = notices(&core);
    assert_eq!(low_card.len(), 1, "{low_card:?}");
    assert!(
        low_card[0]
            .text
            .contains("6.0 GiB free. Under 5.0 GiB River Pilot stops saving"),
        "{}",
        low_card[0].text
    );

    // Dismissing the Low card still alerts if space escalates to Floor.
    crate::errors::dismiss(&core, &low_card[0].id)?;
    assert!(notices(&core).is_empty());

    let level = check(&core, space(4 * GIB), level);
    assert_eq!(level, Level::Floor);
    let escalated = notices(&core);
    assert_eq!(escalated.len(), 1, "{escalated:?}");
    assert!(
        escalated[0]
            .text
            .contains("4.0 GiB free, under River Pilot's floor"),
        "{}",
        escalated[0].text
    );

    // Dismissing the Floor card stays dismissed across floor jitter AND when
    // de-escalating from Floor to Low.
    crate::errors::dismiss(&core, &escalated[0].id)?;
    assert!(notices(&core).is_empty());

    let level = check(&core, space(5 * GIB + GIB / 4), level);
    assert_eq!(level, Level::Floor);
    assert!(notices(&core).is_empty());

    let level = check(&core, space(10 * GIB), level);
    assert_eq!(level, Level::Low);
    assert!(
        notices(&core).is_empty(),
        "de-escalating from Floor to Low must not re-show a dismissed card"
    );

    // Dropping back below the floor after de-escalating alerts again.
    let level = check(&core, space(4 * GIB), level);
    assert_eq!(level, Level::Floor);
    assert_eq!(notices(&core).len(), 1);

    // Direct recovery from Floor to Plenty clears the card once over 33 GiB.
    let level = check(&core, space(33 * GIB), level);
    assert_eq!(level, Level::Plenty);
    assert!(notices(&core).is_empty());
    Ok(())
}

#[tokio::test]
async fn small_disk_scales_recovery_hysteresis_with_its_thresholds() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let small = |free: u64| {
        Ok(Space {
            free,
            total: 100 * GIB,
        })
    };

    // 100 GiB disk: low = 10 GiB (clears at 11 GiB), floor = 1 GiB (clears at 1.1 GiB).
    let level = check(&core, small(9 * GIB), Level::Plenty);
    assert_eq!(level, Level::Low);
    let shown = notices(&core);
    assert_eq!(shown.len(), 1, "{shown:?}");

    let level = check(&core, small(10 * GIB + GIB / 2), level);
    assert_eq!(level, Level::Low);
    assert_eq!(notices(&core), shown);

    let level = check(&core, small(11 * GIB), level);
    assert_eq!(level, Level::Plenty);
    assert!(notices(&core).is_empty());

    // A degenerate zero-total reading must not get stuck in Low.
    let level = check(&core, Ok(Space { free: 0, total: 0 }), Level::Low);
    assert_eq!(level, Level::Plenty);
    Ok(())
}
