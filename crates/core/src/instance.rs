//! Detection and isolated identity for side-by-side renamed desktop instances.
//!
//! When a user copies or renames the desktop application away from its compiled
//! product name (for example `River Pilot Test.app` on macOS, or `River-Pilot-1.AppImage` /
//! a renamed desktop executable or bundle directory on Linux), that instance
//! derives a deterministic, collision-free [`Instance`] identity so its config,
//! data, daemon, sockets, Keychain entries, WebView storage, and single-instance
//! lock stay completely isolated from the default installation and from every
//! other renamed copy.
//!
//! When the executable keeps its default product name (case-insensitively on
//! macOS APFS, or default desktop binary/AppImage stems on Linux, or Cargo test
//! binaries), [`detect`] returns `None` and every path and behavior stays
//! unchanged.

use std::{
    ffi::OsStr,
    path::{Component, Path, PathBuf},
};

use std::sync::LazyLock;

use sha2::{Digest, Sha256};

/// Environment variable carrying the resolved side-by-side instance ID
/// (`<slug>-<hash8>`) from the desktop app to its daemon and helpers.
pub const INSTANCE_ID_ENV: &str = "RIVER_PILOT_INSTANCE_ID";

/// Environment variable carrying the human-readable display name of the
/// renamed side-by-side instance (for example `"River Pilot Test"`).
pub const INSTANCE_NAME_ENV: &str = "RIVER_PILOT_INSTANCE_NAME";

/// Environment variable carrying the auto-derived isolated profile root for a
/// renamed side-by-side instance. Kept separate from explicit `RIVER_PILOT_HOME` so
/// user overrides always take precedence and default or differently-named child
/// launches can clear or replace it cleanly.
pub const INSTANCE_HOME_ENV: &str = "RIVER_PILOT_INSTANCE_HOME";

/// Maximum length of the human-readable slug prefix in an instance ID.
const MAX_SLUG_LEN: usize = 24;

/// Number of hex characters of the SHA-256 suffix in an instance ID (4 bytes).
const HASH_HEX_LEN: usize = 8;

/// Maximum byte length of a Unix domain socket path that fits inside macOS's
/// 104-byte `sockaddr_un.sun_path` buffer (103 bytes plus NUL terminator).
pub const MACOS_SUN_PATH_MAX: usize = 103;

/// Identity of a renamed side-by-side desktop instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    /// Display name taken from the on-disk bundle, AppImage, or executable
    /// (for example `"River Pilot Test"` or `"River Pilot 1"`).
    pub display_name: String,
    /// Deterministic, filesystem-safe, collision-free identifier
    /// (`<sanitized-slug>-<8-hex-sha256>`).
    pub id: String,
}

impl Instance {
    /// Builds an [`Instance`] from its on-disk display name.
    pub fn from_display_name(display_name: impl Into<String>) -> Self {
        let display_name = display_name.into();
        let id = derive_id(&display_name);
        Self { display_name, id }
    }
}

/// Inputs for [`detect`], explicit so every macOS and Linux naming case can be
/// tested directly on any platform.
#[derive(Clone, Debug)]
pub struct DetectInput<'a> {
    /// Whether macOS `.app` bundle detection rules apply.
    pub macos: bool,
    /// Path of the running executable (`std::env::current_exe()`).
    pub exe: &'a Path,
    /// `argv[0]` if available, used only when it resolves to the same
    /// executable as `exe` (preserving symlinked `.app` / binary names).
    pub argv0: Option<&'a OsStr>,
    /// Current working directory, used to resolve a relative `argv0`.
    pub cwd: Option<&'a Path>,
    /// Linux `$APPIMAGE` path, if running inside an AppImage.
    pub appimage: Option<&'a OsStr>,
    /// Linux `$APPDIR` mount root, used to avoid inheriting a parent AppImage's
    /// `$APPIMAGE` when launching an unrelated binary outside that mount.
    pub appdir: Option<&'a OsStr>,
    /// Compiled product name from app bundle metadata (for example Tauri's
    /// `productName`, `"River Pilot"`).
    pub default_product_name: &'a str,
    /// Compiled desktop binary package/stem name (for example `CARGO_PKG_NAME`,
    /// `"river-pilot"`).
    pub default_binary_stem: &'a str,
    /// Default bundle name read from `Info.plist` (`CFBundleName`) or Linux
    /// `bundle.json` (`CFBundleName`), when available.
    pub bundle_default_name: Option<&'a str>,
    /// Whether `exe` resides inside a Linux bundle directory (contains
    /// `bundle.json`). When `None`, [`detect`] checks `exe.parent().join("bundle.json")`.
    pub linux_bundle_dir: Option<&'a Path>,
}

/// Reads the active renamed instance from the process environment, if set.
pub fn current() -> Option<Instance> {
    let id = std::env::var(INSTANCE_ID_ENV).ok()?;
    let display_name = std::env::var(INSTANCE_NAME_ENV).ok()?;
    let id = id.trim().to_owned();
    let display_name = display_name.trim().to_owned();
    if id.is_empty() || display_name.is_empty() {
        return None;
    }
    Some(Instance { display_name, id })
}

/// Active renamed instance ID from the process environment, if set.
pub fn current_id() -> Option<String> {
    current().map(|instance| instance.id)
}

/// Active renamed instance display name from the process environment, if set.
pub fn current_name() -> Option<String> {
    current().map(|instance| instance.display_name)
}

/// Whether this process is running as a renamed side-by-side instance.
pub fn is_renamed() -> bool {
    current().is_some()
}

/// Sanitizes `name` into a lowercase ASCII `[a-z0-9-]` slug capped at
/// [`MAX_SLUG_LEN`] bytes, falling back to `"instance"` when no ASCII
/// alphanumeric characters are present.
pub fn sanitize_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let capped = if trimmed.len() > MAX_SLUG_LEN {
        trimmed[..MAX_SLUG_LEN].trim_end_matches('-')
    } else {
        trimmed
    };
    if capped.is_empty() {
        "instance".to_owned()
    } else {
        capped.to_owned()
    }
}

/// Derives a deterministic, filesystem-safe, collision-free instance ID
/// (`<sanitized-slug>-<8-hex-sha256>`) from `display_name`.
///
/// The SHA-256 suffix is computed over the exact UTF-8 bytes of `display_name`,
/// so names with the same slug such as `"River Pilot 1"` and `"River-Pilot-1"`, or names
/// differing only in case or non-ASCII characters, never collide.
pub fn derive_id(display_name: &str) -> String {
    let slug = sanitize_slug(display_name);
    let digest = Sha256::digest(display_name.as_bytes());
    let suffix = hex::encode(&digest[..HASH_HEX_LEN / 2]);
    format!("{slug}-{suffix}")
}

/// The daemon's program as a person types it in a shell on this host: the
/// installed one by its path, since installing puts it on no `PATH`, or else
/// its bare name. This process's own `PATH` says nothing of theirs, nor does
/// their shell have what picked this process's daemon (`with_profile`).
pub fn daemon_command() -> &'static str {
    static COMMAND: LazyLock<String> = LazyLock::new(|| {
        let name = crate::flavor::current().installer.daemon_name;
        let command = std::env::current_exe()
            .ok()
            .and_then(|exe| installed_command(&exe, &home_dir(), name))
            .unwrap_or_else(|| name.to_owned());
        let env = |name: &str| {
            let value = std::env::var_os(name)?;
            // Where every shell of theirs looks without it.
            let usual = river_pilot_harness::isolation::user_runtime_dir();
            (name != "XDG_RUNTIME_DIR" || Path::new(&value) != usual).then_some(value)
        };
        with_profile(env, command)
    });
    &COMMAND
}

/// `command` after each variable `env` has that picks a process's
/// directories, and by them its daemon (`Dirs::resolve`), just as it is: in
/// another shell the command then reaches this process's daemon.
fn with_profile(env: impl Fn(&str) -> Option<std::ffi::OsString>, command: String) -> String {
    const NAMES: [&str; 9] = [
        crate::config::DEV_BUILD,
        "RIVER_PILOT_HOME",
        "RIVER_PILOT_DATA_DIR",
        "RIVER_PILOT_CONFIG_DIR",
        INSTANCE_HOME_ENV,
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
    ];
    let set = NAMES.iter().filter_map(|name| {
        let value = env(name).filter(|value| !value.is_empty())?;
        Some(format!("{name}={} ", word(&value.to_string_lossy())))
    });
    set.chain([command]).collect()
}

/// `text` as one word of a shell's command, quoted only where it must be.
fn word(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/._-+".contains(&byte);
    if text.bytes().all(plain) {
        text.to_owned()
    } else {
        crate::ssh::quote(text)
    }
}

/// `daemon_command`, when this process is the daemon: what messages may tell
/// a person to run here. The desktop app runs this core in a process of its
/// own, and has Settings instead.
pub(crate) fn own_command() -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    is_daemon(&exe, crate::flavor::current().installer.daemon_name).then(daemon_command)
}

/// Whether `exe` is the program `name`; Linux says of one an update has
/// removed that it is deleted.
fn is_daemon(exe: &Path, name: &str) -> bool {
    let file = exe.file_name().and_then(OsStr::to_str).unwrap_or_default();
    file.strip_suffix(" (deleted)").unwrap_or(file) == name
}

/// `<data directory>/daemon/current/<name>` as a shell takes it, when `exe` is
/// one of the builds beside `current`: also one an update has since replaced.
fn installed_command(exe: &Path, home: &Path, name: &str) -> Option<String> {
    let builds = exe.parent()?.parent()?;
    let command = builds.join("current").join(name);
    if builds.file_name()? != "daemon" || !command.exists() {
        return None;
    }
    // The system may name the home folder by where it really is.
    let homes = [Some(home.to_owned()), home.canonicalize().ok()];
    let below = homes
        .iter()
        .flatten()
        // A service may run with `/` as its home; a person's shell does not.
        .filter(|_| home.is_absolute() && home.parent().is_some())
        .find_map(|home| command.strip_prefix(home).ok());
    let (start, path) = below.map_or(("", command.as_path()), |below| ("~/", below));
    Some(format!("{start}{}", word(path.to_str()?)))
}

/// User home directory across Unix (`HOME`) and Windows (`USERPROFILE`,
/// `HOMEDRIVE`+`HOMEPATH`, falling back to `HOME` for test overrides).
pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile);
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return PathBuf::from(combined);
        }
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Isolated profile root (`RIVER_PILOT_HOME`) for a renamed instance.
///
/// Stored in `<data_base>/<product_folder>-instances/<instance_id>`, a sibling
/// of the default `<data_base>/<product_folder>` directory so neither instance
/// can disturb or reset the other's files.
pub fn instance_home(
    home: &Path,
    xdg_data_home: Option<&Path>,
    product_folder: &str,
    instance_id: &str,
) -> PathBuf {
    let base = xdg_data_home
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            #[cfg(windows)]
            {
                std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData").join("Local"))
            }
            #[cfg(not(windows))]
            {
                home.join(".local/share")
            }
        });
    base.join(format!("{product_folder}-instances"))
        .join(instance_id)
}

/// Deterministic, non-zero RFC 4122 v5-formatted UUID for a renamed instance's
/// main macOS `WKWebsiteDataStore`.
///
/// Version nibble `5` guarantees it never collides with the random v4 UUIDs
/// generated for the default installation.
pub fn webview_store_uuid(instance_id: &str) -> uuid::Uuid {
    uuid::Uuid::from_bytes(derived_data_store_bytes(b"webview:main:v1", instance_id))
}

/// Deterministic, non-zero 16-byte identifier for a renamed instance's embedded
/// browser tabs (`WKWebsiteDataStore` on macOS), distinct from both the main
/// window store and the default installation's browser store.
pub fn browser_data_store_id(instance_id: &str) -> [u8; 16] {
    derived_data_store_bytes(b"webview:browser:v1", instance_id)
}

fn derived_data_store_bytes(domain: &[u8], instance_id: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    let flavor = crate::flavor::current();
    if flavor.installer.flavor_id != crate::flavor::AppFlavor::OSS.installer.flavor_id {
        hasher.update([0u8]);
        hasher.update(flavor.installer.bundle_id.as_bytes());
    }
    hasher.update([0u8]);
    hasher.update(instance_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

/// Returns a Unix domain socket path for `profile_home` (`RIVER_PILOT_HOME`) that is
/// guaranteed to stay within macOS's 104-byte `sockaddr_un.sun_path` limit
/// (`<= MACOS_SUN_PATH_MAX` bytes).
///
/// Uses `<profile_home>/run/<filename>` when it fits, and otherwise falls back
/// to a deterministic short socket path hashed from `profile_home` inside
/// `runtime_dir` (when provided and short enough) or `/tmp/river-pilot-run-<uid>`.
pub fn socket_path_for_profile(
    profile_home: &Path,
    filename: &str,
    kind: &str,
    runtime_dir: Option<&Path>,
    uid: u32,
) -> PathBuf {
    let preferred = profile_home.join("run").join(filename);
    if preferred.as_os_str().as_encoded_bytes().len() <= MACOS_SUN_PATH_MAX {
        return preferred;
    }
    short_socket_path(profile_home, kind, runtime_dir, uid)
}

/// Deterministic short socket path (`<dir>/<kind>-<16-hex-sha256>.sock`) keyed
/// by `profile_home`, always well under [`MACOS_SUN_PATH_MAX`] bytes.
pub fn short_socket_path(
    profile_home: &Path,
    kind: &str,
    runtime_dir: Option<&Path>,
    uid: u32,
) -> PathBuf {
    let digest = Sha256::digest(profile_home.as_os_str().as_encoded_bytes());
    let hash16 = hex::encode(&digest[..8]);
    let name = format!("{kind}-{hash16}.sock");
    if let Some(dir) = runtime_dir {
        let candidate = dir.join(&name);
        if candidate.as_os_str().as_encoded_bytes().len() <= MACOS_SUN_PATH_MAX {
            return candidate;
        }
    }
    private_tmp_runtime_dir(uid).join(name)
}

/// Per-user short runtime directory under `/tmp` used only when both
/// `<profile_home>/run/<socket>` and `XDG_RUNTIME_DIR` exceed or cannot hold
/// a short Unix domain socket path.
pub fn private_tmp_runtime_dir(uid: u32) -> PathBuf {
    let slug = crate::flavor::current().installer.slug;
    PathBuf::from(format!("/tmp/{slug}-run-{uid}"))
}

/// Detects whether the current desktop executable is running as a renamed
/// side-by-side instance.
///
/// Returns `None` when the bundle/AppImage/binary carries the default product
/// or binary name, or when running as a Cargo test binary or standalone daemon
/// / installer executable.
pub fn detect(input: &DetectInput<'_>) -> Option<Instance> {
    if input.macos {
        detect_macos(input)
    } else {
        detect_linux(input)
    }
}

fn detect_macos(input: &DetectInput<'_>) -> Option<Instance> {
    let cleaned_exe = normalize_lexical(input.exe);
    if is_cargo_artifact(&cleaned_exe) || is_auxiliary_binary(&cleaned_exe, input) {
        return None;
    }
    // Prefer argv0 if it points to the same executable through a symlinked
    // `.app` bundle (for example `/Applications/River Pilot Test.app -> River Pilot.app`).
    let bundle_path = argv0_if_same_exe(input)
        .and_then(|path| macos_bundle_path(&path))
        .or_else(|| macos_bundle_path(&cleaned_exe))
        .or_else(|| {
            fs_err::canonicalize(input.exe)
                .ok()
                .and_then(|path| macos_bundle_path(&path))
        })?;
    if is_cargo_artifact(&bundle_path) {
        return None;
    }
    let file_name = bundle_path.file_name()?.to_str()?;
    let stem = strip_suffix_ascii_case(file_name, ".app")?;
    if stem.is_empty() {
        return None;
    }
    if matches_default_macos_name(stem, input) {
        return None;
    }
    Some(Instance::from_display_name(stem))
}

fn detect_linux(input: &DetectInput<'_>) -> Option<Instance> {
    let cleaned_exe = normalize_lexical(input.exe);
    if is_cargo_artifact(&cleaned_exe) || is_auxiliary_binary(&cleaned_exe, input) {
        return None;
    }

    // 1. AppImage takes precedence on Linux when this executable actually runs
    //    inside the AppImage's `$APPDIR` (or when `$APPDIR` is absent). If
    //    `$APPDIR` is set and `exe` lives outside it, `$APPIMAGE` was inherited
    //    from a parent AppImage process and must be ignored.
    let appimage_applies = match input.appdir.filter(|value| !value.is_empty()) {
        Some(appdir) => {
            let norm_dir = normalize_lexical(Path::new(appdir));
            cleaned_exe.starts_with(&norm_dir)
                || fs_err::canonicalize(&cleaned_exe)
                    .ok()
                    .zip(fs_err::canonicalize(&norm_dir).ok())
                    .is_some_and(|(exe, dir)| exe.starts_with(&dir))
        }
        None => true,
    };
    if appimage_applies && let Some(appimage) = input.appimage.filter(|value| !value.is_empty()) {
        let name = Path::new(appimage).file_name()?.to_str()?;
        let stem = strip_suffix_ascii_case(name, ".appimage").unwrap_or(name);
        if stem.is_empty() || matches_default_linux_name(stem, input) {
            return None;
        }
        return Some(Instance::from_display_name(stem));
    }

    // 2. Symlinked binary invoked under a custom name (for example
    //    `~/Downloads/River-Pilot-Test -> /opt/river-pilot/river-pilot`).
    let resolved_argv0 = argv0_if_same_exe(input);
    if let Some(argv0_path) = resolved_argv0.as_ref()
        && !is_cargo_artifact(argv0_path)
        && !is_auxiliary_binary(argv0_path, input)
        && let Some(name) = argv0_path.file_name().and_then(OsStr::to_str)
    {
        let stem = strip_desktop_suffix(name);
        if !stem.is_empty() && !matches_default_linux_name(stem, input) {
            return Some(Instance::from_display_name(stem));
        }
    }

    // 3. Renamed desktop binary directly on disk.
    let exe_name = cleaned_exe.file_name()?.to_str()?;
    let exe_stem = strip_desktop_suffix(exe_name);
    if !exe_stem.is_empty() && !matches_default_linux_name(exe_stem, input) {
        return Some(Instance::from_display_name(exe_stem));
    }

    // 4. Default binary name inside a renamed Linux bundle directory
    //    (a directory containing `bundle.json`, such as `River Pilot Test/river-pilot`),
    //    preferring a symlinked bundle folder in `argv0` over canonical `exe`.
    let argv0_bundle_dir = resolved_argv0.as_deref().and_then(|path| {
        path.parent()
            .filter(|parent| parent.join("bundle.json").is_file())
            .map(Path::to_path_buf)
    });
    let bundle_dir = argv0_bundle_dir
        .as_deref()
        .or(input.linux_bundle_dir)
        .or_else(|| {
            cleaned_exe
                .parent()
                .filter(|parent| parent.join("bundle.json").is_file())
        })?;
    if is_cargo_artifact(bundle_dir) {
        return None;
    }
    let dir_name = bundle_dir.file_name()?.to_str()?;
    if dir_name.is_empty() || matches_default_linux_name(dir_name, input) {
        return None;
    }
    Some(Instance::from_display_name(dir_name))
}

/// Extracts `<...>/<Name>.app` from `<...>/<Name>.app/Contents/MacOS/<bin>`,
/// matching `Contents`, `MacOS`, and `.app` case-insensitively for macOS APFS.
fn macos_bundle_path(executable: &Path) -> Option<PathBuf> {
    let macos_dir = executable.parent()?;
    if !macos_dir
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case("macos")
    {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if !contents_dir
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case("contents")
    {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    let bundle_name = bundle_dir.file_name()?.to_str()?;
    strip_suffix_ascii_case(bundle_name, ".app")?;
    Some(bundle_dir.to_path_buf())
}

/// Resolves `input.argv0` (without following symlinks) only when it points to
/// the exact same canonical executable on disk as `input.exe`.
fn argv0_if_same_exe(input: &DetectInput<'_>) -> Option<PathBuf> {
    let raw = input.argv0.filter(|value| !value.is_empty())?;
    let raw_path = Path::new(raw);
    // Bare program names (no path separator) are resolved via PATH by the
    // shell, not an explicit renamed path on disk.
    if raw_path.components().count() <= 1 {
        return None;
    }
    let resolved = if raw_path.is_absolute() {
        normalize_lexical(raw_path)
    } else {
        normalize_lexical(&input.cwd?.join(raw_path))
    };
    let canonical_argv0 = fs_err::canonicalize(&resolved).ok()?;
    let canonical_exe = fs_err::canonicalize(input.exe).ok()?;
    (canonical_argv0 == canonical_exe).then_some(resolved)
}

/// Normalizes `.` and `..` components lexically without resolving symlinks.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `path` lies inside Cargo's `target/.../{deps,examples}/` output
/// folders (unit/integration test binaries and Cargo build artifacts).
fn is_cargo_artifact(path: &Path) -> bool {
    let mut saw_target = false;
    for component in path.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        let Some(name) = part.to_str() else {
            continue;
        };
        if name == "target" {
            saw_target = true;
        } else if saw_target && matches!(name, "deps" | "examples") {
            return true;
        }
    }
    false
}

/// Whether `path` is a standalone daemon or installer executable rather than
/// the desktop application.
fn is_auxiliary_binary(path: &Path, input: &DetectInput<'_>) -> bool {
    let Some(raw_name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let name = strip_suffix_ascii_case(raw_name, ".exe").unwrap_or(raw_name);
    let stem = input.default_binary_stem;
    name.eq_ignore_ascii_case(&format!("{stem}-daemon"))
        || name.eq_ignore_ascii_case(&format!("{stem}-dev-daemon"))
        || name.eq_ignore_ascii_case(&format!("{stem}-installer"))
}

fn strip_desktop_suffix(name: &str) -> &str {
    strip_suffix_ascii_case(name, ".appimage")
        .or_else(|| strip_suffix_ascii_case(name, ".exe"))
        .unwrap_or(name)
}

fn matches_default_macos_name(candidate: &str, input: &DetectInput<'_>) -> bool {
    let lower = candidate.to_lowercase();
    let defaults = [
        input.bundle_default_name,
        Some(input.default_product_name),
        Some(input.default_binary_stem),
    ];
    defaults
        .into_iter()
        .flatten()
        .filter(|name| !name.is_empty())
        .any(|default| lower == default.to_lowercase())
}

fn matches_default_linux_name(candidate: &str, input: &DetectInput<'_>) -> bool {
    let lower = candidate.to_lowercase();
    let desktop_stem = format!("{}-desktop", input.default_binary_stem);
    let defaults = [
        input.bundle_default_name,
        Some(input.default_product_name),
        Some(input.default_binary_stem),
        Some(desktop_stem.as_str()),
    ];
    defaults
        .into_iter()
        .flatten()
        .filter(|name| !name.is_empty())
        .any(|default| lower == default.to_lowercase())
}

fn strip_suffix_ascii_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    if text.len() < suffix.len() {
        return None;
    }
    let split = text.len() - suffix.len();
    if !text.is_char_boundary(split) {
        return None;
    }
    text[split..]
        .eq_ignore_ascii_case(suffix)
        .then_some(&text[..split])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installed daemon is named by the path `install.sh` gives it, as a
    /// shell reads it; any other copy by its bare name.
    #[test]
    fn the_daemon_is_named_as_a_shell_finds_it() {
        const NAME: &str = "river-pilot-daemon";
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let install = |data: &Path| {
            let builds = data.join("daemon");
            for build in ["old", "new"] {
                fs_err::create_dir_all(builds.join(build)).unwrap();
                fs_err::write(builds.join(build).join(NAME), "").unwrap();
            }
            builds.join("old").join(NAME)
        };
        let running = install(&home.join(".local/share/river-pilot"));
        // Nothing is named before `current` leads to a build.
        assert_eq!(installed_command(&running, &home, NAME), None);
        #[cfg(unix)]
        {
            let link = |running: &Path| {
                let builds = running.parent().unwrap().parent().unwrap();
                let current = builds.join("current");
                std::os::unix::fs::symlink(builds.join("new"), &current).unwrap();
                current.join(NAME)
            };
            let current = link(&running);
            // The build that runs was replaced by an update: `current` stands.
            let named = Some("~/.local/share/river-pilot/daemon/current/river-pilot-daemon".into());
            assert_eq!(installed_command(&running, &home, NAME), named);
            // A home folder reached through a link is still `~`.
            let linked = home.join("linked-home");
            std::os::unix::fs::symlink(&home, &linked).unwrap();
            assert_eq!(installed_command(&running, &linked, NAME), named);
            // A data directory elsewhere, or with a space, still runs.
            let elsewhere = Path::new("/nobody");
            assert_eq!(
                installed_command(&running, elsewhere, NAME),
                Some(current.display().to_string())
            );
            assert_eq!(
                installed_command(&running, Path::new("/"), NAME),
                Some(current.display().to_string())
            );
            let spaced = install(&home.join("my data"));
            link(&spaced);
            assert_eq!(
                installed_command(&spaced, &home, NAME).as_deref(),
                Some("~/'my data/daemon/current/river-pilot-daemon'")
            );
        }
        // A build from source, and this test, go by the bare name.
        let built = home.join("target/debug").join(NAME);
        assert_eq!(installed_command(&built, &home, NAME), None);
        assert_eq!(daemon_command().rsplit(' ').next(), Some(NAME));
        // Only the daemon itself has a command to name: not this test, nor
        // the app, whatever it bundles.
        assert_eq!(own_command(), None);
        assert!(is_daemon(&running, NAME));
        assert!(is_daemon(
            Path::new("/x/river-pilot-daemon (deleted)"),
            NAME
        ));
        for app in ["river-pilot", "river-pilot-daemon.exe"] {
            assert!(!is_daemon(&home.join(app), NAME), "{app}");
        }
    }

    #[test]
    fn a_command_carries_what_picked_its_daemon() {
        let named = |set: &[(&str, &str)]| {
            let env = |name: &str| {
                let found = set.iter().find(|(set, _)| *set == name);
                found.map(|(_, value)| value.into())
            };
            with_profile(env, "run it".into())
        };
        assert_eq!(named(&[]), "run it");
        assert_eq!(named(&[("RIVER_PILOT_HOME", "")]), "run it");
        assert_eq!(named(&[("PATH", "/bin")]), "run it");
        assert_eq!(
            named(&[("RIVER_PILOT_HOME", "/srv/b/"), ("RIVER_PILOT_DEV", "1")]),
            "RIVER_PILOT_DEV=1 RIVER_PILOT_HOME=/srv/b/ run it"
        );
        assert_eq!(
            named(&[
                ("RIVER_PILOT_DATA_DIR", "/srv/a b"),
                ("RIVER_PILOT_CONFIG_DIR", "/srv/bob's"),
                ("RIVER_PILOT_INSTANCE_HOME", "c"),
            ]),
            r"RIVER_PILOT_DATA_DIR='/srv/a b' RIVER_PILOT_CONFIG_DIR='/srv/bob'\''s' RIVER_PILOT_INSTANCE_HOME=c run it"
        );
    }

    fn macos_input<'a>(exe: &'a Path) -> DetectInput<'a> {
        DetectInput {
            macos: true,
            exe,
            argv0: None,
            cwd: None,
            appimage: None,
            appdir: None,
            default_product_name: "River Pilot",
            default_binary_stem: "river-pilot",
            bundle_default_name: Some("River Pilot"),
            linux_bundle_dir: None,
        }
    }

    fn linux_input<'a>(exe: &'a Path) -> DetectInput<'a> {
        DetectInput {
            macos: false,
            exe,
            argv0: None,
            cwd: None,
            appimage: None,
            appdir: None,
            default_product_name: "River Pilot",
            default_binary_stem: "river-pilot",
            bundle_default_name: None,
            linux_bundle_dir: None,
        }
    }

    #[test]
    fn macos_default_app_names_stay_default_case_insensitively() {
        let upper_app = format!(
            "/Applications/{}{}/Contents/MacOS/river-pilot",
            "RIVER PILOT", ".APP"
        );
        for path in [
            "/Applications/River Pilot.app/Contents/MacOS/river-pilot",
            "/Applications/river-pilot.app/Contents/MacOS/river-pilot",
            upper_app.as_str(),
            "/Users/ada/code/river-pilot/target/debug/bundle/macos/River Pilot.app/Contents/MacOS/river-pilot",
        ] {
            assert_eq!(detect(&macos_input(Path::new(path))), None, "{path}");
        }
    }

    #[test]
    fn macos_non_bundle_and_cargo_test_binaries_stay_default() {
        for path in [
            "/Users/ada/code/river-pilot/target/debug/river-pilot",
            "/Users/ada/code/river-pilot/target/debug/deps/river-pilot-0123456789abcdef",
            "/Users/ada/code/river-pilot/target/debug/deps/River Pilot Test.app/Contents/MacOS/river-pilot",
            "/Applications/River Pilot Test.app/Contents/MacOS/river-pilot-daemon",
            "/Applications/River Pilot Test.app/Contents/MacOS/river-pilot-installer",
            "/usr/local/bin/river-pilot-daemon",
            "/Users/ada/Downloads/River-Pilot-Test",
        ] {
            assert_eq!(detect(&macos_input(Path::new(path))), None, "{path}");
        }
    }

    #[test]
    fn macos_renamed_app_bundles_are_detected_from_disk_bundle_name() {
        let detected = detect(&macos_input(Path::new(
            "/Applications/River Pilot Test.app/Contents/MacOS/river-pilot",
        )))
        .expect("renamed app");
        assert_eq!(detected.display_name, "River Pilot Test");
        assert!(
            detected.id.starts_with("river-pilot-test-"),
            "{}",
            detected.id
        );
        assert_eq!(detected.id.len(), "river-pilot-test-".len() + HASH_HEX_LEN);

        // Dots inside the app name (for example version numbers) stay intact.
        let versioned = detect(&macos_input(Path::new(
            "/Applications/River Pilot 1.2.app/Contents/MacOS/river-pilot",
        )))
        .expect("versioned renamed app");
        assert_eq!(versioned.display_name, "River Pilot 1.2");
    }

    #[test]
    fn macos_renamed_product_name_uses_metadata_not_hardcoded_river_pilot() {
        let input = DetectInput {
            macos: true,
            exe: Path::new("/Applications/Compass.app/Contents/MacOS/compass"),
            argv0: None,
            cwd: None,
            appimage: None,
            appdir: None,
            default_product_name: "Compass",
            default_binary_stem: "compass",
            bundle_default_name: Some("Compass"),
            linux_bundle_dir: None,
        };
        assert_eq!(detect(&input), None, "default product name is not renamed");

        let renamed = DetectInput {
            exe: Path::new("/Applications/Compass Staging.app/Contents/MacOS/compass"),
            ..input
        };
        let detected = detect(&renamed).expect("renamed product");
        assert_eq!(detected.display_name, "Compass Staging");
        assert!(detected.id.starts_with("compass-staging-"));
    }

    #[cfg(unix)]
    #[test]
    fn macos_symlinked_app_bundle_preserves_symlink_name() {
        let dir = tempfile::tempdir().unwrap();
        let real_app = dir.path().join("River Pilot.app");
        let real_bin = real_app.join("Contents/MacOS/river-pilot");
        fs_err::create_dir_all(real_bin.parent().unwrap()).unwrap();
        fs_err::write(&real_bin, b"").unwrap();

        let link_app = dir.path().join("River Pilot Symlink.app");
        std::os::unix::fs::symlink(&real_app, &link_app).unwrap();
        let argv0 = link_app.join("Contents/MacOS/river-pilot");

        let input = DetectInput {
            argv0: Some(argv0.as_os_str()),
            cwd: Some(dir.path()),
            ..macos_input(&real_bin)
        };
        let detected = detect(&input).expect("symlinked .app detected");
        assert_eq!(detected.display_name, "River Pilot Symlink");
    }

    #[test]
    fn linux_appimage_and_binary_and_bundle_detection() {
        // Default AppImage stays default.
        assert_eq!(
            detect(&DetectInput {
                appimage: Some(OsStr::new("/home/ada/Downloads/River-Pilot.AppImage")),
                ..linux_input(Path::new("/tmp/.mount_RiverPilot/usr/bin/river-pilot"))
            }),
            None
        );
        // Renamed AppImage is detected from $APPIMAGE stem.
        let appimage = detect(&DetectInput {
            appimage: Some(OsStr::new("/home/ada/Downloads/River-Pilot-1.AppImage")),
            ..linux_input(Path::new("/tmp/.mount_RiverPilot/usr/bin/river-pilot"))
        })
        .expect("renamed AppImage");
        assert_eq!(appimage.display_name, "River-Pilot-1");

        // Default Linux binaries, dev builds, Cargo tests, and standalone daemon stay default.
        for path in [
            "/home/ada/code/river-pilot/target/debug/river-pilot",
            "/home/ada/code/river-pilot/target/debug/river-pilot-desktop",
            "/home/ada/code/river-pilot/target/debug/deps/river-pilot-0123456789abcdef",
            "/home/ada/code/river-pilot/target/release/examples/river-pilot-demo",
            "/home/ada/.local/share/river-pilot/daemon/current/river-pilot-daemon",
            "/home/ada/.local/bin/river-pilot-installer",
        ] {
            assert_eq!(detect(&linux_input(Path::new(path))), None, "{path}");
        }

        // Renamed standalone desktop binary is detected.
        let renamed_bin = detect(&linux_input(Path::new(
            "/home/ada/Downloads/River Pilot Test",
        )))
        .expect("renamed bin");
        assert_eq!(renamed_bin.display_name, "River Pilot Test");

        // Renamed Linux bundle directory containing bundle.json is detected.
        let dir = tempfile::tempdir().unwrap();
        let default_bundle = dir.path().join("River Pilot");
        fs_err::create_dir_all(&default_bundle).unwrap();
        fs_err::write(default_bundle.join("bundle.json"), "{}").unwrap();
        assert_eq!(
            detect(&linux_input(&default_bundle.join("river-pilot"))),
            None
        );

        let renamed_bundle = dir.path().join("River Pilot Sandbox");
        fs_err::create_dir_all(&renamed_bundle).unwrap();
        fs_err::write(renamed_bundle.join("bundle.json"), "{}").unwrap();
        let detected =
            detect(&linux_input(&renamed_bundle.join("river-pilot"))).expect("renamed bundle");
        assert_eq!(detected.display_name, "River Pilot Sandbox");
    }

    #[test]
    fn windows_exe_and_portable_bundle_detection() {
        let product_exe = format!(
            "/Users/ada/AppData/Local/River Pilot/{}{}",
            "River Pilot", ".exe"
        );
        // Default Windows binaries (including case variants) and auxiliary binaries stay default.
        for path in [
            "/Users/ada/AppData/Local/River Pilot/river-pilot.exe",
            "/Users/ada/AppData/Local/River Pilot/RIVER-PILOT.EXE",
            product_exe.as_str(),
            "/Users/ada/AppData/Local/River Pilot/river-pilot-desktop.exe",
            "/Users/ada/AppData/Local/River Pilot/river-pilot-daemon.exe",
            "/Users/ada/AppData/Local/River Pilot/river-pilot-installer.exe",
        ] {
            assert_eq!(detect(&linux_input(Path::new(path))), None, "{path}");
        }

        // Renamed Windows executable strips `.exe` and isolates under its display name.
        let renamed = detect(&linux_input(Path::new(
            "/Users/ada/Downloads/River Pilot Test.exe",
        )))
        .expect("renamed Windows exe");
        assert_eq!(renamed.display_name, "River Pilot Test");

        // Renamed Windows portable bundle folder (`River Pilot Test/river-pilot.exe` + `bundle.json`)
        // detects the folder name rather than colliding on `river-pilot.exe`.
        let dir = tempfile::tempdir().unwrap();
        let default_bundle = dir.path().join("River Pilot");
        fs_err::create_dir_all(&default_bundle).unwrap();
        fs_err::write(default_bundle.join("bundle.json"), "{}").unwrap();
        assert_eq!(
            detect(&linux_input(&default_bundle.join("river-pilot.exe"))),
            None
        );

        let renamed_bundle = dir.path().join("River Pilot Test");
        fs_err::create_dir_all(&renamed_bundle).unwrap();
        fs_err::write(renamed_bundle.join("bundle.json"), "{}").unwrap();
        let detected = detect(&linux_input(&renamed_bundle.join("river-pilot.exe")))
            .expect("renamed Windows portable bundle");
        assert_eq!(detected.display_name, "River Pilot Test");
    }

    #[cfg(unix)]
    #[test]
    fn linux_symlinked_binary_preserves_symlink_name() {
        let dir = tempfile::tempdir().unwrap();
        let real_bin = dir.path().join("river-pilot");
        fs_err::write(&real_bin, b"").unwrap();
        let link_bin = dir.path().join("River-Pilot-Link");
        std::os::unix::fs::symlink(&real_bin, &link_bin).unwrap();

        let input = DetectInput {
            argv0: Some(link_bin.as_os_str()),
            cwd: Some(dir.path()),
            ..linux_input(&real_bin)
        };
        let detected = detect(&input).expect("symlinked Linux binary");
        assert_eq!(detected.display_name, "River-Pilot-Link");

        // Symlinked Linux bundle folder (`River-Pilot-Bundle-Link/river-pilot` -> `River Pilot/river-pilot`)
        // preserves the symlinked folder name. Use a nested subfolder so `River Pilot`
        // does not collide with `river-pilot` on case-insensitive macOS APFS.
        let bundles = dir.path().join("bundles");
        let real_bundle = bundles.join("River Pilot");
        fs_err::create_dir_all(&real_bundle).unwrap();
        fs_err::write(real_bundle.join("bundle.json"), "{}").unwrap();
        let real_bundle_bin = real_bundle.join("river-pilot");
        fs_err::write(&real_bundle_bin, b"").unwrap();
        let link_bundle = bundles.join("River-Pilot-Bundle-Link");
        std::os::unix::fs::symlink(&real_bundle, &link_bundle).unwrap();
        let bundle_detected = detect(&DetectInput {
            argv0: Some(link_bundle.join("river-pilot").as_os_str()),
            cwd: Some(&bundles),
            linux_bundle_dir: Some(&real_bundle),
            ..linux_input(&real_bundle_bin)
        })
        .expect("symlinked Linux bundle dir");
        assert_eq!(bundle_detected.display_name, "River-Pilot-Bundle-Link");
    }

    #[test]
    fn linux_inherited_appimage_is_ignored_outside_appdir_and_for_cargo_artifacts() {
        assert_eq!(
            detect(&DetectInput {
                appimage: Some(OsStr::new("/home/ada/Downloads/River-Pilot-1.AppImage")),
                appdir: Some(OsStr::new("/tmp/.mount_RiverPilot")),
                ..linux_input(Path::new(
                    "/home/ada/code/river-pilot/target/debug/deps/river-pilot-0123456789abcdef"
                ))
            }),
            None
        );
        assert_eq!(
            detect(&DetectInput {
                appimage: Some(OsStr::new("/home/ada/Downloads/River-Pilot-1.AppImage")),
                appdir: Some(OsStr::new("/tmp/.mount_RiverPilot")),
                ..linux_input(Path::new("/opt/river-pilot/river-pilot"))
            }),
            None
        );
        let renamed = detect(&DetectInput {
            appimage: Some(OsStr::new("/home/ada/Downloads/River-Pilot.AppImage")),
            appdir: Some(OsStr::new("/tmp/.mount_RiverPilot")),
            ..linux_input(Path::new("/home/ada/examples/River Pilot Test"))
        })
        .expect("renamed binary outside APPDIR and outside target/examples");
        assert_eq!(renamed.display_name, "River Pilot Test");
    }

    #[test]
    fn instance_ids_are_deterministic_safe_and_collision_free() {
        let space = derive_id("River Pilot 1");
        let dash = derive_id("River-Pilot-1");
        assert_ne!(
            space, dash,
            "River Pilot 1 and River-Pilot-1 must not collide"
        );
        assert!(space.starts_with("river-pilot-1-"), "{space}");
        assert!(dash.starts_with("river-pilot-1-"), "{dash}");
        assert_eq!(space, derive_id("River Pilot 1"));

        let upper = derive_id("River Pilot Test");
        let lower = derive_id("river-pilot test");
        assert_ne!(upper, lower, "case differences must not collide");

        let emoji_a = derive_id("🚀✨");
        let emoji_b = derive_id("🔥🌙");
        assert!(emoji_a.starts_with("instance-"), "{emoji_a}");
        assert_ne!(emoji_a, emoji_b);

        let unicode = derive_id("River Pilot Café 日本語!");
        assert!(unicode.starts_with("river-pilot-caf-"), "{unicode}");

        let long_name = "River Pilot ".to_owned() + &"VeryLongInstanceNameSegment".repeat(6);
        assert!(long_name.len() > 150);
        let long_id = derive_id(&long_name);
        assert!(
            long_id.len() <= MAX_SLUG_LEN + 1 + HASH_HEX_LEN,
            "{long_id} ({} bytes)",
            long_id.len()
        );
        for id in [&space, &dash, &upper, &lower, &emoji_a, &unicode, &long_id] {
            assert!(
                crate::provider::valid_id(id),
                "{id} must be filesystem- and identifier-safe"
            );
        }
    }

    #[test]
    fn socket_paths_always_stay_well_under_macos_sun_path_limit() {
        let short_profile = Path::new("/tmp/p1");
        assert_eq!(
            socket_path_for_profile(short_profile, "daemon.sock", "d", None, 501),
            PathBuf::from("/tmp/p1/run/daemon.sock")
        );

        let long_home = PathBuf::from(format!("/Users/{}/nested/home", "a".repeat(64)));
        let long_name = "River Pilot ".to_owned() + &"ExtremelyLongRenamedBundleName".repeat(5);
        assert!(long_name.len() > 120);
        let id = derive_id(&long_name);
        let profile = instance_home(&long_home, None, "river-pilot", &id);
        let daemon_sock = socket_path_for_profile(&profile, "daemon.sock", "d", None, 501);
        let si_sock = socket_path_for_profile(&profile, "si.sock", "s", None, 501);
        assert!(
            daemon_sock.as_os_str().as_encoded_bytes().len() <= MACOS_SUN_PATH_MAX,
            "daemon socket too long: {} ({} bytes)",
            daemon_sock.display(),
            daemon_sock.as_os_str().as_encoded_bytes().len()
        );
        assert!(
            si_sock.as_os_str().as_encoded_bytes().len() <= MACOS_SUN_PATH_MAX,
            "single-instance socket too long: {} ({} bytes)",
            si_sock.display(),
            si_sock.as_os_str().as_encoded_bytes().len()
        );
        assert_ne!(daemon_sock, si_sock);

        // Two long profiles for River Pilot 1 vs River-Pilot-1 never collide on short sockets either.
        let p1 = instance_home(&long_home, None, "river-pilot", &derive_id("River Pilot 1"));
        let p2 = instance_home(&long_home, None, "river-pilot", &derive_id("River-Pilot-1"));
        assert_ne!(
            socket_path_for_profile(&p1, "daemon.sock", "d", None, 501),
            socket_path_for_profile(&p2, "daemon.sock", "d", None, 501),
        );
    }

    #[test]
    fn webview_and_browser_store_ids_are_deterministic_and_distinct() {
        let id_a = derive_id("River Pilot 1");
        let id_b = derive_id("River-Pilot-1");
        let main_a = webview_store_uuid(&id_a);
        let main_b = webview_store_uuid(&id_b);
        let browser_a = browser_data_store_id(&id_a);
        let browser_b = browser_data_store_id(&id_b);

        assert_eq!(main_a, webview_store_uuid(&id_a));
        assert_eq!(main_a.get_version_num(), 5);
        assert_ne!(main_a, uuid::Uuid::nil());
        assert_ne!(main_a, main_b);
        assert_ne!(*main_a.as_bytes(), browser_a);
        assert_ne!(browser_a, browser_b);
        assert_ne!(browser_a, *b"river-pilot-web\0");
        assert_ne!(browser_a, [0u8; 16]);
    }
}
