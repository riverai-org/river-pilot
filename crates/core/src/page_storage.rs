//! Single-table SQLite backing store for HTML preview `localStorage`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_PAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageScope {
    pub host: Option<String>,
    pub thread_id: String,
    pub canonical_path: String,
}

pub fn storage_key(scope: &StorageScope) -> Option<String> {
    if scope.thread_id.is_empty() || scope.canonical_path.is_empty() {
        return None;
    }
    let host = scope.host.as_deref().filter(|v| !v.is_empty());
    let encoded = serde_json::to_vec(&(host, &scope.thread_id, &scope.canonical_path)).ok()?;
    Some(hex::encode(Sha256::digest(&encoded)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    Invalid,
    QuotaExceeded,
    Db(String),
}

pub struct PageStorage {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl PageStorage {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("opening preview storage {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 2000;
             CREATE TABLE IF NOT EXISTS page_storage (
                 scope TEXT NOT NULL, thread_id TEXT NOT NULL,
                 key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key)
             );
             CREATE INDEX IF NOT EXISTS page_storage_thread_idx ON page_storage (thread_id);",
        )
        .with_context(|| format!("initializing preview storage {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            conn: Mutex::new(conn),
        })
    }

    pub fn load(&self, scope: &str) -> Result<Vec<u8>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT key, value FROM page_storage WHERE scope = ?1 ORDER BY key")?;
        let entries: BTreeMap<String, String> = stmt
            .query_map(params![scope], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(serde_json::to_vec(&entries)?)
    }

    pub fn save(
        &self,
        scope: &str,
        thread_id: &str,
        body: &[u8],
    ) -> std::result::Result<(), SaveError> {
        if scope.is_empty() || thread_id.is_empty() {
            return Err(SaveError::Invalid);
        }
        if body.len() > MAX_PAGE_BYTES {
            return Err(SaveError::QuotaExceeded);
        }
        let entries: BTreeMap<String, String> =
            serde_json::from_slice(body).map_err(|_| SaveError::Invalid)?;
        if serde_json::to_vec(&entries)
            .map_err(|_| SaveError::Invalid)?
            .len()
            > MAX_PAGE_BYTES
        {
            return Err(SaveError::QuotaExceeded);
        }
        let mut conn = self.conn.lock();
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM page_storage WHERE scope = ?1", params![scope])?;
            if !entries.is_empty() {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO page_storage (scope, thread_id, key, value) VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (k, v) in &entries {
                    stmt.execute(params![scope, thread_id, k, v])?;
                }
            }
            tx.commit()
        })()
        .map_err(|e| SaveError::Db(format!("{e:#}")))
    }

    pub fn delete_thread(&self, thread_id: &str) -> Result<()> {
        self.conn.lock().execute(
            "DELETE FROM page_storage WHERE thread_id = ?1",
            params![thread_id],
        )?;
        Ok(())
    }

    pub fn clear_all(&self) -> Result<()> {
        {
            let conn = self.conn.lock();
            conn.execute("DELETE FROM page_storage", [])?;
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
        if let Some(parent) = self.path.parent()
            && let Ok(root) =
                crate::reset_fs::Owned::resolve(parent, crate::reset_fs::home().as_deref())
        {
            let _ = crate::reset_fs::remove_owned(&root, &parent.join("page-storage"));
        }
        Ok(())
    }

    pub fn checkpoint(&self) {
        let _ = self
            .conn
            .lock()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(host: Option<&str>, thread_id: &str, canonical_path: &str) -> StorageScope {
        StorageScope {
            host: host.map(str::to_owned),
            thread_id: thread_id.to_owned(),
            canonical_path: canonical_path.to_owned(),
        }
    }

    #[test]
    fn persists_across_reopen_and_isolates_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("page-storage.sqlite");
        let k_a1 = storage_key(&scope(None, "t1", "/ws/a.html")).unwrap();
        let k_a2 = storage_key(&scope(None, "t1", "/ws/b.html")).unwrap();
        let k_b1 = storage_key(&scope(None, "t2", "/ws/a.html")).unwrap();
        let k_remote = storage_key(&scope(Some("vm-1"), "t1", "/ws/a.html")).unwrap();
        assert_ne!(k_a1, k_a2);
        assert_ne!(k_a1, k_b1);
        assert_ne!(k_a1, k_remote);
        assert_eq!(
            k_a1,
            storage_key(&scope(Some(""), "t1", "/ws/a.html")).unwrap()
        );
        assert!(storage_key(&scope(None, "", "/ws/a.html")).is_none());
        assert!(storage_key(&scope(None, "t1", "")).is_none());

        {
            let store = PageStorage::open(&db).unwrap();
            assert_eq!(store.load(&k_a1).unwrap(), b"{}");
            store
                .save(&k_a1, "t1", br#"{"open":"card-2","scrollY":"320"}"#)
                .unwrap();
            store.save(&k_a2, "t1", br#"{"tab":"summary"}"#).unwrap();
            store.save(&k_b1, "t2", br#"{"open":"card-1"}"#).unwrap();
            store.checkpoint();
        }

        let reopened = PageStorage::open(&db).unwrap();
        assert_eq!(
            reopened.load(&k_a1).unwrap(),
            br#"{"open":"card-2","scrollY":"320"}"#
        );
        assert_eq!(reopened.load(&k_a2).unwrap(), br#"{"tab":"summary"}"#);
        assert_eq!(reopened.load(&k_b1).unwrap(), br#"{"open":"card-1"}"#);
        assert_eq!(reopened.load(&k_remote).unwrap(), b"{}");

        reopened.save(&k_a1, "t1", br#"{"open":"card-3"}"#).unwrap();
        assert_eq!(reopened.load(&k_a1).unwrap(), br#"{"open":"card-3"}"#);
        reopened.save(&k_a1, "t1", b"{}").unwrap();
        assert_eq!(reopened.load(&k_a1).unwrap(), b"{}");
    }

    #[test]
    fn enforces_64kib_cap_and_rejects_invalid_json() {
        let dir = tempfile::tempdir().unwrap();
        let store = PageStorage::open(&dir.path().join("page-storage.sqlite")).unwrap();
        let key = storage_key(&scope(None, "t1", "/ws/a.html")).unwrap();

        store.save(&key, "t1", br#"{"k":"keep"}"#).unwrap();

        let huge = format!(r#"{{"big":"{}"}}"#, "x".repeat(MAX_PAGE_BYTES));
        assert_eq!(
            store.save(&key, "t1", huge.as_bytes()),
            Err(SaveError::QuotaExceeded)
        );
        assert_eq!(
            store.save(&key, "t1", br#"{"n":123}"#),
            Err(SaveError::Invalid)
        );
        assert_eq!(store.save(&key, "t1", b"[]"), Err(SaveError::Invalid));
        assert_eq!(store.save(&key, "t1", b""), Err(SaveError::Invalid));

        assert_eq!(store.load(&key).unwrap(), br#"{"k":"keep"}"#);
    }

    #[test]
    fn delete_thread_and_clear_all_erase_rows_and_legacy_dir() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("page-storage.sqlite");
        let legacy = dir.path().join("page-storage");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("index.json"), b"{}").unwrap();

        let store = PageStorage::open(&db).unwrap();
        let k_t1 = storage_key(&scope(None, "t1", "/ws/a.html")).unwrap();
        let k_t2 = storage_key(&scope(None, "t2", "/ws/a.html")).unwrap();
        store.save(&k_t1, "t1", br#"{"a":"1"}"#).unwrap();
        store.save(&k_t2, "t2", br#"{"b":"2"}"#).unwrap();

        store.delete_thread("t1").unwrap();
        assert_eq!(store.load(&k_t1).unwrap(), b"{}");
        assert_eq!(store.load(&k_t2).unwrap(), br#"{"b":"2"}"#);

        store.clear_all().unwrap();
        assert_eq!(store.load(&k_t2).unwrap(), b"{}");
        assert!(
            !legacy.exists(),
            "legacy page-storage dir should be removed"
        );
    }
}
