//! The ephemeral ES256 key River Pilot proves itself with to an emulator that checks JWTs
//! (`grpc.jwks` in its discovery file).
//!
//! The private key lives in memory only: it is made here, handed to the signer, and never
//! written or logged. Its public half goes into the emulator's `grpc.jwks` folder as a JWK,
//! written through a staging file and one rename (`private_file::write`), and is removed when the
//! key is dropped. The file's name marks it as River Pilot's and carries the writing process's pid,
//! `river-pilot-<pid>-<32 hex digits>.jwk`, and its key id is that name's stem, so a file a River Pilot that
//! crashed left behind is told apart from every other: the next registration in that folder
//! removes it once that pid is gone, and touches nothing else.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::simulator::{Cancel, Error, Result};

/// How long a registration waits for the emulator to list the new key as active; past it, it
/// goes on, since some emulators take a key up only at its first use.
/// Confirmed by the maintainer, Nov 30, 2026.
const JWK_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a registration looks at the emulator's active-key file.
/// Confirmed by the maintainer, Nov 30, 2026.
const JWK_ACTIVATION_POLL: Duration = Duration::from_millis(25);

/// How long each signed JWT holds.
/// Confirmed by the maintainer, Nov 30, 2026.
const JWT_LIFETIME: Duration = Duration::from_secs(300);

/// Clock-skew tolerance: each JWT's `iat` is backdated this far, inside its lifetime.
const ISSUED_SKEW: Duration = Duration::from_secs(10);

/// The largest leftover key file a sweep reads. A real JWK is about 200 bytes; a larger
/// candidate is skipped and kept, so the cap only narrows what a cleanup may remove.
const LEFTOVER_CAP: u64 = 64 * 1024;

/// What every key file and key id River Pilot writes starts with.
const PREFIX: &str = "river-pilot-";

/// Names the file in errors.
const LABEL: &str = "emulator JWK";

/// The members of the one key in a JWK file River Pilot writes, and nothing else.
const MEMBERS: [&str; 7] = ["kty", "crv", "alg", "use", "kid", "x", "y"];

/// A key registered with one emulator. Holds the private key, so it has no `Debug`; dropping it
/// removes its public file.
pub(crate) struct JwkAuth {
    kid: String,
    key: EncodingKey,
    file: PathBuf,
}

impl Drop for JwkAuth {
    fn drop(&mut self) {
        if let Err(error) = crate::private_file::remove(&self.file, LABEL) {
            tracing::debug!(
                error = format!("{error:#}"),
                path = %self.file.display(),
                "could not remove the emulator JWK"
            );
        }
    }
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    iss: &'static str,
    aud: [&'a str; 1],
    iat: u64,
    exp: u64,
}

impl JwkAuth {
    /// The file the public key went into.
    #[cfg(test)]
    pub(crate) fn file(&self) -> &Path {
        &self.file
    }

    /// A JWT for one call to `method_path`.
    pub(crate) fn sign(&self, method_path: &str) -> Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut header = Header::new(Algorithm::ES256);
        // No type header: the emulator's validator refuses a token that has one.
        header.typ = None;
        header.kid = Some(self.kid.clone());
        // `emulator_access.json` grants `iss: "android-studio"` access to EmulatorController/*.
        let claims = JwtClaims {
            iss: "android-studio",
            aud: [method_path],
            iat: now.saturating_sub(ISSUED_SKEW.as_secs()),
            exp: now + JWT_LIFETIME.as_secs(),
        };
        jsonwebtoken::encode(&header, &claims, &self.key)
            .map_err(|error| Error::Framework(format!("signing Android emulator JWT: {error}")))
    }
}

/// Makes a new key and registers its public half in `jwks_dir`, then waits a moment for the
/// emulator to list it in `active`.
pub(crate) fn register(jwks_dir: &Path, active: Option<&Path>, cancel: &Cancel) -> Result<JwkAuth> {
    cancel.check()?;
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
        .map_err(|_| Error::Framework("generating an ephemeral Android gRPC key failed".into()))?;
    register_key(jwks_dir, active, &pair, cancel)
}

/// `register`, with the key given.
pub(crate) fn register_key(
    jwks_dir: &Path,
    active: Option<&Path>,
    pair: &EcdsaKeyPair,
    cancel: &Cancel,
) -> Result<JwkAuth> {
    cancel.check()?;
    sweep_leftovers(jwks_dir, super::pid_gone);
    let pkcs8 = pair
        .to_pkcs8v1()
        .map_err(|_| Error::Framework("encoding the ephemeral Android gRPC key failed".into()))?;
    let key = EncodingKey::from_ec_der(pkcs8.as_ref());
    // The uncompressed point: 0x04, then X and Y.
    let (x, y) = match pair.public_key().as_ref() {
        [0x04, point @ ..] if point.len() == 64 => point.split_at(32),
        _ => {
            return Err(Error::Framework(
                "the ephemeral Android gRPC key has no uncompressed P-256 point".into(),
            ));
        }
    };
    let kid = format!("{PREFIX}{}-{}", std::process::id(), Uuid::new_v4().simple());
    let file = jwks_dir.join(format!("{kid}.jwk"));
    let bytes = serde_json::to_vec(&public_jwk(&kid, x, y))
        .map_err(|error| Error::Framework(format!("serializing the emulator JWK: {error}")))?;
    if let Err(error) = crate::private_file::write(&file, &bytes, LABEL) {
        // A write can fail after its rename put the file in place; the name is this key's own,
        // so whatever is there is removed.
        if let Err(removing) = crate::private_file::remove(&file, LABEL) {
            tracing::debug!(
                error = format!("{removing:#}"),
                path = %file.display(),
                "could not remove the emulator JWK a failed write left"
            );
        }
        return Err(Error::Framework(format!(
            "writing the emulator JWK in {}: {error:#}",
            jwks_dir.display()
        )));
    }
    // From here on a failure or a cancel drops it, which removes the file.
    let auth = JwkAuth { kid, key, file };
    if let Some(active) = active {
        let deadline = Instant::now() + JWK_ACTIVATION_TIMEOUT;
        while Instant::now() < deadline {
            cancel.check()?;
            if let Ok(contents) = std::fs::read_to_string(active)
                && contents.contains(&auth.kid)
            {
                return Ok(auth);
            }
            cancel.sleep(JWK_ACTIVATION_POLL)?;
        }
        tracing::debug!(
            kid = %auth.kid,
            path = %active.display(),
            "the emulator did not list its new JWK as active in time; going on"
        );
    }
    Ok(auth)
}

/// The JWK set River Pilot writes for one public key: no private member.
fn public_jwk(kid: &str, x: &[u8], y: &[u8]) -> Value {
    serde_json::json!({
        "keys": [{
            "kty": "EC",
            "crv": "P-256",
            "alg": "ES256",
            "use": "sig",
            "kid": kid,
            "x": URL_SAFE_NO_PAD.encode(x),
            "y": URL_SAFE_NO_PAD.encode(y),
        }]
    })
}

/// Removes from `dir` the key files a River Pilot process left behind when it ended without dropping
/// them: only a regular file whose name is one River Pilot gives a key file or its staging file, whose
/// writer `gone` says has exited (never this process), which is no larger than `LEFTOVER_CAP`,
/// and which holds the public JWK River Pilot writes under that name. Anything else in the folder
/// stays.
pub(crate) fn sweep_leftovers(dir: &Path, gone: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let own = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, kid)) = name.to_str().and_then(leftover_name) else {
            continue;
        };
        if pid == own || !gone(pid) {
            continue;
        }
        let path = entry.path();
        if !std::fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= LEFTOVER_CAP)
        {
            continue;
        }
        let Some(bytes) = read_capped(&path) else {
            continue;
        };
        if !holds_public_jwk(&bytes, kid) {
            continue;
        }
        if let Err(error) = crate::private_file::remove(&path, LABEL) {
            tracing::debug!(
                error = format!("{error:#}"),
                path = %path.display(),
                "could not remove an emulator JWK a River Pilot that ended left behind"
            );
        }
    }
}

/// The file's contents, read without following a link, unless it holds more than
/// `LEFTOVER_CAP` bytes by the time it is read.
fn read_capped(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    #[cfg(windows)]
    let file =
        river_pilot_installer::ipc::open_disk_file_nofollow(path, true, false, false).ok()?;
    #[cfg(not(windows))]
    let file = {
        let mut open = std::fs::OpenOptions::new();
        open.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        open.open(path).ok()?
    };
    let mut bytes = Vec::new();
    file.take(LEFTOVER_CAP + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= LEFTOVER_CAP).then_some(bytes)
}

/// The writer's pid and the key id in a name River Pilot gives a key file,
/// `river-pilot-<pid>-<32 hex digits>.jwk`, or its staging file beside it,
/// `river-pilot-<pid>-<32 hex digits>.<uuid>.tmp` (`private_file::write`).
pub(crate) fn leftover_name(name: &str) -> Option<(u32, &str)> {
    let kid = match name.strip_suffix(".jwk") {
        Some(kid) => kid,
        None => {
            let (kid, staging) = name.strip_suffix(".tmp")?.split_once('.')?;
            Uuid::try_parse(staging).ok()?;
            kid
        }
    };
    let (pid, id) = kid.strip_prefix(PREFIX)?.split_once('-')?;
    let digits = !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit());
    let hex = id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !digits || !hex {
        return None;
    }
    let pid: u32 = pid.parse().ok()?;
    (pid > 0).then_some((pid, kid))
}

/// Whether `bytes` are the JWK set River Pilot writes for key `kid`, exactly: one P-256 public key
/// under that id, with the members River Pilot gives it and no other.
pub(crate) fn holds_public_jwk(bytes: &[u8], kid: &str) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some(set) = value.as_object().filter(|set| set.len() == 1) else {
        return false;
    };
    let Some([key]) = set.get("keys").and_then(Value::as_array).map(Vec::as_slice) else {
        return false;
    };
    let Some(key) = key.as_object() else {
        return false;
    };
    let coordinate = |name: &str| {
        key.get(name)
            .and_then(Value::as_str)
            .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
            .is_some_and(|bytes| bytes.len() == 32)
    };
    key.len() == MEMBERS.len()
        && MEMBERS.iter().all(|member| key.contains_key(*member))
        && key.get("kty").and_then(Value::as_str) == Some("EC")
        && key.get("crv").and_then(Value::as_str) == Some("P-256")
        && key.get("alg").and_then(Value::as_str) == Some("ES256")
        && key.get("use").and_then(Value::as_str) == Some("sig")
        && key.get("kid").and_then(Value::as_str) == Some(kid)
        && coordinate("x")
        && coordinate("y")
}
