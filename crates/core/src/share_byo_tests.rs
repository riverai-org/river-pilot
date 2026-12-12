use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
};
use uuid::Uuid;

use crate::{
    action::Actor,
    api_keys::{MemorySecrets, Secrets, account_for, clear_for_config, share_account_for},
    app::{Core, Events, Install, NoopPlatform, State},
    artifact_shares::{
        PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS, PreUploadError, ShareAudienceKind, ShareError,
        ShareProvider, ShareRevoke, ShareState, ShareTargetKind, ShareUpload,
        UNSUPPORTED_BINARY_SHARE_ERROR, UploadGraceActiveError, get_share,
    },
    config::Config,
    model::Workspace,
    session::{Request, handle},
    share_byo::{
        HttpByoShareProvider, HttpProviderConfig, MAX_PROVIDER_ID_LEN, MAX_RESPONSE_BYTES,
        OutstandingSharesError, ProviderEntry, ShareProvidersFile, build_auth_value,
        delete_provider, ensure_not_reserved, has_outstanding_shares, outstanding_shares_error,
        read_secret, save_provider, secret_account, validate_url,
    },
    store::Store,
};

fn write_private(path: &Path, text: &str) -> Result<()> {
    crate::private_file::write(path, text.as_bytes(), "test share providers")
}

fn http_cfg(id: &str, url: &str) -> HttpProviderConfig {
    HttpProviderConfig {
        id: id.into(),
        label: format!("Server {id}"),
        url: url.into(),
        auth_header: "Authorization".into(),
        auth_scheme: "Bearer".into(),
        auth_gated: false,
        audience_label: None,
        extra: toml::Table::new(),
    }
}

fn insert_share_row(
    store: &Store,
    id: &str,
    provider: &str,
    state: &str,
    upload_uncertain: i64,
    upload_in_flight: i64,
) -> Result<()> {
    store.conn.execute(
        "INSERT INTO artifact_shares(\
            id, host, provider, source_key, target_kind, target_ref, \
            title, audience_kind, state, updated_at, upload_uncertain, upload_in_flight\
         ) VALUES (?1, 'local', ?2, 'src-1', 'file', 'note.md', 'Note', 'anyone_with_link', ?3, \
            '2026-01-01T00:00:00Z', ?4, ?5)",
        rusqlite::params![id, provider, state, upload_uncertain, upload_in_flight],
    )?;
    Ok(())
}

#[derive(Default)]
struct FlakySecrets {
    inner: MemorySecrets,
    fail_delete: AtomicBool,
    fail_read: AtomicBool,
}

impl Secrets for FlakySecrets {
    fn save(&self, account: &str, key: &str) -> Result<()> {
        self.inner.save(account, key)
    }

    fn read(&self, account: &str) -> Result<String> {
        if self.fail_read.load(Ordering::SeqCst) {
            bail!("simulated keychain read lock");
        }
        self.inner.read(account)
    }

    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        if self.fail_read.load(Ordering::SeqCst) {
            bail!("simulated keychain read lock");
        }
        self.inner.read_optional(account)
    }

    fn delete(&self, account: &str) -> Result<()> {
        if self.fail_delete.load(Ordering::SeqCst) {
            bail!("simulated keychain delete failure");
        }
        self.inner.delete(account)
    }
}

// ---------------------------------------------------------------------------
// 1. Disjoint secret account namespace: model provider `"share-foo"` and BYO
//    share provider `"foo"` never collide on save, read, or delete.
// ---------------------------------------------------------------------------

#[test]
fn secret_namespace_is_disjoint_from_model_provider_api_keys() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let store = Store::open(dir.path())?;
    let secrets = MemorySecrets::default();

    let model_acct = account_for(&config, "share-foo");
    let share_acct = share_account_for(&config, "foo");
    assert_eq!(share_acct, secret_account(&config, "foo"));
    assert_ne!(model_acct, share_acct);
    assert!(model_acct.starts_with("key-"));
    assert!(share_acct.starts_with("share-"));

    secrets.save(&model_acct, "model-api-key-123")?;
    let cfg = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("foo", "https://share.example.test"),
        Some("share-token-456"),
    )?;
    assert_eq!(secrets.read(&model_acct)?, "model-api-key-123");
    assert_eq!(
        read_secret(&secrets, &config, &cfg)?
            .as_deref()
            .map(String::as_str),
        Some("share-token-456")
    );

    // Deleting the BYO provider never deletes the model provider's secret.
    assert!(delete_provider(&config, &secrets, &store, "foo")?);
    assert_eq!(secrets.read(&model_acct)?, "model-api-key-123");
    assert_eq!(secrets.read_optional(&share_acct)?, None);

    // Deleting the model provider's secret never deletes a saved BYO provider's secret.
    let cfg2 = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("foo", "https://share.example.test"),
        Some("share-token-789"),
    )?;
    secrets.delete(&model_acct)?;
    assert_eq!(
        read_secret(&secrets, &config, &cfg2)?
            .as_deref()
            .map(String::as_str),
        Some("share-token-789")
    );

    // Max ID length (49) stays untruncated inside 64 chars; 50 chars is rejected.
    let max_id = "a".repeat(MAX_PROVIDER_ID_LEN);
    let max_acct = secret_account(&config, &max_id);
    assert_eq!(max_acct.len(), 64);
    assert!(max_acct.ends_with(&max_id));
    save_provider(
        &config,
        &secrets,
        &store,
        http_cfg(&max_id, "https://share.example.test"),
        None,
    )?;
    let too_long = "a".repeat(MAX_PROVIDER_ID_LEN + 1);
    assert!(
        save_provider(
            &config,
            &secrets,
            &store,
            http_cfg(&too_long, "https://share.example.test"),
            None,
        )
        .is_err()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Forward/rollback compat: valid HTTP + HTTP with future extra fields +
//    malformed HTTP + future `"s3"` + built-in ID clash all load cleanly,
//    round-trip verbatim, refuse clobbering Unknown entries, and full reset
//    clears every entry's secret slot.
// ---------------------------------------------------------------------------

#[test]
fn forward_and_rollback_compat_preserves_unknown_fields_malformed_http_builtins_and_s3()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let other_config = Path::new("/unrelated/profile/config.toml");
    let store = Store::open(dir.path())?;
    let secrets = MemorySecrets::default();

    let initial_toml = r#"
version = 2

[defaults]
timeout_secs = 45
region = "global"

[[providers]]
kind = "http"
id = "http-one"
label = "HTTP One"
url = "https://one.example.test/"

[[providers]]
kind = "http"
id = "http-future"
label = "HTTP Future"
url = "https://future.example.test"
extra_flag = true
timeout_secs = 30

[[providers]]
kind = "http"
id = "http-bad"
label = "Future Or Broken HTTP"
url = "ftp://bad"

[[providers]]
kind = "s3"
id = "future-s3"
label = "Archive Bucket"
bucket = "artifacts-bucket"
region = "us-east-1"
extra = { nested = true, count = 42 }

[[providers]]
kind = "http"
id = "github-gist"
label = "Legacy Clash"
url = "https://gist-clash.example.test"
"#;
    write_private(&providers_path, initial_toml)?;

    let loaded = ShareProvidersFile::load_from(&providers_path)?;
    assert_eq!(loaded.extra.get("version"), Some(&toml::Value::Integer(2)));
    assert_eq!(
        loaded.extra["defaults"]["timeout_secs"].as_integer(),
        Some(45)
    );
    let top_extra_before = loaded.extra.clone();
    assert_eq!(loaded.entries.len(), 5);
    assert!(matches!(
        &loaded.entries[0],
        ProviderEntry::Http(c) if c.id == "http-one" && c.url == "https://one.example.test"
    ));
    let ProviderEntry::Http(http_future) = &loaded.entries[1] else {
        panic!("expected http-future to parse as Http with extra fields");
    };
    assert_eq!(
        http_future.extra.get("extra_flag"),
        Some(&toml::Value::Boolean(true))
    );
    assert_eq!(
        http_future.extra.get("timeout_secs"),
        Some(&toml::Value::Integer(30))
    );
    let ProviderEntry::Unknown(bad_before) = loaded.entries[2].clone() else {
        panic!("expected malformed http entry to be preserved as Unknown");
    };
    assert_eq!(bad_before["url"].as_str(), Some("ftp://bad"));
    let ProviderEntry::Unknown(s3_before) = loaded.entries[3].clone() else {
        panic!("expected future s3 entry to be preserved as Unknown");
    };
    assert!(matches!(
        &loaded.entries[4],
        ProviderEntry::Http(c) if c.id == "github-gist"
    ));

    // Built-in ID check rejects `"github-gist"` while accepting normal BYO IDs.
    assert!(ensure_not_reserved("github-gist").is_err());
    assert!(ensure_not_reserved("http-one").is_ok());

    // Mutate HTTP entries (including updating http-future with an empty `extra` table):
    // extra fields, malformed http, s3, and github-gist all survive verbatim!
    save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("http-two", "https://two.example.test"),
        Some("tok-two"),
    )?;
    let mut updated_future = http_cfg("http-future", "https://future.example.test");
    updated_future.label = "HTTP Future Renamed".into();
    save_provider(&config, &secrets, &store, updated_future, Some("tok-fut"))?;
    assert!(delete_provider(&config, &secrets, &store, "http-two")?);

    // Refuses saving reserved built-in ID or overwriting/deleting preserved Unknown entries.
    assert!(
        save_provider(
            &config,
            &secrets,
            &store,
            http_cfg("github-gist", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(
        save_provider(
            &config,
            &secrets,
            &store,
            http_cfg("http-bad", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(
        save_provider(
            &config,
            &secrets,
            &store,
            http_cfg("future-s3", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(delete_provider(&config, &secrets, &store, "http-bad").is_err());
    assert!(delete_provider(&config, &secrets, &store, "future-s3").is_err());

    let reloaded = ShareProvidersFile::load_from(&providers_path)?;
    assert_eq!(reloaded.extra, top_extra_before);
    assert_eq!(reloaded.entries.len(), 5);
    let ProviderEntry::Http(reloaded_future) = &reloaded.entries[1] else {
        panic!("expected http-future");
    };
    assert_eq!(reloaded_future.label, "HTTP Future Renamed");
    assert_eq!(
        reloaded_future.extra.get("extra_flag"),
        Some(&toml::Value::Boolean(true))
    );
    assert_eq!(
        reloaded_future.extra.get("timeout_secs"),
        Some(&toml::Value::Integer(30))
    );
    assert_eq!(reloaded.entries[2], ProviderEntry::Unknown(bad_before));
    assert_eq!(reloaded.entries[3], ProviderEntry::Unknown(s3_before));
    assert!(matches!(
        &reloaded.entries[4],
        ProviderEntry::Http(c) if c.id == "github-gist"
    ));

    // Still rejects missing kind, non-table entry, and duplicate IDs across Http/Unknown.
    assert!(ShareProvidersFile::parse_str("[[providers]]\nid = \"no-kind\"\n").is_err());
    assert!(ShareProvidersFile::parse_str("providers = [123]\n").is_err());
    assert!(
        ShareProvidersFile::parse_str(
            "[[providers]]\nkind = \"http\"\nid = \"dup\"\nlabel = \"A\"\nurl = \"https://a.example\"\n\n\
             [[providers]]\nkind = \"s3\"\nid = \"DUP\"\nbucket = \"b\"\n"
        )
        .is_err()
    );

    // Full reset clears secret slots for ALL entries on BOTH the primary path AND
    // the alias config path, while leaving an unrelated profile's secret intact!
    let alias_dir = tempfile::tempdir()?;
    let alias_config = alias_dir.path().join("config.toml");
    let alias_providers = ShareProvidersFile::path_beside(&alias_config);
    write_private(
        &alias_providers,
        "[[providers]]\nkind = \"http\"\nid = \"alias-srv\"\nlabel = \"Alias\"\nurl = \"https://alias.example.test\"\n",
    )?;
    let alias_acct = secret_account(&alias_config, "alias-srv");
    secrets.save(
        &alias_acct,
        "{\"dest\":\"https://alias.example.test\",\"secret\":\"alias-tok\"}",
    )?;

    let other_acct = secret_account(other_config, "http-one");
    secrets.save(&other_acct, "{\"dest\":\"https://x\",\"secret\":\"keep\"}")?;
    for id in [
        "http-one",
        "http-future",
        "http-bad",
        "future-s3",
        "github-gist",
    ] {
        let acct = secret_account(&config, id);
        secrets.save(&acct, "{\"dest\":\"https://x\",\"secret\":\"tok\"}")?;
    }
    clear_for_config(&secrets, &config, Some(&alias_config));
    for id in [
        "http-one",
        "http-future",
        "http-bad",
        "future-s3",
        "github-gist",
    ] {
        assert_eq!(secrets.read_optional(&secret_account(&config, id))?, None);
    }
    assert_eq!(secrets.read_optional(&alias_acct)?, None);
    assert!(secrets.read_optional(&other_acct)?.is_some());
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Outstanding shares guard: refuses URL replacement and provider deletion
//    while active, pending_publish, pending_revoke, upload_uncertain, or
//    upload_in_flight shares exist; allows same-URL updates; allows both once
//    cleanly revoked (or abandoned with clean flags).
// ---------------------------------------------------------------------------

#[test]
fn outstanding_shares_block_url_change_and_deletion_until_cleanly_revoked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let store = Store::open(dir.path())?;
    let secrets = MemorySecrets::default();

    save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("guarded", "https://orig.example.test"),
        Some("guard-secret"),
    )?;
    insert_share_row(&store, "sh-1", "guarded", "active", 0, 0)?;
    let acct = secret_account(&config, "guarded");
    let toml_before = fs_err::read_to_string(&providers_path)?;

    // Active share: URL change and delete MUST fail with `ActiveOrPending` and keep TOML + secret intact.
    assert!(has_outstanding_shares(&store, "guarded")?);
    assert!(matches!(
        outstanding_shares_error(&store, "guarded", "changing its URL")?,
        Some(OutstandingSharesError::ActiveOrPending { ref provider_id, action })
            if provider_id == "guarded" && action == "changing its URL"
    ));
    let url_err = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("guarded", "https://new-host.example.test"),
        Some("new-secret"),
    )
    .expect_err("URL change with active share must fail");
    assert!(matches!(
        url_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == "changing its URL"
    ));
    let del_err = delete_provider(&config, &secrets, &store, "guarded")
        .expect_err("delete with active share must fail");
    assert!(matches!(
        del_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == "deleting it"
    ));
    assert_eq!(fs_err::read_to_string(&providers_path)?, toml_before);
    assert!(secrets.read_optional(&acct)?.is_some());

    // Same-URL label/secret update MUST still be allowed while share is active!
    let mut same_url = http_cfg("guarded", "https://orig.example.test");
    same_url.label = "Guarded Renamed".into();
    let saved = save_provider(&config, &secrets, &store, same_url, Some("rotated"))?;
    assert_eq!(
        read_secret(&secrets, &config, &saved)?
            .as_deref()
            .map(String::as_str),
        Some("rotated")
    );

    // Hand-deleting the TOML entry while an active share exists MUST STILL block
    // re-adding the same provider ID with `ActiveOrPending`!
    write_private(&providers_path, "")?;
    let readd_err = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("guarded", "https://readded.example.test"),
        Some("new-tok"),
    )
    .expect_err("re-adding a hand-deleted provider ID with active shares must be refused");
    assert!(matches!(
        readd_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == "re-adding it"
    ));
    write_private(&providers_path, &toml_before)?;

    // pending_publish, pending_revoke, revoked+upload_uncertain, and revoked+upload_in_flight
    // return `ActiveOrPending`, while abandoned-only returns `RetiredByForgottenShares`!
    for (state, uncertain, in_flight, retired) in [
        ("pending_publish", 0, 0, false),
        ("pending_revoke", 0, 0, false),
        ("revoked", 1, 0, false),
        ("revoked", 0, 1, false),
        ("abandoned", 0, 0, true),
    ] {
        let expect_err = |err: &anyhow::Error, expected_action: &str| match (
            retired,
            err.downcast_ref::<OutstandingSharesError>(),
        ) {
            (
                false,
                Some(OutstandingSharesError::ActiveOrPending {
                    provider_id,
                    action,
                }),
            )
            | (
                true,
                Some(OutstandingSharesError::RetiredByForgottenShares {
                    provider_id,
                    action,
                }),
            ) => provider_id == "guarded" && *action == expected_action,
            _ => false,
        };
        store.conn.execute(
            "UPDATE artifact_shares SET state = ?1, upload_uncertain = ?2, upload_in_flight = ?3 WHERE id = 'sh-1'",
            rusqlite::params![state, uncertain, in_flight],
        )?;
        assert!(has_outstanding_shares(&store, "guarded")?);
        let err = save_provider(
            &config,
            &secrets,
            &store,
            http_cfg("guarded", "https://new-host.example.test"),
            None,
        )
        .expect_err("expected URL change blocked");
        assert!(
            expect_err(&err, "changing its URL"),
            "wrong error on URL change for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        let err = delete_provider(&config, &secrets, &store, "guarded")
            .expect_err("expected delete blocked");
        assert!(
            expect_err(&err, "deleting it"),
            "wrong error on delete for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        write_private(&providers_path, "")?;
        let err = save_provider(
            &config,
            &secrets,
            &store,
            http_cfg("guarded", "https://readded.example.test"),
            None,
        )
        .expect_err("expected re-add blocked");
        assert!(
            expect_err(&err, "re-adding it"),
            "wrong error on re-add for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        write_private(&providers_path, &toml_before)?;
    }

    // Active + abandoned together prioritizes `ActiveOrPending`.
    insert_share_row(&store, "sh-2", "guarded", "active", 0, 0)?;
    assert!(matches!(
        outstanding_shares_error(&store, "guarded", "deleting it")?,
        Some(OutstandingSharesError::ActiveOrPending { ref provider_id, action })
            if provider_id == "guarded" && action == "deleting it"
    ));
    store
        .conn
        .execute("DELETE FROM artifact_shares WHERE id = 'sh-2'", [])?;

    // Cleanly revoked (`upload_uncertain = 0`, `upload_in_flight = 0`): both URL change
    // and deletion now succeed!
    store.conn.execute(
        "UPDATE artifact_shares SET state = 'revoked', upload_uncertain = 0, upload_in_flight = 0 WHERE id = 'sh-1'",
        [],
    )?;
    assert!(!has_outstanding_shares(&store, "guarded")?);
    assert_eq!(
        outstanding_shares_error(&store, "guarded", "deleting it")?,
        None
    );
    let moved = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("guarded", "https://new-host.example.test"),
        Some("moved-secret"),
    )?;
    assert_eq!(moved.url, "https://new-host.example.test");
    assert!(delete_provider(&config, &secrets, &store, "guarded")?);
    assert_eq!(secrets.read_optional(&acct)?, None);
    assert!(
        ShareProvidersFile::load_from(&providers_path)?
            .entries
            .is_empty()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. Secret slot lifecycle: dest mismatch -> Ok(None), empty-string secret
//    deletes slot (fail-closed on delete error), I/O error fails closed,
//    delete-before-remove preserves TOML on secret delete failure, zero leak.
// ---------------------------------------------------------------------------

#[test]
fn secret_dest_mismatch_empty_secret_delete_before_remove_and_zero_secret_leak() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let store = Store::open(dir.path())?;
    let secrets = FlakySecrets::default();

    let cfg_a = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("acme", "https://a.example.test"),
        Some("top-secret-alpha-777"),
    )?;
    assert_eq!(
        read_secret(&secrets, &config, &cfg_a)?
            .as_deref()
            .map(String::as_str),
        Some("top-secret-alpha-777")
    );

    // Same-URL metadata update with `secret = None` MUST preserve the existing token!
    let mut renamed_a = cfg_a.clone();
    renamed_a.label = "Acme Renamed".into();
    let renamed_a = save_provider(&config, &secrets, &store, renamed_a, None)?;
    assert_eq!(
        read_secret(&secrets, &config, &renamed_a)?
            .as_deref()
            .map(String::as_str),
        Some("top-secret-alpha-777")
    );

    // Direct dest-mismatch defense-in-depth: an envelope bound to URL A reads as
    // `Ok(None)` when queried for URL B!
    assert_eq!(
        read_secret(
            &secrets,
            &config,
            &http_cfg("acme", "https://b.example.test")
        )?,
        None
    );

    // Re-pointing URL A -> URL B with `secret = None` deletes URL A's stale slot so
    // switching back to URL A later still reads `Ok(None)` (zero silent resurrection)!
    let cfg_b = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("acme", "https://b.example.test"),
        None,
    )?;
    assert_eq!(
        secrets.read_optional(&secret_account(&config, "acme"))?,
        None
    );
    assert_eq!(read_secret(&secrets, &config, &cfg_b)?, None);
    let back_to_a = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("acme", "https://a.example.test"),
        None,
    )?;
    assert_eq!(read_secret(&secrets, &config, &back_to_a)?, None);
    let cfg_b = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("acme", "https://b.example.test"),
        None,
    )?;

    // Empty-string secret (`Some("")`) deletes the slot ONLY AFTER `save_to` succeeds!
    let saved_b = save_provider(
        &config,
        &secrets,
        &store,
        cfg_b.clone(),
        Some("secret-for-b"),
    )?;
    assert_eq!(
        read_secret(&secrets, &config, &saved_b)?
            .as_deref()
            .map(String::as_str),
        Some("secret-for-b")
    );
    // When `save_to` fails (unwritable TOML directory), `Some("")` MUST NOT clear the secret!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ro_dir = dir.path().join("ro-profile");
        fs_err::create_dir(&ro_dir)?;
        let ro_cfg = ro_dir.join("config.toml");
        let ro_saved = save_provider(
            &ro_cfg,
            &secrets,
            &store,
            http_cfg("acme-ro", "https://ro.example.test"),
            Some("keep-on-write-fail"),
        )?;
        let ro_acct = secret_account(&ro_cfg, "acme-ro");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500))?;
        let res = save_provider(&ro_cfg, &secrets, &store, ro_saved.clone(), Some(""));
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700))?;
        assert!(
            res.is_err(),
            "save_provider must fail when share-providers.toml cannot be written"
        );
        assert_eq!(
            read_secret(&secrets, &ro_cfg, &ro_saved)?
                .as_deref()
                .map(String::as_str),
            Some("keep-on-write-fail"),
            "failed save_to must NOT prematurely delete the existing secret slot"
        );
        assert!(secrets.read_optional(&ro_acct)?.is_some());
    }
    secrets.fail_delete.store(true, Ordering::SeqCst);
    assert!(save_provider(&config, &secrets, &store, saved_b.clone(), Some("")).is_err());
    secrets.fail_delete.store(false, Ordering::SeqCst);
    save_provider(&config, &secrets, &store, saved_b.clone(), Some(""))?;
    assert_eq!(
        secrets.read_optional(&secret_account(&config, "acme"))?,
        None
    );
    assert_eq!(read_secret(&secrets, &config, &saved_b)?, None);

    // Secret-store read I/O failure fails closed as Err.
    secrets.fail_read.store(true, Ordering::SeqCst);
    assert!(read_secret(&secrets, &config, &cfg_b).is_err());
    secrets.fail_read.store(false, Ordering::SeqCst);

    // Delete-before-remove invariant: secret delete failure preserves TOML entry.
    secrets.fail_delete.store(true, Ordering::SeqCst);
    assert!(delete_provider(&config, &secrets, &store, "acme").is_err());
    let still_there = ShareProvidersFile::load_from(&providers_path)?;
    assert_eq!(still_there.entries.len(), 1);
    assert_eq!(still_there.entries[0].id().as_deref(), Some("acme"));

    secrets.fail_delete.store(false, Ordering::SeqCst);
    assert!(delete_provider(&config, &secrets, &store, "acme")?);
    assert_eq!(
        secrets.read_optional(&secret_account(&config, "acme"))?,
        None
    );
    assert!(
        ShareProvidersFile::load_from(&providers_path)?
            .entries
            .is_empty()
    );

    // Secret/envelope MUST NEVER appear in any error message; auth header is marked sensitive.
    let header_val = build_auth_value("Bearer", "sensitive-tok")?;
    assert!(header_val.is_sensitive());

    let canary = "canary-secret-never-emit-98765";
    let bad_tok_err = save_provider(
        &config,
        &secrets,
        &store,
        http_cfg("leak-check", "https://a.example.test"),
        Some(&format!("bad\r\n{canary}")),
    )
    .expect_err("header injection token must fail");
    assert!(!format!("{bad_tok_err:#}").contains(canary));
    assert!(!format!("{bad_tok_err:?}").contains(canary));

    let acct = secret_account(&config, "corrupt");
    for bad_envelope in [
        format!("not-json-{{\"secret\":\"{canary}\"}}"),
        format!("{{\"secret\":\"{canary}\"}}"),
        "{\"dest\":\"https://a.example.test\"}".to_owned(),
    ] {
        secrets.save(&acct, &bad_envelope)?;
        let corrupt_err = read_secret(
            &secrets,
            &config,
            &http_cfg("corrupt", "https://a.example.test"),
        )
        .expect_err("malformed or incomplete JSON envelope must fail closed");
        assert!(!format!("{corrupt_err:#}").contains(canary));
        assert!(!format!("{corrupt_err:?}").contains(canary));
        assert!(!format!("{corrupt_err:#}").contains("dest"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Validation rules: HTTPS-only except loopback (reusing provider::is_loopback_url),
//    no URL credentials, no base query/fragment, banned auth headers, RFC 7230
//    auth_scheme, invalid IDs, and audience_label defaults.
// ---------------------------------------------------------------------------

#[test]
fn config_url_header_scheme_and_id_validation_rules() -> Result<()> {
    // Base URL validation (`allow_query = false`).
    for bad_url in [
        "http://share.example.test",
        "http://evil.localhost.example.test",
        "javascript:alert(1)",
        "data:text/plain,hello",
        "https://user:pass@share.example.test",
        "https://share.example.test?foo=bar",
        "https://share.example.test#frag",
        "https://share.example.test/with space",
        "https://share.example.test/with\nnewline",
    ] {
        assert!(
            validate_url(bad_url, false).is_err(),
            "expected base url {bad_url:?} to be rejected"
        );
    }
    for ok_url in [
        "https://share.example.test/api",
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://sub.localhost:8080",
        "http://[::1]:8080",
    ] {
        assert!(
            validate_url(ok_url, false).is_ok(),
            "expected base url {ok_url:?} to be accepted"
        );
    }

    // Returned share URLs (`allow_query = true`) allow query/fragment but still reject
    // non-HTTPS non-loopback and embedded credentials.
    assert!(validate_url("https://share.example.test/s/1?v=2#top", true).is_ok());
    assert!(validate_url("http://share.example.test/s/1?v=2", true).is_err());
    assert!(validate_url("https://u:p@share.example.test/s/1", true).is_err());

    // Banned auth headers (including expect, keep-alive, proxy-connection, accept-encoding).
    for banned in [
        "Host",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Cookie",
        "Upgrade",
        "TE",
        "Trailer",
        "Proxy-Authorization",
        "Content-Type",
        "Expect",
        "Keep-Alive",
        "Proxy-Connection",
        "Accept-Encoding",
    ] {
        let mut cfg = http_cfg("h", "https://share.example.test");
        cfg.auth_header = banned.into();
        assert!(
            cfg.validate_and_normalize().is_err(),
            "expected {banned} to be banned"
        );
    }

    // RFC 7230 auth_scheme token validation.
    for bad_scheme in [
        "Bearer extra",
        "Bëarer",
        "Bearer:",
        "Token;x",
        "Bad\nScheme",
    ] {
        let mut cfg = http_cfg("s", "https://share.example.test");
        cfg.auth_scheme = bad_scheme.into();
        assert!(
            cfg.validate_and_normalize().is_err(),
            "expected {bad_scheme:?} to fail"
        );
    }
    for ok_scheme in ["", "Bearer", "Token-1.0"] {
        let mut cfg = http_cfg("s", "https://share.example.test");
        cfg.auth_scheme = ok_scheme.into();
        cfg.validate_and_normalize()?;
    }

    // Invalid provider IDs and reserved built-in ID.
    for bad_id in ["", "-lead", "trail-", "double--dash", "bad_under", "a/b"] {
        let mut cfg = http_cfg(bad_id, "https://share.example.test");
        assert!(
            cfg.validate_and_normalize().is_err(),
            "expected id {bad_id:?} to fail"
        );
    }
    assert!(ensure_not_reserved("github-gist").is_err());

    // Audience label defaults derived from auth_gated.
    let mut gated = http_cfg("gated", "https://share.example.test");
    gated.auth_gated = true;
    assert_eq!(gated.effective_audience_label(), "Restricted");
    gated.audience_label = Some("Acme Eng Only".into());
    assert_eq!(gated.effective_audience_label(), "Acme Eng Only");
    assert_eq!(
        http_cfg("pub", "https://share.example.test").effective_audience_label(),
        "Anyone with the link"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 6. SystemSecrets::read_optional Unix fallback: missing dir / missing file
//    return Ok(None); symlinked secret file returns Err (ELOOP).
// ---------------------------------------------------------------------------

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn system_secrets_read_optional_unix_fallback_handles_missing_and_symlinks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = crate::api_keys::SystemSecrets::for_config(&config);
    let missing_acct = secret_account(&config, "missing");

    // Fallback dir does not exist yet -> Ok(None).
    assert_eq!(secrets.read_optional(&missing_acct)?, None);

    // Create fallback dir by saving another account -> missing file returns Ok(None),
    // saved file returns Ok(Some).
    let saved_acct = secret_account(&config, "saved");
    secrets.save(&saved_acct, "hello-secret")?;
    assert_eq!(secrets.read_optional(&missing_acct)?, None);
    assert_eq!(
        secrets.read_optional(&saved_acct)?.as_deref(),
        Some("hello-secret")
    );

    // Symlinked secret file inside the fallback dir MUST fail closed (ELOOP).
    let target = dir.path().join("outside.txt");
    fs_err::write(&target, "leaked")?;
    let link_acct = secret_account(&config, "symlinked");
    let link_path = dir.path().join("api-keys").join(&link_acct);
    std::os::unix::fs::symlink(&target, &link_path)?;
    assert!(
        secrets.read_optional(&link_acct).is_err(),
        "symlinked secret file must fail closed"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 7. ShareProvidersFile::load_from refuses symlinked and non-0600 files (Unix).
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn load_from_refuses_symlinked_and_non_private_share_providers_toml() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir()?;
    let target = dir.path().join("target.toml");
    write_private(
        &target,
        "[[providers]]\nkind = \"http\"\nid = \"ok\"\nlabel = \"OK\"\nurl = \"https://ok.example.test\"\n",
    )?;
    let providers_path = ShareProvidersFile::path_beside(&dir.path().join("config.toml"));
    std::os::unix::fs::symlink(&target, &providers_path)?;
    let sym_err = ShareProvidersFile::load_from(&providers_path)
        .expect_err("symlinked share-providers.toml must fail closed and never be followed");
    assert!(
        format!("{sym_err:#}").contains(&providers_path.display().to_string()),
        "load_from error must include path context: {sym_err:#}"
    );

    // Non-private 0644 regular file is also refused by private_file::read with path context.
    fs_err::remove_file(&providers_path)?;
    fs_err::write(
        &providers_path,
        "[[providers]]\nkind = \"http\"\nid = \"ok\"\nlabel = \"OK\"\nurl = \"https://ok.example.test\"\n",
    )?;
    std::fs::set_permissions(&providers_path, std::fs::Permissions::from_mode(0o644))?;
    let perm_err = ShareProvidersFile::load_from(&providers_path)
        .expect_err("world-readable share-providers.toml must fail closed");
    assert!(
        format!("{perm_err:#}").contains(&providers_path.display().to_string()),
        "load_from error must include path context: {perm_err:#}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Pure-Rust HTTP test harness (local TcpListener, Linux & Windows safe)
// ---------------------------------------------------------------------------

struct TestEvents(Arc<Notify>);
impl Events for TestEvents {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        self.0.notify_waiters();
        Ok(())
    }
}

fn make_core_with_events(root: &Path) -> Result<(Core, Arc<Notify>)> {
    let store = Store::open(root)?;
    let install = Install {
        root: root.to_path_buf(),
        resource_dir: root.to_path_buf(),
        system_config_dir: root.to_path_buf(),
        version: "test".to_owned(),
    };
    let notify = Arc::new(Notify::new());
    let state = State::new(install, store, Config::default(), None)?;
    Ok((
        Core::new(
            Arc::new(state),
            Arc::new(TestEvents(notify.clone())),
            Arc::new(NoopPlatform),
        ),
        notify,
    ))
}

fn make_core(root: &Path) -> Result<Core> {
    Ok(make_core_with_events(root)?.0)
}

fn create_thread(core: &Core, title: &str, cwd: &Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        title,
        Workspace {
            cwd: cwd.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

async fn wait_on_notify(notify: &Notify, mut pred: impl FnMut() -> bool) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if pred() {
            return;
        }
        notified.await;
    }
}

async fn yield_until(mut pred: impl FnMut() -> bool) -> bool {
    for _ in 0..10_000 {
        if pred() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    pred()
}

async fn advance_paused(by: Duration) {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(by).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

#[derive(Clone, Debug)]
struct RecordedReq {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Clone)]
struct MockResp {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    chunked: bool,
}

impl MockResp {
    fn json(status: u16, val: Value) -> Self {
        Self {
            status,
            reason: if status < 300 { "OK" } else { "Error" },
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: val.to_string().into_bytes(),
            chunked: false,
        }
    }

    fn html(status: u16, body: &str) -> Self {
        Self {
            status,
            reason: if status < 300 { "OK" } else { "Error" },
            headers: vec![("Content-Type".into(), "text/html".into())],
            body: body.as_bytes().to_vec(),
            chunked: false,
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            reason: if status == 204 {
                "No Content"
            } else {
                "Status"
            },
            headers: Vec::new(),
            body: Vec::new(),
            chunked: false,
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            status: 302,
            reason: "Found",
            headers: vec![("Location".into(), location)],
            body: Vec::new(),
            chunked: false,
        }
    }
}

type MockHandler = Arc<dyn Fn(&RecordedReq) -> MockResp + Send + Sync>;

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedReq>>>,
    handler: Arc<Mutex<MockHandler>>,
    responded: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(handler: impl Fn(&RecordedReq) -> MockResp + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Mutex<MockHandler>> = Arc::new(Mutex::new(Arc::new(handler)));
        let responded = Arc::new(Notify::new());
        let reqs_bg = requests.clone();
        let handler_bg = handler.clone();
        let responded_bg = responded.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reqs = reqs_bg.clone();
                let h = handler_bg.clone();
                let done = responded_bg.clone();
                tokio::spawn(async move {
                    if let Some(req) = read_http_request(&mut stream).await {
                        reqs.lock().push(req.clone());
                        let f = h.lock().clone();
                        let resp = f(&req);
                        let _ = write_http_response(&mut stream, &resp).await;
                        let _ = stream.shutdown().await;
                        drop(stream);
                        done.notify_waiters();
                    }
                });
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            requests,
            handler,
            responded,
            handle,
        }
    }

    fn set_handler(&self, handler: impl Fn(&RecordedReq) -> MockResp + Send + Sync + 'static) {
        *self.handler.lock() = Arc::new(handler);
    }

    fn requests(&self) -> Vec<RecordedReq> {
        self.requests.lock().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<RecordedReq> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 256 * 1024 {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some(RecordedReq {
        method,
        path,
        headers,
        body,
    })
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    resp: &MockResp,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        resp.status, resp.reason
    );
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if resp.chunked {
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
        stream.write_all(head.as_bytes()).await?;
        for chunk in resp.body.chunks(8192) {
            let prefix = format!("{:x}\r\n", chunk.len());
            stream.write_all(prefix.as_bytes()).await?;
            stream.write_all(chunk).await?;
            stream.write_all(b"\r\n").await?;
        }
        stream.write_all(b"0\r\n\r\n").await?;
    } else {
        head.push_str(&format!("Content-Length: {}\r\n\r\n", resp.body.len()));
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&resp.body).await?;
    }
    stream.flush().await
}

fn sample_upload(share_id: &str, remote_id: Option<&str>, bytes: &[u8]) -> ShareUpload {
    ShareUpload {
        share_id: share_id.into(),
        remote_id: remote_id.map(str::to_owned),
        source_key: "src-key-1".into(),
        target_kind: ShareTargetKind::File,
        title: "Notes".into(),
        filename: "notes.md".into(),
        content_type: "text/markdown; charset=utf-8".into(),
        bytes: bytes.to_vec(),
        sha256: "abc".into(),
        audience_kind: ShareAudienceKind::AnyoneWithLink,
        audience_emails: Vec::new(),
        live_sync: false,
        revision: 1,
        upload_started_at_ms: 1000,
        workspace_path: None,
    }
}

fn padded_valid_json(id: &str, url: &str, exact_len: usize) -> Vec<u8> {
    let prefix = format!("{{\"id\":\"{id}\",\"url\":\"{url}\",\"pad\":\"");
    let suffix = "\"}";
    let pad_len = exact_len
        .checked_sub(prefix.len() + suffix.len())
        .expect("exact_len must exceed JSON envelope");
    let mut out = String::with_capacity(exact_len);
    out.push_str(&prefix);
    out.extend(std::iter::repeat_n('a', pad_len));
    out.push_str(suffix);
    assert_eq!(out.len(), exact_len);
    assert!(serde_json::from_str::<Value>(&out).is_ok());
    out.into_bytes()
}

// ---------------------------------------------------------------------------
// 7. HTTP security & protocol: URL validation, build_providers built-in skip,
//    sensitive auth headers, dest-mismatch/IO-error secret fail-closed,
//    strict supports_audience, 302 redirect refusal, valid-JSON oversize cap &
//    exact-cap success, silent remote_id swap rejection, remote_id encoding,
//    binary preflight enforcement, and test_connection.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_security_url_validation_headers_audience_redirects_remote_id_and_bounded_body()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(FlakySecrets::default());
    let core = make_core(dir.path())?;

    // Config URL validation (HTTPS-only except loopback including *.localhost).
    for bad_url in [
        "http://share.example.test",
        "javascript:alert(1)",
        "data:text/plain,hello",
        "https://user:pass@share.example.test",
        "https://share.example.test?foo=bar",
        "https://share.example.test#frag",
    ] {
        assert!(
            HttpByoShareProvider::new(http_cfg("u", bad_url), config.clone(), secrets.clone())
                .is_err(),
            "expected config url {bad_url:?} to be rejected"
        );
    }
    for ok_url in [
        "https://share.example.test/api",
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://sub.localhost:8080",
        "http://[::1]:8080",
    ] {
        HttpByoShareProvider::new(http_cfg("u", ok_url), config.clone(), secrets.clone())?;
    }

    // build_providers skips unknown kinds, malformed http entries, AND built-in
    // `github-gist` collisions, while building valid HTTP providers that publish cleanly.
    let build_server = MockServer::start(|req| {
        let url = format!("https://share.example.test/view/{}", req.method);
        MockResp::json(200, json!({ "id": "rem-built-1", "url": url }))
    })
    .await;
    let parsed_file = ShareProvidersFile::parse_str(&format!(
        r#"
[[providers]]
kind = "http"
id = "http-one"
label = "HTTP One"
url = "{base}"

[[providers]]
kind = "http"
id = "http-bad"
label = "Broken HTTP"
url = "ftp://bad"

[[providers]]
kind = "s3"
id = "future-s3"
bucket = "artifacts-bucket"

[[providers]]
kind = "http"
id = "github-gist"
label = "Legacy Clash"
url = "{base}"
"#,
        base = build_server.base_url
    ))?;
    let built = parsed_file.build_providers(&config, secrets.clone())?;
    let built_ids: Vec<&str> = built.iter().map(|p| p.id()).collect();
    assert_eq!(built_ids, vec!["http-one"]);
    let published = built[0]
        .publish(&core, sample_upload("sh-built", None, b"# Hello\n"))
        .await?;
    assert_eq!(published.remote_id, "rem-built-1");
    assert_eq!(published.url, "https://share.example.test/view/POST");

    // Redirect target server B must NEVER receive any request or auth header!
    let target_b = MockServer::start(|_| MockResp::empty(200)).await;
    let redirect_loc = format!("{}/steal", target_b.base_url);
    let server_a = MockServer::start(move |_| MockResp::redirect(redirect_loc.clone())).await;

    let mut cfg = http_cfg("redir", &server_a.base_url);
    cfg.auth_header = "X-Api-Key".into();
    cfg.auth_scheme = String::new();
    let cfg = {
        let store = core.state.store.lock();
        save_provider(
            &config,
            secrets.as_ref(),
            &store,
            cfg,
            Some("raw-secret-token"),
        )?
    };
    let provider = HttpByoShareProvider::new(cfg, config.clone(), secrets.clone())?
        .with_timeout(Duration::from_secs(5));

    // Verify outgoing reqwest::Request marks the attached auth HeaderValue sensitive!
    let prepared_req = provider
        .prepare(
            reqwest::Method::POST,
            reqwest::Url::parse(&format!("{}/shares", server_a.base_url))?,
            None,
        )
        .await?
        .build()?;
    let auth_header_val = prepared_req
        .headers()
        .get("x-api-key")
        .expect("auth header must be attached");
    assert!(
        auth_header_val.is_sensitive(),
        "auth HeaderValue must be marked sensitive"
    );

    assert!(
        provider
            .publish(&core, sample_upload("sh-r1", None, b"hi"))
            .await
            .is_err()
    );
    assert!(
        provider
            .update(&core, sample_upload("sh-r1", Some("rem-1"), b"hi"))
            .await
            .is_err()
    );
    assert!(
        provider
            .revoke(
                &core,
                ShareRevoke {
                    share_id: "sh-r1".into(),
                    remote_id: Some("rem-1".into()),
                    source_key: "src-1".into(),
                    revoked_at_ms: 1,
                    workspace_path: None,
                },
            )
            .await
            .is_err()
    );
    assert!(provider.test_connection(None).await.is_err());
    assert!(
        target_b.requests().is_empty(),
        "redirect target must receive ZERO requests"
    );
    assert_eq!(
        server_a.requests()[0]
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("raw-secret-token")
    );

    // Dest-mismatched secret sends ZERO auth header to new URL; secret-store
    // read I/O failure fails closed as PreUploadError with ZERO HTTP request.
    let dest_server = MockServer::start(|_| {
        MockResp::json(
            200,
            json!({ "id": "rem-dest", "url": "https://dest.example.test/rem-dest" }),
        )
    })
    .await;
    let moved_cfg = {
        let store = core.state.store.lock();
        save_provider(
            &config,
            secrets.as_ref(),
            &store,
            http_cfg("dest-check", "https://orig.example.test"),
            Some("never-forward-token"),
        )?;
        save_provider(
            &config,
            secrets.as_ref(),
            &store,
            http_cfg("dest-check", &dest_server.base_url),
            None,
        )?
    };
    let dest_provider = HttpByoShareProvider::new(moved_cfg, config.clone(), secrets.clone())?;
    dest_provider
        .publish(&core, sample_upload("sh-dest", None, b"hello"))
        .await?;
    assert_eq!(dest_server.requests().len(), 1);
    assert!(
        !dest_server.requests()[0]
            .headers
            .contains_key("authorization"),
        "dest-mismatched secret must NEVER be sent to new URL"
    );
    secrets.fail_read.store(true, Ordering::SeqCst);
    let io_err = dest_provider
        .publish(&core, sample_upload("sh-io", None, b"hello"))
        .await
        .expect_err("secret store I/O error must fail closed");
    assert!(io_err.downcast_ref::<PreUploadError>().is_some());
    assert_eq!(dest_server.requests().len(), 1);
    secrets.fail_read.store(false, Ordering::SeqCst);

    // Strict supports_audience: non-gated accepts ONLY AnyoneWithLink;
    // auth_gated accepts ONLY Custom!
    let mut gated_cfg = http_cfg("gated", &server_a.base_url);
    gated_cfg.auth_gated = true;
    let gated_provider = HttpByoShareProvider::new(gated_cfg, config.clone(), secrets.clone())?;
    let before_aud = server_a.requests().len();
    for rejected in [
        ShareAudienceKind::Custom,
        ShareAudienceKind::Org,
        ShareAudienceKind::Emails,
        ShareAudienceKind::RepoAccess,
    ] {
        assert!(!provider.supports_audience(rejected));
        let mut up = sample_upload("sh-aud", None, b"ok");
        up.audience_kind = rejected;
        let err = provider.publish(&core, up).await.unwrap_err();
        assert!(err.downcast_ref::<PreUploadError>().is_some());
    }
    for rejected in [
        ShareAudienceKind::AnyoneWithLink,
        ShareAudienceKind::Org,
        ShareAudienceKind::Emails,
        ShareAudienceKind::RepoAccess,
    ] {
        assert!(!gated_provider.supports_audience(rejected));
        let mut up = sample_upload("sh-gaud", None, b"ok");
        up.audience_kind = rejected;
        let err = gated_provider.publish(&core, up).await.unwrap_err();
        assert!(err.downcast_ref::<PreUploadError>().is_some());
    }
    assert!(gated_provider.supports_audience(ShareAudienceKind::Custom));
    assert_eq!(server_a.requests().len(), before_aud);

    // Binary/image/archive/PDF preflight enforced via shared artifact_shares helper.
    for payload in [
        b"\x89PNG\r\n\x1a\n".as_slice(),
        b"%PDF-1.7\n",
        b"PK\x03\x04zip",
    ] {
        let err = provider
            .publish(&core, sample_upload("sh-bin", None, payload))
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<PreUploadError>().is_some());
        assert!(format!("{err:#}").contains(UNSUPPORTED_BINARY_SHARE_ERROR));
    }
    assert_eq!(server_a.requests().len(), before_aud);

    // Returned `shareUrl`/`url` validation.
    for bad_share_url in [
        "http://evil.example.test/view/1",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "https://u:p@share.example.test/view/1",
    ] {
        let u = bad_share_url.to_owned();
        server_a.set_handler(move |_| MockResp::json(200, json!({ "id": "id1", "shareUrl": u })));
        assert!(
            provider
                .publish(&core, sample_upload("sh-u", None, b"ok"))
                .await
                .is_err()
        );
    }

    // Valid-JSON oversize cap (`MAX_RESPONSE_BYTES + 1`, Content-Length AND chunked)
    // MUST fail, while valid JSON of EXACTLY `MAX_RESPONSE_BYTES` (both Content-Length
    // AND chunked) MUST succeed!
    let cl_over = padded_valid_json(
        "big1",
        "https://share.example.test/big1",
        MAX_RESPONSE_BYTES + 1,
    );
    server_a.set_handler(move |_| MockResp {
        status: 200,
        reason: "OK",
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: cl_over.clone(),
        chunked: false,
    });
    assert!(
        provider
            .publish(&core, sample_upload("sh-big1", None, b"ok"))
            .await
            .is_err()
    );

    let ch_over = padded_valid_json(
        "big2",
        "https://share.example.test/big2",
        MAX_RESPONSE_BYTES + 1,
    );
    server_a.set_handler(move |_| MockResp {
        status: 200,
        reason: "OK",
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: ch_over.clone(),
        chunked: true,
    });
    assert!(
        provider
            .publish(&core, sample_upload("sh-big2", None, b"ok"))
            .await
            .is_err()
    );

    for (chunked, id) in [(false, "exact-cl"), (true, "exact-ch")] {
        let exact = padded_valid_json(
            id,
            &format!("https://share.example.test/{id}"),
            MAX_RESPONSE_BYTES,
        );
        server_a.set_handler(move |_| MockResp {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: exact.clone(),
            chunked,
        });
        let exact_res = provider
            .publish(&core, sample_upload("sh-exact", None, b"ok"))
            .await?;
        assert_eq!(exact_res.remote_id, id);
    }

    // Reject silent `remote_id` swap (or non-string id) on PUT update; allow matching or omitted id.
    server_a.set_handler(|_| {
        MockResp::json(
            200,
            json!({ "id": "rem-swapped", "url": "https://share.example.test/rem-swapped" }),
        )
    });
    assert!(
        provider
            .update(&core, sample_upload("sh-swp", Some("rem-1"), b"v2"))
            .await
            .is_err(),
        "endpoint swapping remote_id on PUT update must fail"
    );
    server_a.set_handler(|_| {
        MockResp::json(
            200,
            json!({ "id": 999, "url": "https://share.example.test/rem-1" }),
        )
    });
    assert!(
        provider
            .update(&core, sample_upload("sh-num", Some("rem-1"), b"v2"))
            .await
            .is_err(),
        "non-string remote_id on PUT update must fail"
    );
    server_a
        .set_handler(|_| MockResp::json(200, json!({ "url": "https://share.example.test/rem-1" })));
    let kept = provider
        .update(&core, sample_upload("sh-ok", Some("rem-1"), b"v2"))
        .await?;
    assert_eq!(kept.remote_id, "rem-1");

    // URL-encoding of `remote_id` (`a/b`, `%2e%2e`) and rejection of `.` / `..`.
    server_a.set_handler(|req| match req.method.as_str() {
        "PUT" => MockResp::json(200, json!({ "url": "https://share.example.test/ok" })),
        "DELETE" => MockResp::empty(204),
        _ => MockResp::empty(404),
    });
    let before_enc = server_a.requests().len();
    provider
        .update(&core, sample_upload("sh-e1", Some("a/b"), b"v2"))
        .await?;
    provider
        .update(&core, sample_upload("sh-e2", Some("%2e%2e"), b"v2"))
        .await?;
    provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: "sh-e1".into(),
                remote_id: Some("a/b".into()),
                source_key: "s".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    let enc_paths: Vec<String> = server_a.requests()[before_enc..]
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    assert_eq!(
        enc_paths,
        vec![
            "PUT /shares/a%2Fb",
            "PUT /shares/%252e%252e",
            "DELETE /shares/a%2Fb",
        ]
    );
    for bad_id in [".", "..", "bad\nid"] {
        assert!(
            provider
                .update(&core, sample_upload("sh-bad", Some(bad_id), b"v"))
                .await
                .is_err()
        );
        assert!(
            provider
                .revoke(
                    &core,
                    ShareRevoke {
                        share_id: "sh-bad".into(),
                        remote_id: Some(bad_id.into()),
                        source_key: "s".into(),
                        revoked_at_ms: 1,
                        workspace_path: None,
                    },
                )
                .await
                .is_err()
        );
    }

    // 201 Created succeeds on publish; 202 Accepted (even with valid JSON id/url)
    // MUST fail as an uncertain upload error (NOT PreUploadError / UploadGraceActiveError)
    // on BOTH publish and update, and Core share_create MUST NOT mark it active!
    server_a.set_handler(|_| {
        MockResp::json(
            201,
            json!({ "id": "created-1", "url": "https://share.example.test/created-1" }),
        )
    });
    let created_res = provider
        .publish(&core, sample_upload("sh-201", None, b"ok"))
        .await?;
    assert_eq!(created_res.remote_id, "created-1");

    server_a.set_handler(|_| {
        MockResp::json(
            202,
            json!({ "id": "r1", "url": "https://share.example.test/r1" }),
        )
    });
    let pub_202_err = provider
        .publish(&core, sample_upload("sh-202-pub", None, b"ok"))
        .await
        .expect_err("202 Accepted must not be treated as completed publish");
    assert!(pub_202_err.downcast_ref::<PreUploadError>().is_none());
    assert!(
        pub_202_err
            .downcast_ref::<UploadGraceActiveError>()
            .is_none()
    );
    let upd_202_err = provider
        .update(&core, sample_upload("sh-202-upd", Some("r1"), b"ok"))
        .await
        .expect_err("202 Accepted must not be treated as completed update");
    assert!(upd_202_err.downcast_ref::<PreUploadError>().is_none());
    assert!(
        upd_202_err
            .downcast_ref::<UploadGraceActiveError>()
            .is_none()
    );

    let ws_202 = tempfile::tempdir()?;
    fs_err::write(ws_202.path().join("accepted.md"), "# Accepted\n")?;
    let provider_202 = Arc::new(HttpByoShareProvider::new(
        http_cfg("byo-202", &server_a.base_url),
        config.clone(),
        secrets.clone(),
    )?);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(0));
    core.state.shares.set_test_providers(vec![provider_202]);
    let tid_202 = create_thread(&core, "BYO 202 Thread", ws_202.path())?;
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid_202,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "byo-202",
                    "targetKind": "file",
                    "targetRef": "accepted.md",
                })),
            },
        )
        .await
        .is_err(),
        "Core share_create must fail when endpoint returns 202 Accepted"
    );
    let (state_202, uncertain_202): (String, i64) = core.state.store.lock().conn.query_row(
        "SELECT state, upload_uncertain FROM artifact_shares WHERE provider = 'byo-202' LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(state_202, "pending_revoke");
    assert_eq!(uncertain_202, 1);

    // test_connection: 200/405 succeed, 401/403 fail.
    server_a.set_handler(|_| MockResp::empty(405));
    assert!(provider.test_connection(None).await.is_ok());
    server_a.set_handler(|_| MockResp::empty(401));
    assert!(provider.test_connection(None).await.is_err());

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 8. Strict HTTP revocation confirmation (deterministic, zero sleeps):
//    rejects 202 Accepted, non-JSON 200/404, and 200 {"revoked": false};
//    confirms on 204, 410 (DELETE), and explicit JSON {"revoked": true}.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_revoke_strict_confirmation_rejects_202_html_and_negative_ack() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    fs_err::write(ws.path().join("doc.md"), "# Doc\n")?;

    let mode = Arc::new(AtomicUsize::new(0));
    let mode_bg = mode.clone();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/shares") => MockResp::empty(503),
        ("POST", "/shares/revoke-by-source") => match mode_bg.load(Ordering::SeqCst) {
            0 => MockResp::json(200, json!({ "revoked": false })),
            1 => MockResp::empty(202),
            2 => MockResp::html(200, "<html>ok</html>"),
            3 => MockResp::json(404, json!({})),
            4 => MockResp::json(404, json!({ "revoked": true })),
            5 => MockResp::empty(204),
            _ => MockResp::json(200, json!({ "revoked": true })),
        },
        ("DELETE", "/shares/rem-del") => match mode_bg.load(Ordering::SeqCst) {
            10 => MockResp::empty(202),
            11 => MockResp::html(404, "<html>not found</html>"),
            12 => MockResp::json(404, json!({})),
            13 => MockResp::json(200, json!({ "revoked": false })),
            14 => MockResp::empty(200),
            15 => MockResp::json(410, json!({ "revoked": false })),
            16 => MockResp::empty(410),
            17 => MockResp::json(404, json!({ "revoked": true })),
            18 => MockResp::json(200, json!({ "revoked": true })),
            _ => MockResp::empty(204),
        },
        _ => MockResp::empty(404),
    })
    .await;

    let provider = Arc::new(HttpByoShareProvider::new(
        http_cfg("byo", &server.base_url),
        config,
        secrets,
    )?);
    let core = make_core(dir.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(0));
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Revoke Thread", ws.path())?;

    // Uncertain publish failure records `PendingRevoke` with `remote_id == None`.
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "byo",
                    "targetKind": "file",
                    "targetRef": "doc.md",
                })),
            },
        )
        .await
        .is_err()
    );
    let share_id: String = core.state.store.lock().conn.query_row(
        "SELECT id FROM artifact_shares WHERE provider = 'byo' LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(row.remote_id, None);

    // Deterministically drive `share_revoke` through Core while endpoint returns
    // `200 {"revoked": false}`, `202 Accepted`, and `200` HTML — row MUST stay PendingRevoke!
    for reject_mode in [0usize, 1, 2] {
        mode.store(reject_mode, Ordering::SeqCst);
        let res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_revoke".into(),
                input: Some(json!({ "id": share_id })),
            },
        )
        .await?;
        assert_eq!(
            res["share"]["state"].as_str(),
            Some("pending_revoke"),
            "mode {reject_mode} must NOT confirm Revoked: {res}"
        );
        assert_eq!(
            get_share(&core.state.store.lock(), &share_id)?
                .unwrap()
                .state,
            ShareState::PendingRevoke
        );
    }

    // Direct provider checks for revoke-by-source (404 {} / 404 {"revoked": true} fail; 204 ok).
    let by_source = ShareRevoke {
        share_id: share_id.clone(),
        remote_id: None,
        source_key: row.source_key.clone(),
        revoked_at_ms: 100,
        workspace_path: None,
    };
    for reject_mode in [0usize, 1, 2, 3, 4] {
        mode.store(reject_mode, Ordering::SeqCst);
        assert!(provider.revoke(&core, by_source.clone()).await.is_err());
    }
    mode.store(5, Ordering::SeqCst);
    provider.revoke(&core, by_source).await?;

    // Switch mock to `200 {"revoked": true}` -> Core transitions PendingRevoke -> Revoked!
    mode.store(6, Ordering::SeqCst);
    let confirmed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(confirmed["share"]["state"].as_str(), Some("revoked"));
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );

    // DELETE /shares/<id>: reject 202, HTML 404, 404 {}, 200 {"revoked": false},
    // empty 200, and 410 {"revoked": false}; accept 410 empty, 404 {"revoked": true},
    // 200 {"revoked": true}, and 204!
    let by_id = ShareRevoke {
        share_id,
        remote_id: Some("rem-del".into()),
        source_key: row.source_key,
        revoked_at_ms: 200,
        workspace_path: None,
    };
    for reject_mode in [10usize, 11, 12, 13, 14, 15] {
        mode.store(reject_mode, Ordering::SeqCst);
        assert!(
            provider.revoke(&core, by_id.clone()).await.is_err(),
            "DELETE mode {reject_mode} must fail"
        );
    }
    for ok_mode in [16usize, 17, 18, 19] {
        mode.store(ok_mode, Ordering::SeqCst);
        provider.revoke(&core, by_id.clone()).await?;
    }

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 9. Grace fence + live-sync reschedule end-to-end with real Core and real
//    `HttpByoShareProvider` over loopback HTTP (`start_paused = true`).
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn http_live_sync_grace_fence_reschedules_without_pausing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());

    let put_calls = Arc::new(AtomicUsize::new(0));
    let last_put_text = Arc::new(Mutex::new(None::<String>));
    let put_calls_bg = put_calls.clone();
    let last_put_bg = last_put_text.clone();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/shares") => MockResp::json(
            200,
            json!({ "id": "rem-1", "url": "https://share.example.test/rem-1" }),
        ),
        ("PUT", "/shares/rem-1") => {
            let n = put_calls_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return MockResp::empty(503);
            }
            if n == 2 {
                // 202 Accepted with valid JSON must NOT be treated as completed update!
                return MockResp::json(
                    202,
                    json!({ "id": "rem-1", "url": "https://share.example.test/rem-1" }),
                );
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&req.body)
                && let Some(b64) = v["bytesBase64"].as_str()
                && let Ok(bytes) = B64.decode(b64)
                && let Ok(text) = String::from_utf8(bytes)
            {
                *last_put_bg.lock() = Some(text);
            }
            MockResp::json(
                200,
                json!({ "id": "rem-1", "url": "https://share.example.test/rem-1" }),
            )
        }
        _ => MockResp::empty(404),
    })
    .await;

    let (core, events_notify) = make_core_with_events(dir.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    let provider = Arc::new(HttpByoShareProvider::new(
        http_cfg("byo-live", &server.base_url),
        config,
        secrets,
    )?);
    core.state.shares.set_test_providers(vec![provider]);

    let tid = create_thread(&core, "BYO Live Grace Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Live Grace Brief",
            "summary": "Initial",
            "text": "# Version 1\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "byo-live",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let v1_sha = created["share"]["sha256"].as_str().unwrap().to_owned();

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "# Version 2\n",
            })),
        },
    )
    .await?;
    wait_on_notify(&server.responded, || put_calls.load(Ordering::SeqCst) >= 1).await;
    assert!(
        yield_until(|| {
            core.state
                .shares
                .uncertain_upload_grace_remaining(&share_id)
                .is_some()
        })
        .await,
        "1st live-sync PUT (503) must fail and arm 120s grace"
    );
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);

    advance_paused(Duration::from_secs(3)).await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);

    advance_paused(Duration::from_secs(110)).await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);
    let mid_list = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid })),
        },
    )
    .await?;
    assert!(
        mid_list["shares"][0].get("liveSyncError").is_none()
            || mid_list["shares"][0]["liveSyncError"].is_null(),
        "live sync must NOT pause during grace wait: {}",
        mid_list["shares"][0]
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .sha256,
        v1_sha
    );

    advance_paused(Duration::from_secs(10)).await;
    wait_on_notify(&events_notify, || {
        get_share(&core.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|r| r.revision == 2 && r.sha256 != v1_sha)
    })
    .await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 2);
    assert_eq!(last_put_text.lock().as_deref(), Some("# Version 2\n"));
    let v2_sha = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .sha256;

    // Second edit (v2 -> v3): PUT #3 returns 202 Accepted with valid JSON!
    // Must be treated as uncertain upload error (NOT completed), arm grace,
    // keep live-sync active, and automatically retry PUT #4 after grace!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 2,
                "text": "# Version 3\n",
            })),
        },
    )
    .await?;
    wait_on_notify(&server.responded, || put_calls.load(Ordering::SeqCst) >= 3).await;
    assert!(
        yield_until(|| {
            core.state
                .shares
                .uncertain_upload_grace_remaining(&share_id)
                .is_some()
        })
        .await,
        "202 Accepted on live-sync PUT must arm uncertain upload grace"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .revision,
        2,
        "202 Accepted must NOT advance committed revision"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .sha256,
        v2_sha
    );

    advance_paused(Duration::from_secs(123)).await;
    wait_on_notify(&events_notify, || {
        get_share(&core.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|r| r.revision == 3 && r.sha256 != v2_sha)
    })
    .await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 4);
    assert_eq!(last_put_text.lock().as_deref(), Some("# Version 3\n"));

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 10. Direct mutation-catching test for `HttpByoShareProvider::update` grace
//     fence: calling `provider.update` directly while grace is active returns
//     `UploadGraceActiveError` (NOT `PreUploadError`) with ZERO HTTP request.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn http_update_grace_fence_rejects_directly_without_http_request() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    fs_err::write(ws.path().join("grace.md"), "# v1\n")?;

    let put_calls = Arc::new(AtomicUsize::new(0));
    let put_calls_bg = put_calls.clone();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/shares") => MockResp::json(
            200,
            json!({ "id": "rem-grace", "url": "https://share.example.test/rem-grace" }),
        ),
        ("PUT", "/shares/rem-grace") => {
            put_calls_bg.fetch_add(1, Ordering::SeqCst);
            MockResp::empty(503)
        }
        _ => MockResp::empty(404),
    })
    .await;

    let core = make_core(dir.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    let provider = Arc::new(HttpByoShareProvider::new(
        http_cfg("byo-direct-grace", &server.base_url),
        config,
        secrets,
    )?);
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Direct Grace Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "byo-direct-grace",
                "targetKind": "file",
                "targetRef": "grace.md",
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Fail one manual `share_update` PUT (503) through Core to arm 120s uncertain grace.
    fs_err::write(ws.path().join("grace.md"), "# v2\n")?;
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid,
                operation: "share_update".into(),
                input: Some(json!({ "id": share_id })),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);
    assert!(
        core.state
            .shares
            .uncertain_upload_grace_remaining(&share_id)
            .is_some(),
        "failed PUT must arm uncertain upload grace"
    );

    // Switch mock PUT to 200 OK: if the grace check in `HttpByoShareProvider::update`
    // were removed, the direct call below would both hit the server and succeed!
    let put_calls_after = put_calls.clone();
    server.set_handler(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("PUT", "/shares/rem-grace") => {
            put_calls_after.fetch_add(1, Ordering::SeqCst);
            MockResp::json(
                200,
                json!({ "id": "rem-grace", "url": "https://share.example.test/rem-grace" }),
            )
        }
        _ => MockResp::empty(404),
    });

    let err = provider
        .update(
            &core,
            sample_upload(&share_id, Some("rem-grace"), b"# v2\n"),
        )
        .await
        .expect_err("direct provider.update during active grace must be refused");
    let grace_err = err
        .downcast_ref::<UploadGraceActiveError>()
        .expect("error must downcast to UploadGraceActiveError");
    assert!(grace_err.remaining > Duration::ZERO);
    assert!(
        err.downcast_ref::<PreUploadError>().is_none(),
        "grace error must NOT be wrapped in PreUploadError"
    );
    assert_eq!(
        put_calls.load(Ordering::SeqCst),
        1,
        "mock server must receive ZERO second PUT while grace is active"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 11. `ShareProvidersFile::build_providers` warns and skips unbuildable HTTP
//     entries constructed in-memory instead of aborting valid providers.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn build_providers_skips_unbuildable_entries_and_returns_valid_providers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;

    let server = MockServer::start(|_| {
        MockResp::json(
            200,
            json!({ "id": "rem-valid", "url": "https://share.example.test/rem-valid" }),
        )
    })
    .await;

    let mut bad_header = http_cfg("bad-header", "https://bad-header.example.test");
    bad_header.auth_header = "Host".into();
    let file = ShareProvidersFile {
        entries: vec![
            ProviderEntry::Http(http_cfg("bad-url", "ftp://bad.example")),
            ProviderEntry::Http(bad_header),
            ProviderEntry::Http(http_cfg("github-gist", &server.base_url)),
            ProviderEntry::Http(http_cfg("good-srv", &server.base_url)),
        ],
        extra: toml::Table::new(),
    };

    let built = file.build_providers(&config, secrets)?;
    let ids: Vec<&str> = built.iter().map(|p| p.id()).collect();
    assert_eq!(ids, vec!["good-srv"]);

    let published = built[0]
        .publish(&core, sample_upload("sh-good", None, b"# Valid\n"))
        .await?;
    assert_eq!(published.remote_id, "rem-valid");

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 12. Confirmed gone on `update` (`410` unless `{"revoked": false}`, or `404`
//     with `{"revoked": true}`) maps to `ShareError::RemoteGone` and settles
//     Core shares to `Revoked`; bare/HTML `404`, `410 {"revoked": false}`,
//     and `publish` 404/410 stay ordinary retryable errors.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn http_update_remote_gone_mapping_and_core_settlement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());

    let put_mode = Arc::new(AtomicUsize::new(0));
    let put_calls = Arc::new(AtomicUsize::new(0));
    let next_id = Arc::new(AtomicUsize::new(0));
    let put_mode_bg = put_mode.clone();
    let put_calls_bg = put_calls.clone();
    let next_id_bg = next_id.clone();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/shares") => {
            let m = put_mode_bg.load(Ordering::SeqCst);
            if m == 90 {
                return MockResp::empty(410);
            }
            if m == 91 {
                return MockResp::json(404, json!({ "revoked": true }));
            }
            let n = next_id_bg.fetch_add(1, Ordering::SeqCst) + 1;
            MockResp::json(
                200,
                json!({
                    "id": format!("rem-{n}"),
                    "url": format!("https://share.example.test/rem-{n}"),
                }),
            )
        }
        ("PUT", path) if path.starts_with("/shares/") => {
            put_calls_bg.fetch_add(1, Ordering::SeqCst);
            match put_mode_bg.load(Ordering::SeqCst) {
                1 => MockResp::empty(410),
                2 => MockResp::json(410, json!({ "revoked": true })),
                3 => MockResp::json(404, json!({ "revoked": true })),
                4 => MockResp::html(404, "<html>404</html>"),
                5 => MockResp::json(404, json!({})),
                6 => MockResp::json(404, json!({ "revoked": false })),
                7 => MockResp::json(410, json!({ "revoked": false })),
                _ => MockResp::empty(500),
            }
        }
        _ => MockResp::empty(404),
    })
    .await;

    let (core, events_notify) = make_core_with_events(dir.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    let provider = Arc::new(HttpByoShareProvider::new(
        http_cfg("byo-gone", &server.base_url),
        config,
        secrets,
    )?);
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // Direct provider checks: 410 empty, 410 {"revoked": true}, and 404 {"revoked": true}
    // map to ShareError::RemoteGone on update.
    for mode in [1usize, 2, 3] {
        put_mode.store(mode, Ordering::SeqCst);
        let err = provider
            .update(&core, sample_upload("sh-direct", Some("rem-d"), b"# v2\n"))
            .await
            .expect_err("gone update must fail");
        assert_eq!(
            err.downcast_ref::<ShareError>(),
            Some(&ShareError::RemoteGone),
            "PUT mode {mode} must map to ShareError::RemoteGone, got {err:#}"
        );
    }

    // Direct provider checks: HTML 404, empty JSON 404, 404 {"revoked": false}, and
    // 410 {"revoked": false} MUST NOT map to ShareError::RemoteGone.
    for mode in [4usize, 5, 6, 7] {
        put_mode.store(mode, Ordering::SeqCst);
        let err = provider
            .update(&core, sample_upload("sh-keep", Some("rem-k"), b"# v2\n"))
            .await
            .expect_err("non-2xx update must fail");
        assert!(
            err.downcast_ref::<ShareError>().is_none(),
            "PUT mode {mode} must NOT map to ShareError::RemoteGone"
        );
        assert!(err.downcast_ref::<PreUploadError>().is_none());
    }

    // Direct provider checks: publish NEVER maps 410 or 404 {"revoked": true} to RemoteGone.
    for mode in [90usize, 91] {
        put_mode.store(mode, Ordering::SeqCst);
        let err = provider
            .publish(&core, sample_upload("sh-pub-gone", None, b"# v1\n"))
            .await
            .expect_err("publish 410/404 must fail");
        assert!(
            err.downcast_ref::<ShareError>().is_none(),
            "publish mode {mode} must NEVER map to ShareError::RemoteGone"
        );
    }

    // End-to-end Core check A: live-sync PUT returning 410 Gone marks share Revoked
    // and stops retrying!
    put_mode.store(0, Ordering::SeqCst);
    let tid = create_thread(&core, "RemoteGone Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Gone Brief",
            "summary": "Initial",
            "text": "# v1\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    let live_created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "byo-gone",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let live_share_id = live_created["share"]["id"].as_str().unwrap().to_owned();

    put_mode.store(1, Ordering::SeqCst); // 410 Gone empty
    let puts_before_410 = put_calls.load(Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "# v2\n",
            })),
        },
    )
    .await?;
    wait_on_notify(&events_notify, || {
        get_share(&core.state.store.lock(), &live_share_id)
            .ok()
            .flatten()
            .is_some_and(|r| r.state == ShareState::Revoked)
    })
    .await;
    let revoked_row = get_share(&core.state.store.lock(), &live_share_id)?.unwrap();
    assert_eq!(revoked_row.state, ShareState::Revoked);
    assert!(!revoked_row.live_sync);
    assert_eq!(revoked_row.remote_id, None);
    assert_eq!(revoked_row.url, "");
    assert_eq!(put_calls.load(Ordering::SeqCst), puts_before_410 + 1);
    advance_paused(Duration::from_secs(300)).await;
    assert_eq!(
        put_calls.load(Ordering::SeqCst),
        puts_before_410 + 1,
        "live sync must stop retrying after 410 RemoteGone"
    );

    // End-to-end Core check B: manual share_update returning 404 {"revoked": true}
    // marks the local share Revoked!
    put_mode.store(0, Ordering::SeqCst);
    fs_err::write(ws.path().join("gone404.md"), "# v1\n")?;
    let f404_created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "byo-gone",
                "targetKind": "file",
                "targetRef": "gone404.md",
            })),
        },
    )
    .await?;
    let f404_id = f404_created["share"]["id"].as_str().unwrap().to_owned();
    fs_err::write(ws.path().join("gone404.md"), "# v2\n")?;
    put_mode.store(3, Ordering::SeqCst); // 404 {"revoked": true}
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": f404_id })),
            },
        )
        .await
        .is_err()
    );
    let f404_row = get_share(&core.state.store.lock(), &f404_id)?.unwrap();
    assert_eq!(f404_row.state, ShareState::Revoked);
    assert_eq!(f404_row.remote_id, None);

    // End-to-end Core check C: HTML 404 and 410 {"revoked": false} keep active shares
    // Active and retryable (NEVER revoked as RemoteGone)!
    for (filename, mode) in [("keep-html404.md", 4usize), ("keep-neg410.md", 7usize)] {
        put_mode.store(0, Ordering::SeqCst);
        fs_err::write(ws.path().join(filename), "# v1\n")?;
        let created = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "byo-gone",
                    "targetKind": "file",
                    "targetRef": filename,
                })),
            },
        )
        .await?;
        let sid = created["share"]["id"].as_str().unwrap().to_owned();
        let orig_remote = get_share(&core.state.store.lock(), &sid)?
            .unwrap()
            .remote_id;
        assert!(orig_remote.is_some());

        fs_err::write(ws.path().join(filename), "# v2\n")?;
        put_mode.store(mode, Ordering::SeqCst);
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: tid.clone(),
                    operation: "share_update".into(),
                    input: Some(json!({ "id": sid })),
                },
            )
            .await
            .is_err()
        );
        let row = get_share(&core.state.store.lock(), &sid)?.unwrap();
        assert_eq!(
            row.state,
            ShareState::Active,
            "mode {mode} must keep share Active and retryable"
        );
        assert_eq!(row.remote_id, orig_remote);
    }

    core.state.agent.shutdown();
    Ok(())
}
