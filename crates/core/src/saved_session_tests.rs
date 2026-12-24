use std::collections::BTreeMap;
use std::path::PathBuf;

use parking_lot::Mutex;

use super::*;
use crate::api_keys::{MemorySecrets, session_account_for};

static SECRETS: Mutex<BTreeMap<PathBuf, Arc<dyn Secrets>>> =
    parking_lot::const_mutex(BTreeMap::new());

/// The store a test gave for the directory `path` is in (`keys_in`), or an
/// empty one: never the real login Keychain.
pub(super) fn secrets(path: &Path) -> Arc<dyn Secrets> {
    let stores = SECRETS.lock();
    let given = stores.iter().find(|(root, _)| path.starts_with(root));
    given.map_or_else(
        || Arc::new(MemorySecrets::default()) as Arc<dyn Secrets>,
        |(_, store)| store.clone(),
    )
}

/// A store holding a new session key, used for the files under `root` until
/// it is dropped.
pub(crate) struct Keys {
    root: PathBuf,
    pub(crate) store: Arc<dyn Secrets>,
    account: String,
}

impl Drop for Keys {
    fn drop(&mut self) {
        SECRETS.lock().remove(&self.root);
    }
}

pub(crate) fn keys_in(root: &Path) -> Keys {
    keys_with(root, Arc::new(MemorySecrets::default()))
}

fn keys_with(root: &Path, store: Arc<dyn Secrets>) -> Keys {
    let account = session_account_for(&root.join("config.toml"));
    store.save(&account, &STANDARD.encode([7; 32])).unwrap();
    SECRETS.lock().insert(root.to_owned(), store.clone());
    Keys {
        root: root.to_owned(),
        store,
        account,
    }
}

impl Keys {
    /// Saves the session at `path` again, encrypted, as a later version would.
    pub(crate) fn seal(&self, path: &Path) {
        let key = STANDARD
            .decode(self.store.read(&self.account).unwrap())
            .unwrap();
        let mut text = fs_err::read(path).unwrap();
        let nonce = RandomizedNonceKey::new(&AES_256_GCM, &key)
            .unwrap()
            .seal_in_place_append_tag(bound_to(path), &mut text)
            .unwrap();
        let sealed = Sealed {
            sealed: VERSION,
            key: self.account.clone(),
            data: STANDARD.encode([nonce.as_ref().as_slice(), &text].concat()),
        };
        crate::private_file::write(path, &serde_json::to_vec(&sealed).unwrap(), "test").unwrap();
    }
}

const SESSION: &[u8] = br#"{"access_token":"plain-secret"}"#;

fn saved(root: &Path) -> PathBuf {
    let path = root.join("account.json");
    crate::private_file::write(&path, SESSION, "test").unwrap();
    path
}

fn error(path: &Path) -> String {
    let error = format!("{:#}", read(path, "test session").unwrap_err());
    assert!(!error.contains("secret"), "{error}");
    error
}

#[test]
fn both_forms_of_a_saved_session_read_the_same() {
    let root = tempfile::tempdir().unwrap();
    let keys = keys_in(root.path());
    assert_eq!(read(&root.path().join("none.json"), "test").unwrap(), None);
    let path = saved(root.path());
    assert_eq!(read(&path, "test").unwrap().unwrap(), SESSION);
    keys.seal(&path);
    let file = String::from_utf8(fs_err::read(&path).unwrap()).unwrap();
    assert!(!file.contains("plain-secret") && !file.contains("access_token"));
    assert_eq!(read(&path, "test").unwrap().unwrap(), SESSION);
}

/// The store the app uses: Windows data protection there, a private file on
/// Linux. On macOS it is the login Keychain, which a test leaves alone.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_key_is_read_from_the_store_that_holds_the_api_keys() {
    let root = tempfile::tempdir().unwrap();
    let store = crate::api_keys::SystemSecrets::for_config(&root.path().join("config.toml"));
    let keys = keys_with(root.path(), Arc::new(store));
    let path = saved(root.path());
    keys.seal(&path);
    assert_eq!(read(&path, "test").unwrap().unwrap(), SESSION);
}

#[test]
fn a_file_its_key_does_not_open_is_an_error_that_quotes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let keys = keys_in(root.path());
    let path = saved(root.path());
    keys.seal(&path);
    // Another account's file, moved here.
    let moved = root.path().join("another.json");
    let file = fs_err::read(&path).unwrap();
    crate::private_file::write(&moved, &file, "test").unwrap();
    assert!(error(&moved).contains("does not open"));

    let sealed: serde_json::Value = serde_json::from_slice(&fs_err::read(&path).unwrap()).unwrap();
    for (field, value, said) in [
        ("sealed", serde_json::json!(2), "later version"),
        (
            "key",
            serde_json::json!("key-0123-openai"),
            "no session key",
        ),
        (
            "key",
            serde_json::json!("session-01234567-key"),
            "not on this computer",
        ),
        ("data", serde_json::json!("AAAA"), "damaged"),
        ("data", serde_json::json!("not base64"), "damaged"),
        (
            "data",
            serde_json::json!(STANDARD.encode([0; 40])),
            "does not open",
        ),
    ] {
        let mut changed = sealed.clone();
        changed[field] = value;
        crate::private_file::write(&path, changed.to_string().as_bytes(), "test").unwrap();
        assert!(error(&path).contains(said), "{field}: {}", error(&path));
    }

    // A later form, whatever else it holds.
    crate::private_file::write(&path, br#"{"sealed":2,"other":"secret"}"#, "test").unwrap();
    assert!(error(&path).contains("later version"));

    crate::private_file::write(&path, sealed.to_string().as_bytes(), "test").unwrap();
    keys.store.save(&keys.account, "not a key").unwrap();
    assert!(error(&path).contains("key is damaged"));
}

#[test]
fn a_full_reset_removes_the_session_key() {
    let root = tempfile::tempdir().unwrap();
    let keys = keys_in(root.path());
    let config = root.path().join("config.toml");
    crate::api_keys::clear_for_config(keys.store.as_ref(), &config, None);
    assert_eq!(keys.store.read_optional(&keys.account).unwrap(), None);
}
