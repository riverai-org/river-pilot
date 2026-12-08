//! Why a connection ends, as the QUIC application close carries it: a code
//! the phone acts on, and a reason.
//!
//! For [`CloseCode::NOT_PAIRED`], [`CloseCode::CODE_REFUSED`] and
//! [`CloseCode::REFUSED_ON_COMPUTER`] the reason is one of the
//! machine-readable tokens in [`token`], which the phone maps to its own
//! words ([`Close::token`]). Every other code's reason is free text for
//! logs, and a client decides from the code alone.

use iroh::endpoint::{ConnectionError, VarInt};

/// An application close code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CloseCode(u16);

impl CloseCode {
    /// The device is not paired with this computer, or was removed from it:
    /// the phone stops retrying and asks to pair again.
    pub const NOT_PAIRED: Self = Self(4001);
    /// The pairing code was unknown, expired or already used.
    pub const CODE_REFUSED: Self = Self(4002);
    /// The hello was malformed, did not verify, or did not come in time.
    pub const BAD_HELLO: Self = Self(4003);
    /// Phones were turned off on this computer: the phone stops retrying
    /// and says so.
    pub const PHONES_OFF: Self = Self(4004);
    /// The phone was refused on the computer ([`token::DENIED`]), or its
    /// pairing code was presented by two phones ([`token::LEAKED`]).
    pub const REFUSED_ON_COMPUTER: Self = Self(4005);
    /// The daemon is restarting or updating: the phone dials again at once,
    /// with no backoff.
    pub const RESTARTING: Self = Self(4006);
    /// Sent by the phone, not the computer: the phone ended its own wait
    /// for Allow. The computer ends that attempt and closes its code, as
    /// Deny does; a connection that only drops keeps its attempt, for the
    /// phone to come back to.
    pub const CANCELLED: Self = Self(4007);
    /// The computer is not allowed to reach this daemon's `river-pilot/ssh/1`
    /// tunnel, or was disallowed.
    pub const REVOKED: Self = Self(4008);
    /// The computer may reach this daemon's `river-pilot/ssh/1` tunnel but
    /// was not granted native `river-pilot/link/1` links, or that grant was
    /// withdrawn: it links through `river-pilot/ssh/1` instead.
    pub const NOT_LINKED: Self = Self(4009);
    /// Try again later: the phone retries on its usual backoff. Given when
    /// a pool of connections waiting for their hello is full.
    pub const RETRY: Self = Self(1011);
    /// The phone fell behind or was replaced by a newer connection: it
    /// reconnects and resyncs.
    pub const RESYNC: Self = Self(1013);

    pub const fn new(code: u16) -> Self {
        Self(code)
    }

    pub const fn get(self) -> u16 {
        self.0
    }

    /// Whether this code's reason is one of the [`token`]s.
    pub fn carries_token(self) -> bool {
        matches!(
            self,
            Self::NOT_PAIRED | Self::CODE_REFUSED | Self::REFUSED_ON_COMPUTER
        )
    }

    pub fn var_int(self) -> VarInt {
        VarInt::from(u32::from(self.0))
    }

    /// The code a closed connection carries, when its peer, or this side,
    /// closed it with an application code that fits one.
    pub fn of(error: &ConnectionError) -> Option<Self> {
        match error {
            ConnectionError::ApplicationClosed(close) => {
                u16::try_from(close.error_code.into_inner()).ok().map(Self)
            }
            _ => None,
        }
    }
}

/// The reason tokens of the codes that carry one ([`CloseCode::carries_token`]).
pub mod token {
    /// 4001: this phone was removed on the computer.
    pub const REVOKED: &str = "revoked";
    /// 4001: the computer's connection key was reset, unpairing every phone.
    pub const RESET: &str = "reset";
    /// 4002: the pairing code expired before it was used or allowed.
    pub const EXPIRED: &str = "expired";
    /// 4002: the pairing code was already used, by another phone.
    pub const USED: &str = "used";
    /// 4002: no such pairing code.
    pub const UNKNOWN: &str = "unknown";
    /// 4005: Deny was clicked, or the pairing sheet was closed.
    pub const DENIED: &str = "denied";
    /// 4005: two phones presented the code; it may have been seen by someone
    /// else, and is closed.
    pub const LEAKED: &str = "leaked";

    /// The tokens a code may carry.
    pub fn of(code: super::CloseCode) -> &'static [&'static str] {
        match code {
            super::CloseCode::NOT_PAIRED => &[REVOKED, RESET],
            super::CloseCode::CODE_REFUSED => &[EXPIRED, USED, UNKNOWN],
            super::CloseCode::REFUSED_ON_COMPUTER => &[DENIED, LEAKED],
            _ => &[],
        }
    }
}

/// A close: its code, and its reason: a [`token`] for the codes that carry
/// one, free text for logs otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Close {
    pub code: CloseCode,
    pub reason: String,
}

impl Close {
    pub fn new(code: CloseCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }

    /// The daemon is going away for a restart or an update.
    pub fn restarting() -> Self {
        Self::new(CloseCode::RESTARTING, "restarting")
    }

    /// The reason as a [`token`], when this code carries one and the
    /// reason is one of its tokens.
    pub fn token(&self) -> Option<&'static str> {
        token::of(self.code)
            .iter()
            .copied()
            .find(|token| *token == self.reason)
    }

    /// The close a closed connection carries, when its peer, or this side,
    /// closed it with an application code that fits one.
    pub fn of(error: &ConnectionError) -> Option<Self> {
        match error {
            ConnectionError::ApplicationClosed(close) => Some(Self {
                code: CloseCode(u16::try_from(close.error_code.into_inner()).ok()?),
                reason: String::from_utf8_lossy(&close.reason).into_owned(),
            }),
            _ => None,
        }
    }

    /// Ends `connection` with this close.
    pub fn apply(&self, connection: &iroh::endpoint::Connection) {
        connection.close(self.code.var_int(), self.reason.as_bytes());
    }
}
