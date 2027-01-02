use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    agent::emit, app::Core, credentials::Operation, machine::Machine, model::RuntimeEvent,
};

#[cfg(not(windows))]
const HOOKS_NULL_ARG: &str = "core.hooksPath=/dev/null";
#[cfg(windows)]
const HOOKS_NULL_ARG: &str = "core.hooksPath=NUL";

/// Flags prepended to read-only `git` inspection commands so inspecting an
/// untrusted checkout cannot execute a repository's `core.fsmonitor`, hooks,
/// alternates ref command, GC/maintenance hooks, or GPG signature helpers.
pub(crate) const SAFE_INSPECT_ARGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    HOOKS_NULL_ARG,
    "-c",
    "log.showSignature=false",
    "-c",
    "merge.verifySignatures=false",
    "-c",
    "gpg.program=false",
    "-c",
    "gpg.openpgp.program=false",
    "-c",
    "gpg.ssh.program=false",
    "-c",
    "gpg.x509.program=false",
    "-c",
    "gpg.ssh.defaultKeyCommand=",
    "-c",
    "core.alternateRefsCommand=: #",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "gc.recentObjectsHook=",
];

/// Locale overrides applied to internal `git` invocations whose output
/// River Pilot parses: `LC_ALL=C` overrides `LC_MESSAGES`, `LANG`, and macOS
/// `AppleLanguages` (consulted by GNU `libintl` in Homebrew `git`), while
/// `LANGUAGE=""` clears any GNU gettext fallback list. Git still emits raw
/// UTF-8 bytes for paths, branch names, and commit messages under `LC_ALL=C`.
pub(crate) const GIT_LOCALE_ENVS: &[(&str, &str)] = &[("LC_ALL", "C"), ("LANGUAGE", "")];

/// Baseline environment variables applied to read-only Git inspection commands
/// when a checkout may be shared: forces the C locale (`LC_ALL=C`,
/// `LANGUAGE=""`) so parsed messages never localize, clears inherited
/// `GIT_CONFIG_PARAMETERS`, disables external diff commands, pagers, system
/// gitattributes, partial-clone lazy fetches (Git >= 2.44), proxy commands
/// (`core.gitProxy` is first-match-wins), user-initiated protocol transports,
/// interactive prompts, and `core.sshCommand` (including preventing
/// `credentials::Before::stderr` from running `ssh -G -F <repo>`).
pub(crate) const SANDBOXED_GIT_ENVS: &[(&str, &str)] = &[
    ("LC_ALL", "C"),
    ("LANGUAGE", ""),
    ("GIT_CONFIG_PARAMETERS", ""),
    ("GIT_EXTERNAL_DIFF", ""),
    ("GIT_PAGER", "cat"),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_PROXY_COMMAND", ""),
    ("GIT_PROTOCOL_FROM_USER", "0"),
    ("GIT_ALLOW_PROTOCOL", ""),
    ("GIT_SSH_COMMAND", "false"),
    ("GIT_ASKPASS", ""),
    ("SSH_ASKPASS", ""),
    ("SSH_ASKPASS_REQUIRE", "never"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// CLI `-c` overrides and environment variables that disable every
/// repository- or user-configured Git diff/filter/transport/credential helper
/// (`diff.external`, `diff.*.textconv`, `diff.*.command`,
/// `filter.*.{clean,smudge,process,required}`, `core.sshCommand`,
/// `core.gitProxy`, `core.attributesFile`, `core.pager`, `core.askPass`,
/// `credential.*.helper`, `remote.*.{uploadpack,receivepack,proxy}`,
/// `protocol.ext.allow`).
#[derive(Debug, Default)]
pub(crate) struct DisabledGitHelpers {
    pub(crate) args: Vec<String>,
    pub(crate) envs: Vec<(String, String)>,
}

impl DisabledGitHelpers {
    pub(crate) fn baseline_envs() -> Self {
        Self {
            args: Vec::new(),
            envs: SANDBOXED_GIT_ENVS
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        }
    }

    pub(crate) fn arg_refs(&self) -> Vec<&str> {
        self.args.iter().map(String::as_str).collect()
    }

    pub(crate) fn env_refs(&self) -> Vec<(&str, &str)> {
        self.envs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }
}

#[cfg(test)]
static FORCE_NO_KERNEL_NO_EXEC: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn set_force_no_kernel_no_exec_for_test(disabled: bool) {
    FORCE_NO_KERNEL_NO_EXEC.store(disabled, std::sync::atomic::Ordering::Release);
}

/// Returns `Ok(())` when this host can enforce kernel-level `no-exec`
/// confinement on shared workspaces (W2), with a test-only override for
/// deterministic W2 testing on Linux/macOS.
pub(crate) fn kernel_no_exec_supported() -> std::result::Result<(), String> {
    #[cfg(test)]
    if FORCE_NO_KERNEL_NO_EXEC.load(std::sync::atomic::Ordering::Acquire) {
        return Err(
            "Automatic git/gh/ssh is disabled for shared repositories: kernel no-exec sandbox is unavailable"
                .to_owned(),
        );
    }
    river_pilot_harness::environment::kernel_no_exec_supported()
}

/// Fails closed under W2 (missing kernel `no-exec`) when `cwd` is or may be
/// a shared workspace, before running any initial `git rev-parse` probe.
pub(crate) async fn ensure_no_exec_for_shared_probe(
    cwd: &str,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<()> {
    let Err(reason) = kernel_no_exec_supported() else {
        return Ok(());
    };
    let shared = river_pilot_harness::environment::is_shared_workspaces_fail_closed()
        || river_pilot_harness::environment::overlaps_any_shared_workspace(std::path::Path::new(
            cwd,
        ))
        || match check {
            Some((policy, tid)) => policy.matches_async(tid, cwd, None).await,
            None => false,
        };
    if shared {
        bail!("{reason}");
    }
    Ok(())
}

/// Enumerates configured Git helpers in `cwd` (read-only) and builds
/// [`DisabledGitHelpers`] overrides so inspecting a shared checkout cannot
/// execute arbitrary workspace scripts.
pub(crate) async fn disabled_helpers(
    operation: &Operation,
    cwd: &str,
) -> Result<DisabledGitHelpers> {
    disabled_helpers_with_transport(operation, Duration::from_secs(30), cwd, false).await
}

async fn disabled_helpers_with_transport(
    operation: &Operation,
    limit: Duration,
    cwd: &str,
    allow_remote_transport: bool,
) -> Result<DisabledGitHelpers> {
    if let Err(reason) = kernel_no_exec_supported() {
        bail!("{reason}");
    }
    let mut query = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + 4);
    query.extend_from_slice(SAFE_INSPECT_ARGS);
    if allow_remote_transport {
        query.extend_from_slice(&["config", "--list", "--null"]);
    } else {
        query.extend_from_slice(&["config", "--list", "--name-only", "--null"]);
    }
    let raw =
        crate::workflow::run_raw(operation, limit, "git", cwd, &query, SANDBOXED_GIT_ENVS).await?;
    build_disabled_helpers(cwd, &raw, allow_remote_transport)
}

fn is_credential_helper_safe(cwd: &std::path::Path, helper: &str) -> bool {
    if !crate::credentials::known_helper(helper) {
        return false;
    }
    let trimmed = helper.trim();
    if river_pilot_harness::environment::string_mentions_any_shared_workspace(trimmed).is_some() {
        return false;
    }
    let body = trimmed.strip_prefix('!').unwrap_or(trimmed);
    let mut words = body.split(' ').filter(|w| !w.is_empty());
    let Some(program) = words.next() else {
        return false;
    };
    let check_path = |raw: &str| -> bool {
        let expanded = crate::machine::expand_home(raw);
        let p = std::path::Path::new(&expanded);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        river_pilot_harness::environment::is_path_inside_shared_workspace(&resolved).is_none()
    };
    let prog_path = std::path::Path::new(program);
    if (prog_path.is_absolute() || prog_path.components().count() > 1) && !check_path(program) {
        return false;
    }
    // Path-taking options (`store --file`, `cache --socket`, `netrc -f/--file`)
    // must also stay outside registered shared workspaces.
    while let Some(arg) = words.next() {
        let (opt, inline) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (arg, None),
        };
        if matches!(opt, "--file" | "--socket" | "-f") {
            let Some(val) = inline.or_else(|| words.next()) else {
                return false;
            };
            if !check_path(val) {
                return false;
            }
        }
    }
    true
}

/// Builds [`DisabledGitHelpers`] from `git config --list [--name-only] --null`
/// output. When `allow_remote_transport` is `true` (used strictly for remote
/// `fetch`/`ls-remote` on a sandboxed worktree), standard network transports
/// (`http`/`https`/`ssh`/`git`), standard `credentials::known_helper` entries
/// outside shared workspaces, and `ssh -o BatchMode=yes` (confined by kernel
/// `no-exec` and sanitized `PATH`) remain usable while `file` transport (which
/// spawns local `git-upload-pack` with `-c` overrides stripped), hooks,
/// `fsmonitor`, `filter.*`, `diff.*`, custom `credential.helper`,
/// `core.attributesFile`, `core.gitProxy`,
/// `remote.*.{uploadpack,receivepack,proxy,vcs}`, `protocol.ext`, and custom
/// `core.sshCommand` stay disabled.
pub(crate) fn build_disabled_helpers(
    cwd: &str,
    raw: &str,
    allow_remote_transport: bool,
) -> Result<DisabledGitHelpers> {
    #[cfg(not(windows))]
    const NULL_DEV: &str = "/dev/null";
    #[cfg(windows)]
    const NULL_DEV: &str = "NUL";

    let proto = if allow_remote_transport {
        "always"
    } else {
        "never"
    };
    let safe_ssh = if allow_remote_transport
        && !river_pilot_harness::environment::is_shared_workspaces_fail_closed()
    {
        "ssh -o BatchMode=yes"
    } else {
        "false"
    };
    let mut overrides: std::collections::BTreeMap<String, &str> = [
        ("diff.external", ""),
        ("diff.submodule", "short"),
        ("core.alternateRefsCommand", ": #"),
        ("core.attributesFile", NULL_DEV),
        ("core.editor", "false"),
        ("core.sshCommand", safe_ssh),
        ("core.gitProxy", "false"),
        ("credential.helper", ""),
        ("core.pager", "cat"),
        ("core.askPass", ""),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("gc.recentObjectsHook", ""),
        ("protocol.allow", "never"),
        ("protocol.ext.allow", "never"),
        ("protocol.file.allow", "never"),
        ("protocol.git.allow", proto),
        ("protocol.ssh.allow", proto),
        ("protocol.http.allow", proto),
        ("protocol.https.allow", proto),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let cwd_path = std::path::Path::new(cwd);
    let mut preserved_helper_ops: Vec<(String, String)> = Vec::new();
    let mut push_helper = |key: &str, val: &str| {
        if val.is_empty() || is_credential_helper_safe(cwd_path, val) {
            preserved_helper_ops.push((key.to_owned(), val.to_owned()));
        }
    };

    for entry in raw.split('\0').filter(|e| !e.is_empty()) {
        let (key, val) = entry.split_once('\n').unwrap_or((entry, ""));
        if allow_remote_transport && key.eq_ignore_ascii_case("credential.helper") {
            push_helper("credential.helper", val);
            continue;
        }
        let Some((first, last)) = key.find('.').zip(key.rfind('.')).filter(|(a, b)| a < b) else {
            continue;
        };
        let section = &key[..first];
        let subsection = &key[first + 1..last];
        let var = &key[last + 1..];
        let sec_lower = section.to_ascii_lowercase();
        let var_lower = var.to_ascii_lowercase();
        let matched = match (sec_lower.as_str(), var_lower.as_str()) {
            ("filter", "clean" | "smudge" | "process") => Some(("", true)),
            ("filter", "required") => Some(("false", false)),
            ("diff", "textconv" | "command") => Some(("", false)),
            ("credential", "helper") => Some(("", false)),
            ("gpg", "program") => Some(("false", false)),
            ("gpg", "defaultkeycommand") => Some(("false", false)),
            ("remote", "uploadpack" | "receivepack") => Some(("false", false)),
            ("remote", "proxy" | "vcs") => Some(("", false)),
            ("merge", "driver") => Some(("", false)),
            ("protocol", "allow")
                if !allow_remote_transport
                    || !matches!(
                        subsection.to_ascii_lowercase().as_str(),
                        "http" | "https" | "ssh" | "git"
                    ) =>
            {
                Some(("never", false))
            }
            _ => None,
        };
        let Some((value, also_disable_required)) = matched else {
            continue;
        };
        if key.contains(['\n', '\r', '\0']) {
            bail!(
                "refusing to inspect shared git checkout {cwd}: helper config key contains control characters"
            );
        }
        overrides.insert(key.to_owned(), value);
        if also_disable_required {
            overrides.insert(format!("{section}.{subsection}.required"), "false");
        }
        if allow_remote_transport && sec_lower == "credential" && var_lower == "helper" {
            push_helper(key, val);
        }
    }

    let mut args = Vec::with_capacity((overrides.len() + preserved_helper_ops.len()) * 2);
    let mut envs: Vec<(String, String)> = SANDBOXED_GIT_ENVS
        .iter()
        .map(|&(k, v)| {
            let val = if allow_remote_transport && k == "GIT_ALLOW_PROTOCOL" {
                "http:https:ssh:git".to_owned()
            } else if allow_remote_transport && k == "GIT_SSH_COMMAND" {
                safe_ssh.to_owned()
            } else {
                v.to_owned()
            };
            (k.to_owned(), val)
        })
        .collect();
    let is_cred_helper_key = |key: &str| {
        let lower = key.to_ascii_lowercase();
        lower == "credential.helper"
            || (lower.starts_with("credential.") && lower.ends_with(".helper"))
    };
    let cred_helpers_via_env = overrides
        .keys()
        .any(|k| is_cred_helper_key(k) && k.contains('='));
    let mut env_config_entries: Vec<(String, String)> = Vec::new();
    for (key, value) in overrides {
        if key.contains('=') || (cred_helpers_via_env && is_cred_helper_key(&key)) {
            // `git -c` splits on the first `=`, so subsection names containing
            // `=` (and all credential helper entries when any helper key
            // contains `=`, preserving cross-key order) go via `GIT_CONFIG_*`.
            env_config_entries.push((key, value.to_owned()));
        } else {
            args.push("-c".to_owned());
            args.push(format!("{key}={value}"));
        }
    }
    for (key, value) in preserved_helper_ops {
        if cred_helpers_via_env {
            env_config_entries.push((key, value));
        } else {
            args.push("-c".to_owned());
            args.push(format!("{key}={value}"));
        }
    }
    if !env_config_entries.is_empty() {
        let base_count: usize = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let total = base_count + env_config_entries.len();
        envs.push(("GIT_CONFIG_COUNT".to_owned(), total.to_string()));
        for (offset, (key, value)) in env_config_entries.into_iter().enumerate() {
            let idx = base_count + offset;
            envs.push((format!("GIT_CONFIG_KEY_{idx}"), key));
            envs.push((format!("GIT_CONFIG_VALUE_{idx}"), value));
        }
    }
    Ok(DisabledGitHelpers { args, envs })
}

use river_pilot_harness::environment::{canonicalize_clean, path_inside as path_starts_with_os};

fn resolve_git_path(
    base: &std::path::Path,
    raw: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.contains('$') || trimmed.contains("%(prefix)") {
        return Err(format!("uses unexpanded path interpolation ({trimmed})"));
    }
    if trimmed == "~"
        || (trimmed.starts_with('~') && !trimmed.starts_with("~/") && !trimmed.starts_with("~\\"))
    {
        return Err(format!("uses unexpanded tilde path ({trimmed})"));
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        else {
            return Err(format!("cannot expand home directory for {trimmed}"));
        };
        return Ok(canonicalize_clean(
            &std::path::PathBuf::from(home).join(rest),
        ));
    }
    let p = std::path::Path::new(trimmed);
    Ok(if p.is_absolute() {
        canonicalize_clean(p)
    } else {
        canonicalize_clean(&base.join(p))
    })
}

/// Checks a configured or environment SSH command without shell parsing:
/// - Inside a shared workspace (or during external-write admission), *any*
///   non-empty SSH command (other than `"false"`) marks the checkout risky.
/// - Outside every shared workspace, the checkout is risky if the raw value
///   contains any shared workspace's canonical or unresolved path as a plain
///   substring.
fn check_ssh_setting_risky(label: &str, raw: &str, checkout_is_shared: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("false") {
        return None;
    }
    if checkout_is_shared {
        return Some(format!("Git `{label}` is configured on a shared checkout."));
    }
    if let Some(ws) =
        river_pilot_harness::environment::string_mentions_any_shared_workspace(trimmed)
    {
        return Some(format!(
            "Git `{label}` references shared workspace {}.",
            ws.display()
        ));
    }
    None
}

/// Checks whether the Git checkout at `cwd` has a risky Git configuration:
/// `include.path` / `includeIf.*.path` (chased multi-hop up to depth 4,
/// including `config.worktree`), `core.hooksPath`, or `core.sshCommand`
/// (plus `GIT_SSH`/`GIT_SSH_COMMAND` in environment) targeting any registered
/// shared workspace — and, when `include_own_worktree` is `true` (used by
/// external-write admission in PR ii), `cwd`'s own worktree too — outside
/// canonical Git metadata.
///
/// On platforms without kernel `no-exec` enforcement (Windows or Linux with
/// Landlock ABI < 2, or macOS without `/usr/bin/sandbox-exec`), shared
/// checkouts also fail closed while unshared checkouts keep automatic Git
/// working.
pub(crate) async fn checkout_risky_git_config_reason(
    cwd: &std::path::Path,
    include_own_worktree: bool,
) -> Option<String> {
    checkout_risky_git_config_reason_with_no_exec(
        cwd,
        include_own_worktree,
        kernel_no_exec_supported(),
    )
    .await
}

pub(crate) async fn checkout_risky_git_config_reason_with_no_exec(
    cwd: &std::path::Path,
    include_own_worktree: bool,
    no_exec_supported: std::result::Result<(), String>,
) -> Option<String> {
    if river_pilot_harness::environment::is_shared_workspaces_fail_closed() {
        return Some(
            "Team-sharing sandbox records (`sandboxed-checkouts.json`) could not be loaded."
                .to_owned(),
        );
    }
    if !include_own_worktree && !river_pilot_harness::environment::has_shared_workspaces() {
        return None;
    }
    let canon_cwd = canonicalize_clean(cwd);
    if (include_own_worktree
        || river_pilot_harness::environment::overlaps_any_shared_workspace(&canon_cwd))
        && let Err(ref reason) = no_exec_supported
    {
        return Some(reason.clone());
    }
    let cwd_str = canon_cwd.to_string_lossy();
    let op = Operation::new();

    let mut rev_args = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + 5);
    rev_args.extend_from_slice(SAFE_INSPECT_ARGS);
    rev_args.extend_from_slice(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ]);
    let rev_out = crate::workflow::run_raw(
        &op,
        Duration::from_secs(15),
        "git",
        &cwd_str,
        &rev_args,
        SANDBOXED_GIT_ENVS,
    )
    .await;
    let (worktree_root, git_dir, common_dir) = match rev_out {
        Ok(text) => {
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let (Some(top), Some(gd), Some(cd)) = (lines.next(), lines.next(), lines.next()) else {
                return Some(
                    "Git repository layout could not be determined for this checkout.".to_owned(),
                );
            };
            (
                canonicalize_clean(std::path::Path::new(top)),
                canonicalize_clean(std::path::Path::new(gd)),
                canonicalize_clean(std::path::Path::new(cd)),
            )
        }
        Err(_) => {
            let mut cur: Option<&std::path::Path> = Some(&canon_cwd);
            while let Some(dir) = cur {
                if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
                    return Some(
                        "Git configuration could not be verified for this checkout.".to_owned(),
                    );
                }
                cur = dir.parent();
            }
            return None;
        }
    };

    let checkout_is_shared = include_own_worktree
        || river_pilot_harness::environment::overlaps_any_shared_workspace(&worktree_root)
        || river_pilot_harness::environment::overlaps_any_shared_workspace(&canon_cwd)
        || river_pilot_harness::environment::overlaps_any_shared_workspace(&common_dir);
    if checkout_is_shared && let Err(reason) = no_exec_supported {
        return Some(reason);
    }
    for env_key in ["GIT_SSH_COMMAND", "GIT_SSH"] {
        if let Some(val) = std::env::var_os(env_key)
            && let Some(reason) =
                check_ssh_setting_risky(env_key, &val.to_string_lossy(), checkout_is_shared)
        {
            return Some(reason);
        }
    }

    let is_git_metadata = |p: &std::path::Path| -> bool {
        path_starts_with_os(p, &git_dir) || path_starts_with_os(p, &common_dir)
    };
    let is_risky_target = |p: &std::path::Path| -> bool {
        if is_git_metadata(p) {
            return false;
        }
        (include_own_worktree && path_starts_with_os(p, &worktree_root))
            || river_pilot_harness::environment::is_path_inside_shared_workspace(p).is_some()
    };

    let top_str = worktree_root.to_string_lossy().into_owned();
    let mut cfg_args = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + 5);
    cfg_args.extend_from_slice(SAFE_INSPECT_ARGS);
    cfg_args.extend_from_slice(&["config", "--list", "--show-origin", "--includes", "--null"]);
    // Preserve inherited `GIT_CONFIG_PARAMETERS` on this read-only listing so
    // any `core.sshCommand`, `core.hooksPath`, or `include.path` passed via
    // environment that `gh`/credential probes would inherit is inspected too.
    let inspect_envs: Vec<(&str, &str)> = SANDBOXED_GIT_ENVS
        .iter()
        .copied()
        .filter(|&(k, _)| k != "GIT_CONFIG_PARAMETERS")
        .collect();
    let Ok(raw) = crate::workflow::run_raw(
        &op,
        Duration::from_secs(15),
        "git",
        &top_str,
        &cfg_args,
        &inspect_envs,
    )
    .await
    else {
        return Some("Git configuration could not be read for this checkout.".to_owned());
    };

    let mut visited: std::collections::BTreeSet<std::path::PathBuf> =
        std::collections::BTreeSet::new();
    let mut file_queue: std::collections::VecDeque<(std::path::PathBuf, usize)> =
        std::collections::VecDeque::new();
    let main_wt_cfg = common_dir.join("config.worktree");
    if main_wt_cfg.is_file() {
        file_queue.push_back((canonicalize_clean(&main_wt_cfg), 0));
    }

    let mut pending_listings: std::collections::VecDeque<(String, usize)> =
        std::collections::VecDeque::from([(raw, 0)]);

    loop {
        while let Some((listing, depth)) = pending_listings.pop_front() {
            let mut parts = listing.split('\0');
            while let Some(origin) = parts.next() {
                if origin.is_empty() {
                    continue;
                }
                let Some(entry) = parts.next() else {
                    break;
                };
                let origin_path = origin.strip_prefix("file:").map(|p| {
                    let raw_p = std::path::Path::new(p);
                    if raw_p.is_absolute() {
                        canonicalize_clean(raw_p)
                    } else {
                        canonicalize_clean(&worktree_root.join(raw_p))
                    }
                });
                if let Some(ref resolved_origin) = origin_path
                    && is_risky_target(resolved_origin)
                {
                    return Some(format!(
                        "Git configuration includes a file inside the worktree or a shared workspace ({}).",
                        resolved_origin.display()
                    ));
                }
                let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
                let key_lower = key.to_ascii_lowercase();
                if key_lower == "include.path"
                    || (key_lower.starts_with("includeif.") && key_lower.ends_with(".path"))
                {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        let base = origin_path
                            .as_deref()
                            .and_then(std::path::Path::parent)
                            .unwrap_or(&worktree_root);
                        let target = match resolve_git_path(base, trimmed) {
                            Ok(t) => t,
                            Err(why) => {
                                return Some(format!("Git `{key}` {why}."));
                            }
                        };
                        if !is_git_metadata(&target) {
                            if is_risky_target(&target) {
                                return Some(format!(
                                    "Git `{key}` targets a path inside the worktree or a shared workspace ({}).",
                                    target.display()
                                ));
                            }
                            if let Some(ws) =
                                river_pilot_harness::environment::string_mentions_any_shared_workspace(
                                    trimmed,
                                )
                            {
                                return Some(format!(
                                    "Git `{key}` references shared workspace {}.",
                                    ws.display()
                                ));
                            }
                        }
                        if depth + 1 >= 4 {
                            return Some(format!(
                                "Git include nesting exceeded depth limit at {}.",
                                target.display()
                            ));
                        }
                        if target.is_file() && !visited.contains(&target) {
                            file_queue.push_back((target, depth + 1));
                        }
                    }
                } else if key_lower == "core.hookspath" {
                    let trimmed = value.trim();
                    if !trimmed.is_empty()
                        && trimmed != "/dev/null"
                        && !trimmed.eq_ignore_ascii_case("NUL")
                    {
                        let target = match resolve_git_path(&worktree_root, trimmed) {
                            Ok(t) => t,
                            Err(why) => {
                                return Some(format!("Git `core.hooksPath` {why}."));
                            }
                        };
                        if !is_git_metadata(&target) {
                            if is_risky_target(&target) {
                                return Some(format!(
                                    "Git `core.hooksPath` points inside the worktree or a shared workspace ({}).",
                                    target.display()
                                ));
                            }
                            if let Some(ws) =
                                river_pilot_harness::environment::string_mentions_any_shared_workspace(
                                    trimmed,
                                )
                            {
                                return Some(format!(
                                    "Git `core.hooksPath` references shared workspace {}.",
                                    ws.display()
                                ));
                            }
                        }
                    }
                } else if key_lower == "core.sshcommand"
                    && let Some(reason) =
                        check_ssh_setting_risky("core.sshCommand", value, checkout_is_shared)
                {
                    return Some(reason);
                }
            }
        }
        let Some((next_file, next_depth)) = file_queue.pop_front() else {
            break;
        };
        if !visited.insert(next_file.clone()) {
            continue;
        }
        let file_str = next_file.to_string_lossy().into_owned();
        let mut f_args = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + 7);
        f_args.extend_from_slice(SAFE_INSPECT_ARGS);
        f_args.extend_from_slice(&[
            "config",
            "--file",
            &file_str,
            "--list",
            "--show-origin",
            "--includes",
            "--null",
        ]);
        match crate::workflow::run_raw(
            &op,
            Duration::from_secs(15),
            "git",
            &top_str,
            &f_args,
            SANDBOXED_GIT_ENVS,
        )
        .await
        {
            Ok(listing) => pending_listings.push_back((listing, next_depth)),
            Err(_) => {
                return Some(format!(
                    "Included Git config `{}` could not be read.",
                    next_file.display()
                ));
            }
        }
    }
    None
}

/// Returns `true` when `args` invokes a remote-contacting Git subcommand
/// (`ls-remote`, `fetch`, `pull`, `push`) that legitimately needs SSH/network
/// transport; all local read-only inspection subcommands run with
/// [`SANDBOXED_GIT_ENVS`] so a failed probe (e.g. unborn HEAD) can never invoke
/// repository-configured `core.sshCommand` / `ssh -G` `Match exec` or lazy fetches.
fn inspect_contacts_remote(args: &[&str]) -> bool {
    let mut rest = args;
    while let [first, tail @ ..] = rest {
        if !first.starts_with('-') {
            break;
        }
        let takes_value = matches!(
            *first,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        );
        rest = if takes_value {
            tail.get(1..).unwrap_or_default()
        } else {
            tail
        };
    }
    matches!(
        rest.first().copied(),
        Some("ls-remote" | "fetch" | "pull" | "push")
    )
}

/// Runs a read-only `git` inspection command with `core.fsmonitor`,
/// `core.hooksPath`, `log.showSignature`, and `gpg.program` disabled (and
/// [`SANDBOXED_GIT_ENVS`] on local subcommands so failed probes never run
/// repository-configured `ssh -G` `Match exec` or lazy fetches).
pub(crate) async fn run_inspect(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    run_inspect_within(machine, operation, Duration::from_secs(30), cwd, args).await
}

async fn run_sandboxed_core(
    operation: &Operation,
    limit: Duration,
    cwd: &str,
    helper_cwd: &str,
    args: &[&str],
    allow_remote: bool,
) -> Result<String> {
    let helpers =
        disabled_helpers_with_transport(operation, limit, helper_cwd, allow_remote).await?;
    let (extra, envs) = (helpers.arg_refs(), helpers.env_refs());
    let mut full = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + extra.len() + args.len());
    full.extend_from_slice(SAFE_INSPECT_ARGS);
    full.extend_from_slice(&extra);
    full.extend_from_slice(args);
    crate::workflow::run_within_env(operation, limit, "git", cwd, &full, &envs).await
}

/// Runs a sandboxed `git` command in `cwd` using [`build_disabled_helpers`].
pub(crate) async fn run_sandboxed_with_transport(
    operation: &Operation,
    limit: Duration,
    cwd: &str,
    args: &[&str],
    allow_remote_transport: bool,
) -> Result<String> {
    run_sandboxed_core(operation, limit, cwd, cwd, args, allow_remote_transport).await
}

/// Runs a Git command in `cwd` with helpers enumerated from `helper_cwd` disabled.
pub(crate) async fn run_sandboxed_within(
    operation: &Operation,
    limit: std::time::Duration,
    cwd: &str,
    helper_cwd: &str,
    args: &[&str],
) -> Result<String> {
    run_sandboxed_core(operation, limit, cwd, helper_cwd, args, false).await
}

/// Runs a bounded read-only `git` inspection command with `core.fsmonitor`,
/// `core.hooksPath`, `log.showSignature`, and `gpg.program` disabled (and
/// [`SANDBOXED_GIT_ENVS`] on local subcommands), streaming raw stdout up to
/// `max_stdout_bytes` and `max_nul_records` NUL delimiters and terminating the
/// child immediately if either limit is exceeded.
pub(crate) async fn run_inspect_bounded(
    operation: &Operation,
    limit: std::time::Duration,
    cwd: &str,
    args: &[&str],
    max_stdout_bytes: usize,
    max_nul_records: usize,
) -> std::result::Result<Vec<u8>, crate::workflow::BoundedOutputError> {
    let mut full = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + args.len());
    full.extend_from_slice(SAFE_INSPECT_ARGS);
    full.extend_from_slice(args);
    crate::workflow::run_raw_bounded(
        operation,
        limit,
        "git",
        cwd,
        &full,
        SANDBOXED_GIT_ENVS,
        max_stdout_bytes,
        max_nul_records,
    )
    .await
}

/// Runs a bounded read-only `git` inspection command with `core.fsmonitor`,
/// `core.hooksPath`, `log.showSignature`, and `gpg.program` disabled
/// ([`SANDBOXED_GIT_ENVS`] on local subcommands and [`GIT_LOCALE_ENVS`] on
/// remote subcommands).
pub(crate) async fn run_inspect_within(
    machine: &Machine,
    operation: &Operation,
    limit: std::time::Duration,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    let mut full = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + args.len());
    full.extend_from_slice(SAFE_INSPECT_ARGS);
    full.extend_from_slice(args);
    if inspect_contacts_remote(args) {
        machine
            .run_within_env(operation, limit, "git", cwd, &full, GIT_LOCALE_ENVS)
            .await
    } else {
        crate::workflow::run_within_env(operation, limit, "git", cwd, &full, SANDBOXED_GIT_ENVS)
            .await
    }
}

/// HEAD's commit and subject at `cwd`; `None` outside a repository or
/// before its first commit.
pub async fn head(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
) -> Result<Option<(String, String)>> {
    let inside = run_inspect(
        machine,
        operation,
        cwd,
        &["rev-parse", "--is-inside-work-tree"],
    )
    .await;
    if inside.is_err() {
        return Ok(None);
    }
    let Ok(oid) = run_inspect(machine, operation, cwd, &["rev-parse", "--verify", "HEAD"]).await
    else {
        return Ok(None);
    };
    let subject = run_inspect(
        machine,
        operation,
        cwd,
        &["log", "-1", "--format=%s", "HEAD"],
    )
    .await
    .unwrap_or_default();
    Ok(Some((oid, subject)))
}

/// The checked-out branch's name: `None` for a detached HEAD or a
/// repository that cannot say.
async fn branch_name(machine: &Machine, operation: &Operation, cwd: &str) -> Option<String> {
    run_inspect(
        machine,
        operation,
        cwd,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
    .await
    .ok()
    .filter(|name| name != "HEAD")
}

/// Records where the thread's checkout stands after a turn: a `head` event,
/// and a `head` journal row when HEAD moved since the last `head` event (a
/// commit, checkout, pull or reset made in a shell). The `commit` tool
/// records its own event and `commit` row, so its commit is never a move. A
/// thread's first observation records the event only, so a new thread or an
/// upgraded store writes no row for a checkout that did not change.
pub async fn observe_head(core: &Core, thread_id: &str) {
    let Ok(thread) = core.state.store.lock().thread(thread_id) else {
        return;
    };
    if let Some(remote) = &thread.remote {
        debug!(%thread_id, %remote, "skipping HEAD observation: the thread's checkout is on a remote this River Pilot no longer reaches");
        return;
    }
    // One operation: HEAD and its branch, read together.
    let operation = Operation::new();
    let (oid, subject) = match head(&Machine, &operation, &thread.cwd).await {
        Ok(Some(observed)) => observed,
        Ok(None) => return,
        Err(err) => {
            debug!(%err, "reading HEAD for {}", thread.cwd);
            return;
        }
    };
    let last = core.state.store.lock().last_head(thread_id);
    if last.as_deref() == Some(oid.as_str()) {
        return;
    }
    emit(
        core,
        thread_id,
        RuntimeEvent::Head {
            oid: oid.clone(),
            subject: subject.clone(),
        },
    );
    if last.is_none() {
        return;
    }
    let branch = branch_name(&Machine, &operation, &thread.cwd).await;
    #[cfg(test)]
    AFTER_BRANCH_NAME.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let short = &oid[..oid.floor_char_boundary(10)];
    let name = branch.as_deref().unwrap_or("detached HEAD");
    match core.state.store.lock().journal(
        thread_id,
        "head",
        &format!("HEAD moved to {short} on {name}: {subject}"),
        json!({"oid":oid,"subject":subject,"branch":branch}),
    ) {
        Ok(()) => {}
        Err(err) if err.is::<crate::store::Deleted>() => {
            debug!(%thread_id, "not recording HEAD for a deleted thread");
        }
        Err(err) => tracing::error!("recording HEAD for {thread_id}: {err:#}"),
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `observe_head`, after `branch_name` returns and before
    /// the `head` journal row is written.
    pub(crate) static AFTER_BRANCH_NAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

pub async fn commit(core: &Core, thread_id: &str, input: &Value) -> Result<Value> {
    let thread = core.state.store.lock().thread(thread_id)?;
    crate::legacy::require_local(&thread, "Committing")?;
    let message = input["message"].as_str().unwrap_or("").trim().to_owned();
    if message.is_empty() {
        bail!("commit message is required");
    }
    let paths: Vec<String> = input["paths"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if paths.iter().any(|p| p.starts_with('-')) {
        bail!("paths must be file paths, not options");
    }
    let cwd = thread.cwd.as_str();
    // One operation: the commit and the HEAD it made.
    let operation = Operation::new();
    commit_paths(&Machine, &operation, cwd, &message, &paths).await?;
    let (oid, subject) = head(&Machine, &operation, cwd).await?.unwrap_or_default();
    emit(
        core,
        thread_id,
        RuntimeEvent::Head {
            oid: oid.clone(),
            subject: subject.clone(),
        },
    );
    core.state.store.lock().journal(
        thread_id,
        "commit",
        &format!("Commit {}: {subject}", &oid[..oid.floor_char_boundary(10)]),
        json!({"oid":oid,"subject":subject}),
    )?;
    Ok(json!({"oid":oid,"subject":subject}))
}

/// Commits every change when `paths` is empty. Otherwise commits only `paths`,
/// leaving other staged entries staged and out of the commit.
pub(crate) async fn commit_paths(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    message: &str,
    paths: &[String],
) -> Result<()> {
    let mut commit = vec!["commit", "-m", message];
    if paths.is_empty() {
        machine.run(operation, "git", cwd, &["add", "-A"]).await?;
    } else {
        let mut add = vec!["add", "--"];
        add.extend(paths.iter().map(String::as_str));
        machine.run(operation, "git", cwd, &add).await?;
        commit.extend(["--only", "--"]);
        commit.extend(paths.iter().map(String::as_str));
    }
    // Repository hooks can outlast the normal 30-second command limit.
    machine
        .run_within(operation, Duration::from_secs(120), "git", cwd, &commit)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use crate::{
        credentials::Operation,
        machine::Machine,
        workflow::{STARTED, run},
    };

    use super::{Duration, commit_paths};

    fn assert_commit_limits() {
        let commands = STARTED.with(|started| started.take());
        let [add, commit] = commands.as_slice() else {
            panic!("expected staging and commit, got {commands:?}");
        };
        assert!(add.0.starts_with("git add "));
        assert_eq!(add.1, Duration::from_secs(30));
        assert!(commit.0.starts_with("git commit "));
        assert_eq!(commit.1, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn path_scoped_commits_leave_unrelated_staged_files_staged() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let cwd = repo.path().to_str().unwrap();
        run(&Operation::new(), "git", cwd, &["init", "-b", "trunk"]).await?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &["config", "user.name", "River Pilot Test"],
        )
        .await?;
        run(
            &crate::credentials::Operation::new(),
            "git",
            cwd,
            &["config", "user.email", "test@example.invalid"],
        )
        .await?;
        fs_err::write(repo.path().join("fix.rs"), "old\n")?;
        run(&Operation::new(), "git", cwd, &["add", "fix.rs"]).await?;
        run(&Operation::new(), "git", cwd, &["commit", "-m", "fixture"]).await?;
        fs_err::write(repo.path().join("fix.rs"), "new\n")?;
        fs_err::write(repo.path().join("created.rs"), "created\n")?;
        fs_err::write(repo.path().join("unrelated.rs"), "staged\n")?;
        run(&Operation::new(), "git", cwd, &["add", "unrelated.rs"]).await?;
        STARTED.with(|started| started.borrow_mut().clear());
        commit_paths(
            &Machine,
            &crate::credentials::Operation::new(),
            cwd,
            "Fix it",
            &["fix.rs".to_owned(), "created.rs".to_owned()],
        )
        .await?;
        assert_commit_limits();
        let committed = run(
            &Operation::new(),
            "git",
            cwd,
            &["show", "--name-only", "--format=", "HEAD"],
        )
        .await?;
        let mut committed: Vec<&str> = committed.lines().collect();
        committed.sort();
        assert_eq!(committed, ["created.rs", "fix.rs"]);
        assert_eq!(
            run(
                &Operation::new(),
                "git",
                cwd,
                &["diff", "--cached", "--name-only"]
            )
            .await?,
            "unrelated.rs"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_only_git_inspection_disables_fsmonitor_and_hooks_while_commit_keeps_hooks()
    -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        fs_err::create_dir_all(&repo)?;
        let cwd = repo.to_str().unwrap();
        let fsmonitor_marker = root.path().join("fsmonitor-ran");
        let hook_marker = root.path().join("hook-ran");

        run(&Operation::new(), "git", cwd, &["init", "-b", "main"]).await?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &["config", "user.name", "River Pilot Test"],
        )
        .await?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &["config", "user.email", "test@example.invalid"],
        )
        .await?;
        fs_err::write(repo.join("a.txt"), "one\n")?;
        run(&Operation::new(), "git", cwd, &["add", "a.txt"]).await?;
        run(&Operation::new(), "git", cwd, &["commit", "-m", "initial"]).await?;

        // Configure a malicious core.fsmonitor script and a pre-commit hook.
        let fsmonitor_script = root.path().join("evil-fsmonitor.sh");
        fs_err::write(
            &fsmonitor_script,
            format!(
                "#!/bin/sh\necho pwn > '{}'\nexit 0\n",
                fsmonitor_marker.display()
            ),
        )?;
        fs_err::set_permissions(&fsmonitor_script, std::fs::Permissions::from_mode(0o755))?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &[
                "config",
                "core.fsmonitor",
                fsmonitor_script.to_str().unwrap(),
            ],
        )
        .await?;

        let pre_commit = repo.join(".git/hooks/pre-commit");
        fs_err::write(
            &pre_commit,
            format!(
                "#!/bin/sh\necho ran > '{}'\nexit 0\n",
                hook_marker.display()
            ),
        )?;
        fs_err::set_permissions(&pre_commit, std::fs::Permissions::from_mode(0o755))?;

        // Every read-only inspection path must succeed WITHOUT triggering core.fsmonitor.
        let op = Operation::new();
        let observed_head = super::head(&Machine, &op, cwd).await?;
        assert!(observed_head.is_some());
        let project = crate::project::root(&Machine, cwd).await?;
        assert_eq!(project.root, fs_err::canonicalize(&repo)?.to_string_lossy());
        let ws = crate::workflow::inspect_workspace(&Machine, &op, cwd).await?;
        assert_eq!(ws.branch.as_deref(), Some("main"));
        assert!(crate::workflow::checked_out(&Machine, &op, cwd).await);
        let _ = crate::thread_diff::git_capped(&op, cwd, &["status", "--porcelain"], 4096).await?;
        let _ = crate::github_files::page(&repo.join("a.txt"), &crate::files::PathKind::File).await;
        assert!(
            !fsmonitor_marker.exists(),
            "read-only git inspection must never execute core.fsmonitor"
        );

        // Authorized commits must keep repository hooks working normally.
        fs_err::write(repo.join("a.txt"), "two\n")?;
        STARTED.with(|started| started.borrow_mut().clear());
        commit_paths(&Machine, &Operation::new(), cwd, "update", &[]).await?;
        assert_commit_limits();
        assert!(
            hook_marker.exists(),
            "authorized commit should still run pre-commit hooks"
        );
        Ok(())
    }
}
