use std::time::Duration;

use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_net::close::token::{DENIED, EXPIRED, LEAKED, REVOKED, UNKNOWN, USED};
use river_pilot_relay_protocol::{direct::Platform, phone::DeviceInfo};

use crate::{
    phone_approval::{AllowError, AttemptInfo, Claimed, Decision, Transports, revoke},
    phone_pairing::{OfferState, Offers, PairedPhone, Refusal},
    phone_pairing_tests::Phone,
    store::Store,
};

fn store() -> Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    Ok((root, store))
}

fn attempt(phone: &Phone, digits: &str, transport: &str) -> AttemptInfo {
    AttemptInfo {
        device: phone.id(),
        public_key: phone.public_key().to_vec(),
        name: "Ada's\u{202E} iPhone".into(),
        platform: Platform::Ios,
        info: DeviceInfo {
            model: "iPhone 17 Pro".into(),
            os: "iOS 27.1".into(),
            app_version: "1.4".into(),
            reported_ip: None,
        },
        digits: digits.into(),
        transport: transport.into(),
    }
}

fn waiting(claimed: Claimed) -> (String, tokio::sync::oneshot::Receiver<Decision>) {
    match claimed {
        Claimed::Waiting { attempt, decision } => (attempt, decision),
        Claimed::Paired(phone) => panic!("expected to wait, but {} was welcomed", phone.id),
    }
}

fn refused(decision: &mut tokio::sync::oneshot::Receiver<Decision>) -> Refusal {
    match decision.try_recv() {
        Ok(Decision::Refused(refusal)) => refusal,
        Ok(Decision::Allowed(phone)) => panic!("expected a refusal, but {} was allowed", phone.id),
        Err(error) => panic!("expected a refusal, but {error:?}"),
    }
}

fn token(refusal: &Refusal) -> (u16, &str) {
    (refusal.code, refusal.reason.as_str())
}

#[test]
fn a_presented_code_waits_for_the_allow_that_names_its_attempt() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let transports = Transports::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    let (attempt_id, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "418207", "t1"))
            .unwrap(),
    );
    assert!(decision.try_recv().is_err(), "nothing decided yet");
    match offers.state(&offer.id) {
        OfferState::AwaitingApproval {
            attempt,
            name,
            digits,
            model,
            remaining,
            ..
        } => {
            assert_eq!(attempt, attempt_id);
            assert_eq!(name, "Ada's iPhone", "the bidi override is gone");
            assert_eq!(digits, "418207");
            assert_eq!(model, "iPhone 17 Pro");
            assert!((590..=600).contains(&remaining), "{remaining}");
        }
        other => panic!("expected awaiting approval, got {other:?}"),
    }
    assert!(
        store.paired_phone(&phone.id())?.is_none(),
        "not paired before Allow"
    );
    assert!(
        offers.take(&URL_SAFE_NO_PAD.decode(&offer.code)?).is_none(),
        "the wss path cannot spend a code that waits"
    );

    let paired = offers.allow(&store, &transports, &attempt_id).unwrap();
    match decision.try_recv() {
        Ok(Decision::Allowed(phone)) => assert_eq!(*phone, paired),
        other => panic!("expected the allow, got {other:?}"),
    }
    let row = store.paired_phone(&phone.id())?.expect("paired");
    assert_eq!(row.transport_id.as_deref(), Some("t1"));
    assert!(row.pairing.is_some(), "each Iroh pairing gets its own id");
    assert_eq!(row.generation(), row.pairing.as_deref().unwrap());
    assert_eq!(row.model.as_deref(), Some("iPhone 17 Pro"));
    assert_eq!(row.os.as_deref(), Some("iOS 27.1"));
    assert_eq!(row.app_version.as_deref(), Some("1.4"));
    assert!(row.last_active_at.is_some());
    assert!(transports.knows("t1"));
    assert!(matches!(offers.state(&offer.id), OfferState::Paired { .. }));
    assert!(
        matches!(
            offers.allow(&store, &transports, &attempt_id),
            Err(AllowError::Stale)
        ),
        "a second Allow does nothing"
    );
    Ok(())
}

#[test]
fn the_allowed_phone_is_welcomed_again_with_its_code_and_any_other_is_told_used() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let transports = Transports::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    let (attempt_id, _decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    offers.allow(&store, &transports, &attempt_id).unwrap();
    // The welcome was lost: the phone presents its code again.
    match offers
        .claim(&store, &offer.code, attempt(&phone, "222222", "t2"))
        .unwrap()
    {
        Claimed::Paired(row) => assert_eq!(row.id, phone.id()),
        Claimed::Waiting { .. } => panic!("an allowed code does not wait again"),
    }
    let other = Phone::new()?;
    let refusal = offers
        .claim(&store, &offer.code, attempt(&other, "333333", "t3"))
        .unwrap_err();
    assert_eq!(token(&refusal), (4002, USED));
    // Nor does a phone paired in its own right get in on this code.
    let own_offer = offers.open()?;
    let (own_attempt, _own_decision) = waiting(
        offers
            .claim(&store, &own_offer.code, attempt(&other, "444444", "t4"))
            .unwrap(),
    );
    offers.allow(&store, &transports, &own_attempt).unwrap();
    let refusal = offers
        .claim(&store, &offer.code, attempt(&other, "555555", "t5"))
        .unwrap_err();
    assert_eq!(
        token(&refusal),
        (4002, USED),
        "another paired phone is told the code was used"
    );
    Ok(())
}

#[test]
fn a_second_key_on_a_waiting_code_ends_both_attempts_and_closes_the_code() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let transports = Transports::default();
    let offer = offers.open()?;
    let first = Phone::new()?;
    let second = Phone::new()?;
    let (attempt_id, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&first, "111111", "t1"))
            .unwrap(),
    );
    let refusal = offers
        .claim(&store, &offer.code, attempt(&second, "222222", "t2"))
        .unwrap_err();
    assert_eq!(token(&refusal), (4005, LEAKED));
    assert_eq!(token(&refused(&mut decision)), (4005, LEAKED));
    assert_eq!(offers.state(&offer.id), OfferState::Leaked);
    assert!(matches!(
        offers.allow(&store, &transports, &attempt_id),
        Err(AllowError::Stale)
    ));
    for phone in [&first, &second] {
        let again = offers
            .claim(&store, &offer.code, attempt(phone, "333333", "t3"))
            .unwrap_err();
        assert_eq!(token(&again), (4005, LEAKED), "the code stays closed");
        assert!(store.paired_phone(&phone.id())?.is_none());
    }
    Ok(())
}

#[test]
fn the_same_key_reattaching_gets_a_new_attempt_and_a_stale_allow_does_nothing() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let transports = Transports::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    let (stale, mut old_decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    let (fresh, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "222222", "t2"))
            .unwrap(),
    );
    assert_ne!(stale, fresh);
    assert_eq!(
        refused(&mut old_decision).code,
        1011,
        "the old connection is let go"
    );
    match offers.state(&offer.id) {
        OfferState::AwaitingApproval {
            attempt, digits, ..
        } => {
            assert_eq!(attempt, fresh);
            assert_eq!(
                digits, "222222",
                "the prompt shows the new connection's digits"
            );
        }
        other => panic!("expected awaiting approval, got {other:?}"),
    }
    assert!(matches!(
        offers.allow(&store, &transports, &stale),
        Err(AllowError::Stale)
    ));
    assert!(!offers.deny(&stale), "a stale Deny does nothing either");
    assert!(decision.try_recv().is_err());
    offers.allow(&store, &transports, &fresh).unwrap();
    assert!(matches!(decision.try_recv(), Ok(Decision::Allowed(_))));
    assert_eq!(
        store
            .paired_phone(&phone.id())?
            .unwrap()
            .transport_id
            .as_deref(),
        Some("t2"),
        "the transport key is the one on the allowed connection"
    );
    Ok(())
}

#[test]
fn deny_and_closing_the_sheet_refuse_the_phone_and_close_the_code() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let offer = offers.open()?;
    let (attempt_id, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    assert!(offers.deny(&attempt_id));
    assert_eq!(token(&refused(&mut decision)), (4005, DENIED));
    assert_eq!(offers.state(&offer.id), OfferState::Denied);
    let again = offers
        .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
        .unwrap_err();
    assert_eq!(token(&again), (4005, DENIED));

    let sheet = offers.open()?;
    let (_, mut decision) = waiting(
        offers
            .claim(&store, &sheet.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    offers.cancel(&sheet.id);
    assert_eq!(token(&refused(&mut decision)), (4005, DENIED));
    assert_eq!(
        offers.state(&sheet.id),
        OfferState::Closed,
        "closed here, not a phone denied"
    );
    assert!(store.paired_phone(&phone.id())?.is_none());
    Ok(())
}

#[test]
fn an_allow_after_the_code_expired_is_refused_as_expired() -> Result<()> {
    let (_root, store) = store()?;
    let lifetime = Duration::from_millis(200);
    let offers = Offers::with_lifetime(lifetime);
    let transports = Transports::default();
    let phone = Phone::new()?;
    let offer = offers.open()?;
    let (attempt_id, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    // Expiry is a matter of time passing: nothing else here waits.
    std::thread::sleep(lifetime);
    assert!(
        matches!(offers.state(&offer.id), OfferState::AwaitingApproval { .. }),
        "a waiting pairing outlives its code's lifetime until Allow is clicked"
    );
    assert!(matches!(
        offers.allow(&store, &transports, &attempt_id),
        Err(AllowError::Expired)
    ));
    assert_eq!(token(&refused(&mut decision)), (4002, EXPIRED));
    assert_eq!(offers.state(&offer.id), OfferState::Expired);
    assert!(store.paired_phone(&phone.id())?.is_none());
    assert!(!transports.knows("t1"));

    let late = offers.open()?;
    std::thread::sleep(lifetime);
    let refusal = offers
        .claim(&store, &late.code, attempt(&phone, "111111", "t1"))
        .unwrap_err();
    assert_eq!(
        token(&refusal),
        (4002, EXPIRED),
        "presented after it expired"
    );
    Ok(())
}

#[test]
fn an_unknown_or_malformed_code_is_refused_as_unknown() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    for code in [
        URL_SAFE_NO_PAD.encode([5u8; 32]),
        "not base64!".into(),
        URL_SAFE_NO_PAD.encode([5u8; 31]),
    ] {
        let refusal = offers
            .claim(&store, &code, attempt(&phone, "111111", "t1"))
            .unwrap_err();
        assert_eq!(token(&refusal), (4002, UNKNOWN));
    }
    Ok(())
}

#[test]
fn turning_phones_off_ends_every_attempt() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let offer = offers.open()?;
    let (_, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&phone, "111111", "t1"))
            .unwrap(),
    );
    offers.clear();
    assert_eq!(refused(&mut decision).code, 4004);
    assert_eq!(offers.state(&offer.id), OfferState::Closed);
    Ok(())
}

#[test]
fn revoking_one_phone_leaves_the_other_untouched_and_ends_its_attempts() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let transports = Transports::default();
    let (kept, gone) = (Phone::new()?, Phone::new()?);
    for (phone, transport) in [(&kept, "t-kept"), (&gone, "t-gone")] {
        let offer = offers.open()?;
        let (attempt_id, _) = waiting(
            offers
                .claim(&store, &offer.code, attempt(phone, "111111", transport))
                .unwrap(),
        );
        offers.allow(&store, &transports, &attempt_id).unwrap();
    }
    let kept_row = store.paired_phone(&kept.id())?.unwrap();
    // The revoked phone also waits on a new code, as a re-pairing would.
    let offer = offers.open()?;
    let (_, mut decision) = waiting(
        offers
            .claim(&store, &offer.code, attempt(&gone, "222222", "t-new"))
            .unwrap(),
    );

    assert!(revoke(&store, &offers, &transports, &gone.id())?);
    assert!(store.paired_phone(&gone.id())?.is_none(), "its row is gone");
    assert!(
        !transports.knows("t-gone"),
        "its transport key is forgotten"
    );
    assert_eq!(
        token(&refused(&mut decision)),
        (4001, REVOKED),
        "its attempt ended"
    );
    assert_eq!(
        store.paired_phone(&kept.id())?,
        Some(kept_row),
        "the other row is untouched"
    );
    assert!(transports.knows("t-kept"));
    assert!(
        !revoke(&store, &offers, &transports, &gone.id())?,
        "already gone"
    );
    Ok(())
}

#[test]
fn the_transport_index_loads_from_the_rows_and_follows_registration() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    store.pair_phone(&PairedPhone {
        id: phone.id(),
        name: "Ada's iPhone".into(),
        public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
        paired_at: "2026-11-30T00:00:00.000Z".into(),
        transport_id: Some("t-old".into()),
        ..PairedPhone::default()
    })?;
    let transports = Transports::load(&store)?;
    assert!(transports.knows("t-old"));
    assert_eq!(transports.device("t-old"), Some(phone.id()));
    let generation = "2026-11-30T00:00:00.000Z";
    assert!(store.phone_transport(&phone.id(), generation, "t-new")?);
    assert_eq!(transports.register(&phone.id(), "t-new"), None);
    assert!(!transports.knows("t-old"), "one transport key per phone");
    assert!(transports.knows("t-new"));
    assert!(!store.phone_transport("no-such-phone", generation, "t-x")?);
    // Another device that proves the same transport key takes it, and says
    // from whom.
    assert_eq!(
        transports.register("other-device", "t-new"),
        Some(phone.id())
    );
    assert_eq!(transports.device("t-new"), Some("other-device".into()));
    Ok(())
}
