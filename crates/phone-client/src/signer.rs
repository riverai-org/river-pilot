//! The device key, held by the platform: the Secure Enclave on iOS, the
//! Keystore on Android. It authorizes every connection by signing the hello
//! over that connection's TLS exporter; it is the only thing the platform
//! is called back for.

use std::{fmt, sync::Arc};

use crate::{cancel::Cancel, error::PhoneError};

/// The phone's P-256 device key. Both methods are synchronous; the client
/// calls them in one blocking task, exactly once per hello, never under a
/// lock, and never once the object the hello is for was cancelled
/// (`Cancel::commit_to_sign`).
pub trait Signer: Send + Sync {
    /// The key's public half: an uncompressed P-256 point, 65 bytes
    /// (X9.63).
    fn public_key(&self) -> Result<Vec<u8>, SignerError>;

    /// A DER-encoded ECDSA P-256 / SHA-256 signature over `message`, which
    /// the client builds.
    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError>;
}

/// Why the device key could not answer. The reason is for logs and holds
/// no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignerError {
    /// The key is not there, or not usable now (such as a locked device).
    KeyUnavailable { reason: String },
    /// Signing failed.
    Failed { reason: String },
}

impl fmt::Display for SignerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyUnavailable { reason } => write!(f, "key unavailable: {reason}"),
            Self::Failed { reason } => write!(f, "signing failed: {reason}"),
        }
    }
}

impl std::error::Error for SignerError {}

/// The device key's public half and its signature over `message`, from one
/// blocking task, unless `cancel` was set first.
pub(crate) async fn sign_hello(
    signer: Arc<dyn Signer>,
    cancel: &Cancel,
    message: Vec<u8>,
) -> Result<(Vec<u8>, Vec<u8>), PhoneError> {
    let gate = cancel.clone();
    let signing = tokio::task::spawn_blocking(move || {
        if !gate.commit_to_sign() {
            return Err(PhoneError::Cancelled);
        }
        let failed = |error: SignerError| PhoneError::Signer {
            reason: error.to_string(),
        };
        let public_key = signer.public_key().map_err(|error| {
            gate.signed();
            failed(error)
        })?;
        // The two calls are two decisions: a cancel that lands while the
        // public key is read stops the signature.
        if gate.is_cancelled() {
            return Err(PhoneError::Cancelled);
        }
        let signature = signer.sign(message);
        gate.signed();
        Ok((public_key, signature.map_err(failed)?))
    });
    let signed = signing.await.map_err(|_| PhoneError::Signer {
        reason: "the signer did not return".into(),
    })??;
    if cancel.is_cancelled() {
        return Err(PhoneError::Cancelled);
    }
    Ok(signed)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::{Signer, SignerError, sign_hello};
    use crate::{cancel::Cancel, error::PhoneError};

    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl Signer for Counting {
        fn public_key(&self) -> Result<Vec<u8>, SignerError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![4; 65])
        }

        fn sign(&self, _message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0x30])
        }
    }

    #[tokio::test]
    async fn a_hello_whose_dial_was_cancelled_never_reaches_the_signer() {
        let signer = Arc::new(Counting::default());
        let cancel = Cancel::default();
        cancel.cancel();
        assert_eq!(
            sign_hello(signer.clone(), &cancel, b"m".to_vec()).await,
            Err(PhoneError::Cancelled)
        );
        assert_eq!(signer.0.load(Ordering::SeqCst), 0);

        let live = Cancel::default();
        assert!(
            sign_hello(signer.clone(), &live, b"m".to_vec())
                .await
                .is_ok()
        );
        assert_eq!(
            signer.0.load(Ordering::SeqCst),
            2,
            "both methods, once each"
        );
    }

    /// A signer whose public key is read only once the test lets it, and
    /// that counts its signatures.
    struct Slow {
        reading: std::sync::mpsc::SyncSender<()>,
        go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        signatures: AtomicUsize,
    }

    impl Signer for Slow {
        fn public_key(&self) -> Result<Vec<u8>, SignerError> {
            let _ = self.reading.send(());
            let _ = self.go.lock().unwrap().recv();
            Ok(vec![4; 65])
        }

        fn sign(&self, _message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
            self.signatures.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0x30])
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_while_the_public_key_is_read_stops_the_signature() {
        let (reading, read) = std::sync::mpsc::sync_channel(1);
        let (go_tx, go) = std::sync::mpsc::sync_channel(1);
        let signer = Arc::new(Slow {
            reading,
            go: std::sync::Mutex::new(go),
            signatures: AtomicUsize::new(0),
        });
        let cancel = Cancel::default();
        let signing = {
            let (signer, cancel) = (signer.clone(), cancel.clone());
            tokio::spawn(async move { sign_hello(signer, &cancel, b"m".to_vec()).await })
        };
        tokio::task::spawn_blocking(move || read.recv())
            .await
            .unwrap()
            .unwrap();
        cancel.cancel();
        go_tx.send(()).unwrap();
        assert_eq!(signing.await.unwrap(), Err(PhoneError::Cancelled));
        assert_eq!(
            signer.signatures.load(Ordering::SeqCst),
            0,
            "no signature after cancel returned"
        );
    }
}
