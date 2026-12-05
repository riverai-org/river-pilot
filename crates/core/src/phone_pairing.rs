//! Pairing and admitting phones that connect straight to this daemon
//! (`river_pilot_relay_protocol::direct`).
//!
//! A pairing code is 32 random bytes the desktop shows once, in a QR code
//! and a link. The daemon keeps only its SHA-256, in memory, for
//! [`OFFER_LIFETIME`]; the first hello that carries it with a good
//! signature spends it and pairs that device. A paired device is a row of
//! `paired_phones`: its public key, the name it gave and when it paired.
//! Every later connect proves the device holds that key by signing the
//! socket's nonce and the pin of the certificate it accepted. Revoking a
//! phone deletes its row.

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use aws_lc_rs::{
    digest,
    signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use river_pilot_relay_protocol::direct::{
    CLOSE_BAD_HELLO, CLOSE_CODE_REFUSED, CLOSE_NOT_PAIRED, CLOSE_OFF, CODE_BYTES, NONCE_BYTES,
    PairingClaim, PhoneFrame, Platform, signed_message,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::store::Store;

/// How long a pairing code stays good.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): an unused pairing code expires, so one seen later cannot pair a
/// phone.
pub const OFFER_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// How many codes may be open at once; opening another drops the oldest.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): only a few unused codes can pair a phone at once.
pub const OPEN_OFFERS: usize = 4;

/// How long the outcome of a spent or expired code stays readable, for a
/// dialog or a CLI that waits on it.
const SETTLED_FOR: Duration = Duration::from_secs(10 * 60);

/// The WebSocket close code for a server that could not finish: the
/// phone retries.
pub(crate) const CLOSE_INTERNAL: u16 = 1011;

/// The bytes of an uncompressed P-256 point: `04 || x || y`.
pub(crate) const PUBLIC_KEY_BYTES: usize = 65;

/// A phone paired with this daemon, as `paired_phones` keeps it: one JSON
/// body per row. Fields are only ever added, each one optional, so an older
/// daemon reads a newer row (it ignores what it does not know, and its
/// last-seen update, a `json_set`, keeps it) and a newer daemon reads an
/// older row (what is missing reads as empty).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairedPhone {
    /// [`device_id`] of `public_key`.
    pub id: String,
    pub name: String,
    pub platform: Platform,
    /// The uncompressed P-256 point, base64url.
    pub public_key: String,
    /// RFC 3339.
    pub paired_at: String,
    /// RFC 3339, the last time it was admitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    /// Its Iroh transport key (endpoint id), once it registered one: the
    /// only thing that lets its connections wait with paired phones rather
    /// than strangers. It authorizes nothing by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_id: Option<String>,
    /// Its model, OS and app version, as its latest Iroh hello reported
    /// them. An older app sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// The address of its latest connection as this computer saw it: the
    /// direct path's or the TCP peer's IP address, or, for a relayed
    /// connection, the relay's host name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ip: Option<String>,
    /// How its latest connection came: [`PATH_DIRECT`], [`PATH_RELAYED`] or
    /// [`PATH_WSS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_path: Option<String>,
    /// RFC 3339: when its latest connection opened, changed path, or closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<String>,
    /// This pairing's own id, new each time the phone pairs over Iroh, so a
    /// connection from before the phone paired again cannot act on the new
    /// pairing ([`PairedPhone::generation`]). Rows written before it, or by
    /// the `wss://` path, have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<String>,
    /// The public address the phone last reported for itself, from its own
    /// network check: the phone's word only, never verified. It is kept
    /// apart from `lastIp`, which this computer saw, is shown only marked
    /// "reported by the phone", and is used for nothing else. Only the
    /// latest is kept.
    #[serde(
        default,
        deserialize_with = "river_pilot_relay_protocol::phone::reported_ip_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub reported_ip: Option<river_pilot_relay_protocol::phone::ReportedIp>,
}

impl PairedPhone {
    /// Which pairing of this phone the row is: its `pairing` id, or, for a
    /// row without one, its `pairedAt`. Every pairing, on either path and
    /// by any version of the daemon, writes a new body with a new
    /// `pairedAt`, so a row that changed generation never matches the old
    /// one. A connection is welcomed under one generation, and what it asks
    /// of the row (its transport key, `unpair`, the device-list fields)
    /// applies only while the row is still that generation.
    pub fn generation(&self) -> &str {
        self.pairing.as_deref().unwrap_or(&self.paired_at)
    }
}

/// [`PairedPhone::last_path`] of a direct Iroh path.
pub const PATH_DIRECT: &str = "direct";
/// [`PairedPhone::last_path`] of a relayed Iroh path.
pub const PATH_RELAYED: &str = "relayed";
/// [`PairedPhone::last_path`] of the `wss://` path.
pub const PATH_WSS: &str = "wss";

/// A device's id: the first 16 bytes of the SHA-256 of its public key, in
/// hex.
pub fn device_id(public_key: &[u8]) -> String {
    hex::encode(&digest::digest(&digest::SHA256, public_key).as_ref()[..16])
}

/// A code the desktop shows to pair one phone. Its `Debug` leaves the code
/// out.
#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NewOffer {
    /// Names the offer to [`Offers::cancel`] and [`Offers::state`]; not a
    /// secret.
    pub id: String,
    /// The code, base64url. Shown once; the daemon keeps only its hash.
    pub code: String,
    /// When it stops working, in Unix milliseconds.
    pub expires_at: u64,
}

impl std::fmt::Debug for NewOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewOffer")
            .field("id", &self.id)
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What became of an offer.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum OfferState {
    /// Waiting for a phone, until `expiresAt` (Unix milliseconds), which is
    /// `remaining` whole seconds from now by the daemon's own clock: a
    /// window counts down from that, never comparing its clock with the
    /// daemon's.
    #[serde(rename_all = "camelCase")]
    Open { expires_at: u64, remaining: u64 },
    /// A phone presented the code and is being paired; `Paired` or
    /// `Closed` follows.
    Pairing,
    /// A phone paired with it.
    Paired { device: String, name: String },
    /// It was closed here (its sheet closed, phones turned off, a reset)
    /// before it paired a phone.
    Closed,
    /// Its 10 minutes passed: unused, or before Allow was clicked.
    Expired,
    /// A phone that presented it was denied, from any window.
    Denied,
    /// Opening a fifth code dropped it, the oldest open.
    Replaced,
    /// The phone waiting for Allow cancelled, so the code closed: told
    /// apart from an expiry, so the computer can say the phone cancelled.
    Cancelled,
    /// A phone presented it over Iroh and waits for Allow, as `attempt`,
    /// showing `digits`. An Allow names the attempt it answers.
    #[serde(rename_all = "camelCase")]
    AwaitingApproval {
        attempt: String,
        name: String,
        platform: Platform,
        model: String,
        os: String,
        app_version: String,
        digits: String,
        /// Whole seconds until the code expires, by the daemon's clock;
        /// 0 once it has, when Allow is refused as expired.
        remaining: u64,
    },
    /// Two phones presented it, so it may have been seen by someone else:
    /// both were refused, and it is closed.
    Leaked,
}

pub(crate) struct Offer {
    pub(crate) id: String,
    pub(crate) hash: [u8; 32],
    pub(crate) expires: Instant,
    pub(crate) expires_at: u64,
    /// The Iroh pairing waiting for Allow on this code, if one is.
    pub(crate) waiting: Option<crate::phone_approval::Attempt>,
}

/// The pairing codes open now, in memory only: a daemon restart closes
/// them all.
pub struct Offers {
    pub(crate) inner: Mutex<OffersInner>,
    lifetime: Duration,
}

impl Default for Offers {
    fn default() -> Self {
        Self::with_lifetime(OFFER_LIFETIME)
    }
}

#[derive(Default)]
pub(crate) struct OffersInner {
    pub(crate) open: Vec<Offer>,
    pub(crate) settled: HashMap<String, (OfferState, Instant)>,
    /// Codes allowed over Iroh, until they would have expired: the phone
    /// that was allowed may present its code again after a dropped
    /// welcome, and any other gets "used".
    pub(crate) allowed: Vec<crate::phone_approval::Allowed>,
    /// Codes closed lately, by hash, with the reason token a phone that
    /// presents one again is told, for as long as outcomes stay readable.
    pub(crate) closed: Vec<([u8; 32], &'static str, Instant)>,
}

impl OffersInner {
    /// Drops what expired: open codes nobody presented, allowed codes, and
    /// old outcomes. A code with a pairing waiting for Allow stays, with no
    /// timer of its own; its expiry is checked when Allow is clicked.
    pub(crate) fn prune(&mut self, now: Instant) {
        let (live, expired): (Vec<_>, Vec<_>) = self
            .open
            .drain(..)
            .partition(|offer| offer.expires > now || offer.waiting.is_some());
        self.open = live;
        for offer in expired {
            self.settled.insert(offer.id, (OfferState::Expired, now));
            self.closed
                .push((offer.hash, river_pilot_net::close::token::EXPIRED, now));
        }
        self.allowed.retain(|allowed| allowed.expires > now);
        self.settled
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < SETTLED_FOR);
        self.closed
            .retain(|(_, _, at)| now.saturating_duration_since(*at) < SETTLED_FOR);
    }

    /// Closes `offer`: its outcome reads `state`, a phone presenting its
    /// code again is told `token`, and a pairing waiting on it is refused
    /// with `refusal`.
    pub(crate) fn close(
        &mut self,
        offer: Offer,
        state: OfferState,
        token: &'static str,
        refusal: Option<Refusal>,
        now: Instant,
    ) {
        self.settled.insert(offer.id, (state, now));
        self.closed.push((offer.hash, token, now));
        if let (Some(attempt), Some(refusal)) = (offer.waiting, refusal) {
            attempt.refuse(refusal);
        }
    }
}

impl Offers {
    /// Offers whose codes stay good for `lifetime`.
    pub fn with_lifetime(lifetime: Duration) -> Self {
        Self {
            inner: Mutex::default(),
            lifetime,
        }
    }

    /// Opens a code good for this set's lifetime ([`OFFER_LIFETIME`]).
    pub fn open(&self) -> Result<NewOffer> {
        let mut code = [0u8; CODE_BYTES];
        aws_lc_rs::rand::fill(&mut code).context("drawing a pairing code")?;
        let now = Instant::now();
        let expires_at = SystemTime::now()
            .checked_add(self.lifetime)
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX));
        let offer = Offer {
            id: uuid::Uuid::new_v4().to_string(),
            hash: sha256(&code),
            expires: now + self.lifetime,
            expires_at,
            waiting: None,
        };
        let new = NewOffer {
            id: offer.id.clone(),
            code: URL_SAFE_NO_PAD.encode(code),
            expires_at,
        };
        let mut inner = self.inner.lock();
        inner.prune(now);
        while inner.open.len() >= OPEN_OFFERS {
            let dropped = inner.open.remove(0);
            inner.close(
                dropped,
                OfferState::Replaced,
                river_pilot_net::close::token::DENIED,
                Some(crate::phone_approval::denied()),
                now,
            );
        }
        inner.open.push(offer);
        Ok(new)
    }

    /// Closes an offer before it is used: the pairing sheet was closed. A
    /// phone waiting on it for Allow is refused as denied.
    pub fn cancel(&self, id: &str) {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        if let Some(index) = inner.open.iter().position(|offer| offer.id == id) {
            let offer = inner.open.remove(index);
            inner.close(
                offer,
                OfferState::Closed,
                river_pilot_net::close::token::DENIED,
                Some(crate::phone_approval::denied()),
                now,
            );
        }
    }

    /// Closes every open offer, so no code shown so far pairs a phone.
    /// Phones waiting for Allow are told phones were turned off.
    pub fn clear(&self) {
        self.clear_with(&Refusal::new(
            CLOSE_OFF,
            "Phones were turned off on this River Pilot",
        ));
    }

    /// Closes every open offer, refusing phones waiting for Allow with
    /// `refusal`.
    pub fn clear_with(&self, refusal: &Refusal) {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        for offer in std::mem::take(&mut inner.open) {
            inner.close(
                offer,
                OfferState::Closed,
                river_pilot_net::close::token::UNKNOWN,
                Some(refusal.clone()),
                now,
            );
        }
        inner.allowed.clear();
    }

    /// Clears all open, allowed, settled, and closed codes between in-process
    /// tests, refusing any pairing waiting for Allow so its task does not hang.
    #[cfg(test)]
    pub(crate) fn reset_for_test(&self) {
        let mut inner = self.inner.lock();
        let refusal = Refusal::new(river_pilot_relay_protocol::direct::CLOSE_OFF, "off");
        for offer in std::mem::take(&mut inner.open) {
            if let Some(attempt) = offer.waiting {
                attempt.refuse(refusal.clone());
            }
        }
        *inner = OffersInner::default();
    }

    pub fn state(&self, id: &str) -> OfferState {
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        if let Some(offer) = inner.open.iter().find(|offer| offer.id == id) {
            let left = offer.expires.saturating_duration_since(Instant::now());
            // Rounded up: 0 only once the code has expired.
            let remaining = left.as_millis().div_ceil(1000);
            let remaining = u64::try_from(remaining).unwrap_or(u64::MAX);
            return match &offer.waiting {
                Some(attempt) => attempt.state(remaining),
                None => OfferState::Open {
                    expires_at: offer.expires_at,
                    remaining,
                },
            };
        }
        inner
            .settled
            .get(id)
            .map_or(OfferState::Closed, |(state, _)| state.clone())
    }

    /// Spends the open offer whose code is `code`, returning its id. The
    /// offer reads `Pairing` until [`Offers::settle`] says how it ended.
    pub(crate) fn take(&self, code: &[u8]) -> Option<String> {
        let hash = sha256(code);
        let now = Instant::now();
        let mut inner = self.inner.lock();
        inner.prune(now);
        let index = inner.open.iter().position(|offer| {
            offer.waiting.is_none()
                && aws_lc_rs::constant_time::verify_slices_are_equal(&offer.hash, &hash).is_ok()
        })?;
        let id = inner.open.remove(index).id;
        inner.settled.insert(id.clone(), (OfferState::Pairing, now));
        Some(id)
    }

    pub(crate) fn settle(&self, id: String, state: OfferState) {
        self.inner
            .lock()
            .settled
            .insert(id, (state, Instant::now()));
    }
}

/// Takes `transport` from every row but `id`'s, in the same transaction as
/// the write that gives it to `id`: one transport key is one row's, so the
/// index loaded from the rows after a restart names the same device the
/// running one did.
fn release_transport(tx: &rusqlite::Transaction<'_>, id: &str, transport: &str) -> Result<()> {
    tx.execute(
        "UPDATE paired_phones SET body=json_remove(body,'$.transportId') WHERE id<>?1 AND json_extract(body,'$.transportId')=?2",
        rusqlite::params![id, transport],
    )?;
    Ok(())
}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hash = [0; 32];
    hash.copy_from_slice(digest::digest(&digest::SHA256, bytes).as_ref());
    hash
}

/// A phone the daemon let in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub phone: PairedPhone,
    /// The offer this hello spent, when it paired the phone.
    pub offer: Option<String>,
}

/// Why a hello was refused: the WebSocket close code and the reason the
/// phone shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: u16,
    pub reason: String,
}

/// The most a WebSocket close frame's reason may hold, in bytes.
const REASON_LIMIT: usize = 123;

impl Refusal {
    /// A refusal whose reason is cut, on a character boundary, to what a
    /// close frame holds.
    pub fn new(code: u16, reason: impl Into<String>) -> Self {
        let mut reason = reason.into();
        if reason.len() > REASON_LIMIT {
            let mut end = REASON_LIMIT;
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            reason.truncate(end);
        }
        Self { code, reason }
    }

    fn bad(reason: impl Into<String>) -> Self {
        Self::new(CLOSE_BAD_HELLO, reason)
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.reason, self.code)
    }
}

impl std::error::Error for Refusal {}

/// Lets a phone in, or says why not. `nonce` is the challenge this socket
/// sent; `pin` the SHA-256 of the SPKI of the certificate it served, or
/// `None` without TLS: never values the phone sent. A hello's signature is
/// checked before its code is looked at, so a hello that cannot sign never
/// spends one. `host` names this daemon in reasons.
pub fn admit(
    store: &Store,
    offers: &Offers,
    hello: PhoneFrame,
    nonce: &[u8; NONCE_BYTES],
    pin: Option<&[u8; 32]>,
    host: &str,
) -> std::result::Result<Admitted, Refusal> {
    let PhoneFrame::Hello {
        public_key,
        signature,
        pairing,
    } = hello;
    let public_key = URL_SAFE_NO_PAD
        .decode(public_key.trim_end_matches('='))
        .map_err(|_| Refusal::bad("the hello's public key is not base64url"))?;
    if public_key.len() != PUBLIC_KEY_BYTES || public_key[0] != 4 {
        return Err(Refusal::bad(
            "the hello's public key is not an uncompressed P-256 point",
        ));
    }
    let signature = URL_SAFE_NO_PAD
        .decode(signature.trim_end_matches('='))
        .map_err(|_| Refusal::bad("the hello's signature is not base64url"))?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &public_key)
        .verify(&signed_message(nonce, pin), &signature)
        .map_err(|_| Refusal::bad("the hello's signature does not verify"))?;
    let id = device_id(&public_key);
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let internal = |error: anyhow::Error| {
        warn!(error = %format!("{error:#}"), "checking a phone's hello");
        Refusal::new(
            CLOSE_INTERNAL,
            format!("{host} could not check this phone. Try again."),
        )
    };
    let same_key = |phone: &PairedPhone| {
        URL_SAFE_NO_PAD
            .decode(&phone.public_key)
            .is_ok_and(|stored| stored == public_key)
    };
    let paired = store.paired_phone(&id).map_err(internal)?;
    let Some(PairingClaim {
        code,
        name,
        platform,
    }) = pairing
    else {
        let Some(mut phone) = paired.filter(same_key) else {
            return Err(Refusal::new(
                CLOSE_NOT_PAIRED,
                format!("This phone is not paired with {host}, or was removed. Pair again."),
            ));
        };
        store.phone_seen(&id, &now).map_err(internal)?;
        phone.last_seen_at = Some(now);
        return Ok(Admitted { phone, offer: None });
    };
    // Two keys whose ids collide never share a row: the second is refused
    // before it spends a code.
    if paired.is_some_and(|phone| !same_key(&phone)) {
        return Err(Refusal::bad("another phone is paired under this key's id"));
    }
    let code = URL_SAFE_NO_PAD
        .decode(code.trim_end_matches('='))
        .ok()
        .filter(|code| code.len() == CODE_BYTES);
    let Some(offer) = code.as_deref().and_then(|code| offers.take(code)) else {
        return Err(Refusal::new(
            CLOSE_CODE_REFUSED,
            format!("This pairing code is expired or already used. Pair again from {host}."),
        ));
    };
    let phone = PairedPhone {
        id: id.clone(),
        name: clean_name(&name, platform),
        platform,
        public_key: URL_SAFE_NO_PAD.encode(&public_key),
        paired_at: now.clone(),
        last_seen_at: Some(now),
        ..PairedPhone::default()
    };
    if let Err(error) = store.pair_phone(&phone) {
        offers.settle(offer, OfferState::Closed);
        return Err(internal(error));
    }
    offers.settle(
        offer.clone(),
        OfferState::Paired {
            device: id,
            name: phone.name.clone(),
        },
    );
    Ok(Admitted {
        phone,
        offer: Some(offer),
    })
}

/// The name a phone gave, however long, on one line, with no control or
/// format characters (such as the bidirectional overrides, which could make
/// it read as something else); its platform's name when it gave none.
/// Every screen that shows it shortens it to fit.
pub fn clean_name(name: &str, platform: Platform) -> String {
    let name = clean_text(name);
    if name.is_empty() {
        return match platform {
            Platform::Ios => "iPhone",
            Platform::Android => "Android phone",
            Platform::Other => "Phone",
        }
        .to_owned();
    }
    name
}

/// Text a phone sends about itself (its model, OS and app version), as it
/// may be shown and stored: one line, with control characters made spaces,
/// format characters (bidirectional overrides among them) dropped, and runs
/// of white space made one space. It may come out empty.
pub fn clean_text(text: &str) -> String {
    let line: String = text
        .chars()
        .filter(|c| !is_format(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `c` is a format character (Unicode general category Cf): the
/// bidirectional embeddings, overrides, isolates and marks, zero-width
/// characters, and the rest of the category as of Unicode 16.
pub(crate) fn is_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

impl Store {
    /// Every paired phone, oldest pairing first.
    pub fn paired_phones(&self) -> Result<Vec<PairedPhone>> {
        let mut statement = self.conn.prepare(
            "SELECT body FROM paired_phones ORDER BY json_extract(body,'$.pairedAt'), id",
        )?;
        let bodies = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        bodies
            .iter()
            .map(|body| serde_json::from_str(body).context("reading a paired phone"))
            .collect()
    }

    pub fn paired_phone(&self, id: &str) -> Result<Option<PairedPhone>> {
        let body: Option<String> = self
            .conn
            .query_row("SELECT body FROM paired_phones WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .map(Some)
            .or_else(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                error => Err(error),
            })?;
        body.map(|body| serde_json::from_str(&body).context("reading a paired phone"))
            .transpose()
    }

    /// Pairs `phone`, replacing an earlier pairing of the same key.
    pub fn pair_phone(&self, phone: &PairedPhone) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO paired_phones(id, body) VALUES(?1, ?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            rusqlite::params![phone.id, serde_json::to_string(phone)?],
        )?;
        if let Some(transport) = &phone.transport_id {
            release_transport(&tx, &phone.id, transport)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn phone_seen(&self, id: &str, at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_phones SET body=json_set(body,'$.lastSeenAt',?2) WHERE id=?1",
            rusqlite::params![id, at],
        )?;
        Ok(())
    }

    /// Records an Iroh connection of a paired phone as it opens: what its
    /// hello said it is, its path, and the time. Kept in the row's body with
    /// `json_set`, so every field an older or newer daemon wrote stays.
    ///
    /// Each of these writes for a connection applies only while the row is
    /// still the `generation` ([`PairedPhone::generation`]) the connection
    /// was welcomed under.
    pub(crate) fn phone_connected(
        &self,
        id: &str,
        generation: &str,
        device: &river_pilot_relay_protocol::phone::DeviceInfo,
        path: &str,
        ip: &str,
        at: &str,
    ) -> Result<()> {
        self.conn.execute(
            // A merge patch: a field given as null (an empty text, or no
            // reported address) is removed, so an empty field is always an
            // absent one.
            "UPDATE paired_phones SET body=json_patch(body,json_object('model',NULLIF(?3,''),'os',NULLIF(?4,''),'appVersion',NULLIF(?5,''),'lastPath',NULLIF(?6,''),'lastIp',NULLIF(?7,''),'lastActiveAt',?8,'lastSeenAt',?8,'reportedIp',?9)) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![
                id,
                generation,
                clean_text(&device.model),
                clean_text(&device.os),
                clean_text(&device.app_version),
                path,
                ip,
                at,
                device.reported_ip.map(|reported| reported.to_string()),
            ],
        )?;
        Ok(())
    }

    /// Records that a connection of a paired phone moved to another path.
    pub(crate) fn phone_path(
        &self,
        id: &str,
        generation: &str,
        path: &str,
        ip: &str,
        at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_phones SET body=json_patch(body,json_object('lastPath',NULLIF(?3,''),'lastIp',NULLIF(?4,''),'lastActiveAt',?5)) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation, path, ip, at],
        )?;
        Ok(())
    }

    /// Records the public address a paired phone now reports for itself, or
    /// that it reports none (which removes the one it reported before).
    pub(crate) fn phone_reported_ip(
        &self,
        id: &str,
        generation: &str,
        reported: Option<river_pilot_relay_protocol::phone::ReportedIp>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_phones SET body=json_patch(body,json_object('reportedIp',?3)) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation, reported.map(|reported| reported.to_string())],
        )?;
        Ok(())
    }

    /// Records when a paired phone's connection closed.
    pub(crate) fn phone_active(&self, id: &str, generation: &str, at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_phones SET body=json_set(body,'$.lastActiveAt',?3) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation, at],
        )?;
        Ok(())
    }

    /// Records `transport` as a paired phone's transport key. False when no
    /// phone has that id and generation, such as one revoked, or paired
    /// again, meanwhile.
    pub(crate) fn phone_transport(
        &self,
        id: &str,
        generation: &str,
        transport: &str,
    ) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let set = tx.execute(
            "UPDATE paired_phones SET body=json_set(body,'$.transportId',?3) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation, transport],
        )? > 0;
        if set {
            release_transport(&tx, id, transport)?;
        }
        tx.commit()?;
        Ok(set)
    }

    /// Renames a paired phone; `name` is cleaned already. False when no
    /// phone has that id.
    pub fn rename_phone(&self, id: &str, name: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE paired_phones SET body=json_set(body,'$.name',?2) WHERE id=?1",
            rusqlite::params![id, name],
        )? > 0)
    }

    /// Records a connection of a paired phone over `wss://` as it opens:
    /// the TCP peer's address and the time, kept in the row's body with
    /// `json_patch`, only while the row is still `generation`.
    pub(crate) fn phone_wss_connected(
        &self,
        id: &str,
        generation: &str,
        ip: &str,
        at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_phones SET body=json_patch(body,json_object('lastPath',?3,'lastIp',NULLIF(?4,''),'lastActiveAt',?5,'lastSeenAt',?5)) WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation, PATH_WSS, ip, at],
        )?;
        Ok(())
    }

    /// Unpairs a phone. False when no phone has that id.
    pub fn revoke_phone(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM paired_phones WHERE id=?1", [id])?
            > 0)
    }

    /// Deletes a paired phone's row only while it is still `generation`
    /// ([`PairedPhone::generation`]). False when it is gone or was paired
    /// again.
    pub(crate) fn revoke_pairing(&self, id: &str, generation: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM paired_phones WHERE id=?1 AND COALESCE(json_extract(body,'$.pairing'),json_extract(body,'$.pairedAt'))=?2",
            rusqlite::params![id, generation],
        )? > 0)
    }

    /// Deletes every paired phone in one statement, and says how many there
    /// were.
    pub(crate) fn revoke_every_phone(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM paired_phones", [])?)
    }
}
