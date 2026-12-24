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
        OutstandingSharesError, ProviderEntry, ShareProviderAction, ShareProvidersFile,
        build_auth_value, delete_provider, ensure_not_reserved, has_outstanding_shares,
        outstanding_shares_error, read_secret, save_provider, secret_account, validate_url,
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
        |f| f(&store),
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
    assert!(delete_provider(&config, &secrets, |f| f(&store), "foo")?);
    assert_eq!(secrets.read(&model_acct)?, "model-api-key-123");
    assert_eq!(secrets.read_optional(&share_acct)?, None);

    // Deleting the model provider's secret never deletes a saved BYO provider's secret.
    let cfg2 = save_provider(
        &config,
        &secrets,
        |f| f(&store),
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
        |f| f(&store),
        http_cfg(&max_id, "https://share.example.test"),
        None,
    )?;
    let too_long = "a".repeat(MAX_PROVIDER_ID_LEN + 1);
    assert!(
        save_provider(
            &config,
            &secrets,
            |f| f(&store),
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
        |f| f(&store),
        http_cfg("http-two", "https://two.example.test"),
        Some("tok-two"),
    )?;
    let mut updated_future = http_cfg("http-future", "https://future.example.test");
    updated_future.label = "HTTP Future Renamed".into();
    save_provider(
        &config,
        &secrets,
        |f| f(&store),
        updated_future,
        Some("tok-fut"),
    )?;
    assert!(delete_provider(
        &config,
        &secrets,
        |f| f(&store),
        "http-two"
    )?);

    // Refuses saving reserved built-in ID or overwriting/deleting preserved Unknown entries.
    assert!(
        save_provider(
            &config,
            &secrets,
            |f| f(&store),
            http_cfg("github-gist", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(
        save_provider(
            &config,
            &secrets,
            |f| f(&store),
            http_cfg("http-bad", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(
        save_provider(
            &config,
            &secrets,
            |f| f(&store),
            http_cfg("future-s3", "https://clash.example.test"),
            None,
        )
        .is_err()
    );
    assert!(delete_provider(&config, &secrets, |f| f(&store), "http-bad").is_err());
    assert!(delete_provider(&config, &secrets, |f| f(&store), "future-s3").is_err());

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
        |f| f(&store),
        http_cfg("guarded", "https://orig.example.test"),
        Some("guard-secret"),
    )?;
    insert_share_row(&store, "sh-1", "guarded", "active", 0, 0)?;
    let acct = secret_account(&config, "guarded");
    let toml_before = fs_err::read_to_string(&providers_path)?;

    // Active share: URL change and delete MUST fail with `ActiveOrPending` and keep TOML + secret intact.
    assert!(has_outstanding_shares(&store, "guarded")?);
    assert!(matches!(
        outstanding_shares_error(&store, "guarded", ShareProviderAction::ChangeUrl)?,
        Some(OutstandingSharesError::ActiveOrPending { ref provider_id, action })
            if provider_id == "guarded" && action == ShareProviderAction::ChangeUrl
    ));
    let url_err = save_provider(
        &config,
        &secrets,
        |f| f(&store),
        http_cfg("guarded", "https://new-host.example.test"),
        Some("new-secret"),
    )
    .expect_err("URL change with active share must fail");
    assert!(matches!(
        url_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == ShareProviderAction::ChangeUrl
    ));
    let del_err = delete_provider(&config, &secrets, |f| f(&store), "guarded")
        .expect_err("delete with active share must fail");
    assert!(matches!(
        del_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == ShareProviderAction::Delete
    ));
    assert_eq!(fs_err::read_to_string(&providers_path)?, toml_before);
    assert!(secrets.read_optional(&acct)?.is_some());

    // Same-URL label/secret update MUST still be allowed while share is active!
    let mut same_url = http_cfg("guarded", "https://orig.example.test");
    same_url.label = "Guarded Renamed".into();
    let saved = save_provider(&config, &secrets, |f| f(&store), same_url, Some("rotated"))?;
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
        |f| f(&store),
        http_cfg("guarded", "https://readded.example.test"),
        Some("new-tok"),
    )
    .expect_err("re-adding a hand-deleted provider ID with active shares must be refused");
    assert!(matches!(
        readd_err.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
            if provider_id == "guarded" && *action == ShareProviderAction::ReAdd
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
        let expect_err = |err: &anyhow::Error, expected_action: ShareProviderAction| match (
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
            |f| f(&store),
            http_cfg("guarded", "https://new-host.example.test"),
            None,
        )
        .expect_err("expected URL change blocked");
        assert!(
            expect_err(&err, ShareProviderAction::ChangeUrl),
            "wrong error on URL change for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        let err = delete_provider(&config, &secrets, |f| f(&store), "guarded")
            .expect_err("expected delete blocked");
        assert!(
            expect_err(&err, ShareProviderAction::Delete),
            "wrong error on delete for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        write_private(&providers_path, "")?;
        let err = save_provider(
            &config,
            &secrets,
            |f| f(&store),
            http_cfg("guarded", "https://readded.example.test"),
            None,
        )
        .expect_err("expected re-add blocked");
        assert!(
            expect_err(&err, ShareProviderAction::ReAdd),
            "wrong error on re-add for state={state} uncertain={uncertain} in_flight={in_flight}: {err:#}"
        );
        write_private(&providers_path, &toml_before)?;
    }

    // Active + abandoned together prioritizes `ActiveOrPending`.
    insert_share_row(&store, "sh-2", "guarded", "active", 0, 0)?;
    assert!(matches!(
        outstanding_shares_error(&store, "guarded", ShareProviderAction::Delete)?,
        Some(OutstandingSharesError::ActiveOrPending { ref provider_id, action })
            if provider_id == "guarded" && action == ShareProviderAction::Delete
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
        outstanding_shares_error(&store, "guarded", ShareProviderAction::Delete)?,
        None
    );
    let moved = save_provider(
        &config,
        &secrets,
        |f| f(&store),
        http_cfg("guarded", "https://new-host.example.test"),
        Some("moved-secret"),
    )?;
    assert_eq!(moved.url, "https://new-host.example.test");
    assert!(delete_provider(
        &config,
        &secrets,
        |f| f(&store),
        "guarded"
    )?);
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
        |f| f(&store),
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
    let renamed_a = save_provider(&config, &secrets, |f| f(&store), renamed_a, None)?;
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
        |f| f(&store),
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
        |f| f(&store),
        http_cfg("acme", "https://a.example.test"),
        None,
    )?;
    assert_eq!(read_secret(&secrets, &config, &back_to_a)?, None);
    let cfg_b = save_provider(
        &config,
        &secrets,
        |f| f(&store),
        http_cfg("acme", "https://b.example.test"),
        None,
    )?;

    // Empty-string secret (`Some("")`) deletes the slot ONLY AFTER `save_to` succeeds!
    let saved_b = save_provider(
        &config,
        &secrets,
        |f| f(&store),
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
            |f| f(&store),
            http_cfg("acme-ro", "https://ro.example.test"),
            Some("keep-on-write-fail"),
        )?;
        let ro_acct = secret_account(&ro_cfg, "acme-ro");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500))?;
        let res = save_provider(&ro_cfg, &secrets, |f| f(&store), ro_saved.clone(), Some(""));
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
    assert!(save_provider(&config, &secrets, |f| f(&store), saved_b.clone(), Some("")).is_err());
    secrets.fail_delete.store(false, Ordering::SeqCst);
    save_provider(&config, &secrets, |f| f(&store), saved_b.clone(), Some(""))?;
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
    assert!(delete_provider(&config, &secrets, |f| f(&store), "acme").is_err());
    let still_there = ShareProvidersFile::load_from(&providers_path)?;
    assert_eq!(still_there.entries.len(), 1);
    assert_eq!(still_there.entries[0].id().as_deref(), Some("acme"));

    secrets.fail_delete.store(false, Ordering::SeqCst);
    assert!(delete_provider(&config, &secrets, |f| f(&store), "acme")?);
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
        |f| f(&store),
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

const TEST_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

async fn wait_on_notify(
    notify: &Notify,
    awaited: &str,
    mut pred: impl FnMut() -> bool,
    mut observe: impl FnMut() -> String,
) {
    let deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if pred() {
            return;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out after {TEST_WAIT_TIMEOUT:?} waiting for {awaited}; last observed: {}",
                observe()
            );
        }
        let _ = tokio::time::timeout(remaining, notified).await;
    }
}

async fn wait_until(
    awaited: &str,
    mut pred: impl FnMut() -> bool,
    mut observe: impl FnMut() -> String,
) {
    let deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        if pred() {
            return;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out after {TEST_WAIT_TIMEOUT:?} waiting for {awaited}; last observed: {}",
                observe()
            );
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(5))).await;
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
        images: vec![],
        image_slots: vec![],
        had_images: false,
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
    let cfg = save_provider(
        &config,
        secrets.as_ref(),
        |f| f(&core.state.store.lock()),
        cfg,
        Some("raw-secret-token"),
    )?;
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
        save_provider(
            &config,
            secrets.as_ref(),
            |f| f(&core.state.store.lock()),
            http_cfg("dest-check", "https://orig.example.test"),
            Some("never-forward-token"),
        )?;
        save_provider(
            &config,
            secrets.as_ref(),
            |f| f(&core.state.store.lock()),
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
//    `HttpByoShareProvider` over loopback HTTP (real time with short
//    per-instance grace and retry timing).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_live_sync_grace_fence_reschedules_without_pausing() -> Result<()> {
    const TEST_GRACE_MS: i64 = 10_000;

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
    // A 10 s grace window gives ~9.5 s of scheduling slack beyond the 375 ms
    // 5-attempt retry schedule sum; once mid-grace assertions pass, we expire
    // the test grace deadline and wake the parked retry task so the test stays
    // sub-second while exercising the exact rescheduled retry path.
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(TEST_GRACE_MS));
    core.state.shares.set_live_sync_retry_timing_for_test(
        vec![
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(75),
            Duration::from_millis(100),
            Duration::from_millis(125),
        ],
        Duration::from_millis(50),
    );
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
    wait_on_notify(
        &server.responded,
        "1st live-sync PUT (503) to reach mock server",
        || put_calls.load(Ordering::SeqCst) >= 1,
        || format!("put_calls={}", put_calls.load(Ordering::SeqCst)),
    )
    .await;
    wait_until(
        "1st live-sync retry to hit grace fence and reschedule without sending HTTP",
        || {
            core.state
                .shares
                .grace_fenced_live_sync_reschedules_for_test()
                >= 1
        },
        || {
            format!(
                "reschedules={}, put_calls={}, grace_remaining={:?}",
                core.state
                    .shares
                    .grace_fenced_live_sync_reschedules_for_test(),
                put_calls.load(Ordering::SeqCst),
                core.state
                    .shares
                    .uncertain_upload_grace_remaining(&share_id),
            )
        },
    )
    .await;
    // Verify the fenced retry was scheduled past the 10 s grace window, then
    // wait past the entire 375 ms sum of `LIVE_SYNC_RETRY_DELAYS` (leaving
    // ~9.5 s of scheduling slack before the 10 s grace expires) to verify
    // directly that grace fencing neither spun retries nor burned the retry
    // budget into a pause.
    let scheduled_delay_1 = core
        .state
        .shares
        .live_sync_retry_delay_for_test(&share_id)
        .expect("grace-fenced live sync must keep a scheduled retry");
    assert!(
        scheduled_delay_1 >= Duration::from_secs(5),
        "grace-fenced retry must be scheduled past the 10 s grace window, got {scheduled_delay_1:?}"
    );
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        core.state
            .shares
            .grace_fenced_live_sync_reschedules_for_test(),
        1,
        "grace-fenced live sync must wait until remaining + slack instead of spinning retries"
    );
    assert!(
        core.state
            .shares
            .uncertain_upload_grace_remaining(&share_id)
            .is_some(),
        "1st live-sync PUT (503) must keep uncertain upload grace active across the retry budget window"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .sha256,
        v1_sha
    );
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

    core.state
        .shares
        .expire_grace_and_wake_live_sync_for_test(&share_id);
    wait_on_notify(
        &events_notify,
        "post-grace live-sync PUT #2 to commit brief v2",
        || {
            get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten()
                .is_some_and(|r| r.revision == 2 && r.sha256 != v1_sha)
        },
        || {
            let share = get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten();
            let puts = put_calls.load(Ordering::SeqCst);
            let reschedules = core
                .state
                .shares
                .grace_fenced_live_sync_reschedules_for_test();
            let grace_remaining = core
                .state
                .shares
                .uncertain_upload_grace_remaining(&share_id);
            format!(
                "share={share:?}, put_calls={puts}, reschedules={reschedules}, grace_remaining={grace_remaining:?}"
            )
        },
    )
    .await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 2);
    assert_eq!(last_put_text.lock().as_deref(), Some("# Version 2\n"));
    let v2_sha = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .sha256;

    // Second edit (v2 -> v3): PUT #3 returns 202 Accepted with valid JSON!
    // Must be treated as uncertain upload error (NOT completed), arm grace,
    // keep live-sync active, and automatically retry PUT #4 after grace!
    let reschedules_before_202 = core
        .state
        .shares
        .grace_fenced_live_sync_reschedules_for_test();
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
    wait_on_notify(
        &server.responded,
        "3rd live-sync PUT (202 Accepted) to reach mock server",
        || put_calls.load(Ordering::SeqCst) >= 3,
        || format!("put_calls={}", put_calls.load(Ordering::SeqCst)),
    )
    .await;
    wait_until(
        "202 Accepted live-sync retry to hit grace fence and reschedule",
        || {
            core.state.shares.grace_fenced_live_sync_reschedules_for_test()
                > reschedules_before_202
        },
        || {
            format!(
                "reschedules={} (before={reschedules_before_202}), put_calls={}, grace_remaining={:?}",
                core.state.shares.grace_fenced_live_sync_reschedules_for_test(),
                put_calls.load(Ordering::SeqCst),
                core.state.shares.uncertain_upload_grace_remaining(&share_id),
            )
        },
    )
    .await;
    assert_eq!(put_calls.load(Ordering::SeqCst), 3);
    assert!(
        core.state
            .shares
            .uncertain_upload_grace_remaining(&share_id)
            .is_some(),
        "202 Accepted on live-sync PUT must arm uncertain upload grace"
    );
    let scheduled_delay_2 = core
        .state
        .shares
        .live_sync_retry_delay_for_test(&share_id)
        .expect("202 Accepted grace-fenced live sync must keep a scheduled retry");
    assert!(
        scheduled_delay_2 >= Duration::from_secs(5),
        "202 Accepted retry must be scheduled past the 10 s grace window, got {scheduled_delay_2:?}"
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

    core.state
        .shares
        .expire_grace_and_wake_live_sync_for_test(&share_id);
    wait_on_notify(
        &events_notify,
        "post-grace live-sync PUT #4 to commit brief v3",
        || {
            get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten()
                .is_some_and(|r| r.revision == 3 && r.sha256 != v2_sha)
        },
        || {
            let share = get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten();
            let puts = put_calls.load(Ordering::SeqCst);
            let reschedules = core
                .state
                .shares
                .grace_fenced_live_sync_reschedules_for_test();
            let grace_remaining = core
                .state
                .shares
                .uncertain_upload_grace_remaining(&share_id);
            format!(
                "share={share:?}, put_calls={puts}, reschedules={reschedules}, grace_remaining={grace_remaining:?}"
            )
        },
    )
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

#[tokio::test]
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

#[tokio::test]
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
    core.state.shares.set_live_sync_retry_timing_for_test(
        vec![Duration::from_millis(25), Duration::from_millis(50)],
        Duration::from_millis(25),
    );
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
    wait_on_notify(
        &events_notify,
        "live-synced share to settle to ShareState::Revoked after 410 Gone",
        || {
            get_share(&core.state.store.lock(), &live_share_id)
                .ok()
                .flatten()
                .is_some_and(|r| r.state == ShareState::Revoked)
        },
        || {
            let share = get_share(&core.state.store.lock(), &live_share_id)
                .ok()
                .flatten();
            let puts = put_calls.load(Ordering::SeqCst);
            let has_retry = core
                .state
                .shares
                .has_live_sync_retry_for_test(&live_share_id);
            format!("share={share:?}, put_calls={puts}, has_retry={has_retry}")
        },
    )
    .await;
    let revoked_row = get_share(&core.state.store.lock(), &live_share_id)?.unwrap();
    assert_eq!(revoked_row.state, ShareState::Revoked);
    assert!(!revoked_row.live_sync);
    assert_eq!(revoked_row.remote_id, None);
    assert_eq!(revoked_row.url, "");
    assert_eq!(put_calls.load(Ordering::SeqCst), puts_before_410 + 1);
    assert!(
        !core
            .state
            .shares
            .has_live_sync_retry_for_test(&live_share_id),
        "live sync must not keep a retry timer after 410 RemoteGone"
    );
    assert!(
        !core.state.shares.is_watching(&live_share_id),
        "live sync must not keep a watcher after 410 RemoteGone"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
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

// ---------------------------------------------------------------------------
// 13. Condition #2 — `share_byo` actor gate: local `Actor::User` (non-shared)
//     allowed; phone (`Actor::RemoteControl`), linked peer (`Actor::Peer`),
//     shared client (`shared_client = true`), and agent turns
//     (`workflow::execute_in_turn`) are ALL refused, and forwarding to a peer
//     is refused before sending any bytes.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_actor_gate_refuses_phone_peer_shared_client_and_agent_allows_local_user()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);

    let tid = create_thread(&core, "Actor Gate Thread", ws.path())?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&tid)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }

    let req = |input: Value| Request::Workflow {
        thread_id: String::new(),
        operation: "share_byo".into(),
        input: Some(input),
    };

    // 1. Local desktop user (`Actor::User`, `shared_client = false`) -> ALLOWED!
    let listed =
        crate::session::handle_in(&core, Actor::User, req(json!({ "action": "list" })), None)
            .await?;
    assert_eq!(listed["providers"], json!([]));
    let saved = crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "save",
            "config": {
                "id": "gate-srv",
                "label": "Gate Server",
                "url": "https://gate.example.test",
            },
            "secret": "gate-tok",
        })),
        None,
    )
    .await?;
    assert_eq!(saved["provider"]["id"], "gate-srv");

    let ops = [
        json!({ "action": "list" }),
        json!({
            "action": "save",
            "config": { "id": "blocked", "label": "Blocked", "url": "https://b.example.test" },
            "secret": "nope",
        }),
        json!({ "action": "delete", "id": "gate-srv" }),
    ];

    // 2. Phone (`Actor::RemoteControl`) -> REFUSED!
    for input in &ops {
        let err = crate::session::handle_in(&core, Actor::RemoteControl, req(input.clone()), None)
            .await
            .expect_err("phone must be refused share_byo");
        assert_eq!(format!("{err:#}"), "Not available on this host");
    }

    // 3. Linked peer (`Actor::Peer(_)`) -> REFUSED!
    for input in &ops {
        let err = crate::session::handle_in(
            &core,
            Actor::Peer("linked-computer".into()),
            req(input.clone()),
            None,
        )
        .await
        .expect_err("linked peer must be refused share_byo");
        assert_eq!(format!("{err:#}"), "Not available on this host");
    }

    // 4. Shared client (`Actor::User`, `shared_client = true`) -> REFUSED!
    for input in &ops {
        let err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            req(input.clone()),
            None,
            crate::session::CallPolicy::default(),
            true,
        )
        .await
        .expect_err("shared client must be refused share_byo");
        assert_eq!(format!("{err:#}"), "Not available on this host");
    }

    // 5. Agent turn, tool definitions, and direct in-process paths skipping `handle_in` -> REFUSED.
    assert!(
        !crate::workflow::agent_may("share_byo"),
        "share_byo must not appear in AGENT_OPERATIONS"
    );
    assert!(
        crate::tools::definition("share_byo").is_err()
            && crate::tools::definitions()
                .all(|def| def.name != "share_byo" && def.operation != "share_byo"),
        "share_byo must not be registered as an agent tool"
    );
    for input in &ops {
        let err = crate::workflow::execute_in_turn(&core, &tid, "share_byo", input.clone(), None)
            .await
            .expect_err("agent turn must be refused share_byo");
        assert_eq!(format!("{err:#}"), "share_byo is not an agent tool");

        let direct_agent = crate::workflow::execute(&core, &tid, "share_byo", input.clone(), true)
            .await
            .expect_err("workflow::execute(agent=true) must refuse share_byo");
        assert_eq!(
            format!("{direct_agent:#}"),
            "share_byo is not an agent tool"
        );

        let session_agent = crate::workflow::execute_for_session(
            &core,
            &tid,
            "share_byo",
            input.clone(),
            true,
            false,
        )
        .await
        .expect_err("workflow::execute_for_session(agent=true) must refuse share_byo");
        assert_eq!(
            format!("{session_agent:#}"),
            "share_byo is not an agent tool"
        );

        let direct_dispatch = crate::artifact_shares::execute_workflow(
            &core,
            &tid,
            "share_byo",
            input.clone(),
            true,
            false,
            None,
            None,
        )
        .await
        .expect_err("artifact_shares::execute_workflow(agent=true) must refuse share_byo");
        assert_eq!(
            format!("{direct_dispatch:#}"),
            "share_byo is not an agent tool"
        );

        let direct_shared = crate::workflow::execute_for_session(
            &core,
            &tid,
            "share_byo",
            input.clone(),
            false,
            true,
        )
        .await
        .expect_err("workflow::execute_for_session(shared_client=true) must refuse share_byo");
        assert_eq!(format!("{direct_shared:#}"), "Not available on this host");

        let mut peer_out = crate::workflow::PeerExecOut::default();
        let direct_peer = crate::workflow::execute_for_peer(
            &core,
            &tid,
            "share_byo",
            input.clone(),
            &Actor::Peer("peer-host".into()),
            &crate::session::CallPolicy::default(),
            &mut peer_out,
        )
        .await
        .expect_err("workflow::execute_for_peer must refuse share_byo");
        assert_eq!(format!("{direct_peer:#}"), "Not available on this host");
    }

    // 6. Forwarding `share_byo` to a linked peer MUST be refused before sending anything!
    struct CountingSession(Arc<AtomicUsize>);
    impl crate::peers::Session for CountingSession {
        fn request(
            &self,
            _request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(json!({})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
        }
    }
    let forwarded = Arc::new(AtomicUsize::new(0));
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        Arc::new(CountingSession(forwarded.clone())),
    )))?;
    let fwd_err = crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "save",
            "host": "peer-host",
            "config": { "id": "fwd", "label": "Fwd", "url": "https://fwd.example.test" },
            "secret": "never-forward-secret",
        })),
        None,
    )
    .await
    .expect_err("share_byo must never forward to a linked peer");
    assert_eq!(format!("{fwd_err:#}"), "Not available on this host");
    assert_eq!(forwarded.load(Ordering::SeqCst), 0);

    // Local user's saved provider survived all refused attempts untouched.
    let still =
        crate::session::handle_in(&core, Actor::User, req(json!({ "action": "list" })), None)
            .await?;
    assert_eq!(still["providers"].as_array().unwrap().len(), 1);
    assert_eq!(still["providers"][0]["id"], "gate-srv");

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 14. Condition #1 + Fold P1 #2 + Opus P2 #3 — Lock-free secret I/O proven
//     via `try_lock()` during BOTH `secrets.save()` AND `secrets.delete()`,
//     atomic re-check race regression tests for BOTH `delete` (preserving &
//     restoring credentials so an authenticated `revoke` still succeeds!)
//     and `save` (URL change via `with_store`, zero `#[cfg(test)]` hooks!).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_delete_and_save_races_drop_store_lock_and_abort_on_recheck() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let core = make_core(dir.path())?;

    let expected_auth = "Bearer del-tok-123";
    let revoke_hits = Arc::new(AtomicUsize::new(0));
    let revoke_hits_bg = revoke_hits.clone();
    let revoke_server = MockServer::start(move |req| {
        if req.headers.get("authorization").map(String::as_str) != Some(expected_auth) {
            return MockResp::empty(401);
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("DELETE", "/shares/rem-race-del") => {
                revoke_hits_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::empty(204)
            }
            _ => MockResp::empty(404),
        }
    })
    .await;

    struct RacingSecrets {
        inner: MemorySecrets,
        core: Core,
        arm_delete_race: AtomicBool,
        raced_provider: String,
        save_calls: AtomicUsize,
        delete_calls: AtomicUsize,
        race_triggered: AtomicBool,
    }
    impl Secrets for RacingSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            // Instant failure (never hang) if `store.lock()` is ever held during `secrets.save()`!
            let _guard = self
                .core
                .state
                .store
                .try_lock()
                .expect("store.lock() must NOT be held during secrets.save()");
            drop(_guard);
            self.save_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.save(account, key)
        }
        fn read(&self, account: &str) -> Result<String> {
            self.inner.read(account)
        }
        fn read_optional(&self, account: &str) -> Result<Option<String>> {
            self.inner.read_optional(account)
        }
        fn delete(&self, account: &str) -> Result<()> {
            // Instant failure (never hang) if `store.lock()` is ever held during `secrets.delete()`!
            let guard = self
                .core
                .state
                .store
                .try_lock()
                .expect("store.lock() must NOT be held during secrets.delete()");
            self.delete_calls.fetch_add(1, Ordering::SeqCst);
            if self.arm_delete_race.swap(false, Ordering::SeqCst) {
                self.race_triggered.store(true, Ordering::SeqCst);
                insert_share_row(&guard, "sh-race-del", &self.raced_provider, "active", 0, 0)?;
                guard.conn.execute(
                    "UPDATE artifact_shares SET remote_id = 'rem-race-del' WHERE id = 'sh-race-del'",
                    [],
                )?;
            }
            drop(guard);
            self.inner.delete(account)
        }
    }

    let racing_secrets = Arc::new(RacingSecrets {
        inner: MemorySecrets::default(),
        core: core.clone(),
        arm_delete_race: AtomicBool::new(false),
        raced_provider: "race-del".into(),
        save_calls: AtomicUsize::new(0),
        delete_calls: AtomicUsize::new(0),
        race_triggered: AtomicBool::new(false),
    });
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), racing_secrets.clone());

    let call = |input: Value| {
        let c = core.clone();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_byo".into(),
                    input: Some(input),
                },
            )
            .await
        }
    };

    // Part A: Successful URL-change `save` exercising `try_lock()` on BOTH `secrets.save` AND `secrets.delete`!
    call(json!({
        "action": "save",
        "config": { "id": "move-ok", "label": "Move OK", "url": "https://m1.example.test" },
        "secret": "m1-tok",
    }))
    .await?;
    call(json!({
        "action": "save",
        "config": { "id": "move-ok", "label": "Move OK", "url": "https://m2.example.test" },
    }))
    .await?;
    call(json!({
        "action": "save",
        "config": { "id": "move-ok", "label": "Move OK", "url": "https://m3.example.test" },
        "secret": "m3-tok",
    }))
    .await?;
    assert!(racing_secrets.save_calls.load(Ordering::SeqCst) >= 2);
    assert!(racing_secrets.delete_calls.load(Ordering::SeqCst) >= 1);

    // Part B: `delete` race — active share appears during `secrets.delete()`.
    // Must abort, leave TOML intact, RESTORE original credentials, AND allow authenticated revoke!
    call(json!({
        "action": "save",
        "config": {
            "id": "race-del",
            "label": "Race Delete",
            "url": revoke_server.base_url,
        },
        "secret": "del-tok-123",
    }))
    .await?;
    let toml_before_del = fs_err::read_to_string(&providers_path)?;

    racing_secrets.arm_delete_race.store(true, Ordering::SeqCst);
    let del_err = call(json!({ "action": "delete", "id": "race-del" }))
        .await
        .expect_err(
            "delete must abort on re-check when an active share appears during secrets.delete",
        );
    assert!(
        racing_secrets.race_triggered.load(Ordering::SeqCst),
        "test hook inside secrets.delete must have executed"
    );
    assert!(
        matches!(
            del_err.downcast_ref::<OutstandingSharesError>(),
            Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
                if provider_id == "race-del" && *action == ShareProviderAction::Delete
        ),
        "expected OutstandingSharesError::ActiveOrPending(Delete) on delete race, got: {del_err:#}"
    );
    assert_eq!(
        fs_err::read_to_string(&providers_path)?,
        toml_before_del,
        "share-providers.toml must stay untouched when delete re-check aborts"
    );
    assert_eq!(
        read_secret(
            racing_secrets.as_ref(),
            &config,
            &http_cfg("race-del", &revoke_server.base_url),
        )?
        .as_deref()
        .map(String::as_str),
        Some("del-tok-123"),
        "aborted delete MUST restore original credentials"
    );
    // Proves the restored token actually authenticates remote revocation of the raced share!
    let revoked = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": "sh-race-del" })),
        },
    )
    .await?;
    assert_eq!(revoked["share"]["state"], "revoked");
    assert_eq!(revoke_hits.load(Ordering::SeqCst), 1);

    // Part C: `save` (URL-change) race via `with_store` callback (ZERO `#[cfg(test)]` hooks!):
    // Check #1 (invocation 0) sees clean; before Re-check #2 (invocation 1), active share appears!
    call(json!({
        "action": "save",
        "config": {
            "id": "race-save",
            "label": "Race Save",
            "url": "https://old.example.test",
        },
        "secret": "keep-save-tok-789",
    }))
    .await?;
    let toml_before_save = fs_err::read_to_string(&providers_path)?;
    let store_calls = AtomicUsize::new(0);
    let save_err = save_provider(
        &config,
        racing_secrets.as_ref(),
        |f| {
            let n = store_calls.fetch_add(1, Ordering::SeqCst);
            let store = core
                .state
                .store
                .try_lock()
                .expect("store.lock() must not be held on with_store re-entry");
            if n == 1 {
                insert_share_row(&store, "sh-race-save", "race-save", "active", 0, 0)?;
            }
            f(&store)
        },
        http_cfg("race-save", "https://new.example.test"),
        Some("new-save-tok-999"),
    )
    .expect_err("URL-change save must abort on re-check when an active share appears");
    assert_eq!(store_calls.load(Ordering::SeqCst), 2);
    assert!(
        matches!(
            save_err.downcast_ref::<OutstandingSharesError>(),
            Some(OutstandingSharesError::ActiveOrPending { provider_id, action })
                if provider_id == "race-save" && *action == ShareProviderAction::ChangeUrl
        ),
        "expected OutstandingSharesError::ActiveOrPending(ChangeUrl) on save race, got: {save_err:#}"
    );
    assert_eq!(
        fs_err::read_to_string(&providers_path)?,
        toml_before_save,
        "share-providers.toml must keep old URL when save re-check aborts"
    );
    assert_eq!(
        read_secret(
            racing_secrets.as_ref(),
            &config,
            &http_cfg("race-save", "https://old.example.test"),
        )?
        .as_deref()
        .map(String::as_str),
        Some("keep-save-tok-789"),
        "existing secret slot must remain untouched when save re-check aborts"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 15. Condition #3 — Full `share_byo` workflow contract (`list`, `save`,
//     `delete`), ZERO secret/envelope bytes in every JSON reply and error
//     (including JSON parse errors and secret-store errors, plus always
//     emitting EVENT on TOML write), and `RetiredByForgottenShares` Display.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_workflow_contract_zero_secrets_and_retired_id_display() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");

    let canary = "canary-byo-tok-77419";
    let base_url = "https://byo.example.test";

    struct EchoingFailSecrets {
        inner: MemorySecrets,
        fail_save: AtomicBool,
        fail_read: AtomicBool,
        fail_delete: AtomicBool,
    }
    impl Secrets for EchoingFailSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            if self.fail_save.load(Ordering::SeqCst) {
                // Intentionally echoes raw JSON envelope to prove `redact_err` redacts it!
                bail!("simulated store save failure echoing {key}");
            }
            self.inner.save(account, key)
        }
        fn read(&self, account: &str) -> Result<String> {
            if self.fail_read.load(Ordering::SeqCst) {
                bail!("simulated store read failure");
            }
            self.inner.read(account)
        }
        fn read_optional(&self, account: &str) -> Result<Option<String>> {
            if self.fail_read.load(Ordering::SeqCst) {
                // Echo any stored envelope so a regression in `read_secret` / `delete_provider_inner`
                // error scrubbing fails the zero-secret assertion directly.
                let leaked = self
                    .inner
                    .read_optional(account)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                bail!("simulated store read failure echoing {leaked}");
            }
            self.inner.read_optional(account)
        }
        fn delete(&self, account: &str) -> Result<()> {
            if self.fail_delete.load(Ordering::SeqCst) {
                bail!("simulated store delete failure");
            }
            self.inner.delete(account)
        }
    }

    let secrets = Arc::new(EchoingFailSecrets {
        inner: MemorySecrets::default(),
        fail_save: AtomicBool::new(false),
        fail_read: AtomicBool::new(false),
        fail_delete: AtomicBool::new(false),
    });

    struct CaptureEvents(Arc<Mutex<Vec<(String, Value)>>>);
    impl Events for CaptureEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }
    let captured_events = Arc::new(Mutex::new(Vec::new()));
    let store = Store::open(dir.path())?;
    let state = State::new(
        Install {
            root: dir.path().to_path_buf(),
            resource_dir: dir.path().to_path_buf(),
            system_config_dir: dir.path().to_path_buf(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let core = Core::new(
        Arc::new(state),
        Arc::new(CaptureEvents(captured_events.clone())),
        Arc::new(NoopPlatform),
    );
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), secrets.clone());

    let assert_no_secret = |text: &str| {
        assert!(!text.contains(canary), "leaked canary secret: {text}");
        assert!(
            !text.contains("\"dest\""),
            "leaked secret JSON envelope: {text}"
        );
    };

    let call = |input: Value| {
        let c = core.clone();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_byo".into(),
                    input: Some(input),
                },
            )
            .await
        }
    };

    // 1. `list` starts empty.
    let empty_list = call(json!({ "action": "list" })).await?;
    assert_eq!(empty_list, json!({ "providers": [] }));

    // 2. `save` creates provider with camelCase fields, emits EVENT, and hides secret.
    captured_events.lock().clear();
    let saved = call(json!({
        "action": "save",
        "config": {
            "id": "My-BYO",
            "label": "My BYO",
            "url": format!("{base_url}/"),
            "authHeader": "X-Share-Key",
            "authScheme": "",
            "authGated": true,
            "audienceLabel": "Staff Only",
        },
        "secret": canary,
    }))
    .await?;
    assert_no_secret(&saved.to_string());
    assert_eq!(
        saved["provider"],
        json!({
            "id": "my-byo",
            "kind": "http",
            "label": "My BYO",
            "url": base_url,
            "authHeader": "X-Share-Key",
            "authScheme": "",
            "authGated": true,
            "audienceLabel": "Staff Only",
            "effectiveAudienceLabel": "Staff Only",
            "hasSecret": true,
        })
    );
    assert_eq!(saved["providers"].as_array().unwrap().len(), 1);
    assert!(
        captured_events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::artifact_shares::EVENT),
        "save must emit artifact_shares::EVENT"
    );

    // 3. `list` reports `hasSecret: true`, and degrades cleanly to `hasSecret: false` on read error.
    let listed = call(json!({ "action": "list" })).await?;
    assert_no_secret(&listed.to_string());
    assert_eq!(listed["providers"][0]["hasSecret"], true);

    secrets.fail_read.store(true, Ordering::SeqCst);
    let list_on_err = call(json!({ "action": "list" })).await?;
    assert_no_secret(&list_on_err.to_string());
    assert_eq!(list_on_err["providers"][0]["hasSecret"], false);
    secrets.fail_read.store(false, Ordering::SeqCst);

    // 4. Same-URL update with `secret` omitted/null keeps existing secret.
    let renamed = call(json!({
        "action": "save",
        "config": {
            "id": "my-byo",
            "label": "My BYO Renamed",
            "url": base_url,
            "authHeader": "X-Share-Key",
            "authScheme": "",
            "authGated": true,
            "audienceLabel": null,
        },
        "secret": null,
    }))
    .await?;
    assert_no_secret(&renamed.to_string());
    assert_eq!(renamed["provider"]["hasSecret"], true);
    assert_eq!(renamed["provider"]["effectiveAudienceLabel"], "Restricted");

    // 5. Zero-secret checks on JSON parse errors and secret-store errors
    //    (still emitting EVENT when share-providers.toml was written!).
    let bad_type_err = call(json!({
        "action": "save",
        "config": {
            "id": "my-byo",
            "label": "Bad Type",
            "url": base_url,
            "authGated": canary,
        },
    }))
    .await
    .expect_err("wrong-type authGated must fail");
    assert_eq!(
        format!("{bad_type_err:#}"),
        "Invalid share_byo request payload"
    );
    assert_no_secret(&format!("{bad_type_err:?}"));

    let bad_action_err = call(json!({ "action": canary }))
        .await
        .expect_err("unknown action must fail");
    assert_eq!(
        format!("{bad_action_err:#}"),
        "Invalid share_byo request payload"
    );
    assert_no_secret(&format!("{bad_action_err:?}"));

    // Malformed `"test"` shapes (neither/both `id`+`config`, or `id`+`secret`) are rejected cleanly.
    for bad_test in [
        json!({ "action": "test" }),
        json!({
            "action": "test",
            "id": "my-byo",
            "config": { "id": "my-byo", "label": "My BYO", "url": base_url },
        }),
        json!({ "action": "test", "id": "my-byo", "secret": canary }),
    ] {
        let bad_test_err = call(bad_test)
            .await
            .expect_err("malformed test payload must fail");
        assert_eq!(
            format!("{bad_test_err:#}"),
            "Invalid share_byo request payload"
        );
        assert_no_secret(&format!("{bad_test_err:?}"));
    }

    // Post-TOML secret-save failure must STILL emit `artifact_shares::EVENT` and scrub secret!
    captured_events.lock().clear();
    secrets.fail_save.store(true, Ordering::SeqCst);
    let save_store_err = call(json!({
        "action": "save",
        "config": { "id": "my-byo", "label": "My BYO Post-TOML Fail", "url": base_url },
        "secret": canary,
    }))
    .await
    .expect_err("failing secret save must return error");
    assert_no_secret(&format!("{save_store_err:#}"));
    assert_no_secret(&format!("{save_store_err:?}"));
    assert!(
        captured_events
            .lock()
            .iter()
            .any(|(name, payload)| name == crate::artifact_shares::EVENT
                && payload["providerId"] == "my-byo"),
        "save must emit artifact_shares::EVENT whenever share-providers.toml was written"
    );
    secrets.fail_save.store(false, Ordering::SeqCst);

    secrets.fail_read.store(true, Ordering::SeqCst);
    let del_read_err = call(json!({ "action": "delete", "id": "my-byo" }))
        .await
        .expect_err("failing secret read during delete must fail closed");
    assert_no_secret(&format!("{del_read_err:#}"));
    secrets.fail_read.store(false, Ordering::SeqCst);

    secrets.fail_delete.store(true, Ordering::SeqCst);
    let del_store_err = call(json!({ "action": "delete", "id": "my-byo" }))
        .await
        .expect_err("failing secret delete must fail closed");
    assert_no_secret(&format!("{del_store_err:#}"));
    secrets.fail_delete.store(false, Ordering::SeqCst);

    // 6. Explicit `secret: ""` on `save` clears saved secret.
    let cleared = call(json!({
        "action": "save",
        "config": { "id": "my-byo", "label": "My BYO", "url": base_url },
        "secret": "",
    }))
    .await?;
    assert_no_secret(&cleared.to_string());
    assert_eq!(cleared["provider"]["hasSecret"], false);

    // 7. `RetiredByForgottenShares` Display polish for `delete` vs URL change!
    insert_share_row(
        &core.state.store.lock(),
        "sh-abandoned",
        "my-byo",
        "abandoned",
        0,
        0,
    )?;
    let retired_del = call(json!({ "action": "delete", "id": "my-byo" }))
        .await
        .expect_err("retired provider cannot be deleted");
    assert!(matches!(
        retired_del.downcast_ref::<OutstandingSharesError>(),
        Some(OutstandingSharesError::RetiredByForgottenShares { provider_id, action })
            if provider_id == "my-byo" && *action == ShareProviderAction::Delete
    ));
    assert_eq!(
        format!("{retired_del:#}"),
        "Provider \"my-byo\" is retired because forgotten shares remain recorded; it cannot be deleted"
    );
    let retired_url = call(json!({
        "action": "save",
        "config": { "id": "my-byo", "label": "My BYO", "url": "https://moved.example.test" },
    }))
    .await
    .expect_err("retired provider cannot change URL");
    assert_eq!(
        format!("{retired_url:#}"),
        "Provider \"my-byo\" is retired by forgotten shares; choose a new ID instead of changing its URL"
    );

    // Clean up abandoned row and verify `delete` emits EVENT and returns `{ deleted, providers }`.
    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM artifact_shares WHERE id = 'sh-abandoned'", [])?;
    captured_events.lock().clear();
    let deleted = call(json!({ "action": "delete", "id": "My-BYO" })).await?;
    assert_no_secret(&deleted.to_string());
    assert_eq!(deleted, json!({ "deleted": "my-byo", "providers": [] }));
    assert!(
        captured_events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::artifact_shares::EVENT),
        "delete must emit artifact_shares::EVENT"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 16. Requirement #4 — Dynamic BYO registration in `artifact_shares::providers`:
//     `share_byo save` -> `share_providers` immediately exposes it ->
//     `share_create` / `share_update` / `share_revoke` succeed end-to-end ->
//     `share_byo delete` removes it; corrupt/non-0600 TOML falls back cleanly
//     so built-in providers stay unaffected.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_dynamic_registration_end_to_end_lifecycle_and_corrupt_config_fallback()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let secrets = Arc::new(MemorySecrets::default());
    fs_err::write(ws.path().join("brief.md"), "# Dynamic v1\n")?;

    let expected_auth = "Bearer e2e-dynamic-tok-555";
    let server = MockServer::start(move |req| {
        if req.headers.get("authorization").map(String::as_str) != Some(expected_auth) {
            return MockResp::empty(401);
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/shares") => MockResp::json(
                201,
                json!({ "id": "dyn-1", "url": "https://dyn.example.test/s/dyn-1" }),
            ),
            ("PUT", "/shares/dyn-1") => MockResp::json(
                200,
                json!({ "id": "dyn-1", "url": "https://dyn.example.test/s/dyn-1" }),
            ),
            ("DELETE", "/shares/dyn-1") => MockResp::empty(204),
            _ => MockResp::empty(404),
        }
    })
    .await;

    // Note: NO `set_test_providers`! Exercises real dynamic `providers(core)` registration.
    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);
    let tid = create_thread(&core, "Dynamic BYO Thread", ws.path())?;

    let wf = |tid: &str, op: &str, input: Value| {
        let c = core.clone();
        let tid = tid.to_owned();
        let op = op.to_owned();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: tid,
                    operation: op,
                    input: Some(input),
                },
            )
            .await
        }
    };

    // 1. Save BYO provider via `share_byo`.
    wf(
        "",
        "share_byo",
        json!({
            "action": "save",
            "config": {
                "id": "dyn-srv",
                "label": "Dynamic Server",
                "url": server.base_url,
                "authGated": true,
                "audienceLabel": "Acme Eng Only",
            },
            "secret": "e2e-dynamic-tok-555",
        }),
    )
    .await?;

    // 2. `share_providers` immediately returns the saved BYO provider with accurate audienceLabel,
    //    and consecutive `load_providers` calls reuse the cached `Arc` instance until invalidated!
    let cached_a = crate::share_byo::load_providers_status(&core).providers;
    let cached_b = crate::share_byo::load_providers_status(&core).providers;
    assert_eq!(cached_a.len(), 1);
    assert!(
        Arc::ptr_eq(&cached_a[0], &cached_b[0]),
        "unchanged share-providers.toml must hit BYO provider cache"
    );

    let provs = wf("", "share_providers", json!({})).await?;
    let byo_info = provs["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "dyn-srv")
        .expect("saved BYO provider must appear in share_providers");
    assert_eq!(byo_info["label"], "Dynamic Server");
    assert_eq!(byo_info["audienceKind"], "custom");
    assert_eq!(byo_info["audienceLabel"], "Acme Eng Only");
    assert_eq!(byo_info["capabilities"]["authGated"], true);
    assert_eq!(byo_info["status"]["kind"], "ready");

    // 3. End-to-end `share_create` -> `share_update` -> `share_revoke` through real Core!
    let created = wf(
        &tid,
        "share_create",
        json!({
            "provider": "dyn-srv",
            "targetKind": "file",
            "targetRef": "brief.md",
        }),
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["url"], "https://dyn.example.test/s/dyn-1");
    assert_eq!(created["share"]["audienceLabel"], "Acme Eng Only");

    fs_err::write(ws.path().join("brief.md"), "# Dynamic v2\n")?;
    let updated = wf(&tid, "share_update", json!({ "id": share_id })).await?;
    assert_eq!(updated["share"]["revision"], 2);

    // Deleting while active must fail.
    assert!(
        wf(
            "",
            "share_byo",
            json!({ "action": "delete", "id": "dyn-srv" })
        )
        .await
        .is_err()
    );

    let revoked = wf(&tid, "share_revoke", json!({ "id": share_id })).await?;
    assert_eq!(revoked["share"]["state"], "revoked");

    // 4. Deleting via `share_byo` succeeds now and immediately removes it from `share_providers`.
    let deleted = wf(
        "",
        "share_byo",
        json!({ "action": "delete", "id": "dyn-srv" }),
    )
    .await?;
    assert_eq!(deleted["deleted"], "dyn-srv");
    let provs_after = wf("", "share_providers", json!({})).await?;
    let list_after = provs_after["providers"].as_array().unwrap();
    assert!(!list_after.iter().any(|p| p["id"] == "dyn-srv"));
    assert!(
        list_after
            .iter()
            .any(|p| p["id"] == crate::share_github::GIST_PROVIDER_ID),
        "built-in GitHub Gist provider must remain available"
    );

    // 5. Corrupt (and on Unix non-0600) `share-providers.toml` must NOT break built-in providers,
    //    and failed loads must leave `ByoState::cache` empty so transient failures recover immediately.
    write_private(&providers_path, "not valid toml = [[\n")?;
    let provs_corrupt = wf("", "share_providers", json!({})).await?;
    assert!(
        !core.state.shares.byo.has_cached_providers(),
        "corrupt config load failure must not populate BYO provider cache"
    );
    assert!(
        provs_corrupt["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == crate::share_github::GIST_PROVIDER_ID)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // First cache a valid 0600 provider, then chmod to 0644 (same len & mtime!) ->
        // file stamp MUST detect mode change and fail closed!
        write_private(
            &providers_path,
            "[[providers]]\nkind = \"http\"\nid = \"loose\"\nlabel = \"Loose\"\nurl = \"https://loose.example.test\"\n",
        )?;
        assert_eq!(
            crate::share_byo::load_providers_status(&core)
                .providers
                .len(),
            1
        );
        assert!(core.state.shares.byo.has_cached_providers());
        std::fs::set_permissions(&providers_path, std::fs::Permissions::from_mode(0o644))?;
        let provs_loose = wf("", "share_providers", json!({})).await?;
        assert!(
            !core.state.shares.byo.has_cached_providers(),
            "failed load must clear BYO provider cache rather than caching an empty list"
        );
        let loose_list = provs_loose["providers"].as_array().unwrap();
        assert!(!loose_list.iter().any(|p| p["id"] == "loose"));
        assert!(
            loose_list
                .iter()
                .any(|p| p["id"] == crate::share_github::GIST_PROVIDER_ID)
        );
        // Restoring 0600 immediately recovers `loose` and repopulates the cache.
        std::fs::set_permissions(&providers_path, std::fs::Permissions::from_mode(0o600))?;
        let recovered = crate::share_byo::load_providers_status(&core).providers;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id(), "loose");
        assert!(core.state.shares.byo.has_cached_providers());
    }

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 17. Fold P1 #1 — Preflight-to-`begin_publish` race coordination:
//     (A) An in-flight BYO `delete` holding `ProviderMutationGuard` aborts a
//         concurrent `share_create_workflow` at `begin_publish` BEFORE
//         `config_generation` even bumps, with ZERO HTTP upload and ZERO rows.
//     (B) A completed BYO URL-change `save` during `share_create_workflow`
//         preflight bumps `config_generation` and aborts `share_create` at
//         `begin_publish`, with ZERO HTTP upload and ZERO rows.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_preflight_to_begin_publish_race_aborts_publish_on_mutation_and_generation()
-> Result<()> {
    use river_pilot_harness::tools::BoxFuture;
    use tokio::sync::oneshot;

    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    fs_err::write(ws.path().join("race.md"), "# Race Doc\n")?;

    let post_hits = Arc::new(AtomicUsize::new(0));
    let post_hits_bg = post_hits.clone();
    let server_a = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/shares") => {
            post_hits_bg.fetch_add(1, Ordering::SeqCst);
            MockResp::json(
                201,
                json!({ "id": "rem-race", "url": "https://a.example.test/s/rem-race" }),
            )
        }
        _ => MockResp::empty(404),
    })
    .await;

    struct PausingDeleteSecrets {
        inner: MemorySecrets,
        gate: Mutex<Option<(oneshot::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }
    impl Secrets for PausingDeleteSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.inner.save(account, key)
        }
        fn read(&self, account: &str) -> Result<String> {
            self.inner.read(account)
        }
        fn read_optional(&self, account: &str) -> Result<Option<String>> {
            self.inner.read_optional(account)
        }
        fn delete(&self, account: &str) -> Result<()> {
            if let Some((entered, release)) = self.gate.lock().take() {
                let _ = entered.send(());
                release
                    .recv_timeout(Duration::from_secs(5))
                    .expect("timed out waiting for secrets.delete test release");
            }
            self.inner.delete(account)
        }
    }

    struct GatedProvider {
        inner: Arc<HttpByoShareProvider>,
        gate: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    }
    impl ShareProvider for GatedProvider {
        fn id(&self) -> &str {
            self.inner.id()
        }
        fn label(&self) -> &str {
            self.inner.label()
        }
        fn default_audience_kind(&self) -> ShareAudienceKind {
            self.inner.default_audience_kind()
        }
        fn supports_audience(&self, kind: ShareAudienceKind) -> bool {
            self.inner.supports_audience(kind)
        }
        fn audience_label(&self, kind: ShareAudienceKind, emails: &[String]) -> String {
            self.inner.audience_label(kind, emails)
        }
        fn capabilities(&self) -> crate::artifact_shares::ShareCapabilities {
            self.inner.capabilities()
        }
        fn status<'a>(
            &'a self,
            core: &'a Core,
        ) -> BoxFuture<'a, crate::artifact_shares::ShareProviderStatus> {
            let gate = self.gate.lock().take();
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    tokio::time::timeout(Duration::from_secs(5), release)
                        .await
                        .expect("timed out waiting for share_create status release")
                        .ok();
                }
                self.inner.status(core).await
            })
        }
        fn publish<'a>(
            &'a self,
            core: &'a Core,
            upload: ShareUpload,
        ) -> BoxFuture<'a, Result<crate::artifact_shares::ShareRemoteResult>> {
            self.inner.publish(core, upload)
        }
        fn update<'a>(
            &'a self,
            core: &'a Core,
            upload: ShareUpload,
        ) -> BoxFuture<'a, Result<crate::artifact_shares::ShareRemoteResult>> {
            self.inner.update(core, upload)
        }
        fn revoke<'a>(&'a self, core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
            self.inner.revoke(core, req)
        }
    }

    let secrets = Arc::new(PausingDeleteSecrets {
        inner: MemorySecrets::default(),
        gate: Mutex::new(None),
    });
    let core = make_core(dir.path())?;
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), secrets.clone());
    let tid = create_thread(&core, "Preflight Race Thread", ws.path())?;

    // Save provider and install gated wrapper matching its ID.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "race-pub", "label": "Race Pub", "url": server_a.base_url },
                "secret": "race-pub-tok",
            })),
        },
    )
    .await?;

    let inner = Arc::new(HttpByoShareProvider::new(
        http_cfg("race-pub", &server_a.base_url),
        config.clone(),
        secrets.clone(),
    )?);
    let gated = Arc::new(GatedProvider {
        inner,
        gate: Mutex::new(None),
    });
    core.state.shares.set_test_providers(vec![gated.clone()]);

    // Subcase A: In-flight `delete` holds `ProviderMutationGuard` during `secrets.delete()`.
    let (pub_entered_tx, pub_entered_rx) = oneshot::channel();
    let (pub_rel_tx, pub_rel_rx) = oneshot::channel();
    *gated.gate.lock() = Some((pub_entered_tx, pub_rel_rx));
    let core_pub = core.clone();
    let tid_pub = tid.clone();
    let pub_task = tokio::spawn(async move {
        handle(
            &core_pub,
            Actor::User,
            Request::Workflow {
                thread_id: tid_pub,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "race-pub",
                    "targetKind": "file",
                    "targetRef": "race.md",
                })),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), pub_entered_rx)
        .await
        .expect("timed out waiting for share_create preflight (subcase A)")?;

    // Start `share_byo delete`, paused inside `secrets.delete()` (guard held, gen NOT bumped yet!).
    let (del_entered_tx, del_entered_rx) = oneshot::channel();
    let (del_rel_tx, del_rel_rx) = std::sync::mpsc::channel();
    *secrets.gate.lock() = Some((del_entered_tx, del_rel_rx));
    let core_del = core.clone();
    let del_task = tokio::spawn(async move {
        handle(
            &core_del,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_byo".into(),
                input: Some(json!({ "action": "delete", "id": "race-pub" })),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), del_entered_rx)
        .await
        .expect("timed out waiting for secrets.delete pause")?;

    // Release `share_create` while `delete` is mid-flight -> MUST abort on `ProviderMutationGuard`!
    let _ = pub_rel_tx.send(());
    let pub_err_a = tokio::time::timeout(Duration::from_secs(5), pub_task)
        .await
        .expect("timed out waiting for share_create abort (subcase A)")?
        .expect_err("share_create must abort while provider is mutating");
    assert_eq!(
        format!("{pub_err_a:#}"),
        "Share provider configuration changed; retry publishing"
    );
    let _ = del_rel_tx.send(());
    tokio::time::timeout(Duration::from_secs(5), del_task)
        .await
        .expect("timed out waiting for share_byo delete completion")??;
    assert_eq!(post_hits.load(Ordering::SeqCst), 0);
    let count_a: i64 = core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM artifact_shares WHERE provider = 'race-pub'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count_a, 0);

    // Subcase B: Re-add provider, pause `share_create` in preflight, COMPLETE URL-change `save`
    // (dropping guard, bumping `config_generation`), then release `share_create` -> MUST abort!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "race-pub", "label": "Race Pub", "url": server_a.base_url },
                "secret": "race-pub-tok",
            })),
        },
    )
    .await?;

    let (pub_entered_tx, pub_entered_rx) = oneshot::channel();
    let (pub_rel_tx, pub_rel_rx) = oneshot::channel();
    *gated.gate.lock() = Some((pub_entered_tx, pub_rel_rx));
    let core_pub = core.clone();
    let tid_pub = tid.clone();
    let pub_task = tokio::spawn(async move {
        handle(
            &core_pub,
            Actor::User,
            Request::Workflow {
                thread_id: tid_pub,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "race-pub",
                    "targetKind": "file",
                    "targetRef": "race.md",
                })),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), pub_entered_rx)
        .await
        .expect("timed out waiting for share_create preflight (subcase B)")?;

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "race-pub", "label": "Race Pub Moved", "url": "https://moved.example.test" },
                "secret": "moved-tok",
            })),
        },
    )
    .await?;

    let _ = pub_rel_tx.send(());
    let pub_err_b = tokio::time::timeout(Duration::from_secs(5), pub_task)
        .await
        .expect("timed out waiting for share_create abort (subcase B)")?
        .expect_err("share_create must abort when provider URL changed during preflight");
    assert_eq!(
        format!("{pub_err_b:#}"),
        "Share provider configuration changed; retry publishing"
    );
    assert_eq!(post_hits.load(Ordering::SeqCst), 0);
    let count_b: i64 = core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM artifact_shares WHERE provider = 'race-pub'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count_b, 0);

    // Subcase C (per-provider generation isolation): mutating `"race-pub"` during
    // an overlapping preflight publish on unrelated `"other-byo"` MUST NOT abort
    // `"other-byo"`!
    let other_inner = Arc::new(HttpByoShareProvider::new(
        http_cfg("other-byo", &server_a.base_url),
        config.clone(),
        secrets.clone(),
    )?);
    let other_gated = Arc::new(GatedProvider {
        inner: other_inner,
        gate: Mutex::new(None),
    });
    core.state
        .shares
        .set_test_providers(vec![gated.clone(), other_gated.clone()]);
    let (other_entered_tx, other_entered_rx) = oneshot::channel();
    let (other_rel_tx, other_rel_rx) = oneshot::channel();
    *other_gated.gate.lock() = Some((other_entered_tx, other_rel_rx));
    let core_other = core.clone();
    let tid_other = tid.clone();
    let other_task = tokio::spawn(async move {
        handle(
            &core_other,
            Actor::User,
            Request::Workflow {
                thread_id: tid_other,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "other-byo",
                    "targetKind": "file",
                    "targetRef": "race.md",
                })),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), other_entered_rx)
        .await
        .expect("timed out waiting for other-byo preflight (subcase C)")?;

    // Mutate unrelated `"race-pub"` while `"other-byo"` is paused in preflight.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "race-pub", "label": "Race Pub Unrelated", "url": "https://other-moved.example.test" },
                "secret": "unrelated-tok",
            })),
        },
    )
    .await?;

    let _ = other_rel_tx.send(());
    let other_ok = tokio::time::timeout(Duration::from_secs(5), other_task)
        .await
        .expect("timed out waiting for other-byo publish (subcase C)")??;
    assert_eq!(other_ok["share"]["provider"], "other-byo");
    assert_eq!(post_hits.load(Ordering::SeqCst), 1);

    // Subcase D (failed `file.save_to` still fences prior generation): when writing
    // `share-providers.toml` fails (unwritable dir), `provider_generation("race-pub")`
    // was ALREADY bumped before `file.save_to`, fencing any preflight holding the prior gen!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ro_dir = dir.path().join("ro-fence");
        fs_err::create_dir(&ro_dir)?;
        let ro_cfg = ro_dir.join("config.toml");
        core.state
            .shares
            .byo
            .set_test_storage(ro_cfg, secrets.clone());
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_byo".into(),
                input: Some(json!({
                    "action": "save",
                    "config": { "id": "fence-fail", "label": "Fence Fail", "url": "https://f1.example.test" },
                })),
            },
        )
        .await?;
        let gen_before = core.state.shares.byo.provider_generation("fence-fail");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500))?;
        let write_err = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_byo".into(),
                input: Some(json!({
                    "action": "save",
                    "config": { "id": "fence-fail", "label": "Fence Fail 2", "url": "https://f2.example.test" },
                })),
            },
        )
        .await;
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700))?;
        assert!(write_err.is_err(), "unwritable dir must fail file.save_to");
        assert!(
            core.state.shares.byo.provider_generation("fence-fail") > gen_before,
            "generation must bump BEFORE file.save_to so failed writes still fence preflight"
        );
        assert!(
            core.state
                .shares
                .byo
                .ensure_publish_allowed("fence-fail", gen_before)
                .is_err()
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 18. Receipt digest secret-independence test (Captain 12337682):
//     `receipts::digest` produces the EXACT same digest for `share_byo` across
//     distinct `"secret"` values AND with `"secret"` omitted, while changing
//     any non-secret field (or another workflow op's `"secret"`) changes it.
// ---------------------------------------------------------------------------

#[test]
fn share_byo_receipt_digest_strips_secret_only() -> Result<()> {
    let wf = |op: &str, input: Value| Request::Workflow {
        thread_id: String::new(),
        operation: op.into(),
        input: Some(input),
    };

    let d_secret_a = crate::receipts::digest(&wf(
        "share_byo",
        json!({
            "action": "save",
            "config": { "id": "my-byo", "label": "My BYO", "url": "https://a.example.test" },
            "secret": "secret-alpha-1",
        }),
    ))?;
    let d_secret_b = crate::receipts::digest(&wf(
        "share_byo",
        json!({
            "action": "save",
            "config": { "id": "my-byo", "label": "My BYO", "url": "https://a.example.test" },
            "secret": "secret-beta-2",
        }),
    ))?;
    let d_omitted = crate::receipts::digest(&wf(
        "share_byo",
        json!({
            "action": "save",
            "config": { "id": "my-byo", "label": "My BYO", "url": "https://a.example.test" },
        }),
    ))?;

    assert_eq!(
        d_secret_a, d_secret_b,
        "different share_byo secret values must hash identically"
    );
    assert_eq!(
        d_secret_a, d_omitted,
        "present vs omitted share_byo secret must hash identically"
    );

    // Changing any non-secret field MUST change the digest.
    let d_diff_url = crate::receipts::digest(&wf(
        "share_byo",
        json!({
            "action": "save",
            "config": { "id": "my-byo", "label": "My BYO", "url": "https://b.example.test" },
            "secret": "secret-alpha-1",
        }),
    ))?;
    let d_diff_label = crate::receipts::digest(&wf(
        "share_byo",
        json!({
            "action": "save",
            "config": { "id": "my-byo", "label": "Other Label", "url": "https://a.example.test" },
            "secret": "secret-alpha-1",
        }),
    ))?;
    assert_ne!(d_secret_a, d_diff_url, "changing url must change digest");
    assert_ne!(
        d_secret_a, d_diff_label,
        "changing label must change digest"
    );

    // Unrelated workflow ops MUST NOT have `"secret"` stripped.
    let d_other_a = crate::receipts::digest(&wf("other_op", json!({ "secret": "a" })))?;
    let d_other_b = crate::receipts::digest(&wf("other_op", json!({ "secret": "b" })))?;
    assert_ne!(
        d_other_a, d_other_b,
        "secret stripping must be scoped strictly to share_byo"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 19. Fold P2 #3 — Rotating credentials via `share_byo` wakes paused live
//     sync without a second artifact edit (real time, short injected retry
//     schedule, bounded waits, zero `start_paused`).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_save_wakes_paused_live_sync_after_credential_rotation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());

    let put_auth_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let put_auth_bg = put_auth_seen.clone();
    let server = MockServer::start(move |req| {
        let auth = req
            .headers
            .get("authorization")
            .cloned()
            .unwrap_or_default();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/shares") if auth == "Bearer expired-tok" => MockResp::json(
                201,
                json!({ "id": "rem-live-rot", "url": "https://rot.example.test/s/rem-live-rot" }),
            ),
            ("PUT", "/shares/rem-live-rot") => {
                put_auth_bg.lock().push(auth.clone());
                if auth == "Bearer fresh-tok" {
                    MockResp::json(
                        200,
                        json!({ "id": "rem-live-rot", "url": "https://rot.example.test/s/rem-live-rot" }),
                    )
                } else {
                    MockResp::empty(401)
                }
            }
            _ => MockResp::empty(404),
        }
    })
    .await;

    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);
    core.state
        .shares
        .set_debounce_for_test(Duration::from_millis(5));
    core.state.shares.set_live_sync_retry_timing_for_test(
        vec![Duration::from_millis(5), Duration::from_millis(5)],
        Duration::from_millis(5),
    );
    let tid = create_thread(&core, "Live Rotation Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Rotation Brief",
            "summary": "Initial",
            "text": "# Version 1\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    // 1. Save BYO provider with soon-to-expire token and create live-synced brief share.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "live-rot", "label": "Live Rot", "url": server.base_url },
                "secret": "expired-tok",
            })),
        },
    )
    .await?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "live-rot",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["revision"], 1);

    // 2. Edit brief -> PUT returns 401 -> bounded retries exhaust and live sync pauses!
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
    let pause_deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        let listed = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
            },
        )
        .await?;
        let row = &listed["shares"][0];
        if row["liveSyncError"].is_string() {
            assert_eq!(row["revision"], 1);
            assert_eq!(row["localChanged"], true);
            break;
        }
        assert!(
            std::time::Instant::now() < pause_deadline,
            "timed out waiting for live sync to pause after 401 retries; share={row}, put_auth_seen={:?}",
            *put_auth_seen.lock()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 3. Rotate token via `share_byo save` (NO second brief edit!) ->
    //    `notify_providers_changed` wakes paused live sync, uploads v2, clears pause!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "live-rot", "label": "Live Rot", "url": server.base_url },
                "secret": "fresh-tok",
            })),
        },
    )
    .await?;

    let resume_deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        let listed = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
            },
        )
        .await?;
        let row = &listed["shares"][0];
        if row["revision"] == 2 && row["liveSyncError"].is_null() {
            assert_eq!(row["id"], share_id);
            assert_eq!(row["localChanged"], false);
            break;
        }
        assert!(
            std::time::Instant::now() < resume_deadline,
            "timed out waiting for share_byo rotation to wake live sync; share={row}, put_auth_seen={:?}",
            *put_auth_seen.lock()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        put_auth_seen
            .lock()
            .iter()
            .any(|auth| auth == "Bearer fresh-tok"),
        "woken live sync must authenticate with rotated token"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 20. Captain P1 (fdb7bf05) — Corrupt `share-providers.toml` fails closed on
//     `share_create` / `share_update`, retries pending `share_revoke` with
//     backoff instead of parking as `ProviderMissing`, recovers automatically
//     once valid TOML is restored on disk (WITHOUT calling `share_byo` or
//     restarting), and STILL parks as `ProviderMissing` when a valid config
//     genuinely omits the provider.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_config_load_failure_retries_revoke_until_recovery_and_fails_closed_on_publish_update()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let secrets = Arc::new(MemorySecrets::default());
    fs_err::write(ws.path().join("other.md"), "# Other File\n")?;

    let post_hits = Arc::new(AtomicUsize::new(0));
    let put_hits = Arc::new(AtomicUsize::new(0));
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let next_remote = Arc::new(AtomicUsize::new(1));
    let (post_bg, put_bg, del_bg, rem_bg) = (
        post_hits.clone(),
        put_hits.clone(),
        delete_hits.clone(),
        next_remote.clone(),
    );
    let server = MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/shares") => {
                post_bg.fetch_add(1, Ordering::SeqCst);
                let n = rem_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::json(
                    201,
                    json!({ "id": format!("rem-{n}"), "url": format!("https://acme.example.test/s/rem-{n}") }),
                )
            }
            ("PUT", p) if p.starts_with("/shares/") => {
                put_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::json(
                    200,
                    json!({ "id": p.trim_start_matches("/shares/"), "url": format!("https://acme.example.test{p}") }),
                )
            }
            ("DELETE", p) if p.starts_with("/shares/rem-") => {
                if req.headers.get("authorization").map(String::as_str)
                    != Some("Bearer acme-revoke-tok")
                {
                    return MockResp::empty(401);
                }
                del_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::empty(204)
            }
            _ => MockResp::empty(404),
        }
    })
    .await;

    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);
    let tid = create_thread(&core, "Config Load Failure Thread", ws.path())?;
    let brief1 = core.state.store.lock().create_brief(
        &tid,
        json!({ "title": "Brief 1", "summary": "S1", "text": "# Brief 1 v1\n" }),
    )?;
    let brief1_id = brief1["id"].as_str().unwrap().to_owned();
    let brief2 = core.state.store.lock().create_brief(
        &tid,
        json!({ "title": "Brief 2", "summary": "S2", "text": "# Brief 2 v1\n" }),
    )?;
    let brief2_id = brief2["id"].as_str().unwrap().to_owned();
    let brief3 = core.state.store.lock().create_brief(
        &tid,
        json!({ "title": "Brief 3", "summary": "S3", "text": "# Brief 3 v1\n" }),
    )?;
    let brief3_id = brief3["id"].as_str().unwrap().to_owned();

    // 1. Save valid BYO provider `acme` and publish a brief share.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "acme", "label": "Acme", "url": server.base_url },
                "secret": "acme-revoke-tok",
            })),
        },
    )
    .await?;
    let valid_toml = fs_err::read_to_string(&providers_path)?;

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "brief",
                "targetRef": brief1_id,
            })),
        },
    )
    .await?;
    let share1_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(post_hits.load(Ordering::SeqCst), 1);

    // 2. Corrupt `share-providers.toml` on disk (portable across Unix + Windows).
    write_private(&providers_path, "not valid toml = [[\n")?;

    // 3. Fail closed while config is broken: `share_create`, `share_update`, and
    //    `share_forget_removed_provider` MUST fail with exact unresolved/load errors!
    let create_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "file",
                "targetRef": "other.md",
            })),
        },
    )
    .await
    .expect_err("share_create must fail closed while share-providers.toml is corrupt");
    assert!(
        format!("{create_err:#}").contains("is not configured"),
        "unexpected create error: {create_err:#}"
    );
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief1_id,
                "revision": 1,
                "text": "# Brief 1 v2\n",
            })),
        },
    )
    .await?;
    let update_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share1_id })),
        },
    )
    .await
    .expect_err("share_update must fail closed while share-providers.toml is corrupt");
    assert!(
        format!("{update_err:#}").contains("is not configured"),
        "unexpected update error: {update_err:#}"
    );
    let forget_corrupt_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "acme" })),
        },
    )
    .await
    .expect_err("share_forget_removed_provider must fail closed while config is corrupt");
    assert!(
        format!("{forget_corrupt_err:#}").contains("could not be loaded cleanly"),
        "unexpected forget error: {forget_corrupt_err:#}"
    );
    assert_eq!(post_hits.load(Ordering::SeqCst), 1);
    assert_eq!(put_hits.load(Ordering::SeqCst), 0);
    let row_count: i64 = core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM artifact_shares WHERE provider = 'acme'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(row_count, 1);

    // 4. `share_revoke` while config fails to load MUST defer with `RetryableError`
    //    (incrementing `revoke_worker_errors`) and MUST NOT park as `ProviderMissing`!
    let rev1 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share1_id })),
        },
    )
    .await?;
    assert_eq!(rev1["share"]["state"], "pending_revoke");
    assert!(
        core.state.shares.revoke_worker_errors_for_test(&share1_id) >= 1,
        "revoke worker must record RetryableError when share-providers.toml fails to load"
    );
    assert!(
        !core.state.shares.is_revoke_parked(&share1_id),
        "revoke must NOT park as ProviderMissing while share-providers.toml failed to load"
    );
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);

    // 5. Restore valid `share-providers.toml` on disk (WITHOUT calling `share_byo` or restarting):
    //    background revoke retry must automatically recover, send DELETE with valid auth,
    //    and settle the share to `revoked`!
    write_private(&providers_path, &valid_toml)?;
    wait_until(
        "background revoke worker to recover after share-providers.toml is fixed on disk",
        || {
            let state: Option<String> = core
                .state
                .reader
                .lock()
                .conn
                .query_row(
                    "SELECT state FROM artifact_shares WHERE id = ?1",
                    [&share1_id],
                    |r| r.get(0),
                )
                .ok();
            state.as_deref() == Some("revoked") && delete_hits.load(Ordering::SeqCst) == 1
        },
        || {
            format!(
                "delete_hits={} errors={} parked={}",
                delete_hits.load(Ordering::SeqCst),
                core.state.shares.revoke_worker_errors_for_test(&share1_id),
                core.state.shares.is_revoke_parked(&share1_id),
            )
        },
    )
    .await;

    // 6. Valid TOML with malformed `kind = "http"` entry (`auth_gated = "yes"`) alongside
    //    a healthy HTTP provider (`healthy`): healthy provider still works, malformed `acme`
    //    fails closed on create/update/forget, revoke defers instead of parking, and fixing
    //    `auth_gated = true` on disk automatically settles the revoke!
    let created2 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "brief",
                "targetRef": brief2_id,
            })),
        },
    )
    .await?;
    let share2_id = created2["share"]["id"].as_str().unwrap().to_owned();
    let broken_http_toml = format!(
        "[[providers]]\nkind = \"http\"\nid = \"acme\"\nlabel = \"Acme\"\nurl = \"{}\"\nauth_gated = \"yes\"\n\n[[providers]]\nkind = \"http\"\nid = \"healthy\"\nlabel = \"Healthy\"\nurl = \"{}\"\n",
        server.base_url, server.base_url
    );
    write_private(&providers_path, &broken_http_toml)?;

    // Healthy sibling HTTP provider in the SAME file MUST still work!
    let healthy_pub = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "healthy",
                "targetKind": "file",
                "targetRef": "other.md",
            })),
        },
    )
    .await?;
    assert_eq!(healthy_pub["share"]["provider"], "healthy");

    // Malformed `acme` fails closed on create, update, and forget!
    let bad_http_create = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "brief",
                "targetRef": brief3_id,
            })),
        },
    )
    .await
    .expect_err("share_create must fail closed for malformed http entry");
    assert!(format!("{bad_http_create:#}").contains("is not configured"));
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({ "id": brief2_id, "revision": 1, "text": "# Brief 2 v2\n" })),
        },
    )
    .await?;
    let bad_http_update = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share2_id })),
        },
    )
    .await
    .expect_err("share_update must fail closed for malformed http entry");
    assert!(format!("{bad_http_update:#}").contains("is not configured"));
    let bad_http_forget = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "acme" })),
        },
    )
    .await
    .expect_err("share_forget_removed_provider must fail closed when any http entry is invalid");
    assert!(format!("{bad_http_forget:#}").contains("could not be loaded cleanly"));

    // Revoking `share2` while `acme` is malformed defers (RetryableError, NOT parked!).
    let rev2 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share2_id })),
        },
    )
    .await?;
    assert_eq!(rev2["share"]["state"], "pending_revoke");
    assert!(core.state.shares.revoke_worker_errors_for_test(&share2_id) >= 1);
    assert!(!core.state.shares.is_revoke_parked(&share2_id));
    assert_eq!(delete_hits.load(Ordering::SeqCst), 1);

    // Fix `auth_gated = true` on disk (zero `share_byo`, zero restart) -> settles to `revoked`!
    let fixed_http_toml = broken_http_toml.replace("auth_gated = \"yes\"", "auth_gated = true");
    write_private(&providers_path, &fixed_http_toml)?;
    wait_until(
        "background revoke worker to settle after malformed http entry is repaired on disk",
        || {
            let state: Option<String> = core
                .state
                .reader
                .lock()
                .conn
                .query_row(
                    "SELECT state FROM artifact_shares WHERE id = ?1",
                    [&share2_id],
                    |r| r.get(0),
                )
                .ok();
            state.as_deref() == Some("revoked") && delete_hits.load(Ordering::SeqCst) == 2
        },
        || {
            format!(
                "delete_hits={} errors={} parked={}",
                delete_hits.load(Ordering::SeqCst),
                core.state.shares.revoke_worker_errors_for_test(&share2_id),
                core.state.shares.is_revoke_parked(&share2_id),
            )
        },
    )
    .await;

    // 7. Per-ID `unavailable_ids` + trimmed `kind` checks (Opus P2-1 & P3-1):
    //    `kind = "htp"`, `kind = "s3"` with ID `"acme"`, and `kind = " http "` with bad
    //    `auth_gated` ALL refuse `share_forget_removed_provider` (both by `provider` and `ids`)
    //    and defer revoke instead of parking; then clean `kind = "s3"` with ID `"future-s3"`
    //    (genuinely omitting `"acme"`) STILL parks as `ProviderMissing` and allows forget!
    let created3 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "brief",
                "targetRef": brief3_id,
            })),
        },
    )
    .await?;
    let share3_id = created3["share"]["id"].as_str().unwrap().to_owned();
    for bad_variant in [
        format!(
            "[[providers]]\nkind = \"htp\"\nid = \"acme\"\nlabel = \"Acme\"\nurl = \"{}\"\n",
            server.base_url
        ),
        "[[providers]]\nkind = \"s3\"\nid = \"acme\"\nbucket = \"docs\"\n".to_owned(),
        format!(
            "[[providers]]\nkind = \" http \"\nid = \"other\"\nlabel = \"Other\"\nurl = \"{}\"\nauth_gated = \"yes\"\n",
            server.base_url
        ),
    ] {
        write_private(&providers_path, &bad_variant)?;
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_forget_removed_provider".into(),
                    input: Some(json!({ "provider": "acme" })),
                },
            )
            .await
            .is_err(),
            "forget by provider must refuse variant: {bad_variant}"
        );
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_forget_removed_provider".into(),
                    input: Some(json!({ "ids": [share3_id] })),
                },
            )
            .await
            .is_err(),
            "forget by share ids must refuse variant: {bad_variant}"
        );
    }
    // Revoke under `kind = "htp"` with `id = "acme"` defers (RetryableError, NOT parked!).
    write_private(
        &providers_path,
        &format!(
            "[[providers]]\nkind = \"htp\"\nid = \"acme\"\nlabel = \"Acme\"\nurl = \"{}\"\n",
            server.base_url
        ),
    )?;
    let rev3_htp = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share3_id })),
        },
    )
    .await?;
    assert_eq!(rev3_htp["share"]["state"], "pending_revoke");
    assert!(core.state.shares.revoke_worker_errors_for_test(&share3_id) >= 1);
    assert!(!core.state.shares.is_revoke_parked(&share3_id));

    // Clean future-kind TOML omitting `"acme"` parks cleanly and allows forget!
    write_private(
        &providers_path,
        "[[providers]]\nkind = \"s3\"\nid = \"future-s3\"\nbucket = \"docs\"\n",
    )?;
    let rev3 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share3_id })),
        },
    )
    .await?;
    assert_eq!(rev3["share"]["state"], "pending_revoke");
    assert!(
        core.state.shares.is_revoke_parked(&share3_id),
        "genuinely omitted provider in valid future-kind TOML must still park as ProviderMissing"
    );
    assert_eq!(delete_hits.load(Ordering::SeqCst), 2);

    let forgotten = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "acme" })),
        },
    )
    .await?;
    assert_eq!(forgotten["forgotten"], 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 21. Captain 67c4e399 (3a + 3b) — Unified `last_good_stamp` wake & restart:
//     (1) Removed -> restored provider wakes parked revoke via `share_providers`.
//     (2) Backed-off in-flight revoke (in its 2s backoff sleep) wakes
//         IMMEDIATELY (< 750ms) when repaired TOML is loaded via `share_providers`.
//     (3) Parked revoke survives daemon restart and completes remotely via
//         `recover_pending_revokes(&core2)` on the same SQLite DB.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_parked_and_backed_off_revokes_recover_on_config_restore_and_restart()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let secrets = Arc::new(MemorySecrets::default());

    let delete_hits = Arc::new(AtomicUsize::new(0));
    let next_remote = Arc::new(AtomicUsize::new(1));
    let (del_bg, rem_bg) = (delete_hits.clone(), next_remote.clone());
    let server = MockServer::start(move |req| {
        if req.headers.get("authorization").map(String::as_str) != Some("Bearer wake-tok") {
            return MockResp::empty(401);
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/shares") => {
                let n = rem_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::json(
                    201,
                    json!({ "id": format!("rem-w{n}"), "url": format!("https://wake.example.test/s/rem-w{n}") }),
                )
            }
            ("DELETE", p) if p.starts_with("/shares/rem-w") => {
                del_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::empty(204)
            }
            _ => MockResp::empty(404),
        }
    })
    .await;

    let core = make_core(dir.path())?;
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), secrets.clone());
    let tid = create_thread(&core, "Wake Recovery Thread", ws.path())?;
    let mut brief_ids = Vec::new();
    for i in 1..=3 {
        let b = core.state.store.lock().create_brief(
            &tid,
            json!({ "title": format!("Wake {i}"), "summary": "S", "text": format!("# W{i}\n") }),
        )?;
        brief_ids.push(b["id"].as_str().unwrap().to_owned());
    }

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "acme", "label": "Acme", "url": server.base_url },
                "secret": "wake-tok",
            })),
        },
    )
    .await?;
    let valid_toml = fs_err::read_to_string(&providers_path)?;

    // Part 1: Cleanly removed -> parked -> restored on disk -> `share_providers` wakes revoke!
    let s1 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(
                json!({ "provider": "acme", "targetKind": "brief", "targetRef": brief_ids[0] }),
            ),
        },
    )
    .await?;
    let share1_id = s1["share"]["id"].as_str().unwrap().to_owned();
    write_private(&providers_path, "")?;
    let rev1 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share1_id })),
        },
    )
    .await?;
    assert_eq!(rev1["share"]["state"], "pending_revoke");
    assert!(core.state.shares.is_revoke_parked(&share1_id));
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);

    // Restore on disk and trigger `share_providers` (NO `share_byo`, NO restart).
    write_private(&providers_path, &valid_toml)?;
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    wait_until(
        "restored config to wake parked revoke via share_providers",
        || {
            let state: Option<String> = core
                .state
                .reader
                .lock()
                .conn
                .query_row(
                    "SELECT state FROM artifact_shares WHERE id = ?1",
                    [&share1_id],
                    |r| r.get(0),
                )
                .ok();
            state.as_deref() == Some("revoked") && delete_hits.load(Ordering::SeqCst) == 1
        },
        || format!("delete_hits={}", delete_hits.load(Ordering::SeqCst)),
    )
    .await;

    // Part 2: Backed-off in-flight revoke (in 2s sleep after attempt 2) wakes IMMEDIATELY (< 750ms)
    // when repaired TOML is loaded via `share_providers`!
    let s2 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(
                json!({ "provider": "acme", "targetKind": "brief", "targetRef": brief_ids[1] }),
            ),
        },
    )
    .await?;
    let share2_id = s2["share"]["id"].as_str().unwrap().to_owned();
    write_private(&providers_path, "not valid toml = [[\n")?;
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share2_id })),
        },
    )
    .await?;
    // Attempt 0 (0ms) -> 250ms -> Attempt 1 -> 1s -> Attempt 2 -> enters 2s backoff sleep!
    wait_until(
        "revoke worker to reach 2s backoff sleep (3 RetryableError attempts)",
        || core.state.shares.revoke_worker_errors_for_test(&share2_id) >= 3,
        || {
            format!(
                "errors={}",
                core.state.shares.revoke_worker_errors_for_test(&share2_id)
            )
        },
    )
    .await;
    write_private(&providers_path, &valid_toml)?;
    let wake_t0 = std::time::Instant::now();
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    wait_until(
        "in-flight backed-off revoke to wake immediately on config recovery",
        || {
            let state: Option<String> = core
                .state
                .reader
                .lock()
                .conn
                .query_row(
                    "SELECT state FROM artifact_shares WHERE id = ?1",
                    [&share2_id],
                    |r| r.get(0),
                )
                .ok();
            state.as_deref() == Some("revoked") && delete_hits.load(Ordering::SeqCst) == 2
        },
        || format!("delete_hits={}", delete_hits.load(Ordering::SeqCst)),
    )
    .await;
    let wake_elapsed = wake_t0.elapsed();
    assert!(
        wake_elapsed < Duration::from_millis(750),
        "notify_providers_changed must wake 2s-backed-off revoke immediately (took {wake_elapsed:?})"
    );

    // Part 3: Parked revoke survives daemon restart and completes via `recover_pending_revokes(&core2)`!
    let s3 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(
                json!({ "provider": "acme", "targetKind": "brief", "targetRef": brief_ids[2] }),
            ),
        },
    )
    .await?;
    let share3_id = s3["share"]["id"].as_str().unwrap().to_owned();
    write_private(&providers_path, "")?;
    let rev3 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share3_id })),
        },
    )
    .await?;
    assert_eq!(rev3["share"]["state"], "pending_revoke");
    assert!(core.state.shares.is_revoke_parked(&share3_id));
    assert_eq!(delete_hits.load(Ordering::SeqCst), 2);
    core.state.agent.shutdown();
    drop(core);

    // Restore config on disk, boot fresh `core2` on the SAME SQLite DB, run startup recovery.
    write_private(&providers_path, &valid_toml)?;
    let core2 = make_core(dir.path())?;
    core2.state.shares.byo.set_test_storage(config, secrets);
    let recovered = crate::artifact_shares::recover_pending_revokes(&core2).await?;
    assert_eq!(recovered, 1);
    assert_eq!(delete_hits.load(Ordering::SeqCst), 3);
    let final_state: String = core2.state.reader.lock().conn.query_row(
        "SELECT state FROM artifact_shares WHERE id = ?1",
        [&share3_id],
        |r| r.get(0),
    )?;
    assert_eq!(final_state, "revoked");

    core2.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 22. Fold P2 #2 — Live-sync edit during broken `share-providers.toml`
//     schedules retry/pause (`"Share provider unavailable"`) instead of
//     dropping the edit, and automatically uploads once config is restored!
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_live_sync_retries_and_uploads_after_config_recovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let secrets = Arc::new(MemorySecrets::default());

    let put_hits = Arc::new(AtomicUsize::new(0));
    let put_bg = put_hits.clone();
    let server = MockServer::start(move |req| {
        if req.headers.get("authorization").map(String::as_str) != Some("Bearer live-cfg-tok") {
            return MockResp::empty(401);
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/shares") => MockResp::json(
                201,
                json!({ "id": "rem-lcfg", "url": "https://lcfg.example.test/s/rem-lcfg" }),
            ),
            ("PUT", "/shares/rem-lcfg") => {
                put_bg.fetch_add(1, Ordering::SeqCst);
                MockResp::json(
                    200,
                    json!({ "id": "rem-lcfg", "url": "https://lcfg.example.test/s/rem-lcfg" }),
                )
            }
            _ => MockResp::empty(404),
        }
    })
    .await;

    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);
    core.state
        .shares
        .set_debounce_for_test(Duration::from_millis(5));
    core.state.shares.set_live_sync_retry_timing_for_test(
        vec![Duration::from_millis(5), Duration::from_millis(5)],
        Duration::from_millis(5),
    );
    let tid = create_thread(&core, "Live Sync Config Recovery", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({ "title": "Live Cfg Brief", "summary": "S", "text": "# Version 1\n" }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(json!({
                "action": "save",
                "config": { "id": "acme", "label": "Acme", "url": server.base_url },
                "secret": "live-cfg-tok",
            })),
        },
    )
    .await?;
    let valid_toml = fs_err::read_to_string(&providers_path)?;

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acme",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    assert_eq!(created["share"]["revision"], 1);

    // Corrupt config and edit brief -> live sync MUST schedule retry & pause instead of dropping!
    write_private(&providers_path, "not valid toml = [[\n")?;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({ "id": brief_id, "revision": 1, "text": "# Version 2\n" })),
        },
    )
    .await?;

    let pause_deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        let listed = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
            },
        )
        .await?;
        let row = &listed["shares"][0];
        if row["liveSyncError"] == "Share provider unavailable" {
            assert_eq!(row["revision"], 1);
            assert_eq!(row["localChanged"], true);
            break;
        }
        assert!(
            std::time::Instant::now() < pause_deadline,
            "timed out waiting for liveSyncError='Share provider unavailable'; share={row}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(put_hits.load(Ordering::SeqCst), 0);

    // Restore config on disk and trigger `share_providers` (NO second brief edit, NO `share_byo`)!
    write_private(&providers_path, &valid_toml)?;
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;

    let resume_deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    loop {
        let listed = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
            },
        )
        .await?;
        let row = &listed["shares"][0];
        if row["revision"] == 2 && row["liveSyncError"].is_null() {
            assert_eq!(row["localChanged"], false);
            break;
        }
        assert!(
            std::time::Instant::now() < resume_deadline,
            "timed out waiting for live sync to upload missed edit after config recovery; share={row}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(put_hits.load(Ordering::SeqCst), 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 21. PR 3c — `share_byo` `action: "test"` security & protocol invariants:
//     HTTPS-only (except loopback), no userinfo/query/fragment, no disk writes
//     on draft test, redirect refusal with zero leak, real-time bounded timeout,
//     zero secret/envelope bytes across results & errors & receipts::digest,
//     URL-change secret isolation, and strict local-user-only actor gate.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn share_byo_test_action_enforces_https_only_except_loopback_and_draft_secret_rules()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let providers_path = ShareProvidersFile::path_beside(&config);
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), secrets);

    let wf = |input: Value| {
        let c = core.clone();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_byo".into(),
                    input: Some(input),
                },
            )
            .await
        }
    };

    // Rejects non-loopback HTTP, embedded credentials, query, and fragment before any network I/O.
    for (bad_url, expected_reason) in [
        ("http://example.com", "HTTPS"),
        ("http://evil.localhost.example.com", "HTTPS"),
        ("https://u:p@example.com", "credentials"),
        ("https://example.com?q=1", "query/fragment"),
        ("https://example.com#frag", "query/fragment"),
    ] {
        let err = wf(json!({
            "action": "test",
            "config": { "id": "bad", "label": "Bad", "url": bad_url },
        }))
        .await
        .expect_err("invalid base URL must be rejected");
        let msg = format!("{err:#}");
        assert!(
            msg.contains(expected_reason) && !msg.contains("Probe:"),
            "expected URL validation error containing {expected_reason:?} before any Probe request for {bad_url}, got: {msg}"
        );
    }
    assert!(
        !providers_path.exists(),
        "draft test must never create share-providers.toml"
    );

    // Loopback HTTP draft test succeeds without writing disk and carries inline auth.
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("HEAD", "/shares") => MockResp::empty(200),
        _ => MockResp::empty(404),
    })
    .await;
    let draft_ok = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": {
                "id": "draft-srv",
                "label": "Draft Server",
                "url": server.base_url,
                "authHeader": "X-Custom-Auth",
                "authScheme": "Token",
            },
            "secret": "inline-draft-tok",
        })),
    )
    .await
    .expect("timed out waiting for loopback HTTP draft test")?;
    assert_eq!(draft_ok, json!({ "ok": true, "status": 200 }));
    assert!(
        !providers_path.exists(),
        "draft test must never touch share-providers.toml on disk"
    );
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "HEAD");
    assert_eq!(reqs[0].path, "/shares");
    assert_eq!(
        reqs[0].headers.get("x-custom-auth").map(String::as_str),
        Some("Token inline-draft-tok")
    );

    // `HEAD /shares` probe accepts 405 Method Not Allowed (consistent with `test_connection`
    // for minimal write-only BYO servers) while still failing 401, 403, 404, and 500.
    let status_code = Arc::new(std::sync::atomic::AtomicU16::new(405));
    let sc = status_code.clone();
    let status_srv = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("HEAD", "/shares") => MockResp::empty(sc.load(Ordering::SeqCst)),
        _ => MockResp::empty(404),
    })
    .await;
    let ok_405 = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": { "id": "write-only", "label": "Write Only", "url": status_srv.base_url },
        })),
    )
    .await
    .expect("timed out waiting for 405 HEAD probe")?;
    assert_eq!(ok_405, json!({ "ok": true, "status": 405 }));
    for (code, expected) in [
        (401u16, "HTTP 401"),
        (403u16, "HTTP 403"),
        (404u16, "HTTP 404"),
        (500u16, "HTTP 500"),
    ] {
        status_code.store(code, Ordering::SeqCst);
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            wf(json!({
                "action": "test",
                "config": { "id": "write-only", "label": "Write Only", "url": status_srv.base_url },
            })),
        )
        .await
        .expect("timed out waiting for error status probe")
        .expect_err("non-2xx/non-405 probe status must fail");
        assert!(
            format!("{err:#}").contains(expected),
            "expected {expected} for status {code}, got: {err:#}"
        );
    }

    // HTTPS URL passes URL validation (fails at transport on closed loopback port, not URL rule).
    let closed_listener = TcpListener::bind("127.0.0.1:0").await?;
    let closed_port = closed_listener.local_addr()?.port();
    drop(closed_listener);
    let https_err = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": {
                "id": "https-srv",
                "label": "HTTPS Server",
                "url": format!("https://127.0.0.1:{closed_port}"),
            },
        })),
    )
    .await
    .expect("timed out waiting for HTTPS probe against closed port")
    .expect_err("closed HTTPS port must fail at transport");
    let https_msg = format!("{https_err:#}");
    assert!(
        https_msg.starts_with("Probe: ") && !https_msg.contains("Probe: Probe: "),
        "HTTPS URL must pass validation and fail once in transport: {https_msg}"
    );

    // Saved provider test (`id`), draft same-URL secret reuse (`secret` omitted),
    // and explicit unauthenticated draft test (`secret: ""`).
    wf(json!({
        "action": "save",
        "config": { "id": "saved-srv", "label": "Saved", "url": server.base_url },
        "secret": "saved-secret-tok",
    }))
    .await?;

    let by_id = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({ "action": "test", "id": "saved-srv" })),
    )
    .await
    .expect("timed out waiting for saved-id test")?;
    assert_eq!(by_id, json!({ "ok": true, "status": 200 }));
    assert_eq!(
        server
            .requests()
            .last()
            .and_then(|r| r.headers.get("authorization"))
            .map(String::as_str),
        Some("Bearer saved-secret-tok")
    );

    let draft_same_url = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": {
                "id": "Saved-Srv",
                "label": "Saved Renamed",
                "url": format!("{}/", server.base_url),
            },
        })),
    )
    .await
    .expect("timed out waiting for same-URL draft test")?;
    assert_eq!(draft_same_url, json!({ "ok": true, "status": 200 }));
    assert_eq!(
        server
            .requests()
            .last()
            .and_then(|r| r.headers.get("authorization"))
            .map(String::as_str),
        Some("Bearer saved-secret-tok")
    );

    let draft_empty_secret = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": { "id": "saved-srv", "label": "Saved", "url": server.base_url },
            "secret": "",
        })),
    )
    .await
    .expect("timed out waiting for empty-secret draft test")?;
    assert_eq!(draft_empty_secret, json!({ "ok": true, "status": 200 }));
    assert_eq!(
        server
            .requests()
            .last()
            .and_then(|r| r.headers.get("authorization")),
        None,
        "explicit empty secret must test unauthenticated"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn share_byo_test_action_refuses_redirects_carrying_auth() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);

    let secret = "redirect-bearer-canary-88219";
    let steal_server = MockServer::start(|_| MockResp::empty(200)).await;
    let redirect_target = format!("{}/steal", steal_server.base_url);
    let redirect_server =
        MockServer::start(move |_| MockResp::redirect(redirect_target.clone())).await;

    let wf = |input: Value| {
        let c = core.clone();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_byo".into(),
                    input: Some(input),
                },
            )
            .await
        }
    };

    // Draft test with inline bearer token must refuse 302 and send ZERO requests to server 2.
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": { "id": "redir", "label": "Redir", "url": redirect_server.base_url },
            "secret": secret,
        })),
    )
    .await
    .expect("timed out waiting for redirect refusal")
    .expect_err("302 redirect must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.to_ascii_lowercase().contains("redirect"),
        "expected redirect refusal error: {msg}"
    );
    assert!(!msg.contains("Probe: Probe: "), "double prefix: {msg}");
    assert!(!msg.contains(secret), "secret leaked in error: {msg}");
    assert!(
        steal_server.requests().is_empty(),
        "redirect target must receive 0 requests (got {})",
        steal_server.requests().len()
    );

    // Saved-ID test must also refuse 302 with ZERO requests to server 2.
    wf(json!({
        "action": "save",
        "config": { "id": "redir", "label": "Redir", "url": redirect_server.base_url },
        "secret": secret,
    }))
    .await?;
    let saved_err = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({ "action": "test", "id": "redir" })),
    )
    .await
    .expect("timed out waiting for saved-id redirect refusal")
    .expect_err("saved-id 302 redirect must fail");
    assert!(!format!("{saved_err:#}").contains(secret));
    assert!(steal_server.requests().is_empty());

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn share_byo_test_action_enforces_bounded_timeout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);
    *core.state.shares.byo.probe_timeout.lock() = Some(Duration::from_millis(150));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let release = Arc::new(Notify::new());
    let release_bg = release.clone();
    let accept_task = tokio::spawn(async move {
        if let Ok((_stream, _)) = listener.accept().await {
            release_bg.notified().await;
        }
    });

    let started = std::time::Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(1),
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_byo".into(),
                input: Some(json!({
                    "action": "test",
                    "config": {
                        "id": "slow-srv",
                        "label": "Slow Server",
                        "url": format!("http://127.0.0.1:{port}"),
                    },
                    "secret": "timeout-canary-tok-551",
                })),
            },
        ),
    )
    .await
    .expect("share_byo test exceeded 1s wall-clock timeout bound");
    let elapsed = started.elapsed();
    release.notify_waiters();
    accept_task.abort();

    let err = res.expect_err("stalled endpoint must time out");
    let msg = format!("{err:#}");
    assert_eq!(
        crate::share_byo::PROBE_TIMEOUT_CAP,
        Duration::from_secs(15),
        "production probe timeout cap must stay bounded at 15s"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "expected timeout well under 1s, took {elapsed:?}"
    );
    assert!(
        msg.to_ascii_lowercase().contains("timed out"),
        "expected timeout error message, got: {msg}"
    );
    assert!(!msg.contains("Probe: Probe: "), "double prefix: {msg}");
    assert!(!msg.contains("timeout-canary-tok-551"), "secret leaked");

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn share_byo_test_action_zero_secret_in_result_errors_and_url_change_isolation() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");

    let canary = "canary-test-secret-49201";
    let canary_envelope = format!("{{\"dest\":\"https://x\",\"secret\":\"{canary}\"}}");

    struct LeakyReadSecrets {
        inner: MemorySecrets,
        fail_read: AtomicBool,
        echo: String,
    }
    impl Secrets for LeakyReadSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.inner.save(account, key)
        }
        fn read(&self, account: &str) -> Result<String> {
            if self.fail_read.load(Ordering::SeqCst) {
                bail!("keychain read error echoing {}", self.echo);
            }
            self.inner.read(account)
        }
        fn read_optional(&self, account: &str) -> Result<Option<String>> {
            if self.fail_read.load(Ordering::SeqCst) {
                bail!("keychain read error echoing {}", self.echo);
            }
            self.inner.read_optional(account)
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.inner.delete(account)
        }
    }

    let secrets = Arc::new(LeakyReadSecrets {
        inner: MemorySecrets::default(),
        fail_read: AtomicBool::new(false),
        echo: canary_envelope.clone(),
    });
    let core = make_core(dir.path())?;
    core.state
        .shares
        .byo
        .set_test_storage(config, secrets.clone());

    let assert_clean = |text: &str| {
        assert!(!text.contains(canary), "leaked canary secret: {text}");
        assert!(
            !text.contains("\"dest\""),
            "leaked secret JSON envelope: {text}"
        );
        assert!(
            !text.contains("Probe: Probe: "),
            "double Probe prefix: {text}"
        );
    };

    let mode = Arc::new(AtomicUsize::new(200));
    let mode_bg = mode.clone();
    let canary_body = format!("echoed token {canary} and envelope {canary_envelope}");
    let server_1 = MockServer::start(move |_| {
        let code = mode_bg.load(Ordering::SeqCst) as u16;
        if code == 200 {
            MockResp::empty(200)
        } else {
            MockResp::html(code, &canary_body)
        }
    })
    .await;
    let server_2 = MockServer::start(|_| MockResp::empty(200)).await;

    let wf = |input: Value| {
        let c = core.clone();
        async move {
            handle(
                &c,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_byo".into(),
                    input: Some(input),
                },
            )
            .await
        }
    };

    // 1. Save provider on server_1 with canary token; verify 200 result has zero secret bytes.
    wf(json!({
        "action": "save",
        "config": { "id": "iso-srv", "label": "Iso", "url": server_1.base_url },
        "secret": canary,
    }))
    .await?;
    let ok = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({ "action": "test", "id": "iso-srv" })),
    )
    .await
    .expect("timed out on 200 test")?;
    assert_eq!(ok, json!({ "ok": true, "status": 200 }));
    assert_clean(&ok.to_string());

    // 2. HTTP 401 and 500 echoing raw token & envelope in body -> Err with zero secret bytes.
    for code in [401usize, 500usize] {
        mode.store(code, Ordering::SeqCst);
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            wf(json!({ "action": "test", "id": "iso-srv" })),
        )
        .await
        .expect("timed out on non-2xx test")
        .expect_err("non-2xx probe must fail");
        assert_clean(&format!("{err:#}"));
        assert_clean(&format!("{err:?}"));
    }
    mode.store(200, Ordering::SeqCst);

    // 3. Secret-store read error echoing token & envelope -> Err with zero secret/envelope bytes.
    secrets.fail_read.store(true, Ordering::SeqCst);
    let read_err = wf(json!({ "action": "test", "id": "iso-srv" }))
        .await
        .expect_err("failing secret read must fail closed");
    assert_clean(&format!("{read_err:#}"));
    assert_clean(&format!("{read_err:?}"));
    secrets.fail_read.store(false, Ordering::SeqCst);

    // 4. Malformed JSON placing token in `authGated` -> Err with zero secret bytes.
    let bad_json_err = wf(json!({
        "action": "test",
        "config": {
            "id": "iso-srv",
            "label": "Iso",
            "url": server_1.base_url,
            "authGated": canary,
        },
    }))
    .await
    .expect_err("malformed authGated type must fail");
    assert_eq!(
        format!("{bad_json_err:#}"),
        "Invalid share_byo request payload"
    );
    assert_clean(&format!("{bad_json_err:?}"));

    // 5. Draft test with CHANGED URL and omitted `secret` MUST NOT send server_1's saved token!
    let moved_ok = tokio::time::timeout(
        Duration::from_secs(5),
        wf(json!({
            "action": "test",
            "config": { "id": "iso-srv", "label": "Iso Moved", "url": server_2.base_url },
        })),
    )
    .await
    .expect("timed out on changed-URL draft test")?;
    assert_eq!(moved_ok, json!({ "ok": true, "status": 200 }));
    let s2_reqs = server_2.requests();
    assert_eq!(s2_reqs.len(), 1);
    assert_eq!(
        s2_reqs[0].headers.get("authorization"),
        None,
        "draft test with changed URL and omitted secret must NEVER send old URL's saved token"
    );

    // 6. receipts::digest strips `"secret"` for `action: "test"` as well.
    let req_test = |secret: Option<&str>| {
        let mut input = json!({
            "action": "test",
            "config": { "id": "iso-srv", "label": "Iso", "url": "https://a.example.test" },
        });
        if let Some(s) = secret {
            input["secret"] = json!(s);
        }
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_byo".into(),
            input: Some(input),
        }
    };
    let d1 = crate::receipts::digest(&req_test(Some("tok-one")))?;
    let d2 = crate::receipts::digest(&req_test(Some("tok-two")))?;
    let d3 = crate::receipts::digest(&req_test(None))?;
    assert_eq!(d1, d2);
    assert_eq!(d1, d3);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn share_byo_test_action_actor_gate_refuses_non_local_user_and_agent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state.shares.byo.set_test_storage(config, secrets);

    let tid = create_thread(&core, "Test Action Gate Thread", ws.path())?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&tid)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }

    let server = MockServer::start(|_| MockResp::empty(200)).await;
    let req = |input: Value| Request::Workflow {
        thread_id: String::new(),
        operation: "share_byo".into(),
        input: Some(input),
    };

    // Local Actor::User (!shared_client) -> ALLOWED!
    crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "save",
            "config": { "id": "gate-test", "label": "Gate Test", "url": server.base_url },
            "secret": "gate-test-tok",
        })),
        None,
    )
    .await?;
    let ok = tokio::time::timeout(
        Duration::from_secs(5),
        crate::session::handle_in(
            &core,
            Actor::User,
            req(json!({ "action": "test", "id": "gate-test" })),
            None,
        ),
    )
    .await
    .expect("timed out on local user test action")?;
    assert_eq!(ok, json!({ "ok": true, "status": 200 }));
    assert_eq!(server.requests().len(), 1);

    let test_inputs = [
        json!({ "action": "test", "id": "gate-test" }),
        json!({
            "action": "test",
            "config": { "id": "draft", "label": "Draft", "url": server.base_url },
            "secret": "inline-tok",
        }),
    ];

    for input in &test_inputs {
        // Phone (`Actor::RemoteControl`) -> REFUSED.
        let phone =
            crate::session::handle_in(&core, Actor::RemoteControl, req(input.clone()), None)
                .await
                .expect_err("phone must be refused share_byo test");
        assert_eq!(format!("{phone:#}"), "Not available on this host");

        // Linked peer (`Actor::Peer`) -> REFUSED.
        let peer = crate::session::handle_in(
            &core,
            Actor::Peer("linked-computer".into()),
            req(input.clone()),
            None,
        )
        .await
        .expect_err("peer must be refused share_byo test");
        assert_eq!(format!("{peer:#}"), "Not available on this host");

        // Shared client (`shared_client = true`) -> REFUSED.
        let shared = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            req(input.clone()),
            None,
            crate::session::CallPolicy::default(),
            true,
        )
        .await
        .expect_err("shared_client must be refused share_byo test");
        assert_eq!(format!("{shared:#}"), "Not available on this host");

        // Direct agent & peer execution paths -> REFUSED.
        let in_turn =
            crate::workflow::execute_in_turn(&core, &tid, "share_byo", input.clone(), None)
                .await
                .expect_err("execute_in_turn must refuse share_byo test");
        assert_eq!(format!("{in_turn:#}"), "share_byo is not an agent tool");

        let direct_agent = crate::workflow::execute(&core, &tid, "share_byo", input.clone(), true)
            .await
            .expect_err("workflow::execute(agent=true) must refuse share_byo test");
        assert_eq!(
            format!("{direct_agent:#}"),
            "share_byo is not an agent tool"
        );

        let direct_dispatch = crate::artifact_shares::execute_workflow(
            &core,
            &tid,
            "share_byo",
            input.clone(),
            true,
            false,
            None,
            None,
        )
        .await
        .expect_err("artifact_shares::execute_workflow(agent=true) must refuse share_byo test");
        assert_eq!(
            format!("{direct_dispatch:#}"),
            "share_byo is not an agent tool"
        );
    }

    // Peer forwarding (`host: "peer-host"`) -> REFUSED with ZERO bytes sent!
    struct CountingSession(Arc<AtomicUsize>);
    impl crate::peers::Session for CountingSession {
        fn request(
            &self,
            _request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(json!({})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
        }
    }
    let forwarded = Arc::new(AtomicUsize::new(0));
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        Arc::new(CountingSession(forwarded.clone())),
    )))?;
    let fwd_err = crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "test",
            "host": "peer-host",
            "config": { "id": "fwd", "label": "Fwd", "url": server.base_url },
            "secret": "never-forward-tok",
        })),
        None,
    )
    .await
    .expect_err("share_byo test must never forward to a peer");
    assert_eq!(format!("{fwd_err:#}"), "Not available on this host");
    assert_eq!(forwarded.load(Ordering::SeqCst), 0);

    // None of the refused callers triggered a single probe request against the server!
    assert_eq!(server.requests().len(), 1);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn share_byo_create_action_rejects_duplicates_and_old_decoder_refuses_create() -> Result<()> {
    // 0a. Prove a pre-`create` daemon decoder (exact a9e47a65d11c schema: List | Save | Delete | Test)
    // fails closed on `action: "create"` instead of silently treating it as an upsert.
    #[derive(serde::Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case")]
    #[allow(dead_code)]
    enum PreCreateWorkflowInput {
        List,
        Save {
            config: Value,
            secret: Option<String>,
        },
        Delete {
            id: String,
        },
        Test(Value),
    }
    let create_payload = json!({
        "action": "create",
        "config": {
            "id": "acme",
            "label": "Acme Primary",
            "url": "https://acme-a.example.test",
        },
        "secret": "tok-a",
    });
    assert!(
        serde_json::from_value::<PreCreateWorkflowInput>(create_payload.clone()).is_err(),
        "pre-create daemon enum must reject action='create'"
    );

    // 0b. Verify `receipts::digest` strips `secret` from `action: "create"` too.
    let req = |input: Value| Request::Workflow {
        thread_id: String::new(),
        operation: "share_byo".into(),
        input: Some(input),
    };
    let d1 = crate::receipts::digest(&req(create_payload.clone()))?;
    let d2 = crate::receipts::digest(&req(json!({
        "action": "create",
        "config": {
            "id": "acme",
            "label": "Acme Primary",
            "url": "https://acme-a.example.test",
        },
        "secret": "completely-different-secret",
    })))?;
    let d3 = crate::receipts::digest(&req(json!({
        "action": "create",
        "config": {
            "id": "acme",
            "label": "Acme Primary",
            "url": "https://acme-b.example.test",
        },
        "secret": "tok-a",
    })))?;
    assert_eq!(d1, d2, "receipts::digest must omit secret on action=create");
    assert_ne!(d1, d3, "receipts::digest must still hash config fields");

    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets::default());
    let core = make_core(dir.path())?;
    core.state
        .shares
        .byo
        .set_test_storage(config.clone(), secrets.clone());

    // 1. `action: "create"` creates initial provider "acme" with URL A and token "tok-a".
    let created = crate::session::handle_in(&core, Actor::User, req(create_payload), None).await?;
    assert_eq!(created["provider"]["id"], "acme");
    assert_eq!(created["provider"]["hasSecret"], true);

    // 2. Duplicate `action: "create"` with case variant "Acme" MUST fail without modifying TOML or secrets.
    let err = crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "create",
            "config": {
                "id": "Acme",
                "label": "Dup",
                "url": "https://other.example.test",
            },
            "secret": "tok-b",
        })),
        None,
    )
    .await
    .expect_err("action=create for existing provider ID must fail");
    assert!(
        format!("{err:#}").contains("already exists"),
        "expected 'already exists' error, got: {err:#}"
    );

    let file = ShareProvidersFile::load_from(&ShareProvidersFile::path_beside(&config))?;
    let entry = file
        .entries
        .iter()
        .find_map(|e| match e {
            ProviderEntry::Http(c) if c.id == "acme" => Some(c),
            _ => None,
        })
        .expect("original acme entry must remain in share-providers.toml");
    assert_eq!(entry.label, "Acme Primary");
    assert_eq!(entry.url, "https://acme-a.example.test");
    assert_eq!(
        read_secret(secrets.as_ref(), &config, entry)?
            .as_deref()
            .map(String::as_str),
        Some("tok-a"),
        "original secret must remain untouched after rejected action=create"
    );

    // 3. `action: "save"` still updates "acme" normally (backwards-compatible upsert).
    let updated = crate::session::handle_in(
        &core,
        Actor::User,
        req(json!({
            "action": "save",
            "config": {
                "id": "acme",
                "label": "Acme Updated",
                "url": "https://acme-a.example.test",
            },
        })),
        None,
    )
    .await?;
    assert_eq!(updated["provider"]["label"], "Acme Updated");
    assert_eq!(updated["provider"]["hasSecret"], true);

    core.state.agent.shutdown();
    Ok(())
}
