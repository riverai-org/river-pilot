//! Pluggable extension module architecture.
//!
//! Open-source River Pilot has zero compile-time or runtime dependency on any
//! downstream distribution module. Downstream distributions register one or
//! more [`ExtensionModule`] implementations at process startup (before starting
//! the daemon or desktop app) to plug in:
//! - a distinct distribution [`AppFlavor`] (for side-by-side execution with
//!   completely isolated config, data, state, Keychain, sockets, WebView data
//!   stores, LaunchAgents, systemd units, and CLI binaries),
//! - additional or overridden provider presets (`TOML` definitions),
//! - additional built-in or optional agent skills,
//! - additional agent tools ([`ToolPlugin`]) and host prompt guidance,
//! - non-sensitive UI metadata.

use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
    sync::{Arc, OnceLock},
};

use anyhow::{Result, bail};
use parking_lot::RwLock;
use river_pilot_harness::{HeaderPolicy, Spec, tools::BoxFuture};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    app::Core,
    delegation::Caller,
    flavor::{AppFlavor, FlavorSummary},
    model::{Status, Thread},
    notify::Priority,
    provider::Provider,
    store::Store,
};

/// Context passed to a [`ToolPlugin`] when invoked during an agent turn or
/// via a local workflow request (`input_id` is `None` outside a turn).
pub struct ToolContext<'a> {
    pub core: &'a Core,
    pub thread_id: &'a str,
    pub input_id: Option<&'a str>,
}

/// One pluggable agent tool registered by an [`ExtensionModule`].
pub trait ToolPlugin: Send + Sync + 'static {
    /// Tool schema and metadata advertised to models.
    fn spec(&self) -> Spec;
    /// Executes the tool call and returns its JSON output.
    fn execute<'a>(
        &'a self,
        ctx: ToolContext<'a>,
        arguments: Value,
    ) -> BoxFuture<'a, Result<Value>>;

    /// Whether local user workflow requests (`Request::Workflow`) may invoke
    /// this tool by its `spec().name`. Disabled by default so internal
    /// agent-only plugins are never exposed over the workflow surface without
    /// explicit opt-in.
    fn allow_workflow(&self) -> bool {
        false
    }

    /// Executes a local user `Request::Workflow` call when
    /// [`Self::allow_workflow`] is `true`. Defaults to [`Self::execute`].
    fn execute_workflow<'a>(
        &'a self,
        ctx: ToolContext<'a>,
        arguments: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        self.execute(ctx, arguments)
    }
}

/// Optional per-thread session override supplied by an [`ExtensionModule`].
#[derive(Clone, Default)]
pub struct SessionProfile {
    /// Replaces the default host instructions for the thread when set.
    pub host_instructions: Option<String>,
    /// Forces the harness session into read-only mode (no shell or edit tools).
    pub read_only: bool,
    /// Disables external search, daily mode, memory participation, and global
    /// module guidance for this session.
    pub isolated: bool,
    /// Exact allowlist of built-in host tool names offered to this session.
    /// When `Some`, only these built-in tools plus `extra_tools` are offered
    /// and executable.
    pub allowed_builtin_tools: Option<Vec<String>>,
    /// Additional session-scoped pluggable tools offered only to this session.
    pub extra_tools: Vec<Arc<dyn ToolPlugin>>,
}

/// Summary of one work request that just settled in [`crate::delegation`].
pub struct SettledRequest<'a> {
    pub host: &'a str,
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub caller: &'a Caller,
    pub text: &'a str,
    pub failed: bool,
}

/// Summary of a user-facing thread alert produced by [`crate::notify`].
pub struct UserAlert<'a> {
    pub thread_id: &'a str,
    pub status: Status,
    pub message: Option<&'a str>,
    pub priority: Priority,
}

/// Optional per-request overrides applied to a model call made on behalf of a
/// thread routed through a provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelRequestPolicy {
    pub base_url: Option<String>,
    pub headers: HeaderPolicy,
}

/// Non-sensitive metadata about a registered module, exposed to desktop clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleUiInfo {
    pub id: String,
    pub label: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// Combined flavor + module summary returned to frontend clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionMetadata {
    pub flavor: FlavorSummary,
    pub modules: Vec<ModuleUiInfo>,
}

/// Extension point implemented by downstream distribution modules.
pub trait ExtensionModule: Send + Sync + 'static {
    /// Stable unique identifier (for example, `"downstream-custom"`).
    fn id(&self) -> &'static str;

    /// Display label for Settings → About and diagnostics.
    fn label(&self) -> &'static str {
        self.id()
    }

    /// Version string for diagnostics.
    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// Optional distribution flavor identity. At most one module may supply a
    /// non-OSS flavor per process.
    fn flavor(&self) -> Option<AppFlavor> {
        None
    }

    /// Additional provider presets as `(file_name, toml_source)` pairs. A preset
    /// whose `id` matches a built-in preset overrides it; a new `id` is added
    /// in `order`. Presets with `default = true` and `credential = "none"`
    /// automatically appear in [`crate::provider::defaults`].
    fn presets(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    /// Additional built-in skills as `(name, skill_markdown)` pairs, always
    /// listed alongside the core built-in skills.
    fn builtin_skills(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    /// Additional optional skills as `(name, skill_markdown)` pairs.
    fn optional_skills(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    /// Additional agent tools exposed to non-memory-agent sessions and
    /// dispatched by the core.
    fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        Vec::new()
    }

    /// Pluggable artifact share providers contributed by this module.
    fn share_providers(&self) -> Vec<Arc<dyn crate::artifact_shares::ShareProvider>> {
        Vec::new()
    }

    /// Pluggable team directory providers contributed by this module.
    fn team_directories(&self) -> Vec<Arc<dyn crate::team_sharing::TeamDirectory>> {
        Vec::new()
    }

    /// Optional extra host guidance appended to `RECORD_INSTRUCTIONS`.
    fn host_instructions(&self) -> Option<&'static str> {
        None
    }

    /// Config folders of other distributions, named as under the platform
    /// config directory, whose `skills` and `AGENTS.md` this build reads after
    /// its own ([`crate::user_context`]).
    fn shared_config_folders(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Non-sensitive UI metadata exposed to desktop clients.
    fn ui_info(&self) -> ModuleUiInfo {
        ModuleUiInfo {
            id: self.id().to_owned(),
            label: self.label().to_owned(),
            version: self.version().to_owned(),
            badge: self.flavor().and_then(|f| f.badge.map(str::to_owned)),
            capabilities: Vec::new(),
        }
    }

    /// Called before [`Store::open`] or [`Store::open_locked`] opens and
    /// migrates the database under `root`.
    fn on_before_store_open(&self, _root: &Path) -> Result<()> {
        Ok(())
    }

    /// Called once when [`crate::app::start`] brings up background services.
    fn on_core_start(&self, _core: &Core) {}

    /// Called after [`Core::emit`] publishes a locally owned runtime event.
    fn on_event(&self, _core: &Core, _name: &str, _payload: &Value) {}

    /// Called when [`crate::notify`] decides a thread event warrants a
    /// user-facing alert.
    fn on_user_alert(&self, _core: &Core, _alert: &UserAlert<'_>) {}

    /// Optional session profile customizing or restricting a thread's session.
    fn session_profile(&self, _core: &Core, _thread: &Thread) -> Option<SessionProfile> {
        None
    }

    /// Optional read access check when an agent reads another thread.
    fn allow_thread_read(&self, _store: &Store, _caller: &str, _target: &str) -> Result<()> {
        Ok(())
    }

    /// Optional set of thread IDs an agent is permitted to read across scoped
    /// read tools (such as briefs). `None` leaves reads unrestricted.
    fn readable_threads(&self, _store: &Store, _caller: &str) -> Result<Option<HashSet<String>>> {
        Ok(None)
    }

    /// Optional check for whether a thread carrying `flags` may be read by a
    /// restricted caller (such as a scoped conversation across a linked host).
    fn allow_restricted_flags(&self, _flags: &BTreeSet<String>) -> Result<()> {
        Ok(())
    }

    /// Optional access check before a thread sends a warp message to `target`.
    fn allow_warp_send(&self, _store: &Store, _sender: &str, _target: &Thread) -> Result<()> {
        Ok(())
    }

    /// Called after one or more work requests finish in [`crate::delegation`].
    fn on_requests_settled(&self, _settled: &[SettledRequest<'_>]) {}

    /// Optional override for whether `caller` counts as a local human caller
    /// for attention/alerting rules.
    fn caller_is_human(&self, _caller: &Caller) -> Option<bool> {
        None
    }

    /// Whether a resumed work request should preserve `caller` instead of
    /// falling back to [`Caller::User`].
    fn preserve_resume_caller(&self, _caller: &Caller) -> bool {
        false
    }

    /// Called during local history deletion (`keep_host_identity = true`) or
    /// full reset (`keep_host_identity = false`) so extension modules erase
    /// persisted user/message data under `root` while preserving monotonic
    /// sequence counters when `keep_host_identity` is true.
    fn on_clear_local_history(&self, _root: &Path, _keep_host_identity: bool) -> Result<()> {
        Ok(())
    }

    /// Reports live module-owned state under `root` that blocks moving or
    /// snapshotting the store without losing in-flight host-addressed state.
    fn blocking_move_state(&self, _root: &Path) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Clears module-owned move-blocking state under `root`. When `stale_only`
    /// is true, only removes entries tied to retired or missing threads.
    fn clear_blocking_move_state(&self, _root: &Path, _stale_only: bool) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Called when a permanently deleted thread is purged under `root`.
    fn on_thread_purged(&self, _root: &Path, _thread_id: &str) -> Result<()> {
        Ok(())
    }

    /// Thread flag names this module owns and can enforce on this host.
    fn supported_thread_flags(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Whether this module owns and can enforce `flag` on this host,
    /// independent of transient live readiness. Used to reject inherited or
    /// imported threads carrying flags this build cannot enforce.
    fn recognizes_thread_flag(&self, flag: &str) -> bool {
        self.supported_thread_flags().contains(&flag)
    }

    /// Validates setting or clearing an extension-owned flag on `thread`
    /// (`None` when creating a new thread). Returns `Ok(true)` when this
    /// module owns `flag` and permits the change, `Ok(false)` when this module
    /// does not recognize `flag`, or `Err` to refuse with a clear reason.
    fn validate_thread_flag(
        &self,
        _core: &Core,
        _thread: Option<&Thread>,
        _flag: &str,
        _enabled: bool,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Flags a thread spawned, delegated, or forked from `parent` must inherit.
    fn inherited_thread_flags(&self, _parent: &Thread) -> BTreeSet<String> {
        BTreeSet::new()
    }

    /// Whether `thread` must be isolated from background memory dreams and
    /// composer next-message previews.
    fn is_thread_isolated(&self, _thread: &Thread) -> bool {
        false
    }

    /// Optional extra request/response policy (base URL override and header
    /// requirements) applied to every model call made on behalf of `thread`
    /// routed through `provider`.
    fn model_request_policy(
        &self,
        _core: &Core,
        _thread: &Thread,
        _provider: &Provider,
    ) -> Result<Option<ModelRequestPolicy>> {
        Ok(None)
    }

    /// Called when a model call with an active [`ModelRequestPolicy`] fails
    /// with a terminal request error, so modules can invalidate cached
    /// provider capability state immediately.
    fn on_model_request_policy_failure(&self, _core: &Core, _provider: &Provider) {}

    /// Optional parser for an automated in-place review comment (such as a
    /// sticky CI review bot comment) on a pull request. The first registered
    /// module returning `Some` populates [`crate::pr::Snapshot::comment_review`].
    fn parse_comment_review(
        &self,
        _comments: &[crate::pr::Comment],
    ) -> Option<crate::pr::CommentReview> {
        None
    }

    /// Host-only, whole-state event names emitted by this module through
    /// [`Core::emit`] that should reach only attached owner windows (never
    /// linked peer hosts or shared-daemon teammates) and coalesce to the newest
    /// copy in flight.
    ///
    /// In `Feed::Tail` mode, coalescing holds rapid bursts inside `tail::SETTLE`
    /// (`100 ms`, ~10 Hz steady-state while delivering the first transition at
    /// once). Names must be `1..=128` ASCII `[a-z0-9_-]` characters and must
    /// not collide with built-in core events.
    fn host_only_latest_events(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

#[derive(Default)]
struct Registry {
    modules: Vec<Arc<dyn ExtensionModule>>,
    presets: Vec<(&'static str, &'static str)>,
    tools: Vec<(String, Arc<dyn ToolPlugin>)>,
    instructions: Vec<&'static str>,
    host_only_latest_events: Vec<&'static str>,
}

static HAS_HOST_ONLY_LATEST_EVENTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn is_reserved_core_event(name: &str) -> bool {
    matches!(
        name,
        "river-pilot-attach"
            | "river-pilot-min-client-version"
            | "river-pilot-shares-changed"
            | "river-pilot-team-shares-changed"
    ) || name == crate::session::ATTACHED
        || name == crate::session::REFUSED
        || name == crate::session::RESYNC
        || crate::session::EVENTS.contains(&name)
        || crate::link::tail::PASSED.contains(&name)
        || crate::link::tail::LATEST.contains(&name)
        || crate::link::serve::WHOLE_STATE_EVENTS.contains(&name)
}

fn validate_host_only_latest_event_name(module_id: &str, name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        bail!(
            "extension module {module_id:?} declares invalid host-only event name {name:?} (must be 1..=128 ASCII [a-z0-9_-])"
        );
    }
    if is_reserved_core_event(name) {
        bail!(
            "extension module {module_id:?} host-only event {name:?} conflicts with a built-in core event"
        );
    }
    Ok(())
}

fn registry() -> &'static RwLock<Registry> {
    static REGISTRY: OnceLock<RwLock<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(Registry::default()))
}

/// Registers an [`ExtensionModule`] atomically in the process-wide registry.
///
/// Must be called during process startup before opening a store, starting a
/// daemon, or launching a window. All validations (module ID uniqueness,
/// flavor compatibility, preset TOML syntax, skill frontmatter & cross-list
/// uniqueness, tool name uniqueness against host tools, harness built-ins,
/// existing plugins, and intra-module duplicates, and host-only latest event
/// syntax/uniqueness/non-collision with built-in core events) complete under
/// the registry write lock before mutating any global state.
pub fn register(module: Arc<dyn ExtensionModule>) -> Result<()> {
    let id = module.id();
    let flavor = module.flavor();
    let presets = module.presets();
    let builtin_skills = module.builtin_skills();
    let optional_skills = module.optional_skills();
    let tools = module.tools();
    let instructions = module.host_instructions();
    let host_only_latest_events = module.host_only_latest_events();

    let mut guard = registry().write();

    // 1. Validate module ID uniqueness.
    if guard.modules.iter().any(|existing| existing.id() == id) {
        bail!("extension module {id:?} is already registered");
    }

    // 2. Validate flavor compatibility before mutating anything.
    if let Some(ref f) = flavor {
        crate::flavor::validate_registration(f)?;
    }

    // 3. Validate all preset TOML definitions eagerly (prevents deferred LazyLock panics).
    for &(file, text) in &presets {
        let _ = crate::provider::parse(file, text)?;
    }

    // 4. Validate all skills across both builtin and optional tables.
    river_pilot_harness::skills::validate_batch(&builtin_skills, &optional_skills)?;

    // 5. Validate all tool names against host tools, harness builtins, built-in
    //    workflow operations, existing plugins, and intra-module duplicates.
    let harness_builtins: HashSet<String> = river_pilot_harness::tools::builtin_specs()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut seen_tools = HashSet::new();
    let mut named_tools = Vec::with_capacity(tools.len());
    for plugin in tools {
        let name = plugin.spec().name;
        if !seen_tools.insert(name.clone()) {
            bail!("extension module {id:?} defines duplicate tool {name:?}");
        }
        if crate::tools::definitions().any(|d| d.name == name)
            || harness_builtins.contains(&name)
            || crate::workflow::builtin_replay(&name).is_some()
        {
            bail!("extension module {id:?} tool {name:?} conflicts with a built-in tool");
        }
        if guard.tools.iter().any(|(existing, _)| existing == &name) {
            bail!("extension module {id:?} tool {name:?} is already registered");
        }
        named_tools.push((name, plugin));
    }

    // 6. Validate host-only latest event declarations (syntax, reserved core names, duplicates).
    let mut seen_events = HashSet::new();
    for &event in &host_only_latest_events {
        validate_host_only_latest_event_name(id, event)?;
        if !seen_events.insert(event) {
            bail!("extension module {id:?} declares duplicate host-only event {event:?}");
        }
        if guard.host_only_latest_events.contains(&event) {
            bail!("extension module {id:?} host-only event {event:?} is already registered");
        }
    }

    // All checks succeeded: commit atomically.
    river_pilot_harness::skills::register_batch(&builtin_skills, &optional_skills)?;
    if let Some(f) = flavor {
        crate::flavor::register(f)?;
    }
    guard.presets.extend(presets);
    guard.tools.extend(named_tools);
    if !host_only_latest_events.is_empty() {
        guard
            .host_only_latest_events
            .extend(host_only_latest_events);
        HAS_HOST_ONLY_LATEST_EVENTS.store(true, std::sync::atomic::Ordering::Release);
    }
    if let Some(text) = instructions
        && !text.trim().is_empty()
    {
        guard.instructions.push(text.trim());
    }
    guard.modules.push(module);
    Ok(())
}

/// Additional or overridden presets supplied by registered modules.
pub fn registered_presets() -> Vec<(&'static str, &'static str)> {
    registry().read().presets.clone()
}

/// Specifications for every registered pluggable tool.
pub fn tool_specs() -> Vec<Spec> {
    registry()
        .read()
        .tools
        .iter()
        .map(|(_, plugin)| plugin.spec())
        .collect()
}

/// Looks up a registered pluggable tool by name.
pub fn tool(name: &str) -> Option<Arc<dyn ToolPlugin>> {
    registry()
        .read()
        .tools
        .iter()
        .find(|(registered, _)| registered == name)
        .map(|(_, plugin)| plugin.clone())
}

/// Looks up a registered pluggable tool that opted into local workflow dispatch.
pub(crate) fn workflow_tool(name: &str) -> Option<Arc<dyn ToolPlugin>> {
    registry()
        .read()
        .tools
        .iter()
        .find(|(registered, plugin)| registered == name && plugin.allow_workflow())
        .map(|(_, plugin)| plugin.clone())
}

/// Whether `name` is a registered pluggable tool that opted into local workflow
/// dispatch.
pub(crate) fn has_workflow_tool(name: &str) -> bool {
    registry()
        .read()
        .tools
        .iter()
        .any(|(registered, plugin)| registered == name && plugin.allow_workflow())
}

/// Concatenated host instructions contributed by registered modules.
pub fn host_instructions() -> String {
    registry().read().instructions.join("\n")
}

#[cfg(test)]
static TEST_HOST_ONLY_LATEST_EVENTS: std::sync::LazyLock<RwLock<Vec<(u64, &'static str)>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
#[must_use]
pub(crate) struct TestHostOnlyEventGuard {
    id: u64,
}

#[cfg(test)]
impl Drop for TestHostOnlyEventGuard {
    fn drop(&mut self) {
        TEST_HOST_ONLY_LATEST_EVENTS
            .write()
            .retain(|(id, _)| *id != self.id);
    }
}

#[cfg(test)]
pub(crate) fn register_test_host_only_latest_event(event: &'static str) -> TestHostOnlyEventGuard {
    validate_host_only_latest_event_name("test", event).expect("valid test event name");
    let id = NEXT_HOST_TEST_MODULE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    TEST_HOST_ONLY_LATEST_EVENTS.write().push((id, event));
    TestHostOnlyEventGuard { id }
}

fn find_host_only_latest_event(name: &str) -> Option<&'static str> {
    #[cfg(test)]
    if let Some(&(_, registered)) = TEST_HOST_ONLY_LATEST_EVENTS
        .read()
        .iter()
        .find(|(_, registered)| *registered == name)
    {
        return Some(registered);
    }
    if !HAS_HOST_ONLY_LATEST_EVENTS.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    registry()
        .read()
        .host_only_latest_events
        .iter()
        .copied()
        .find(|&registered| registered == name)
}

/// Whether `name` is a module-declared host-only, latest-only event.
pub(crate) fn is_host_only_latest_event(name: &str) -> bool {
    find_host_only_latest_event(name).is_some()
}

/// Extracts the exact `"event"` name from a serialized `Frame::Event` line
/// when it matches a module-declared host-only, latest-only event.
///
/// Matches the exact JSON `"event":"<name>"` delimiter (so `"foo"` cannot
/// match `"foobar"`). Returns `None` in one atomic load when no module has
/// registered host-only events.
pub(crate) fn host_only_latest_event_in_frame(line: &str) -> Option<&'static str> {
    let rest = line.strip_prefix(r#"{"event":""#)?;
    let end = rest.find('"')?;
    let event = &rest[..end];
    let after = rest.as_bytes().get(end + 1).copied();
    if !matches!(after, Some(b',' | b'}')) {
        return None;
    }
    find_host_only_latest_event(event)
}

/// Verifies that a connected Unix domain socket peer runs as this process's
/// effective UID, preventing another local user on shared hosts from spoofing
/// `/tmp/*.sock` companion streams.
#[cfg(unix)]
pub fn is_same_user_unix_peer(stream: &tokio::net::UnixStream) -> bool {
    stream
        .peer_cred()
        .ok()
        .is_some_and(|cred| cred.uid() == rustix::process::geteuid().as_raw())
}

/// Combined active flavor and registered module metadata for frontend clients.
pub fn ui_metadata() -> ExtensionMetadata {
    let modules = registry()
        .read()
        .modules
        .iter()
        .map(|module| module.ui_info())
        .collect();
    ExtensionMetadata {
        flavor: crate::flavor::current().summary(),
        modules,
    }
}

fn registered_modules() -> Vec<Arc<dyn ExtensionModule>> {
    registry().read().modules.clone()
}

#[cfg(test)]
struct HostTestModule {
    id: u64,
    module: Arc<dyn ExtensionModule>,
}

#[cfg(test)]
static HOST_TEST_MODULES: std::sync::LazyLock<
    RwLock<std::collections::HashMap<String, Vec<HostTestModule>>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
static NEXT_HOST_TEST_MODULE_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(test)]
#[must_use]
pub(crate) struct HostModuleGuard {
    hosts: Vec<String>,
    id: u64,
}

#[cfg(test)]
impl Drop for HostModuleGuard {
    fn drop(&mut self) {
        let mut map = HOST_TEST_MODULES.write();
        for host in &self.hosts {
            if let Some(entries) = map.get_mut(host) {
                entries.retain(|entry| entry.id != self.id);
                if entries.is_empty() {
                    map.remove(host);
                }
            }
        }
    }
}

/// Registers a test [`ExtensionModule`] scoped strictly to `hosts`, disarming
/// automatically on drop. Keeps single-process multi-threaded unit tests from
/// mutating the process-global module registry and leaking flags or policies
/// into concurrent tests.
#[cfg(test)]
pub(crate) fn register_for_hosts(
    hosts: &[&str],
    module: Arc<dyn ExtensionModule>,
) -> HostModuleGuard {
    assert!(
        hosts.iter().all(|host| !host.is_empty()),
        "host test module {:?} requires non-empty host IDs",
        module.id()
    );
    assert!(
        registry()
            .read()
            .modules
            .iter()
            .all(|existing| existing.id() != module.id()),
        "host test module {:?} conflicts with a globally registered module",
        module.id()
    );
    let id = NEXT_HOST_TEST_MODULE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let unique_hosts: Vec<String> = {
        let mut seen = HashSet::new();
        hosts
            .iter()
            .filter(|host| seen.insert(**host))
            .map(|host| (*host).to_owned())
            .collect()
    };
    let mut map = HOST_TEST_MODULES.write();
    for host in &unique_hosts {
        assert!(
            map.get(host)
                .is_none_or(|entries| entries.iter().all(|entry| entry.module.id() != module.id())),
            "host test module {:?} is already registered for host {host}",
            module.id()
        );
    }
    for host in &unique_hosts {
        map.entry(host.clone()).or_default().push(HostTestModule {
            id,
            module: module.clone(),
        });
    }
    HostModuleGuard {
        hosts: unique_hosts,
        id,
    }
}

#[cfg(test)]
fn registered_modules_for_host(host: Option<&str>) -> Vec<Arc<dyn ExtensionModule>> {
    let mut modules = registered_modules();
    if let Some(host) = host.filter(|h| !h.is_empty())
        && let Some(entries) = HOST_TEST_MODULES.read().get(host)
    {
        modules.extend(entries.iter().map(|entry| entry.module.clone()));
    }
    modules
}

#[cfg(not(test))]
fn registered_modules_for_host(_host: Option<&str>) -> Vec<Arc<dyn ExtensionModule>> {
    registered_modules()
}

pub(crate) fn shared_config_folders() -> Vec<&'static str> {
    registered_modules()
        .into_iter()
        .flat_map(|module| module.shared_config_folders())
        .collect()
}

pub(crate) fn share_providers() -> Vec<Arc<dyn crate::artifact_shares::ShareProvider>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for module in registered_modules() {
        for provider in module.share_providers() {
            if seen.insert(provider.id().to_owned()) {
                out.push(provider);
            }
        }
    }
    out
}

pub(crate) fn team_directories() -> Vec<Arc<dyn crate::team_sharing::TeamDirectory>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for module in registered_modules() {
        for dir in module.team_directories() {
            if seen.insert(dir.id().to_owned()) {
                out.push(dir);
            }
        }
    }
    out
}

pub(crate) fn on_before_store_open(root: &Path) -> Result<()> {
    for module in registered_modules() {
        module.on_before_store_open(root)?;
    }
    Ok(())
}

pub(crate) fn on_core_start(core: &Core) {
    for module in registered_modules() {
        module.on_core_start(core);
    }
}

pub(crate) fn on_event(core: &Core, name: &str, payload: &Value) {
    for module in registered_modules() {
        module.on_event(core, name, payload);
    }
}

pub(crate) fn on_user_alert(core: &Core, alert: &UserAlert<'_>) {
    for module in registered_modules() {
        module.on_user_alert(core, alert);
    }
}

pub(crate) fn session_profile(core: &Core, thread: &Thread) -> Option<SessionProfile> {
    registered_modules()
        .into_iter()
        .find_map(|module| module.session_profile(core, thread))
}

pub(crate) fn allow_thread_read(store: &Store, caller: &str, target: &str) -> Result<()> {
    if caller != target && store.is_running_external_team_turn(caller)? {
        let allowed = store.external_team_readable_threads(caller)?;
        if !allowed.contains(target) {
            bail!(
                "External team turns can only read the shared thread and its eligible subthreads"
            );
        }
    }
    let modules = registered_modules_for_host(Some(&store.host));
    for module in &modules {
        module.allow_thread_read(store, caller, target)?;
    }
    if caller != target {
        let target_thread = store.thread(target)?;
        if crate::artifact_shares::is_thread_blocked_for_sharing_on_host(
            &store.host,
            &target_thread,
        ) {
            let reader = store.thread(caller)?;
            let scoped = reader.published.is_some()
                || modules.iter().try_fold(false, |acc, module| {
                    Ok::<bool, anyhow::Error>(
                        acc || module.readable_threads(store, caller)?.is_some(),
                    )
                })?;
            if scoped {
                bail!("Restricted threads cannot be read externally");
            }
        }
    }
    Ok(())
}

pub(crate) fn readable_threads(store: &Store, caller: &str) -> Result<Option<HashSet<String>>> {
    let mut restricted: Option<HashSet<String>> = None;
    for module in registered_modules_for_host(Some(&store.host)) {
        if let Some(allowed) = module.readable_threads(store, caller)? {
            restricted = Some(match restricted {
                Some(current) => current.intersection(&allowed).cloned().collect(),
                None => allowed,
            });
        }
    }
    if store.is_running_external_team_turn(caller)? {
        let ext_allowed = store.external_team_readable_threads(caller)?;
        restricted = Some(match restricted {
            Some(current) => current.intersection(&ext_allowed).cloned().collect(),
            None => ext_allowed,
        });
    }
    if let Some(allowed) = restricted.as_mut() {
        allowed.retain(|tid| {
            tid == caller
                || store
                    .thread(tid)
                    .map(|t| {
                        !crate::artifact_shares::is_thread_blocked_for_sharing_on_host(
                            &store.host,
                            &t,
                        )
                    })
                    .unwrap_or(false)
        });
    }
    Ok(restricted)
}

pub(crate) fn allow_restricted_flags(flags: &BTreeSet<String>) -> Result<()> {
    allow_restricted_flags_impl(None, flags)
}

pub(crate) fn allow_restricted_flags_for_host(host: &str, flags: &BTreeSet<String>) -> Result<()> {
    allow_restricted_flags_impl(Some(host), flags)
}

fn allow_restricted_flags_impl(host: Option<&str>, flags: &BTreeSet<String>) -> Result<()> {
    if crate::team_sharing::is_local_only_flags(flags) {
        bail!("Local-only threads cannot be read externally");
    }
    for module in registered_modules_for_host(host) {
        module.allow_restricted_flags(flags)?;
    }
    Ok(())
}

pub(crate) fn allow_warp_send(store: &Store, sender: &str, target: &Thread) -> Result<()> {
    if store.is_running_external_team_turn(sender)? {
        bail!("External team turns cannot message or delegate to other threads");
    }
    for module in registered_modules() {
        module.allow_warp_send(store, sender, target)?;
    }
    Ok(())
}

pub(crate) fn on_requests_settled(settled: &[SettledRequest<'_>]) {
    if settled.is_empty() {
        return;
    }
    for module in registered_modules() {
        module.on_requests_settled(settled);
    }
}

pub(crate) fn caller_is_human(caller: &Caller) -> Option<bool> {
    registered_modules()
        .into_iter()
        .find_map(|module| module.caller_is_human(caller))
}

pub(crate) fn preserve_resume_caller(caller: &Caller) -> bool {
    registered_modules()
        .into_iter()
        .any(|module| module.preserve_resume_caller(caller))
}

pub(crate) fn on_clear_local_history(root: &Path, keep_host_identity: bool) -> Result<()> {
    for module in registered_modules() {
        module.on_clear_local_history(root, keep_host_identity)?;
    }
    Ok(())
}

pub(crate) fn blocking_move_state(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for module in registered_modules() {
        found.extend(module.blocking_move_state(root)?);
    }
    Ok(found)
}

pub(crate) fn clear_blocking_move_state(root: &Path, stale_only: bool) -> Result<Vec<String>> {
    let mut cleared = Vec::new();
    for module in registered_modules() {
        cleared.extend(module.clear_blocking_move_state(root, stale_only)?);
    }
    Ok(cleared)
}

pub(crate) fn on_thread_purged(root: &Path, thread_id: &str) -> Result<()> {
    for module in registered_modules() {
        module.on_thread_purged(root, thread_id)?;
    }
    Ok(())
}

/// All thread flags recognized and enforceable by registered modules in this binary.
pub fn supported_thread_flags() -> BTreeSet<String> {
    supported_thread_flags_impl(None)
}

pub(crate) fn supported_thread_flags_for_host(host: &str) -> BTreeSet<String> {
    supported_thread_flags_impl(Some(host))
}

fn supported_thread_flags_impl(host: Option<&str>) -> BTreeSet<String> {
    let mut flags = BTreeSet::new();
    for module in registered_modules_for_host(host) {
        for flag in module.supported_thread_flags() {
            flags.insert(flag.to_owned());
        }
    }
    flags
}

pub fn require_recognized_flags(flags: &BTreeSet<String>) -> Result<()> {
    require_recognized_flags_impl(None, flags)
}

pub(crate) fn require_recognized_flags_for_host(
    host: &str,
    flags: &BTreeSet<String>,
) -> Result<()> {
    require_recognized_flags_impl(Some(host), flags)
}

fn require_recognized_flags_impl(host: Option<&str>, flags: &BTreeSet<String>) -> Result<()> {
    let modules = registered_modules_for_host(host);
    for flag in flags {
        let known = flag == crate::team_sharing::LOCAL_ONLY_FLAG
            || modules
                .iter()
                .any(|module| module.recognizes_thread_flag(flag));
        if !known {
            bail!(
                "This host does not support thread flag {flag:?} and cannot safely accept or run this thread"
            );
        }
    }
    Ok(())
}

pub fn validate_thread_flag(
    core: &Core,
    thread: Option<&Thread>,
    flag: &str,
    enabled: bool,
) -> Result<()> {
    let mut claimed = false;
    if flag == crate::team_sharing::LOCAL_ONLY_FLAG {
        if enabled
            && let Some(t) = thread
            && (t.publication.is_some() || t.published.is_some())
        {
            bail!("Unpublish the thread before marking it local-only");
        }
        claimed = true;
    }
    for module in registered_modules_for_host(Some(&core.state.host)) {
        if module.validate_thread_flag(core, thread, flag, enabled)? {
            claimed = true;
        }
    }
    if !claimed {
        bail!("Unknown thread flag {flag:?}");
    }
    Ok(())
}

pub(crate) fn inherited_thread_flags(host: &str, parent: &Thread) -> BTreeSet<String> {
    let mut inherited = BTreeSet::new();
    if crate::team_sharing::is_local_only(parent) {
        inherited.insert(crate::team_sharing::LOCAL_ONLY_FLAG.to_owned());
    }
    for module in registered_modules_for_host(Some(host)) {
        inherited.extend(module.inherited_thread_flags(parent));
    }
    inherited
}

pub(crate) fn is_thread_isolated(thread: &Thread) -> bool {
    is_thread_isolated_for_host(&thread.host, thread)
}

pub(crate) fn is_thread_isolated_for_host(host: &str, thread: &Thread) -> bool {
    registered_modules_for_host(Some(host))
        .into_iter()
        .any(|module| module.is_thread_isolated(thread))
}

pub(crate) fn model_request_policy(
    core: &Core,
    thread: &Thread,
    provider: &Provider,
) -> Result<ModelRequestPolicy> {
    let mut merged = ModelRequestPolicy::default();
    let mut messages = Vec::new();
    for module in registered_modules() {
        if let Some(policy) = module.model_request_policy(core, thread, provider)? {
            if let Some(base_url) = policy.base_url {
                merged.base_url = Some(base_url);
            }
            merged
                .headers
                .request_headers
                .extend(policy.headers.request_headers);
            merged
                .headers
                .required_response_headers
                .extend(policy.headers.required_response_headers);
            if !policy.headers.failure_message.is_empty() {
                messages.push(policy.headers.failure_message);
            }
        }
    }
    if !messages.is_empty() {
        merged.headers.failure_message = messages.join("; ");
    }
    Ok(merged)
}

pub(crate) fn on_model_request_policy_failure(core: &Core, provider: &Provider) {
    for module in registered_modules() {
        module.on_model_request_policy_failure(core, provider);
    }
}

pub(crate) fn parse_comment_review(
    comments: &[crate::pr::Comment],
) -> Option<crate::pr::CommentReview> {
    registered_modules()
        .into_iter()
        .find_map(|module| module.parse_comment_review(comments))
}

#[cfg(test)]
mod tests {
    use super::*;
    use river_pilot_harness::Class;
    use serde_json::json;

    struct NamedTool(&'static str);

    impl ToolPlugin for NamedTool {
        fn spec(&self) -> Spec {
            Spec {
                name: self.0.into(),
                description: "Test pluggable tool.".into(),
                parameters: json!({"type": "object", "properties": {}}),
                class: Class::Read,
            }
        }

        fn execute<'a>(
            &'a self,
            _ctx: ToolContext<'a>,
            _arguments: Value,
        ) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async { Ok(json!({"ok": true})) })
        }
    }

    struct HostConflictingModule;
    impl ExtensionModule for HostConflictingModule {
        fn id(&self) -> &'static str {
            "test-host-conflict"
        }
        fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
            vec![Arc::new(NamedTool("read_thread"))]
        }
    }

    struct HarnessConflictingModule;
    impl ExtensionModule for HarnessConflictingModule {
        fn id(&self) -> &'static str {
            "test-harness-conflict"
        }
        fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
            vec![Arc::new(NamedTool("bash"))]
        }
    }

    struct WorkflowConflictingModule;
    impl ExtensionModule for WorkflowConflictingModule {
        fn id(&self) -> &'static str {
            "test-workflow-conflict"
        }
        fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
            vec![Arc::new(NamedTool("details"))]
        }
    }

    struct DuplicateToolModule;
    impl ExtensionModule for DuplicateToolModule {
        fn id(&self) -> &'static str {
            "test-dup-tool"
        }
        fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
            vec![
                Arc::new(NamedTool("dup_plugin_tool")),
                Arc::new(NamedTool("dup_plugin_tool")),
            ]
        }
    }

    struct BadPresetModule;
    impl ExtensionModule for BadPresetModule {
        fn id(&self) -> &'static str {
            "test-bad-preset"
        }
        fn presets(&self) -> Vec<(&'static str, &'static str)> {
            vec![("broken.toml", "not valid toml = = =")]
        }
    }

    struct CrossListSkillModule;
    impl ExtensionModule for CrossListSkillModule {
        fn id(&self) -> &'static str {
            "test-cross-list-skill"
        }
        fn builtin_skills(&self) -> Vec<(&'static str, &'static str)> {
            vec![(
                "interactive-page",
                "---\nname: interactive-page\ndescription: shadows optional skill\n---\nbody\n",
            )]
        }
    }

    #[test]
    fn module_cannot_override_host_or_harness_builtin_tools_or_duplicate_its_own() {
        let err = register(Arc::new(HostConflictingModule)).unwrap_err();
        assert!(
            err.to_string().contains("conflicts with a built-in tool"),
            "{err:#}"
        );
        let err = register(Arc::new(HarnessConflictingModule)).unwrap_err();
        assert!(
            err.to_string().contains("conflicts with a built-in tool"),
            "{err:#}"
        );
        let err = register(Arc::new(WorkflowConflictingModule)).unwrap_err();
        assert!(
            err.to_string().contains("conflicts with a built-in tool"),
            "{err:#}"
        );
        let err = register(Arc::new(DuplicateToolModule)).unwrap_err();
        assert!(err.to_string().contains("duplicate tool"), "{err:#}");
    }

    #[test]
    fn module_with_invalid_preset_or_shadowed_optional_skill_is_rejected_atomically() {
        assert!(register(Arc::new(BadPresetModule)).is_err());
        let err = register(Arc::new(CrossListSkillModule)).unwrap_err();
        assert!(err.to_string().contains("already registered"), "{err:#}");
    }

    #[test]
    fn default_ui_metadata_reflects_oss_flavor() {
        let meta = ui_metadata();
        assert_eq!(meta.flavor.id, "oss");
        assert_eq!(meta.flavor.product_name, "River Pilot");
        assert_eq!(meta.flavor.bundle_id, "ai.river.pilot");
        assert_eq!(meta.flavor.url_scheme, "river-pilot");
        assert_eq!(meta.flavor.page_scheme, "river-pilot-page");
        assert_eq!(meta.flavor.dev_port, 1420);
        assert_eq!(meta.flavor.badge, None);
    }

    #[test]
    fn host_only_latest_event_validation_registration_and_exact_frame_matching() {
        let too_long = "a".repeat(129);
        for bad in [
            "",
            too_long.as_str(),
            "UpperCase",
            "has space",
            "bad\"quote",
            "river-pilot-event",
            "river-pilot-attach",
            "river-pilot-resync",
            "river-pilot-needs-human",
            "river-pilot-phones",
            "river-pilot-notices",
            "file-changed",
        ] {
            assert!(
                validate_host_only_latest_event_name("mod-x", bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert!(validate_host_only_latest_event_name("mod-x", "ext-custom-state_1").is_ok());

        struct BadHostOnlyEventModule(&'static str, Vec<&'static str>);
        impl ExtensionModule for BadHostOnlyEventModule {
            fn id(&self) -> &'static str {
                self.0
            }
            fn host_only_latest_events(&self) -> Vec<&'static str> {
                self.1.clone()
            }
        }

        // Invalid syntax, reserved built-in collision, and intra-module duplicates fail atomically.
        let err_invalid = register(Arc::new(BadHostOnlyEventModule(
            "bad-ev-1",
            vec!["BadName"],
        )))
        .unwrap_err();
        assert!(err_invalid.to_string().contains("invalid host-only event"));

        let err_reserved = register(Arc::new(BadHostOnlyEventModule(
            "bad-ev-2",
            vec!["river-pilot-needs-human"],
        )))
        .unwrap_err();
        assert!(
            err_reserved
                .to_string()
                .contains("conflicts with a built-in")
        );

        let err_dup = register(Arc::new(BadHostOnlyEventModule(
            "bad-ev-3",
            vec!["ext-dup-test", "ext-dup-test"],
        )))
        .unwrap_err();
        assert!(err_dup.to_string().contains("duplicate host-only event"));

        let _guard = register_test_host_only_latest_event("ext-host-only-demo");
        assert!(is_host_only_latest_event("ext-host-only-demo"));
        assert!(!is_host_only_latest_event("ext-host-only-demo-extra"));
        assert_eq!(
            host_only_latest_event_in_frame(
                r#"{"event":"ext-host-only-demo","payload":{"ok":true}}"#
            ),
            Some("ext-host-only-demo")
        );
        assert_eq!(
            host_only_latest_event_in_frame(
                r#"{"event":"ext-host-only-demo-extra","payload":{"ok":true}}"#
            ),
            None
        );
        assert_eq!(
            host_only_latest_event_in_frame(r#"{"event":"ext-host-only-demo"}"#),
            Some("ext-host-only-demo")
        );
    }
}
