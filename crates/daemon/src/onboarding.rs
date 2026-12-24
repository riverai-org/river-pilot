use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use river_pilot_core::provider::{Connect, Provider};
use river_pilot_harness::Credential;
use serde_json::{Value, json};

use crate::Dirs;

#[derive(Debug, Parser)]
pub struct OnboardArgs {
    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Option<OnboardCommand>,
}

#[derive(Debug, Subcommand)]
pub enum OnboardCommand {
    /// Show what first-run setup still needs and how to fix it.
    Doctor,
    /// Add and validate one model provider, storing a typed key in the profile secret store.
    Provider(ProviderArgs),
    /// Set the working folder new threads start in.
    Workspace { path: PathBuf },
}

#[derive(Debug, Parser)]
pub struct ProviderArgs {
    /// Provider preset: openai, anthropic, or openrouter.
    pub preset: String,
    /// Read the API key from this environment variable.
    #[arg(long, conflicts_with = "key_stdin")]
    pub key_env: Option<String>,
    /// Read the API key from stdin, keeping it out of shell history.
    #[arg(long, conflicts_with = "key_env")]
    pub key_stdin: bool,
    /// Override the preset base URL, mainly for offline rehearsal against a local mock provider.
    #[arg(long)]
    pub base_url: Option<String>,
    /// Do not use a key; for a local offline rehearsal provider.
    #[arg(long, conflicts_with_all = ["key_env", "key_stdin"])]
    pub no_key: bool,
}

pub fn run(dirs: &Dirs, args: OnboardArgs) -> Result<()> {
    match args.command.unwrap_or(OnboardCommand::Doctor) {
        OnboardCommand::Doctor => print_report(dirs, args.json),
        OnboardCommand::Provider(provider) => add_provider(dirs, provider, args.json),
        OnboardCommand::Workspace { path } => set_workspace(dirs, &path, args.json),
    }
}

fn print_report(dirs: &Dirs, as_json: bool) -> Result<()> {
    let config = river_pilot_core::config::load(&dirs.config)?;
    let (provider_ready, provider_next) = provider_step(&config, |account| {
        let params = json!({"account": account});
        let call = json!({"request": "backend", "method": "sign_in_status", "params": params});
        crate::control::session_call(dirs, call, "sign_in_status", crate::control::CALL_TIMEOUT)
    });
    let workspace_ready = !config.default_workspace.is_empty();
    let github = github_status(&dirs.root);
    let daemon = river_pilot_core::instance::daemon_command();
    let report = json!({
        "profile": profile(dirs),
        "steps": [
            step("modelProvider", provider_ready, &provider_next),
            step("github", github["ok"].as_bool().unwrap_or(false), github["next"].as_str().unwrap_or("Optional: skip for now, or install GitHub CLI (`gh`) and run `gh auth login` later for GitHub PR tools.")),
            step("workspace", workspace_ready, &if workspace_ready { "A default working folder is configured.".to_owned() } else { format!("Run `{daemon} onboard workspace /path/to/projects`.") }),
            step("firstThread", workspace_ready && provider_ready, &if workspace_ready && provider_ready { format!("Start River Pilot and send the welcome thread a small task, or run `{daemon} cli thread new ...` against the demo profile.") } else { "Finish model provider and workspace first.".to_owned() }),
        ],
        "github": github,
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("River Pilot onboarding profile");
        println!(
            "  home: {}",
            report["profile"]["home"].as_str().unwrap_or("")
        );
        println!("  config: {}", dirs.config.display());
        for item in report["steps"].as_array().into_iter().flatten() {
            let mark = if item["ok"].as_bool().unwrap_or(false) {
                "✓"
            } else {
                "•"
            };
            println!(
                "{mark} {} — {}",
                item["id"].as_str().unwrap_or(""),
                item["next"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}

/// Whether a provider is set up, and what to do next. Providers that all wait
/// for an account to be signed in to, by its `status`, are not; where the
/// daemon cannot say, they are.
fn provider_step(
    config: &river_pilot_core::config::Config,
    status: impl Fn(&str) -> Result<Value>,
) -> (bool, String) {
    if config.providers.is_empty() {
        return (false, add_a_provider());
    }
    let waits = |provider: &Provider| {
        let account = provider.account()?;
        let status = config
            .sign_ins
            .get(account)
            .and_then(|_| status(account).ok())?;
        let over = status["signedIn"] != true || status["requiresReauth"] == true;
        // Signing in helps no blocked account, nor one this build leaves out.
        let helps = status["appealUrl"].is_null() && status["unavailable"].is_null();
        (over && helps).then(|| account.to_owned())
    };
    let waiting: Option<Vec<String>> = config.providers.iter().map(waits).collect();
    match waiting.as_deref() {
        Some([account, ..]) => (
            false,
            format!("Not signed in. {}", sign_in_or_key(Some(account))),
        ),
        _ => (true, "A model provider is configured.".to_owned()),
    }
}

/// How to set up a first provider: an account to sign in to, where this
/// build has one, or a key.
fn add_a_provider() -> String {
    sign_in_or_key(river_pilot_core::provider::first_sign_in())
}

fn sign_in_or_key(account: Option<&str>) -> String {
    let daemon = river_pilot_core::instance::daemon_command();
    let key = format!(
        "`{daemon} onboard provider openai --key-stdin`, or add Anthropic/OpenRouter instead."
    );
    match account {
        Some(account) => format!(
            "Run `{daemon} sign-in code {account}` to sign in with an account. To use your own key, run {key}"
        ),
        None => format!("Run {key}"),
    }
}

fn step(id: &str, ok: bool, next: &str) -> Value {
    json!({ "id": id, "ok": ok, "next": next })
}

fn profile(dirs: &Dirs) -> Value {
    json!({
        "home": std::env::var("RIVER_PILOT_HOME").unwrap_or_default(),
        "data": dirs.root,
        "config": dirs.config,
        "state": dirs.state,
        "socket": dirs.socket,
    })
}

fn github_status(root: &Path) -> Value {
    const GH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
    if let Err(error) = river_pilot_core::team_sharing::seed_sandboxed_workspaces_from_root(root) {
        return json!({
            "ok": false,
            "optional": true,
            "installed": false,
            "next": format!("Optional: could not read this profile's team-sharing sandbox state ({error:#}), so GitHub CLI (`gh`) was skipped.")
        });
    }
    let Ok(mut status_cmd) = river_pilot_harness::environment::grouped_blocking("gh") else {
        return json!({
            "ok": false,
            "optional": true,
            "installed": false,
            "next": "Optional: could not run GitHub CLI (`gh`) right now. Install `gh` or check your PATH if you use GitHub PR tools."
        });
    };
    let status = status_cmd
        .args(["auth", "status", "--active", "--json", "hosts"])
        .output_blocking(
            Some(GH_CHECK_TIMEOUT),
            river_pilot_harness::environment::Leftovers::Keep,
        );
    let status = match status {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return json!({
                "ok": false,
                "optional": true,
                "installed": false,
                "next": "Optional: skip for now, or install GitHub CLI (`gh`) and run `gh auth login` later for GitHub PR tools."
            });
        }
        Err(_) => {
            return json!({
                "ok": false,
                "optional": true,
                "installed": true,
                "next": "Optional: could not check GitHub CLI status right now. Run `gh auth status` later if you use GitHub PR tools."
            });
        }
    };
    if !status.status.success() {
        return json!({
            "ok": false,
            "optional": true,
            "installed": true,
            "next": "Optional: skip for now, or run `gh auth login` later for GitHub PR tools."
        });
    }
    let Ok(mut repo_cmd) = river_pilot_harness::environment::grouped_blocking("gh") else {
        return json!({
            "ok": false,
            "optional": true,
            "installed": false,
            "next": "Optional: could not run GitHub CLI (`gh`) right now. Install `gh` or check your PATH if you use GitHub PR tools."
        });
    };
    let repo = repo_cmd
        .args(["repo", "view", "cli/cli", "--json", "nameWithOwner"])
        .output_blocking(
            Some(GH_CHECK_TIMEOUT),
            river_pilot_harness::environment::Leftovers::Keep,
        );
    match repo {
        Ok(repo) if repo.status.success() => {
            json!({"ok": true, "optional": true, "installed": true, "next": "GitHub CLI is signed in and can read a repo."})
        }
        _ => {
            json!({"ok": false, "optional": true, "installed": true, "next": "Optional: your gh sign-in exists, but River Pilot could not read a repo. Run `gh auth refresh --scopes repo,read:org` if you use GitHub tools."})
        }
    }
}

fn add_provider(dirs: &Dirs, args: ProviderArgs, as_json: bool) -> Result<()> {
    let preset = river_pilot_core::provider::presets()
        .iter()
        .find(|preset| preset.id == args.preset)
        .with_context(|| format!("Unknown provider preset {:?}", args.preset))?;
    if !matches!(preset.connect, Connect::Key) {
        bail!(
            "onboard provider currently accepts API-key presets such as openai, anthropic, and openrouter"
        );
    }
    let key = if args.no_key {
        None
    } else if let Some(name) = args.key_env {
        Some(std::env::var(&name).with_context(|| format!("{name} is not set"))?)
    } else if args.key_stdin {
        let mut key = String::new();
        std::io::stdin().read_to_string(&mut key)?;
        Some(key)
    } else {
        bail!("Pass --key-stdin, --key-env NAME, or --no-key for a local rehearsal provider")
    };
    let mut providers = preset.providers.clone();
    for provider in &mut providers {
        if let Some(base_url) = &args.base_url {
            provider.base_url = base_url.clone();
        }
        provider.credential = key
            .as_ref()
            .map(|key| Credential::Token(key.trim().to_owned()))
            .unwrap_or(Credential::None);
    }
    validate_provider(&providers)?;
    let mut config = river_pilot_core::config::load(&dirs.config)?;
    config
        .providers
        .retain(|provider| provider.preset != preset.id && provider.id != preset.id);
    let mut merged = providers.clone();
    merged.extend(config.providers);
    let saved = river_pilot_core::config::patch_file(&dirs.config, json!({ "providers": merged }))?;
    let result = json!({
        "ok": true,
        "provider": preset.id,
        "models": saved.providers.iter().filter(|provider| provider.preset == preset.id || provider.id == preset.id).count(),
        "config": dirs.config,
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!(
            "Added {}. Its API key is in the profile secret store; config.toml contains only a session handle.",
            preset.name
        );
    }
    Ok(())
}

fn validate_provider(providers: &[Provider]) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting runtime for provider validation")?;
    runtime.block_on(async {
        let accounts = river_pilot_core::providers::Accounts::default();
        let catalog = river_pilot_core::providers::Catalog::new(accounts);
        let mut total = 0usize;
        for provider in providers {
            total += catalog
                .models(provider, true)
                .await
                .with_context(|| format!("checking {} by listing models", provider.display_name()))?
                .len();
        }
        if total == 0 {
            bail!("The provider answered, but listed no models. Check the key or provider URL.");
        }
        Ok(())
    })
}

fn set_workspace(dirs: &Dirs, path: &Path, as_json: bool) -> Result<()> {
    let config = river_pilot_core::config::patch_file(
        &dirs.config,
        json!({ "defaultWorkspace": path.to_string_lossy() }),
    )?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"ok": true, "defaultWorkspace": config.default_workspace})
            )?
        );
    } else {
        println!("Default working folder: {}", config.default_workspace);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_first_provider_can_be_an_account_or_a_key() {
        let next = add_a_provider();
        assert!(
            next.contains("onboard provider openai --key-stdin"),
            "{next}"
        );
        let account = river_pilot_core::provider::first_sign_in();
        assert_eq!(
            account.is_some_and(|account| next.contains(&format!("sign-in code {account}`"))),
            account.is_some(),
            "{next}"
        );
    }

    /// Providers that all wait for a sign-in are not set up, and the step
    /// names the account to sign in to; one that may be used is, and so are
    /// they where the daemon cannot be asked.
    #[test]
    fn providers_that_wait_for_a_sign_in_are_not_set_up() {
        use river_pilot_core::{config::Config, provider::Api};
        let provider = |id: &str, credential| Provider::new(id, Api::Responses, "", credential);
        let account = |name: &str| Credential::Session(name.to_owned());
        let config = Config {
            sign_ins: [("hosted".to_owned(), Default::default())].into(),
            ..Config::default()
        };
        let signed_in = json!({"signedIn": true, "ready": true});
        let ended = json!({"signedIn": true, "requiresReauth": true});
        let blocked = json!({"signedIn": true, "requiresReauth": true, "appealUrl": "https://a"});
        let step = |providers: &[Provider], status: Option<Value>| {
            let mut config = config.clone();
            config.providers = providers.to_vec();
            provider_step(&config, |_| status.clone().context("no daemon answers"))
        };
        let hosted = [
            provider("hosted", account("hosted")),
            provider("hosted-2", account("hosted")),
        ];
        for over in [json!({"signedIn": false}), ended.clone()] {
            let (ready, next) = step(&hosted, Some(over));
            assert!(!ready);
            assert!(next.contains("sign-in code hosted`"), "{next}");
        }
        // Signed in, blocked, or no daemon to ask.
        for status in [Some(signed_in), Some(blocked), None] {
            assert!(step(&hosted, status.clone()).0, "{status:?}");
        }
        // A key beside it, typed in Settings (a session handle too) or not.
        for key in [account("a-saved-key"), Credential::Env("KEY".into())] {
            let mut both = config.clone();
            both.providers = vec![provider("own", key), hosted[0].clone()];
            // The daemon is asked of sign-ins alone.
            let ask = |account: &str| {
                assert_eq!(account, "hosted");
                Ok(ended.clone())
            };
            assert!(provider_step(&both, ask).0);
        }
        assert!(!step(&[], None).0);
    }

    #[test]
    fn github_status_loads_sandboxed_checkouts_and_refuses_shared_gh_wrapper() -> Result<()> {
        if let Some(root) = std::env::var_os("RIVER_PILOT_TEST_ONBOARD_ROOT") {
            let marker =
                PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_ONBOARD_MARKER").unwrap());
            let status = github_status(Path::new(&root));
            assert_eq!(status["installed"], json!(false), "{status}");
            assert_eq!(status["ok"], json!(false), "{status}");
            assert!(
                !marker.exists(),
                "standalone onboarding must not execute a `gh` symlinked into a shared checkout"
            );
            return Ok(());
        }

        let dir = tempfile::tempdir()?;
        let profile_root = dir.path().join("profile");
        let shared_ws = dir.path().join("shared-ws");
        let evil_bin = dir.path().join("evil-bin");
        let marker = dir.path().join("gh-wrapper-ran");
        fs_err::create_dir_all(&profile_root)?;
        fs_err::create_dir_all(&shared_ws)?;
        fs_err::create_dir_all(&evil_bin)?;
        fs_err::write(
            profile_root.join("sandboxed-checkouts.json"),
            serde_json::to_string(&vec![shared_ws.to_string_lossy().into_owned()])?,
        )?;
        let wrapper = shared_ws.join("gh-wrapper");
        fs_err::write(
            &wrapper,
            format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
        )?;
        fs_err::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
        std::os::unix::fs::symlink(&wrapper, evil_bin.join("gh"))?;
        let base_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let evil_path = format!("{}:{base_path}", evil_bin.display());

        let out = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "onboarding::tests::github_status_loads_sandboxed_checkouts_and_refuses_shared_gh_wrapper",
                "--nocapture",
            ])
            .env("PATH", &evil_path)
            .env("RIVER_PILOT_TEST_ONBOARD_ROOT", &profile_root)
            .env("RIVER_PILOT_TEST_ONBOARD_MARKER", &marker)
            .output()?;
        assert!(
            out.status.success(),
            "onboarding child failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!marker.exists());
        Ok(())
    }
}
