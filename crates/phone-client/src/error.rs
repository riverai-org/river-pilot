//! What can go wrong for a phone, in the terms its app acts on. No reason
//! ever holds a secret: a key, a code, a signature or exporter bytes.

use std::fmt;

use river_pilot_net::iroh::endpoint::ConnectionError;

/// Why a phone's call ended without its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneError {
    /// The computer closed the connection with `code`. For 4001, 4002 and
    /// 4005, `reason` is the protocol's reason token (such as `revoked`);
    /// for other codes it is free text for logs.
    Closed { code: u16, reason: String },
    /// The computer could not be reached, or the connection was lost.
    Unreachable { reason: String },
    /// The call's object was cancelled, shut down, or dropped.
    Cancelled,
    /// The computer said something this phone cannot read.
    Protocol { reason: String },
    /// The device key could not sign.
    Signer { reason: String },
    /// The app passed something that cannot be used.
    InvalidInput { reason: String },
}

impl fmt::Display for PhoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed { code, reason } => write!(f, "closed by the computer ({code}: {reason})"),
            Self::Unreachable { reason } => write!(f, "unreachable: {reason}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Protocol { reason } => write!(f, "protocol: {reason}"),
            Self::Signer { reason } => write!(f, "signer: {reason}"),
            Self::InvalidInput { reason } => write!(f, "invalid input: {reason}"),
        }
    }
}

impl std::error::Error for PhoneError {}

impl PhoneError {
    pub(crate) fn protocol(reason: impl Into<String>) -> Self {
        Self::Protocol {
            reason: reason.into(),
        }
    }

    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self::InvalidInput {
            reason: reason.into(),
        }
    }

    pub(crate) fn unreachable(reason: impl fmt::Display) -> Self {
        Self::Unreachable {
            reason: reason.to_string(),
        }
    }

    /// How a lost connection reads: the computer's close as `Closed`, this
    /// side's own close as `Cancelled`, anything else as `Unreachable`.
    pub(crate) fn of_connection(error: &ConnectionError) -> Self {
        match error {
            ConnectionError::ApplicationClosed(close) => Self::Closed {
                code: u16::try_from(close.error_code.into_inner()).unwrap_or(u16::MAX),
                reason: String::from_utf8_lossy(&close.reason).into_owned(),
            },
            ConnectionError::LocallyClosed => Self::Cancelled,
            other => Self::unreachable(other),
        }
    }
}
