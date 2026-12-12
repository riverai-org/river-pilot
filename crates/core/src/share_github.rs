//! Built-in open-source GitHub Gist [`ShareProvider`] backend (`github-gist`).
//!
//! Secret Gists are always labeled `"Anyone with the link"` (never `"Private"`).
//! Every `gh` call executes through [`crate::workflow::gh_at_env`] with
//! credential-scrubbed stderr (`crate::credentials::Operation`), streams JSON
//! bodies over stdin (zero payload files on disk), and pins one `gh auth token`
//! snapshot via `GH_TOKEN` across all calls of each operation.

#[cfg(test)]
use std::sync::Arc;
use std::{
    collections::HashSet,
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use river_pilot_harness::tools::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    app::Core,
    artifact_shares::{
        PreUploadError, ShareAudienceKind, ShareCapabilities, ShareProvider, ShareProviderStatus,
        ShareRemoteResult, ShareRevoke, ShareUpload, Shares, UploadGraceActiveError,
    },
    credentials::Operation,
    workflow::command_says,
};

pub const GIST_PROVIDER_ID: &str = "github-gist";
pub const GIST_PROVIDER_LABEL: &str = "GitHub \u{00b7} Gist";
pub const GIST_AUDIENCE_LABEL: &str = "Anyone with the link";

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const GIST_SCAN_PER_PAGE: usize = 100;

static GH_AUTH_CACHE: LazyLock<Mutex<Option<(Instant, ShareProviderStatus)>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
pub(crate) type TestGhFn = Arc<
    dyn Fn(&[&str], &[(&str, &str)], Option<&[u8]>) -> BoxFuture<'static, Result<String>>
        + Send
        + Sync
        + 'static,
>;

/// Matches `gh`'s own structured HTTP 404 trailer (`gh: ... (HTTP 404)`),
/// never a raw `"404"` substring inside a gist ID or URL in a transport error.
fn is_gh_http_404(said: &str) -> bool {
    said.lines().any(|line| {
        let t = line.trim();
        t.starts_with("gh: ") && t.ends_with("(HTTP 404)") && !t.contains("://")
    })
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn working_dir(core: &Core) -> String {
    if core.state.root.is_dir() {
        core.state.root.to_string_lossy().into_owned()
    } else {
        std::env::temp_dir().to_string_lossy().into_owned()
    }
}

fn gist_share_tag(share_id: &str) -> String {
    let compact: String = share_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("[rp-share:{compact}]")
}

fn is_valid_gist_id(id: &str) -> bool {
    let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    !id.is_empty() && id.len() <= 128 && id.bytes().all(ok)
}

#[derive(Serialize, Deserialize)]
struct GistRemoteMeta {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_id: Option<u64>,
}

impl GistRemoteMeta {
    fn parse(raw: &str) -> Result<Self> {
        let t = raw.trim();
        let meta = if t.starts_with('{') {
            serde_json::from_str(t).context("Parsing stored GitHub Gist remote metadata")?
        } else {
            Self {
                id: t.to_owned(),
                owner_id: None,
            }
        };
        ensure!(is_valid_gist_id(&meta.id), "Invalid GitHub Gist ID");
        Ok(meta)
    }
}

fn positive_u64(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&id| id > 0)
}

fn sanitize_leaf_filename(name: &str, fallback: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
        .collect();
    match cleaned.trim() {
        "" | "." | ".." => fallback.to_owned(),
        t if t.eq_ignore_ascii_case(".git") => fallback.to_owned(),
        t => t.to_owned(),
    }
}

fn utf8_payload(req: &ShareUpload) -> Result<(String, &str, String)> {
    ensure!(
        req.audience_kind == ShareAudienceKind::AnyoneWithLink,
        "GitHub Gist shares are always accessible to anyone with the link"
    );
    let text = std::str::from_utf8(&req.bytes)
        .map_err(|_| anyhow!("GitHub Gist only supports UTF-8 text artifacts."))?;
    ensure!(
        !text.is_empty(),
        "GitHub Gist cannot publish an empty file."
    );
    let name = sanitize_leaf_filename(&req.filename, "artifact.txt");
    Ok((
        name,
        text,
        format!("{} {}", req.title, gist_share_tag(&req.share_id)),
    ))
}

fn finish_gist_result(
    raw: &str,
    fallback_id: Option<&str>,
    fallback_owner_id: Option<u64>,
    revision: u64,
) -> Result<ShareRemoteResult> {
    let v: Value = serde_json::from_str(raw).context("Parsing Gist response")?;
    let id = non_empty(v["id"].as_str())
        .or(fallback_id)
        .context("Missing gist id")?
        .to_owned();
    ensure!(is_valid_gist_id(&id), "Invalid gist id");
    let url = non_empty(v["html_url"].as_str())
        .context("Missing gist html_url")?
        .to_owned();
    ensure!(url.starts_with("https://"), "Non-HTTPS gist URL");
    let owner_id = positive_u64(&v["owner"]["id"]).or(fallback_owner_id);
    Ok(ShareRemoteResult {
        remote_id: serde_json::to_string(&GistRemoteMeta { id, owner_id })?,
        url,
        revision: Some(revision),
        audience_label: Some(GIST_AUDIENCE_LABEL.to_owned()),
    })
}

/// One token snapshot pinned across all `gh` calls of an operation so a
/// concurrent `gh auth switch` cannot split `/user` and Gist API calls across
/// two accounts. Intentionally does not implement `Debug`.
struct GhSession<'a> {
    provider: &'a GitHubGistShareProvider,
    op: Operation,
    cwd: String,
    token: String,
}

impl<'a> GhSession<'a> {
    async fn start(provider: &'a GitHubGistShareProvider, core: &Core) -> Result<Self> {
        let (op, cwd) = (Operation::new(), working_dir(core));
        let args = ["auth", "token", "-h", "github.com"];
        let raw = provider
            .run_gh(&op, STATUS_TIMEOUT, &cwd, &args, &[], None)
            .await
            .context("Unable to resolve GitHub authentication token; run `gh auth login`")?;
        let tok = raw.trim();
        ensure!(
            !tok.is_empty() && !tok.chars().any(char::is_control),
            "GitHub CLI returned an invalid authentication token; run `gh auth login`"
        );
        Ok(Self {
            provider,
            op,
            cwd,
            token: tok.to_owned(),
        })
    }

    async fn api(&self, limit: Duration, args: &[&str], stdin: Option<&[u8]>) -> Result<String> {
        let envs = [("GH_TOKEN", self.token.as_str())];
        self.provider
            .run_gh(&self.op, limit, &self.cwd, args, &envs, stdin)
            .await
    }

    async fn api_json(&self, method: &str, ep: &str, payload: &Value) -> Result<String> {
        let bytes = serde_json::to_vec(payload)?;
        let args = ["api", "-X", method, ep, "--input", "-"];
        self.api(COMMAND_TIMEOUT, &args, Some(&bytes)).await
    }

    async fn user_id(&self) -> Result<u64> {
        let raw = self
            .api(STATUS_TIMEOUT, &["api", "-X", "GET", "/user"], None)
            .await?;
        let v: Value = serde_json::from_str(&raw).context("Parsing GitHub /user")?;
        positive_u64(&v["id"]).context("GitHub /user missing numeric id")
    }

    async fn delete_verified(&self, gist_id: &str, recorded_owner_id: Option<u64>) -> Result<()> {
        ensure!(is_valid_gist_id(gist_id), "Invalid GitHub Gist ID");
        let ep = format!("/gists/{gist_id}");
        match self
            .api(COMMAND_TIMEOUT, &["api", "-X", "DELETE", &ep], None)
            .await
        {
            Ok(out) => {
                ensure!(
                    out.trim().is_empty(),
                    "Unexpected response body deleting Gist {gist_id}"
                );
                Ok(())
            }
            Err(err) if command_says(&err, is_gh_http_404) => {
                if let Some(expected_id) = recorded_owner_id {
                    let cur_id = self.user_id().await?;
                    ensure!(
                        cur_id == expected_id,
                        "Gist 404 under wrong GitHub account id {cur_id}, expected {expected_id}"
                    );
                }
                match self
                    .api(COMMAND_TIMEOUT, &["api", "-X", "GET", &ep], None)
                    .await
                {
                    Ok(_) => bail!(
                        "GitHub Gist {gist_id} still exists; check gh account and `gist` scope"
                    ),
                    Err(e) if command_says(&e, is_gh_http_404) => Ok(()),
                    Err(e) => Err(e).context("Verifying GitHub Gist deletion after 404"),
                }
            }
            Err(err) => Err(err).context("Deleting GitHub Gist"),
        }
    }
}

/// Opt-in GitHub Gist sharing provider using the user's `gh` CLI.
/// Secret Gists are always advertised as `AnyoneWithLink` / `"Anyone with the link"`.
#[derive(Default)]
pub struct GitHubGistShareProvider {
    #[cfg(test)]
    test_gh: Option<TestGhFn>,
}

impl GitHubGistShareProvider {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn with_gh_for_test(test_gh: TestGhFn) -> Self {
        Self {
            test_gh: Some(test_gh),
        }
    }

    async fn run_gh(
        &self,
        op: &Operation,
        limit: Duration,
        cwd: &str,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Result<String> {
        #[cfg(test)]
        if let Some(ref fake) = self.test_gh {
            return fake(args, envs, stdin).await;
        }
        crate::workflow::gh_at_env(op, limit, Some("github.com"), cwd, args, envs, stdin).await
    }
}

impl ShareProvider for GitHubGistShareProvider {
    fn id(&self) -> &str {
        GIST_PROVIDER_ID
    }

    fn label(&self) -> &str {
        GIST_PROVIDER_LABEL
    }

    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::AnyoneWithLink
    }

    fn supports_audience(&self, kind: ShareAudienceKind) -> bool {
        kind == ShareAudienceKind::AnyoneWithLink
    }

    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        GIST_AUDIENCE_LABEL.to_owned()
    }

    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: false,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }

    fn status<'a>(&'a self, core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async move {
            #[cfg(test)]
            let cache = self.test_gh.is_none();
            #[cfg(not(test))]
            let cache = true;
            if cache && let Some((at, st)) = GH_AUTH_CACHE.lock().as_ref() {
                let secs = if matches!(st, ShareProviderStatus::Ready) {
                    30
                } else {
                    10
                };
                if at.elapsed() < Duration::from_secs(secs) {
                    return st.clone();
                }
            }
            let (op, cwd) = (Operation::new(), working_dir(core));
            let args = ["auth", "status", "-h", "github.com"];
            let status = match self
                .run_gh(&op, STATUS_TIMEOUT, &cwd, &args, &[], None)
                .await
            {
                Ok(_) => ShareProviderStatus::Ready,
                Err(_) => ShareProviderStatus::Unconfigured {
                    hint: "Run `gh auth login` to share via GitHub Gist.".to_owned(),
                },
            };
            if cache {
                *GH_AUTH_CACHE.lock() = Some((Instant::now(), status.clone()));
            }
            status
        })
    }

    fn publish<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            let (filename, text, description) = utf8_payload(&req)?;
            let session = GhSession::start(self, core).await?;
            let owner_id = session.user_id().await?;
            let marker = format!("pending:{owner_id}");
            ensure!(
                Shares::record_pending_remote_id(core, &req.share_id, &marker)?,
                "Share publish was superseded or revoked before upload started"
            );
            let payload = json!({
                "description": description,
                "public": false,
                "files": { &filename: { "content": text } }
            });
            let raw = session
                .api_json("POST", "/gists", &payload)
                .await
                .context("Creating GitHub Gist")?;
            finish_gist_result(&raw, None, Some(owner_id), req.revision)
        })
    }

    fn update<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            if let Some(remaining) = core
                .state
                .shares
                .uncertain_upload_grace_remaining(&req.share_id)
            {
                return Err(UploadGraceActiveError { remaining }.into());
            }
            // Any failure strictly before PATCH writes nothing remotely; wrap in
            // `PreUploadError` so settlement does not arm 120s uncertain grace.
            let (filename, text, description) = utf8_payload(&req).map_err(PreUploadError)?;
            let existing = GistRemoteMeta::parse(
                non_empty(req.remote_id.as_deref())
                    .context("Existing GitHub Gist ID is required to update a gist")
                    .map_err(PreUploadError)?,
            )
            .map_err(PreUploadError)?;
            let ep = format!("/gists/{}", existing.id);
            let session = GhSession::start(self, core).await.map_err(PreUploadError)?;

            // Null ONLY live remote filenames != `filename` (absent names 422).
            let inspect = ["api", "-X", "GET", &ep, "--jq", ".files|keys"];
            let live_raw = session
                .api(COMMAND_TIMEOUT, &inspect, None)
                .await
                .context("Inspecting existing GitHub Gist files before update")
                .map_err(PreUploadError)?;
            let live_names: Vec<String> = serde_json::from_str(&live_raw)
                .context("Parsing live GitHub Gist filenames before update")
                .map_err(PreUploadError)?;
            let mut files: Map<String, Value> = live_names
                .into_iter()
                .filter(|n| n != &filename)
                .map(|n| (n, Value::Null))
                .collect();
            files.insert(filename, json!({ "content": text }));

            let payload = json!({ "description": description, "files": files });
            let raw = session
                .api_json("PATCH", &ep, &payload)
                .await
                .context("Updating GitHub Gist")?;
            finish_gist_result(&raw, Some(&existing.id), existing.owner_id, req.revision)
        })
    }

    fn revoke<'a>(&'a self, core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let Some(raw) = non_empty(req.remote_id.as_deref()) else {
                return Ok(());
            };
            let Some(expected_raw) = raw.strip_prefix("pending:").map(str::trim) else {
                let meta = GistRemoteMeta::parse(raw)?;
                let session = GhSession::start(self, core).await?;
                return session.delete_verified(&meta.id, meta.owner_id).await;
            };
            let expected_id: u64 = expected_raw
                .parse()
                .ok()
                .filter(|&id| id > 0)
                .context("Invalid pending GitHub Gist owner ID")?;
            let session = GhSession::start(self, core).await?;
            let cur_id = session.user_id().await?;
            ensure!(
                cur_id == expected_id,
                "Refusing crash-recovery Gist revoke: gh account id {cur_id}, expected {expected_id}"
            );

            // Collect matching orphans across all pages BEFORE deleting (avoids
            // page-shift skips), guarded against repeated-page loops via `seen_ids`.
            let tag = gist_share_tag(&req.share_id);
            let mut seen_ids = HashSet::new();
            let mut matches: Vec<(String, Option<u64>)> = Vec::new();
            for page in 1u32.. {
                let ep = format!("/gists?per_page={GIST_SCAN_PER_PAGE}&page={page}");
                let list_raw = session
                    .api(COMMAND_TIMEOUT, &["api", "-X", "GET", &ep], None)
                    .await
                    .context("Listing recent GitHub Gists during crash-recovery revoke")?;
                let entries: Vec<Value> = serde_json::from_str(&list_raw)
                    .context("Parsing GitHub Gist list response during revoke")?;
                let page_len = entries.len();
                let mut page_new = 0usize;
                for entry in entries {
                    let Some(id) = non_empty(entry["id"].as_str()).filter(|s| is_valid_gist_id(s))
                    else {
                        continue;
                    };
                    if !seen_ids.insert(id.to_owned()) {
                        continue;
                    }
                    page_new += 1;
                    if entry["description"]
                        .as_str()
                        .is_some_and(|d| d.contains(&tag))
                    {
                        let owner_id = positive_u64(&entry["owner"]["id"]).or(Some(expected_id));
                        matches.push((id.to_owned(), owner_id));
                    }
                }
                if page_len < GIST_SCAN_PER_PAGE {
                    break;
                }
                ensure!(
                    page_new > 0,
                    "GitHub Gist listing repeated entries without advancing; refusing to confirm revocation"
                );
            }
            // Delete any extra duplicates first while `pending:` stays intact,
            // then persist the final discovered ID BEFORE deleting it so any
            // post-grace pass targets it directly instead of rescanning `/gists`.
            let last_idx = matches.len().saturating_sub(1);
            for (idx, (id, owner_id)) in matches.into_iter().enumerate() {
                if idx == last_idx {
                    let meta = GistRemoteMeta {
                        id: id.clone(),
                        owner_id,
                    };
                    Shares::record_discovered_remote_id(
                        core,
                        &req.share_id,
                        &serde_json::to_string(&meta)?,
                    )?;
                }
                session.delete_verified(&id, owner_id).await?;
            }
            Ok(())
        })
    }
}
