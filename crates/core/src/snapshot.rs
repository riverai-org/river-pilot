#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail, ensure};
#[cfg(unix)]
use fs_err::os::unix::fs::OpenOptionsExt;
use rusqlite::Connection;
#[cfg(unix)]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::migrate::Worktree;

/// What one snapshot archive holds, as `snapshot.json` inside it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: u32,
    pub host: String,
    pub taken_at: String,
    pub river_pilot_version: String,
    /// `PRAGMA user_version` of `threads.sqlite` when it was copied.
    pub schema: i64,
    /// The data directory the snapshot was taken from. Attachment paths in
    /// the database are absolute under it; a restore rewrites them to the
    /// destination's directory.
    #[serde(default)]
    pub root: String,
    /// `$HOME` where the snapshot was taken. Thread working directories
    /// under it are rewritten to the restoring host's home.
    #[serde(default)]
    pub home: String,
    /// The active threads' linked worktrees; a restore recreates the missing
    /// ones from their branches on `origin`.
    #[serde(default)]
    pub worktrees: Vec<Worktree>,
    /// The move this snapshot is for, kept as `moved-id` by the store that
    /// restores it. Empty for a snapshot taken outside a move.
    #[serde(default)]
    pub move_id: String,
    /// `keybindings.toml` beside the snapshot's `config.toml`, empty when
    /// it had none. Carried in the manifest because older restores refuse
    /// archive entries they do not know and ignore unknown manifest fields.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub keybindings: String,
}

pub const MANIFEST_VERSION: u32 = 1;
const DATABASE: &str = "threads.sqlite";
const DIRECTORIES: &[&str] = &["attachments", "captures", "daily"];
/// The canonical memory store (`crate::memory`), added only once it holds
/// something: a restore that predates it refuses entries it does not know,
/// and a host that never used memory keeps its snapshots restorable there.
const MEMORY: &str = "memory";
const MEMORY_JOURNAL: &str = "memory/journal.jsonl";
const CONFIG: &str = "config.toml";
const MANIFEST: &str = "snapshot.json";

/// Where a copy went and how big it is.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    /// The source database file, as it sits on disk.
    pub source_database_bytes: u64,
    /// The vacuumed copy inside the archive.
    pub database_bytes: u64,
    pub threads: usize,
    pub manifest: Manifest,
    /// Worktrees with uncommitted changes; those changes stay where the
    /// snapshot was taken.
    pub dirty_worktrees: Vec<String>,
}

/// Writes everything a River Pilot needs to run the same threads elsewhere to
/// `out` as a zstd-compressed tar: a checkpointed, vacuumed copy of
/// `threads.sqlite`, `attachments/`, `captures/`, `daily/`, the
/// `config.toml` at `config`, and `snapshot.json` (which carries the
/// `keybindings.toml` beside it). Archived events go back into the copied
/// database's `events`. Identity files and the
/// derived archive stay behind; the restored host mints its own.
#[expect(clippy::too_many_arguments)]
pub fn write(
    conn: &Connection,
    root: &Path,
    config: &Path,
    host: &str,
    river_pilot_version: &str,
    home: &str,
    worktrees: Vec<Worktree>,
    move_id: &str,
    out: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<Written> {
    let started = Instant::now();
    let staging = tempfile::Builder::new()
        .prefix("river-pilot-snapshot-")
        .tempdir_in(out.parent().unwrap_or(Path::new(".")))?;
    let database = staging.path().join(DATABASE);
    progress("copying the database");
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .context("checkpointing the store before the snapshot")?;
    let source_database_bytes = fs_err::metadata(root.join(DATABASE))?.len();
    conn.execute(
        "VACUUM INTO ?1",
        [database.to_str().context("snapshot path is not UTF-8")?],
    )
    .context("VACUUM INTO the snapshot database")?;
    let (threads, schema): (i64, i64) = {
        let copy = Connection::open(&database).context("opening the snapshot database")?;
        crate::fork::remove_partial(&copy, host)
            .context("leaving half-copied forks out of the snapshot")?;
        // A restore, also by a build that does not read the archive, finds
        // every event in the database.
        crate::events_archive::rehydrate_copy(&copy)
            .context("putting archived events into the snapshot database")?;
        let threads = copy.query_row("SELECT count(*) FROM threads", [], |row| row.get(0))?;
        (
            threads,
            copy.query_row("PRAGMA user_version", [], |row| row.get(0))?,
        )
    };
    let database_bytes = fs_err::metadata(&database)?.len();
    info!(
        bytes = database_bytes,
        elapsed_ms = started.elapsed().as_millis(),
        "snapshot database copied"
    );
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        host: host.to_owned(),
        taken_at: chrono::Utc::now().to_rfc3339(),
        river_pilot_version: river_pilot_version.to_owned(),
        schema,
        root: root.to_string_lossy().into_owned(),
        home: home.to_owned(),
        worktrees,
        move_id: move_id.to_owned(),
        keybindings: match fs_err::read_to_string(crate::keybindings::file(config)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).context("adding keybindings.toml to the snapshot"),
        },
    };
    progress("compressing");
    let partial = out.with_extension("partial");
    #[cfg(unix)]
    let file = {
        let mut open = fs_err::OpenOptions::new();
        open.write(true).create(true).truncate(true).mode(0o600);
        open.open(&partial)?
    };
    #[cfg(windows)]
    let file = {
        let _ = fs_err::remove_file(&partial);
        let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
            .context("building private DACL for snapshot archive")?;
        security
            .create_new_file(&partial)
            .with_context(|| format!("creating private snapshot {}", partial.display()))?
    };
    let mut encoder = zstd::Encoder::new(file, 3)?;
    {
        let mut tar = tar::Builder::new(&mut encoder);
        tar.append_path_with_name(&database, DATABASE)
            .context("adding the database to the snapshot")?;
        let memory = root.join(MEMORY_JOURNAL).is_file();
        for directory in DIRECTORIES.iter().copied().chain(memory.then_some(MEMORY)) {
            let path = root.join(directory);
            if path.is_dir() {
                progress(&format!("adding {directory}/"));
                tar.append_dir_all(directory, &path)
                    .with_context(|| format!("adding {directory}/ to the snapshot"))?;
            }
        }
        if config.is_file() {
            let mut header = tar::Header::new_gnu();
            let text = fs_err::read(config)?;
            header.set_size(text.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            tar.append_data(&mut header, CONFIG, text.as_slice())
                .context("adding config.toml to the snapshot")?;
        }
        let json = serde_json::to_vec_pretty(&manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(json.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        tar.append_data(&mut header, MANIFEST, json.as_slice())?;
        tar.finish()?;
    }
    encoder.finish()?.sync_all()?;
    fs_err::rename(&partial, out)?;
    let (sha256, bytes) = hash_file(out)?;
    info!(
        path = %out.display(),
        bytes,
        sha256,
        elapsed_ms = started.elapsed().as_millis(),
        "snapshot written"
    );
    Ok(Written {
        path: out.to_path_buf(),
        bytes,
        sha256,
        source_database_bytes,
        database_bytes,
        threads: threads as usize,
        manifest,
        dirty_worktrees: Vec::new(),
    })
}

/// Snapshots the closed store at `root` to `out`, recording the active
/// threads' worktrees for the restore to recreate. The caller holds the
/// store lock, so no River Pilot has it open.
pub fn write_from_root(
    root: &Path,
    config: &Path,
    river_pilot_version: &str,
    home: &str,
    move_id: &str,
    out: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<Written> {
    progress("reading the threads' git worktrees");
    let (worktrees, dirty_worktrees) = crate::migrate::worktrees(root)?;
    // The caller holds the store's lock for the whole snapshot.
    let conn = crate::store::connect(root.join(DATABASE), rusqlite::OpenFlags::default(), None)
        .with_context(|| format!("opening the store in {}", root.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(30))?;
    let host = fs_err::read_to_string(root.join("remote-control-host-id"))
        .map(|id| id.trim().to_owned())
        .unwrap_or_default();
    write(
        &conn,
        root,
        config,
        &host,
        river_pilot_version,
        home,
        worktrees,
        move_id,
        out,
        progress,
    )
    .map(|written| Written {
        dirty_worktrees,
        ..written
    })
}

/// The file's SHA-256 as hex and its size, read in chunks so a
/// multi-gigabyte snapshot is never held in memory.
pub fn hash_file(path: &Path) -> Result<(String, u64)> {
    use sha2::Digest as _;
    let mut file = fs_err::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((hex, size))
}

/// Reads `snapshot.json` out of an archive without unpacking the rest.
pub fn inspect(archive: &Path) -> Result<Manifest> {
    let file = fs_err::File::open(archive)?;
    let decoder = zstd::Decoder::new(file)?;
    let mut tar = tar::Archive::new(decoder);
    for entry in tar.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_os_str() == MANIFEST {
            ensure!(
                entry.header().entry_type() == tar::EntryType::Regular,
                "{} has a non-regular {MANIFEST}",
                archive.display()
            );
            let mut json = String::new();
            entry.read_to_string(&mut json)?;
            return serde_json::from_str(&json).context("decoding snapshot.json");
        }
    }
    bail!(
        "{} is not a River Pilot snapshot: it has no {MANIFEST}",
        archive.display()
    )
}

/// Unpacks `archive` into `root` (the data directory) and writes its
/// `config.toml` to `config`, and its `keybindings.toml` beside it, unless
/// one is already there. Refuses to
/// overwrite an existing database unless `replace`. The caller holds the
/// store lock.
///
/// The archive is unpacked and integrity-checked in `<root>/restoring-*/`
/// first; only a copy that passes is swapped in. The store it replaces is
/// moved to `<root>/replaced-<time>-<pid>/`, unique per attempt, and moved
/// back if the swap fails partway, so the directory never holds a partial
/// store. Attachment paths recorded under the snapshot's data directory are
/// rewritten to live under `root`, working directories under the
/// snapshot's home to `home`, and missing worktrees are recreated from
/// their branches on `origin`. The snapshot config's `defaultWorkspace` is
/// moved to `home` the same way and kept only if that folder exists here;
/// a host config that has none gets it. The `moved-to` marker in `root` is cleared and
/// `moved-id` records the move: the restored store runs here now.
pub fn restore(
    archive: &Path,
    root: &Path,
    config: &Path,
    replace: bool,
    home: &str,
) -> Result<Manifest> {
    let manifest = inspect(archive)?;
    ensure!(
        manifest.version == MANIFEST_VERSION,
        "{} was written by a newer River Pilot (snapshot version {}); update this one first",
        archive.display(),
        manifest.version
    );
    fs_err::create_dir_all(root)?;
    let existing = root.join(DATABASE);
    if existing.exists() && !replace {
        bail!(
            "{} already has a River Pilot database; pass --replace to move it aside and restore over it",
            root.display()
        );
    }
    let staging = tempfile::Builder::new()
        .prefix("restoring-")
        .tempdir_in(root)
        .context("creating the restore staging directory")?;
    let mut restored_config = None;
    {
        let file = fs_err::File::open(archive)?;
        let decoder = zstd::Decoder::new(file)?;
        let mut tar = tar::Archive::new(decoder);
        tar.set_overwrite(true);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let entry_type = entry.header().entry_type();
            let path = entry.path()?.into_owned();
            let name = path.to_string_lossy();
            ensure!(
                matches!(
                    entry_type,
                    tar::EntryType::Regular | tar::EntryType::Directory
                ),
                "{} contains an unsupported entry type ({entry_type:?}) for {name}",
                archive.display()
            );
            if name == MANIFEST {
                ensure!(
                    entry_type == tar::EntryType::Regular,
                    "{} has a non-regular {MANIFEST}",
                    archive.display()
                );
                continue;
            }
            if name == CONFIG {
                ensure!(
                    entry_type == tar::EntryType::Regular,
                    "{} has a non-regular {CONFIG}",
                    archive.display()
                );
                let mut text = Vec::new();
                entry.read_to_end(&mut text)?;
                restored_config = Some(text);
                continue;
            }
            ensure!(
                name == DATABASE
                    || DIRECTORIES
                        .iter()
                        .chain(std::iter::once(&MEMORY))
                        .any(|d| name.starts_with(&format!("{d}/")) || name == *d),
                "{} contains an unexpected entry {name}",
                archive.display()
            );
            if name == DATABASE {
                ensure!(
                    entry_type == tar::EntryType::Regular,
                    "{} has a non-regular {DATABASE}",
                    archive.display()
                );
            }
            entry
                .unpack_in(staging.path())
                .with_context(|| format!("unpacking {name}"))?;
        }
    }
    let staged_database = staging.path().join(DATABASE);
    ensure!(
        staged_database.is_file(),
        "{} has no {DATABASE}",
        archive.display()
    );
    {
        let conn = Connection::open(&staged_database).context("opening the restored database")?;
        let result: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .context("checking the restored database")?;
        ensure!(
            result == "ok",
            "the restored database failed its integrity check: {result}"
        );
        crate::fork::remove_partial(&conn, &manifest.host)
            .context("removing forks the source left half-copied")?;
        if !manifest.root.is_empty() {
            relocate_attachments(&conn, Path::new(&manifest.root), root)
                .context("rewriting attachment paths for this data directory")?;
        }
        if !manifest.host.is_empty() {
            let replicas = crate::store::rows(
                &conn,
                "SELECT json_quote(id) FROM threads WHERE coalesce(json_extract(body,'$.host'),'') NOT IN ('', ?1)",
                [&manifest.host],
            )?;
            for id in replicas.iter().filter_map(|id| id.as_str()) {
                crate::records::delete_thread_rows(&conn, id).with_context(|| {
                    format!("dropping replica {id} the source held of another host")
                })?;
            }
        }
        conn.execute("UPDATE threads SET body=json_set(body,'$.host','')", [])
            .context("clearing the source's ownership of the restored threads")?;
        let worktrees = relocate_home(&conn, &manifest.home, home, &manifest.worktrees)
            .context("rewriting working directories for this home")?;
        if staging.path().join(MEMORY_JOURNAL).is_file() {
            let memory =
                crate::memory::Memory::open(staging.path(), crate::memory::ceiling_bytes([]))
                    .context("opening the restored memory store")?;
            let moved = memory
                .relocate_repositories(&manifest.home, home)
                .context("rewriting memory scopes for this home")?;
            if moved > 0 {
                info!(moved, "rewrote repository memory scopes");
            }
        }
        let failed = crate::migrate::recreate_worktrees(&worktrees);
        // Recreate intents are staged beside the database and swapped in
        // with it, so a failed swap leaves the live store's own intents.
        reconcile_restored_threads(&conn, staging.path(), &worktrees, &failed)
            .context("checking restored workspaces exist here")?;
        crate::log::forget(&conn).context("forgetting the source's change log")?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    }

    let aside = root.join(format!(
        "replaced-{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
        std::process::id()
    ));
    let (restored_config, carried) = match restored_config {
        Some(text) => {
            let (text, carried) = carry_default_workspace(text, &manifest.home, home)
                .context("carrying the snapshot's defaultWorkspace to this host")?;
            (Some(text), carried)
        }
        None => (None, None),
    };
    let write_config = restored_config.filter(|_| !config.exists());
    let keybindings = crate::keybindings::file(config);
    let write_keybindings = (!manifest.keybindings.is_empty() && !keybindings.exists())
        .then_some(&manifest.keybindings);
    if (write_config.is_some() || write_keybindings.is_some())
        && let Some(parent) = config.parent()
    {
        fs_err::create_dir_all(parent).context("creating the config directory")?;
    }
    let staged_intents: Vec<String> = fs_err::read_dir(staging.path())?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("worktree-") && name.ends_with(".json"))
        .collect();
    let markers: Vec<(PathBuf, Option<Vec<u8>>)> =
        [crate::migrate::MOVED_TO, crate::migrate::MOVED_ID]
            .iter()
            .map(|name| root.join(name))
            .chain(staged_intents.iter().map(|name| root.join(name)))
            .map(|path| {
                let previous = fs_err::read(&path).ok();
                (path, previous)
            })
            .collect();
    let swap = || -> Result<()> {
        let mut moved_aside = Vec::new();
        let mut swapped_in = Vec::new();
        let mut wrote_config = false;
        let mut wrote_keybindings = false;
        let result = (|| -> Result<()> {
            if existing.exists() {
                fs_err::create_dir_all(&aside)?;
                for name in [
                    DATABASE,
                    "threads.sqlite-wal",
                    "threads.sqlite-shm",
                    crate::store::BOOT_STATE_FILE,
                ] {
                    let path = root.join(name);
                    if path.exists() {
                        fs_err::rename(&path, aside.join(name))?;
                        moved_aside.push((path, aside.join(name)));
                    }
                }
                for directory in DIRECTORIES.iter().chain(std::iter::once(&MEMORY)) {
                    let path = root.join(directory);
                    if path.exists() {
                        fs_err::rename(&path, aside.join(directory))?;
                        moved_aside.push((path, aside.join(directory)));
                    }
                }
            }
            for name in std::iter::once(DATABASE)
                .chain(DIRECTORIES.iter().copied())
                .chain(std::iter::once(MEMORY))
            {
                let from = staging.path().join(name);
                if from.exists() {
                    let to = root.join(name);
                    fs_err::rename(&from, &to)?;
                    swapped_in.push(to);
                }
            }
            for name in &staged_intents {
                fs_err::rename(staging.path().join(name), root.join(name))?;
            }
            #[cfg(unix)]
            fs_err::set_permissions(root.join(DATABASE), std::fs::Permissions::from_mode(0o600))?;
            #[cfg(windows)]
            {
                let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                    .context("building private DACL for restored database")?;
                security.apply_to_path(&root.join(DATABASE))?;
            }
            if let Some(text) = &write_config {
                #[cfg(unix)]
                let mut file = {
                    let mut open = fs_err::OpenOptions::new();
                    open.write(true).create_new(true).mode(0o600);
                    open.open(config)?
                };
                #[cfg(windows)]
                let mut file = {
                    let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                        .context("building private DACL for restored config")?;
                    security.create_new_file(config)?
                };
                wrote_config = true;
                file.write_all(text)?;
                file.sync_all()?;
            }
            if let Some(text) = write_keybindings {
                #[cfg(unix)]
                let mut file = {
                    let mut open = fs_err::OpenOptions::new();
                    open.write(true).create_new(true).mode(0o600);
                    open.open(&keybindings)?
                };
                #[cfg(windows)]
                let mut file = {
                    let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                        .context("building private DACL for restored keybindings")?;
                    security.create_new_file(&keybindings)?
                };
                wrote_keybindings = true;
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
            }
            crate::migrate::clear_moved(root)?;
            if manifest.move_id.is_empty() {
                let _ = fs_err::remove_file(root.join(crate::migrate::MOVED_ID));
            } else {
                crate::migrate::mark_moved_id(root, &manifest.move_id)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            if wrote_config {
                let _ = fs_err::remove_file(config);
            }
            if wrote_keybindings {
                let _ = fs_err::remove_file(&keybindings);
            }
            for (path, previous) in &markers {
                let _ = match previous {
                    Some(bytes) => fs_err::write(path, bytes),
                    None => fs_err::remove_file(path).or_else(|error| {
                        if error.kind() == std::io::ErrorKind::NotFound {
                            Ok(())
                        } else {
                            Err(error)
                        }
                    }),
                };
            }
            for path in swapped_in.drain(..) {
                let _ = if path.is_dir() {
                    fs_err::remove_dir_all(&path)
                } else {
                    fs_err::remove_file(&path)
                };
            }
            for (original, parked) in moved_aside.drain(..).rev() {
                if let Err(undo) = fs_err::rename(&parked, &original) {
                    return Err(error.context(format!(
                        "and putting {} back failed: {undo:#}",
                        original.display()
                    )));
                }
            }
            return Err(error
                .context("swapping the restored store in; the previous store is back in place"));
        }
        Ok(())
    };
    swap()?;
    if aside.exists() {
        info!(aside = %aside.display(), "moved the existing store aside");
    }
    if write_config.is_none() && config.exists() {
        info!(path = %config.display(), "keeping the host's config.toml");
        if let Some(workspace) = carried
            && let Err(error) = fill_default_workspace(config, &workspace)
        {
            warn!(path = %config.display(), workspace, "could not carry defaultWorkspace: {error:#}");
        }
    }
    info!(root = %root.display(), host = %manifest.host, "snapshot restored");
    Ok(manifest)
}

/// Moves the snapshot config's `defaultWorkspace` from the snapshot's home
/// (`from`) to `to` and returns the rewritten config with the workspace
/// carried. A workspace that does not exist here is dropped, since a config
/// naming a missing folder does not load.
fn carry_default_workspace(
    text: Vec<u8>,
    from: &str,
    to: &str,
) -> Result<(Vec<u8>, Option<String>)> {
    let mut file = crate::config::parse_toml(std::str::from_utf8(&text)?, Path::new(CONFIG))?;
    let Some(table) = file.as_table_mut() else {
        return Ok((text, None));
    };
    let Some(original) = table
        .get("defaultWorkspace")
        .and_then(|value| value.as_str())
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
    else {
        return Ok((text, None));
    };
    let moved = relocate(&original, from, to);
    let carried = match crate::config::workspace_directory(&moved) {
        Ok(path) => {
            let path = path.to_string_lossy().into_owned();
            table.insert(
                "defaultWorkspace".to_owned(),
                toml::Value::String(path.clone()),
            );
            Some(path)
        }
        Err(error) => {
            warn!(original, moved, "leaving defaultWorkspace empty: {error:#}");
            table.remove("defaultWorkspace");
            None
        }
    };
    Ok((toml::to_string_pretty(&file)?.into_bytes(), carried))
}

/// Sets `defaultWorkspace` in the host's own config when it has none.
fn fill_default_workspace(config: &Path, workspace: &str) -> Result<()> {
    if !crate::config::load(config)?.default_workspace.is_empty() {
        return Ok(());
    }
    crate::config::patch_file(config, serde_json::json!({ "defaultWorkspace": workspace }))?;
    info!(path = %config.display(), workspace, "carried defaultWorkspace into the host's config");
    Ok(())
}

fn path_uses_backslash(path: &str) -> bool {
    path.contains('\\') || crate::legacy::is_windows_local_path(path)
}

/// `path` with the `from` directory prefix replaced by `to`, handling both `/`
/// and `\` separators (and converting suffix separators to match `to` when
/// either side is a Windows path, while preserving literal backslashes on
/// Unix-to-Unix relocations).
pub(crate) fn relocate(path: &str, from: &str, to: &str) -> String {
    let from_clean = from.trim_end_matches(['/', '\\']);
    let to_clean = to.trim_end_matches(['/', '\\']);
    if from_clean.is_empty() || to_clean.is_empty() {
        return path.to_owned();
    }
    let from_is_win = path_uses_backslash(from);
    let to_sep = if path_uses_backslash(to) { '\\' } else { '/' };
    if !from_is_win && to_sep == '/' {
        // Pure Unix-to-Unix relocation: match at '/' boundaries and preserve
        // literal backslashes in filenames/arguments verbatim.
        return match path.strip_prefix(from_clean) {
            Some("") => to_clean.to_owned(),
            Some(rest) if rest.starts_with('/') => format!("{to_clean}{rest}"),
            _ => path.to_owned(),
        };
    }
    let to_norm = if to_sep == '\\' {
        to_clean.replace('/', "\\")
    } else {
        to_clean.replace('\\', "/")
    };

    let from_norm = from_clean.replace('\\', "/");
    let path_norm = path.replace('\\', "/");
    let matches_prefix = if from_is_win {
        path_norm.len() >= from_norm.len()
            && path_norm.is_char_boundary(from_norm.len())
            && path_norm[..from_norm.len()].eq_ignore_ascii_case(&from_norm)
    } else {
        path_norm.starts_with(&from_norm)
    };
    if !matches_prefix {
        return path.to_owned();
    }
    let tail = &path_norm[from_norm.len()..];
    if tail.is_empty() {
        return to_norm;
    }
    let Some(rest) = tail.strip_prefix('/') else {
        return path.to_owned();
    };
    let rest_converted = if to_sep == '\\' {
        rest.replace('/', "\\")
    } else {
        rest.to_owned()
    };
    format!("{to_norm}{to_sep}{rest_converted}")
}

/// Rewrites thread and workspace paths under `from` (the snapshot's home)
/// to `to` (this host's home) and returns the worktrees with their paths
/// rewritten the same way.
fn relocate_home(
    conn: &Connection,
    from: &str,
    to: &str,
    worktrees: &[Worktree],
) -> Result<Vec<Worktree>> {
    let from_clean = from.trim_end_matches(['/', '\\']);
    let to_clean = to.trim_end_matches(['/', '\\']);
    if from_clean.is_empty() || to_clean.is_empty() || from_clean == to_clean {
        return Ok(worktrees.to_vec());
    }
    let mut rewritten = 0usize;
    {
        let mut stmt = conn.prepare("SELECT rowid, json_extract(body, '$.cwd') FROM threads")?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (rowid, cwd) in rows {
            if let Some(cwd) = cwd {
                let updated = relocate(&cwd, from_clean, to_clean);
                if updated != cwd {
                    rewritten += conn.execute(
                        "UPDATE threads SET body = json_set(body, '$.cwd', ?1) WHERE rowid = ?2",
                        rusqlite::params![updated, rowid],
                    )?;
                }
            }
        }
    }
    for field in ["$.cwd", "$.repository"] {
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, json_extract(body, '{field}') FROM workspaces"
        ))?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (rowid, value) in rows {
            if let Some(value) = value {
                let updated = relocate(&value, from_clean, to_clean);
                if updated != value {
                    rewritten += conn.execute(
                        &format!(
                            "UPDATE workspaces SET body = json_set(body, '{field}', ?1) WHERE rowid = ?2"
                        ),
                        rusqlite::params![updated, rowid],
                    )?;
                }
            }
        }
    }
    if rewritten > 0 {
        info!(rewritten, from, to, "rewrote working directories");
    }
    Ok(worktrees
        .iter()
        .map(|worktree| Worktree {
            cwd: relocate(&worktree.cwd, from_clean, to_clean),
            repository: relocate(&worktree.repository, from_clean, to_clean),
            branch: worktree.branch.clone(),
        })
        .collect())
}

/// A thread whose working directory is not here, or whose worktree could
/// not be created or fast-forwarded to the moved branch (`failed`), is
/// parked as a failed workspace setup, which sending, the scheduler, and
/// persistent-thread resume already refuse until the user rebinds it. A workspace setup that was
/// still preparing when the snapshot was taken has no `worktree-<id>`
/// intent here to resume from, so it becomes failed too; retry and rebind
/// both work from that state.
fn reconcile_restored_threads(
    conn: &Connection,
    root: &Path,
    worktrees: &[Worktree],
    failed: &[(String, String)],
) -> Result<()> {
    let mut query = conn.prepare(
        "SELECT id, json_extract(body,'$.cwd'), json_extract(body,'$.setup.state') FROM threads WHERE json_extract(body,'$.placement') != 'retired'",
    )?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut parked = 0usize;
    for (id, cwd, setup) in rows {
        let worktree = worktrees.iter().find(|worktree| worktree.cwd == cwd);
        let failure = failed.iter().find(|(path, _)| *path == cwd);
        let (detail, reason) = if setup.as_deref() == Some("preparing") {
            ("workspace setup was still running when this store was moved; retry it, or change the thread's workspace to a folder here".to_owned(), None)
        } else if let Some((_, reason)) = failure {
            let branch_deleted = reason.contains("is not on origin");
            (
                if branch_deleted {
                    format!(
                        "{} is gone from origin (its pull request merged and the branch was deleted); recreate the worktree off the default branch or choose a folder",
                        worktree.map_or("the thread's branch", |worktree| worktree.branch.as_str())
                    )
                } else {
                    format!(
                        "{cwd} could not be brought to the moved branch: {reason}. Fix the checkout or change the thread's workspace before continuing it"
                    )
                },
                branch_deleted.then_some("branch_deleted"),
            )
        } else if !cwd.is_empty() && !Path::new(&cwd).is_dir() {
            (
                format!(
                    "{cwd} is not on this machine; change the thread's workspace to a folder here before continuing it"
                ),
                None,
            )
        } else {
            continue;
        };
        // Written as SQL, not through `Setup`: scrubbed here as `Setup`
        // serializes its detail (`crate::credentials`).
        conn.execute(
            "UPDATE threads SET body = json_set(body, '$.setup', json_object('state','failed','detail',?2), '$.status', 'idle', '$.activeTurn', json('false')) WHERE id = ?1",
            rusqlite::params![id, crate::credentials::scrub(&detail)],
        )?;
        if let Some(reason) = reason {
            conn.execute(
                "UPDATE threads SET body = json_set(body, '$.setup.reason', ?2) WHERE id = ?1",
                rusqlite::params![id, reason],
            )?;
        }
        // A durable intent so Retry has something to retry: recreate the
        // worktree from its branch, which succeeds once the branch is
        // pushed or the repository cloned.
        if let Some(worktree) = worktree {
            let intent = serde_json::json!({
                "operation": "recreate",
                "requestId": uuid::Uuid::new_v4().to_string(),
                "cwd": worktree.cwd,
                "repository": worktree.repository,
                "branch": worktree.branch,
            });
            crate::records::atomic_write(
                &root.join(format!("worktree-{id}.json")),
                &serde_json::to_string_pretty(&intent)?,
            )
            .with_context(|| format!("writing the recreate intent for {id}"))?;
        }
        parked += 1;
    }
    if parked > 0 {
        info!(
            parked,
            "restored threads parked until their workspaces are rebound here"
        );
    }
    Ok(())
}

/// Where the Mac app kept its data before every machine ran a daemon.
pub fn legacy_mac_directory(home: &Path) -> PathBuf {
    home.join("Library/Application Support")
        .join(crate::flavor::current().installer.bundle_id)
}

/// The marker a moved legacy directory keeps, naming where its data went.
pub const LEGACY_MOVED_MARKER: &str = "moved-to-river-pilot-daemon.txt";

/// The done marker's text for a copy, put in place before its database so a
/// copy that stopped after the database was renamed is still recorded.
const LEGACY_COPIED_FROM: &str = "mac-copied-from";

/// Where a copy is built in the daemon's directory before it is put in
/// place. A copy that stopped part way is resumed from it on the next
/// start when the old store is unchanged (`LEGACY_STAGING_OF` names what
/// it was copying), and thrown away otherwise.
const LEGACY_STAGING: &str = ".mac-copy";

/// A fingerprint of the old store a staging directory is a copy of
/// (`legacy_fingerprint`), written first, so a later start resumes the copy
/// only for a source that has not changed since.
const LEGACY_STAGING_OF: &str = ".copy-of";

/// Where a file is written and synced before it takes its final name in
/// the staging: its own directory, so nothing in the copied trees is ever
/// a temporary and nothing there is ever cleaned up by name. Removed with
/// the staging; a stopped copy's leftovers are removed on the next start.
const LEGACY_STAGING_TEMP: &str = ".partial";

/// The copy's progress, kept in the legacy directory beside `store.lock`
/// while the copy runs so a window that cannot reach the daemon yet can say
/// what it is waiting for.
pub const LEGACY_MIGRATION: &str = "store.migration.json";

/// The record a legacy directory keeps once any of its trees was set aside
/// (`retire_legacy_store`): the directory they went to.
pub const LEGACY_RETIRED: &str = "store-retired.txt";

/// The store entries that are trees of files, which a saved document, a
/// report, or a command may still name by their old path. One the daemon's
/// copy holds byte for byte can be set aside, with a link to the copy in
/// its place, so every such path still opens the same bytes.
const LEGACY_TREES: [&str; 5] = ["archive", "attachments", "captures", "daily", "exports"];

/// The database and its sidecars, which are copied and set aside together.
const DATABASE_FILES: [&str; 3] = ["threads.sqlite", "threads.sqlite-wal", "threads.sqlite-shm"];

/// Whether `name`, in a legacy Mac directory, belongs to the store and so
/// is copied to the daemon. The window's own files (`compose`,
/// `webview-id`, web storage) are not.
fn store_entry(name: &str) -> bool {
    DATABASE_FILES.contains(&name)
        || matches!(
            name,
            "archive"
                | "attachments"
                | "captures"
                | "daily"
                | "exports"
                | "remote-control-host-id"
                | "chatgpt-session.json"
                | "sign-ins"
        )
        || (name.starts_with("worktree-") && name.ends_with(".json"))
}

/// What `adopt_legacy_store` found.
#[derive(Debug, PartialEq, Eq)]
pub enum LegacyStore {
    /// No legacy store, an empty one, or one already copied.
    Untouched,
    /// The legacy store was copied into the daemon's directory.
    Moved,
    /// The user must act; the text says what to do.
    Notice(String),
}

/// Copies the store an older Mac app kept in `old` into the daemon's
/// `root` once, when `root` holds no conversations yet: the database with
/// its sidecars, the archive, attachments, captures, daily files, exports,
/// identity, and sign-in. Stored attachment and capture paths in the copy
/// are rewritten to `root`. `old` keeps every file, so the window's cached
/// drafts still find their attachments; on APFS the copy is a clone.
/// Anything in `root` the copy would replace, the whole database set
/// included, is set aside in `root/before-mac-move-<time>/`. The copy is
/// built and its paths rewritten in `root/.mac-copy/`, then renamed into
/// place with the database last, so a copy that stopped part way leaves
/// `root` without a database and is redone on the next start. An old store
/// moved to another host (`migrate::MOVED_TO`) is never copied. A marker in `old` records what it held when
/// copied, so a later start does nothing; if it changed since, or both
/// directories hold conversations, it copies nothing and returns a notice.
///
/// Whenever the daemon goes on to serve a copy of `old` — made now or
/// earlier — the returned [`crate::store::Exclusive`] on `old` is the fence that keeps a
/// build from before the daemon from opening the original rows and running
/// the same work twice: the caller holds it for as long as it serves the
/// store. If `old` was copied but its lock cannot be taken, that is an
/// error, not a notice:
/// the copy must not start beside a live owner of the original.
pub fn adopt_legacy_store(
    root: &Path,
    old: &Path,
) -> Result<(LegacyStore, Option<crate::store::Exclusive>)> {
    if !old.join(DATABASE).exists() {
        // The copied store's database was removed. The daemon still serves
        // its copy, so it still fences the directory: put back, the
        // original must not open in a build from before the daemon. Drafts
        // still name attachments there.
        if copied_identity(old, root).is_none() || !root.join(DATABASE).exists() {
            return Ok((LegacyStore::Untouched, None));
        }
        let fence = crate::store::Exclusive::acquire(old, "river-pilot-daemon").with_context(|| {
            format!(
                "the conversations once in {} were copied into {}, but that directory is open elsewhere; quit the older River Pilot before river-pilot-daemon starts",
                old.display(),
                root.display()
            )
        })?;
        clear_finished_progress(old)?;
        remember_legacy_attachments(old, root);
        return Ok((LegacyStore::Untouched, Some(fence)));
    }
    if store_threads(old)? == 0 {
        return Ok((LegacyStore::Untouched, None));
    }
    if let Some(moved) = crate::migrate::moved_to(old)? {
        info!(from = %old.display(), host = %moved.host, "not copying the Mac app's old store: it was moved to another host");
        return Ok((LegacyStore::Untouched, None));
    }
    let copied_from = root.join(LEGACY_COPIED_FROM);
    let copied_before = root.join(DATABASE).exists()
        && (copied_from.exists() || old.join(LEGACY_MOVED_MARKER).exists());
    if copied_before {
        // The daemon will serve a copy of `old`; own `old` first, then finish
        // or repair the records under that ownership.
        let fence = crate::store::Exclusive::acquire(old, "river-pilot-daemon").with_context(|| {
            format!(
                "the conversations in {} were copied into {}, but the original is open elsewhere; quit the older River Pilot before river-pilot-daemon starts",
                old.display(),
                root.display()
            )
        })?;
        clear_finished_progress(old)?;
        if let Ok(record) = fs_err::read_to_string(&copied_from) {
            crate::records::atomic_write(&old.join(LEGACY_MOVED_MARKER), &record)?;
            fs_err::remove_file(&copied_from)?;
            info!(from = %old.display(), to = %root.display(), "finished recording a copy of the Mac app's old store that stopped after its database was in place");
        }
        if let Ok(marker) = fs_err::read_to_string(old.join(LEGACY_MOVED_MARKER)) {
            remember_legacy_attachments(old, root);
            if marker.lines().nth(1) == Some(legacy_identity(old)?.as_str()) {
                return Ok((LegacyStore::Untouched, Some(fence)));
            }
        }
        // The original changed after it was copied. The daemon still serves
        // the copy, which holds the same accepted work, so the original
        // stays fenced; the user hears that the two have diverged.
        let current = store_threads(root)?;
        let older = store_threads(old)?;
        return Ok((
            LegacyStore::Notice(format!(
                "River Pilot found conversations in two places and is using the {current} in {new}. The {older} in {old} were left untouched.",
                new = root.display(),
                old = old.display(),
            )),
            Some(fence),
        ));
    } else if let Ok(marker) = fs_err::read_to_string(old.join(LEGACY_MOVED_MARKER)) {
        remember_legacy_attachments(old, root);
        if marker.lines().nth(1) == Some(legacy_identity(old)?.as_str()) {
            return Ok((LegacyStore::Untouched, None));
        }
    }
    let current = store_threads(root)?;
    if current > 0 {
        let older = store_threads(old)?;
        return Ok((
            LegacyStore::Notice(format!(
                "River Pilot found conversations in two places and is using the {current} in {new}. The {older} in {old} were left untouched.",
                new = root.display(),
                old = old.display(),
            )),
            None,
        ));
    }
    let lock = match crate::store::Exclusive::acquire(old, "river-pilot-daemon") {
        Ok(lock) => lock,
        Err(error) => {
            return Ok((
                LegacyStore::Notice(format!(
                    "River Pilot could not copy the conversations in {} into {}: {error:#}. Quit any older River Pilot still running; the copy is retried when river-pilot-daemon next starts.",
                    old.display(),
                    root.display(),
                )),
                None,
            ));
        }
    };
    fs_err::create_dir_all(root)?;
    // Progress exists from the moment the lock is held, so nothing that
    // probes for a live copy mistakes the preparation for an idle lock.
    let mut progress = Migration::start(old, &lock, root);
    let mut names = Vec::new();
    for entry in fs_err::read_dir(old)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if store_entry(&name) {
            names.push(name);
        }
    }
    names.sort();
    let identity = legacy_identity(old)?;
    let staging = root.join(LEGACY_STAGING);
    let fingerprint = legacy_fingerprint(old, &names, &identity)?;
    let resuming = staging.exists()
        && fs_err::read_to_string(staging.join(LEGACY_STAGING_OF))
            .ok()
            .as_deref()
            == Some(fingerprint.as_str());
    if staging.exists() && !resuming {
        fs_err::remove_dir_all(&staging)?;
    }
    fs_err::create_dir_all(&staging)?;
    if resuming {
        info!(staging = %staging.display(), "resuming a copy of the Mac app's old store that stopped part way");
    } else {
        crate::records::atomic_write(&staging.join(LEGACY_STAGING_OF), &fingerprint)?;
    }
    // A stopped copy's temporaries are worthless; start with none.
    let temporaries = staging.join(LEGACY_STAGING_TEMP);
    if temporaries.exists() {
        fs_err::remove_dir_all(&temporaries)?;
    }
    fs_err::create_dir_all(&temporaries)?;
    // The database set is copied last and whole: a stopped copy may have
    // left it half written, and it is small next to the trees.
    for name in DATABASE_FILES {
        let at = staging.join(name);
        if at.exists() {
            fs_err::remove_file(&at)?;
        }
    }
    progress.phase("counting");
    for name in &names {
        progress.count(&old.join(name))?;
    }
    progress.phase("copying");
    wait_for_test_gate()?;
    for name in &names {
        copy_tree(&old.join(name), &staging.join(name), &mut progress).with_context(|| {
            format!(
                "copying {} into {}",
                old.join(name).display(),
                staging.display()
            )
        })?;
    }
    progress.phase("saving");
    flush_drive(&staging)?;
    let conn = Connection::open(staging.join(DATABASE)).context("opening the copied store")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    relocate_attachments(&conn, old, root)
        .context("rewriting attachment paths for the copied store")?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(conn);
    let record = format!("{}\n{}\n", root.display(), identity);
    crate::records::atomic_write(&staging.join(LEGACY_COPIED_FROM), &record)?;
    fs_err::remove_file(staging.join(LEGACY_STAGING_OF))?;
    fs_err::remove_dir_all(staging.join(LEGACY_STAGING_TEMP))?;
    let aside = root.join(format!(
        "before-mac-move-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    ));
    let mut staged: Vec<String> = fs_err::read_dir(&staging)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    staged.sort_by_key(|name| (name == DATABASE, DATABASE_FILES.contains(&name.as_str())));
    for name in DATABASE_FILES
        .iter()
        .copied()
        .chain(staged.iter().map(String::as_str))
    {
        let at = root.join(name);
        if fs_err::symlink_metadata(&at).is_ok() {
            fs_err::create_dir_all(&aside)?;
            fs_err::rename(&at, aside.join(name))?;
        }
    }
    for name in &staged {
        fs_err::rename(staging.join(name), root.join(name))?;
    }
    fs_err::remove_dir_all(&staging)?;
    crate::records::atomic_write(&old.join(LEGACY_MOVED_MARKER), &record)?;
    fs_err::remove_file(&copied_from)?;
    remember_legacy_attachments(old, root);
    drop(progress);
    info!(from = %old.display(), to = %root.display(), "copied the Mac app's store from before the daemon into the daemon's data directory");
    Ok((LegacyStore::Moved, Some(lock)))
}

/// Removes the progress record a copy that crashed may have left in `old`.
/// Beside a held lock it would read as a copy still running, and the window
/// and the installer would wait on it. Called once the copy is known to be
/// complete and `old` is locked.
fn clear_finished_progress(old: &Path) -> Result<()> {
    match fs_err::remove_file(old.join(LEGACY_MIGRATION)) {
        Ok(()) => {
            info!(from = %old.display(), "cleared the progress record of a copy that had finished");
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// What the old store held when it was copied into `root`, from the marker
/// the copy left in `old`; `None` when no copy into `root` is recorded.
fn copied_identity(old: &Path, root: &Path) -> Option<String> {
    let marker = fs_err::read_to_string(old.join(LEGACY_MOVED_MARKER)).ok()?;
    let mut lines = marker.lines();
    (lines.next()? == root.to_string_lossy()).then(|| lines.next().unwrap_or_default().to_owned())
}

/// A new directory beside `old`, on its volume, for `retire_legacy_store`
/// to set trees aside in.
pub fn legacy_aside(old: &Path) -> PathBuf {
    let mut aside = old.as_os_str().to_owned();
    aside.push(format!(
        "-retired-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    ));
    aside.into()
}

/// What `retire_legacy_store` found and did.
#[derive(Debug, Serialize)]
pub struct Retired {
    /// Where the trees set aside are; nothing reads them there.
    pub aside: PathBuf,
    /// The trees in `aside` whose trade was confirmed. Each was compared
    /// byte for byte with the daemon's copy before it went there, and its
    /// old path opens the copy.
    pub retired: Vec<String>,
    /// Those of them the copy held byte for byte when this run compared
    /// them, with neither changing meanwhile; for a tree this run set
    /// aside, from before the comparison until after the trade. A tree in
    /// `retired` and not here is not verified as redundant: it or its copy
    /// was written since, through its old path or by the daemon, or changed
    /// while compared.
    pub verified: Vec<String>,
    /// The trees left at their old paths, each with why.
    pub kept: std::collections::BTreeMap<String, String>,
    /// The trees in `aside` this cannot settle, each with what it found: a
    /// run was killed between a trade and its confirmation and the tree and
    /// its copy differ, or the old path holds something else now.
    pub unsettled: std::collections::BTreeMap<String, String>,
}

/// One retirement at a time. Each needs the caller's lock on the old
/// directory (`fence`), which one process holds, so every run on a
/// directory is in that process and waits here for the one before it.
static LEGACY_OPERATIONS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// What the record in `old` says: where its trees were set aside, and which
/// trees went there and were confirmed (`retired <tree>` lines).
fn recorded(old: &Path) -> Option<(PathBuf, Vec<String>)> {
    let record = fs_err::read_to_string(old.join(LEGACY_RETIRED)).ok()?;
    let mut lines = record.lines();
    let aside = PathBuf::from(lines.next()?);
    let confirmed = lines
        .filter_map(|line| line.strip_prefix("retired "))
        .map(str::to_owned)
        .collect();
    Some((aside, confirmed))
}

fn record(old: &Path, aside: &Path, confirmed: &[String]) -> Result<()> {
    let trees: String = confirmed
        .iter()
        .map(|name| format!("retired {name}\n"))
        .collect();
    crate::records::atomic_write(
        &old.join(LEGACY_RETIRED),
        &format!("{}\n{trees}", aside.display()),
    )
}

/// `path` with its links followed, as far as it exists: the nearest
/// ancestor that does is resolved, and the rest is kept as written.
fn resolved(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = fs_err::canonicalize(at) {
            return missing
                .iter()
                .rev()
                .fold(real, |path, name| path.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                at = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// Whether following `path` from the root, link by link, passes through the
/// directory entry at `entry` itself: the same entry by device and inode,
/// however the path spells it. A path that does not exist yet is followed
/// as far as it does. Too many links to follow counts as through.
fn leads_through(path: &Path, entry: &Path) -> bool {
    #[cfg(unix)]
    let entry_id = {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(meta) = fs_err::symlink_metadata(entry) else {
            return false;
        };
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let entry_id = {
        let Some(id) = crate::config::windows_file_id(entry, false) else {
            return false;
        };
        id
    };
    let Ok(path) = std::path::absolute(path) else {
        return true;
    };
    let mut pending: std::collections::VecDeque<_> = path
        .components()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    let mut at = PathBuf::new();
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        match Path::new(&part).components().next() {
            Some(std::path::Component::ParentDir) => {
                at.pop();
                continue;
            }
            Some(std::path::Component::CurDir) | None => continue,
            Some(_) => at.push(&part),
        }
        let Ok(meta) = fs_err::symlink_metadata(&at) else {
            continue;
        };
        #[cfg(unix)]
        let at_id = {
            use std::os::unix::fs::MetadataExt as _;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(windows)]
        let at_id = crate::config::windows_file_id(&at, false);
        if at_id == Some(entry_id) {
            return true;
        }
        if meta.is_symlink() {
            links += 1;
            let Ok(target) = fs_err::read_link(&at) else {
                return true;
            };
            if links > 64 {
                return true;
            }
            at.pop();
            for part in target.components().rev() {
                pending.push_front(part.as_os_str().to_owned());
            }
            if target.is_absolute() {
                at = PathBuf::new();
            }
        }
    }
    false
}

/// Whether `at` is the link retirement puts in a tree's place.
fn links_to(at: &Path, copy: &Path) -> bool {
    fs_err::read_link(at).is_ok_and(|target| target == copy)
}

/// Whether `at` is a directory itself, not a link to one.
fn is_tree(at: &Path) -> bool {
    fs_err::symlink_metadata(at).is_ok_and(|meta| meta.is_dir())
}

/// Whether the copy at `copy` holds every byte at `original`: each path
/// there is a directory or a file in both, and a file has the same bytes.
/// The copy may hold more paths. A file whose copy was rewritten,
/// shortened, or removed is not held, however new the copy is. Nor is a
/// tree with a link in it: a link that leads out of its tree leads
/// somewhere else from the copy's place.
fn held_by(original: &Path, copy: &Path) -> Result<bool> {
    let ours = fs_err::symlink_metadata(original)?;
    let Ok(theirs) = fs_err::symlink_metadata(copy) else {
        return Ok(false);
    };
    let (kind, their_kind) = (ours.file_type(), theirs.file_type());
    if kind.is_dir() && their_kind.is_dir() {
        for entry in fs_err::read_dir(original)? {
            let name = entry?.file_name();
            if !held_by(&original.join(&name), &copy.join(&name))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if !kind.is_file() || !their_kind.is_file() || ours.len() != theirs.len() {
        return Ok(false);
    }
    let (mut ours, mut theirs) = (fs_err::File::open(original)?, fs_err::File::open(copy)?);
    let (mut a, mut b) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let read = ours.read(&mut a)?;
        if read == 0 {
            // The copy ends here too, unless it grew while it was read.
            return Ok(theirs.read(&mut b)? == 0);
        }
        if theirs.read_exact(&mut b[..read]).is_err() || a[..read] != b[..read] {
            return Ok(false);
        }
    }
}

/// Whether the copy held every byte of `original` over a comparison during
/// which neither changed: a comparison of files being replaced under it
/// speaks for no moment.
fn held_throughout(original: &Path, copy: &Path) -> Result<bool> {
    let before = tree_state(original, copy)?;
    Ok(held_by(original, copy)? && tree_state(original, copy)? == before)
}

/// The state of a tree and of its copy's side of it, to tell whether either
/// changed between two moments: every path under `original` with its kind,
/// size, times, file number, and link target, and the same for that path in
/// `copy`. A file replaced in between is another file, as every document
/// save and archive write here is; one rewritten in place has new times,
/// unless that happened within the file system's clock tick and kept its
/// size: that is not seen. It is not a comparison of contents (`held_by`
/// is).
pub(crate) fn tree_state(original: &Path, copy: &Path) -> Result<String> {
    use sha2::Digest as _;
    fn entry(hasher: &mut sha2::Sha256, at: &Path) -> Result<bool> {
        let Ok(meta) = fs_err::symlink_metadata(at) else {
            hasher.update(b"-");
            return Ok(false);
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = fs_err::read_link(at)?;
            hasher.update(b"l");
            hasher.update((target.as_os_str().len() as u64).to_le_bytes());
            hasher.update(target.as_os_str().as_encoded_bytes());
        } else if kind.is_dir() {
            hasher.update(b"d");
        } else {
            let modified = meta
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map(|age| age.as_nanos())
                .unwrap_or(0);
            hasher.update(b"f");
            hasher.update(meta.len().to_le_bytes());
            hasher.update(modified.to_le_bytes());
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                hasher.update(meta.ino().to_le_bytes());
                hasher.update(meta.ctime().to_le_bytes());
                hasher.update(meta.ctime_nsec().to_le_bytes());
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                hasher.update(meta.creation_time().to_le_bytes());
                hasher.update(meta.last_write_time().to_le_bytes());
            }
        }
        Ok(kind.is_dir())
    }
    fn walk(
        hasher: &mut sha2::Sha256,
        original: &Path,
        copy: &Path,
        relative: &Path,
    ) -> Result<()> {
        hasher.update((relative.as_os_str().len() as u64).to_le_bytes());
        hasher.update(relative.as_os_str().as_encoded_bytes());
        let directory = entry(hasher, &original.join(relative))?;
        entry(hasher, &copy.join(relative))?;
        if directory {
            let mut names: Vec<_> = fs_err::read_dir(original.join(relative))?
                .map(|entry| Ok(entry?.file_name()))
                .collect::<Result<_>>()?;
            names.sort();
            for name in names {
                walk(hasher, original, copy, &relative.join(name))?;
            }
        }
        Ok(())
    }
    let mut hasher = sha2::Sha256::new();
    walk(&mut hasher, original, copy, Path::new(""))?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Trades the tree at `at` for a link to `copy`, leaving the tree at `to`,
/// in one step: a path into the tree never stops opening.
fn trade(at: &Path, to: &Path, copy: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(copy, to)
            .with_context(|| format!("linking {} to its copy", to.display()))?;
        if let Err(error) = renameat_with(CWD, at, CWD, to, RenameFlags::EXCHANGE) {
            fs_err::remove_file(to)?;
            return Err(error).with_context(|| format!("setting {} aside", at.display()));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        fs_err::rename(at, to).with_context(|| format!("setting {} aside", at.display()))?;
        if let Err(error) = std::os::windows::fs::symlink_dir(copy, at) {
            let _ = fs_err::rename(to, at);
            return Err(error).with_context(|| format!("linking {} to its copy", at.display()));
        }
        Ok(())
    }
}

/// Sets the tree at `at` aside in `to` if neither it nor `copy` changed
/// since `before`, their `tree_state` from before they were compared, and
/// returns whether it did. No document is saved through `files` between
/// the check and the trade, so the tree that goes is the tree that was
/// compared; one that changed stays where it is. A trade is never undone
/// here: nothing that opens a path during it is left holding a place the
/// path stops leading to.
pub(crate) fn set_aside_unchanged(
    files: &crate::files::Files,
    at: &Path,
    to: &Path,
    copy: &Path,
    before: &str,
) -> Result<bool> {
    files.quiesced(|| {
        if tree_state(at, copy)? != before {
            return Ok(false);
        }
        trade(at, to, copy)?;
        Ok(true)
    })
}

const NOT_HELD: &str = "the daemon's copy does not hold every byte of it";
const CHANGED: &str = "it or its copy changed while they were being compared; ask again";

/// Sets aside the trees an older Mac app left in a directory that the
/// daemon's copy in `root` holds byte for byte. `fence` is the daemon's
/// lock on that directory (`adopt_legacy_store`): only the process that
/// keeps older builds out of it may change it, for as long as it does.
/// `files` is that daemon's document store, whose saves wait while a tree
/// is checked and traded, and `archive` is where it writes thread
/// archives.
///
/// A tree is compared with its copy in place (`held_by`). Only one the copy
/// holds whole trades places with a link to the copy, in one step, and goes
/// to `aside`, on the same volume: a path into the old attachments or
/// captures that a document, a report, or a command still names never
/// stops opening, and opens the same bytes before and after. A tree that
/// changed during the
/// comparison is not set aside (`set_aside_unchanged`), nor is one the
/// daemon writes thread archives or exported documents into. Every other tree stays where it
/// is, with the reason in `Retired::kept`; so do the database, the sign-in
/// and identity files, and the window's own files, which this never
/// moves. Nothing is deleted: `aside` holds the trees until the user
/// removes them. Nothing here puts one back: while the daemon runs it
/// writes captures and archives to its copy without waiting for a trade,
/// and a file written just before the tree came back would stop opening
/// under the old path. With the daemon stopped nothing writes, and a tree
/// goes back by hand: remove its link and move it to its old path
/// (docs/daemon-and-cli.md has the steps, with how to stop a daemon launchd
/// keeps running).
///
/// One thing this gives up, on purpose. This daemon's lock keeps a River Pilot
/// from before the daemon out of the old directory only while the daemon
/// runs. Such a build started while the daemon is stopped opens the old
/// database, as it always could, and after this its trees are the daemon's
/// copy: what it deletes or rewrites there, it deletes or rewrites in the
/// daemon's store. A Mac whose trees are set aside must not run such a
/// build until they are put back.
///
/// `store-retired.txt` in the old directory names `aside` and each tree
/// once its trade is confirmed. A tree set aside by an earlier run is
/// never traded back here; it is compared again, and `Retired::verified`
/// names the ones the copy still holds byte for byte. What is written
/// through an old path afterwards goes to the copy, which then holds what
/// the original does not. A run that starts while another is at work
/// waits for it.
///
/// A document open in a window under an old path when its tree is traded
/// goes on watching the file it opened; a save is still checked against
/// the file its path leads to now, so nothing is overwritten unseen. One
/// opened while the tree is aside is the daemon's copy, and stays that
/// after a restore.
///
/// Two things this cannot settle by itself. A run killed between a trade
/// and its confirmation leaves a tree aside that the next run confirms
/// only if the copy still holds it; if the copy was written since, the
/// tree is in `Retired::unsettled` for a person to compare. And a process
/// other than this daemon that writes under an old path in the moment
/// between a tree's check and its trade writes to the tree that then
/// moves away from that path.
pub fn retire_legacy_store(
    root: &Path,
    fence: &crate::store::Exclusive,
    aside: &Path,
    files: &crate::files::Files,
    archive: &Path,
) -> Result<Retired> {
    let old = fence.root.as_path();
    ensure!(
        copied_identity(old, root).is_some() && root.join(DATABASE).exists(),
        "nothing records that the store in {} was copied into {}",
        old.display(),
        root.display()
    );
    let operation = LEGACY_OPERATIONS.lock();
    let (aside, mut confirmed) = recorded(old).unwrap_or_else(|| (aside.to_owned(), Vec::new()));
    ensure!(
        !resolved(&aside).starts_with(resolved(old))
            && !resolved(&aside).starts_with(resolved(root)),
        "{} is inside a River Pilot data directory",
        aside.display()
    );
    let mut retired = Retired {
        aside: aside.clone(),
        retired: Vec::new(),
        verified: Vec::new(),
        kept: Default::default(),
        unsettled: Default::default(),
    };
    enum Found {
        /// Aside and confirmed; whether the copy holds it now.
        Aside(bool),
        Kept(String),
        Unsettled(String),
    }
    for name in LEGACY_TREES {
        let (at, to, copy) = (old.join(name), aside.join(name), root.join(name));
        // A link a killed run staged and never traded in.
        if links_to(&to, &copy) {
            fs_err::remove_file(&to)?;
        }
        // Put back by hand since its trade was recorded.
        if is_tree(&at) && !is_tree(&to) && confirmed.iter().any(|tree| tree == name) {
            confirmed.retain(|tree| tree != name);
            record(old, &aside, &confirmed)?;
        }
        let known = confirmed.iter().any(|tree| tree == name);
        let found: Result<Found> = match (is_tree(&at), is_tree(&to)) {
            (false, true) if links_to(&at, &copy) => held_throughout(&to, &copy).map(|held| {
                if held || known {
                    Found::Aside(held)
                } else {
                    Found::Unsettled(format!(
                        "a run that was killed set it aside in {} without confirming it, and it differs from the daemon's copy, which its old path opens; compare the two by hand",
                        aside.display()
                    ))
                }
            }),
            (false, true) => Ok(Found::Unsettled(format!(
                "it is set aside in {}, and its old path holds something else",
                aside.display()
            ))),
            (true, true) => Ok(Found::Unsettled(format!(
                "it is set aside in {}, and its old path holds a tree made since",
                aside.display()
            ))),
            // What the daemon writes under its archive directory, thread
            // archives and exported documents, is not a document save:
            // nothing makes it wait for a trade.
            (true, false)
                if leads_through(archive, &at)
                    || leads_through(&archive.join("exports"), &at) =>
            {
                Ok(Found::Kept(format!(
                    "this daemon writes thread archives or exported documents into it ({}); point `archive_directory` elsewhere and restart river-pilot-daemon first",
                    archive.display()
                )))
            }
            (true, false) => tree_state(&at, &copy).and_then(|before| {
                if !held_by(&at, &copy)? {
                    return Ok(Found::Kept(NOT_HELD.to_owned()));
                }
                fs_err::create_dir_all(&aside)?;
                record(old, &aside, &confirmed)?;
                if !set_aside_unchanged(files, &at, &to, &copy, &before)? {
                    return Ok(Found::Kept(CHANGED.to_owned()));
                }
                // What the daemon writes besides documents (a capture, a
                // thread archive, the purge of a deleted thread) goes to
                // its copy and does not wait for the trade. The tree is
                // vouched for only if nothing changed from before the
                // comparison until after the trade: then every file had
                // the bytes that were compared at the moment it went.
                Ok(Found::Aside(tree_state(&to, &copy)? == before))
            }),
            // No such tree, or one set aside and since removed.
            (false, false) => continue,
        };
        match found {
            Ok(Found::Aside(held)) => {
                if !known {
                    confirmed.push(name.to_owned());
                    record(old, &aside, &confirmed)?;
                }
                retired.retired.push(name.to_owned());
                if held {
                    retired.verified.push(name.to_owned());
                }
            }
            Ok(Found::Kept(why)) => {
                retired.kept.insert(name.to_owned(), why);
            }
            Ok(Found::Unsettled(why)) => {
                retired.unsettled.insert(name.to_owned(), why);
            }
            Err(error) => {
                warn!(tree = %at.display(), error = %format!("{error:#}"), "left a tree of the Mac app's old store as it is");
                let why = format!("{error:#}");
                if is_tree(&to) {
                    retired.unsettled.insert(name.to_owned(), why);
                } else {
                    retired.kept.insert(name.to_owned(), why);
                }
            }
        }
    }
    info!(from = %old.display(), aside = %aside.display(), retired = ?retired.retired, "set aside the trees of the Mac app's old store that its copy holds");
    drop(operation);
    Ok(retired)
}

/// Holds the copy, under `RIVER_PILOT_TEST_MODE=1`, until the file
/// `RIVER_PILOT_TEST_LEGACY_GATE` names exists, so a desktop test can see it run.
fn wait_for_test_gate() -> Result<()> {
    if !crate::agent::test_mode() {
        return Ok(());
    }
    let Some(path) = std::env::var_os("RIVER_PILOT_TEST_LEGACY_GATE") else {
        return Ok(());
    };
    let path = Path::new(&path);
    let started = std::time::Instant::now();
    while !path.exists() {
        anyhow::ensure!(
            started.elapsed() < std::time::Duration::from_secs(300),
            "Legacy copy fixture gate {} was not released within 300 seconds",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(())
}

/// How many conversations and items the old store holds, recorded when it
/// is copied: an older app rolled back to that writes to it changes them,
/// so the next start shows the two-store notice instead of skipping the old
/// store. Opening the store without writing to it changes neither.
/// What a copy of `old` is a copy of: the database's identity and, for each
/// store entry, every path with its kind, size, modification time, and
/// link target, each field framed by its length, so a file rewritten in
/// place, replaced, renamed, added, or removed since a copy stopped makes
/// the staging a copy of something else.
pub(crate) fn legacy_fingerprint(old: &Path, names: &[String], identity: &str) -> Result<String> {
    use sha2::Digest as _;
    fn walk(at: &Path, relative: &Path, hasher: &mut sha2::Sha256) -> Result<()> {
        let meta = fs_err::symlink_metadata(at)?;
        let kind = meta.file_type();
        fn framed(hasher: &mut sha2::Sha256, bytes: &[u8]) {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
        framed(hasher, relative.as_os_str().as_encoded_bytes());
        if kind.is_symlink() {
            hasher.update(b"l");
            framed(
                hasher,
                fs_err::read_link(at)?.as_os_str().as_encoded_bytes(),
            );
        } else if kind.is_dir() {
            hasher.update(b"d");
        } else {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_nanos())
                .unwrap_or(0);
            hasher.update(b"f");
            hasher.update(meta.len().to_le_bytes());
            hasher.update(modified.to_le_bytes());
        }
        hasher.update(b"\0");
        if kind.is_dir() {
            let mut entries: Vec<_> = fs_err::read_dir(at)?
                .map(|entry| Ok(entry?.file_name()))
                .collect::<Result<_>>()?;
            entries.sort();
            for name in entries {
                walk(&at.join(&name), &relative.join(&name), hasher)?;
            }
        }
        Ok(())
    }
    let mut hasher = sha2::Sha256::new();
    hasher.update(identity.as_bytes());
    for name in names {
        if DATABASE_FILES.contains(&name.as_str()) {
            continue;
        }
        walk(&old.join(name), Path::new(name), &mut hasher)?;
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// What the old store's database holds, as the row counts a copy records
/// in its marker: the same text on a later start means nothing was added.
pub(crate) fn legacy_identity(old: &Path) -> Result<String> {
    let path = old.join(DATABASE);
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {} to record what it holds", path.display()))?;
    let (threads, items): (i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM threads), (SELECT COALESCE(MAX(rowid), 0) FROM items)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(format!("threads:{threads} items:{items}"))
}

static LEGACY_ATTACHMENTS: parking_lot::Mutex<Vec<(PathBuf, PathBuf)>> =
    parking_lot::Mutex::new(Vec::new());

pub(crate) fn remember_legacy_attachments(old: &Path, root: &Path) {
    let pair = (old.join("attachments"), root.join("attachments"));
    let mut pairs = LEGACY_ATTACHMENTS.lock();
    if !pairs.contains(&pair) {
        pairs.push(pair);
    }
}

/// The daemon's copy of an attachment the window still names by its path
/// in the old Mac store, which its cached drafts and outbox keep; any other
/// path unchanged.
pub fn current_attachment_path(path: &str) -> String {
    let pairs = LEGACY_ATTACHMENTS.lock();
    for (old, new) in pairs.iter() {
        if let Ok(rest) = Path::new(path).strip_prefix(old) {
            return new.join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_owned()
}

/// The number of conversations the store in `root` holds; 0 without one.
fn store_threads(root: &Path) -> Result<i64> {
    let path = root.join(DATABASE);
    if !path.exists() {
        return Ok(0);
    }
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {} to count its conversations", path.display()))?;
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='threads')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    Ok(conn.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?)
}

/// Copies `from` to `to`, a tree included. `fs::copy` clones on APFS
/// (`fclonefileat`), so the copy shares the original's blocks. Each copy is
/// synced with `fsync`, which reports its write errors without the full
/// drive flush `sync_all` makes on macOS (`F_FULLFSYNC`); the caller flushes
/// the drive once with `flush_drive` when the whole copy is written.
fn copy_tree(from: &Path, to: &Path, progress: &mut Migration<'_>) -> Result<()> {
    let meta = fs_err::symlink_metadata(from)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = fs_err::read_link(from)?;
        if fs_err::read_link(to).ok().as_deref() != Some(target.as_path()) {
            if let Ok(existing) = fs_err::symlink_metadata(to) {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt as _;
                    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
                    if (existing.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                        fs_err::remove_dir(to)?;
                    } else {
                        fs_err::remove_file(to)?;
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = existing;
                    fs_err::remove_file(to)?;
                }
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, to)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
                if (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                    std::os::windows::fs::symlink_dir(target, to)?;
                } else {
                    std::os::windows::fs::symlink_file(target, to)?;
                }
            }
        }
    } else if kind.is_dir() {
        fs_err::create_dir_all(to)?;
        for entry in fs_err::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()), progress)?;
        }
    } else {
        let from_meta = fs_err::metadata(from)?;
        let from_len = from_meta.len();
        if let Ok(existing) = fs_err::symlink_metadata(to)
            && existing.is_file()
            && existing.len() == from_len
        {
            // A file under its final name was copied and synced whole by a
            // copy that stopped later: it only gets that name after both.
            // The staging's fingerprint says the source is unchanged since.
            progress.copied(from_len);
            return Ok(());
        }
        // Copy under a temporary name in the staging's own temporary
        // directory, sync, then rename: a stopped copy leaves no
        // full-length file under its final name that did not reach the
        // sync, and never a temporary beside the copied files.
        let partial = progress.temporary();
        #[cfg(unix)]
        let bytes = {
            let bytes = fs_err::copy(from, &partial)?;
            rustix::fs::fsync(fs_err::File::open(&partial)?.file())
                .map_err(std::io::Error::from)
                .with_context(|| format!("syncing {}", partial.display()))?;
            bytes
        };
        #[cfg(windows)]
        let bytes = {
            let mut src = fs_err::File::open(from)?;
            let mut dst = fs_err::File::create(&partial)?;
            let bytes = std::io::copy(&mut src, &mut dst)
                .with_context(|| format!("copying {} to {}", from.display(), partial.display()))?;
            dst.sync_all()
                .with_context(|| format!("syncing {}", partial.display()))?;
            drop(dst);
            fs_err::set_permissions(&partial, from_meta.permissions())?;
            bytes
        };
        fs_err::rename(&partial, to)?;
        progress.copied(bytes);
    }
    Ok(())
}

/// Flushes the drive's write cache once, so every file synced before it is
/// on disk: `sync_all` is `F_FULLFSYNC` on macOS.
fn flush_drive(at: &Path) -> Result<()> {
    #[cfg(unix)]
    fs_err::File::open(at)?.sync_all()?;
    #[cfg(windows)]
    let _ = at;
    Ok(())
}

/// How far a legacy copy has got, written to `LEGACY_MIGRATION` at most twice
/// a second and removed when the copy ends, whether it succeeded or not.
struct Migration<'a> {
    path: PathBuf,
    state: MigrationState,
    written: Option<Instant>,
    /// The lock on the old directory, whose text says what the copy is
    /// doing for a River Pilot from before the daemon that finds it held.
    lock: &'a crate::store::Exclusive,
    destination: PathBuf,
    /// The staging's temporary directory and the next temporary's number.
    temporaries: PathBuf,
    next_temporary: u64,
}

#[derive(Serialize)]
struct MigrationState {
    phase: &'static str,
    files_done: u64,
    files_total: u64,
    bytes_done: u64,
    bytes_total: u64,
    started_at: String,
    /// The daemon running the copy; the lock's text names the same pid
    /// while the copy runs, which is how a reader tells this file from
    /// one a stopped copy left behind after another River Pilot took the lock.
    pid: u32,
}

impl<'a> Migration<'a> {
    fn start(old: &Path, lock: &'a crate::store::Exclusive, destination: &Path) -> Self {
        let mut migration = Self {
            path: old.join(LEGACY_MIGRATION),
            state: MigrationState {
                phase: "preparing",
                files_done: 0,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                started_at: chrono::Utc::now().to_rfc3339(),
                pid: std::process::id(),
            },
            written: None,
            lock,
            destination: destination.to_path_buf(),
            temporaries: destination.join(LEGACY_STAGING).join(LEGACY_STAGING_TEMP),
            next_temporary: 0,
        };
        migration.write();
        migration
    }

    /// A fresh path in the staging's temporary directory for one file's
    /// copy before it is renamed into place.
    fn temporary(&mut self) -> PathBuf {
        self.next_temporary += 1;
        self.temporaries
            .join(format!("{}-{}", std::process::id(), self.next_temporary))
    }

    /// What the copy is doing, for the lock's text and the log.
    fn describe(&self) -> String {
        match self.state.phase {
            "preparing" | "counting" => format!(
                "copying these conversations into {} ({})",
                self.destination.display(),
                self.state.phase
            ),
            "copying" => format!(
                "copying these conversations into {}: {} of {} files",
                self.destination.display(),
                self.state.files_done,
                self.state.files_total
            ),
            phase => format!(
                "copying these conversations into {} ({phase})",
                self.destination.display()
            ),
        }
    }

    fn count(&mut self, at: &Path) -> Result<()> {
        let meta = fs_err::symlink_metadata(at)?;
        if meta.is_dir() {
            for entry in fs_err::read_dir(at)? {
                self.count(&entry?.path())?;
            }
        } else if meta.is_file() {
            self.state.files_total += 1;
            self.state.bytes_total += meta.len();
        }
        Ok(())
    }

    fn phase(&mut self, phase: &'static str) {
        self.state.phase = phase;
        self.written = None;
        self.write();
    }

    fn copied(&mut self, bytes: u64) {
        self.state.files_done += 1;
        self.state.bytes_done += bytes;
        self.write();
    }

    fn write(&mut self) {
        if self
            .written
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(500))
        {
            return;
        }
        self.written = Some(Instant::now());
        let result = serde_json::to_string(&self.state)
            .map_err(anyhow::Error::from)
            .and_then(|text| crate::records::atomic_write(&self.path, &text));
        if let Err(error) = result {
            warn!(error = %format!("{error:#}"), path = %self.path.display(), "recording the legacy copy's progress");
        }
        let doing = self.describe();
        if let Err(error) = self.lock.describe("river-pilot-daemon", &doing) {
            warn!(error = %format!("{error:#}"), "describing the legacy copy on the old store's lock");
        }
        info!(%doing, "legacy copy progress");
    }
}

impl Drop for Migration<'_> {
    fn drop(&mut self) {
        let _ = fs_err::remove_file(&self.path);
    }
}

/// The progress of a legacy copy a daemon is running in `old`: its
/// `LEGACY_MIGRATION` file while `store.lock` there is held. A file a
/// stopped copy left behind is ignored.
pub fn legacy_migration(old: &Path) -> Option<serde_json::Value> {
    let progress = fs_err::read_to_string(old.join(LEGACY_MIGRATION)).ok()?;
    if crate::store::lock_held(&old.join("store.lock")) != Some(true) {
        return None;
    }
    let state: serde_json::Value = serde_json::from_str(&progress).ok()?;
    // The lock must be the copying daemon's, not another River Pilot's that took
    // it after a stopped copy left this file behind. A file from a daemon
    // before copies recorded their pid cannot be told apart, and counts.
    if let Some(pid) = state["pid"].as_u64() {
        let holder = fs_err::read_to_string(old.join("store.lock")).ok()?;
        lock_holder_pid(&holder).filter(|held| *held == pid)?;
    }
    Some(state)
}

/// The pid in a store lock's text, `"{who} (pid N)..."`.
pub fn lock_holder_pid(text: &str) -> Option<u64> {
    let rest = text.split_once("(pid ")?.1;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Rewrites absolute paths recorded under `from/attachments/` and
/// `from/captures/` to the same directories under `to`, in queued
/// messages, transcript items, and model history, so the copied files are
/// found on this machine.
/// Rewrites every complete path rooted at `from/{dir}/...` or `from\{dir}\...`
/// (including nested suffix separators like `C:\data\captures\thread\image.png`
/// -> `/new/data/captures/thread/image.png`) found anywhere inside `text`.
fn rewrite_rooted_paths_in_text(text: &str, from: &str, to: &str, dirs: &[&str]) -> Option<String> {
    let from_trimmed = from.trim_end_matches(['/', '\\']);
    let to_trimmed = to.trim_end_matches(['/', '\\']);
    if from_trimmed.is_empty() || to_trimmed.is_empty() || from_trimmed == to_trimmed {
        return None;
    }
    let from_is_win = path_uses_backslash(from);
    let from_slash = from_trimmed.replace('\\', "/");
    // For Windows sources, normalize both `\` -> `/` and ASCII case on the
    // haystack (both transforms are 1-to-1 on UTF-8 byte lengths) so any mix
    // of `/` and `\` separators (for example `C:/data\captures\thread\image.png`)
    // matches at exact byte offsets in `text`.
    let hay_norm = from_is_win.then(|| text.replace('\\', "/").to_ascii_lowercase());
    let prefixes: Vec<String> = dirs
        .iter()
        .map(|dir| {
            if from_is_win {
                format!("{}/{dir}/", from_slash.to_ascii_lowercase())
            } else {
                format!("{from_slash}/{dir}/")
            }
        })
        .collect();
    let search_hay = hay_norm.as_deref().unwrap_or(text);

    // Fast path: skip allocation when the string contains none of the target prefixes.
    if !prefixes
        .iter()
        .any(|prefix| search_hay.contains(prefix.as_str()))
    {
        return None;
    }

    // Standalone path field (for example `"C:\\data\\captures\\My Folder\\Screen Shot (1).png"`):
    // when the whole string begins with a target prefix and has no line breaks,
    // quotes/backticks, or second prefix occurrence, relocate the entire string
    // directly so spaces and parentheses inside filenames stay intact.
    if let Some(rest_start) = prefixes.iter().find_map(|prefix| {
        search_hay
            .starts_with(prefix.as_str())
            .then_some(prefix.len())
    }) && !text.contains(['\n', '\r', '"', '\'', '`'])
        && !prefixes
            .iter()
            .any(|prefix| search_hay[rest_start..].contains(prefix.as_str()))
    {
        let rewritten = relocate(text, from, to);
        return (rewritten != text).then_some(rewritten);
    }

    let is_delim = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | ','
            )
    };
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let mut changed = false;
    while pos < text.len() {
        // Find the earliest matching prefix at or after `pos`.
        let mut best: Option<(usize, usize)> = None;
        for prefix in &prefixes {
            if let Some(rel) = search_hay[pos..].find(prefix.as_str()) {
                let start = pos + rel;
                if best.is_none_or(|(b_start, _)| start < b_start) {
                    best = Some((start, prefix.len()));
                }
            }
        }
        let Some((start, prefix_len)) = best else {
            out.push_str(&text[pos..]);
            break;
        };
        out.push_str(&text[pos..start]);
        let after_prefix = start + prefix_len;
        let end = text[after_prefix..]
            .find(is_delim)
            .map_or(text.len(), |rel| after_prefix + rel);
        let matched = &text[start..end];
        let rewritten = relocate(matched, from, to);
        if rewritten != matched {
            changed = true;
        }
        out.push_str(&rewritten);
        pos = end;
    }
    changed.then_some(out)
}

fn rewrite_json_rooted_paths(
    value: &mut serde_json::Value,
    from: &str,
    to: &str,
    dirs: &[&str],
) -> bool {
    match value {
        serde_json::Value::String(s) => {
            // Embedded JSON string (such as `FunctionCall.arguments`): decode
            // and relocate at its own JSON encoding level so escaped quotes
            // like `cat \"/old/captures/t/image.png\"` are never corrupted.
            let trimmed = s.trim();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(mut nested) = serde_json::from_str::<serde_json::Value>(s)
            {
                if rewrite_json_rooted_paths(&mut nested, from, to, dirs)
                    && let Ok(encoded) = serde_json::to_string(&nested)
                {
                    *s = encoded;
                    return true;
                }
                return false;
            }
            if let Some(updated) = rewrite_rooted_paths_in_text(s, from, to, dirs) {
                *s = updated;
                true
            } else {
                false
            }
        }
        serde_json::Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= rewrite_json_rooted_paths(item, from, to, dirs);
            }
            changed
        }
        serde_json::Value::Object(map) => {
            let mut changed = false;
            for (_, v) in map.iter_mut() {
                changed |= rewrite_json_rooted_paths(v, from, to, dirs);
            }
            changed
        }
        _ => false,
    }
}

pub(crate) fn relocate_attachments(conn: &Connection, from: &Path, to: &Path) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let from_raw = from.to_string_lossy();
    let to_raw = to.to_string_lossy();
    let from_trimmed = from_raw.trim_end_matches(['/', '\\']);
    let to_trimmed = to_raw.trim_end_matches(['/', '\\']);
    if from_trimmed.is_empty() || to_trimmed.is_empty() || from_trimmed == to_trimmed {
        return Ok(());
    }
    // Archived events (a snapshot an earlier build took of an archived store
    // holds them) go back first, so their paths are rewritten too.
    crate::events_archive::rehydrate_copy(conn)
        .context("putting archived events back before relocating paths")?;
    let mut rewritten = 0usize;
    let rewrite_table = |table: &str, dirs: &[&str]| -> Result<usize> {
        const PAGE_SIZE: usize = 256;
        let mut count = 0usize;
        // Prefilter and page in SQLite (`rowid > ?last_rowid LIMIT 256`) so
        // large `items`/`events` tables never load every matching history row
        // into memory at once.
        let where_clause = (2..=dirs.len() + 1)
            .map(|i| format!("instr(lower(body), ?{i}) > 0"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut select = conn.prepare(&format!(
            "SELECT rowid, body FROM {table} WHERE rowid > ?1 AND ({where_clause}) ORDER BY rowid LIMIT {PAGE_SIZE}"
        ))?;
        let mut update = conn.prepare(&format!("UPDATE {table} SET body = ?1 WHERE rowid = ?2"))?;
        let mut last_rowid = 0i64;
        loop {
            let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(dirs.len() + 1);
            params_vec.push(rusqlite::types::Value::Integer(last_rowid));
            for dir in dirs {
                params_vec.push(rusqlite::types::Value::Text((*dir).to_owned()));
            }
            let rows: Vec<(i64, String)> = select
                .query_map(rusqlite::params_from_iter(params_vec), |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if rows.is_empty() {
                break;
            }
            for (rowid, body) in &rows {
                last_rowid = *rowid;
                if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(body) {
                    if rewrite_json_rooted_paths(&mut parsed, &from_raw, &to_raw, dirs) {
                        let updated = serde_json::to_string(&parsed)?;
                        count += update.execute(rusqlite::params![updated, rowid])?;
                    }
                } else if let Some(updated) =
                    rewrite_rooted_paths_in_text(body, &from_raw, &to_raw, dirs)
                {
                    count += update.execute(rusqlite::params![updated, rowid])?;
                }
            }
            if rows.len() < PAGE_SIZE {
                break;
            }
        }
        Ok(count)
    };

    for table in ["queued_messages", "items", "events"] {
        rewritten += rewrite_table(table, &["attachments", "captures"])?;
    }
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='daily_files')",
        [],
        |row| row.get(0),
    )?;
    if table_exists {
        rewritten += rewrite_table("daily_files", &["daily"])?;
    }
    if rewritten > 0 {
        info!(
            rewritten,
            from = from_trimmed,
            to = to_trimmed,
            "rewrote stored file paths"
        );
    }
    Ok(())
}

#[cfg(test)]
mod windows_relocate_tests {
    use super::*;

    #[test]
    fn relocate_handles_windows_and_cross_os_separators_consistently() {
        assert_eq!(
            relocate(r"C:\Users\ada\code\repo", r"C:\Users\ada", r"C:\Users\bob"),
            r"C:\Users\bob\code\repo"
        );
        assert_eq!(
            relocate(r"C:\Users\ada\code\repo", r"C:\Users\ada", "/home/bob"),
            "/home/bob/code/repo"
        );
        assert_eq!(
            relocate("/home/ada/code/repo", "/home/ada", r"C:\Users\bob"),
            r"C:\Users\bob\code\repo"
        );
        assert_eq!(
            relocate(r"c:\users\ADA\code\repo", r"C:\Users\ada", r"D:\home\bob"),
            r"D:\home\bob\code\repo"
        );
        assert_eq!(
            relocate(r"C:\Users\adam\code\repo", r"C:\Users\ada", r"C:\Users\bob"),
            r"C:\Users\adam\code\repo"
        );
    }

    #[test]
    fn relocate_home_and_attachments_convert_nested_windows_captures_to_unix() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE workspaces (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE queued_messages (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE items (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE events (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE daily_files (id TEXT PRIMARY KEY, body TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, body) VALUES ('t1', ?1)",
            rusqlite::params![serde_json::json!({"cwd": r"C:\Users\ada\code\repo"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspaces (id, body) VALUES (1, ?1)",
            rusqlite::params![
                serde_json::json!({
                    "cwd": r"C:\Users\ada\worktrees\feat",
                    "repository": r"C:\Users\ada\code\repo"
                })
                .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO items (id, body) VALUES ('i1', ?1)",
            rusqlite::params![
                serde_json::json!({
                    "path": r"C:\data\captures\My Folder\Screen Shot (1).png",
                    "mixed": r"C:/data\captures\thread-1\mixed.png",
                    "text": r"See C:\data\attachments\thread-1\nested\note.txt for details"
                })
                .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queued_messages (id, body) VALUES ('q1', ?1)",
            rusqlite::params![
                serde_json::json!({"file": r"C:\data\captures\thread-1\shot.webp"}).to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (id, body) VALUES ('e1', ?1)",
            rusqlite::params![
                serde_json::json!({"image": r"C:\data\captures\thread-1\frame.png"}).to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_files (id, body) VALUES ('d1', ?1)",
            rusqlite::params![
                serde_json::json!({"path": r"C:\data\daily\2026\12\03.md"}).to_string()
            ],
        )
        .unwrap();

        let worktrees = relocate_home(
            &conn,
            r"C:\Users\ada",
            "/home/bob",
            &[Worktree {
                cwd: r"C:\Users\ada\worktrees\feat".to_owned(),
                repository: r"C:\Users\ada\code\repo".to_owned(),
                branch: "feat".to_owned(),
            }],
        )
        .unwrap();
        assert_eq!(worktrees[0].cwd, "/home/bob/worktrees/feat");
        assert_eq!(worktrees[0].repository, "/home/bob/code/repo");

        relocate_attachments(&conn, Path::new(r"C:\data"), Path::new("/new/data")).unwrap();

        let thread_cwd: String = conn
            .query_row(
                "SELECT json_extract(body, '$.cwd') FROM threads WHERE id = 't1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(thread_cwd, "/home/bob/code/repo");

        let (ws_cwd, ws_repo): (String, String) = conn
            .query_row(
                "SELECT json_extract(body, '$.cwd'), json_extract(body, '$.repository') FROM workspaces WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ws_cwd, "/home/bob/worktrees/feat");
        assert_eq!(ws_repo, "/home/bob/code/repo");

        let (item_path, item_mixed, item_text): (String, String, String) = conn
            .query_row(
                "SELECT json_extract(body, '$.path'), json_extract(body, '$.mixed'), json_extract(body, '$.text') FROM items WHERE id = 'i1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            item_path,
            "/new/data/captures/My Folder/Screen Shot (1).png"
        );
        assert_eq!(item_mixed, "/new/data/captures/thread-1/mixed.png");
        assert_eq!(
            item_text,
            "See /new/data/attachments/thread-1/nested/note.txt for details"
        );

        let queued_file: String = conn
            .query_row(
                "SELECT json_extract(body, '$.file') FROM queued_messages WHERE id = 'q1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued_file, "/new/data/captures/thread-1/shot.webp");

        let event_img: String = conn
            .query_row(
                "SELECT json_extract(body, '$.image') FROM events WHERE id = 'e1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(event_img, "/new/data/captures/thread-1/frame.png");

        let daily_path: String = conn
            .query_row(
                "SELECT json_extract(body, '$.path') FROM daily_files WHERE id = 'd1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(daily_path, "/new/data/daily/2026/12/03.md");

        // Embedded FunctionCall.arguments JSON (escaped quotes) and Unix-to-Unix
        // literal backslashes must never be corrupted.
        let unix_conn = Connection::open_in_memory().unwrap();
        unix_conn
            .execute_batch(
                "CREATE TABLE queued_messages (id TEXT PRIMARY KEY, body TEXT NOT NULL);
                 CREATE TABLE items (id TEXT PRIMARY KEY, body TEXT NOT NULL);
                 CREATE TABLE events (id TEXT PRIMARY KEY, body TEXT NOT NULL);",
            )
            .unwrap();
        let args_json = serde_json::json!({
            "command": "cat \"/old/data/captures/t/image.png\" && ls \"/old/data/attachments/t/a\\b.txt\""
        })
        .to_string();
        unix_conn
            .execute(
                "INSERT INTO items (id, body) VALUES ('fc1', ?1)",
                rusqlite::params![
                    serde_json::json!({
                        "type": "function_call",
                        "arguments": args_json,
                    })
                    .to_string()
                ],
            )
            .unwrap();
        relocate_attachments(&unix_conn, Path::new("/old/data"), Path::new("/new/data")).unwrap();
        let relocated_args_raw: String = unix_conn
            .query_row(
                "SELECT json_extract(body, '$.arguments') FROM items WHERE id = 'fc1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let relocated_args: serde_json::Value =
            serde_json::from_str(&relocated_args_raw).expect("arguments must remain valid JSON");
        assert_eq!(
            relocated_args["command"],
            "cat \"/new/data/captures/t/image.png\" && ls \"/new/data/attachments/t/a\\b.txt\""
        );
    }

    #[test]
    fn memory_relocate_repositories_matches_snapshot_separators_cross_os() {
        let dir = tempfile::tempdir().unwrap();
        let memory = crate::memory::Memory::open(dir.path(), 200_000).unwrap();
        let mut remember = crate::memory::HumanAction::new(crate::memory::ActionOp::Remember);
        remember.text = "repo note".into();
        remember.scope = crate::memory::Scope::Repo("/home/a/repo/.git".into());
        let note = memory
            .remember(
                &crate::memory::Actor::Human(remember),
                crate::memory::Create {
                    idempotency_key: "relocate-test".into(),
                    kind: crate::memory::Kind::Fact,
                    scope: crate::memory::Scope::Repo("/home/a/repo/.git".into()),
                    text: "repo note".into(),
                    importance: 5,
                    evidence: Vec::new(),
                    replaces: None,
                    proposes_directive: false,
                },
            )
            .unwrap();
        let moved = memory
            .relocate_repositories("/home/a", r"C:\Users\b")
            .unwrap();
        assert_eq!(moved, 1);
        let snap = memory.snapshot();
        let after = snap.note(&note.id).expect("relocated note present");
        assert_eq!(
            after.scope,
            crate::memory::Scope::Repo(r"C:\Users\b\repo\.git".into()),
            "memory repo scope must match workspace repository separators"
        );
    }
}
