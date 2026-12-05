//! Pairing over Iroh: a phone that presents a pairing code waits for Allow
//! on the computer, for the exact attempt the computer's prompt shows.
//!
//! - **One attempt per code.** The first phone to present an open code
//!   makes it wait as an attempt, tied to that phone's device key and named
//!   by an id the Allow must give back, so a click on a stale prompt does
//!   nothing.
//! - **Reattaching.** The same device key presenting the code again (the
//!   phone locked, or moved networks, and dialled again) replaces the
//!   attempt with a new one: its digits belong to the new connection, and
//!   the prompt changes with them.
//! - **A leaked code.** Another device key presenting a code that waits
//!   ends both attempts: both phones are refused as [`LEAKED`] and the code
//!   closes, since someone else may have seen it.
//! - **Allow** pairs the phone, unless the code expired by then (checked as
//!   Allow is clicked; there is no timer). The phone that was allowed may
//!   present the code again until it would have expired, and is welcomed;
//!   any other key is told the code was [`USED`].
//! - **Deny**, or closing the sheet, refuses the phone as [`DENIED`] and
//!   closes the code. Turning phones off ends every attempt.
//! - **The phone cancelling** (closing with [`CloseCode::CANCELLED`]) ends
//!   its attempt and closes the code too, which then answers [`EXPIRED`].
//!   A connection that only drops keeps its attempt, for the phone to come
//!   back to.
//!
//! Revoking a phone ([`revoke`]) deletes its row, forgets its transport
//! key, and ends any attempt of its device key. Nothing else changes: no
//! key is shared between phones, or between a phone and the computer.

use std::{collections::HashMap, time::Instant};

use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use river_pilot_net::{
    CloseCode,
    close::token::{DENIED, EXPIRED, LEAKED, RESET, REVOKED, UNKNOWN, USED},
};
use river_pilot_relay_protocol::{
    direct::{CLOSE_CODE_REFUSED, CLOSE_NOT_PAIRED, CODE_BYTES, Platform},
    phone::DeviceInfo,
};
use tokio::sync::oneshot;
use tracing::warn;

use crate::{
    phone_pairing::{OfferState, Offers, PairedPhone, Refusal, clean_name, clean_text, sha256},
    store::Store,
};

/// What a phone presenting a code says about itself, checked before: its
/// device key verified the hello's signature over this connection.
#[derive(Clone, Debug)]
pub struct AttemptInfo {
    /// [`crate::phone_pairing::device_id`] of `public_key`.
    pub device: String,
    /// The uncompressed P-256 point.
    pub public_key: Vec<u8>,
    pub name: String,
    pub platform: Platform,
    pub info: DeviceInfo,
    /// This connection's six digits.
    pub digits: String,
    /// This connection's transport key (endpoint id).
    pub transport: String,
}

/// A pairing waiting for Allow.
pub(crate) struct Attempt {
    pub(crate) id: String,
    pub(crate) info: AttemptInfo,
    decide: oneshot::Sender<Decision>,
}

impl Attempt {
    /// Ends the attempt with `refusal`, for the connection waiting on it.
    pub(crate) fn refuse(self, refusal: Refusal) {
        let _ = self.decide.send(Decision::Refused(refusal));
    }

    pub(crate) fn state(&self, remaining: u64) -> OfferState {
        OfferState::AwaitingApproval {
            attempt: self.id.clone(),
            name: clean_name(&self.info.name, self.info.platform),
            platform: self.info.platform,
            model: clean_text(&self.info.info.model),
            os: clean_text(&self.info.info.os),
            app_version: clean_text(&self.info.info.app_version),
            digits: self.info.digits.clone(),
            remaining,
        }
    }
}

/// A code that was allowed, until it would have expired.
pub(crate) struct Allowed {
    pub(crate) hash: [u8; 32],
    pub(crate) device: String,
    pub(crate) expires: Instant,
}

/// How an attempt ended, for the connection waiting on it.
#[derive(Debug)]
pub enum Decision {
    Allowed(Box<PairedPhone>),
    Refused(Refusal),
}

/// What presenting a code led to.
#[derive(Debug)]
pub enum Claimed {
    /// It waits for Allow as `attempt`; `decision` says how it ended.
    Waiting {
        attempt: String,
        decision: oneshot::Receiver<Decision>,
    },
    /// The code was allowed for this device key already, and the phone is
    /// paired: it is welcomed again.
    Paired(Box<PairedPhone>),
}

/// Why an Allow did nothing.
#[derive(Debug)]
pub enum AllowError {
    /// It answered an attempt that is no longer the one waiting.
    Stale,
    /// The code expired before the Allow; the phone was refused and the
    /// code closed.
    Expired,
    /// Pairing failed; the phone was asked to try again.
    Failed(anyhow::Error),
}

pub(crate) fn denied() -> Refusal {
    Refusal::new(CloseCode::REFUSED_ON_COMPUTER.get(), DENIED)
}

pub(crate) fn leaked() -> Refusal {
    Refusal::new(CloseCode::REFUSED_ON_COMPUTER.get(), LEAKED)
}

pub(crate) fn refused_code(token: &'static str) -> Refusal {
    Refusal::new(CLOSE_CODE_REFUSED, token)
}

pub(crate) fn revoked() -> Refusal {
    Refusal::new(CLOSE_NOT_PAIRED, REVOKED)
}

/// Refused as replaced: the same phone reattached on a newer connection.
fn replaced() -> Refusal {
    Refusal::new(CloseCode::RETRY.get(), "replaced")
}

fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Offers {
    /// Presents `code` for the phone `info` describes. The caller checked
    /// the hello's signature, and holds the store lock.
    pub fn claim(&self, store: &Store, code: &str, info: AttemptInfo) -> Result<Claimed, Refusal> {
        let Some(code) = URL_SAFE_NO_PAD
            .decode(code.trim_end_matches('='))
            .ok()
            .filter(|code| code.len() == CODE_BYTES)
        else {
            return Err(refused_code(UNKNOWN));
        };
        let hash = sha256(&code);
        let same = |other: &[u8; 32]| {
            aws_lc_rs::constant_time::verify_slices_are_equal(other, &hash).is_ok()
        };
        let now = Instant::now();
        let mut inner = self.inner.lock();
        inner.prune(now);
        if let Some(index) = inner.open.iter().position(|offer| same(&offer.hash)) {
            let waiting_device = inner.open[index]
                .waiting
                .as_ref()
                .map(|attempt| attempt.info.device.clone());
            match waiting_device {
                Some(device) if device != info.device => {
                    // A second phone: the code may have been seen by
                    // someone else. Both attempts end; the code closes.
                    let offer = inner.open.remove(index);
                    inner.close(offer, OfferState::Leaked, LEAKED, Some(leaked()), now);
                    return Err(leaked());
                }
                waiting => {
                    let (decide, decision) = oneshot::channel();
                    let attempt = Attempt {
                        id: uuid::Uuid::new_v4().to_string(),
                        info,
                        decide,
                    };
                    let id = attempt.id.clone();
                    if let Some(previous) = inner.open[index].waiting.replace(attempt) {
                        debug_assert!(waiting.is_some());
                        previous.refuse(replaced());
                    }
                    return Ok(Claimed::Waiting {
                        attempt: id,
                        decision,
                    });
                }
            }
        }
        if let Some(allowed) = inner.allowed.iter().find(|allowed| same(&allowed.hash)) {
            if allowed.device != info.device {
                return Err(refused_code(USED));
            }
            drop(inner);
            let phone = store.paired_phone(&info.device).map_err(|error| {
                tracing::warn!(error = %format!("{error:#}"), "reading a paired phone");
                Refusal::new(crate::phone_pairing::CLOSE_INTERNAL, "retry")
            })?;
            return phone
                .filter(|phone| {
                    URL_SAFE_NO_PAD
                        .decode(&phone.public_key)
                        .is_ok_and(|key| key == info.public_key)
                })
                .map(|phone| Claimed::Paired(Box::new(phone)))
                .ok_or_else(|| refused_code(USED));
        }
        let token = inner
            .closed
            .iter()
            .rev()
            .find(|(closed, _, _)| same(closed))
            .map_or(UNKNOWN, |(_, token, _)| *token);
        Err(match token {
            LEAKED => leaked(),
            DENIED => denied(),
            token => refused_code(token),
        })
    }

    /// Allows `attempt`: pairs its phone, unless the attempt is no longer
    /// the one waiting, or its code expired. The caller holds the store
    /// lock.
    pub fn allow(
        &self,
        store: &Store,
        transports: &Transports,
        attempt: &str,
    ) -> std::result::Result<PairedPhone, AllowError> {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let Some(index) = inner.open.iter().position(|offer| {
            offer
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.id == attempt)
        }) else {
            return Err(AllowError::Stale);
        };
        let offer = inner.open.remove(index);
        if offer.expires <= now {
            inner.close(
                offer,
                OfferState::Expired,
                EXPIRED,
                Some(refused_code(EXPIRED)),
                now,
            );
            return Err(AllowError::Expired);
        }
        let Some(waiting) = offer.waiting else {
            return Err(AllowError::Stale);
        };
        let at = now_text();
        let info = &waiting.info;
        let non_empty = |text: &str| {
            let text = clean_text(text);
            (!text.is_empty()).then_some(text)
        };
        let phone = PairedPhone {
            id: info.device.clone(),
            name: clean_name(&info.name, info.platform),
            platform: info.platform,
            public_key: URL_SAFE_NO_PAD.encode(&info.public_key),
            paired_at: at.clone(),
            last_seen_at: Some(at.clone()),
            transport_id: Some(info.transport.clone()),
            model: non_empty(&info.info.model),
            os: non_empty(&info.info.os),
            app_version: non_empty(&info.info.app_version),
            reported_ip: info.info.reported_ip,
            last_active_at: Some(at),
            pairing: Some(uuid::Uuid::new_v4().to_string()),
            ..PairedPhone::default()
        };
        if let Err(error) = store.pair_phone(&phone) {
            inner.settled.insert(offer.id, (OfferState::Closed, now));
            inner.closed.push((offer.hash, UNKNOWN, now));
            waiting.refuse(Refusal::new(crate::phone_pairing::CLOSE_INTERNAL, "retry"));
            return Err(AllowError::Failed(error));
        }
        transports.register(&phone.id, &info.transport);
        inner.settled.insert(
            offer.id,
            (
                OfferState::Paired {
                    device: phone.id.clone(),
                    name: phone.name.clone(),
                },
                now,
            ),
        );
        inner.allowed.push(Allowed {
            hash: offer.hash,
            device: phone.id.clone(),
            expires: offer.expires,
        });
        let _ = waiting
            .decide
            .send(Decision::Allowed(Box::new(phone.clone())));
        Ok(phone)
    }

    /// Whether `attempt` waits for Allow now.
    pub fn is_waiting(&self, attempt: &str) -> bool {
        self.inner.lock().open.iter().any(|offer| {
            offer
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.id == attempt)
        })
    }

    /// Denies `attempt`: refuses its phone and closes its code. False when
    /// it is no longer the attempt waiting, and nothing changed.
    pub fn deny(&self, attempt: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let Some(index) = inner.open.iter().position(|offer| {
            offer
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.id == attempt)
        }) else {
            return false;
        };
        let offer = inner.open.remove(index);
        inner.close(offer, OfferState::Denied, DENIED, Some(denied()), now);
        true
    }

    /// Ends `attempt` because its phone cancelled (closing with
    /// [`CloseCode::CANCELLED`]): closes its code, as Deny does. The code
    /// then answers `expired`, so a phone that shows it again is told to
    /// get a new one. False when it is no longer the attempt waiting, and
    /// nothing changed.
    pub fn cancelled_by_phone(&self, attempt: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let Some(index) = inner.open.iter().position(|offer| {
            offer
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.id == attempt)
        }) else {
            return false;
        };
        let offer = inner.open.remove(index);
        inner.close(
            offer,
            OfferState::Cancelled,
            EXPIRED,
            Some(refused_code(EXPIRED)),
            now,
        );
        true
    }

    /// Ends every attempt of `device` with `refusal`, closing its codes.
    pub fn end_attempts_of(&self, device: &str, refusal: &Refusal) {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        let (ended, kept): (Vec<_>, Vec<_>) = inner.open.drain(..).partition(|offer| {
            offer
                .waiting
                .as_ref()
                .is_some_and(|waiting| waiting.info.device == device)
        });
        inner.open = kept;
        for offer in ended {
            inner.close(
                offer,
                OfferState::Closed,
                UNKNOWN,
                Some(refusal.clone()),
                now,
            );
        }
        inner.allowed.retain(|allowed| allowed.device != device);
    }
}

/// Which paired phone each known transport key belongs to, in memory, so
/// the handshake can sort a connection without reading the store. Kept in
/// step with `paired_phones` by the code that changes either, under the
/// store lock.
#[derive(Default)]
pub struct Transports {
    by_transport: Mutex<HashMap<String, String>>,
}

impl Transports {
    /// Replaces what this holds with the transport keys `store`'s paired
    /// phones registered, for the daemon's one index as its phones' thread
    /// starts.
    pub fn load_into(&self, store: &Store) -> Result<()> {
        let loaded = Self::load(store)?;
        *self.by_transport.lock() = std::mem::take(&mut *loaded.by_transport.lock());
        Ok(())
    }

    /// Clears all registered transport keys between in-process tests.
    #[cfg(test)]
    pub(crate) fn reset_for_test(&self) {
        self.by_transport.lock().clear();
    }

    /// The transport keys `store`'s paired phones registered.
    pub fn load(store: &Store) -> Result<Self> {
        let by_transport = store
            .paired_phones()?
            .into_iter()
            .filter_map(|phone| phone.transport_id.map(|transport| (transport, phone.id)))
            .collect();
        Ok(Self {
            by_transport: Mutex::new(by_transport),
        })
    }

    /// Whether `transport` is a paired phone's transport key.
    pub fn knows(&self, transport: &str) -> bool {
        self.by_transport.lock().contains_key(transport)
    }

    /// The paired phone `transport` belongs to.
    pub fn device(&self, transport: &str) -> Option<String> {
        self.by_transport.lock().get(transport).cloned()
    }

    /// Makes `transport` the transport key of `device`, in place of any it
    /// had; the device it was taken from, when another held it.
    ///
    /// Taking another device's transport key needs that key's secret, so it
    /// is the same phone under a new device key (an app reinstalled with its
    /// transport key kept) far more often than anything else. It goes ahead,
    /// since refusing would leave that phone unable to register, and is
    /// logged, so two phones that share a transport key show up.
    pub fn register(&self, device: &str, transport: &str) -> Option<String> {
        let mut by_transport = self.by_transport.lock();
        by_transport.retain(|_, owner| owner != device);
        let moved = by_transport
            .insert(transport.to_owned(), device.to_owned())
            .filter(|previous| previous != device);
        if let Some(previous) = &moved {
            warn!(
                from = %previous,
                to = %device,
                "a transport key moved from one paired phone to another"
            );
        }
        moved
    }

    /// Forgets `device`'s transport key.
    pub fn forget(&self, device: &str) {
        self.by_transport.lock().retain(|_, owner| owner != device);
    }

    /// Forgets every transport key.
    pub fn clear(&self) {
        self.by_transport.lock().clear();
    }
}

/// Revokes one phone, in order: one statement deletes its row, so no hello
/// with its key is accepted on either path from then on; its transport key
/// is forgotten, so its connections wait with strangers; any attempt of its
/// device key ends. The caller holds the store lock, then closes the
/// phone's connections. False when no phone has that id; its attempts and
/// transport key are dropped all the same.
pub fn revoke(
    store: &Store,
    offers: &Offers,
    transports: &Transports,
    device: &str,
) -> Result<bool> {
    let removed = store.revoke_phone(device)?;
    transports.forget(device);
    offers.end_attempts_of(device, &revoked());
    Ok(removed)
}

/// Unpairs a phone at its own request (`unpair`, sent as the phone forgets
/// this computer), but only the pairing its connection was welcomed under,
/// `generation`: a call left over from before the phone paired again does
/// nothing. Its transport key goes with the row. A pairing attempt of the
/// same device key is left alone: that is the phone pairing again. The
/// caller holds the store lock, then closes that pairing's connections.
/// False when that pairing is gone.
pub fn unpair(
    store: &Store,
    transports: &Transports,
    device: &str,
    generation: &str,
) -> Result<bool> {
    let removed = store.revoke_pairing(device, generation)?;
    if removed {
        transports.forget(device);
    }
    Ok(removed)
}

/// Unpairs every phone, in the same order as [`revoke`]: one statement
/// deletes every row, every transport key is forgotten, and every open code
/// closes, refusing a pairing that waits for Allow with 4001 and `token`, as
/// turning phones off would. `token` is [`REVOKED`] for Unpair every phone
/// and [`RESET`] for Reset connection key. The caller holds the store lock,
/// then closes every phone's connections. Says how many rows went.
pub fn revoke_all(
    store: &Store,
    offers: &Offers,
    transports: &Transports,
    token: &'static str,
) -> Result<usize> {
    debug_assert!(token == REVOKED || token == RESET);
    let removed = store.revoke_every_phone()?;
    transports.clear();
    offers.clear_with(&Refusal::new(CLOSE_NOT_PAIRED, token));
    Ok(removed)
}
