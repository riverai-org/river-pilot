use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier};

use anyhow::Result;

use crate::{
    iroh_key::{
        BACKUP_EXCLUSION, FILE, HOST_FILE, KEY_BYTES, backup_exclusion_value, load_or_create, path,
        publish_and_read_key_unlocked, publish_and_verify_host_unlocked, record_host,
        recorded_host,
    },
    snapshot,
    store::Store,
};

const HOST: &str = "8d1f4b2a-6c3e-4f5a-9b7d-0e2c4a6f8b1d";

/// The key is recorded for its host as it is made; one from before the
/// record is this host's; one recorded for another host, which a Full reset
/// by an older build left, is never used.
#[test]
fn a_key_is_used_only_by_the_host_it_was_made_for() -> Result<()> {
    let root = tempfile::tempdir()?;
    let made = load_or_create(root.path(), HOST)?;
    assert_eq!(recorded_host(root.path())?.as_deref(), Some(HOST));
    assert_eq!(
        fs_err::metadata(root.path().join(HOST_FILE))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let before_the_record = tempfile::tempdir()?;
    let key = [7u8; KEY_BYTES];
    crate::private_file::write(&path(before_the_record.path()), &key, "test key")?;
    let adopted = load_or_create(before_the_record.path(), HOST)?;
    assert_eq!(adopted.bytes(), &key, "an update keeps the key");
    assert_eq!(
        recorded_host(before_the_record.path())?.as_deref(),
        Some(HOST)
    );

    record_host(root.path(), "the-host-before-a-reset")?;
    let error = load_or_create(root.path(), HOST).unwrap_err();
    assert!(
        format!("{error:#}").contains("before a Full reset"),
        "{error:#}"
    );
    assert_eq!(
        fs_err::read(path(root.path()))?,
        made.bytes().to_vec(),
        "refused, not replaced, here: the start's check replaces it"
    );
    Ok(())
}

#[test]
fn the_key_is_made_once_kept_private_and_never_shown() -> Result<()> {
    let root = tempfile::tempdir()?;
    let first = load_or_create(root.path(), HOST)?;
    let file = path(root.path());
    assert_eq!(file.file_name().unwrap(), FILE);
    assert_eq!(
        fs_err::metadata(&file)?.permissions().mode() & 0o777,
        0o600,
        "only this user reads the key"
    );
    assert_eq!(fs_err::read(&file)?.len(), KEY_BYTES);
    let again = load_or_create(root.path(), HOST)?;
    assert_eq!(
        again.bytes(),
        first.bytes(),
        "a restart keeps the endpoint id"
    );
    let other = load_or_create(tempfile::tempdir()?.path(), HOST)?;
    assert_ne!(
        other.bytes(),
        first.bytes(),
        "each data directory draws its own"
    );
    let shown = format!("{first:?}");
    assert_eq!(shown, "EndpointKey(<redacted>)");
    Ok(())
}

#[test]
fn a_damaged_or_exposed_key_file_is_refused_never_replaced() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = path(root.path());
    fs_err::write(&file, [7u8; 31])?;
    fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    let error = load_or_create(root.path(), HOST).unwrap_err();
    assert!(format!("{error:#}").contains("32-byte"), "{error:#}");
    assert_eq!(
        fs_err::read(&file)?,
        [7u8; 31],
        "the file is left as it was"
    );

    fs_err::write(&file, [7u8; 32])?;
    fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
    assert!(
        load_or_create(root.path(), HOST).is_err(),
        "a key another user can read is not used"
    );

    fs_err::remove_file(&file)?;
    let elsewhere = root.path().join("elsewhere");
    fs_err::write(&elsewhere, [7u8; 32])?;
    fs_err::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600))?;
    std::os::unix::fs::symlink(&elsewhere, &file)?;
    assert!(
        load_or_create(root.path(), HOST).is_err(),
        "a symlink is not followed to a key"
    );
    Ok(())
}

#[test]
fn the_backup_exclusion_is_the_value_tmutil_writes() {
    // `tmutil addexclusion` (sticky) writes this binary property list: the
    // string "com.apple.backupd", 61 bytes in all.
    let expected: Vec<u8> = [
        &b"bplist00"[..],
        &[0x5f, 0x10, 0x11],
        b"com.apple.backupd",
        &[0x08],
        &[0, 0, 0, 0, 0, 0, 1, 1],
        &[0, 0, 0, 0, 0, 0, 0, 1],
        &[0, 0, 0, 0, 0, 0, 0, 0],
        &[0, 0, 0, 0, 0, 0, 0, 0x1c],
    ]
    .concat();
    assert_eq!(backup_exclusion_value(), expected);
    assert_eq!(expected.len(), 61);
    assert_eq!(
        BACKUP_EXCLUSION,
        "com.apple.metadata:com_apple_backup_excludeItem"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn on_macos_the_key_file_is_excluded_from_time_machine() -> Result<()> {
    let root = tempfile::tempdir()?;
    load_or_create(root.path(), HOST)?;
    let mut value = vec![0u8; 256];
    let read = rustix::fs::getxattr(path(root.path()), BACKUP_EXCLUSION, &mut value)?;
    value.truncate(read);
    assert_eq!(value, backup_exclusion_value());
    Ok(())
}

#[test]
fn a_snapshot_never_carries_the_key() -> Result<()> {
    let source = tempfile::tempdir()?;
    let config_dir = source.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let config = config_dir.join("config.toml");
    fs_err::write(&config, "keepAwake = false\n")?;
    let root = source.path().join("data");
    fs_err::create_dir_all(&root)?;
    let store = Store::open(&root)?;
    let key = load_or_create(&root, HOST)?;

    let out = source.path().join("river-pilot.snapshot.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        "host-1",
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;
    let unpacked = zstd::decode_all(fs_err::File::open(&out)?)?;
    let mut archive = tar::Archive::new(unpacked.as_slice());
    for entry in archive.entries()? {
        let entry = entry?;
        let name = entry.path()?.to_string_lossy().into_owned();
        assert!(!name.contains(FILE), "the archive holds {name}");
    }
    assert!(
        !unpacked
            .windows(KEY_BYTES)
            .any(|window| window == key.bytes()),
        "the key's bytes are nowhere in the archive"
    );

    let target = tempfile::tempdir()?;
    let restored = target.path().join("data");
    let restored_config = target.path().join("config").join("config.toml");
    snapshot::restore(&out, &restored, &restored_config, false, "/home/b")?;
    assert!(
        !path(&restored).exists(),
        "a restored host makes its own key"
    );
    Ok(())
}

#[test]
fn concurrent_load_or_create_returns_one_key_matching_disk() -> Result<()> {
    const THREADS: usize = 16;
    const ITERATIONS: usize = 16;

    for iteration in 0..ITERATIONS {
        let root = tempfile::tempdir()?;
        let barrier = Arc::new(Barrier::new(THREADS));
        let keys: Vec<[u8; KEY_BYTES]> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let root_path = root.path();
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        load_or_create(root_path, HOST).map(|key| *key.bytes())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker thread panicked"))
                .collect::<Result<Vec<_>>>()
        })?;

        let on_disk = fs_err::read(path(root.path()))?;
        assert_eq!(on_disk.len(), KEY_BYTES, "iteration {iteration}");
        for (idx, key) in keys.iter().enumerate() {
            assert_eq!(
                key.as_slice(),
                on_disk.as_slice(),
                "iteration {iteration}, thread {idx} returned a key different from disk"
            );
        }
        assert_eq!(
            recorded_host(root.path())?.as_deref(),
            Some(HOST),
            "iteration {iteration}"
        );
        assert_eq!(
            fs_err::metadata(path(root.path()))?.permissions().mode() & 0o777,
            0o600,
            "iteration {iteration}"
        );
        assert_eq!(
            fs_err::metadata(root.path().join(HOST_FILE))?
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "iteration {iteration}"
        );
        let leftovers: Vec<_> = fs_err::read_dir(root.path())?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            leftovers.is_empty(),
            "iteration {iteration} left temp files behind: {leftovers:?}"
        );
    }
    Ok(())
}

#[test]
fn publish_and_read_key_never_clobbers_existing_key_or_invalid_entry() -> Result<()> {
    // Cross-process loser: an existing valid key on disk is never overwritten,
    // and the caller receives the on-disk key instead of its own candidate.
    let root = tempfile::tempdir()?;
    let winner = [0xAA; KEY_BYTES];
    let loser = [0xBB; KEY_BYTES];
    crate::private_file::write(&path(root.path()), &winner, "test key")?;

    let returned = publish_and_read_key_unlocked(root.path(), &loser)?;
    assert_eq!(returned.bytes(), &winner);
    assert_eq!(fs_err::read(path(root.path()))?, winner.to_vec());

    // Multi-process race simulation (bypasses in-process `KEY_LOCK`): 16
    // callers simultaneously race to publish distinct candidate keys.
    const THREADS: usize = 16;
    for iteration in 0..8 {
        let race_root = tempfile::tempdir()?;
        let barrier = Arc::new(Barrier::new(THREADS));
        let results: Vec<[u8; KEY_BYTES]> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|idx| {
                    let root_path = race_root.path();
                    let barrier = Arc::clone(&barrier);
                    let candidate = [idx as u8 + 1; KEY_BYTES];
                    scope.spawn(move || {
                        barrier.wait();
                        publish_and_read_key_unlocked(root_path, &candidate).map(|key| *key.bytes())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker thread panicked"))
                .collect::<Result<Vec<_>>>()
        })?;
        let on_disk = fs_err::read(path(race_root.path()))?;
        assert_eq!(on_disk.len(), KEY_BYTES, "iteration {iteration}");
        for (idx, returned_key) in results.iter().enumerate() {
            assert_eq!(
                returned_key.as_slice(),
                on_disk.as_slice(),
                "iteration {iteration}, worker {idx} diverged from disk"
            );
        }
        assert_eq!(
            fs_err::metadata(path(race_root.path()))?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let leftovers: Vec<_> = fs_err::read_dir(race_root.path())?
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    // Existing damaged, exposed, or symlinked key files are refused, never clobbered.
    let bad = tempfile::tempdir()?;
    let bad_path = path(bad.path());
    fs_err::write(&bad_path, [5u8; 31])?;
    fs_err::set_permissions(&bad_path, std::fs::Permissions::from_mode(0o600))?;
    assert!(publish_and_read_key_unlocked(bad.path(), &loser).is_err());
    assert_eq!(fs_err::read(&bad_path)?, [5u8; 31]);

    fs_err::write(&bad_path, [5u8; KEY_BYTES])?;
    fs_err::set_permissions(&bad_path, std::fs::Permissions::from_mode(0o644))?;
    assert!(publish_and_read_key_unlocked(bad.path(), &loser).is_err());
    assert_eq!(fs_err::read(&bad_path)?, [5u8; KEY_BYTES]);

    fs_err::remove_file(&bad_path)?;
    let elsewhere = bad.path().join("elsewhere");
    fs_err::write(&elsewhere, [6u8; KEY_BYTES])?;
    fs_err::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600))?;
    std::os::unix::fs::symlink(&elsewhere, &bad_path)?;
    assert!(publish_and_read_key_unlocked(bad.path(), &loser).is_err());
    assert_eq!(fs_err::read(&elsewhere)?, [6u8; KEY_BYTES]);
    assert!(
        fs_err::symlink_metadata(&bad_path)?
            .file_type()
            .is_symlink()
    );
    Ok(())
}

#[test]
fn publish_and_verify_host_never_clobbers_existing_host_record() -> Result<()> {
    let root = tempfile::tempdir()?;
    publish_and_verify_host_unlocked(root.path(), HOST)?;
    assert_eq!(recorded_host(root.path())?.as_deref(), Some(HOST));

    // Same host racing an already-created record succeeds cleanly.
    publish_and_verify_host_unlocked(root.path(), HOST)?;
    assert_eq!(recorded_host(root.path())?.as_deref(), Some(HOST));

    // A different host racing an existing record is refused without clobbering it.
    let error = publish_and_verify_host_unlocked(root.path(), "another-host").unwrap_err();
    assert!(
        format!("{error:#}").contains("before a Full reset"),
        "{error:#}"
    );
    assert_eq!(recorded_host(root.path())?.as_deref(), Some(HOST));
    Ok(())
}
