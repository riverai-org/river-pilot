use anyhow::Result;
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair,
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_relay_protocol::direct::{
    CLOSE_BAD_HELLO, CLOSE_CODE_REFUSED, CLOSE_NOT_PAIRED, NONCE_BYTES, PairingClaim, PhoneFrame,
    Platform, signed_message,
};

use crate::{
    phone_pairing::{OPEN_OFFERS, OfferState, Offers, PairedPhone, admit, clean_name, device_id},
    store::Store,
};

const PIN: [u8; 32] = [7; 32];
const NONCE: [u8; 32] = [9; 32];

/// A phone's device key, as the Secure Enclave or Android Keystore holds
/// one.
pub(crate) struct Phone {
    key: EcdsaKeyPair,
    /// The same key, signing `r || s` rather than DER.
    fixed: EcdsaKeyPair,
}

impl Phone {
    pub(crate) fn new() -> Result<Self> {
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .map_err(|_| anyhow::anyhow!("making a device key"))?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref())
            .map_err(|_| anyhow::anyhow!("reading a device key"))?;
        let fixed = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref())
            .map_err(|_| anyhow::anyhow!("reading a device key"))?;
        Ok(Self { key, fixed })
    }

    pub(crate) fn public_key(&self) -> &[u8] {
        self.key.public_key().as_ref()
    }

    pub(crate) fn id(&self) -> String {
        device_id(self.public_key())
    }

    /// A hello answering `nonce` through a server that holds `pin`.
    pub(crate) fn hello(
        &self,
        nonce: &[u8; NONCE_BYTES],
        pin: Option<&[u8; 32]>,
        pairing: Option<PairingClaim>,
    ) -> Result<PhoneFrame> {
        let signature = self
            .key
            .sign(&SystemRandom::new(), &signed_message(nonce, pin))
            .map_err(|_| anyhow::anyhow!("signing a hello"))?;
        Ok(PhoneFrame::Hello {
            public_key: URL_SAFE_NO_PAD.encode(self.public_key()),
            signature: URL_SAFE_NO_PAD.encode(signature.as_ref()),
            pairing,
        })
    }
}

impl Phone {
    /// A DER ECDSA P-256 SHA-256 signature over `message`, as the phone's
    /// chip makes one.
    pub(crate) fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .key
            .sign(&SystemRandom::new(), message)
            .map_err(|_| anyhow::anyhow!("signing"))?
            .as_ref()
            .to_vec())
    }
}

pub(crate) fn claim(code: &str, name: &str) -> Option<PairingClaim> {
    Some(PairingClaim {
        code: code.to_owned(),
        name: name.to_owned(),
        platform: Platform::Ios,
    })
}

fn store() -> Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    Ok((root, store))
}

#[test]
fn a_phone_pairs_with_a_fresh_code_and_then_connects_with_its_key_alone() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    assert!(matches!(offers.state(&offer.id), OfferState::Open { .. }));

    let admitted = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Ada's iPhone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    assert_eq!(admitted.offer.as_deref(), Some(offer.id.as_str()));
    assert_eq!(admitted.phone.id, phone.id());
    assert_eq!(admitted.phone.name, "Ada's iPhone");
    assert_eq!(admitted.phone.platform, Platform::Ios);
    assert_eq!(
        offers.state(&offer.id),
        OfferState::Paired {
            device: phone.id(),
            name: "Ada's iPhone".into()
        },
        "the dialog that showed the code learns who paired"
    );
    assert_eq!(
        store.paired_phones()?,
        std::slice::from_ref(&admitted.phone)
    );

    let nonce = [3; 32];
    let again = admit(
        &store,
        &offers,
        phone.hello(&nonce, Some(&PIN), None)?,
        &nonce,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    assert_eq!(again.offer, None);
    assert_eq!(again.phone.id, phone.id());
    assert!(again.phone.last_seen_at.is_some());
    Ok(())
}

#[test]
fn a_code_pairs_one_phone_only() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let offer = offers.open()?;
    let first = Phone::new()?;
    admit(
        &store,
        &offers,
        first.hello(&NONCE, Some(&PIN), claim(&offer.code, "Mine"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;

    let thief = Phone::new()?;
    let refused = admit(
        &store,
        &offers,
        thief.hello(&NONCE, Some(&PIN), claim(&offer.code, "Not mine"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("a spent code pairs no one");
    assert_eq!(refused.code, CLOSE_CODE_REFUSED);
    assert!(refused.reason.contains("Pair again from Mac"), "{refused}");
    assert_eq!(store.paired_phones()?.len(), 1);
    Ok(())
}

#[test]
fn an_unknown_cancelled_or_dropped_code_is_refused() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let unknown = URL_SAFE_NO_PAD.encode([1u8; 32]);
    for code in [unknown.as_str(), "not base64!", "c2hvcnQ"] {
        let refused = admit(
            &store,
            &offers,
            phone.hello(&NONCE, Some(&PIN), claim(code, "Phone"))?,
            &NONCE,
            Some(&PIN),
            "Mac",
        )
        .expect_err("no such code");
        assert_eq!(refused.code, CLOSE_CODE_REFUSED, "{code}");
    }

    let cancelled = offers.open()?;
    offers.cancel(&cancelled.id);
    assert_eq!(offers.state(&cancelled.id), OfferState::Closed);
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&cancelled.code, "Phone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("a cancelled code");
    assert_eq!(refused.code, CLOSE_CODE_REFUSED);

    let oldest = offers.open()?;
    for _ in 0..OPEN_OFFERS {
        offers.open()?;
    }
    assert_eq!(
        offers.state(&oldest.id),
        OfferState::Replaced,
        "a newer code drops the oldest"
    );
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&oldest.code, "Phone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("a dropped code");
    assert_eq!(refused.code, CLOSE_CODE_REFUSED);
    assert!(store.paired_phones()?.is_empty());
    Ok(())
}

#[test]
fn an_expired_code_is_refused() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::with_lifetime(std::time::Duration::ZERO);
    let offer = offers.open()?;
    assert_eq!(offers.state(&offer.id), OfferState::Expired);
    let phone = Phone::new()?;
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Phone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("expired");
    assert_eq!(refused.code, CLOSE_CODE_REFUSED);
    assert!(store.paired_phones()?.is_empty());
    Ok(())
}

#[test]
fn a_hello_that_does_not_verify_spends_no_code() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    let other_nonce = [4; 32];
    let other_pin = [5; 32];

    let replayed = phone.hello(&other_nonce, Some(&PIN), claim(&offer.code, "Phone"))?;
    let refused = admit(&store, &offers, replayed, &NONCE, Some(&PIN), "Mac")
        .expect_err("a signature over another socket's nonce");
    assert_eq!(refused.code, CLOSE_BAD_HELLO);

    let through_another_server =
        phone.hello(&NONCE, Some(&other_pin), claim(&offer.code, "Phone"))?;
    let refused = admit(
        &store,
        &offers,
        through_another_server,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("a signature made through a server with another key");
    assert_eq!(refused.code, CLOSE_BAD_HELLO);

    let without_tls = phone.hello(&NONCE, None, claim(&offer.code, "Phone"))?;
    let refused = admit(&store, &offers, without_tls, &NONCE, Some(&PIN), "Mac")
        .expect_err("a signature that pins nothing");
    assert_eq!(refused.code, CLOSE_BAD_HELLO);

    let PhoneFrame::Hello { signature, .. } = phone.hello(&NONCE, Some(&PIN), None)?;
    let impostor = Phone::new()?;
    let borrowed = PhoneFrame::Hello {
        public_key: URL_SAFE_NO_PAD.encode(impostor.public_key()),
        signature,
        pairing: claim(&offer.code, "Phone"),
    };
    let refused = admit(&store, &offers, borrowed, &NONCE, Some(&PIN), "Mac")
        .expect_err("another key's signature");
    assert_eq!(refused.code, CLOSE_BAD_HELLO);

    let point = phone.public_key();
    let mut compressed = vec![if point[64] % 2 == 0 { 2 } else { 3 }];
    compressed.extend_from_slice(&point[1..33]);
    let mut off_curve = vec![4u8];
    off_curve.extend_from_slice(&[1; 64]);
    let mut out_of_field = vec![4u8];
    out_of_field.extend_from_slice(&[0xff; 64]);
    for public_key in [
        String::new(),
        "AAAA".to_owned(),
        URL_SAFE_NO_PAD.encode([4u8; 33]),
        URL_SAFE_NO_PAD.encode(&compressed),
        URL_SAFE_NO_PAD.encode([0u8]),
        URL_SAFE_NO_PAD.encode(&off_curve),
        URL_SAFE_NO_PAD.encode(&out_of_field),
        URL_SAFE_NO_PAD.encode([0u8; 65]),
    ] {
        let PhoneFrame::Hello { signature, .. } = phone.hello(&NONCE, Some(&PIN), None)?;
        let malformed = PhoneFrame::Hello {
            public_key: public_key.clone(),
            signature,
            pairing: claim(&offer.code, "Phone"),
        };
        let refused = admit(&store, &offers, malformed, &NONCE, Some(&PIN), "Mac")
            .expect_err("not a P-256 point");
        assert_eq!(refused.code, CLOSE_BAD_HELLO, "{public_key}");
    }

    let fixed = phone
        .fixed
        .sign(&SystemRandom::new(), &signed_message(&NONCE, Some(&PIN)))
        .map_err(|_| anyhow::anyhow!("signing"))?;
    let PhoneFrame::Hello { signature, .. } = phone.hello(&NONCE, Some(&PIN), None)?;
    let der = URL_SAFE_NO_PAD.decode(&signature)?;
    let mut trailing = der.clone();
    trailing.push(0);
    for signature in [
        fixed.as_ref().to_vec(),
        trailing,
        vec![0; der.len()],
        Vec::new(),
    ] {
        let malformed = PhoneFrame::Hello {
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            signature: URL_SAFE_NO_PAD.encode(&signature),
            pairing: claim(&offer.code, "Phone"),
        };
        let refused = admit(&store, &offers, malformed, &NONCE, Some(&PIN), "Mac")
            .expect_err("not a DER signature over the message");
        assert_eq!(refused.code, CLOSE_BAD_HELLO, "{signature:?}");
    }

    assert!(
        matches!(offers.state(&offer.id), OfferState::Open { .. }),
        "the code still works"
    );
    admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Phone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    Ok(())
}

#[test]
fn an_unpaired_or_revoked_phone_is_refused() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let stranger = Phone::new()?;
    let refused = admit(
        &store,
        &offers,
        stranger.hello(&NONCE, Some(&PIN), None)?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("never paired");
    assert_eq!(refused.code, CLOSE_NOT_PAIRED);
    assert!(refused.reason.contains("not paired with Mac"), "{refused}");

    let offer = offers.open()?;
    let phone = Phone::new()?;
    admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Phone"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    assert!(store.revoke_phone(&phone.id())?);
    assert!(
        !store.revoke_phone(&phone.id())?,
        "revoking twice finds nothing"
    );
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), None)?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("removed");
    assert_eq!(refused.code, CLOSE_NOT_PAIRED);
    Ok(())
}

#[test]
fn pairing_the_same_key_again_keeps_one_row_with_the_new_name() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    for name in ["Old name", "New name"] {
        let offer = offers.open()?;
        admit(
            &store,
            &offers,
            phone.hello(&NONCE, Some(&PIN), claim(&offer.code, name))?,
            &NONCE,
            Some(&PIN),
            "Mac",
        )
        .map_err(anyhow::Error::from)?;
    }
    let phones = store.paired_phones()?;
    assert_eq!(phones.len(), 1);
    assert_eq!(phones[0].name, "New name");
    Ok(())
}

#[test]
fn a_phone_names_itself_in_one_line() {
    assert_eq!(
        clean_name("  Ada's\niPhone\t ", Platform::Ios),
        "Ada's iPhone"
    );
    assert_eq!(clean_name("", Platform::Ios), "iPhone");
    assert_eq!(clean_name(" \u{7} ", Platform::Android), "Android phone");
    assert_eq!(clean_name("", Platform::Other), "Phone");
}

#[test]
fn a_long_name_is_kept_whole() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let offer = offers.open()?;
    let phone = Phone::new()?;
    // 1,000 bytes, many of them in characters of two.
    let name = format!("{} iPhone {}", "é".repeat(300), "x".repeat(392));
    assert_eq!(name.len(), 1_000);
    admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, &name))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    assert_eq!(store.paired_phones()?[0].name, name);
    assert_eq!(
        store.paired_phone(&phone.id())?.map(|phone| phone.name),
        Some(name.clone())
    );
    assert_eq!(
        offers.state(&offer.id),
        OfferState::Paired {
            device: phone.id(),
            name
        },
        "the dialog that showed the code names it whole too"
    );
    Ok(())
}

#[test]
fn a_device_id_is_the_start_of_its_key_hash() {
    // `sha256(bytes([4] * 65)).hexdigest()[:32]`
    assert_eq!(device_id(&[4; 65]), "9bda95bda1ef8f1b61f6d47223f4a119");
    assert_ne!(device_id(&[4; 65]), device_id(&[5; 65]));
}

#[test]
fn a_key_whose_id_another_phone_holds_is_refused_before_it_spends_a_code() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let other = Phone::new()?;
    let mut squatter = PairedPhone {
        id: phone.id(),
        name: "Paired first".into(),
        platform: Platform::Android,
        public_key: URL_SAFE_NO_PAD.encode(other.public_key()),
        paired_at: "2026-11-23T00:00:00.000Z".into(),
        last_seen_at: None,
        ..PairedPhone::default()
    };
    store.pair_phone(&squatter)?;
    let offer = offers.open()?;
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Mine"))?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("the id is another key's");
    assert_eq!(refused.code, CLOSE_BAD_HELLO);
    assert!(
        matches!(offers.state(&offer.id), OfferState::Open { .. }),
        "the code still works"
    );
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), None)?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .expect_err("a key-only hello needs its own key on file");
    assert_eq!(refused.code, CLOSE_NOT_PAIRED);
    squatter.last_seen_at = None;
    assert_eq!(store.paired_phones()?, [squatter]);
    Ok(())
}

/// The dialog that shows a code polls its state. While a phone that spent
/// the code is being written to the store, it must read `Pairing`, never
/// `Closed`, which would end the wait as though the code expired.
#[test]
fn an_offer_reads_pairing_until_the_store_holds_the_phone() -> Result<()> {
    let (root, store) = store()?;
    let offers = std::sync::Arc::new(Offers::default());
    let offer = offers.open()?;
    let phone = Phone::new()?;
    let hello = phone.hello(&NONCE, Some(&PIN), claim(&offer.code, "Ada's iPhone"))?;

    // Another writer holds the database, so the pairing waits on it.
    let writer = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    let pairing = std::thread::spawn({
        let offers = offers.clone();
        move || admit(&store, &offers, hello, &NONCE, Some(&PIN), "Mac")
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while matches!(offers.state(&offer.id), OfferState::Open { .. }) {
        assert!(
            std::time::Instant::now() < deadline,
            "the hello never took the code"
        );
        std::thread::yield_now();
    }
    assert_eq!(offers.state(&offer.id), OfferState::Pairing);
    writer.execute_batch("ROLLBACK")?;

    let admitted = pairing
        .join()
        .map_err(|_| anyhow::anyhow!("the pairing thread panicked"))?
        .map_err(anyhow::Error::from)?;
    assert_eq!(
        offers.state(&offer.id),
        OfferState::Paired {
            device: admitted.phone.id,
            name: "Ada's iPhone".into()
        }
    );
    Ok(())
}

#[test]
fn a_refusal_fits_a_close_frame_however_long_the_host_name() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let host = "é".repeat(100);
    let refused = admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), None)?,
        &NONCE,
        Some(&PIN),
        &host,
    )
    .expect_err("never paired");
    assert!(refused.reason.len() <= 123, "{}", refused.reason.len());
    assert!(
        refused
            .reason
            .starts_with("This phone is not paired with é")
    );
    Ok(())
}

#[test]
fn a_name_loses_control_and_format_characters() {
    // Bidirectional overrides and isolates could make a name read as
    // another; zero-width characters could hide in it.
    assert_eq!(
        clean_name("Ada\u{202E}s iPhone\u{202C}", Platform::Ios),
        "Adas iPhone"
    );
    assert_eq!(
        clean_name(
            "\u{2066}Ada's\u{2069} \u{200B}iPhone\u{FEFF}",
            Platform::Ios
        ),
        "Ada's iPhone"
    );
    assert_eq!(
        clean_name("\u{200E}\u{200F}\u{061C}", Platform::Android),
        "Android phone"
    );
    assert_eq!(clean_name("Ada\u{2028}iPhone", Platform::Ios), "Ada iPhone");
    assert_eq!(
        clean_name("Zoë's 📱 iPhone", Platform::Ios),
        "Zoë's 📱 iPhone",
        "ordinary text and emoji stay"
    );
}

/// `PairedPhone` as it was before the device-list fields: what a daemon
/// rolled back to an older build reads rows with.
#[derive(serde::Deserialize, serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct OlderPairedPhone {
    id: String,
    name: String,
    platform: Platform,
    public_key: String,
    paired_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_seen_at: Option<String>,
}

fn with_device_fields(phone: &Phone) -> PairedPhone {
    PairedPhone {
        id: phone.id(),
        name: "Ada's iPhone".into(),
        platform: Platform::Ios,
        public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
        paired_at: "2026-11-30T00:00:00.000Z".into(),
        last_seen_at: None,
        transport_id: Some("t1".into()),
        model: Some("iPhone 17 Pro".into()),
        os: Some("iOS 27.1".into()),
        app_version: Some("1.4".into()),
        last_ip: Some("100.101.102.103".into()),
        last_path: Some("direct".into()),
        last_active_at: Some("2026-11-30T01:00:00.000Z".into()),
        pairing: Some("pairing-1".into()),
        reported_ip: Some(river_pilot_relay_protocol::phone::ReportedIp(
            "203.0.113.9".parse().unwrap(),
        )),
    }
}

#[test]
fn an_older_daemon_reads_a_newer_row_and_its_update_keeps_the_new_fields() -> Result<()> {
    let (_root, store) = store()?;
    let offers = Offers::default();
    let phone = Phone::new()?;
    let row = with_device_fields(&phone);
    store.pair_phone(&row)?;
    let body: String = store.conn.query_row(
        "SELECT body FROM paired_phones WHERE id=?1",
        [&row.id],
        |found| found.get(0),
    )?;
    let older: OlderPairedPhone = serde_json::from_str(&body)?;
    assert_eq!(older.id, row.id);
    assert_eq!(older.public_key, row.public_key);

    // The wss path's last-seen update, as an older daemon makes it.
    admit(
        &store,
        &offers,
        phone.hello(&NONCE, Some(&PIN), None)?,
        &NONCE,
        Some(&PIN),
        "Mac",
    )
    .map_err(anyhow::Error::from)?;
    let after = store.paired_phone(&row.id)?.unwrap();
    assert!(after.last_seen_at.is_some());
    assert_eq!(
        PairedPhone {
            last_seen_at: None,
            ..after
        },
        row,
        "every new field survives the update"
    );
    Ok(())
}

#[test]
fn a_newer_daemon_reads_an_older_row_with_the_new_fields_empty() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    let older = OlderPairedPhone {
        id: phone.id(),
        name: "Ada's iPhone".into(),
        platform: Platform::Android,
        public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
        paired_at: "2026-11-01T00:00:00.000Z".into(),
        last_seen_at: Some("2026-11-02T00:00:00.000Z".into()),
    };
    store.conn.execute(
        "INSERT INTO paired_phones(id, body) VALUES(?1, ?2)",
        rusqlite::params![older.id, serde_json::to_string(&older)?],
    )?;
    let read = store.paired_phone(&phone.id())?.unwrap();
    assert_eq!(read.name, "Ada's iPhone");
    assert_eq!(read.transport_id, None);
    assert_eq!(read.model, None);
    assert_eq!(read.last_path, None);
    assert_eq!(read.last_active_at, None);
    assert_eq!(store.paired_phones()?.len(), 1);
    Ok(())
}

#[test]
fn a_connection_of_an_older_pairing_changes_nothing_on_the_new_row() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    // Paired before pairing ids existed: its generation is its pairedAt.
    let old = PairedPhone {
        pairing: None,
        ..with_device_fields(&phone)
    };
    store.pair_phone(&old)?;
    assert_eq!(old.generation(), "2026-11-30T00:00:00.000Z");
    let new = PairedPhone {
        paired_at: "2026-11-30T05:00:00.000Z".into(),
        pairing: Some("pairing-2".into()),
        transport_id: Some("t2".into()),
        ..with_device_fields(&phone)
    };
    store.pair_phone(&new)?;
    let stale = old.generation();
    let info = river_pilot_relay_protocol::phone::DeviceInfo {
        model: "Old".into(),
        os: "Old".into(),
        app_version: "0".into(),
        reported_ip: Some(river_pilot_relay_protocol::phone::ReportedIp(
            "192.0.2.1".parse().unwrap(),
        )),
    };
    store.phone_connected(
        &new.id,
        stale,
        &info,
        "relayed",
        "old",
        "2026-11-30T06:00:00.000Z",
    )?;
    store.phone_path(&new.id, stale, "relayed", "old", "2026-11-30T06:00:00.000Z")?;
    store.phone_active(&new.id, stale, "2026-11-30T06:00:00.000Z")?;
    assert!(!store.phone_transport(&new.id, stale, "t-stale")?);
    assert!(!store.revoke_pairing(&new.id, stale)?);
    assert_eq!(
        store.paired_phone(&new.id)?.as_ref(),
        Some(&new),
        "nothing from the older pairing reached the new row"
    );
    assert!(store.phone_transport(&new.id, new.generation(), "t3")?);
    assert!(store.revoke_pairing(&new.id, new.generation())?);
    assert!(store.paired_phone(&new.id)?.is_none());
    Ok(())
}

#[test]
fn a_reported_address_is_kept_apart_from_the_one_this_computer_saw() -> Result<()> {
    use river_pilot_relay_protocol::phone::{DeviceInfo, ReportedIp};
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    let row = PairedPhone {
        reported_ip: None,
        ..with_device_fields(&phone)
    };
    store.pair_phone(&row)?;
    let generation = row.generation().to_owned();
    let reported = |text: &str| Some(ReportedIp(text.parse().unwrap()));
    let info = DeviceInfo {
        model: "Pixel 11".into(),
        os: "Android 17".into(),
        app_version: "1.5".into(),
        reported_ip: reported("203.0.113.7"),
    };
    store.phone_connected(
        &row.id,
        &generation,
        &info,
        "relayed",
        "euc1-1.relay.n0.iroh.link",
        "2026-11-30T02:00:00.000Z",
    )?;
    let seen = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(
        seen.last_ip.as_deref(),
        Some("euc1-1.relay.n0.iroh.link"),
        "what this computer saw"
    );
    assert_eq!(
        seen.reported_ip,
        reported("203.0.113.7"),
        "the phone's word, apart"
    );

    store.phone_reported_ip(&row.id, &generation, reported("198.51.100.2"))?;
    let moved = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(moved.reported_ip, reported("198.51.100.2"));
    assert_eq!(moved.last_ip, seen.last_ip, "the address seen stays");

    store.phone_reported_ip(&row.id, "an older pairing", reported("192.0.2.9"))?;
    assert_eq!(
        store.paired_phone(&row.id)?.unwrap(),
        moved,
        "an older pairing's connection changes nothing"
    );

    store.phone_reported_ip(&row.id, &generation, None)?;
    assert_eq!(store.paired_phone(&row.id)?.unwrap().reported_ip, None);
    let body: String = store.conn.query_row(
        "SELECT body FROM paired_phones WHERE id=?1",
        [&row.id],
        |found| found.get(0),
    )?;
    assert!(
        !body.contains("reportedIp"),
        "none is removed, not kept empty"
    );

    // A later hello without one removes the one before, too.
    store.phone_reported_ip(&row.id, &generation, reported("198.51.100.2"))?;
    store.phone_connected(
        &row.id,
        &generation,
        &DeviceInfo {
            reported_ip: None,
            ..info
        },
        "direct",
        "192.168.1.20",
        "2026-11-30T03:00:00.000Z",
    )?;
    let latest = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(latest.reported_ip, None);
    assert_eq!(latest.last_ip.as_deref(), Some("192.168.1.20"));
    Ok(())
}

#[test]
fn the_device_list_fields_are_written_on_connect_on_a_path_change_and_on_close() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    let row = PairedPhone {
        transport_id: None,
        model: None,
        os: None,
        app_version: None,
        last_ip: None,
        last_path: None,
        last_active_at: None,
        ..with_device_fields(&phone)
    };
    store.pair_phone(&row)?;
    let info = river_pilot_relay_protocol::phone::DeviceInfo {
        model: "Pixel 11".into(),
        os: "Android 17".into(),
        app_version: "1.5".into(),
        reported_ip: None,
    };
    let generation = row.generation().to_owned();
    store.phone_connected(
        &row.id,
        &generation,
        &info,
        "relayed",
        "euc1-1.relay.n0.iroh.link",
        "2026-11-30T02:00:00.000Z",
    )?;
    let connected = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(connected.model.as_deref(), Some("Pixel 11"));
    assert_eq!(connected.os.as_deref(), Some("Android 17"));
    assert_eq!(connected.app_version.as_deref(), Some("1.5"));
    assert_eq!(connected.last_path.as_deref(), Some("relayed"));
    assert_eq!(
        connected.last_ip.as_deref(),
        Some("euc1-1.relay.n0.iroh.link")
    );
    assert_eq!(
        connected.last_active_at.as_deref(),
        Some("2026-11-30T02:00:00.000Z")
    );
    store.phone_path(
        &row.id,
        &generation,
        "direct",
        "192.168.1.20",
        "2026-11-30T02:01:00.000Z",
    )?;
    let moved = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(moved.last_path.as_deref(), Some("direct"));
    assert_eq!(moved.last_ip.as_deref(), Some("192.168.1.20"));
    store.phone_active(&row.id, &generation, "2026-11-30T03:00:00.000Z")?;
    let closed = store.paired_phone(&row.id)?.unwrap();
    assert_eq!(
        closed.last_active_at.as_deref(),
        Some("2026-11-30T03:00:00.000Z")
    );
    assert_eq!(
        closed.model.as_deref(),
        Some("Pixel 11"),
        "nothing else moved"
    );
    assert!(store.revoke_phone(&row.id)?);
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM paired_phones", [], |found| found
                .get::<_, i64>(0))?,
        0,
        "revoking deletes the row and everything about the phone"
    );
    Ok(())
}

#[test]
fn a_row_whose_reported_address_does_not_read_still_reads_and_so_do_the_others() -> Result<()> {
    let (_root, store) = store()?;
    let good = Phone::new()?;
    store.pair_phone(&with_device_fields(&good))?;
    // Bodies a later or broken writer might leave: the address as an
    // object, as a number, and as text that is no address.
    let shapes = [
        serde_json::json!({ "ip": "203.0.113.7", "at": 1 }),
        serde_json::json!(7),
        serde_json::json!("not an address"),
    ];
    let mut odd = Vec::new();
    for shape in shapes {
        let phone = Phone::new()?;
        let mut body = serde_json::to_value(with_device_fields(&phone))?;
        body["reportedIp"] = shape;
        store.conn.execute(
            "INSERT INTO paired_phones(id, body) VALUES(?1, ?2)",
            rusqlite::params![phone.id(), body.to_string()],
        )?;
        odd.push(phone.id());
    }
    let all = store.paired_phones()?;
    assert_eq!(all.len(), 4, "one odd row never hides the others");
    for id in &odd {
        let row = store.paired_phone(id)?.expect("the odd row reads");
        assert_eq!(
            row.reported_ip, None,
            "an address that does not read is none"
        );
        assert_eq!(row.name, "Ada's iPhone");
    }
    let row = store.paired_phone(&good.id())?.unwrap();
    assert_eq!(row.reported_ip, with_device_fields(&good).reported_ip);
    Ok(())
}

#[test]
fn what_a_phone_says_about_itself_is_stored_on_one_line_without_format_characters() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    let row = with_device_fields(&phone);
    store.pair_phone(&row)?;
    let device = river_pilot_relay_protocol::phone::DeviceInfo {
        model: "Pixel\u{202E}9\nPro".into(),
        os: "Android\u{200B}16".into(),
        app_version: "1.2\t\t3".into(),
        reported_ip: None,
    };
    store.phone_connected(
        &phone.id(),
        row.generation(),
        &device,
        "direct",
        "192.0.2.4",
        "2026-11-30T06:00:00.000Z",
    )?;
    let read = store.paired_phone(&phone.id())?.unwrap();
    assert_eq!(read.model.as_deref(), Some("Pixel9 Pro"));
    assert_eq!(read.os.as_deref(), Some("Android16"));
    assert_eq!(read.app_version.as_deref(), Some("1.2 3"));
    assert_eq!(
        crate::phone_pairing::clean_text(" \u{2066}a\u{0007}b\u{2069} "),
        "a b"
    );
    Ok(())
}

#[test]
fn an_empty_device_field_is_stored_as_no_field() -> Result<()> {
    let (_root, store) = store()?;
    let phone = Phone::new()?;
    let row = with_device_fields(&phone);
    store.pair_phone(&row)?;
    let device = river_pilot_relay_protocol::phone::DeviceInfo {
        model: " \u{200B} ".into(),
        os: String::new(),
        app_version: "2.0".into(),
        reported_ip: None,
    };
    store.phone_connected(
        &phone.id(),
        row.generation(),
        &device,
        "",
        "",
        "2026-11-30T06:00:00.000Z",
    )?;
    let body: String = store.conn.query_row(
        "SELECT body FROM paired_phones WHERE id=?1",
        [phone.id()],
        |found| found.get(0),
    )?;
    let body: serde_json::Value = serde_json::from_str(&body)?;
    for absent in ["model", "os", "lastPath", "lastIp", "reportedIp"] {
        assert!(body.get(absent).is_none(), "{absent} in {body}");
    }
    assert_eq!(body["appVersion"], "2.0");
    store.phone_path(
        &phone.id(),
        row.generation(),
        "",
        "",
        "2026-11-30T06:01:00.000Z",
    )?;
    let read = store.paired_phone(&phone.id())?.unwrap();
    assert_eq!((read.last_path, read.last_ip), (None, None));
    Ok(())
}

#[test]
fn a_transport_key_given_to_one_phone_is_taken_from_any_other_row() -> Result<()> {
    let (_root, store) = store()?;
    let old = Phone::new()?;
    let new = Phone::new()?;
    store.pair_phone(&PairedPhone {
        transport_id: Some("t-shared".into()),
        ..with_device_fields(&old)
    })?;
    // The same phone under a new device key, keeping its transport key.
    let row = PairedPhone {
        transport_id: None,
        ..with_device_fields(&new)
    };
    store.pair_phone(&row)?;
    assert!(store.phone_transport(&new.id(), row.generation(), "t-shared")?);
    assert_eq!(store.paired_phone(&old.id())?.unwrap().transport_id, None);
    assert_eq!(
        crate::phone_approval::Transports::load(&store)?.device("t-shared"),
        Some(new.id()),
        "after a restart the key names the phone that has it now"
    );
    // Pairing with a key another row holds takes it too.
    store.pair_phone(&PairedPhone {
        transport_id: Some("t-shared".into()),
        ..with_device_fields(&old)
    })?;
    assert_eq!(store.paired_phone(&new.id())?.unwrap().transport_id, None);
    assert_eq!(
        crate::phone_approval::Transports::load(&store)?.device("t-shared"),
        Some(old.id())
    );
    Ok(())
}

/// The time left on a code is the daemon's to say, in whole seconds, so a
/// window never compares its clock with the daemon's.
#[test]
fn an_open_code_says_how_long_it_has_left() -> Result<()> {
    let offers = Offers::default();
    let offer = offers.open()?;
    let OfferState::Open { remaining, .. } = offers.state(&offer.id) else {
        panic!("open");
    };
    assert!((590..=600).contains(&remaining), "{remaining}");
    let short = Offers::with_lifetime(std::time::Duration::from_millis(1500));
    let offer = short.open()?;
    let OfferState::Open { remaining, .. } = short.state(&offer.id) else {
        panic!("open");
    };
    assert_eq!(remaining, 2, "rounded up while any time is left");
    Ok(())
}
