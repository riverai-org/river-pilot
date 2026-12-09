use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use minisign_verify::{PublicKey, Signature};
use reqwest::{
    StatusCode,
    header::{ACCEPT, AUTHORIZATION, LOCATION, USER_AGENT},
};
use river_pilot_process::Grouped;
use serde::Deserialize;
use tracing::debug;
use url::Url;

use crate::{
    process,
    state::{Build, BuildId, Channel},
};

/// The GitHub repository whose releases publish River Pilot's builds and channels.
pub const REPOSITORY: &str = "riverai-org/river-pilot";

/// Active GitHub repository for the current distribution flavor.
pub fn repository() -> &'static str {
    crate::flavor::current().repository
}

/// The updater's minisign public key, base64-encoded as `tauri signer`
/// writes it. A fresh checkout carries a placeholder, which verifies nothing;
/// the release setup in docs/releasing.md replaces it.
const PUBLIC_KEY: &str = include_str!("updater.pub");
const PUBLIC_KEY_PLACEHOLDER: &str = "UPDATER_PUBLIC_KEY_PLACEHOLDER";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub(crate) const API_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_COMPARE_STREAM_BYTES: u64 = 64 * 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const USER_AGENT_VALUE: &str = concat!("river-pilot-installer/", env!("CARGO_PKG_VERSION"));
const GITHUB_API_VERSION_HEADER: &str = "X-GitHub-Api-Version";
const GITHUB_API_VERSION: &str = "2022-11-28";

/// Structured access failure when GitHub denies unauthenticated access or
/// rate-limits a release check. Callers (such as `swap_guard`) can inspect this
/// without parsing prose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessError {
    /// HTTP 401/403/404 without a working authenticated fallback (for example a
    /// private repository or a missing channel/release).
    UnauthorizedOrNotFound {
        status: u16,
        repository: String,
        detail: String,
    },
    /// GitHub API rate limit exceeded (HTTP 403/429).
    RateLimited,
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited => f.write_str("GitHub API rate limit exceeded; try again later"),
            Self::UnauthorizedOrNotFound {
                status: 404,
                repository,
                detail,
            } => write!(
                f,
                "{detail} was not found on {repository} (HTTP 404). If the repository is private, set GITHUB_TOKEN or sign in with GitHub CLI"
            ),
            Self::UnauthorizedOrNotFound {
                status,
                repository,
                detail,
            } => write!(
                f,
                "GitHub denied access to {detail} on {repository} (HTTP {status}). If the repository is private, set GITHUB_TOKEN or sign in with GitHub CLI"
            ),
        }
    }
}

impl std::error::Error for AccessError {}

/// What a channel's pointer release currently publishes.
#[derive(Debug)]
pub struct Pointer {
    pub build: BuildId,
    /// Optional monotonic UTC Unix epoch build timestamp (seconds), absent on
    /// pointer releases published before this field was added.
    pub build_timestamp: Option<u64>,
    /// Validated GitHub REST API asset path (`repos/{repo}/releases/assets/{id}`)
    /// or validated direct public download URL
    /// (`https://github.com/{repo}/releases/download/{tag}/{file}`).
    pub manifest: String,
}

#[derive(Debug)]
pub struct Manifest {
    pub build: Build,
    pub build_timestamp: Option<u64>,
    pub notes: Option<String>,
    /// Optional direct public download URL tried first (zero GitHub API calls).
    direct_archive: Option<String>,
    /// Validated GitHub REST API asset path (`repos/{repo}/releases/assets/{id}`),
    /// or empty if the manifest only carried a direct download URL.
    archive: String,
    signature: String,
}

/// Validated release asset reference: either the GitHub REST API asset path or
/// a direct public release download URL, always confined to [`repository`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AssetTarget {
    Api(String),
    Direct(String),
}

/// Allowed origins and credentials for one release transport call.
/// Production always uses `Transport::production()`; unit tests inject local
/// loopback origins, optional tokens, and optional `gh` paths without mutating
/// process-global environment variables.
#[derive(Clone, Debug)]
struct Transport {
    github_origin: String,
    api_origin: String,
    https_only: bool,
    #[cfg(test)]
    extra_allowed_hosts: Vec<String>,
    token: Option<String>,
    gh_binary: Option<PathBuf>,
    max_metadata_bytes: u64,
    max_archive_bytes: u64,
}

impl Transport {
    fn production() -> Self {
        Self {
            github_origin: "https://github.com".to_owned(),
            api_origin: "https://api.github.com".to_owned(),
            https_only: true,
            #[cfg(test)]
            extra_allowed_hosts: Vec::new(),
            token: env_github_token(),
            gh_binary: gh_binary().ok(),
            max_metadata_bytes: MAX_METADATA_BYTES,
            max_archive_bytes: MAX_ARCHIVE_BYTES,
        }
    }

    fn is_api_origin(&self, url: &Url) -> bool {
        Url::parse(&self.api_origin).is_ok_and(|api| url.origin() == api.origin())
    }

    fn is_allowed_host(&self, url: &Url) -> bool {
        if self.https_only && (url.scheme() != "https" || url.port().is_some()) {
            return false;
        }
        if !matches!(url.scheme(), "https" | "http") {
            return false;
        }
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        let Some(host) = url.host_str() else {
            return false;
        };
        let host_lower = host.to_ascii_lowercase();
        if is_github_release_host(&host_lower) {
            return true;
        }
        #[cfg(test)]
        if self
            .extra_allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&host_lower))
        {
            return true;
        }
        false
    }

    fn direct_download_url(&self, repo: &str, tag: &str, filename: &str) -> Result<Url> {
        validate_tag(tag)?;
        validate_asset_filename(filename)?;
        Url::parse(&format!(
            "{}/{repo}/releases/download/{tag}/{filename}",
            self.github_origin.trim_end_matches('/')
        ))
        .context("Constructing release download URL")
    }

    fn api_url(&self, path: &str) -> Result<Url> {
        let trimmed = path.trim_start_matches('/');
        Url::parse(&format!(
            "{}/{trimmed}",
            self.api_origin.trim_end_matches('/')
        ))
        .context("Constructing GitHub API URL")
    }

    fn rewrite_direct_url(&self, url: &str) -> Result<Url> {
        let rewritten = if let Some(rest) = url.strip_prefix("https://github.com/") {
            format!("{}/{rest}", self.github_origin.trim_end_matches('/'))
        } else {
            url.to_owned()
        };
        Url::parse(&rewritten).context("Parsing direct download URL")
    }
}

/// Hosts that GitHub release downloads and API endpoints may redirect to.
fn is_github_release_host(host: &str) -> bool {
    if matches!(host, "github.com" | "api.github.com") {
        return true;
    }
    let Some(prefix) = host.strip_suffix(".githubusercontent.com") else {
        return false;
    };
    !prefix.is_empty()
        && !prefix.starts_with('.')
        && !prefix.ends_with('.')
        && prefix.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub fn pointer(channel: Channel) -> Result<Pointer> {
    let tag = channel.pointer_tag();
    pointer_for_tag(&tag)
        .with_context(|| format!("Reading the River Pilot {} channel ({tag})", channel.name()))
}

/// Reads the authoritative pointer JSON (`build_id`, `manifest_url`) from
/// `tag`'s release `.body` over direct HTTPS (unauthenticated first, falling
/// back to `GH_TOKEN`/`GITHUB_TOKEN` and optional `gh` CLI only when GitHub
/// refuses anonymous access).
pub(crate) fn pointer_for_tag(tag: &str) -> Result<Pointer> {
    pointer_for_tag_with(&Transport::production(), repository(), tag)
}

fn pointer_for_tag_with(transport: &Transport, repo: &str, tag: &str) -> Result<Pointer> {
    #[derive(Deserialize)]
    struct Body {
        build_id: String,
        manifest_url: String,
        #[serde(default)]
        build_timestamp: Option<u64>,
    }
    validate_tag(tag)?;

    // Authoritative single source of truth: the pointer release's `.body`.
    // Failing closed when anonymous API access is rate-limited (instead of
    // substituting `/releases/latest`) ensures a DMG-less rollback can never
    // serve a withdrawn build; background checks back off quietly and retry.
    let body_bytes = fetch_release_body_with(transport, repo, tag)?;
    let body: Body = serde_json::from_slice(&body_bytes)
        .with_context(|| format!("Parsing the {tag} release body"))?;
    let manifest = match parse_asset_target(&body.manifest_url, repo)? {
        AssetTarget::Api(path) | AssetTarget::Direct(path) => path,
    };
    Ok(Pointer {
        build: BuildId::parse(&body.build_id)?,
        build_timestamp: body.build_timestamp.filter(|&ts| ts > 0),
        manifest,
    })
}

/// Fetches the raw `latest.json` manifest bytes for `pointer` on `channel`:
/// direct CDN `https://github.com/{repo}/releases/download/{build_tag}/latest.json`
/// first, then the pointer's manifest asset URL via HTTPS API -> token -> `gh`.
pub(crate) fn manifest_bytes(pointer: &Pointer, channel: Channel) -> Result<Vec<u8>> {
    let build_tag = crate::flavor::current().build_release_tag(&Build {
        id: pointer.build.clone(),
        channel,
    });
    manifest_bytes_with(
        &Transport::production(),
        repository(),
        Some(&build_tag),
        pointer,
    )
}

/// Reads the raw `latest.json` bytes published on `channel_tag` (for example
/// `"river-pilot/main"`), for callers such as `swap_guard`.
pub fn published_manifest(channel_tag: &str) -> Result<Vec<u8>> {
    published_manifest_with(&Transport::production(), repository(), channel_tag)
}

fn published_manifest_with(
    transport: &Transport,
    repo: &str,
    channel_tag: &str,
) -> Result<Vec<u8>> {
    let pointer = pointer_for_tag_with(transport, repo, channel_tag)
        .with_context(|| format!("reading the {channel_tag} release"))?;
    let flavor = crate::flavor::current();
    let build_tag = if channel_tag == flavor.release_pointer_tag() {
        Some(flavor.build_release_tag(&Build {
            id: pointer.build.clone(),
            channel: Channel::Release,
        }))
    } else if channel_tag == flavor.main_pointer_tag() {
        Some(flavor.build_release_tag(&Build {
            id: pointer.build.clone(),
            channel: Channel::Main,
        }))
    } else {
        None
    };
    manifest_bytes_with(transport, repo, build_tag.as_deref(), &pointer)
        .with_context(|| format!("downloading the {channel_tag} manifest"))
}

fn manifest_bytes_with(
    transport: &Transport,
    repo: &str,
    build_tag: Option<&str>,
    pointer: &Pointer,
) -> Result<Vec<u8>> {
    let direct_url = if pointer.manifest.starts_with("https://") {
        Some(transport.rewrite_direct_url(&pointer.manifest)?)
    } else if let Some(tag) = build_tag {
        Some(transport.direct_download_url(repo, tag, "latest.json")?)
    } else {
        None
    };
    let api_path = (!pointer.manifest.starts_with("https://") && !pointer.manifest.is_empty())
        .then_some(pointer.manifest.as_str());
    fetch_asset_bytes_with(
        transport,
        repo,
        direct_url.as_ref(),
        api_path,
        &format!("the River Pilot {} manifest", pointer.build),
        API_TIMEOUT,
        transport.max_metadata_bytes,
    )
}

pub fn manifest(pointer: &Pointer, channel: Channel, platform: &str) -> Result<Manifest> {
    let bytes = manifest_bytes(pointer, channel)
        .with_context(|| format!("Downloading the River Pilot {} manifest", pointer.build))?;
    parse_manifest(&bytes, pointer, channel, platform)
}

fn parse_manifest(
    bytes: &[u8],
    pointer: &Pointer,
    channel: Channel,
    platform: &str,
) -> Result<Manifest> {
    #[derive(Deserialize)]
    struct Archive {
        signature: String,
        url: String,
        #[serde(default)]
        download_url: Option<String>,
    }
    #[derive(Deserialize)]
    struct Body {
        version: String,
        build_id: String,
        #[serde(default)]
        build_timestamp: Option<u64>,
        notes: Option<String>,
        platforms: BTreeMap<String, Archive>,
    }
    let repo = repository();
    let body: Body = serde_json::from_slice(bytes).context("Parsing the River Pilot manifest")?;
    let build = Build::from_version(&body.version)?;
    ensure!(
        body.build_id == pointer.build.as_str() && build.id == pointer.build,
        "The {} channel points at {} but its manifest describes {} ({})",
        channel.name(),
        pointer.build,
        body.build_id,
        body.version
    );
    ensure!(
        build.channel == channel,
        "The {} channel published a {} build",
        channel.name(),
        build.channel.name()
    );
    let manifest_timestamp = body.build_timestamp.filter(|&ts| ts > 0);
    if let (Some(pointer_ts), Some(manifest_ts)) = (pointer.build_timestamp, manifest_timestamp) {
        ensure!(
            pointer_ts == manifest_ts,
            "The {} channel pointer for {} records build_timestamp {pointer_ts} but its manifest records {manifest_ts}",
            channel.name(),
            pointer.build
        );
    }
    let archive = body.platforms.get(platform).with_context(|| {
        format!(
            "The River Pilot {} manifest has no {platform} build; it publishes {:?}",
            pointer.build,
            body.platforms.keys().collect::<Vec<_>>()
        )
    })?;
    let (mut direct_archive, api_archive) = match parse_asset_target(&archive.url, repo)? {
        AssetTarget::Api(path) => (None, path),
        AssetTarget::Direct(url) => (Some(url), String::new()),
    };
    if let Some(download_url) = archive.download_url.as_deref() {
        direct_archive = Some(validate_direct_download_url(download_url, repo)?);
    } else if direct_archive.is_none() {
        direct_archive = default_direct_archive_url(&build, platform);
    }
    Ok(Manifest {
        build,
        build_timestamp: manifest_timestamp.or(pointer.build_timestamp),
        notes: body.notes,
        direct_archive,
        archive: api_archive,
        signature: archive.signature.clone(),
    })
}

/// Deterministic public GitHub Releases download URL for standard open-source
/// platform archives so existing manifests (whose `url` is an API asset URL)
/// still download directly from GitHub's CDN with zero API calls.
pub(crate) fn default_direct_archive_url(build: &Build, platform: &str) -> Option<String> {
    let flavor = crate::flavor::current();
    if flavor.flavor_id != "oss" {
        return None;
    }
    let filename = match platform {
        "darwin-aarch64" => "River-Pilot.app.tar.gz",
        "linux-aarch64" => "river-pilot-daemon-linux-aarch64.tar.gz",
        "linux-x86_64" => "river-pilot-daemon-linux-x86_64.tar.gz",
        "linux-desktop-aarch64" => "River-Pilot-linux-desktop-aarch64.tar.gz",
        "linux-desktop-x86_64" => "River-Pilot-linux-desktop-x86_64.tar.gz",
        "windows-x86_64" => "River-Pilot-windows-x86_64.tar.gz",
        _ => return None,
    };
    let tag = flavor.build_release_tag(build);
    Some(format!(
        "https://github.com/{}/releases/download/{tag}/{filename}",
        flavor.repository
    ))
}

/// Downloads the archive into `directory` and returns its verified bytes.
pub fn download(
    manifest: &Manifest,
    directory: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    download_with(
        &Transport::production(),
        repository(),
        manifest,
        directory,
        progress,
    )
}

fn download_with(
    transport: &Transport,
    repo: &str,
    manifest: &Manifest,
    directory: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    fs_err::create_dir_all(directory)?;
    let path = directory.join(format!(
        "{}.{}.tar.gz",
        manifest.build.id,
        std::process::id()
    ));
    let direct_url = manifest
        .direct_archive
        .as_deref()
        .map(|url| transport.rewrite_direct_url(url))
        .transpose()?;
    let api_path = (!manifest.archive.is_empty()).then_some(manifest.archive.as_str());
    let result = download_asset_with(
        transport,
        repo,
        direct_url.as_ref(),
        api_path,
        &path,
        &format!("River Pilot {}", manifest.build.id),
        DOWNLOAD_TIMEOUT,
        transport.max_archive_bytes,
        progress,
    )
    .with_context(|| format!("Downloading River Pilot {}", manifest.build.id))
    .and_then(|bytes| {
        verify(&bytes, &manifest.signature)
            .with_context(|| format!("Verifying the River Pilot {} archive", manifest.build.id))?;
        Ok(bytes)
    });
    let _ = fs_err::remove_file(&path);
    result
}

pub fn verify(bytes: &[u8], signature: &str) -> Result<()> {
    let public_key = crate::flavor::current()
        .updater_public_key
        .unwrap_or(PUBLIC_KEY);
    ensure!(
        public_key.trim() != PUBLIC_KEY_PLACEHOLDER,
        "This build has no updater public key, so it cannot verify an update; set crates/installer/src/updater.pub (docs/releasing.md)"
    );
    let key = decode_text(public_key.trim()).context("Decoding the updater public key")?;
    let key = PublicKey::decode(&key).context("Parsing the updater public key")?;
    let signature = decode_text(signature.trim()).context("Decoding the archive signature")?;
    let signature = Signature::decode(&signature).context("Parsing the archive signature")?;
    key.verify(bytes, &signature, true)
        .context("The archive signature does not match the River Pilot updater key")?;
    Ok(())
}

fn decode_text(base64: &str) -> Result<String> {
    Ok(String::from_utf8(STANDARD.decode(base64)?)?)
}

/// Fetches a release file directly from `https://github.com/{repo}/releases/download/{tag}/{filename}`
/// without touching GitHub's REST API. Returns `Ok(Some(bytes))` on 200,
/// `Ok(None)` on 401/403/404 so the caller can fall back to the authenticated
/// release API on private repositories, and `Err` on transport/5xx/size errors.
pub(crate) fn try_direct_release_file(
    tag: &str,
    filename: &str,
    timeout: Duration,
    max_bytes: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Option<Vec<u8>>> {
    let transport = Transport::production();
    let repo = repository();
    let url = transport.direct_download_url(repo, tag, filename)?;
    match download_direct_public(&transport, repo, &url, timeout, max_bytes, progress)? {
        DirectOutcome::Ok(bytes) => Ok(Some(bytes)),
        DirectOutcome::Fallback { .. } => Ok(None),
    }
}

/// The bytes of a release asset, by its `asset_path` (direct HTTPS API -> token
/// -> optional `gh` fallback).
pub fn asset(path: &str) -> Result<Vec<u8>> {
    fetch_asset_bytes_with(
        &Transport::production(),
        repository(),
        None,
        Some(path),
        "release asset",
        API_TIMEOUT,
        MAX_METADATA_BYTES,
    )
}

/// Downloads a release asset, trying `direct_url` first (when supplied) and
/// falling back to `api_path` (HTTPS API -> token -> optional `gh`).
pub(crate) fn download_asset_sources(
    direct_url: Option<&str>,
    api_path: Option<&str>,
    path: &Path,
    detail: &str,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    let transport = Transport::production();
    let direct = direct_url
        .map(|url| transport.rewrite_direct_url(url))
        .transpose()?;
    let result = download_asset_with(
        &transport,
        repository(),
        direct.as_ref(),
        api_path,
        path,
        detail,
        DOWNLOAD_TIMEOUT,
        transport.max_archive_bytes,
        progress,
    );
    let _ = fs_err::remove_file(path);
    result
}

/// The `asset_path` of each asset of the release tagged `tag`, by name.
pub fn assets(tag: &str) -> Result<BTreeMap<String, String>> {
    assets_with(&Transport::production(), repository(), tag)
}

fn assets_with(transport: &Transport, repo: &str, tag: &str) -> Result<BTreeMap<String, String>> {
    #[derive(Deserialize)]
    struct Release {
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        url: String,
    }
    validate_tag(tag)?;
    let api_path = format!("repos/{repo}/releases/tags/{tag}");
    let body = fetch_api_json_with(
        transport,
        repo,
        &api_path,
        &format!("release {tag}"),
        API_TIMEOUT,
    )
    .with_context(|| format!("Reading the assets of the {tag} release"))?;
    let release: Release =
        serde_json::from_slice(&body).with_context(|| format!("Parsing the {tag} assets"))?;
    release
        .assets
        .into_iter()
        .map(|asset| Ok((asset.name, asset_path_for(&asset.url, repo)?)))
        .collect()
}

/// GitHub's comparison status of commit `head` to commit `base`
/// (`ahead`, `behind`, `identical`, or `diverged`), via direct HTTPS with
/// token / optional `gh` fallback.
pub(crate) fn compare_commits(base: &str, head: &str) -> Result<String> {
    compare_commits_with(&Transport::production(), repository(), base, head)
}

fn compare_commits_with(
    transport: &Transport,
    repo: &str,
    base: &str,
    head: &str,
) -> Result<String> {
    validate_commit_sha(base)?;
    validate_commit_sha(head)?;
    // Request at most 1 commit page and stream-parse only the top-level
    // `.status` string in O(1) memory so large comparisons with huge file
    // patches never trip the 4 MiB metadata buffer limit.
    let api_path = format!("repos/{repo}/compare/{base}...{head}?per_page=1");
    let detail = format!("commit comparison {base}...{head}");
    let url = transport.api_url(&api_path)?;
    let http_result = fetch_api_with_token_retry(
        transport,
        &url,
        Some("application/vnd.github+json"),
        API_TIMEOUT,
        MAX_COMPARE_STREAM_BYTES,
        BodyMode::TopLevelJsonStatus,
        &mut |_, _| {},
    )?;
    match http_result {
        HttpOutcome::Ok(bytes) => String::from_utf8(bytes)
            .context("Parsing GitHub's commit comparison status")
            .map(|s| s.trim().to_owned()),
        HttpOutcome::Status {
            status: 404,
            detail: http_detail,
            ..
        } if is_no_common_ancestor(&http_detail) => {
            debug!(
                api_path,
                "GitHub compare API reported no common ancestor; treating builds as diverged"
            );
            Ok("diverged".to_owned())
        }
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } if matches!(status, 401 | 403 | 404 | 429) => {
            if let Some(gh_path) = transport.gh_binary.as_deref() {
                debug!(
                    api_path,
                    status, "direct GitHub compare API returned {status}; trying gh CLI fallback"
                );
                match run_gh_fallback(
                    gh_path,
                    &["api", &api_path, "--jq", ".status"],
                    API_TIMEOUT,
                    transport.max_metadata_bytes,
                ) {
                    Ok(bytes) => {
                        return Ok(String::from_utf8_lossy(&bytes).trim().to_owned());
                    }
                    Err(GhFallbackError::NoCommonAncestor) => {
                        debug!(
                            api_path,
                            "gh compare fallback reported no common ancestor; treating builds as diverged"
                        );
                        return Ok("diverged".to_owned());
                    }
                    Err(GhFallbackError::NotSignedIn) => {}
                    Err(GhFallbackError::RateLimited) => {
                        return Err(anyhow::Error::new(AccessError::RateLimited));
                    }
                    Err(GhFallbackError::Other(msg)) => {
                        if rate_limited {
                            return Err(anyhow::Error::new(AccessError::RateLimited));
                        }
                        bail!("{msg}");
                    }
                }
            }
            Err(http_status_error(
                status,
                rate_limited,
                &http_detail,
                repo,
                &detail,
            ))
        }
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } => Err(http_status_error(
            status,
            rate_limited,
            &http_detail,
            repo,
            &detail,
        )),
    }
}

/// Only our repository's asset API ever receives GitHub credentials.
#[cfg(test)]
pub fn asset_path(url: &str) -> Result<String> {
    asset_path_for(url, repository())
}

fn asset_path_for(url: &str, repo: &str) -> Result<String> {
    let prefix = format!("https://api.github.com/repos/{repo}/releases/assets/");
    let id = url.strip_prefix(&prefix).unwrap_or_default();
    ensure!(
        !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()),
        "River Pilot release assets must use the {repo} GitHub asset API: {url}"
    );
    Ok(format!("repos/{repo}/releases/assets/{id}"))
}

/// Validates a manifest/pointer asset URL: either our repository's GitHub
/// asset API URL or a direct public release download URL for our repository.
pub(crate) fn parse_asset_target(url: &str, repo: &str) -> Result<AssetTarget> {
    if let Ok(api) = asset_path_for(url, repo) {
        return Ok(AssetTarget::Api(api));
    }
    if let Ok(direct) = validate_direct_download_url(url, repo) {
        return Ok(AssetTarget::Direct(direct));
    }
    bail!("River Pilot release assets must belong to {repo}: {url}");
}

/// Validates a direct public GitHub release download URL:
/// `https://github.com/{repo}/releases/download/{tag}/{filename}` with no
/// query, fragment, userinfo, or path traversal.
pub(crate) fn validate_direct_download_url(url: &str, repo: &str) -> Result<String> {
    let prefix = format!("https://github.com/{repo}/releases/download/");
    let rest = url
        .strip_prefix(&prefix)
        .with_context(|| format!("Direct release URL is outside {repo}: {url}"))?;
    let parsed = Url::parse(url).with_context(|| format!("Invalid release URL: {url}"))?;
    ensure!(
        parsed.scheme() == "https"
            && parsed.host_str() == Some("github.com")
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "Invalid direct release URL: {url}"
    );
    let (tag, filename) = rest
        .rsplit_once('/')
        .with_context(|| format!("Direct release URL missing filename: {url}"))?;
    validate_tag(tag)?;
    validate_asset_filename(filename)?;
    Ok(url.to_owned())
}

fn validate_tag(tag: &str) -> Result<()> {
    ensure!(
        !tag.is_empty()
            && !tag.starts_with('/')
            && !tag.ends_with('/')
            && tag.split('/').all(|segment| {
                !segment.is_empty()
                    && segment != "."
                    && segment != ".."
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            }),
        "Invalid release tag: {tag:?}"
    );
    Ok(())
}

fn validate_asset_filename(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|byte| { byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') }),
        "Invalid release asset filename: {name:?}"
    );
    Ok(())
}

fn validate_commit_sha(sha: &str) -> Result<()> {
    ensure!(
        (7..=40).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid commit SHA: {sha:?}"
    );
    Ok(())
}

fn fetch_release_body_with(transport: &Transport, repo: &str, tag: &str) -> Result<Vec<u8>> {
    #[derive(Deserialize)]
    struct Release {
        body: String,
    }
    let api_path = format!("repos/{repo}/releases/tags/{tag}");
    let raw = fetch_api_json_with(
        transport,
        repo,
        &api_path,
        &format!("release {tag}"),
        API_TIMEOUT,
    )?;
    let release: Release =
        serde_json::from_slice(&raw).with_context(|| format!("Parsing the {tag} release JSON"))?;
    Ok(release.body.into_bytes())
}

#[derive(Debug)]
enum DirectOutcome {
    Ok(Vec<u8>),
    Fallback {
        status: u16,
        rate_limited: bool,
        detail: String,
    },
}

fn download_direct_public(
    transport: &Transport,
    repo: &str,
    url: &Url,
    timeout: Duration,
    max_bytes: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<DirectOutcome> {
    let outcome = run_http_download(
        transport,
        url,
        None,
        None,
        timeout,
        max_bytes,
        BodyMode::Buffer,
        progress,
    )?;
    match outcome {
        HttpOutcome::Ok(bytes) => Ok(DirectOutcome::Ok(bytes)),
        HttpOutcome::Status {
            status,
            rate_limited,
            detail,
        } if matches!(status, 401 | 403 | 404 | 429) => Ok(DirectOutcome::Fallback {
            status,
            rate_limited,
            detail,
        }),
        HttpOutcome::Status {
            status,
            rate_limited,
            detail,
        } => Err(http_status_error(
            status,
            rate_limited,
            &detail,
            repo,
            url.path(),
        )),
    }
}

fn fetch_api_json_with(
    transport: &Transport,
    repo: &str,
    api_path: &str,
    detail: &str,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let url = transport.api_url(api_path)?;
    let http_result = fetch_api_with_token_retry(
        transport,
        &url,
        Some("application/vnd.github+json"),
        timeout,
        transport.max_metadata_bytes,
        BodyMode::Buffer,
        &mut |_, _| {},
    )?;
    match http_result {
        HttpOutcome::Ok(bytes) => Ok(bytes),
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } if matches!(status, 401 | 403 | 404 | 429) => {
            if let Some(gh_path) = transport.gh_binary.as_deref() {
                debug!(
                    api_path,
                    status, "direct GitHub API request returned {status}; trying gh CLI fallback"
                );
                match run_gh_fallback(
                    gh_path,
                    &["api", api_path],
                    timeout,
                    transport.max_metadata_bytes,
                ) {
                    Ok(bytes) => return Ok(bytes),
                    Err(GhFallbackError::NotSignedIn | GhFallbackError::NoCommonAncestor) => {}
                    Err(GhFallbackError::RateLimited) => {
                        return Err(anyhow::Error::new(AccessError::RateLimited));
                    }
                    Err(GhFallbackError::Other(msg)) => {
                        if rate_limited {
                            return Err(anyhow::Error::new(AccessError::RateLimited));
                        }
                        bail!("{msg}");
                    }
                }
            }
            Err(http_status_error(
                status,
                rate_limited,
                &http_detail,
                repo,
                detail,
            ))
        }
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } => Err(http_status_error(
            status,
            rate_limited,
            &http_detail,
            repo,
            detail,
        )),
    }
}

fn fetch_asset_bytes_with(
    transport: &Transport,
    repo: &str,
    direct_url: Option<&Url>,
    api_path: Option<&str>,
    detail: &str,
    timeout: Duration,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    download_asset_core(
        transport,
        repo,
        direct_url,
        api_path,
        None,
        detail,
        timeout,
        max_bytes,
        &mut |_, _| {},
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit transport, limits, optional temp file, and progress callback for direct-first downloads"
)]
fn download_asset_with(
    transport: &Transport,
    repo: &str,
    direct_url: Option<&Url>,
    api_path: Option<&str>,
    temp_path: &Path,
    detail: &str,
    timeout: Duration,
    max_bytes: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    download_asset_core(
        transport,
        repo,
        direct_url,
        api_path,
        Some(temp_path),
        detail,
        timeout,
        max_bytes,
        progress,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared direct-first download + API + optional gh fallback implementation"
)]
fn download_asset_core(
    transport: &Transport,
    repo: &str,
    direct_url: Option<&Url>,
    api_path: Option<&str>,
    temp_path: Option<&Path>,
    detail: &str,
    timeout: Duration,
    max_bytes: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    if let Some(url) = direct_url {
        match download_direct_public(transport, repo, url, timeout, max_bytes, progress)? {
            DirectOutcome::Ok(bytes) => return Ok(bytes),
            DirectOutcome::Fallback {
                status,
                rate_limited,
                detail: http_detail,
            } => {
                debug!(
                    detail,
                    status, "direct release download returned {status}; falling back to asset API"
                );
                if api_path.is_none() {
                    return Err(http_status_error(
                        status,
                        rate_limited,
                        &http_detail,
                        repo,
                        detail,
                    ));
                }
            }
        }
    }
    let api_path = api_path.with_context(|| format!("No release asset URL for {detail}"))?;
    let url = transport.api_url(api_path)?;
    match fetch_api_with_token_retry(
        transport,
        &url,
        Some("application/octet-stream"),
        timeout,
        max_bytes,
        BodyMode::Buffer,
        progress,
    )? {
        HttpOutcome::Ok(bytes) => Ok(bytes),
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } if matches!(status, 401 | 403 | 404 | 429) => {
            if let Some(gh_path) = transport.gh_binary.as_deref() {
                debug!(
                    api_path,
                    status, "direct asset API download returned {status}; trying gh CLI fallback"
                );
                let gh_outcome = if let Some(temp_path) = temp_path {
                    let total = run_gh_fallback(
                        gh_path,
                        &["api", api_path, "--jq", ".size"],
                        API_TIMEOUT,
                        transport.max_metadata_bytes,
                    )
                    .ok()
                    .and_then(|size| String::from_utf8_lossy(&size).trim().parse().ok());
                    let command = gh_command_with(
                        gh_path,
                        &["api", "-H", "Accept: application/octet-stream", api_path],
                    );
                    match process::download_bounded(
                        command,
                        temp_path,
                        timeout,
                        Some(max_bytes),
                        &mut |received| progress(received, total),
                    ) {
                        Ok(finished) if finished.status.success() => Ok(finished.stdout),
                        Ok(finished) => Err(classify_gh_failure(
                            finished.status.code(),
                            &finished.stderr,
                        )),
                        Err(error) => Err(classify_gh_process_error(&error, timeout)),
                    }
                } else {
                    run_gh_fallback(
                        gh_path,
                        &["api", "-H", "Accept: application/octet-stream", api_path],
                        timeout,
                        max_bytes,
                    )
                };
                match gh_outcome {
                    Ok(bytes) => return Ok(bytes),
                    Err(GhFallbackError::NotSignedIn | GhFallbackError::NoCommonAncestor) => {}
                    Err(GhFallbackError::RateLimited) => {
                        return Err(anyhow::Error::new(AccessError::RateLimited));
                    }
                    Err(GhFallbackError::Other(msg)) => {
                        if rate_limited {
                            return Err(anyhow::Error::new(AccessError::RateLimited));
                        }
                        bail!("{msg}");
                    }
                }
            }
            Err(http_status_error(
                status,
                rate_limited,
                &http_detail,
                repo,
                detail,
            ))
        }
        HttpOutcome::Status {
            status,
            rate_limited,
            detail: http_detail,
        } => Err(http_status_error(
            status,
            rate_limited,
            &http_detail,
            repo,
            detail,
        )),
    }
}

#[derive(Clone, Copy)]
enum BodyMode {
    Buffer,
    TopLevelJsonStatus,
}

/// Calls `api_url` unauthenticated first, falling back to `GH_TOKEN` /
/// `GITHUB_TOKEN` only when GitHub refuses unauthenticated access
/// (`401`/`403`/`404`/`429`, such as for a private repository or when the
/// anonymous IP limit is reached).
fn fetch_api_with_token_retry(
    transport: &Transport,
    api_url: &Url,
    accept: Option<&str>,
    timeout: Duration,
    max_bytes: u64,
    mode: BodyMode,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<HttpOutcome> {
    let unauth = run_http_download(
        transport, api_url, accept, None, timeout, max_bytes, mode, progress,
    )?;
    let needs_auth = match &unauth {
        HttpOutcome::Status {
            status: 404,
            detail,
            ..
        } if is_no_common_ancestor(detail) => false,
        HttpOutcome::Status {
            status: 401 | 403 | 404 | 429,
            ..
        } => true,
        _ => false,
    };
    if !needs_auth {
        return Ok(unauth);
    }
    if let Some(token) = transport.token.as_deref() {
        debug!("unauthenticated GitHub API request refused; retrying with configured token");
        let authed = run_http_download(
            transport,
            api_url,
            accept,
            Some(token),
            timeout,
            max_bytes,
            mode,
            progress,
        )?;
        // If unauthenticated access was rate-limited and an expired/invalid env
        // token returns 401/403/429, keep the rate-limited outcome so callers
        // treat it as a quiet backoff instead of an auth failure.
        let unauth_rate_limited = matches!(
            unauth,
            HttpOutcome::Status {
                rate_limited: true,
                ..
            }
        );
        if unauth_rate_limited
            && matches!(
                authed,
                HttpOutcome::Status {
                    status: 401 | 403 | 429,
                    ..
                }
            )
        {
            return Ok(unauth);
        }
        return Ok(authed);
    }
    Ok(unauth)
}

enum HttpOutcome {
    Ok(Vec<u8>),
    Status {
        status: u16,
        rate_limited: bool,
        detail: String,
    },
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit transport, headers, limits, body mode, and progress callback"
)]
fn run_http_download(
    transport: &Transport,
    initial_url: &Url,
    accept: Option<&str>,
    api_token: Option<&str>,
    timeout: Duration,
    max_bytes: u64,
    mode: BodyMode,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<HttpOutcome> {
    let transport = transport.clone();
    let initial_url = initial_url.clone();
    let accept = accept.map(str::to_owned);
    let api_token = api_token.map(str::to_owned);

    if tokio::runtime::Handle::try_current().is_ok() {
        // Already inside a Tokio runtime (e.g. `spawn_blocking` or an async
        // test): run a dedicated current-thread runtime on a scoped OS thread
        // and forward progress updates back to this thread without requiring
        // `progress` to be `Send`.
        let (tx, rx) = mpsc::channel::<(u64, Option<u64>)>();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let mut report = |received: u64, total: Option<u64>| {
                    let _ = tx.send((received, total));
                };
                run_in_current_thread_runtime(http_get_following_redirects(
                    &transport,
                    &initial_url,
                    accept.as_deref(),
                    api_token.as_deref(),
                    timeout,
                    max_bytes,
                    mode,
                    &mut report,
                ))
            });
            for (received, total) in rx {
                progress(received, total);
            }
            worker
                .join()
                .map_err(|_| anyhow!("HTTP download worker thread panicked"))?
        })
    } else {
        run_in_current_thread_runtime(http_get_following_redirects(
            &transport,
            &initial_url,
            accept.as_deref(),
            api_token.as_deref(),
            timeout,
            max_bytes,
            mode,
            progress,
        ))
    }
}

fn run_in_current_thread_runtime<T>(
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Starting HTTP runtime")?;
    runtime.block_on(future)
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit transport, headers, limits, body mode, and progress callback"
)]
async fn http_get_following_redirects(
    transport: &Transport,
    initial_url: &Url,
    accept: Option<&str>,
    api_token: Option<&str>,
    timeout: Duration,
    max_bytes: u64,
    mode: BodyMode,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<HttpOutcome> {
    rustls_provider::install_default();
    ensure!(
        transport.is_allowed_host(initial_url),
        "Refused request to untrusted URL: {}",
        initial_url.host_str().unwrap_or("<missing host>")
    );
    let client = rustls_provider::http_client()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(transport.https_only)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .context("Building HTTPS client")?;

    let deadline = Instant::now() + timeout;
    let mut current = initial_url.clone();

    for hop in 0..=MAX_REDIRECTS {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| anyhow!("Request to GitHub timed out after {}s", timeout.as_secs()))?;

        let mut request = client
            .get(current.clone())
            .header(USER_AGENT, USER_AGENT_VALUE);
        if transport.is_api_origin(&current) {
            request = request.header(GITHUB_API_VERSION_HEADER, GITHUB_API_VERSION);
            if let Some(accept) = accept {
                request = request.header(ACCEPT, accept);
            }
            if let Some(token) = api_token {
                request = request.header(AUTHORIZATION, format!("Bearer {token}"));
            }
        }

        let response = tokio::time::timeout(remaining, request.send())
            .await
            .map_err(|_| anyhow!("Request to GitHub timed out after {}s", timeout.as_secs()))?
            .map_err(|error| format_reqwest_error(error, timeout))?;

        let status = response.status();
        if status.is_redirection() {
            ensure!(
                hop < MAX_REDIRECTS,
                "GitHub redirected too many times (more than {MAX_REDIRECTS} hops)"
            );
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .context("GitHub returned a redirect without a valid Location header")?;
            let next = current
                .join(location)
                .context("GitHub returned an invalid redirect URL")?;
            ensure!(
                transport.is_allowed_host(&next),
                "Refused redirect to untrusted location ({}://{})",
                next.scheme(),
                next.host_str().unwrap_or("<missing host>")
            );
            current = next;
            continue;
        }

        if !status.is_success() {
            let rate_limited_header = response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.trim() == "0");
            let snippet = read_error_snippet(response, deadline, timeout).await;
            let rate_limited = status == StatusCode::TOO_MANY_REQUESTS
                || (status == StatusCode::FORBIDDEN
                    && (rate_limited_header
                        || snippet.to_ascii_lowercase().contains("rate limit")));
            return Ok(HttpOutcome::Status {
                status: status.as_u16(),
                rate_limited,
                detail: extract_github_error_message(&snippet),
            });
        }

        if matches!(mode, BodyMode::TopLevelJsonStatus) {
            let mut scanner = TopLevelStatusScanner::default();
            let mut scanned: u64 = 0;
            let mut stream = response.bytes_stream();
            while let Some(chunk) = {
                let remaining =
                    deadline
                        .checked_duration_since(Instant::now())
                        .ok_or_else(|| {
                            anyhow!(
                                "Download from GitHub timed out after {}s",
                                timeout.as_secs()
                            )
                        })?;
                tokio::time::timeout(remaining, stream.next())
                    .await
                    .map_err(|_| {
                        anyhow!(
                            "Download from GitHub timed out after {}s",
                            timeout.as_secs()
                        )
                    })?
            } {
                let chunk = chunk.map_err(|error| format_reqwest_error(error, timeout))?;
                scanned = scanned.saturating_add(chunk.len() as u64);
                if let Some(status) = scanner.feed(&chunk) {
                    return Ok(HttpOutcome::Ok(status.into_bytes()));
                }
                if scanned > max_bytes {
                    bail!(
                        "GitHub commit comparison exceeded {max_bytes} bytes before reporting a status"
                    );
                }
            }
            bail!("GitHub commit comparison response did not include a top-level status string");
        }

        let total = response.content_length();
        if let Some(length) = total
            && length > max_bytes
        {
            bail!("Download exceeded the maximum allowed size ({max_bytes} bytes)");
        }
        progress(0, total);

        let mut bytes =
            Vec::with_capacity(total.unwrap_or(0).min(max_bytes).min(8 * 1024 * 1024) as usize);
        let mut received: u64 = 0;
        let mut last_report = Instant::now();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| {
                    anyhow!(
                        "Download from GitHub timed out after {}s",
                        timeout.as_secs()
                    )
                })?;
            tokio::time::timeout(remaining, stream.next())
                .await
                .map_err(|_| {
                    anyhow!(
                        "Download from GitHub timed out after {}s",
                        timeout.as_secs()
                    )
                })?
        } {
            let chunk = chunk.map_err(|error| format_reqwest_error(error, timeout))?;
            received = received.saturating_add(chunk.len() as u64);
            if received > max_bytes {
                bail!("Download exceeded the maximum allowed size ({max_bytes} bytes)");
            }
            bytes.extend_from_slice(&chunk);
            if last_report.elapsed() >= PROGRESS_INTERVAL {
                progress(received, total);
                last_report = Instant::now();
            }
        }
        progress(received, total);
        return Ok(HttpOutcome::Ok(bytes));
    }
    bail!("GitHub redirected too many times (more than {MAX_REDIRECTS} hops)")
}

/// Constant-memory streaming JSON scanner that extracts the top-level
/// `"status": "<value>"` string from GitHub's `/compare` payload without
/// buffering `commits` or `files` arrays, stopping as soon as `"status"` ends.
#[derive(Default)]
struct TopLevelStatusScanner {
    obj_depth: usize,
    arr_depth: usize,
    expect_key: bool,
    in_string: bool,
    escape: bool,
    phase: ScanPhase,
    buf: Vec<u8>,
}

#[derive(Default, PartialEq, Eq)]
enum ScanPhase {
    #[default]
    Idle,
    CapturingKey,
    AfterStatusKey,
    ExpectValue,
    CapturingValue,
}

impl TopLevelStatusScanner {
    fn feed(&mut self, bytes: &[u8]) -> Option<String> {
        for &b in bytes {
            if self.in_string {
                if self.escape {
                    self.escape = false;
                    if matches!(
                        self.phase,
                        ScanPhase::CapturingKey | ScanPhase::CapturingValue
                    ) && self.buf.len() < 64
                    {
                        self.buf.push(b);
                    }
                    continue;
                }
                if b == b'\\' {
                    self.escape = true;
                    continue;
                }
                if b == b'"' {
                    self.in_string = false;
                    match self.phase {
                        ScanPhase::CapturingKey => {
                            if self.buf == b"status" {
                                self.phase = ScanPhase::AfterStatusKey;
                            } else {
                                self.phase = ScanPhase::Idle;
                            }
                            self.buf.clear();
                        }
                        ScanPhase::CapturingValue => {
                            let value = String::from_utf8(std::mem::take(&mut self.buf)).ok();
                            self.phase = ScanPhase::Idle;
                            if value.is_some() {
                                return value;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if matches!(
                    self.phase,
                    ScanPhase::CapturingKey | ScanPhase::CapturingValue
                ) && self.buf.len() < 64
                {
                    self.buf.push(b);
                }
                continue;
            }

            if b.is_ascii_whitespace() {
                continue;
            }
            if self.phase == ScanPhase::AfterStatusKey {
                if b == b':' {
                    self.expect_key = false;
                    self.phase = ScanPhase::ExpectValue;
                    continue;
                }
                self.phase = ScanPhase::Idle;
            } else if self.phase == ScanPhase::ExpectValue {
                if b == b'"' {
                    self.in_string = true;
                    self.buf.clear();
                    self.phase = ScanPhase::CapturingValue;
                    continue;
                }
                self.phase = ScanPhase::Idle;
            }

            match b {
                b'"' => {
                    self.in_string = true;
                    if self.obj_depth == 1 && self.arr_depth == 0 && self.expect_key {
                        self.buf.clear();
                        self.phase = ScanPhase::CapturingKey;
                    }
                }
                b'{' => {
                    self.obj_depth += 1;
                    if self.obj_depth == 1 && self.arr_depth == 0 {
                        self.expect_key = true;
                    }
                }
                b'}' => {
                    self.obj_depth = self.obj_depth.saturating_sub(1);
                }
                b'[' => {
                    self.arr_depth += 1;
                }
                b']' => {
                    self.arr_depth = self.arr_depth.saturating_sub(1);
                }
                b':' if self.obj_depth == 1 && self.arr_depth == 0 => {
                    self.expect_key = false;
                }
                b',' if self.obj_depth == 1 && self.arr_depth == 0 => {
                    self.expect_key = true;
                }
                _ => {}
            }
        }
        None
    }
}

async fn read_error_snippet(
    response: reqwest::Response,
    deadline: Instant,
    timeout: Duration,
) -> String {
    const LIMIT: usize = 4096;
    let mut buf = Vec::new();
    let mut stream = response.bytes_stream();
    while buf.len() < LIMIT {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok(Some(Ok(chunk))) = tokio::time::timeout(remaining.min(timeout), stream.next()).await
        else {
            break;
        };
        let take = (LIMIT - buf.len()).min(chunk.len());
        buf.extend_from_slice(&chunk[..take]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn extract_github_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(message) = value.get("message").and_then(serde_json::Value::as_str)
    {
        return scrub_secrets(message.trim());
    }
    String::new()
}

fn format_reqwest_error(error: reqwest::Error, timeout: Duration) -> anyhow::Error {
    if error.is_timeout() {
        return anyhow!("Request to GitHub timed out after {}s", timeout.as_secs());
    }
    if error.is_connect() {
        return anyhow!("Could not connect to GitHub; check your network connection");
    }
    let stripped = error.without_url();
    let cause = std::error::Error::source(&stripped)
        .map(ToString::to_string)
        .unwrap_or_else(|| stripped.to_string());
    anyhow!("Could not reach GitHub: {}", scrub_secrets(cause.trim()))
}

fn http_status_error(
    status: u16,
    rate_limited: bool,
    http_detail: &str,
    repo: &str,
    subject: &str,
) -> anyhow::Error {
    if rate_limited {
        return anyhow::Error::new(AccessError::RateLimited);
    }
    if matches!(status, 401 | 403 | 404) {
        return anyhow::Error::new(AccessError::UnauthorizedOrNotFound {
            status,
            repository: repo.to_owned(),
            detail: subject.to_owned(),
        });
    }
    if status >= 500 {
        return anyhow!("GitHub returned HTTP {status}; try again later");
    }
    if http_detail.is_empty() {
        anyhow!("GitHub returned HTTP {status} for {subject}")
    } else {
        anyhow!("GitHub returned HTTP {status} for {subject}: {http_detail}")
    }
}

fn is_no_common_ancestor(detail: &str) -> bool {
    detail.to_ascii_lowercase().contains("no common ancestor")
}

enum GhFallbackError {
    NotSignedIn,
    NoCommonAncestor,
    RateLimited,
    Other(String),
}

fn run_gh_fallback(
    gh_path: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: u64,
) -> std::result::Result<Vec<u8>, GhFallbackError> {
    let command = gh_command_with(gh_path, args);
    let finished = process::finish_grouped(command, timeout)
        .map_err(|error| classify_gh_process_error(&error, timeout))?;
    if !finished.status.success() {
        return Err(classify_gh_failure(
            finished.status.code(),
            &finished.stderr,
        ));
    }
    if finished.stdout.len() as u64 > max_bytes {
        return Err(GhFallbackError::Other(format!(
            "Download exceeded the maximum allowed size ({max_bytes} bytes)"
        )));
    }
    Ok(finished.stdout)
}

/// Turns a spawn/timeout/size error from `process::finish_grouped` or
/// `process::download_bounded` into a clean fallback error that never exposes
/// raw `/path/to/gh api ...` command lines.
fn classify_gh_process_error(error: &anyhow::Error, timeout: Duration) -> GhFallbackError {
    if error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            )
        })
    }) {
        return GhFallbackError::NotSignedIn;
    }
    let msg = format!("{error:#}");
    if msg.contains("maximum allowed size") {
        return GhFallbackError::Other(msg);
    }
    if msg.contains("did not finish within") {
        return GhFallbackError::Other(format!(
            "Request to GitHub timed out after {}s",
            timeout.as_secs()
        ));
    }
    GhFallbackError::Other("GitHub CLI fallback failed to run".to_owned())
}

fn classify_gh_failure(code: Option<i32>, stderr: &[u8]) -> GhFallbackError {
    let text = String::from_utf8_lossy(stderr);
    let lower = text.to_ascii_lowercase();
    if lower.contains("rate limit") || lower.contains("http 429") {
        return GhFallbackError::RateLimited;
    }
    if is_no_common_ancestor(&lower) {
        return GhFallbackError::NoCommonAncestor;
    }
    // Auth/access refusals from `gh` (signed out, revoked token, or a personal
    // account without private-repo access) fall through to the structured
    // `AccessError` from the primary HTTPS response so callers preserve
    // `AccessError::RateLimited` and `AccessError::UnauthorizedOrNotFound`.
    if code == Some(4)
        || lower.contains("gh auth login")
        || lower.contains("not logged")
        || lower.contains("no oauth token")
        || lower.contains("authentication required")
        || lower.contains("bad credentials")
        || lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("http 404")
    {
        return GhFallbackError::NotSignedIn;
    }
    let concise = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(scrub_secrets)
        .unwrap_or_else(|| format!("exit status {}", code.unwrap_or(1)));
    GhFallbackError::Other(format!("GitHub request failed: {concise}"))
}

fn scrub_secrets(text: &str) -> String {
    let mut out = strip_url_queries(text);
    for (prefix, case_insensitive) in [
        ("ghp_", false),
        ("gho_", false),
        ("ghu_", false),
        ("ghs_", false),
        ("ghr_", false),
        ("github_pat_", false),
        ("bearer ", true),
    ] {
        let mut cursor = 0;
        while cursor < out.len() {
            let found = if case_insensitive {
                find_ascii_case_insensitive(&out[cursor..], prefix)
            } else {
                out[cursor..].find(prefix)
            };
            let Some(rel) = found else {
                break;
            };
            let start = cursor + rel;
            let value_start = start + prefix.len();
            let value_end = out[value_start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
                .map_or(out.len(), |offset| value_start + offset);
            if value_end == value_start {
                cursor = value_start;
                continue;
            }
            out.replace_range(start..value_end, "[redacted]");
            cursor = start + "[redacted]".len();
        }
    }
    out
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return None;
    }
    (0..=hb.len() - nb.len()).find(|&i| {
        haystack.is_char_boundary(i)
            && hb[i..i + nb.len()]
                .iter()
                .zip(nb.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

/// Strips `?query` parameters (which can carry signed CDN tokens such as
/// `?sig=...&jwt=...`) from any `http://` or `https://` URLs in error prose.
fn strip_url_queries(text: &str) -> String {
    let mut out = text.to_owned();
    let mut cursor = 0;
    while cursor < out.len() {
        let rest = &out[cursor..];
        let next = [rest.find("https://"), rest.find("http://")]
            .into_iter()
            .flatten()
            .min();
        let Some(rel) = next else {
            break;
        };
        let url_start = cursor + rel;
        let url_end = out[url_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | ']'))
            .map_or(out.len(), |offset| url_start + offset);
        if let Some(q_rel) = out[url_start..url_end].find('?') {
            let q_pos = url_start + q_rel;
            out.replace_range(q_pos..url_end, "");
            cursor = q_pos;
        } else {
            cursor = url_end;
        }
    }
    out
}

/// Reads an optional GitHub bearer token from `GH_TOKEN` or `GITHUB_TOKEN`,
/// rejecting empty or header-unsafe values.
fn env_github_token() -> Option<String> {
    for key in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// gh, in a process group of its own (`process::finish_grouped`). Clears
/// `GH_TOKEN` and `GITHUB_TOKEN` because the direct HTTPS attempt already tried
/// environment tokens, so `gh` falls back to its own keyring sign-in.
fn gh_command_with(gh_path: &Path, args: &[&str]) -> Grouped {
    let mut command = Grouped::new(gh_path);
    command
        .args(args)
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1");
    command
}

/// Returns `true` only when `gh` is installed and authenticated to read this
/// repository's metadata (probed only before handing off to a legacy updater
/// that lacks `supports direct-https`).
pub(crate) fn gh_can_read_repository() -> bool {
    let Ok(gh_path) = gh_binary() else {
        return false;
    };
    gh_can_read_repository_with(&gh_path, repository())
}

fn gh_can_read_repository_with(gh_path: &Path, repo: &str) -> bool {
    // Reuse `gh_command_with` so `GH_TOKEN`/`GITHUB_TOKEN` are cleared:
    // background launchd/systemd updaters do not inherit transient shell
    // tokens, and a stale shell token must not mask a valid `gh auth login`.
    let api_path = format!("repos/{repo}");
    let command = gh_command_with(gh_path, &["api", &api_path]);
    process::finish_grouped(command, Duration::from_secs(15))
        .is_ok_and(|finished| finished.status.success())
}

/// Finds `gh` even under launchd or Finder, whose `PATH` omits Homebrew, and
/// resolves `gh.exe` (via `PATHEXT` and standard GitHub CLI install folders)
/// on Windows.
pub fn gh_binary() -> Result<PathBuf> {
    gh_binary_in(&std::env::var_os("PATH").unwrap_or_default())
}

fn gh_binary_in(path: &std::ffi::OsStr) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(found) = river_pilot_process::program::find(std::ffi::OsStr::new("gh"), path) {
            return Ok(found);
        }
        let mut fallbacks = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
                fallbacks.push(PathBuf::from(base).join("GitHub CLI").join("gh.exe"));
            }
        }
        fallbacks
            .into_iter()
            .find(|candidate| candidate.is_file())
            .context("GitHub CLI (gh) is not installed")
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::env::split_paths(path)
            .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
            .map(|directory| directory.join("gh"))
            .find(|candidate| {
                fs_err::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
            })
            .context("GitHub CLI (gh) is not installed")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::state::Target;

    #[test]
    fn gh_binary_finds_platform_executable_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "gh.exe" } else { "gh" };
        let fake_gh = dir.path().join(name);
        fs_err::write(&fake_gh, b"stub").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let non_exec_dir = tempfile::tempdir().unwrap();
            let non_exec = non_exec_dir.path().join("gh");
            fs_err::write(&non_exec, b"not executable").unwrap();
            fs_err::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
            fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = std::env::join_paths([non_exec_dir.path(), dir.path()]).unwrap();
            let found = gh_binary_in(&path).expect("should skip non-executable gh and find real");
            assert_eq!(found, fake_gh);
        }
        #[cfg(windows)]
        {
            let path = std::env::join_paths([dir.path()]).unwrap();
            let found = gh_binary_in(&path).expect("should find gh on PATH");
            assert_eq!(
                found.to_string_lossy().to_ascii_lowercase(),
                fake_gh.to_string_lossy().to_ascii_lowercase()
            );
        }
    }

    #[test]
    fn credentials_only_go_to_our_asset_api() {
        assert_eq!(
            asset_path("https://api.github.com/repos/riverai-org/river-pilot/releases/assets/123")
                .unwrap(),
            "repos/riverai-org/river-pilot/releases/assets/123"
        );
        for url in [
            "http://api.github.com/repos/riverai-org/river-pilot/releases/assets/123",
            "https://example.com/repos/riverai-org/river-pilot/releases/assets/123",
            "https://api.github.com/repos/other/project/releases/assets/123",
            "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/",
            "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/123?token=x",
            "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/123/../9",
            "https://user@api.github.com/repos/riverai-org/river-pilot/releases/assets/123",
        ] {
            assert!(asset_path(url).is_err(), "{url}");
        }
    }

    #[test]
    fn direct_download_urls_are_strictly_confined_to_our_repo() {
        let valid = "https://github.com/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/River-Pilot.app.tar.gz";
        assert_eq!(
            validate_direct_download_url(valid, REPOSITORY).unwrap(),
            valid
        );
        for bad in [
            "http://github.com/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/River-Pilot.app.tar.gz",
            "https://github.com/other/repo/releases/download/v1/a.tar.gz",
            "https://github.com/riverai-org/river-pilot/releases/download/../other/a.tar.gz",
            "https://github.com/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/a.tar.gz?x=1",
            "https://github.com/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/a.tar.gz#frag",
            "https://user@github.com/riverai-org/river-pilot/releases/download/v1/a.tar.gz",
            "https://github.com/riverai-org/river-pilot/releases/download/v1/",
            "https://evil.example/riverai-org/river-pilot/releases/download/v1/a.tar.gz",
        ] {
            assert!(
                validate_direct_download_url(bad, REPOSITORY).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn redirect_host_allowlist_accepts_only_github_release_hosts() {
        for ok in [
            "github.com",
            "api.github.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
            "github-releases.githubusercontent.com",
        ] {
            assert!(is_github_release_host(ok), "{ok}");
        }
        for bad in [
            "githubusercontent.com",
            ".githubusercontent.com",
            "evil.example",
            "github.com.evil.example",
            "objects.githubusercontent.com.evil.example",
            "-bad.githubusercontent.com",
            "127.0.0.1",
        ] {
            assert!(!is_github_release_host(bad), "{bad}");
        }
        let prod = Transport::production();
        assert!(
            prod.is_allowed_host(&Url::parse("https://objects.githubusercontent.com/a").unwrap())
        );
        assert!(
            !prod.is_allowed_host(
                &Url::parse("https://objects.githubusercontent.com:8443/a").unwrap()
            )
        );
        assert!(!prod.is_allowed_host(&Url::parse("http://github.com/a").unwrap()));
    }

    fn pointer(id: &str) -> Pointer {
        Pointer {
            build: BuildId::parse(id).unwrap(),
            build_timestamp: None,
            manifest: "repos/riverai-org/river-pilot/releases/assets/1".to_owned(),
        }
    }

    const MANIFEST: &str = r#"{
        "version": "0.0.0+261002-bbbbbbbb",
        "build_id": "261002-bbbbbbbb",
        "notes": "notes",
        "platforms": {
            "darwin-aarch64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/11",
                "signature": "mac"
            },
            "linux-aarch64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/22",
                "signature": "linux-aarch64"
            },
            "linux-x86_64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/23",
                "signature": "linux-x86_64"
            },
            "linux-desktop-aarch64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/33",
                "signature": "desktop-aarch64"
            },
            "linux-desktop-x86_64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/44",
                "signature": "desktop-x86_64"
            },
            "windows-x86_64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/55",
                "signature": "windows-x86_64"
            }
        }
    }"#;

    #[test]
    fn each_target_takes_its_own_archive_from_the_manifest() {
        let pointer = pointer("261002-bbbbbbbb");
        let app = match Target::App.platform() {
            "darwin-aarch64" => ("11", "mac"),
            "linux-desktop-aarch64" => ("33", "desktop-aarch64"),
            "windows-x86_64" => ("55", "windows-x86_64"),
            _ => ("44", "desktop-x86_64"),
        };
        let daemon = if cfg!(target_os = "windows") {
            ("55", "windows-x86_64")
        } else if cfg!(target_arch = "x86_64") {
            ("23", "linux-x86_64")
        } else {
            ("22", "linux-aarch64")
        };
        assert_eq!(Target::Daemon.platform(), daemon.1);
        for (target, asset, signature) in [
            (Target::App, app.0, app.1),
            (Target::Daemon, daemon.0, daemon.1),
        ] {
            let manifest = parse_manifest(
                MANIFEST.as_bytes(),
                &pointer,
                Channel::Release,
                target.platform(),
            )
            .unwrap();
            assert_eq!(manifest.build.id, pointer.build);
            assert_eq!(manifest.notes.as_deref(), Some("notes"));
            assert_eq!(
                manifest.archive,
                format!("repos/riverai-org/river-pilot/releases/assets/{asset}")
            );
            assert_eq!(manifest.signature, signature);
        }
    }

    #[test]
    fn a_manifest_without_the_target_names_what_it_has() {
        let pointer = pointer("261002-bbbbbbbb");
        let platform = Target::Daemon.platform();
        let without_daemon = MANIFEST.replace(platform, "linux-riscv64");
        let error = parse_manifest(
            without_daemon.as_bytes(),
            &pointer,
            Channel::Release,
            platform,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(&format!("no {platform} build")), "{error}");
        assert!(error.contains("darwin-aarch64"), "{error}");
        assert!(error.contains("linux-riscv64"), "{error}");
    }

    #[test]
    fn a_manifest_for_another_build_or_channel_is_rejected() {
        let platform = Target::Daemon.platform();
        assert!(
            parse_manifest(
                MANIFEST.as_bytes(),
                &pointer("261003-cccccccc"),
                Channel::Release,
                platform
            )
            .is_err()
        );
        assert!(
            parse_manifest(
                MANIFEST.as_bytes(),
                &pointer("261002-bbbbbbbb"),
                Channel::Main,
                platform
            )
            .is_err()
        );
    }

    #[test]
    fn the_embedded_updater_key_parses_or_refuses_every_update() {
        if PUBLIC_KEY.trim() == PUBLIC_KEY_PLACEHOLDER {
            let error = verify(b"archive", "c2ln").unwrap_err().to_string();
            assert!(error.contains("no updater public key"), "{error}");
            return;
        }
        let key = decode_text(PUBLIC_KEY.trim()).unwrap();
        PublicKey::decode(&key).unwrap();
    }

    #[test]
    fn unsigned_archives_are_rejected() {
        let forged = STANDARD.encode("untrusted comment: x\nRWQZF1cJ0E+yOguOWlZBQoAhx9mkiec+yxxK++nmDDtQ2nFQvrSSYvz\ntrusted comment: x\nAAAA\n");
        assert!(verify(b"archive", &forged).is_err());
        assert!(verify(b"archive", "not base64").is_err());
    }

    #[test]
    fn secret_scrubber_redacts_tokens() {
        let scrubbed = scrub_secrets(
            "failed with Bearer \"\" then bearer tok_abc, ghp_secret12345, and https://release-assets.githubusercontent.com/a?sig=secret&jwt=tok",
        );
        assert!(!scrubbed.contains("ghp_secret12345"), "{scrubbed}");
        assert!(!scrubbed.contains("tok_abc"), "{scrubbed}");
        assert!(!scrubbed.contains("sig=secret"), "{scrubbed}");
        assert!(!scrubbed.contains("jwt=tok"), "{scrubbed}");
        assert!(
            scrubbed.contains("https://release-assets.githubusercontent.com/a"),
            "{scrubbed}"
        );
        assert!(scrubbed.contains("[redacted]"), "{scrubbed}");
    }

    type RecordedRequests = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// Minimal HTTP/1.1 test server recording every `(path, authorization)` it
    /// saw and serving scripted responses.
    struct MockServer {
        origin: String,
        requests: RecordedRequests,
        _shutdown: tokio::sync::oneshot::Sender<()>,
        _thread: std::thread::JoinHandle<()>,
    }

    #[derive(Clone)]
    struct MockReply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl MockReply {
        fn ok(body: impl Into<Vec<u8>>) -> Self {
            Self {
                status: 200,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn redirect(location: impl Into<String>) -> Self {
            Self {
                status: 302,
                headers: vec![("Location".to_owned(), location.into())],
                body: Vec::new(),
            }
        }

        fn with_header(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.to_owned(), value.to_owned()));
            self
        }
    }

    impl MockServer {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, Option<&str>) -> MockReply + Send + Sync + 'static,
        {
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_clone = requests.clone();
            let handler = Arc::new(handler);
            let (addr_tx, addr_rx) = mpsc::channel();
            let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
            let thread = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let addr = listener.local_addr().unwrap();
                    addr_tx.send(addr).unwrap();
                    loop {
                        tokio::select! {
                            _ = &mut shutdown_rx => break,
                            accepted = listener.accept() => {
                                let Ok((mut socket, _)) = accepted else { break };
                                let requests = requests_clone.clone();
                                let handler = handler.clone();
                                tokio::spawn(async move {
                                    let mut buf = vec![0u8; 8192];
                                    let n = socket.read(&mut buf).await.unwrap_or(0);
                                    if n == 0 {
                                        return;
                                    }
                                    let text = String::from_utf8_lossy(&buf[..n]);
                                    let mut lines = text.lines();
                                    let first = lines.next().unwrap_or_default();
                                    let mut parts = first.split_whitespace();
                                    let method = parts.next().unwrap_or("GET").to_owned();
                                    let path = parts.next().unwrap_or("/").to_owned();
                                    let auth = lines.find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.eq_ignore_ascii_case("authorization")
                                            .then(|| v.trim().to_owned())
                                    });
                                    requests.lock().unwrap().push((path.clone(), auth.clone()));
                                    let reply = handler(&path, auth.as_deref());
                                    let mut head = format!(
                                        "HTTP/1.1 {} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                                        reply.status,
                                        reply.body.len()
                                    );
                                    for (k, v) in &reply.headers {
                                        head.push_str(&format!("{k}: {v}\r\n"));
                                    }
                                    head.push_str("\r\n");
                                    let _ = socket.write_all(head.as_bytes()).await;
                                    if method != "HEAD" {
                                        let _ = socket.write_all(&reply.body).await;
                                    }
                                });
                            }
                        }
                    }
                });
            });
            let addr = addr_rx.recv().unwrap();
            Self {
                origin: format!("http://{addr}"),
                requests,
                _shutdown: shutdown_tx,
                _thread: thread,
            }
        }

        fn calls(&self) -> Vec<(String, Option<String>)> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn test_transport(
        github: &MockServer,
        api: &MockServer,
        token: Option<&str>,
        gh_binary: Option<PathBuf>,
    ) -> Transport {
        Transport {
            github_origin: github.origin.clone(),
            api_origin: api.origin.clone(),
            https_only: false,
            extra_allowed_hosts: vec!["127.0.0.1".to_owned()],
            token: token.map(str::to_owned),
            gh_binary,
            max_metadata_bytes: MAX_METADATA_BYTES,
            max_archive_bytes: MAX_ARCHIVE_BYTES,
        }
    }

    #[test]
    fn public_release_fetches_pointer_manifest_and_archive_without_gh_using_direct_cdn() {
        let cdn = MockServer::start(|path, auth| {
            assert!(auth.is_none(), "CDN must never receive Authorization");
            match path {
                "/cdn/latest.json" => MockReply::ok(MANIFEST),
                "/cdn/archive.tar.gz" => MockReply::ok(b"archive-payload".to_vec()),
                other => MockReply::status(404, format!("unexpected cdn path {other}")),
            }
        });
        let cdn_origin = cdn.origin.clone();
        let github = MockServer::start(move |path, auth| {
            assert!(
                auth.is_none(),
                "public github.com must never receive Authorization"
            );
            match path {
                "/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/latest.json" => {
                    MockReply::redirect(format!("{cdn_origin}/cdn/latest.json"))
                }
                p if p.starts_with(
                    "/riverai-org/river-pilot/releases/download/river-pilot/261002-bbbbbbbb/",
                ) =>
                {
                    MockReply::redirect(format!("{cdn_origin}/cdn/archive.tar.gz"))
                }
                other => MockReply::status(404, format!("unexpected github path {other}")),
            }
        });
        let api = MockServer::start(|path, auth| {
            assert!(auth.is_none(), "public pointer must be unauthenticated");
            match path {
                "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                    serde_json::json!({
                        "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                    })
                    .to_string(),
                ),
                other => panic!("unexpected API call on public path: {other}"),
            }
        });

        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");

        let manifest_raw = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap();
        let parsed = parse_manifest(&manifest_raw, &ptr, Channel::Release, "linux-x86_64").unwrap();
        assert!(parsed.direct_archive.is_some());

        let mut seen_progress = Vec::new();
        let tmp = tempfile::tempdir().unwrap();
        let direct = transport
            .rewrite_direct_url(parsed.direct_archive.as_deref().unwrap())
            .unwrap();
        let bytes = download_asset_with(
            &transport,
            REPOSITORY,
            Some(&direct),
            Some(&parsed.archive),
            &tmp.path().join("out.tar.gz"),
            "archive",
            API_TIMEOUT,
            MAX_ARCHIVE_BYTES,
            &mut |received, total| seen_progress.push((received, total)),
        )
        .unwrap();
        assert_eq!(bytes, b"archive-payload");
        assert!(
            seen_progress
                .iter()
                .any(|(r, t)| *r == 15 && *t == Some(15))
        );
        // Only the authoritative pointer release read hit the API; manifest and
        // archive both downloaded directly from the CDN.
        assert_eq!(api.calls().len(), 1);
    }

    #[test]
    fn public_pointer_release_reads_authoritative_body_without_gh() {
        let github = MockServer::start(|_, _| MockReply::status(404, "not found"));
        let api = MockServer::start(|path, _| {
            match path {
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                })
                .to_string(),
            ),
            _ => MockReply::status(404, "not found"),
        }
        });

        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");
        assert_eq!(
            ptr.manifest,
            "repos/riverai-org/river-pilot/releases/assets/1"
        );
    }

    #[test]
    fn private_repo_uses_bearer_token_and_strips_authorization_on_cdn_redirect() {
        let cdn = MockServer::start(|path, auth| {
            assert!(
                auth.is_none(),
                "Authorization header MUST be stripped on CDN redirect, got {auth:?}"
            );
            match path {
                "/asset-1" => MockReply::ok(MANIFEST),
                _ => MockReply::status(404, "missing"),
            }
        });
        let cdn_origin = cdn.origin.clone();
        let github = MockServer::start(|_, _| MockReply::status(404, "private repo"));
        let api = MockServer::start(move |path, auth| {
            if auth != Some("Bearer ghp_validtoken123") {
                return MockReply::status(404, r#"{"message":"Not Found"}"#);
            }
            match path {
                "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                    serde_json::json!({
                        "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                    })
                    .to_string(),
                ),
                "/repos/riverai-org/river-pilot/releases/assets/1" => {
                    MockReply::redirect(format!("{cdn_origin}/asset-1"))
                }
                _ => MockReply::status(404, "not found"),
            }
        });

        let transport = test_transport(&github, &api, Some("ghp_validtoken123"), None);
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");
        let manifest_raw = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap();
        assert_eq!(manifest_raw, MANIFEST.as_bytes());
    }

    #[test]
    fn public_api_tries_unauthenticated_first_and_only_uses_token_when_refused() {
        let github = MockServer::start(|_, _| MockReply::status(404, "no channel asset"));
        let api = MockServer::start(|path, auth| {
            let base = path.split('?').next().unwrap_or(path);
            if base == "/repos/riverai-org/river-pilot/compare/11111111...22222222" {
                assert!(path.contains("per_page=1"), "expected per_page=1: {path}");
                assert!(
                    auth.is_none(),
                    "public API call must not send user token when unauthenticated succeeds"
                );
                MockReply::ok(r#"{"status":"ahead"}"#)
            } else if base == "/repos/riverai-org/river-pilot/compare/33333333...44444444" {
                if auth == Some("Bearer ghp_fallback") {
                    MockReply::ok(r#"{"status":"behind"}"#)
                } else {
                    MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                        .with_header("x-ratelimit-remaining", "0")
                }
            } else {
                MockReply::status(404, "not found")
            }
        });
        let transport = test_transport(&github, &api, Some("ghp_fallback"), None);
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap(),
            "ahead"
        );
        // When anonymous access hits a 403 rate limit, fall back to the token.
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "33333333", "44444444").unwrap(),
            "behind"
        );
        let calls = api.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].1, None);
        assert_eq!(calls[1].1, None);
        assert_eq!(calls[2].1.as_deref(), Some("Bearer ghp_fallback"));
    }

    #[test]
    fn large_commit_comparison_exceeding_metadata_cap_extracts_top_level_status() {
        let padding = "x".repeat(5 * 1024 * 1024);
        let status_first = format!(
            r#"{{"url":"status","status":"ahead","files":[{{"status":"modified","patch":"{padding}"}}]}}"#
        );
        let status_last = format!(
            r#"{{"files":[{{"status":"modified","patch":"{padding}"}}],"status":"behind"}}"#
        );
        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(move |path, _| {
            let base = path.split('?').next().unwrap_or(path);
            match base {
                "/repos/riverai-org/river-pilot/compare/11111111...22222222" => {
                    MockReply::ok(status_first.clone())
                }
                "/repos/riverai-org/river-pilot/compare/33333333...44444444" => {
                    MockReply::ok(status_last.clone())
                }
                _ => MockReply::status(404, "not found"),
            }
        });
        let transport = test_transport(&github, &api, None, None);
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap(),
            "ahead"
        );
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "33333333", "44444444").unwrap(),
            "behind"
        );
    }

    #[test]
    fn dmg_less_rollback_follows_authoritative_body_even_when_releases_latest_lags() {
        let github = MockServer::start(|path, _| match path {
            // `/releases/latest` stayed on withdrawn build B (e.g. rollback target A had no DMG).
            "/riverai-org/river-pilot/releases/latest" => MockReply::redirect(
                "/riverai-org/river-pilot/releases/tag/river-pilot/261003-cccccccc",
            ),
            _ => MockReply::status(404, "not found"),
        });
        let api = MockServer::start(|path, _| {
            match path {
            // Authoritative release `.body` names rollback A.
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                })
                .to_string(),
            ),
            _ => MockReply::status(404, "not found"),
        }
        });

        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");
        assert_eq!(
            ptr.manifest,
            "repos/riverai-org/river-pilot/releases/assets/1"
        );
    }

    #[test]
    fn dmg_less_rollback_under_rate_limit_fails_closed_instead_of_serving_stale_latest() {
        let github = MockServer::start(|path, _| match path {
            // Even if `/releases/latest` points to withdrawn build B, failing
            // closed under rate limiting must never substitute it for `.body`.
            "/riverai-org/river-pilot/releases/latest" => MockReply::redirect(
                "/riverai-org/river-pilot/releases/tag/river-pilot/261003-cccccccc",
            ),
            _ => MockReply::status(404, "not found"),
        });
        let api = MockServer::start(|_, _| {
            MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                .with_header("x-ratelimit-remaining", "0")
        });

        let transport = test_transport(&github, &api, None, None);
        let err = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap_err();
        assert_eq!(
            err.downcast_ref::<AccessError>(),
            Some(&AccessError::RateLimited)
        );
        assert!(
            github.calls().is_empty(),
            "rate-limited pointer read must fail closed without consulting /releases/latest"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rate_limited_api_with_expired_token_and_stale_gh_preserves_rate_limited_access_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\nprintf 'gh: Bad credentials (HTTP 401)\\n' >&2\nexit 1\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(|_, auth| {
            if auth.is_some() {
                MockReply::status(401, r#"{"message":"Bad credentials"}"#)
            } else {
                MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                    .with_header("x-ratelimit-remaining", "0")
            }
        });

        let transport = test_transport(&github, &api, Some("ghp_expired"), Some(fake_gh));
        let err = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/main").unwrap_err();
        assert_eq!(
            err.downcast_ref::<AccessError>(),
            Some(&AccessError::RateLimited)
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_repo_with_unauthorized_gh_preserves_access_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\nprintf 'gh: Not Found (HTTP 404)\\n' >&2\nexit 1\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let api = MockServer::start(|_, _| MockReply::status(404, r#"{"message":"Not Found"}"#));

        let transport = test_transport(&github, &api, None, Some(fake_gh));
        let err = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/main").unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<AccessError>(),
                Some(AccessError::UnauthorizedOrNotFound { status: 404, .. })
            ),
            "expected UnauthorizedOrNotFound(404), got {err:#}"
        );
    }

    #[test]
    fn private_repo_without_token_or_gh_returns_clean_error_without_command_dump() {
        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let api = MockServer::start(|_, _| MockReply::status(404, r#"{"message":"Not Found"}"#));
        let transport = test_transport(&github, &api, None, None);
        let err = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            err.downcast_ref::<AccessError>().is_some(),
            "expected AccessError, got {msg}"
        );
        assert!(!msg.contains("exit status"), "{msg}");
        assert!(!msg.contains("/gh api"), "{msg}");
        assert!(msg.contains("HTTP 404"), "{msg}");
    }

    #[test]
    fn rate_limit_403_produces_rate_limited_access_error() {
        let github = MockServer::start(|_, _| MockReply::status(404, "no asset"));
        let api = MockServer::start(|_, _| {
            MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                .with_header("x-ratelimit-remaining", "0")
        });
        let transport = test_transport(&github, &api, None, None);
        let err = compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap_err();
        assert_eq!(
            err.downcast_ref::<AccessError>(),
            Some(&AccessError::RateLimited)
        );
        assert!(err.to_string().contains("rate limit"), "{err}");
    }

    #[test]
    fn redirect_to_untrusted_host_is_refused() {
        let github =
            MockServer::start(|_, _| MockReply::redirect("https://evil.example/payload.tar.gz"));
        let api = MockServer::start(|_, _| MockReply::status(404, ""));
        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer("261002-bbbbbbbb");
        let err = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Refused redirect to untrusted location"),
            "{err:#}"
        );
    }

    #[test]
    fn oversized_response_is_rejected_before_and_during_streaming() {
        let github = MockServer::start(|_, _| MockReply::ok(vec![b'x'; 2048]));
        let api = MockServer::start(|_, _| MockReply::status(404, ""));
        let mut transport = test_transport(&github, &api, None, None);
        transport.max_metadata_bytes = 512;
        let ptr = pointer("261002-bbbbbbbb");
        let err = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("maximum allowed size"),
            "{err:#}"
        );

        // Also enforce the limit during streaming when Content-Length is omitted
        // (HTTP/1.1 chunked transfer encoding).
        let (addr_tx, addr_rx) = mpsc::channel();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let _chunked_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                addr_tx.send(listener.local_addr().unwrap()).unwrap();
                tokio::select! {
                    _ = &mut shutdown_rx => {}
                    accepted = listener.accept() => {
                        if let Ok((mut socket, _)) = accepted {
                            let mut buf = [0u8; 2048];
                            let _ = socket.read(&mut buf).await;
                            let chunk = "x".repeat(1024);
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
                                chunk.len()
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                    }
                }
            });
        });
        let chunked_addr = addr_rx.recv().unwrap();
        transport.github_origin = format!("http://{chunked_addr}");
        let err = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap_err();
        let _ = shutdown_tx.send(());
        assert!(
            format!("{err:#}").contains("maximum allowed size"),
            "{err:#}"
        );
    }

    #[test]
    fn redirect_loop_exceeding_max_hops_is_refused() {
        let github = MockServer::start(|path, _| MockReply::redirect(path));
        let api = MockServer::start(|_, _| MockReply::status(404, ""));
        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer("261002-bbbbbbbb");
        let err = manifest_bytes_with(
            &transport,
            REPOSITORY,
            Some("river-pilot/261002-bbbbbbbb"),
            &ptr,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("redirected too many times"),
            "{err:#}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn signed_out_gh_fallback_returns_clean_access_error_without_raw_command() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\nprintf 'To get started with GitHub CLI, please run: gh auth login\\n' >&2\nexit 4\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let api = MockServer::start(|_, _| MockReply::status(404, r#"{"message":"Not Found"}"#));
        let transport = test_transport(&github, &api, None, Some(fake_gh));
        let err = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap_err();
        let msg = format!("{err:#}");
        assert!(err.downcast_ref::<AccessError>().is_some(), "{msg}");
        assert!(!msg.contains("exit status"), "{msg}");
        assert!(!msg.contains("/gh"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn private_repo_falls_back_to_gh_cli_when_present_and_signed_in() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\nprintf '%s' '{\"body\":\"{\\\"build_id\\\":\\\"261002-bbbbbbbb\\\",\\\"manifest_url\\\":\\\"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1\\\"}\"}'\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let api = MockServer::start(|_, _| MockReply::status(404, "private"));
        let transport = test_transport(&github, &api, None, Some(fake_gh));
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");
    }

    #[cfg(unix)]
    #[test]
    fn gh_can_read_repository_distinguishes_signed_out_from_authenticated_gh() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let signed_out = dir.path().join("gh-signed-out");
        fs_err::write(&signed_out, "#!/bin/sh\nexit 4\n").unwrap();
        fs_err::set_permissions(&signed_out, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!gh_can_read_repository_with(&signed_out, REPOSITORY));

        let revoked = dir.path().join("gh-revoked");
        fs_err::write(
            &revoked,
            "#!/bin/sh\nprintf 'gh: Bad credentials (HTTP 401)\\n' >&2\nexit 1\n",
        )
        .unwrap();
        fs_err::set_permissions(&revoked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!gh_can_read_repository_with(&revoked, REPOSITORY));

        let authed = dir.path().join("gh-authed");
        fs_err::write(
            &authed,
            "#!/bin/sh\n[ -z \"${GH_TOKEN:-}\" ] && [ -z \"${GITHUB_TOKEN:-}\" ] || exit 9\nprintf '{}\\n'\nexit 0\n",
        )
        .unwrap();
        fs_err::set_permissions(&authed, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(gh_can_read_repository_with(&authed, REPOSITORY));
    }

    #[tokio::test]
    async fn published_manifest_works_when_called_from_inside_a_tokio_runtime() {
        let github = MockServer::start(|path, _| match path {
            "/riverai-org/river-pilot/releases/download/river-pilot/main-261002-bbbbbbbb/latest.json" => {
                MockReply::ok(r#"{"build_id":"261002-bbbbbbbb","link_level":2}"#)
            }
            _ => MockReply::status(404, "not found"),
        });
        let api = MockServer::start(|path, _| {
            match path {
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/main" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                })
                .to_string(),
            ),
            _ => panic!("unexpected API call: {path}"),
        }
        });
        let transport = test_transport(&github, &api, None, None);
        let bytes = tokio::task::spawn_blocking(move || {
            published_manifest_with(&transport, REPOSITORY, "river-pilot/main")
        })
        .await
        .unwrap()
        .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"link_level\":2"));
    }

    #[test]
    fn pointer_release_with_attached_download_assets_still_reads_body_and_immutable_manifest() {
        let main_manifest = MANIFEST.replace(
            r#""version": "0.0.0+261002-bbbbbbbb""#,
            r#""version": "0.0.0+261002-bbbbbbbb.main""#,
        );
        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let cdn = MockServer::start(move |path, _| match path {
            "/immutable-release-manifest" => MockReply::ok(MANIFEST),
            "/immutable-main-manifest" => MockReply::ok(main_manifest.clone()),
            _ => MockReply::status(404, "missing"),
        });
        let cdn_origin = cdn.origin.clone();
        let api = MockServer::start(move |path, auth| {
            if auth != Some("Bearer ghp_pointer_assets_test") {
                return MockReply::status(404, r#"{"message":"Not Found"}"#);
            }
            let pointer_assets = serde_json::json!([
                {
                    "id": 201,
                    "name": "River-Pilot.dmg",
                    "state": "uploaded",
                    "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/201"
                },
                {
                    "id": 202,
                    "name": "River-Pilot.app.tar.gz",
                    "state": "uploaded",
                    "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/202"
                },
                {
                    "id": 203,
                    "name": "River-Pilot-windows-x86_64-setup.exe",
                    "state": "uploaded",
                    "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/203"
                },
                {
                    "id": 204,
                    "name": "River-Pilot-windows-x86_64.msi",
                    "state": "uploaded",
                    "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/204"
                }
            ]);
            match path {
                "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                    serde_json::json!({
                        "id": 41,
                        "tag_name": "river-pilot/latest",
                        "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/100","mirrored":true}"#,
                        "assets": pointer_assets,
                    })
                    .to_string(),
                ),
                "/repos/riverai-org/river-pilot/releases/tags/river-pilot/main" => MockReply::ok(
                    serde_json::json!({
                        "id": 42,
                        "tag_name": "river-pilot/main",
                        "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/101","mirrored":true}"#,
                        "assets": pointer_assets,
                    })
                    .to_string(),
                ),
                "/repos/riverai-org/river-pilot/releases/assets/100" => {
                    MockReply::redirect(format!("{cdn_origin}/immutable-release-manifest"))
                }
                "/repos/riverai-org/river-pilot/releases/assets/101" => {
                    MockReply::redirect(format!("{cdn_origin}/immutable-main-manifest"))
                }
                other => {
                    panic!("pointer assets must never be fetched instead of manifest_url: {other}")
                }
            }
        });

        let transport = test_transport(&github, &api, Some("ghp_pointer_assets_test"), None);
        for (tag, channel, expected_asset) in [
            (
                "river-pilot/latest",
                Channel::Release,
                "repos/riverai-org/river-pilot/releases/assets/100",
            ),
            (
                "river-pilot/main",
                Channel::Main,
                "repos/riverai-org/river-pilot/releases/assets/101",
            ),
        ] {
            let ptr = pointer_for_tag_with(&transport, REPOSITORY, tag).unwrap();
            assert_eq!(ptr.build.as_str(), "261002-bbbbbbbb");
            assert_eq!(ptr.manifest, expected_asset);

            let manifest_raw = published_manifest_with(&transport, REPOSITORY, tag).unwrap();
            let parsed = parse_manifest(&manifest_raw, &ptr, channel, "darwin-aarch64").unwrap();
            assert_eq!(parsed.build.id.as_str(), "261002-bbbbbbbb");
            assert_eq!(
                parsed.archive,
                "repos/riverai-org/river-pilot/releases/assets/11"
            );
        }
    }

    #[test]
    fn pointer_and_manifest_parse_optional_build_timestamp_and_reject_mismatches() {
        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(|path, _| {
            match path {
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261002-bbbbbbbb","build_timestamp":1790980000,"manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1","mirrored":true}"#
                })
                .to_string(),
            ),
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/main" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261002-bbbbbbbb","manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/2"}"#
                })
                .to_string(),
            ),
            _ => MockReply::status(404, "not found"),
        }
        });

        let transport = test_transport(&github, &api, None, None);
        let ptr_with_ts =
            pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();
        assert_eq!(ptr_with_ts.build_timestamp, Some(1_790_980_000));

        // Legacy pointer without build_timestamp still parses cleanly.
        let ptr_legacy = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/main").unwrap();
        assert_eq!(ptr_legacy.build_timestamp, None);

        // Matching manifest timestamp succeeds.
        let manifest_with_ts = MANIFEST.replace(
            r#""build_id": "261002-bbbbbbbb","#,
            r#""build_id": "261002-bbbbbbbb", "build_timestamp": 1790980000,"#,
        );
        let parsed = parse_manifest(
            manifest_with_ts.as_bytes(),
            &ptr_with_ts,
            Channel::Release,
            "linux-x86_64",
        )
        .unwrap();
        assert_eq!(parsed.build_timestamp, Some(1_790_980_000));

        // Legacy manifest without build_timestamp inherits pointer timestamp cleanly.
        let parsed_legacy_manifest = parse_manifest(
            MANIFEST.as_bytes(),
            &ptr_with_ts,
            Channel::Release,
            "linux-x86_64",
        )
        .unwrap();
        assert_eq!(parsed_legacy_manifest.build_timestamp, Some(1_790_980_000));

        // Conflicting pointer vs manifest build_timestamp is rejected.
        let mismatched = MANIFEST.replace(
            r#""build_id": "261002-bbbbbbbb","#,
            r#""build_id": "261002-bbbbbbbb", "build_timestamp": 1790999999,"#,
        );
        let err = parse_manifest(
            mismatched.as_bytes(),
            &ptr_with_ts,
            Channel::Release,
            "linux-x86_64",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("build_timestamp"), "{err}");
    }

    #[test]
    fn compare_commits_treats_http_404_no_common_ancestor_as_diverged() {
        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(|path, auth| {
            let base = path.split('?').next().unwrap_or(path);
            match base {
                // Public repo squash: 404 "No common ancestor" without auth.
                "/repos/riverai-org/river-pilot/compare/138e26ef...2a6597da" => MockReply::status(
                    404,
                    r#"{"message":"No common ancestor between 138e26ef and 2a6597da.","status":"404"}"#,
                ),
                // Private repo squash: 404 "Not Found" without auth, 404 "No common ancestor" with auth.
                "/repos/riverai-org/river-pilot/compare/11111111...22222222" => {
                    if auth == Some("Bearer ghp_private") {
                        MockReply::status(
                            404,
                            r#"{"message":"No common ancestor between 11111111 and 22222222."}"#,
                        )
                    } else {
                        MockReply::status(404, r#"{"message":"Not Found"}"#)
                    }
                }
                // Unauthorized private repo: plain 404 "Not Found" must stay an AccessError.
                _ => MockReply::status(404, r#"{"message":"Not Found"}"#),
            }
        });

        let transport = test_transport(&github, &api, Some("ghp_private"), None);
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "138e26ef", "2a6597da").unwrap(),
            "diverged"
        );
        // Should NOT waste a token retry when unauthenticated already got "No common ancestor".
        assert_eq!(api.calls().len(), 1);
        assert_eq!(api.calls()[0].1, None);

        // Private repo retries with token and maps authenticated 404 "No common ancestor" to "diverged".
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap(),
            "diverged"
        );
        assert_eq!(api.calls().len(), 3);

        // Plain 404 "Not Found" must NEVER be mistaken for "diverged".
        let err = compare_commits_with(&transport, REPOSITORY, "aaaaaaaa", "bbbbbbbb").unwrap_err();
        assert!(matches!(
            err.downcast_ref::<AccessError>(),
            Some(AccessError::UnauthorizedOrNotFound { status: 404, .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn compare_commits_gh_fallback_treats_no_common_ancestor_as_diverged() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\nprintf 'gh: No common ancestor between 138e26ef and 2a6597da. (HTTP 404)\\n' >&2\nexit 1\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "private"));
        let api = MockServer::start(|_, _| MockReply::status(404, r#"{"message":"Not Found"}"#));
        let transport = test_transport(&github, &api, None, Some(fake_gh));
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "138e26ef", "2a6597da").unwrap(),
            "diverged"
        );
    }

    #[test]
    fn full_public_update_check_with_timestamps_makes_zero_compare_api_calls() {
        let github = MockServer::start(|path, _| match path {
            "/riverai-org/river-pilot/releases/download/river-pilot/261208-2a6597da/latest.json" => {
                MockReply::ok(
                    r#"{
                        "version": "0.0.0+261208-2a6597da",
                        "build_id": "261208-2a6597da",
                        "build_timestamp": 1796740000,
                        "platforms": {
                            "linux-x86_64": {
                                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/99",
                                "signature": "sig"
                            }
                        }
                    }"#,
                )
            }
            _ => MockReply::status(404, "not found"),
        });
        let api = MockServer::start(|path, _| {
            match path {
            "/repos/riverai-org/river-pilot/releases/tags/river-pilot/latest" => MockReply::ok(
                serde_json::json!({
                    "body": r#"{"build_id":"261208-2a6597da","build_timestamp":1796740000,"manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1"}"#
                })
                .to_string(),
            ),
            other if other.contains("/compare/") => {
                panic!("/compare API must not be called when ordering by timestamp or date: {other}")
            }
            other => panic!("unexpected API call: {other}"),
        }
        });

        let transport = test_transport(&github, &api, None, None);
        let ptr = pointer_for_tag_with(&transport, REPOSITORY, "river-pilot/latest").unwrap();

        // Both cross-day legacy install and same-day timestamped install order with 0 /compare calls.
        let legacy = BuildId::parse("261204-138e26ef").unwrap();
        let same_day = BuildId::parse("261208-11111111").unwrap();
        assert_eq!(
            crate::order::order(
                crate::order::BuildRef::new(&legacy, None),
                crate::order::BuildRef::new(&ptr.build, ptr.build_timestamp),
                |base, head| compare_commits_with(&transport, REPOSITORY, base, head),
            )
            .unwrap(),
            crate::order::Order::Newer
        );
        assert_eq!(
            crate::order::order(
                crate::order::BuildRef::new(&same_day, Some(1_796_730_000)),
                crate::order::BuildRef::new(&ptr.build, ptr.build_timestamp),
                |base, head| compare_commits_with(&transport, REPOSITORY, base, head),
            )
            .unwrap(),
            crate::order::Order::Newer
        );
        assert_eq!(
            api.calls().len(),
            1,
            "only the pointer tag read hit api.github.com; zero /compare calls"
        );
    }

    #[test]
    fn legacy_pointer_and_manifest_readers_ignore_new_build_timestamp_field() {
        // Exact pre-change pointer and manifest schemas (without build_timestamp)
        // must deserialize the new JSON payloads cleanly so older installed
        // clients never break when timestamped releases ship.
        #[derive(Deserialize)]
        struct LegacyPointerBody {
            build_id: String,
            manifest_url: String,
        }
        #[derive(Deserialize)]
        struct LegacyManifestArchive {
            url: String,
            signature: String,
        }
        #[derive(Deserialize)]
        struct LegacyManifestBody {
            version: String,
            build_id: String,
            notes: Option<String>,
            platforms: BTreeMap<String, LegacyManifestArchive>,
        }

        let new_pointer_json = r#"{"build_id":"261208-2a6597da","build_timestamp":1796740000,"manifest_url":"https://api.github.com/repos/riverai-org/river-pilot/releases/assets/1","mirrored":true}"#;
        let ptr: LegacyPointerBody = serde_json::from_str(new_pointer_json).unwrap();
        assert_eq!(ptr.build_id, "261208-2a6597da");
        assert!(ptr.manifest_url.ends_with("/releases/assets/1"));

        let new_manifest_json = MANIFEST.replace(
            r#""build_id": "261002-bbbbbbbb","#,
            r#""build_id": "261002-bbbbbbbb", "build_timestamp": 1790980000,"#,
        );
        let manifest: LegacyManifestBody = serde_json::from_str(&new_manifest_json).unwrap();
        assert_eq!(manifest.build_id, "261002-bbbbbbbb");
        assert_eq!(manifest.version, "0.0.0+261002-bbbbbbbb");
        assert!(manifest.notes.is_some());
        assert_eq!(manifest.platforms["linux-x86_64"].signature, "linux-x86_64");
        assert!(
            manifest.platforms["linux-x86_64"]
                .url
                .ends_with("/releases/assets/23")
        );
    }

    #[test]
    fn compare_commits_retries_with_token_on_429_and_never_leaks_token_on_error() {
        const TOKEN: &str = "ghp_compare_test";
        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(|path, auth| {
            let base = path.split('?').next().unwrap_or(path);
            match base {
                "/repos/riverai-org/river-pilot/compare/11111111...22222222" => {
                    if auth == Some(format!("Bearer {TOKEN}").as_str()) {
                        MockReply::ok(r#"{"status":"ahead"}"#)
                    } else {
                        MockReply::status(429, r#"{"message":"rate limit exceeded"}"#)
                    }
                }
                "/repos/riverai-org/river-pilot/compare/33333333...44444444" => {
                    if auth.is_some() {
                        MockReply::status(
                            422,
                            format!(r#"{{"message":"rejected Bearer {TOKEN} and {TOKEN}"}}"#),
                        )
                    } else {
                        MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                            .with_header("x-ratelimit-remaining", "0")
                    }
                }
                _ => MockReply::status(404, "not found"),
            }
        });

        let transport = test_transport(&github, &api, Some(TOKEN), None);
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap(),
            "ahead"
        );
        let calls = api.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1, None);
        assert_eq!(calls[1].1.as_deref(), Some("Bearer ghp_compare_test"));

        let err = compare_commits_with(&transport, REPOSITORY, "33333333", "44444444").unwrap_err();
        let message = format!("{err:#}");
        assert!(
            !message.contains(TOKEN),
            "token must never leak into compare error: {message}"
        );
        assert!(message.contains("[redacted]"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn compare_commits_falls_back_to_gh_cli_when_rate_limited() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_gh = dir.path().join("gh");
        fs_err::write(
            &fake_gh,
            "#!/bin/sh\n[ -z \"${GH_TOKEN:-}\" ] && [ -z \"${GITHUB_TOKEN:-}\" ] || exit 9\nprintf 'ahead\\n'\n",
        )
        .unwrap();
        fs_err::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let github = MockServer::start(|_, _| MockReply::status(404, "unused"));
        let api = MockServer::start(|_, _| {
            MockReply::status(403, r#"{"message":"API rate limit exceeded"}"#)
                .with_header("x-ratelimit-remaining", "0")
        });

        let transport = test_transport(&github, &api, None, Some(fake_gh));
        assert_eq!(
            compare_commits_with(&transport, REPOSITORY, "11111111", "22222222").unwrap(),
            "ahead"
        );
    }
}
