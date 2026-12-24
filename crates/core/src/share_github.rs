//! Built-in open-source GitHub Gist [`ShareProvider`] backend (`github-gist`).
//!
//! Secret Gists are always labeled `"Anyone with the link"` (never `"Private"`).
//! Every `gh` call executes through [`crate::workflow::gh_at_env`] with
//! credential-scrubbed stderr (`crate::credentials::Operation`), streams JSON
//! bodies over stdin (zero payload files on disk), and pins one `gh auth token`
//! snapshot via `GH_TOKEN` across all calls of each operation.
//!
//! The Gist API takes text only, but a gist is also a Git repository. A document
//! with pictures is committed together with them in a private temporary
//! repository and pushed with the same token.

#[cfg(test)]
use std::sync::Arc;
use std::{
    collections::{HashMap, HashSet},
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
/// GitHub refuses a push that holds a larger file.
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// The longest a transfer may take before it is given up as stuck. Shorter
/// than a linked computer waits for a share it asked for
/// (`session::SHARE_UPLOAD_PEER_DEADLINE_SECS`), so it hears the reason.
const PUSH_TIMEOUT: Duration = Duration::from_secs(600);

static GH_AUTH_CACHE: LazyLock<Mutex<Option<(Instant, ShareProviderStatus)>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
pub(crate) type TestGhFn = Arc<
    dyn Fn(&[&str], &[(&str, &str)], Option<&[u8]>) -> BoxFuture<'static, Result<String>>
        + Send
        + Sync
        + 'static,
>;

/// Where a test keeps the repositories of its gists, in place of GitHub.
#[cfg(test)]
pub(crate) type TestGistRepositories = std::path::PathBuf;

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
        Ok(self.user().await?.id)
    }

    async fn user(&self) -> Result<GistOwner> {
        let raw = self
            .api(STATUS_TIMEOUT, &["api", "-X", "GET", "/user"], None)
            .await?;
        let v: Value = serde_json::from_str(&raw).context("Parsing GitHub /user")?;
        Ok(GistOwner {
            id: positive_u64(&v["id"]).context("GitHub /user missing numeric id")?,
            login: v["login"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// Commits the document and its pictures as the gist's only files, and
    /// returns the commit ready to push. The document links to each picture by
    /// its content, so a reader never sees an old picture in a new version.
    async fn commit(
        &self,
        gist_id: &str,
        owner: &GistOwner,
        filename: &str,
        req: &ShareUpload,
    ) -> Result<GistCommit<'_>> {
        ensure!(!owner.login.is_empty(), "GitHub /user missing login");
        let folder = tempfile::tempdir().context("Making a folder for the gist's files")?;
        let repository = GistCommit {
            session: self,
            path: folder
                .path()
                .to_str()
                .context("The temporary folder's path is not UTF-8")?
                .to_owned(),
            _folder: folder,
            remote: self.provider.repository_url(gist_id),
            author: format!("{}+{}@users.noreply.github.com", owner.id, owner.login),
            refspec: String::new(),
            deadline: tokio::time::Instant::now() + PUSH_TIMEOUT,
            connection: Vec::new(),
        };
        // Git fails when there are none.
        let envs = [("GIT_DIR", repository.path.as_str())];
        let (op, folder) = (&self.op, &repository.path);
        let listing = crate::workflow::git_with_stdin(
            op,
            COMMAND_TIMEOUT,
            folder,
            &CONNECTION_ARGS,
            &envs,
            None,
        );
        let connection = connection_settings(&listing.await.unwrap_or_default());
        let repository = GistCommit {
            connection,
            ..repository
        };
        let git = async |args: &[&str], stdin: Option<&[u8]>| repository.git(args, stdin).await;
        git(&["init", "--quiet", "--bare", "--template="], None).await?;
        let refs = git(
            &["ls-remote", "--symref", "--", &repository.remote, "HEAD"],
            None,
        )
        .await?;
        let branch = refs
            .lines()
            .find_map(|line| line.strip_prefix("ref: ")?.strip_suffix("\tHEAD"))
            .filter(|branch| branch.starts_with("refs/heads/"))
            .context("The gist has no branch")?
            .to_owned();
        git(
            &[
                "fetch",
                "--quiet",
                "--depth=1",
                "--",
                &repository.remote,
                &branch,
            ],
            None,
        )
        .await?;
        let mut tree = String::new();
        let mut links = HashMap::new();
        for image in &req.images {
            let blob = git(&["hash-object", "-w", "--stdin"], Some(&image.bytes)).await?;
            // A gist lists its files by name: the document comes first.
            let name = format!("{filename}.{}", image.name);
            let link = format!(
                "https://gist.githubusercontent.com/{}/{gist_id}/raw/{blob}/{}",
                owner.login,
                urlencoding::encode(&name)
            );
            tree.push_str(&format!("100644 blob {blob}\t{name}\0"));
            links.insert(image.name.as_str(), link);
        }
        let text = req.text_with_image_links(|name| links[name].clone())?;
        let blob = git(&["hash-object", "-w", "--stdin"], Some(text.as_bytes())).await?;
        tree.push_str(&format!("100644 blob {blob}\t{filename}\0"));
        let tree = git(&["mktree", "-z"], Some(tree.as_bytes())).await?;
        let commit = git(
            &["commit-tree", &tree, "-p", "FETCH_HEAD", "-m", "Update"],
            None,
        )
        .await?;
        Ok(GistCommit {
            refspec: format!("{commit}:{branch}"),
            ..repository
        })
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

struct GistOwner {
    id: u64,
    login: String,
}

/// A commit in a private temporary repository, removed when this is dropped.
struct GistCommit<'a> {
    session: &'a GhSession<'a>,
    _folder: tempfile::TempDir,
    path: String,
    remote: String,
    /// GitHub's private address for the gist's owner, never the one in the
    /// user's Git settings.
    author: String,
    refspec: String,
    /// For all of its commands together.
    deadline: tokio::time::Instant,
    connection: Vec<(String, String)>,
}

/// Gives Git the token when GitHub asks who it is. The token itself is only in
/// the environment of Git and of this helper, which starts no other program.
pub(crate) const GIST_LOGIN: &str = r#"!f() { test "$1" != get || printf 'username=x-access-token\npassword=%s\n' "$RIVER_PILOT_GIST_TOKEN"; }; f"#;

/// Lists what the user's own Git would do to reach GitHub.
pub(crate) const CONNECTION_ARGS: [&str; 5] = [
    "config",
    "-z",
    "--get-urlmatch",
    "http",
    "https://gist.github.com/",
];

/// Of what [`CONNECTION_ARGS`] printed, the proxy and which certificates to
/// trust; Git for Windows has the latter in its system settings. None of these
/// runs a program, sends Git elsewhere or turns the certificate check off.
pub(crate) fn connection_settings(listing: &str) -> Vec<(String, String)> {
    const KEPT: [&str; 7] = [
        "http.proxy",
        "http.proxyauthmethod",
        "http.sslbackend",
        "http.sslcainfo",
        "http.sslcapath",
        "http.schannelcheckrevoke",
        "http.schannelusesslcainfo",
    ];
    listing
        .split('\0')
        .filter_map(|setting| setting.split_once('\n'))
        .filter(|(name, _)| KEPT.contains(name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

impl GistCommit<'_> {
    /// Runs Git here with none of the user's or the system's settings but
    /// [`connection_settings`], so no hook, filter, helper or rewritten address
    /// takes part.
    async fn git(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<String> {
        let nowhere = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let protocol = if self.remote.starts_with("https://") {
            "https"
        } else {
            "file"
        };
        let mut envs = vec![
            ("GIT_DIR", self.path.as_str()),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", nowhere),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_ALLOW_PROTOCOL", protocol),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_AUTHOR_NAME", "River Pilot"),
            ("GIT_AUTHOR_EMAIL", self.author.as_str()),
            ("GIT_COMMITTER_NAME", "River Pilot"),
            ("GIT_COMMITTER_EMAIL", self.author.as_str()),
        ];
        // Only the commands that reach GitHub get the token.
        let mut settings = Vec::new();
        if args.contains(&self.remote.as_str()) {
            envs.push(("RIVER_PILOT_GIST_TOKEN", self.session.token.as_str()));
            settings.push(("credential.https://gist.github.com.helper", GIST_LOGIN));
            let connection = self.connection.iter();
            settings.extend(connection.map(|(name, value)| (name.as_str(), value.as_str())));
        }
        let count = settings.len().to_string();
        let slots: Vec<_> = (0..settings.len())
            .map(|n| {
                (
                    format!("GIT_CONFIG_KEY_{n}"),
                    format!("GIT_CONFIG_VALUE_{n}"),
                )
            })
            .collect();
        envs.push(("GIT_CONFIG_COUNT", &count));
        for ((key, slot), (name, value)) in slots.iter().zip(settings) {
            envs.extend([(key.as_str(), name), (slot.as_str(), value)]);
        }
        let op = &self.session.op;
        let left = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        let out = crate::workflow::git_with_stdin(op, left, &self.path, args, &envs, stdin).await;
        // The words of Git, without the command and the folder it ran in.
        let out = out.map_err(|error| {
            let failure = error.downcast_ref::<crate::workflow::CommandFailure>();
            let said = failure.map(|failure| {
                // Git for Windows writes a path with either slash.
                let said = failure.to_string().replace(&self.path, "…");
                let said = said.replace(&self.path.replace('\\', "/"), "…");
                // Git repeats a proxy address it cannot read, password and all.
                let proxy = self
                    .connection
                    .iter()
                    .find(|(name, _)| name == "http.proxy");
                let address = proxy.and_then(|(_, address)| address.rsplit("://").next());
                match address.filter(|address| !address.is_empty()) {
                    Some(address) => said.replace(address, "…"),
                    None => said,
                }
            });
            anyhow::anyhow!(
                "Git could not store the images: {}",
                said.unwrap_or_else(|| "it isn’t installed here, or did not start".to_owned())
            )
        })?;
        Ok(out.trim_end().to_owned())
    }

    async fn push(&self) -> Result<()> {
        self.git(
            &["push", "--quiet", "--", &self.remote, &self.refspec],
            None,
        )
        .await
        .context("Uploading the document's images to GitHub")?;
        Ok(())
    }
}

/// Opt-in GitHub Gist sharing provider using the user's `gh` CLI.
/// Secret Gists are always advertised as `AnyoneWithLink` / `"Anyone with the link"`.
#[derive(Default)]
pub struct GitHubGistShareProvider {
    #[cfg(test)]
    test_gh: Option<TestGhFn>,
    #[cfg(test)]
    test_repositories: Option<TestGistRepositories>,
}

impl GitHubGistShareProvider {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn with_gh_for_test(test_gh: TestGhFn) -> Self {
        Self {
            test_gh: Some(test_gh),
            test_repositories: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_repositories_for_test(mut self, folder: TestGistRepositories) -> Self {
        self.test_repositories = Some(folder);
        self
    }

    fn repository_url(&self, gist_id: &str) -> String {
        #[cfg(test)]
        if let Some(folder) = &self.test_repositories {
            return folder.join(gist_id).to_string_lossy().into_owned();
        }
        format!("https://gist.github.com/{gist_id}.git")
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

    fn max_image_bytes(&self) -> Option<u64> {
        Some(MAX_FILE_BYTES)
    }

    fn history_note(&self) -> Option<&str> {
        Some(
            "Anyone with the link can also open earlier versions, with their images, until you revoke it.",
        )
    }

    fn revoke_note(&self) -> Option<&str> {
        Some(
            "Deletes the gist and every earlier version. GitHub can keep showing an image by its own address for about 5 minutes. Copies people already downloaded aren’t affected.",
        )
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
            let owner = session.user().await?;
            let owner_id = owner.id;
            let marker = format!("pending:{owner_id}");
            ensure!(
                Shares::record_pending_remote_id(core, &req.share_id, &marker)?,
                "Share publish was superseded or revoked before upload started"
            );
            // The document names its pictures by links that hold the gist's id,
            // so with pictures it follows once there is one.
            let title = format!("# {}\n", req.title);
            let content = if req.images.is_empty() { text } else { &title };
            let payload = json!({
                "description": description,
                "public": false,
                "files": { &filename: { "content": content } }
            });
            let raw = session
                .api_json("POST", "/gists", &payload)
                .await
                .context("Creating GitHub Gist")?;
            let created = finish_gist_result(&raw, None, Some(owner_id), req.revision)?;
            if !req.images.is_empty() {
                let id = GistRemoteMeta::parse(&created.remote_id)?.id;
                let uploaded = async {
                    let commit = session.commit(&id, &owner, &filename, &req).await?;
                    commit.push().await
                };
                if let Err(err) = uploaded.await {
                    // Never leave a gist without its document. If this fails too,
                    // the share's own cleanup finds the gist by its tag.
                    if let Err(left) = session.delete_verified(&id, Some(owner_id)).await {
                        tracing::warn!(error = %format!("{left:#}"), "deleting an unfinished gist");
                    }
                    return Err(err);
                }
            }
            Ok(created)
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

            // A push replaces every file. GitHub's API can still answer with the
            // files from before the last push, and would leave a picture behind.
            if !req.images.is_empty() || req.had_images {
                let commit = async {
                    let owner = session.user().await?;
                    ensure!(
                        existing.owner_id.is_none_or(|id| id == owner.id),
                        "This gist belongs to another GitHub account"
                    );
                    session.commit(&existing.id, &owner, &filename, &req).await
                };
                let commit = commit.await.map_err(PreUploadError)?;
                // The push comes last: with the pictures out, nothing else can fail.
                let raw = session
                    .api_json("PATCH", &ep, &json!({ "description": description }))
                    .await
                    .context("Updating GitHub Gist")
                    .map_err(PreUploadError)?;
                let id = Some(existing.id.as_str());
                let updated = finish_gist_result(&raw, id, existing.owner_id, req.revision)
                    .map_err(PreUploadError)?;
                commit.push().await?;
                return Ok(updated);
            }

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
