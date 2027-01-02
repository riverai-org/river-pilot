use std::{
    ffi::OsString,
    fmt,
    io::Write,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tracing::error;

/// Where the installer keeps its state. Fixed under `$HOME` rather than
/// `$XDG_STATE_HOME` so the app, a terminal, and launchd or systemd always
/// agree.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub home: PathBuf,
    /// The installer the hourly heal runs.
    installer: PathBuf,
    /// The renamed copy these paths belong to ([`Paths::instance`]).
    instance: Option<PathBuf>,
}

impl Paths {
    /// The app's installer paths for this machine's `$HOME`
    /// ([`Paths::app`]). On a Mac whose state for this app is still in the
    /// folder River Pilot apps shared (`Paths::new`), those, until its next
    /// launch's `adopt` moves it (`install::adopt_shared_state`): an update
    /// from a build that kept it there is still settling against it.
    pub fn from_env() -> Result<Self> {
        Ok(Self::app_in_use(home()?))
    }

    /// The app's installer paths under `home` as `from_env` finds them:
    /// its own, or on a Mac the folder River Pilot apps shared while this app's
    /// state is still there. What keeps another process (the daemon's
    /// automatic-update setting) on the state this app's installer uses.
    pub fn app_in_use(home: PathBuf) -> Self {
        let own = Self::app(home.clone());
        if cfg!(target_os = "macos") && !own.state().exists() {
            let shared = Self::new(home);
            if shared.root != own.root && shared_state_is_ours(&shared) {
                return shared;
            }
        }
        own
    }

    /// The Linux daemon's installer paths for this machine's `$HOME`.
    pub fn daemon_from_env() -> Result<Self> {
        Ok(Self::new(home()?))
    }

    /// The Linux daemon's paths: state under
    /// `~/.local/state/river-pilot/installer`, the installer in `~/.local/bin`.
    /// Every macOS app kept its state here too before each app kept its
    /// own ([`Paths::app`]); `install::adopt_shared_state` moves this one's
    /// out.
    pub fn new(home: PathBuf) -> Self {
        let flavor = crate::flavor::current();
        Self {
            root: home
                .join(".local/state")
                .join(flavor.slug)
                .join("installer"),
            installer: home.join(".local/bin").join(flavor.installer_name),
            home,
            instance: None,
        }
    }

    /// The paths of the renamed copy of the app at `app`, whose own profile
    /// is `profile` (`river_pilot_core::instance`), for this machine's
    /// `$HOME`.
    pub fn instance_from_env(profile: &Path, app: &Path) -> Result<Self> {
        Ok(Self::instance(home()?, profile, app))
    }

    /// `instance_from_env`, under `home`. Everything is inside the copy's
    /// profile, in a folder for the place the copy sits, so it shares no
    /// state, lock, health or staging with the main app, with a copy of
    /// another name, or with one of its own name elsewhere. A copy updates
    /// only while it runs: it has no agents and no promoted installer.
    pub fn instance(home: PathBuf, profile: &Path, app: &Path) -> Self {
        let root = profile.join("installer").join(staging_slot_key(app));
        Self {
            installer: root.join(crate::flavor::current().installer_name),
            root,
            home,
            instance: Some(app.to_owned()),
        }
    }

    pub fn is_instance(&self) -> bool {
        self.instance.is_some()
    }

    /// The app's paths, scoped to the active flavor's slug and bundle identifier
    /// so open-source and internal distributions never share installer state.
    pub fn app(home: PathBuf) -> Self {
        let flavor = crate::flavor::current();
        if cfg!(target_os = "macos") {
            return Self {
                root: home
                    .join(".local/state")
                    .join(flavor.slug)
                    .join(format!("installer-{}", flavor.bundle_id)),
                installer: home
                    .join(".local/bin")
                    .join(format!("{}-{}", flavor.installer_name, flavor.bundle_id)),
                home,
                instance: None,
            };
        }
        if cfg!(target_os = "windows") {
            let local_app_data = windows_local_app_data(&home);
            let root = local_app_data.join(flavor.slug).join("installer");
            return Self {
                // Keep the promoted installer binary outside `default_app()` (`River Pilot\`)
                // so Windows does not reject renaming `River Pilot\` with ERROR_ACCESS_DENIED
                // while `river-pilot-installer.exe apply` is executing.
                installer: root.join(format!("{}.exe", flavor.installer_name)),
                root,
                home,
                instance: None,
            };
        }
        Self {
            root: home
                .join(".local/state")
                .join(flavor.slug)
                .join("desktop-installer"),
            installer: home
                .join(".local/lib")
                .join(flavor.slug)
                .join(flavor.installer_name),
            home,
            instance: None,
        }
    }

    pub fn state(&self) -> PathBuf {
        self.root.join("state.json")
    }

    pub fn health(&self) -> PathBuf {
        self.root.join("health.json")
    }

    /// Held while a launch's health is read to settle an activation, and
    /// while a launch marks itself healthy (`HealthLock`).
    pub fn health_lock(&self) -> PathBuf {
        self.root.join("health.lock")
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("installer.log")
    }

    pub fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }

    /// Private directory holding per-app update staging/rollback slots when
    /// it shares a filesystem and mount with the installed app.
    pub fn staging_root(&self) -> PathBuf {
        self.root.join("staging")
    }

    /// The primary staging path for `app` inside this installer's state
    /// directory: `<root>/staging/<slot_key>/<River Pilot.app|River Pilot>`.
    pub fn primary_staging(&self, app: &Path) -> PathBuf {
        self.staging_root()
            .join(staging_slot_key(app))
            .join(staging_bundle_name())
    }

    /// The preferred staging path for `app`: [`Paths::primary_staging`] when
    /// [`Paths::staging_root`] and `app`'s parent share the same filesystem
    /// and mount (so atomic `RENAME_SWAP` succeeds without `EXDEV`), else the
    /// hidden dotfile sibling [`hidden_sibling_staging`] beside `app`.
    pub fn staging(&self, app: &Path) -> PathBuf {
        if self.uses_primary_staging(app) {
            self.primary_staging(app)
        } else {
            hidden_sibling_staging(app)
        }
    }

    fn uses_primary_staging(&self, app: &Path) -> bool {
        let app_parent = app
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(app);
        same_filesystem(&self.staging_root(), app_parent)
    }

    /// Every same-filesystem staging path where a staged or displaced bundle
    /// for `app` may sit, in lookup priority order: [`Paths::primary_staging`]
    /// when it shares a filesystem and mount with `app`, then the hidden
    /// dotfile sibling, then the legacy visible `<app>.update` sibling written
    /// by older installers.
    pub fn staging_candidates(&self, app: &Path) -> Vec<PathBuf> {
        let mut candidates = Vec::with_capacity(4);
        if self.uses_primary_staging(app) {
            candidates.push(self.primary_staging(app));
        }
        candidates.push(hidden_sibling_staging(app));
        candidates.push(legacy_staging(app));
        #[cfg(not(unix))]
        if let Ok(backup) = crate::bundle::swap_backup_path(app) {
            candidates.push(backup);
        }
        candidates
    }

    /// Locates a staging/rollback bundle for `app` carrying `build` and this
    /// app's bundle identifier across [`Paths::staging_candidates`].
    pub fn find_staged(&self, app: &Path, build: &BuildId) -> Option<PathBuf> {
        self.staging_candidates(app).into_iter().find(|candidate| {
            crate::bundle::installed(candidate).as_ref() == Some(build)
                && crate::bundle::foreign(candidate).is_none()
        })
    }

    pub fn installer(&self) -> PathBuf {
        self.installer.clone()
    }

    /// Where the app installs when the state names no path: the macOS
    /// `/Applications/River Pilot.app`, Windows `%LOCALAPPDATA%\River Pilot`,
    /// or on Linux `~/.local/lib/river-pilot/River Pilot`. A renamed copy
    /// has only its own path.
    pub fn default_app(&self) -> PathBuf {
        if let Some(app) = &self.instance {
            return app.clone();
        }
        let flavor = crate::flavor::current();
        if cfg!(target_os = "macos") {
            PathBuf::from("/Applications").join(flavor.macos_app_name)
        } else if cfg!(target_os = "windows") {
            windows_local_app_data(&self.home).join(flavor.product_name)
        } else {
            self.home
                .join(".local/lib")
                .join(flavor.slug)
                .join(flavor.product_name)
        }
    }

    pub fn launch_agent(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", crate::agent::label()))
    }

    pub fn daemon_root(&self) -> PathBuf {
        if cfg!(target_os = "windows") {
            return windows_local_app_data(&self.home)
                .join(crate::flavor::current().slug)
                .join("daemon");
        }
        self.home
            .join(".local/share")
            .join(crate::flavor::current().slug)
            .join("daemon")
    }

    pub fn systemd_unit(&self, name: &str) -> PathBuf {
        self.home.join(".config/systemd/user").join(name)
    }
}

/// Whether the state in `shared`, the folder every River Pilot app on a Mac kept
/// its installer state in before each kept its own, is this app's: the app
/// it records, or the default one when it records none, carries this
/// build's bundle identifier, and the build there is one this state
/// recorded installing (`installed`, or either side of an update in
/// flight). An older River Pilot under another identifier that this app was
/// installed over leaves a state naming the same path, whose builds are
/// that app's ([`shared_state_is_replaced`]): it is never taken for this
/// one's. Read only: another app's state there, or one that does not read,
/// is never touched.
pub fn shared_state_is_ours(shared: &Paths) -> bool {
    let Ok(text) = read_to_string(&shared.state()) else {
        return false;
    };
    let Ok(state) = serde_json::from_str::<State>(&text) else {
        return false;
    };
    let app = state.app.clone().unwrap_or_else(|| shared.default_app());
    crate::bundle::identifier(&app).as_deref() == Some(crate::bundle::bundle_id())
        && records_build_at(&state, &app)
}

/// Whether the build in the bundle at `app` is one `state` recorded
/// installing there.
fn records_build_at(state: &State, app: &Path) -> bool {
    let Some(there) = crate::bundle::installed(app) else {
        return false;
    };
    state.installed.as_ref().map(|build| &build.id) == Some(&there)
        || state
            .transaction
            .as_ref()
            .is_some_and(|transaction| transaction.to.id == there || transaction.from.id == there)
}

/// Whether the installer state in `shared` belongs to another app that
/// this one was installed over: an older River Pilot under another bundle
/// identifier, replaced by this one at its path in Finder. Its state (or,
/// with only its installer left, the default one its next run would start
/// from) names a path that now holds this app's bundle, but none of the
/// builds it records is the one there. That app's installer would take
/// this bundle for a damaged copy of its own and reinstall its own app
/// over it (`install::retire_replaced`).
pub fn shared_state_is_replaced(shared: &Paths) -> bool {
    replaced_with_default(shared, &shared.default_app())
}

/// `shared_state_is_replaced`, with `default` the app a state naming none
/// stands for.
pub(crate) fn replaced_with_default(shared: &Paths, default: &Path) -> bool {
    let state = match read_to_string(&shared.state()) {
        Ok(text) => match serde_json::from_str::<State>(&text) {
            Ok(state) => state,
            Err(_) => return false,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !shared.installer().is_file() {
                return false;
            }
            State::default()
        }
        Err(_) => return false,
    };
    let app = state.app.clone().unwrap_or_else(|| default.to_owned());
    crate::bundle::identifier(&app).as_deref() == Some(crate::bundle::bundle_id())
        && !records_build_at(&state, &app)
}

fn windows_local_app_data(home: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(current_home) = self::home()
            && crate::bundle::windows_paths_equal(home, &current_home)
            && let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())
        {
            return PathBuf::from(local);
        }
    }
    home.join("AppData").join("Local")
}

fn home() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Ok(PathBuf::from(combined));
        }
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .context("HOME is required to locate the River Pilot installer state")
}

/// What the installer manages: the desktop app (macOS, Linux, or Windows) or
/// the daemon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    App,
    Daemon,
}

impl Target {
    /// The key of this target's archive in a release manifest's `platforms`.
    pub fn platform(self) -> &'static str {
        match self {
            Self::App if cfg!(target_os = "macos") => "darwin-aarch64",
            Self::App if cfg!(all(target_os = "windows", target_arch = "x86_64")) => {
                "windows-x86_64"
            }
            Self::App if cfg!(all(target_os = "windows", target_arch = "aarch64")) => {
                "windows-aarch64"
            }
            Self::App if cfg!(target_arch = "x86_64") => "linux-desktop-x86_64",
            Self::App => "linux-desktop-aarch64",
            Self::Daemon if cfg!(all(target_os = "windows", target_arch = "x86_64")) => {
                "windows-x86_64"
            }
            Self::Daemon if cfg!(all(target_os = "windows", target_arch = "aarch64")) => {
                "windows-aarch64"
            }
            Self::Daemon if cfg!(target_arch = "x86_64") => "linux-x86_64",
            Self::Daemon => "linux-aarch64",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    #[default]
    Release,
    Main,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Main => "main",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "release" => Ok(Self::Release),
            "main" => Ok(Self::Main),
            _ => bail!("Unknown River Pilot update channel {name:?}; expected release or main"),
        }
    }

    pub fn pointer_tag(self) -> String {
        let flavor = crate::flavor::current();
        match self {
            Self::Release => flavor.release_pointer_tag(),
            Self::Main => flavor.main_pointer_tag(),
        }
    }
}

/// A published build: `YYMMDD-COMMIT8`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BuildId(String);

impl BuildId {
    pub fn parse(id: &str) -> Result<Self> {
        let bytes = id.as_bytes();
        ensure!(
            bytes.len() == 15
                && bytes[6] == b'-'
                && bytes[..6].iter().all(u8::is_ascii_digit)
                && bytes[7..]
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)),
            "Invalid River Pilot build ID {id:?}; expected YYMMDD-COMMIT8"
        );
        Ok(Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The day the build was made, `YYMMDD`.
    pub fn date(&self) -> &str {
        &self.0[..6]
    }

    /// The commit it was built from, abbreviated to eight hex digits.
    pub fn commit(&self) -> &str {
        &self.0[7..]
    }
}

impl TryFrom<String> for BuildId {
    type Error = anyhow::Error;

    fn try_from(id: String) -> Result<Self> {
        Self::parse(&id)
    }
}

impl From<BuildId> for String {
    fn from(id: BuildId) -> Self {
        id.0
    }
}

impl fmt::Display for BuildId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub id: BuildId,
    pub channel: Channel,
}

impl Build {
    /// Parses a signed build's version, `0.0.0+<id>` or `0.0.0+<id>.main`.
    pub fn from_version(version: &str) -> Result<Self> {
        let id = version
            .strip_prefix("0.0.0+")
            .with_context(|| format!("River Pilot version {version:?} is not a signed build"))?;
        let (id, channel) = match id.strip_suffix(".main") {
            Some(id) => (id, Channel::Main),
            None => (id, Channel::Release),
        };
        Ok(Self {
            id: BuildId::parse(id)?,
            channel,
        })
    }

    pub fn version(&self) -> String {
        match self.channel {
            Channel::Release => format!("0.0.0+{}", self.id),
            Channel::Main => format!("0.0.0+{}.main", self.id),
        }
    }
}

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.id, self.channel.name())
    }
}

/// The installer's durable state. Unknown fields written by newer installers
/// survive a round trip through older ones.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    pub channel: Option<Channel>,
    pub app: Option<PathBuf>,
    pub disabled: bool,
    /// `disabled` was set by Settings → Privacy's automatic-update switch
    /// (`disable --by setting`), which may enable it again; a pin set any
    /// other way (`disable` by hand) stays until `enable`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled_by_setting: bool,
    pub installed: Option<Build>,
    pub staged: Option<Staged>,
    pub rejected: Vec<BuildId>,
    pub transaction: Option<Transaction>,
    pub activation: Option<Activation>,
    /// The daemon build the last rollback restored away from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rolled_back: Option<BuildId>,
    /// When heal last restarted the daemon under running agent turns, to
    /// move it to another build, in seconds since the epoch: the next
    /// restart under running turns waits six hours from it. An upgrade at a
    /// moment no turn runs leaves it alone. Installers from before kept the
    /// time of any upgrade here; read either way, it only ever holds a
    /// restart under running turns longer.
    pub upgraded: Option<u64>,
    /// Why heal left the daemon on its build at its last check.
    pub upgrade: Option<Upgrade>,
    /// The daemon build whose installer heal last promoted to `Paths::installer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<BuildId>,
    /// A daemon build that stayed up whose installer heal has not promoted yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promote: Option<Build>,
    /// Since when an update has waited over the installed app build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
    /// The channel's app build the last check left alone because it is
    /// older than the installed one (`install::stage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<Behind>,
    /// The user's confirmation, in the update dialog, of going back to an
    /// older app build (`stage --back`, the only thing that writes it):
    /// activation installs an older build only when this names exactly it
    /// and the build installed now. Cleared once it is installed, when the
    /// user cancels it or switches channel, and when a check finds the
    /// channel publishing another build or stages a newer one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_back: Option<GoBack>,
    /// Why heal's last channel check failed, for the window to show;
    /// cleared by the next check that succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_check: Option<String>,
    pub error: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl State {
    pub fn app(&self) -> PathBuf {
        self.app
            .clone()
            .unwrap_or_else(|| Paths::app(home().unwrap_or_default()).default_app())
    }
}

const MAX_SLOT_SLUG_LEN: usize = 24;

/// Canonical archive root name inside a staging slot (`River Pilot.app` on macOS,
/// `River Pilot` on Linux), independent of what the installed app copy is named.
pub(crate) fn staging_bundle_name() -> &'static str {
    let flavor = crate::flavor::current();
    if cfg!(target_os = "macos") {
        flavor.macos_app_name
    } else {
        flavor.product_name
    }
}

/// The hidden dotfile slot beside `app` used when [`Paths::staging_root`]
/// lives on a different filesystem or mount than `app`:
/// `.<app>.update/<River Pilot.app|River Pilot>`.
pub fn hidden_sibling_staging(app: &Path) -> PathBuf {
    let mut slot = OsString::from(".");
    slot.push(app.file_name().unwrap_or_default());
    slot.push(".update");
    app.with_file_name(slot).join(staging_bundle_name())
}

/// The legacy visible slot beside `app` written by older installers:
/// `<app>.update/<River Pilot.app|River Pilot>`. Kept read-only for cross-version
/// upgrade/rollback compatibility and cleaned up once no longer needed.
pub fn legacy_staging(app: &Path) -> PathBuf {
    let mut slot = app.file_name().unwrap_or_default().to_owned();
    slot.push(".update");
    app.with_file_name(slot).join(staging_bundle_name())
}

/// All staging slot parent directories that may hold a swapped-out build of
/// `app` under `home` (if known): the primary slot under `Paths::app(home)`
/// (and on macOS `Paths::new(home)` for state not yet moved out of the legacy
/// shared installer folder), the cross-volume hidden dotfile sibling, and the
/// legacy visible `<app>.update` sibling.
pub fn staging_slots_for_app(app: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut slots = Vec::with_capacity(4);
    if let Some(home) = home {
        let app_paths = Paths::app(home.to_owned());
        if let Some(slot) = app_paths.primary_staging(app).parent() {
            slots.push(slot.to_owned());
        }
        if cfg!(target_os = "macos") {
            let shared = Paths::new(home.to_owned());
            if shared.root != app_paths.root
                && let Some(slot) = shared.primary_staging(app).parent()
            {
                slots.push(slot.to_owned());
            }
        }
    }
    if let Some(slot) = hidden_sibling_staging(app).parent() {
        slots.push(slot.to_owned());
    }
    if let Some(slot) = legacy_staging(app).parent() {
        slots.push(slot.to_owned());
    }
    slots
}

/// Whether `other` lies inside `app` or inside any staging/rollback slot for
/// `app` (primary under `home`, cross-volume hidden sibling, or legacy
/// visible `<app>.update` sibling).
pub fn is_in_bundle_or_staging(other: &Path, app: &Path, home: Option<&Path>) -> bool {
    if other.starts_with(app) {
        return true;
    }
    let other_canonical = canonicalize_parent_and_name(other);
    if other_canonical.starts_with(canonicalize_parent_and_name(app)) {
        return true;
    }
    staging_slots_for_app(app, home).into_iter().any(|slot| {
        other.starts_with(&slot) || other_canonical.starts_with(canonicalize_parent_and_name(&slot))
    })
}

fn sanitize_slot_slug(app: &Path) -> String {
    let raw = app
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let stem = if cfg!(target_os = "macos")
        && raw.len() > 4
        && raw.is_char_boundary(raw.len() - 4)
        && raw[raw.len() - 4..].eq_ignore_ascii_case(".app")
    {
        &raw[..raw.len() - 4]
    } else {
        &raw
    };
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let capped = if trimmed.len() > MAX_SLOT_SLUG_LEN {
        trimmed[..MAX_SLOT_SLUG_LEN].trim_end_matches('-')
    } else {
        trimmed
    };
    if capped.is_empty() {
        "app".to_owned()
    } else {
        capped.to_owned()
    }
}

/// Deterministic, collision-free slot directory name (`<slug>-<16-hex-sha256>`)
/// keyed by the canonical path of `app`, so renamed or moved copies never
/// collide in `Paths::staging_root`.
pub(crate) fn staging_slot_key(app: &Path) -> String {
    let canonical = canonicalize_parent_and_name(app);
    let slug = sanitize_slot_slug(&canonical);
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    let mut hash = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hash, "{byte:02x}");
    }
    format!("{slug}-{hash}")
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() && !path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Canonicalizes the deepest existing ancestor of `path` (never following a
/// symlink at `path`'s final entry) and re-appends the remaining components.
/// Keeps slot keys and prefix matches consistent across symlinked ancestors
/// such as macOS `/var` and `/private/var`, before or after `path` exists.
pub(crate) fn canonicalize_parent_and_name(path: &Path) -> PathBuf {
    let mut cursor = lexical_normalize(path);
    let mut tail = Vec::new();
    if let Some(name) = cursor.file_name() {
        tail.push(name.to_owned());
        cursor.pop();
    }
    while !cursor.as_os_str().is_empty() {
        if let Ok(canon) = std::fs::canonicalize(&cursor) {
            let mut result = canon;
            for part in tail.into_iter().rev() {
                result.push(part);
            }
            return result;
        }
        match cursor.file_name() {
            Some(name) => {
                tail.push(name.to_owned());
                if !cursor.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    lexical_normalize(path)
}

#[cfg(test)]
thread_local! {
    static FORCE_CROSS_DEVICE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn with_cross_device_fallback<T>(run: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_CROSS_DEVICE.with(|flag| flag.set(self.0));
        }
    }
    let previous = FORCE_CROSS_DEVICE.with(|flag| flag.replace(true));
    let _reset = Reset(previous);
    run()
}

fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cursor = path;
    loop {
        if cursor.as_os_str().is_empty() {
            return std::env::current_dir().ok();
        }
        if std::fs::metadata(cursor).is_ok() {
            return Some(cursor.to_owned());
        }
        cursor = cursor.parent()?;
    }
}

/// Whether `a` and `b` reside on the same filesystem and mount point, so
/// atomic `rename` / `RENAME_SWAP` (`renameatx_np` / `renameat2(RENAME_EXCHANGE)`)
/// between them will not fail with `EXDEV`.
pub(crate) fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(test)]
    if FORCE_CROSS_DEVICE.with(std::cell::Cell::get) {
        return false;
    }
    let (Some(a_anchor), Some(b_anchor)) = (existing_ancestor(a), existing_ancestor(b)) else {
        return false;
    };
    same_device_and_mount(&a_anchor, &b_anchor)
}

#[cfg(unix)]
fn same_device_and_mount(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if meta_a.dev() != meta_b.dev() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{AtFlags, CWD, StatxFlags, statx};

        if let (Ok(stat_a), Ok(stat_b)) = (
            statx(CWD, a, AtFlags::empty(), StatxFlags::MNT_ID),
            statx(CWD, b, AtFlags::empty(), StatxFlags::MNT_ID),
        ) {
            let mask = StatxFlags::MNT_ID.bits();
            if (stat_a.stx_mask & mask) != 0 && (stat_b.stx_mask & mask) != 0 {
                return stat_a.stx_mnt_id == stat_b.stx_mnt_id;
            }
        }
    }
    true
}

#[cfg(windows)]
fn same_device_and_mount(a: &Path, b: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };

    fn volume_serial(path: &Path) -> Option<u32> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        // SAFETY: POD Win32 struct populated by `GetFileInformationByHandle`.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
        (ok != 0).then_some(info.dwVolumeSerialNumber)
    }

    match (volume_serial(a), volume_serial(b)) {
        (Some(serial_a), Some(serial_b)) => serial_a == serial_b,
        _ => false,
    }
}

#[cfg(not(any(unix, windows)))]
fn same_device_and_mount(_a: &Path, _b: &Path) -> bool {
    false
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Staged {
    pub build: Build,
    pub notes: Option<String>,
    /// A staged daemon build: its directory under the daemon root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// The installed app build a check found this one newer than, or the
    /// same code as, when it staged it (`install::stage`); `None` with no
    /// build installed then, or for a go-back. Activation refuses a staged
    /// build unless this is the installed build or the user confirmed
    /// going back to it (`State::go_back`), so no older build is ever
    /// installed on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<BuildId>,
}

/// The user confirmed going back from `from`, the build installed then, to
/// `build`, an older one on its channel. It is void once either changes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GoBack {
    pub build: Build,
    pub from: BuildId,
}

/// The channel publishes `channel`, an older build than the installed
/// `installed` by their commits' history: checks keep the installed build
/// and move once the channel has a newer one. Only the user's confirmed
/// go-back (`stage --back`) stages it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Behind {
    pub channel: Build,
    pub installed: Build,
    /// When the check found it, in seconds since the epoch.
    pub checked: u64,
}

/// An app update has waited since `since` (seconds since the epoch) over the
/// installed build `over`. A newer build staged in its place keeps the time,
/// so a channel that publishes often still reaches the staged-update nudge.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Pending {
    pub over: BuildId,
    pub since: u64,
}

impl Pending {
    /// The record for a build just staged over `installed` at `now`: the
    /// `previous` record's time when an update still waited over the same
    /// build, otherwise `now`. The caller passes no `previous` once nothing
    /// is staged or activating: installing another build, the channel
    /// publishing the installed one (`stage`), or a rollback ends the wait.
    pub fn after_staging(
        previous: Option<&Self>,
        installed: Option<BuildId>,
        now: u64,
    ) -> Option<Self> {
        let over = installed?;
        let since = previous
            .filter(|previous| previous.over == over)
            .map_or(now, |previous| previous.since);
        Some(Self { over, since })
    }

    /// Whether an update still waits in `state`: one is staged or activating.
    /// Otherwise its `pending` is from a wait that already ended (an older
    /// installer clears `staged` but keeps the `pending` it does not know),
    /// and must not start the next wait's clock in the past.
    pub fn waiting(state: &State) -> bool {
        state.staged.is_some() || state.transaction.is_some()
    }

    /// When an update started waiting over `installed`, or `None` when this
    /// record was made over another build.
    pub fn since_over(pending: Option<&Self>, installed: &BuildId) -> Option<u64> {
        pending
            .filter(|pending| &pending.over == installed)
            .map(|pending| pending.since)
    }
}

/// The channel's newest daemon build, and why heal has not moved to it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Upgrade {
    pub build: BuildId,
    pub waiting: Waiting,
    /// When heal decided, in seconds since the epoch.
    pub checked: u64,
    /// For `Waiting::Cooldown`, the earliest a restart under running turns
    /// may move it; a moment no turn runs moves it sooner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// The connected client, or the status failure, that holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Waiting {
    /// The daemon runs that build or a newer one.
    Current,
    /// That build failed its startup window here.
    Rejected,
    /// `current` runs a build heal cannot name, so could not restore.
    Unrestorable,
    /// That daemon needs a newer desktop than the channel publishes, or
    /// than the client `held_by` names, which is connected now.
    LinkLevel,
    /// Agent turns ran at the moment heal would have restarted the daemon
    /// (through the busy wait, or one found just before the restart), and
    /// heal last restarted it under running turns less than six hours ago.
    Cooldown,
}

/// An activation in flight: `to` was swapped into place over `from`, which
/// now sits at the staging path until `to` proves it starts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Transaction {
    pub from: Build,
    pub to: Build,
    pub supervised: bool,
    pub swapped_at: u64,
}

/// A daemon build placed at `current` whose restart has not yet proven it
/// stays up; `from` is what to restore if it does not.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Activation {
    pub to: Build,
    pub from: Option<Previous>,
}

/// An installed daemon build and the directory under the daemon root that
/// holds it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Previous {
    pub build: Build,
    pub directory: String,
}

/// Written only by the app: each launch of a signed build, and whether it
/// reached the point where its update controls work.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Health {
    pub build: BuildId,
    pub launches: u32,
    pub launched_at: u64,
    pub pid: u32,
    pub healthy: bool,
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Exclusive ownership of the installer state.
pub struct Locked {
    file: fs_err::File,
    paths: Paths,
}

impl Locked {
    pub fn acquire(paths: &Paths, wait: Duration) -> Result<Option<Self>> {
        fs_err::create_dir_all(&paths.root)?;
        let file = fs_err::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.root.join("lock"))?;
        let started = Instant::now();
        loop {
            match file.file().try_lock() {
                Ok(()) => {
                    return Ok(Some(Self {
                        file,
                        paths: paths.clone(),
                    }));
                }
                Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(error).context("Locking the River Pilot installer state");
                }
            }
        }
    }

    pub fn require(paths: &Paths, wait: Duration) -> Result<Self> {
        Self::acquire(paths, wait)?.with_context(|| {
            format!(
                "Another River Pilot installer operation held {} for {}s",
                paths.root.join("lock").display(),
                wait.as_secs()
            )
        })
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// The state, read under the lock. On a Mac, an operation that began
    /// on the folder River Pilot apps shared (`Paths::from_env`) and finds this
    /// app's state has since moved to its own folder stops instead: what it
    /// would write there now belongs to no app of its own.
    pub fn load(&self) -> Result<State> {
        if cfg!(target_os = "macos") && self.paths.root == Paths::new(self.paths.home.clone()).root
        {
            let own = Paths::app(self.paths.home.clone());
            ensure!(
                own.root == self.paths.root || !own.state().exists(),
                "River Pilot's installer state moved to {}; try again",
                own.root.display()
            );
        }
        read(&self.paths)
    }

    pub fn save(&self, state: &State) -> Result<()> {
        write_json(&self.paths.state(), state)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        if let Err(error) = self.file.file().unlock() {
            error!(
                %error,
                path = %self.paths.root.join("lock").display(),
                "Failed to unlock the River Pilot installer state"
            );
        }
    }
}

/// A snapshot of the state, readable without the lock. A corrupt file is set
/// aside so the installer starts over instead of failing forever. A renamed
/// copy's always names that copy, whatever was or was not recorded, so no
/// step falls back to the main app's path (`State::app`).
pub fn read(paths: &Paths) -> Result<State> {
    let mut state = read_recorded(paths)?;
    if let Some(app) = &paths.instance {
        state.app = Some(app.clone());
    }
    Ok(state)
}

fn read_recorded(paths: &Paths) -> Result<State> {
    let path = paths.state();
    let text = match read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
        Err(error) => return Err(error.into()),
    };
    match serde_json::from_str(&text) {
        Ok(state) => Ok(state),
        Err(parse) => {
            let aside = path.with_extension(format!("corrupt-{}-{}", now(), next_temp_seq()));
            error!(
                error = %parse,
                aside = %aside.display(),
                "River Pilot installer state is unreadable; starting over"
            );
            match rename_atomic(&path, &aside) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            Ok(State::default())
        }
    }
}

pub fn read_health(paths: &Paths) -> Result<Option<Health>> {
    match read_to_string(&paths.health()) {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Notes that `build`, on trial after an update, is starting as `pid`, ahead
/// of its launch record, which counts the launch (`record_launch`).
pub(crate) fn note_start(paths: &Paths, build: &BuildId, pid: u32) -> Result<()> {
    let _held = HealthLock::hold(paths)?;
    write_json(
        &paths.health(),
        &Health {
            build: build.clone(),
            launches: 0,
            launched_at: now(),
            pid,
            healthy: false,
            extra: Map::new(),
        },
    )
}

/// Called first thing when a signed build starts.
pub fn record_launch(paths: &Paths, build: &BuildId, pid: u32) -> Result<()> {
    let launches = match read_health(paths)? {
        Some(health) if &health.build == build && !health.healthy => health.launches + 1,
        _ => 1,
    };
    write_json(
        &paths.health(),
        &Health {
            build: build.clone(),
            launches,
            launched_at: now(),
            pid,
            healthy: false,
            extra: Map::new(),
        },
    )
}

/// Called when a launch ends on purpose before its update controls could
/// load, as one macOS made only for another copy's notification does: the
/// launch no longer counts, so it is not taken for a crash of `build`.
pub fn forget_launch(paths: &Paths, build: &BuildId, pid: u32) -> Result<()> {
    let _held = HealthLock::hold(paths)?;
    let Some(mut health) = read_health(paths)? else {
        return Ok(());
    };
    if &health.build != build || health.pid != pid || health.healthy {
        return Ok(());
    }
    health.launches = health.launches.saturating_sub(1);
    if health.launches == 0 {
        fs_err::remove_file(paths.health())?;
        return Ok(());
    }
    write_json(&paths.health(), &health)
}

/// Called while a launched build waits for the daemon to finish copying
/// the Mac app's older store: the wait is the copy's time, not the build's,
/// so the launch's clock restarts. Only the time moves; the launch count
/// and health stay, so a build that then fails to load is still rolled
/// back, and an installer from before store copies, which knows only this
/// clock, waits too.
pub fn touch_launch(paths: &Paths, build: &BuildId, pid: u32) -> Result<()> {
    // Hold HealthLock across read and write to preserve concurrent healthy updates.
    let _held = HealthLock::hold(paths)?;
    let Some(mut health) = read_health(paths)? else {
        return Ok(());
    };
    if &health.build != build || health.pid != pid || health.healthy {
        return Ok(());
    }
    health.launched_at = now();
    write_json(&paths.health(), &health)
}

/// Called once the app's update controls have loaded, by a launch that
/// runs `build` from `bundle`: marks the launch healthy, so the installer
/// may keep the build, while it is still the build there. Under the health
/// lock, which settling an activation holds from reading the health to
/// saving what it decided, so the two never cross: an activation that
/// rolled back first has already swapped the previous build into `bundle`,
/// and this launch's mark is dropped; one that settles after reads the mark
/// and keeps the build. Returns whether the mark was written.
///
/// The bundle decides, not an activation in flight: a build put in place
/// by hand over one (or the previous build put back) is the one there, and
/// that activation, which reads only its own build's health, never swaps
/// it (`decide`: `Missing`, `Abandon`).
///
/// Not the installer's state lock: a supervised restart holds that while it
/// waits for this very mark. The health lock is waited for however long it
/// is held (a rollback stopping the old process takes seconds): a slow mark
/// is late, never lost.
pub fn mark_healthy_if_current(
    paths: &Paths,
    bundle: &Path,
    build: &BuildId,
    pid: u32,
) -> Result<bool> {
    let _held = HealthLock::hold(paths)?;
    if crate::bundle::installed(bundle).as_ref() != Some(build) {
        return Ok(false);
    }
    mark_healthy(paths, build, pid)?;
    Ok(true)
}

/// Waits, without a deadline, for this copy's other starts to settle its last
/// update (`install::recover`), and keeps later ones waiting while it lives.
pub(crate) fn lock_start(paths: &Paths) -> Result<fs_err::File> {
    let file = fs_err::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.root.join("start.lock"))?;
    file.file()
        .lock()
        .context("Waiting for another start of River Pilot")?;
    Ok(file)
}

/// Holding `Paths::health_lock`: a launch's health is read and written by
/// one side at a time. Waits for it without a deadline.
pub(crate) struct HealthLock(fs_err::File);

impl HealthLock {
    pub(crate) fn hold(paths: &Paths) -> Result<Self> {
        fs_err::create_dir_all(&paths.root)?;
        let file = fs_err::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.health_lock())?;
        file.file()
            .lock()
            .context("Locking the River Pilot launch health")?;
        Ok(Self(file))
    }
}

impl Drop for HealthLock {
    fn drop(&mut self) {
        if let Err(error) = self.0.file().unlock() {
            error!(%error, "Failed to unlock the River Pilot launch health");
        }
    }
}

/// Called once the app's update controls have loaded: the build can update
/// itself, so the installer may keep it. A launch uses
/// `mark_healthy_if_current`, which a rollback cannot cross.
pub fn mark_healthy(paths: &Paths, build: &BuildId, pid: u32) -> Result<()> {
    let mut health = match read_health(paths)? {
        Some(health) if &health.build == build && health.pid == pid => health,
        _ => Health {
            build: build.clone(),
            launches: 1,
            launched_at: now(),
            pid,
            healthy: false,
            extra: Map::new(),
        },
    };
    health.healthy = true;
    write_json(&paths.health(), &health)
}

pub fn set_channel(paths: &Paths, channel: Channel) -> Result<State> {
    let locked = Locked::require(paths, Duration::from_secs(2))
        .context("Wait for the current update operation before switching channels")?;
    let mut state = locked.load()?;
    crate::install::select_channel(&mut state, channel);
    state.error = None;
    locked.save(&state)?;
    Ok(state)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

fn next_temp_seq() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Bounded retry schedule (milliseconds) for transient Windows NTFS sharing and
/// `STATUS_DELETE_PENDING` (`ERROR_ACCESS_DENIED`) races around atomic file
/// replacement (`FileRenameInfoEx` vs concurrent `CreateFileW` / `rename`).
/// Initial `0` entries yield immediately so microsecond rename windows clear
/// without waiting on a Windows timer tick; remaining delays cap worst-case
/// wait on permanent errors under ~400ms.
#[cfg(windows)]
const WINDOWS_RETRY_DELAYS_MS: [u64; 14] = [0, 0, 0, 1, 2, 5, 10, 20, 40, 50, 50, 50, 50, 50];

#[cfg(windows)]
fn is_transient_windows_sharing_error(error: &std::io::Error) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_ACCESS_DENIED as i32 || code == ERROR_SHARING_VIOLATION as i32
    )
}

#[cfg(windows)]
fn retry_windows_sharing_with<T>(
    delays_ms: &[u64],
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut retries = delays_ms.iter().copied();
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(error) if is_transient_windows_sharing_error(&error) => {
                let Some(delay_ms) = retries.next() else {
                    return Err(error);
                };
                if delay_ms == 0 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Retry schedule for moving a whole app folder: every 100 ms for ten seconds.
/// Windows refuses the move while any program in the folder is held, and
/// Windows on ARM's x64 translation service (`XtaCache`) holds River Pilot's
/// for some seconds after it exits.
#[cfg(windows)]
const FOLDER_MOVE_RETRY_DELAYS_MS: [u64; 100] = [100; 100];

/// Moves an app folder, waiting out what still holds a file in it.
#[cfg(windows)]
pub(crate) fn move_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_windows_sharing_with(&FOLDER_MOVE_RETRY_DELAYS_MS, || std::fs::rename(from, to))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn move_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn retry_windows_sharing<T>(op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    retry_windows_sharing_with(&WINDOWS_RETRY_DELAYS_MS, op)
}

#[cfg(not(windows))]
pub(crate) fn read_to_string(path: &Path) -> std::io::Result<String> {
    fs_err::read_to_string(path)
}

/// Opens an atomically-replaced state file with `FILE_SHARE_DELETE` and a
/// bounded retry on `ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION` around
/// the open only, riding out Windows NTFS `STATUS_DELETE_PENDING` windows
/// while a concurrent `write_atomic` replaces `path`.
#[cfg(windows)]
pub(crate) fn read_to_string(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let mut file = retry_windows_sharing(|| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
    })
    .map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("failed to open file `{}`: {error}", path.display()),
        )
    })?;
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("failed to read from file `{}`: {error}", path.display()),
        )
    })?;
    Ok(text)
}

#[cfg(not(windows))]
fn rename_atomic(from: &Path, to: &Path) -> std::io::Result<()> {
    fs_err::rename(from, to)
}

/// Publishes `from` over `to` via `std::fs::rename` (`FileRenameInfoEx` with
/// `FILE_RENAME_FLAG_POSIX_SEMANTICS`), retrying boundedly only on transient
/// Windows `ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`.
#[cfg(windows)]
fn rename_atomic(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_windows_sharing(|| std::fs::rename(from, to)).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!(
                "failed to rename file from `{}` to `{}`: {error}",
                from.display(),
                to.display()
            ),
        )
    })
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    fs_err::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .suffix(".tmp")
        .make_in(parent, |temporary| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(temporary)
        })
        .with_context(|| format!("creating a temporary file in {}", parent.display()))?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    let mut temporary = temporary.into_temp_path();
    rename_atomic(&temporary, path).with_context(|| format!("publishing {}", path.display()))?;
    temporary.disable_cleanup(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        BuildId, Duration, Locked, Paths, Pending, forget_launch, mark_healthy, read_health,
        record_launch, touch_launch,
    };

    /// A launch that ends on purpose before its controls load is no crash:
    /// only the launches that were stay counted.
    #[test]
    fn a_launch_taken_back_never_counts_as_a_crash() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths::new(dir.path().to_path_buf());
        let build = BuildId::parse("261105-aaaaaaaa")?;
        let launches = || read_health(&paths).map(|health| health.map(|health| health.launches));

        record_launch(&paths, &build, 7)?;
        forget_launch(&paths, &build, 7)?;
        assert_eq!(launches()?, None, "as if it was never launched");

        super::note_start(&paths, &build, 7)?;
        record_launch(&paths, &build, 7)?;
        assert_eq!(launches()?, Some(1), "a noted start is one launch");
        forget_launch(&paths, &build, 7)?;
        assert_eq!(launches()?, None);

        record_launch(&paths, &build, 7)?;
        record_launch(&paths, &build, 8)?;
        forget_launch(&paths, &build, 9)?;
        assert_eq!(launches()?, Some(2), "another process's launch stays");
        forget_launch(&paths, &build, 8)?;
        assert_eq!(launches()?, Some(1), "the crash before it stays");

        record_launch(&paths, &build, 10)?;
        mark_healthy(&paths, &build, 10)?;
        forget_launch(&paths, &build, 10)?;
        assert!(read_health(&paths)?.is_some_and(|health| health.healthy));
        Ok(())
    }

    #[test]
    fn an_update_waits_from_the_first_build_staged_over_the_installed_one() -> anyhow::Result<()> {
        let installed = BuildId::parse("261105-aaaaaaaa")?;
        let first = Pending::after_staging(None, Some(installed.clone()), 100);
        assert_eq!(Pending::since_over(first.as_ref(), &installed), Some(100));
        // A newer build staged before any is installed keeps the time.
        let newer = Pending::after_staging(first.as_ref(), Some(installed.clone()), 200);
        assert_eq!(Pending::since_over(newer.as_ref(), &installed), Some(100));
        // Once another build is installed, the old wait means nothing and
        // the next staged build starts a new one.
        let updated = BuildId::parse("261106-bbbbbbbb")?;
        assert_eq!(Pending::since_over(newer.as_ref(), &updated), None);
        let next = Pending::after_staging(newer.as_ref(), Some(updated.clone()), 300);
        assert_eq!(Pending::since_over(next.as_ref(), &updated), Some(300));
        // An older installer ended the wait (the channel published the
        // installed build) by clearing `staged`, keeping `pending` it does
        // not know: the next update over the same build starts a new wait.
        let ended: super::State = serde_json::from_value(serde_json::json!({
            "installed": {"id": "261106-bbbbbbbb", "channel": "main"},
            "pending": {"over": "261106-bbbbbbbb", "since": 300}
        }))?;
        assert!(!Pending::waiting(&ended));
        let again = Pending::after_staging(
            ended.pending.as_ref().filter(|_| Pending::waiting(&ended)),
            Some(updated.clone()),
            500,
        );
        assert_eq!(Pending::since_over(again.as_ref(), &updated), Some(500));
        // No installed app to wait over: nothing is recorded.
        assert_eq!(Pending::after_staging(next.as_ref(), None, 400), None);
        Ok(())
    }

    /// A state file in the format this installer writes, every field set.
    /// The next installer must read it: change this only by adding fields.
    const GOLDEN: &str = r#"{
  "channel": "main",
  "app": "/Applications/River Pilot.app",
  "disabled": false,
  "installed": {"id": "261105-aaaaaaaa", "channel": "main"},
  "staged": {
    "build": {"id": "261106-bbbbbbbb", "channel": "main"},
    "notes": "notes",
    "directory": "261106-bbbbbbbb"
  },
  "rejected": ["261104-cccccccc"],
  "transaction": {
    "from": {"id": "261104-dddddddd", "channel": "main"},
    "to": {"id": "261105-aaaaaaaa", "channel": "main"},
    "supervised": true,
    "swapped_at": 1793900000
  },
  "activation": {
    "to": {"id": "261105-aaaaaaaa", "channel": "main"},
    "from": {"build": {"id": "261104-dddddddd", "channel": "main"}, "directory": "staged-2ba924f7"}
  },
  "rolled_back": "261104-cccccccc",
  "upgraded": 1793900000,
  "upgrade": {
    "build": "261106-bbbbbbbb",
    "waiting": "link_level",
    "checked": 1793910000,
    "until": 1793921600,
    "held_by": "ada-mac"
  },
  "error": "the last heal failed",
  "installer": "261104-dddddddd",
  "promote": {"id": "261105-aaaaaaaa", "channel": "main"},
  "pending": {"over": "261105-aaaaaaaa", "since": 1793900000}
}"#;

    #[test]
    fn a_state_file_this_installer_wrote_reads_back_whole() {
        let state: super::State = serde_json::from_str(GOLDEN).unwrap();
        assert!(
            state.extra.is_empty(),
            "every field is known: {:?}",
            state.extra
        );
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        assert_eq!(serde_json::to_value(&state).unwrap(), golden);
    }

    #[test]
    fn an_update_stages_in_private_installer_state_or_hidden_sibling_on_cross_volume() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let paths = Paths::app(home);
        let apps = root.path().join("Applications");
        fs_err::create_dir_all(&apps).unwrap();
        let default_app = apps.join(super::staging_bundle_name());
        let renamed_app = apps.join("River Pilot Main.app");
        let space_app = apps.join("River Pilot 1.app");
        let dash_app = apps.join("River-Pilot-1.app");

        // Same filesystem -> primary slot under `paths.staging_root()`, NOT inside `Applications/`.
        let primary = paths.staging(&default_app);
        assert!(primary.starts_with(paths.staging_root()), "{primary:?}");
        assert!(!primary.starts_with(&apps), "{primary:?}");
        assert_eq!(
            primary.file_name().unwrap(),
            super::staging_bundle_name(),
            "keeps the archive's canonical root name"
        );

        // Renamed and colliding-slug copies never share a staging slot.
        let renamed_primary = paths.staging(&renamed_app);
        assert!(renamed_primary.starts_with(paths.staging_root()));
        assert_eq!(
            renamed_primary.file_name().unwrap(),
            super::staging_bundle_name()
        );
        assert_ne!(primary, renamed_primary);
        assert_ne!(
            paths.primary_staging(&space_app),
            paths.primary_staging(&dash_app),
            "names with identical slugs get distinct hashes"
        );

        // Cross-filesystem fallback -> hidden dotfile sibling beside the app,
        // and candidates omit the un-swappable cross-device primary slot.
        super::with_cross_device_fallback(|| {
            assert_eq!(
                paths.staging(&default_app),
                super::hidden_sibling_staging(&default_app)
            );
            assert_eq!(
                paths.staging(&renamed_app),
                apps.join(".River Pilot Main.app.update")
                    .join(super::staging_bundle_name())
            );
            #[cfg(unix)]
            let expected_fallback = vec![
                super::hidden_sibling_staging(&default_app),
                super::legacy_staging(&default_app),
            ];
            #[cfg(not(unix))]
            let expected_fallback = vec![
                super::hidden_sibling_staging(&default_app),
                super::legacy_staging(&default_app),
                crate::bundle::swap_backup_path(&default_app).unwrap(),
            ];
            assert_eq!(
                paths.staging_candidates(&default_app),
                expected_fallback,
                "cross-device fallback excludes the un-swappable primary slot from candidates"
            );
        });

        // Legacy visible `<app>.update` path kept read-only for compatibility.
        assert_eq!(
            super::legacy_staging(&renamed_app),
            apps.join("River Pilot Main.app.update")
                .join(super::staging_bundle_name())
        );

        // Candidate lookup checks preferred, alternative, legacy, and (on non-Unix) swap backup.
        let candidates = paths.staging_candidates(&default_app);
        #[cfg(unix)]
        let expected_candidates = vec![
            paths.primary_staging(&default_app),
            super::hidden_sibling_staging(&default_app),
            super::legacy_staging(&default_app),
        ];
        #[cfg(not(unix))]
        let expected_candidates = vec![
            paths.primary_staging(&default_app),
            super::hidden_sibling_staging(&default_app),
            super::legacy_staging(&default_app),
            crate::bundle::swap_backup_path(&default_app).unwrap(),
        ];
        assert_eq!(candidates, expected_candidates);
    }

    #[cfg(unix)]
    #[test]
    fn slot_key_matches_across_symlinked_ancestors() {
        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("real");
        let link_dir = root.path().join("link");
        fs_err::create_dir_all(&real_dir).unwrap();
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let via_real = real_dir.join("Applications/River Pilot.app");
        let via_link = link_dir.join("Applications/River Pilot.app");
        // Matches both before and after `Applications` exists.
        assert_eq!(
            super::staging_slot_key(&via_real),
            super::staging_slot_key(&via_link)
        );
        fs_err::create_dir_all(via_real.parent().unwrap()).unwrap();
        assert_eq!(
            super::staging_slot_key(&via_real),
            super::staging_slot_key(&via_link)
        );
    }

    #[test]
    fn the_app_in_use_is_its_own_unless_a_mac_keeps_it_shared() {
        let home = tempfile::tempdir().unwrap();
        let own = Paths::app(home.path().to_owned());
        // No state anywhere: its own. On a Mac, shared state another app
        // owns, or none, never counts as this app's.
        assert_eq!(Paths::app_in_use(home.path().to_owned()).root, own.root);
        let shared = Paths::new(home.path().to_owned());
        fs_err::create_dir_all(&shared.root).unwrap();
        fs_err::write(shared.state(), "{\"app\": \"/Applications/Other.app\"}").unwrap();
        assert_eq!(Paths::app_in_use(home.path().to_owned()).root, own.root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_app_keeps_its_installer_apart_from_the_daemons() {
        let home = std::path::PathBuf::from("/home/ada");
        let daemon = Paths::new(home.clone());
        let app = Paths::app(home);
        assert_eq!(
            daemon.root,
            std::path::Path::new("/home/ada/.local/state/river-pilot/installer")
        );
        assert_eq!(
            daemon.installer(),
            std::path::Path::new("/home/ada/.local/bin/river-pilot-installer")
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                app.root,
                std::path::Path::new("/home/ada/.local/state/river-pilot/installer-ai.river.pilot"),
                "the app's state is its own, apart from every other River Pilot app's"
            );
            assert_eq!(
                app.installer(),
                std::path::Path::new("/home/ada/.local/bin/river-pilot-installer-ai.river.pilot")
            );
            assert_eq!(
                app.default_app(),
                std::path::Path::new("/Applications/River Pilot.app")
            );
        } else {
            assert_ne!(app.root, daemon.root);
            assert_ne!(app.installer(), daemon.installer());
            assert_eq!(
                app.default_app(),
                std::path::Path::new("/home/ada/.local/lib/river-pilot/River Pilot")
            );
        }
    }

    #[test]
    fn dropping_locked_releases_ownership_before_descriptor_copies_close() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().to_path_buf());
        let locked = Locked::require(&paths, Duration::ZERO).unwrap();
        let duplicate = locked.file.try_clone().unwrap();
        assert!(Locked::acquire(&paths, Duration::ZERO).unwrap().is_none());

        drop(locked);
        let next = Locked::require(&paths, Duration::ZERO).unwrap();
        drop(duplicate);
        assert!(Locked::acquire(&paths, Duration::ZERO).unwrap().is_none());
        drop(next);
        assert!(Locked::acquire(&paths, Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn touching_a_launch_restarts_only_its_clock() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let paths = Paths::new(home.path().to_path_buf());
        let build = BuildId::parse("261106-bbbbbbbb")?;
        // Nothing recorded yet: nothing to touch.
        touch_launch(&paths, &build, 7)?;
        assert!(read_health(&paths)?.is_none());
        record_launch(&paths, &build, 7)?;
        let mut before = read_health(&paths)?.unwrap();
        before.launched_at -= 300;
        super::write_json(&paths.health(), &before)?;
        // Another build or pid is not this launch.
        touch_launch(&paths, &BuildId::parse("261107-cccccccc")?, 7)?;
        touch_launch(&paths, &build, 8)?;
        assert_eq!(
            read_health(&paths)?.unwrap().launched_at,
            before.launched_at
        );
        // This launch: the clock restarts, the count and health do not move.
        touch_launch(&paths, &build, 7)?;
        let touched = read_health(&paths)?.unwrap();
        assert!(touched.launched_at > before.launched_at);
        assert_eq!(touched.launches, before.launches);
        assert!(!touched.healthy);
        // A healthy launch has nothing left to prove.
        mark_healthy(&paths, &build, 7)?;
        let healthy = read_health(&paths)?.unwrap();
        touch_launch(&paths, &build, 7)?;
        assert_eq!(
            read_health(&paths)?.unwrap().launched_at,
            healthy.launched_at
        );
        Ok(())
    }

    #[test]
    fn write_atomic_replaces_files_while_readers_keep_old_handles() -> anyhow::Result<()> {
        use std::io::Read;

        let dir = tempfile::tempdir()?;
        let target = dir.path().join("state.json");
        super::write_atomic(&target, b"original state")?;
        let mut reader = std::fs::File::open(&target)?;
        super::write_atomic(&target, b"intermediate state")?;
        super::write_atomic(&target, b"final state")?;
        assert_eq!(std::fs::read(&target)?, b"final state");
        let mut original = String::new();
        reader.read_to_string(&mut original)?;
        assert_eq!(original, "original state");
        Ok(())
    }

    #[test]
    fn write_atomic_concurrent_threads_never_collide_or_leak_tmp_files() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("state.json");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut threads = Vec::new();
        for worker in 0..8usize {
            let target = target.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || -> anyhow::Result<()> {
                barrier.wait();
                for iter in 0..100usize {
                    let payload = format!("{{\"worker\":{worker},\"iter\":{iter}}}\n");
                    super::write_atomic(&target, payload.as_bytes())?;
                    let observed = super::read_to_string(&target)?;
                    let parsed: serde_json::Value = serde_json::from_str(&observed)?;
                    assert!(parsed["worker"].is_u64(), "corrupt json: {observed:?}");
                }
                Ok(())
            }));
        }
        for thread in threads {
            thread.join().unwrap()?;
        }
        let leftovers: Vec<_> = fs_err::read_dir(dir.path())?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover .tmp files: {leftovers:?}");
        Ok(())
    }

    #[test]
    fn write_atomic_cleans_up_temp_file_on_rename_failure() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("is-a-dir");
        fs_err::create_dir(&target)?;
        assert!(super::write_atomic(&target, b"hello").is_err());
        let leftovers: Vec<_> = fs_err::read_dir(dir.path())?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leaked .tmp file: {leftovers:?}");
        Ok(())
    }

    #[test]
    fn concurrent_corrupt_state_readers_all_recover_without_not_found() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths::new(dir.path().to_path_buf());
        fs_err::create_dir_all(&paths.root)?;
        for _ in 0..10 {
            fs_err::write(paths.state(), "{not valid json")?;
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
            let mut handles = Vec::new();
            for _ in 0..6 {
                let paths = paths.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    super::read(&paths)
                }));
            }
            for handle in handles {
                let state = handle.join().unwrap()?;
                assert!(state.staged.is_none());
                assert!(state.pending.is_none());
                assert!(state.channel.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn touch_launch_serialized_with_health_lock_never_clobbers_healthy() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths::new(dir.path().to_path_buf());
        let build = BuildId::parse("261106-bbbbbbbb")?;
        for _ in 0..20 {
            record_launch(&paths, &build, 99)?;
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let p1 = paths.clone();
            let b1 = build.clone();
            let bar1 = std::sync::Arc::clone(&barrier);
            let toucher = std::thread::spawn(move || -> anyhow::Result<()> {
                bar1.wait();
                for _ in 0..10 {
                    touch_launch(&p1, &b1, 99)?;
                }
                Ok(())
            });
            let p2 = paths.clone();
            let b2 = build.clone();
            let bar2 = std::sync::Arc::clone(&barrier);
            let marker = std::thread::spawn(move || -> anyhow::Result<()> {
                bar2.wait();
                let _lock = super::HealthLock::hold(&p2)?;
                mark_healthy(&p2, &b2, 99)?;
                Ok(())
            });
            toucher.join().unwrap()?;
            marker.join().unwrap()?;
            assert!(
                read_health(&paths)?.is_some_and(|h| h.healthy),
                "touch_launch must never overwrite healthy=true back to false"
            );
        }
        Ok(())
    }
    #[test]
    fn write_atomic_ignores_crash_leftovers_after_pid_reuse() -> anyhow::Result<()> {
        const CHILD: &str = "RIVER_PILOT_TEST_ATOMIC_WRITE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let test = concat!(
                module_path!(),
                "::write_atomic_ignores_crash_leftovers_after_pid_reuse"
            );
            let test = test.split_once("::").unwrap().1;
            let output = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, "1")
                .output()?;
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("state.json");
        let leftover = dir
            .path()
            .join(format!(".state.json.{}.0.tmp", std::process::id()));
        std::fs::write(&leftover, b"crash leftover")?;
        super::write_atomic(&target, b"new state")?;
        assert_eq!(std::fs::read(&target)?, b"new state");
        assert_eq!(std::fs::read(&leftover)?, b"crash leftover");
        Ok(())
    }

    #[test]
    fn concurrent_state_readers_never_fail_during_locked_saves() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths::new(dir.path().to_path_buf());
        fs_err::create_dir_all(&paths.root)?;
        super::write_json(
            &paths.state(),
            &super::State {
                error: Some("seed".to_owned()),
                ..super::State::default()
            },
        )?;

        let locked = Locked::require(&paths, Duration::from_secs(5))?;
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(7));
        let mut readers = Vec::new();
        for _ in 0..6usize {
            let paths = paths.clone();
            let done = std::sync::Arc::clone(&done);
            let barrier = std::sync::Arc::clone(&barrier);
            readers.push(std::thread::spawn(move || -> anyhow::Result<()> {
                barrier.wait();
                loop {
                    let state = super::read(&paths)?;
                    let marker = state.error.as_deref().unwrap_or_default();
                    assert!(
                        marker == "seed" || marker.starts_with("iter-"),
                        "unexpected state during concurrent save: {state:?}"
                    );
                    if done.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                }
                Ok(())
            }));
        }

        barrier.wait();
        let save_result = (|| -> anyhow::Result<()> {
            for iter in 0..60usize {
                let state = super::State {
                    error: Some(format!("iter-{iter}")),
                    ..super::State::default()
                };
                locked.save(&state)?;
            }
            Ok(())
        })();
        done.store(true, std::sync::atomic::Ordering::Release);
        drop(locked);

        for reader in readers {
            reader.join().unwrap()?;
        }
        save_result?;
        assert_eq!(super::read(&paths)?.error.as_deref(), Some("iter-59"));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_sharing_retry_recovers_only_transient_errors_and_stays_bounded() {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION,
        };

        // Recovers from transient ERROR_ACCESS_DENIED and ERROR_SHARING_VIOLATION.
        let mut attempts = 0usize;
        let value = super::retry_windows_sharing_with(&[0, 0, 0], || {
            attempts += 1;
            match attempts {
                1 => Err(std::io::Error::from_raw_os_error(
                    ERROR_ACCESS_DENIED as i32,
                )),
                2 => Err(std::io::Error::from_raw_os_error(
                    ERROR_SHARING_VIOLATION as i32,
                )),
                _ => Ok(42usize),
            }
        })
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(attempts, 3);

        // Non-sharing errors (e.g. NotFound) fail immediately without retrying.
        let mut not_found_attempts = 0usize;
        let err = super::retry_windows_sharing_with(&[0, 0, 0], || -> std::io::Result<()> {
            not_found_attempts += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_FILE_NOT_FOUND as i32,
            ))
        })
        .unwrap_err();
        assert_eq!(not_found_attempts, 1);
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        // Persistent ERROR_ACCESS_DENIED gives up after the bounded retry budget.
        let mut bounded_attempts = 0usize;
        let err = super::retry_windows_sharing_with(&[0, 0, 0], || -> std::io::Result<()> {
            bounded_attempts += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_ACCESS_DENIED as i32,
            ))
        })
        .unwrap_err();
        assert_eq!(bounded_attempts, 4);
        assert_eq!(err.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
    }
}
