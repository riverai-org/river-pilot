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
    let provider_ready = !config.providers.is_empty();
    let workspace_ready = !config.default_workspace.is_empty();
    let github = github_status();
    let report = json!({
        "profile": profile(dirs),
        "steps": [
            step("modelProvider", provider_ready, if provider_ready { "A model provider is configured." } else { "Run `river-pilot-daemon onboard provider openai --key-stdin`, or add Anthropic/OpenRouter instead." }),
            step("github", github["ok"].as_bool().unwrap_or(false), github["next"].as_str().unwrap_or("Optional: skip for now, or install GitHub CLI (`gh`) and run `gh auth login` later for GitHub PR tools.")),
            step("workspace", workspace_ready, if workspace_ready { "A default working folder is configured." } else { "Run `river-pilot-daemon onboard workspace /path/to/projects`." }),
            step("firstThread", workspace_ready && provider_ready, if workspace_ready && provider_ready { "Start River Pilot and send the welcome thread a small task, or run `river-pilot-daemon cli thread new ...` against the demo profile." } else { "Finish model provider and workspace first." }),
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

fn github_status() -> Value {
    const GH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
    let status = river_pilot_harness::environment::Grouped::new("gh")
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
    let repo = river_pilot_harness::environment::Grouped::new("gh")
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
