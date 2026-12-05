//! How a session and a dial say why they ended, from constructed values: no
//! connection, so nothing here waits on a packet QUIC may lose.

use river_pilot_net::iroh::endpoint::{ApplicationClose, ConnectionError, VarInt};

use crate::{PhoneError, session::end_of};

fn closed_with(code: u32, reason: &str) -> ConnectionError {
    ConnectionError::ApplicationClosed(ApplicationClose {
        error_code: VarInt::from_u32(code),
        reason: reason.as_bytes().to_vec().into(),
    })
}

fn too_large() -> PhoneError {
    PhoneError::unreachable("a frame from the computer was larger than this phone takes")
}

/// A close from the computer reads as exactly its code and reason token.
#[test]
fn a_close_reads_as_its_code_and_reason_token() {
    assert_eq!(
        PhoneError::of_connection(&closed_with(4001, "revoked")),
        PhoneError::Closed {
            code: 4001,
            reason: "revoked".into()
        }
    );
    assert_eq!(
        PhoneError::of_connection(&closed_with(4005, "denied")),
        PhoneError::Closed {
            code: 4005,
            reason: "denied".into()
        }
    );
    // A stateless reset, as a close that was lost becomes: a lost
    // connection, never a refusal.
    assert!(matches!(
        PhoneError::of_connection(&ConnectionError::Reset),
        PhoneError::Unreachable { .. }
    ));
}

/// What the reader recorded as it closed the connection (a frame too large)
/// is what every call says, before any `recv()`: never the phone's own close
/// read as the app's cancel.
#[test]
fn a_call_after_the_reader_closed_says_what_it_recorded() {
    assert_eq!(
        end_of(
            false,
            Some(too_large()),
            Some(&ConnectionError::LocallyClosed)
        ),
        too_large()
    );
    assert_eq!(end_of(false, Some(too_large()), None), too_large());
    // This side's close with nothing recorded is a lost connection.
    assert!(matches!(
        end_of(false, None, Some(&ConnectionError::LocallyClosed)),
        PhoneError::Unreachable { .. }
    ));
    // The session's own end is the app's cancel, whatever else.
    assert_eq!(
        end_of(
            true,
            Some(too_large()),
            Some(&ConnectionError::LocallyClosed)
        ),
        PhoneError::Cancelled
    );
    assert_eq!(
        end_of(false, None, Some(&closed_with(1013, "resync"))),
        PhoneError::Closed {
            code: 1013,
            reason: "resync".into()
        }
    );
}
