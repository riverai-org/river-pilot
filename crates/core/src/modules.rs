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
    collections::HashSet,
    path::Path,
    sync::{Arc, OnceLock},
};

use anyhow::{Result, bail};
use parking_lot::RwLock;
use river_pilot_harness::{Spec, tools::BoxFuture};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    app::Core,
    delegation::Caller,
    flavor::{AppFlavor, FlavorSummary},
    model::{Status, Thread},
    notify::Priority,
    store::Store,
};

/// Context passed to a [`ToolPlugin`] when an agent invokes it during a turn.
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

    /// Optional extra host guidance appended to `RECORD_INSTRUCTIONS`.
    fn host_instructions(&self) -> Option<&'static str> {
        None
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
}

#[derive(Default)]
struct Registry {
    modules: Vec<Arc<dyn ExtensionModule>>,
    presets: Vec<(&'static str, &'static str)>,
    tools: Vec<Arc<dyn ToolPlugin>>,
    instructions: Vec<&'static str>,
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
/// uniqueness, and tool name uniqueness against host tools, harness built-ins,
/// existing plugins, and intra-module duplicates) complete under the registry
/// write lock before mutating any global state.
pub fn register(module: Arc<dyn ExtensionModule>) -> Result<()> {
    let id = module.id();
    let flavor = module.flavor();
    let presets = module.presets();
    let builtin_skills = module.builtin_skills();
    let optional_skills = module.optional_skills();
    let tools = module.tools();
    let instructions = module.host_instructions();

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

    // 5. Validate all tool names against host tools, harness builtins, existing plugins,
    //    and intra-module duplicates.
    let harness_builtins: HashSet<String> = river_pilot_harness::tools::builtin_specs()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut seen_tools = HashSet::new();
    for plugin in &tools {
        let name = plugin.spec().name;
        if !seen_tools.insert(name.clone()) {
            bail!("extension module {id:?} defines duplicate tool {name:?}");
        }
        if crate::tools::definitions().any(|d| d.name == name) || harness_builtins.contains(&name) {
            bail!("extension module {id:?} tool {name:?} conflicts with a built-in tool");
        }
        if guard
            .tools
            .iter()
            .any(|existing| existing.spec().name == name)
        {
            bail!("extension module {id:?} tool {name:?} is already registered");
        }
    }

    // All checks succeeded: commit atomically.
    river_pilot_harness::skills::register_batch(&builtin_skills, &optional_skills)?;
    if let Some(f) = flavor {
        crate::flavor::register(f)?;
    }
    guard.presets.extend(presets);
    guard.tools.extend(tools);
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
        .map(|plugin| plugin.spec())
        .collect()
}

/// Looks up a registered pluggable tool by name.
pub fn tool(name: &str) -> Option<Arc<dyn ToolPlugin>> {
    registry()
        .read()
        .tools
        .iter()
        .find(|plugin| plugin.spec().name == name)
        .cloned()
}

/// Concatenated host instructions contributed by registered modules.
pub fn host_instructions() -> String {
    registry().read().instructions.join("\n")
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
    for module in registered_modules() {
        module.allow_thread_read(store, caller, target)?;
    }
    Ok(())
}

pub(crate) fn readable_threads(store: &Store, caller: &str) -> Result<Option<HashSet<String>>> {
    let mut restricted: Option<HashSet<String>> = None;
    for module in registered_modules() {
        if let Some(allowed) = module.readable_threads(store, caller)? {
            restricted = Some(match restricted {
                Some(current) => current.intersection(&allowed).cloned().collect(),
                None => allowed,
            });
        }
    }
    Ok(restricted)
}

pub(crate) fn allow_warp_send(store: &Store, sender: &str, target: &Thread) -> Result<()> {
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
}
