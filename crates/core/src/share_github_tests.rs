use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    artifact_shares::{
        PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS, ShareAudienceKind, ShareProvider, ShareRevoke,
        ShareState, ShareTargetKind, ShareUpload, UNSUPPORTED_BINARY_SHARE_ERROR,
        enrich_approval_arguments, get_share,
    },
    config::Config,
    model::Workspace,
    session::{Request, handle},
    share_github::{
        GIST_AUDIENCE_LABEL, GIST_PROVIDER_ID, GIST_PROVIDER_LABEL, GitHubGistShareProvider,
        TestGhFn,
    },
    store::Store,
    workflow::CommandFailure,
};

struct NoopEvents;
impl Events for NoopEvents {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

fn make_core(root: &Path) -> Result<Core> {
    let store = Store::open(root)?;
    let install = Install {
        root: root.to_path_buf(),
        resource_dir: root.to_path_buf(),
        system_config_dir: root.to_path_buf(),
        version: "test".to_owned(),
    };
    let state = State::new(install, store, Config::default(), None)?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(NoopEvents),
        Arc::new(NoopPlatform),
    ))
}

fn create_thread(core: &Core, title: &str, cwd: &Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        title,
        Workspace {
            cwd: cwd.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

const TEST_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

async fn wait_paused_until(
    awaited: &str,
    mut pred: impl FnMut() -> bool,
    mut observe: impl FnMut() -> String,
) {
    let deadline = std::time::Instant::now() + TEST_WAIT_TIMEOUT;
    let mut yields = 0usize;
    loop {
        if pred() {
            return;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "timed out after {TEST_WAIT_TIMEOUT:?} waiting for {awaited}; last observed: {}",
                observe()
            );
        }
        tokio::task::yield_now().await;
        yields = yields.saturating_add(1);
        if yields >= 8 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

async fn advance_paused(by: Duration) {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(by).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

fn gh_failure(said: impl Into<String>) -> anyhow::Error {
    let msg = said.into();
    anyhow::Error::new(CommandFailure::failed(msg.clone(), msg))
}

#[derive(Clone, Debug)]
struct FakeGist {
    id: String,
    owner_id: u64,
    description: String,
    public: bool,
    files: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
struct RecordedGhCall {
    args: Vec<String>,
    gh_token: Option<String>,
    body: Option<String>,
}

#[derive(Clone, Debug)]
enum DeleteMode {
    Normal,
    Http404 { gist_still_live: bool },
    TransportErrorWithUrl,
    NonEmptyBody(String),
    Http502With404InStderr,
}

#[derive(Debug)]
struct FakeGhState {
    authed: bool,
    active_account: u64,
    tokens_by_id: HashMap<u64, String>,
    ids_by_token: HashMap<String, u64>,
    logins_by_id: HashMap<u64, String>,
    next_gist_id: String,
    gists: BTreeMap<String, FakeGist>,
    calls: Vec<RecordedGhCall>,
    drop_next_patch_after_commit: bool,
    timeout_next_post: bool,
    inspect_corrupt_next: bool,
    delete_mode: DeleteMode,
    switch_account_after_user: Option<u64>,
    switch_account_after_get_gist: Option<u64>,
    switch_account_after_delete: Option<u64>,
    custom_list_pages: Option<Vec<Vec<Value>>>,
    repeat_page_one: bool,
    commit_orphan_on_post_timeout: Option<String>,
}

const OWNER_ID: u64 = 1001;
const OTHER_ID: u64 = 2002;

impl Default for FakeGhState {
    fn default() -> Self {
        let mut tokens_by_id = HashMap::new();
        let mut ids_by_token = HashMap::new();
        let mut logins_by_id = HashMap::new();
        for (id, login, tok) in [
            (OWNER_ID, "owner-login", "tok_owner_11111111"),
            (OTHER_ID, "other-account", "tok_other_22222222"),
        ] {
            tokens_by_id.insert(id, tok.to_owned());
            ids_by_token.insert(tok.to_owned(), id);
            logins_by_id.insert(id, login.to_owned());
        }
        Self {
            authed: true,
            active_account: OWNER_ID,
            tokens_by_id,
            ids_by_token,
            logins_by_id,
            next_gist_id: "gistabc123".to_owned(),
            gists: BTreeMap::new(),
            calls: Vec::new(),
            drop_next_patch_after_commit: false,
            timeout_next_post: false,
            inspect_corrupt_next: false,
            delete_mode: DeleteMode::Normal,
            switch_account_after_user: None,
            switch_account_after_get_gist: None,
            switch_account_after_delete: None,
            custom_list_pages: None,
            repeat_page_one: false,
            commit_orphan_on_post_timeout: None,
        }
    }
}

/// Pure-Rust in-process fake `gh` wired through `GitHubGistShareProvider`'s
/// narrow test seam: reads streamed stdin (`--input -`), enforces GitHub's
/// HTTP 422 on `PATCH` nulling absent filenames, and emits genuine
/// `CommandFailure` errors so `workflow::command_says` is tested end to end.
#[derive(Debug, Default)]
struct FakeGh {
    state: Mutex<FakeGhState>,
}

impl FakeGh {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn provider(self: &Arc<Self>) -> Arc<GitHubGistShareProvider> {
        Arc::new(GitHubGistShareProvider::with_gh_for_test(self.gh()))
    }

    fn gh(self: &Arc<Self>) -> TestGhFn {
        let fake = self.clone();
        Arc::new(move |args, extra_envs, stdin| {
            let fake = fake.clone();
            let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            let gh_token = extra_envs
                .iter()
                .find(|(k, _)| *k == "GH_TOKEN")
                .map(|(_, v)| (*v).to_owned());
            let body = stdin.map(|b| String::from_utf8_lossy(b).into_owned());
            Box::pin(async move { fake.handle(&args, gh_token.as_deref(), body) })
        })
    }

    fn handle(
        &self,
        args: &[String],
        gh_token: Option<&str>,
        body: Option<String>,
    ) -> Result<String> {
        let mut state = self.state.lock();
        state.calls.push(RecordedGhCall {
            args: args.to_vec(),
            gh_token: gh_token.map(str::to_owned),
            body: body.clone(),
        });

        if args.first().map(String::as_str) == Some("auth")
            && args.get(1).map(String::as_str) == Some("status")
        {
            return if state.authed {
                Ok("Logged in to github.com".into())
            } else {
                Err(gh_failure("You are not logged into any GitHub hosts."))
            };
        }

        if args.first().map(String::as_str) == Some("auth")
            && args.get(1).map(String::as_str) == Some("token")
        {
            if !state.authed {
                return Err(gh_failure("no oauth token found for github.com"));
            }
            return state
                .tokens_by_id
                .get(&state.active_account)
                .cloned()
                .ok_or_else(|| anyhow!("no token for active account"));
        }

        if args.first().map(String::as_str) != Some("api") {
            return Err(anyhow!("unexpected gh command: {args:?}"));
        }
        let method_idx = args
            .iter()
            .position(|a| a == "-X" || a == "--method")
            .ok_or_else(|| anyhow!("missing -X in gh api args: {args:?}"))?;
        let method = args[method_idx + 1].as_str();
        let endpoint = args[method_idx + 2].as_str();
        let jq_expr = args
            .iter()
            .position(|a| a == "--jq" || a == "-q")
            .and_then(|i| args.get(i + 1))
            .map(String::as_str);

        let caller_id = match gh_token {
            Some(tok) => *state
                .ids_by_token
                .get(tok)
                .ok_or_else(|| anyhow!("unknown GH_TOKEN in fake gh"))?,
            None => state.active_account,
        };
        let caller_login = state
            .logins_by_id
            .get(&caller_id)
            .cloned()
            .unwrap_or_else(|| format!("user-{caller_id}"));

        if method == "GET" && endpoint == "/user" {
            if let Some(next_acct) = state.switch_account_after_user.take() {
                state.active_account = next_acct;
            }
            return Ok(json!({ "id": caller_id, "login": caller_login }).to_string());
        }

        if method == "POST" && endpoint == "/gists" {
            assert!(
                args.windows(2).any(|w| w == ["--input", "-"]),
                "POST /gists must stream payload via --input - (no temp file): {args:?}"
            );
            if state.timeout_next_post {
                state.timeout_next_post = false;
                if let Some(orphan_id) = state.commit_orphan_on_post_timeout.take() {
                    let parsed: Value = serde_json::from_str(body.as_deref().unwrap_or("{}"))?;
                    state.gists.insert(
                        orphan_id.clone(),
                        FakeGist {
                            id: orphan_id,
                            owner_id: caller_id,
                            description: parsed["description"].as_str().unwrap_or("").to_owned(),
                            public: false,
                            files: BTreeMap::from([("late.md".into(), "body".into())]),
                        },
                    );
                }
                return Err(anyhow::Error::new(CommandFailure::timeout())
                    .context("gh api -X POST /gists timed out"));
            }
            let parsed: Value = serde_json::from_str(body.as_deref().unwrap_or("{}"))?;
            let id = state.next_gist_id.clone();
            let mut files = BTreeMap::new();
            if let Some(map) = parsed["files"].as_object() {
                for (name, val) in map {
                    if let Some(content) = val["content"].as_str() {
                        files.insert(name.clone(), content.to_owned());
                    }
                }
            }
            state.gists.insert(
                id.clone(),
                FakeGist {
                    id: id.clone(),
                    owner_id: caller_id,
                    description: parsed["description"].as_str().unwrap_or("").to_owned(),
                    public: parsed["public"].as_bool().unwrap_or(false),
                    files,
                },
            );
            return Ok(json!({
                "id": id,
                "html_url": format!("https://gist.github.com/{caller_login}/{id}"),
                "owner": { "id": caller_id, "login": caller_login },
            })
            .to_string());
        }

        if method == "GET" && endpoint.starts_with("/gists?") {
            let query = endpoint.split_once('?').map_or("", |(_, q)| q);
            let page: usize = query
                .split('&')
                .find_map(|p| p.strip_prefix("page="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(1);
            if let Some(ref custom_pages) = state.custom_list_pages {
                let idx = if state.repeat_page_one {
                    0
                } else {
                    page.saturating_sub(1)
                };
                let entries = custom_pages.get(idx).cloned().unwrap_or_default();
                return Ok(serde_json::to_string(&entries)?);
            }
            let all_entries: Vec<Value> = state
                .gists
                .values()
                .filter(|g| g.owner_id == caller_id)
                .map(|g| {
                    let owner_login = state
                        .logins_by_id
                        .get(&g.owner_id)
                        .cloned()
                        .unwrap_or_else(|| format!("user-{}", g.owner_id));
                    json!({
                        "id": g.id,
                        "description": g.description,
                        "owner": { "id": g.owner_id, "login": owner_login },
                    })
                })
                .collect();
            let start = page.saturating_sub(1) * 100;
            let slice = if start < all_entries.len() {
                &all_entries[start..(start + 100).min(all_entries.len())]
            } else {
                &[]
            };
            return Ok(serde_json::to_string(slice)?);
        }

        if let Some(gist_id) = endpoint.strip_prefix("/gists/") {
            match method {
                "GET" => {
                    if let Some(next_acct) = state.switch_account_after_get_gist.take() {
                        state.active_account = next_acct;
                    }
                    if state.inspect_corrupt_next {
                        state.inspect_corrupt_next = false;
                        return Ok("not-valid-json{{{".into());
                    }
                    if let DeleteMode::Http404 { gist_still_live } = &state.delete_mode {
                        return if *gist_still_live {
                            Ok(json!({
                                "id": gist_id,
                                "html_url": format!("https://gist.github.com/{caller_login}/{gist_id}"),
                            })
                            .to_string())
                        } else {
                            Err(gh_failure("gh: Not Found (HTTP 404)"))
                        };
                    }
                    let Some(gist) = state.gists.get(gist_id) else {
                        return Err(gh_failure("gh: Not Found (HTTP 404)"));
                    };
                    if jq_expr == Some(".files|keys") {
                        let keys: Vec<&String> = gist.files.keys().collect();
                        return Ok(serde_json::to_string(&keys)?);
                    }
                    let owner_login = state
                        .logins_by_id
                        .get(&gist.owner_id)
                        .cloned()
                        .unwrap_or_else(|| format!("user-{}", gist.owner_id));
                    let files_obj: serde_json::Map<String, Value> = gist
                        .files
                        .iter()
                        .map(|(k, v)| (k.clone(), json!({ "filename": k, "content": v })))
                        .collect();
                    return Ok(json!({
                        "id": gist.id,
                        "html_url": format!("https://gist.github.com/{owner_login}/{}", gist.id),
                        "owner": { "id": gist.owner_id, "login": owner_login },
                        "files": files_obj,
                    })
                    .to_string());
                }
                "PATCH" => {
                    assert!(
                        args.windows(2).any(|w| w == ["--input", "-"]),
                        "PATCH /gists/{{id}} must stream payload via --input - (no temp file): {args:?}"
                    );
                    let parsed: Value = serde_json::from_str(body.as_deref().unwrap_or("{}"))?;
                    let owner_id = {
                        let Some(gist) = state.gists.get_mut(gist_id) else {
                            return Err(gh_failure("gh: Not Found (HTTP 404)"));
                        };
                        if let Some(patch_files) = parsed["files"].as_object() {
                            // Mirror GitHub: nulling an absent filename returns HTTP 422.
                            for (fname, val) in patch_files {
                                if val.is_null() && !gist.files.contains_key(fname) {
                                    return Err(gh_failure(format!(
                                        "gh: Validation Failed for absent file {fname} (HTTP 422)"
                                    )));
                                }
                            }
                            for (fname, val) in patch_files {
                                if val.is_null() {
                                    gist.files.remove(fname);
                                } else if let Some(content) = val["content"].as_str() {
                                    gist.files.insert(fname.clone(), content.to_owned());
                                }
                            }
                        }
                        if let Some(desc) = parsed["description"].as_str() {
                            gist.description = desc.to_owned();
                        }
                        gist.owner_id
                    };
                    let owner_login = state
                        .logins_by_id
                        .get(&owner_id)
                        .cloned()
                        .unwrap_or_else(|| format!("user-{owner_id}"));
                    let resp = json!({
                        "id": gist_id,
                        "html_url": format!("https://gist.github.com/{owner_login}/{gist_id}"),
                        "owner": { "id": owner_id, "login": owner_login },
                    })
                    .to_string();
                    if state.drop_next_patch_after_commit {
                        state.drop_next_patch_after_commit = false;
                        return Err(gh_failure("gh: timeout after remote commit"));
                    }
                    return Ok(resp);
                }
                "DELETE" => {
                    if let Some(next_acct) = state.switch_account_after_delete.take() {
                        state.active_account = next_acct;
                    }
                    match &state.delete_mode {
                        DeleteMode::Normal => {
                            if state.gists.remove(gist_id).is_none()
                                && state.custom_list_pages.is_none()
                            {
                                return Err(gh_failure("gh: Not Found (HTTP 404)"));
                            }
                            return Ok(String::new());
                        }
                        DeleteMode::Http404 { .. } => {
                            return Err(gh_failure("gh: Not Found (HTTP 404)"));
                        }
                        DeleteMode::TransportErrorWithUrl => {
                            return Err(gh_failure(format!(
                                "Delete \"https://api.github.com/gists/{gist_id}\": x509: certificate signed by unknown authority"
                            )));
                        }
                        DeleteMode::NonEmptyBody(body) => {
                            return Ok(body.clone());
                        }
                        DeleteMode::Http502With404InStderr => {
                            return Err(gh_failure("gh: Bad Gateway upstream 404 (HTTP 502)"));
                        }
                    }
                }
                _ => {}
            }
        }

        Err(anyhow!("unexpected gh api request: {method} {endpoint}"))
    }
}

// ---------------------------------------------------------------------------
// 1. Audience honesty (popover + agent approval), unsupported audience refusal
//    without revoking existing share, binary refusal, and private hard block.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn github_gist_audience_honesty_approval_payload_binary_refusal_and_private_hard_block()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake = FakeGh::new();
    fake.state.lock().authed = false;

    let core = make_core(root.path())?;
    let gist_provider = fake.provider();
    core.state
        .shares
        .set_test_providers(vec![gist_provider.clone()]);

    assert_eq!(gist_provider.id(), GIST_PROVIDER_ID);
    assert_eq!(gist_provider.label(), GIST_PROVIDER_LABEL);
    assert_eq!(
        gist_provider.default_audience_kind(),
        ShareAudienceKind::AnyoneWithLink
    );
    assert!(gist_provider.supports_audience(ShareAudienceKind::AnyoneWithLink));
    assert!(!gist_provider.supports_audience(ShareAudienceKind::Org));
    assert_eq!(
        gist_provider.audience_label(ShareAudienceKind::AnyoneWithLink, &[]),
        GIST_AUDIENCE_LABEL
    );
    assert!(!gist_provider.capabilities().auth_gated);

    let provs_unauth = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    let p0 = &provs_unauth["providers"][0];
    assert_eq!(p0["id"], GIST_PROVIDER_ID);
    assert_eq!(p0["label"], GIST_PROVIDER_LABEL);
    assert_eq!(p0["audienceKind"], "anyone_with_link");
    assert_eq!(p0["audienceLabel"], "Anyone with the link");
    assert!(
        !p0["audienceLabel"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("private")
    );
    assert_eq!(p0["status"]["kind"], "unconfigured");

    fake.state.lock().authed = true;
    let provs_ready = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(provs_ready["providers"][0]["status"]["kind"], "ready");

    let tid = create_thread(&core, "Gist Audience Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Architecture Summary",
            "summary": "Overview",
            "text": "# Architecture v1\n\nClean design.",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    let enriched = enrich_approval_arguments(
        &core,
        &tid,
        json!({
            "op": "publish",
            "provider": GIST_PROVIDER_ID,
            "target_kind": "brief",
            "target_ref": brief_id,
        }),
    )
    .await;
    assert_eq!(enriched["provider"], GIST_PROVIDER_ID);
    assert_eq!(enriched["providerLabel"], GIST_PROVIDER_LABEL);
    assert_eq!(enriched["audienceKind"], "anyone_with_link");
    assert_eq!(enriched["audienceLabel"], "Anyone with the link");
    assert!(
        !enriched["audienceLabel"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("private")
    );

    // Publish a live Gist share, then attempt an unsupported audience (`org`) on
    // the existing share: MUST fail BEFORE upload/mutation, leave the live share
    // Active (NEVER revoked!), and mark `unsupportedAudience: true` in approval
    // enrichment instead of claiming a bogus audience change.
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await?;
    let existing_share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let bad_enriched = enrich_approval_arguments(
        &core,
        &tid,
        json!({
            "op": "publish",
            "provider": GIST_PROVIDER_ID,
            "target_kind": "brief",
            "target_ref": brief_id,
            "audience_kind": "org",
        }),
    )
    .await;
    assert_eq!(bad_enriched["unsupportedAudience"], true);
    assert!(
        !bad_enriched["existingShareNote"]
            .as_str()
            .unwrap_or("")
            .contains("changes audience from Anyone with the link to Anyone with the link")
    );

    fake.state.lock().calls.clear();
    let bad_aud_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
                "audienceKind": "org",
            })),
        },
    )
    .await
    .expect_err("unsupported audience on existing Gist share must fail before upload");
    assert!(format!("{bad_aud_err:#}").contains("does not support audience org"));
    assert_eq!(
        get_share(&core.state.store.lock(), &existing_share_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "unsupported audience request must NEVER revoke the existing active Gist share"
    );
    assert!(
        fake.state.lock().calls.is_empty(),
        "unsupported audience refusal must issue ZERO gh calls"
    );

    // Binary/image/zip and private-thread shares must refuse with ZERO gh calls.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.active_turn = true;
        store.save_thread(&row)?;
    }
    fs_err::write(ws.path().join("raw.bin"), [0x00, 0x01, 0xFF, 0xFE])?;
    fs_err::write(
        ws.path().join("diagram.png"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00],
    )?;
    fs_err::write(
        ws.path().join("archive.zip"),
        [b'P', b'K', 0x03, 0x04, 0x14, 0x00],
    )?;
    for filename in ["raw.bin", "diagram.png", "archive.zip"] {
        let err = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": GIST_PROVIDER_ID,
                    "targetKind": "file",
                    "targetRef": filename,
                })),
            },
        )
        .await
        .expect_err("binary/image/zip share_create must fail in text-only v1");
        assert!(format!("{err:#}").contains(UNSUPPORTED_BINARY_SHARE_ERROR));
    }
    let direct_bin_err = gist_provider
        .publish(
            &core,
            ShareUpload {
                share_id: "bin-direct".into(),
                remote_id: None,
                source_key: "deadbeef".into(),
                target_kind: ShareTargetKind::File,
                title: "Binary".into(),
                filename: "image.bin".into(),
                content_type: "application/octet-stream".into(),
                bytes: vec![0x89, b'P', b'N', b'G', 0xFF, 0xFE],
                sha256: "abc".into(),
                audience_kind: ShareAudienceKind::AnyoneWithLink,
                audience_emails: vec![],
                live_sync: false,
                revision: 1,
                upload_started_at_ms: 1,
                workspace_path: None,
                images: vec![],
                image_slots: vec![],
                had_images: false,
            },
        )
        .await
        .expect_err("Gist provider must refuse non-UTF-8 bytes directly");
    assert!(format!("{direct_bin_err:#}").contains("UTF-8"));

    fs_err::write(ws.path().join("secret.md"), "# Confidential\n")?;
    let priv_tid = create_thread(&core, "Private Thread", ws.path())?;
    let priv_brief = core.state.store.lock().create_brief(
        &priv_tid,
        json!({
            "title": "Private Brief",
            "summary": "Secret",
            "text": "Top secret content",
        }),
    )?;
    let priv_brief_id = priv_brief["id"].as_str().unwrap().to_owned();
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        let mut row = store.thread(&priv_tid)?;
        row.active_turn = true;
        store.save_thread(&row)?;
    }
    for (target_kind, target_ref) in [("file", "secret.md"), ("brief", priv_brief_id.as_str())] {
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: priv_tid.clone(),
                    operation: "share_create".into(),
                    input: Some(json!({
                        "provider": GIST_PROVIDER_ID,
                        "targetKind": target_kind,
                        "targetRef": target_ref,
                    })),
                },
            )
            .await
            .is_err()
        );
        assert!(
            crate::workflow::execute_in_turn(
                &core,
                &priv_tid,
                crate::tools::SHARE_ARTIFACT,
                json!({
                    "op": "publish",
                    "provider": GIST_PROVIDER_ID,
                    "target_kind": target_kind,
                    "target_ref": target_ref,
                }),
                None,
            )
            .await
            .is_err()
        );
    }
    assert!(
        fake.state.lock().calls.is_empty(),
        "binary or private-thread refusals must issue ZERO gh calls"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Unacknowledged rename reconciliation via `--jq '.files|keys'` without 422,
//    streamed stdin (zero payload files on disk), grace fencing without
//    extending deadline, and pre-PATCH failure NOT arming grace.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn github_gist_reconciles_unacknowledged_rename_without_422_and_fences_during_grace()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake = FakeGh::new();
    fake.state.lock().next_gist_id = "gistren123".to_owned();

    let core = make_core(root.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    core.state.shares.set_test_providers(vec![fake.provider()]);

    let tid = create_thread(&core, "Gist Rename Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "a",
            "summary": "Initial",
            "text": "# Content A\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    // 1. Publish initial brief (`a.md`); verify ZERO payload temp files written to root.
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let v1_sha = created["share"]["sha256"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["audienceLabel"], "Anyone with the link");
    {
        let st = fake.state.lock();
        let gist = st.gists.get("gistren123").expect("created gist");
        assert!(!gist.public, "secret gist must have public=false");
        assert_eq!(gist.files.keys().cloned().collect::<Vec<_>>(), vec!["a.md"]);
    }
    for entry in fs_err::read_dir(root.path())? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with("rp-gist-"),
            "must not leave payload files on disk: {name}"
        );
    }

    // 2. Rename brief to "b" (`b.md`) and drop PATCH reply AFTER remote commit.
    core.state.store.lock().update_brief(
        &tid,
        json!({
            "id": brief_id,
            "revision": 1,
            "title": "b",
            "summary": "Renamed B",
            "text": "# Content B\n",
        }),
    )?;
    fake.state.lock().drop_next_patch_after_commit = true;
    let drop_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
                "title": "b",
            })),
        },
    )
    .await
    .expect_err("dropped PATCH reply must surface an uncertain upload error");
    assert!(format!("{drop_err:#}").contains("timeout after remote commit"));
    assert_eq!(
        fake.state.lock().gists["gistren123"]
            .files
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["b.md"]
    );

    // 3. Prove our fake strictly rejects a raw PATCH nulling absent `a.md` with HTTP 422.
    let raw_422_err = fake
        .handle(
            &[
                "api".into(),
                "-X".into(),
                "PATCH".into(),
                "/gists/gistren123".into(),
                "--input".into(),
                "-".into(),
            ],
            Some("tok_owner_11111111"),
            Some(
                json!({
                    "description": "raw test",
                    "files": {
                        "a.md": null,
                        "b.md": null,
                        "c.md": { "content": "# Content C\n" },
                    }
                })
                .to_string(),
            ),
        )
        .expect_err("fake gh must reject nulling absent a.md with 422");
    assert!(format!("{raw_422_err:#}").contains("HTTP 422"));

    // 4. Rename to "c" (`c.md`) and attempt update at +30s (inside 120s grace):
    //    MUST be fenced with ZERO gh auth token / gh api calls and NOT extend grace!
    core.state.store.lock().update_brief(
        &tid,
        json!({
            "id": brief_id,
            "revision": 2,
            "title": "c",
            "summary": "Renamed C",
            "text": "# Content C\n",
        }),
    )?;
    advance_paused(Duration::from_secs(30)).await;
    let calls_before_fence = fake.state.lock().calls.len();
    let fenced_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
                "title": "c",
            })),
        },
    )
    .await
    .expect_err("update during active uncertain-upload grace must be fenced");
    assert!(format!("{fenced_err:#}").contains("may still be completing remotely"));
    assert!(
        fake.state.lock().calls[calls_before_fence..]
            .iter()
            .all(|c| !c.args.iter().any(|a| a == "api" || a == "token")),
        "fenced Gist update must make ZERO gh auth token or gh api calls"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .sha256,
        v1_sha
    );

    // 5. Advance +91s (total 121s > original 120s grace): corrupted GET inspection
    //    fails BEFORE PATCH -> must NOT send PATCH and must NOT arm a new 120s
    //    grace window, so the very next update succeeds IMMEDIATELY without
    //    advancing virtual time!
    advance_paused(Duration::from_secs(91)).await;
    fake.state.lock().inspect_corrupt_next = true;
    let calls_before_corrupt = fake.state.lock().calls.len();
    let corrupt_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
                "title": "c",
            })),
        },
    )
    .await
    .expect_err("unparseable live filename list must fail update instead of sending PATCH");
    assert!(format!("{corrupt_err:#}").contains("Parsing live GitHub Gist filenames"));
    assert!(
        fake.state.lock().calls[calls_before_corrupt..]
            .iter()
            .all(|c| !c.args.iter().any(|a| a == "PATCH"))
    );
    assert!(
        core.state
            .shares
            .uncertain_upload_grace_remaining(&share_id)
            .is_none(),
        "pre-PATCH inspection failure must NOT arm a new 120s grace window"
    );

    // Immediate retry (NO time advance!) succeeds cleanly.
    let calls_before_success = fake.state.lock().calls.len();
    let updated = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
                "title": "c",
            })),
        },
    )
    .await?;
    assert_ne!(updated["share"]["sha256"], v1_sha);

    let new_calls = fake.state.lock().calls[calls_before_success..].to_vec();
    let get_call = new_calls
        .iter()
        .find(|c| {
            c.args.iter().any(|a| a == "GET") && c.args.iter().any(|a| a == "/gists/gistren123")
        })
        .expect("update must inspect GET /gists/{id}");
    assert!(
        get_call
            .args
            .windows(2)
            .any(|w| w == ["--jq", ".files|keys"]),
        "GET /gists/{{id}} must pass --jq '.files|keys': {:?}",
        get_call.args
    );
    let patch_call = new_calls
        .iter()
        .find(|c| c.args.iter().any(|a| a == "PATCH"))
        .expect("update must issue PATCH /gists/{id}");
    let patch_body: Value = serde_json::from_str(patch_call.body.as_deref().unwrap())?;
    assert!(patch_body["files"]["b.md"].is_null());
    assert!(
        patch_body["files"].get("a.md").is_none(),
        "PATCH must NOT send null for absent filename a.md: {patch_body}"
    );
    assert_eq!(patch_body["files"]["c.md"]["content"], "# Content C\n");
    assert_eq!(
        fake.state.lock().gists["gistren123"]
            .files
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["c.md"]
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Real HTTP 404 vs transport error containing "404" in Gist ID
//    (`deadbeef404cafe`), wrong-account 404 refusal, and non-empty DELETE body.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn github_gist_http_404_vs_transport_error_containing_404_and_delete_validation() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake = FakeGh::new();
    fake.state.lock().next_gist_id = "deadbeef404cafe".to_owned();

    let core = make_core(root.path())?;
    let gist_provider = fake.provider();
    core.state
        .shares
        .set_test_providers(vec![gist_provider.clone()]);

    let tid = create_thread(&core, "Gist 404 Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Status Validation",
            "summary": "Verify DELETE status checks",
            "text": "# Status Validation\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let saved_row = get_share(&core.state.reader.lock(), &share_id)?.expect("saved share");
    let revoke_req = ShareRevoke {
        share_id: share_id.clone(),
        remote_id: saved_row.remote_id.clone(),
        source_key: saved_row.source_key.clone(),
        revoked_at_ms: 1,
        workspace_path: None,
    };

    fake.state.lock().delete_mode = DeleteMode::TransportErrorWithUrl;
    let transport_err = gist_provider
        .revoke(&core, revoke_req.clone())
        .await
        .expect_err("transport error with '404' in gist URL must NOT be treated as HTTP 404");
    assert!(format!("{transport_err:#}").contains("x509"));

    let pending_resp = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(pending_resp["share"]["state"], "pending_revoke");
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::PendingRevoke
    );

    fake.state.lock().delete_mode = DeleteMode::NonEmptyBody(r#"{"revoked": false}"#.into());
    let body_err = gist_provider
        .revoke(&core, revoke_req.clone())
        .await
        .expect_err("DELETE returning {\"revoked\": false} must NOT be accepted");
    assert!(format!("{body_err:#}").contains("Unexpected response body"));

    fake.state.lock().delete_mode = DeleteMode::Http502With404InStderr;
    let err_502 = gist_provider
        .revoke(&core, revoke_req.clone())
        .await
        .expect_err("HTTP 502 mentioning 404 must NOT be treated as HTTP 404");
    assert!(format!("{err_502:#}").contains("502"));

    {
        let mut st = fake.state.lock();
        st.delete_mode = DeleteMode::Http404 {
            gist_still_live: false,
        };
        st.active_account = OTHER_ID;
    }
    let wrong_acct_err = gist_provider
        .revoke(&core, revoke_req.clone())
        .await
        .expect_err("DELETE 404 under wrong gh account must be refused");
    assert!(format!("{wrong_acct_err:#}").contains(&OTHER_ID.to_string()));

    {
        let mut st = fake.state.lock();
        st.active_account = OWNER_ID;
        st.delete_mode = DeleteMode::Http404 {
            gist_still_live: true,
        };
    }
    let live_err = gist_provider
        .revoke(&core, revoke_req.clone())
        .await
        .expect_err("DELETE 404 while GET returns 200 must be refused");
    assert!(format!("{live_err:#}").contains("still exists"));

    fake.state.lock().delete_mode = DeleteMode::Http404 {
        gist_still_live: false,
    };
    gist_provider.revoke(&core, revoke_req.clone()).await?;

    fake.state.lock().delete_mode = DeleteMode::Normal;
    let revoked_resp = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(revoked_resp["share"]["state"], "revoked");
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. Mid-operation `gh auth switch`: ONE `gh auth token` snapshot pinned via
//    `GH_TOKEN` across EVERY call of `publish`, `update`, and `revoke`.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn github_gist_pins_single_token_snapshot_across_mid_operation_account_switch() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake = FakeGh::new();

    let core = make_core(root.path())?;
    let gist_provider = fake.provider();
    core.state
        .shares
        .set_test_providers(vec![gist_provider.clone()]);

    let tid = create_thread(&core, "Token Pinning Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Pinned Token Brief",
            "summary": "v1",
            "text": "# Version 1\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    // 1. `publish` with switch right after `/user`.
    {
        let mut st = fake.state.lock();
        st.calls.clear();
        st.active_account = OWNER_ID;
        st.switch_account_after_user = Some(OTHER_ID);
    }
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    {
        let st = fake.state.lock();
        assert_eq!(st.active_account, OTHER_ID);
        assert_eq!(st.gists["gistabc123"].owner_id, OWNER_ID);
        assert_eq!(
            st.calls
                .iter()
                .filter(|c| c.args.starts_with(&["auth".into(), "token".into()]))
                .count(),
            1
        );
        let api_calls: Vec<&RecordedGhCall> = st
            .calls
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("api"))
            .collect();
        assert_eq!(api_calls.len(), 2);
        for call in api_calls {
            assert_eq!(call.gh_token.as_deref(), Some("tok_owner_11111111"));
            assert!(!call.args.iter().any(|a| a.contains("tok_owner_11111111")));
        }
    }

    // 2. `update` with switch right after `GET /gists/{id} --jq .files|keys`.
    core.state.store.lock().update_brief(
        &tid,
        json!({
            "id": brief_id,
            "revision": 1,
            "text": "# Version 2\n",
        }),
    )?;
    {
        let mut st = fake.state.lock();
        st.calls.clear();
        st.active_account = OWNER_ID;
        st.switch_account_after_get_gist = Some(OTHER_ID);
    }
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_update".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    {
        let st = fake.state.lock();
        assert_eq!(st.active_account, OTHER_ID);
        assert_eq!(
            st.calls
                .iter()
                .filter(|c| c.args.starts_with(&["auth".into(), "token".into()]))
                .count(),
            1
        );
        let api_calls: Vec<&RecordedGhCall> = st
            .calls
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("api"))
            .collect();
        assert_eq!(api_calls.len(), 2);
        for call in api_calls {
            assert_eq!(call.gh_token.as_deref(), Some("tok_owner_11111111"));
            assert!(!call.args.iter().any(|a| a.contains("tok_owner_11111111")));
        }
    }

    // 3. `revoke` (verified-404 path) with switch right after DELETE 404.
    let saved_row = get_share(&core.state.reader.lock(), &share_id)?.unwrap();
    {
        let mut st = fake.state.lock();
        st.calls.clear();
        st.active_account = OWNER_ID;
        st.delete_mode = DeleteMode::Http404 {
            gist_still_live: false,
        };
        st.switch_account_after_delete = Some(OTHER_ID);
    }
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: share_id.clone(),
                remote_id: saved_row.remote_id.clone(),
                source_key: saved_row.source_key.clone(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    {
        let st = fake.state.lock();
        assert_eq!(st.active_account, OTHER_ID);
        assert_eq!(
            st.calls
                .iter()
                .filter(|c| c.args.starts_with(&["auth".into(), "token".into()]))
                .count(),
            1
        );
        let api_calls: Vec<&RecordedGhCall> = st
            .calls
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("api"))
            .collect();
        assert_eq!(api_calls.len(), 3);
        for call in api_calls {
            assert_eq!(call.gh_token.as_deref(), Some("tok_owner_11111111"));
        }
    }

    // 4. `revoke` (`pending:<owner_id>` crash-recovery path) with switch right after `/user`.
    let orphan_share_id = "abcdef12-3456-7890-abcd-ef1234567890";
    {
        let mut st = fake.state.lock();
        st.calls.clear();
        st.active_account = OWNER_ID;
        st.delete_mode = DeleteMode::Normal;
        st.switch_account_after_user = Some(OTHER_ID);
        st.gists.insert(
            "orphanpin1".to_owned(),
            FakeGist {
                id: "orphanpin1".to_owned(),
                owner_id: OWNER_ID,
                description: "Pending Brief [rp-share:abcdef1234567890]".to_owned(),
                public: false,
                files: BTreeMap::from([("brief.md".to_owned(), "content".to_owned())]),
            },
        );
    }
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: orphan_share_id.into(),
                remote_id: Some(format!("pending:{OWNER_ID}")),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    {
        let st = fake.state.lock();
        assert_eq!(st.active_account, OTHER_ID);
        assert!(!st.gists.contains_key("orphanpin1"));
        assert_eq!(
            st.calls
                .iter()
                .filter(|c| c.args.starts_with(&["auth".into(), "token".into()]))
                .count(),
            1
        );
        let api_calls: Vec<&RecordedGhCall> = st
            .calls
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("api"))
            .collect();
        assert_eq!(api_calls.len(), 3);
        for call in api_calls {
            assert_eq!(call.gh_token.as_deref(), Some("tok_owner_11111111"));
        }
    }

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Crash-recovery pagination (>500 gists, repeated recovery passes with
//    discovered-ID persistence, collect-before-delete, loop guard, `since`
//    bound) + uncertain timeout waiting full monotonic grace window.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn github_gist_crash_recovery_pagination_and_uncertain_timeout_grace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("late-gist.md"), "# Late Gist Commit\n")?;

    let fake = FakeGh::new();
    let core = make_core(root.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    let gist_provider = fake.provider();
    core.state
        .shares
        .set_test_providers(vec![gist_provider.clone()]);

    // (a) `remote_id == None` returns Ok(()) with ZERO gh calls.
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: "never-started-gist".into(),
                remote_id: None,
                source_key: "any".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    assert!(fake.state.lock().calls.is_empty());

    // (b) `pending:<owner>` wrong-account refusal, collect-before-delete across
    //     pages, and repeated-page loop fail-closed guard.
    let orphan_share_id = "11223344-5566-7788-99aa-bbccddeeff00";
    let mut page1: Vec<Value> = (0..98)
        .map(|i| {
            json!({
                "id": format!("unrelated{i}"),
                "description": format!("Other gist {i}"),
                "owner": { "id": OWNER_ID, "login": "owner-login" },
            })
        })
        .collect();
    page1.push(json!({
        "id": "dup_page1",
        "description": "Unfinished Brief [rp-share:1122334455667788]",
        "owner": { "id": OWNER_ID, "login": "owner-login" },
    }));
    page1.push(json!({
        "id": "newerlive777",
        "description": "Re-shared Brief [rp-share:ffeeddccbbaa9988]",
        "owner": { "id": OWNER_ID, "login": "owner-login" },
    }));
    let page2 = vec![json!({
        "id": "orphan999",
        "description": "Unfinished Brief [rp-share:1122334455667788]",
        "owner": { "id": OWNER_ID, "login": "owner-login" },
    })];

    fake.state.lock().active_account = OTHER_ID;
    let wrong_err = gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: orphan_share_id.into(),
                remote_id: Some(format!("pending:{OWNER_ID}")),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await
        .expect_err("crash-recovery revoke under switched account must fail closed");
    assert!(format!("{wrong_err:#}").contains(&OTHER_ID.to_string()));
    fake.state.lock().active_account = OWNER_ID;

    // Repeated identical page 1 from a broken API must fail closed instead of looping.
    {
        let mut st = fake.state.lock();
        st.custom_list_pages = Some(vec![page1.clone()]);
        st.repeat_page_one = true;
    }
    let loop_err = gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: orphan_share_id.into(),
                remote_id: Some(format!("pending:{OWNER_ID}")),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await
        .expect_err("repeated listing page without new IDs must fail closed");
    assert!(format!("{loop_err:#}").contains("repeated entries"));

    // Collect across ALL pages BEFORE deleting (page 2 GET happens BEFORE any DELETE),
    // deleting both `dup_page1` and `orphan999` while leaving `newerlive777` untouched.
    {
        let mut st = fake.state.lock();
        st.repeat_page_one = false;
        st.calls.clear();
        st.custom_list_pages = Some(vec![page1, page2]);
    }
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: orphan_share_id.into(),
                remote_id: Some(format!("pending:{OWNER_ID}")),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    {
        let st = fake.state.lock();
        let page2_idx = st
            .calls
            .iter()
            .position(|c| c.args.iter().any(|a| a == "/gists?per_page=100&page=2"))
            .expect("must fetch page 2");
        let first_delete_idx = st
            .calls
            .iter()
            .position(|c| c.args.iter().any(|a| a == "DELETE"))
            .expect("must delete matching orphans");
        assert!(
            page2_idx < first_delete_idx,
            "must finish paginating and collecting all matches BEFORE deleting any gist"
        );
        assert!(
            st.calls
                .iter()
                .any(|c| c.args.iter().any(|a| a == "/gists/dup_page1"))
        );
        assert!(
            st.calls
                .iter()
                .any(|c| c.args.iter().any(|a| a == "/gists/orphan999"))
        );
        assert!(
            !st.calls
                .iter()
                .any(|c| c.args.iter().any(|a| a == "/gists/newerlive777"))
        );
    }

    // (c) Repeated crash-recovery passes on an account with 550 unrelated gists:
    //     - Timed-out POST commits `orphan_550` remotely before pass 1.
    //     - Pass 1 (pre-grace) sends `since=...`, scans all 6 pages, discovers
    //       `orphan_550`, persists concrete `GistRemoteMeta` on the `pending_revoke`
    //       row BEFORE deleting it, and stays `PendingRevoke` during 120s grace.
    //     - Pass 2 (post-grace) uses the persisted concrete ID directly (`DELETE` +
    //       verified 404 -> ZERO `/gists?per_page=100` scan!) and confirms `Revoked`
    //       even with 550 unrelated gists remaining!
    {
        let mut st = fake.state.lock();
        st.custom_list_pages = None;
        st.gists.clear();
        st.calls.clear();
        for i in 0..550 {
            let id = format!("other{i:04}");
            st.gists.insert(
                id.clone(),
                FakeGist {
                    id,
                    owner_id: OWNER_ID,
                    description: format!("Unrelated gist {i}"),
                    public: false,
                    files: BTreeMap::from([("f.txt".into(), "x".into())]),
                },
            );
        }
        st.timeout_next_post = true;
        st.commit_orphan_on_post_timeout = Some("zz_orphan_550".to_owned());
    }
    let tid = create_thread(&core, "Large Account Thread", ws.path())?;
    let err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "file",
                "targetRef": "late-gist.md",
            })),
        },
    )
    .await
    .expect_err("timed-out Gist POST must return error");
    assert!(format!("{err:#}").contains("Creating GitHub Gist"));

    let share_id: String = core.state.store.lock().conn.query_row(
        "SELECT id FROM artifact_shares WHERE provider = 'github-gist' LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    // Wait for pass 1 (pre-grace) to scan all 6 pages, persist `zz_orphan_550`, and delete it!
    wait_paused_until(
        "pass 1 to scan past 500 gists, persist discovered ID, and delete orphan",
        || {
            !fake.state.lock().gists.contains_key("zz_orphan_550")
                && get_share(&core.state.store.lock(), &share_id)
                    .ok()
                    .flatten()
                    .and_then(|r| r.remote_id)
                    .is_some_and(|rid| rid.contains("zz_orphan_550"))
        },
        || {
            let (orphan_present, calls) = {
                let st = fake.state.lock();
                (st.gists.contains_key("zz_orphan_550"), st.calls.len())
            };
            let share = get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten();
            format!("orphan_present={orphan_present}, share={share:?}, calls={calls}")
        },
    )
    .await;
    {
        let st = fake.state.lock();
        assert!(
            st.calls
                .iter()
                .all(|c| !c.args.iter().any(|a| a.contains("since="))),
            "crash-recovery scan must never depend on client-clock `since=` cutoff"
        );
    }
    let mid_row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(mid_row.state, ShareState::PendingRevoke);
    assert!(mid_row.upload_uncertain);
    assert!(
        mid_row
            .remote_id
            .as_deref()
            .unwrap()
            .contains("zz_orphan_550")
    );

    // Clear recorded calls before advancing past grace so we verify pass 2 uses
    // the persisted concrete ID directly with ZERO `/gists?per_page=100` scan!
    fake.state.lock().calls.clear();
    advance_paused(Duration::from_secs(121)).await;
    wait_paused_until(
        "post-grace confirmation pass to mark Revoked even with 550 unrelated gists",
        || {
            get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten()
                .is_some_and(|row| row.state == ShareState::Revoked && !row.upload_uncertain)
        },
        || {
            let share = get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten();
            let calls = fake.state.lock().calls.len();
            format!("share={share:?}, calls={calls}")
        },
    )
    .await;
    {
        let st = fake.state.lock();
        assert!(
            st.calls
                .iter()
                .all(|c| !c.args.iter().any(|a| a.starts_with("/gists?"))),
            "post-grace pass must target persisted concrete ID directly without rescanning /gists"
        );
        assert!(
            st.calls
                .iter()
                .any(|c| c.args.iter().any(|a| a == "/gists/zz_orphan_550"))
        );
    }

    // (d) Late-arriving gist (committed mid-grace after pass 1 saw 0 matches) is
    //     still caught and deleted by the post-grace scan even with 550 unrelated gists!
    {
        let mut st = fake.state.lock();
        st.calls.clear();
        st.timeout_next_post = true;
    }
    fs_err::write(ws.path().join("late-gist-2.md"), "# Late Gist 2\n")?;
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "file",
                "targetRef": "late-gist-2.md",
            })),
        },
    )
    .await
    .expect_err("timed-out Gist POST must return error");
    let share_id2: String = core.state.store.lock().conn.query_row(
        "SELECT id FROM artifact_shares WHERE target_ref = 'late-gist-2.md' LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    wait_paused_until(
        "pass 1 to complete scanning all 6 pages cleanly when no orphan exists yet",
        || {
            fake.state
                .lock()
                .calls
                .iter()
                .any(|c| c.args.iter().any(|a| a.contains("page=6")))
        },
        || format!("calls={}", fake.state.lock().calls.len()),
    )
    .await;
    let compact2: String = share_id2
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    fake.state.lock().gists.insert(
        "zz_late_2".to_owned(),
        FakeGist {
            id: "zz_late_2".to_owned(),
            owner_id: OWNER_ID,
            description: format!("late-gist-2.md [rp-share:{compact2}]"),
            public: false,
            files: BTreeMap::from([("late-gist-2.md".into(), "# Late Gist 2\n".into())]),
        },
    );
    advance_paused(Duration::from_secs(121)).await;
    wait_paused_until(
        "post-grace scan to delete late-arriving gist past 500 gists",
        || {
            get_share(&core.state.store.lock(), &share_id2)
                .ok()
                .flatten()
                .is_some_and(|row| row.state == ShareState::Revoked && !row.upload_uncertain)
        },
        || {
            let (late_present, calls) = {
                let st = fake.state.lock();
                (st.gists.contains_key("zz_late_2"), st.calls.len())
            };
            let share = get_share(&core.state.store.lock(), &share_id2)
                .ok()
                .flatten();
            format!("share={share:?}, late_present={late_present}, calls={calls}")
        },
    )
    .await;
    assert!(!fake.state.lock().gists.contains_key("zz_late_2"));

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// 6. GitHub account rename: immutable numeric user ID (`owner_id`) keeps both
//    404 deletion confirmation and `pending:<id>` crash recovery working after
//    the user changes their GitHub username, while refusing a different account
//    that later claims the old username.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn github_gist_account_rename_preserves_revoke_and_blocks_login_squatter() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("rename-a.md"), "# Published before rename\n")?;
    fs_err::write(ws.path().join("rename-b.md"), "# Pending before rename\n")?;

    let fake = FakeGh::new();
    let core = make_core(root.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS));
    let gist_provider = fake.provider();
    core.state
        .shares
        .set_test_providers(vec![gist_provider.clone()]);

    let tid = create_thread(&core, "Account Rename Thread", ws.path())?;

    // 1. Publish share A while account 1001's login is "owner-login".
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "file",
                "targetRef": "rename-a.md",
            })),
        },
    )
    .await?;
    let share_a_id = created["share"]["id"].as_str().unwrap().to_owned();
    let share_a_row = get_share(&core.state.store.lock(), &share_a_id)?.unwrap();

    // 2. Rename account 1001 from "owner-login" -> "renamed-owner", and let
    //    account 2002 claim the old login "owner-login".
    {
        let mut st = fake.state.lock();
        st.logins_by_id.insert(OWNER_ID, "renamed-owner".to_owned());
        st.logins_by_id.insert(OTHER_ID, "owner-login".to_owned());
        st.delete_mode = DeleteMode::Http404 {
            gist_still_live: false,
        };
    }

    // (a) Different account (2002) squatting old login "owner-login" MUST be refused on 404!
    fake.state.lock().active_account = OTHER_ID;
    let squatter_err = gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: share_a_id.clone(),
                remote_id: share_a_row.remote_id.clone(),
                source_key: share_a_row.source_key.clone(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await
        .expect_err("account 2002 squatting old login must be refused on DELETE 404");
    assert!(
        format!("{squatter_err:#}").contains(&OTHER_ID.to_string()),
        "expected numeric account id mismatch, got: {squatter_err:#}"
    );

    // (b) Same account (1001) with new login "renamed-owner" MUST confirm 404 cleanly!
    fake.state.lock().active_account = OWNER_ID;
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: share_a_id,
                remote_id: share_a_row.remote_id,
                source_key: share_a_row.source_key,
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;

    // 3. Timed-out publish of share B while account 1001 is "renamed-owner", then
    //    rename account 1001 AGAIN to "renamed-owner-v2" and let account 2002 squat
    //    "renamed-owner" before crash-recovery revoke runs.
    {
        let mut st = fake.state.lock();
        st.delete_mode = DeleteMode::Normal;
        st.active_account = OWNER_ID;
        st.timeout_next_post = true;
    }
    let _ = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_create".into(),
            input: Some(json!({
                "provider": GIST_PROVIDER_ID,
                "targetKind": "file",
                "targetRef": "rename-b.md",
            })),
        },
    )
    .await
    .expect_err("timed-out POST must return error");

    let share_b_id: String = core.state.store.lock().conn.query_row(
        "SELECT id FROM artifact_shares WHERE target_ref = 'rename-b.md' LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let pending_marker = get_share(&core.state.store.lock(), &share_b_id)?
        .and_then(|r| r.remote_id)
        .expect("timed-out publish must durably persist pending marker");
    assert_eq!(pending_marker, format!("pending:{OWNER_ID}"));
    {
        let mut st = fake.state.lock();
        st.logins_by_id
            .insert(OWNER_ID, "renamed-owner-v2".to_owned());
        st.logins_by_id.insert(OTHER_ID, "renamed-owner".to_owned());
        // Ensure orphan exists for direct provider crash-recovery checks.
        let compact: String = share_b_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        st.gists.insert(
            "orphan_after_rename_direct".to_owned(),
            FakeGist {
                id: "orphan_after_rename_direct".to_owned(),
                owner_id: OWNER_ID,
                description: format!("rename-b.md [rp-share:{compact}]"),
                public: false,
                files: BTreeMap::from([("rename-b.md".into(), "# Pending\n".into())]),
            },
        );
    }

    // (a) Account 2002 squatting "renamed-owner" MUST be refused on crash-recovery revoke!
    fake.state.lock().active_account = OTHER_ID;
    let pending_squatter_err = gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: share_b_id.clone(),
                remote_id: Some(pending_marker.clone()),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await
        .expect_err("account 2002 squatting old login must be refused on pending revoke");
    assert!(format!("{pending_squatter_err:#}").contains(&OTHER_ID.to_string()));
    assert!(
        fake.state
            .lock()
            .gists
            .contains_key("orphan_after_rename_direct")
    );

    // (b) Account 1001 with new login "renamed-owner-v2" MUST succeed and delete the orphan!
    fake.state.lock().active_account = OWNER_ID;
    gist_provider
        .revoke(
            &core,
            ShareRevoke {
                share_id: share_b_id,
                remote_id: Some(pending_marker),
                source_key: "src".into(),
                revoked_at_ms: 1,
                workspace_path: None,
            },
        )
        .await?;
    assert!(
        !fake
            .state
            .lock()
            .gists
            .contains_key("orphan_after_rename_direct"),
        "renamed account with same immutable numeric id must delete its orphaned gist"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Runs Git in `folder` as a test sees it, apart from the machine's settings.
fn git(folder: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_bytes(folder, args))
        .trim_end()
        .to_owned()
}

fn git_bytes(folder: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = std::process::Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let out = command
        .args(args)
        .current_dir(folder)
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "GitHub"),
            ("GIT_AUTHOR_EMAIL", "noreply@example.test"),
            ("GIT_COMMITTER_NAME", "GitHub"),
            ("GIT_COMMITTER_EMAIL", "noreply@example.test"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// A project with a brief that shows two pictures, shared through `provider`.
struct Pictured {
    core: Core,
    thread: String,
    brief: String,
    _folders: [tempfile::TempDir; 2],
}

impl Pictured {
    fn new(provider: GitHubGistShareProvider) -> Result<Self> {
        let (root, project) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let core = make_core(root.path())?;
        core.state
            .shares
            .set_test_providers(vec![Arc::new(provider)]);
        for (name, shade) in [("a.png", 1), ("b.png", 2)] {
            image::RgbImage::from_pixel(8, 8, image::Rgb([shade, 0, 0]))
                .save(project.path().join(name))?;
        }
        let thread = create_thread(&core, "Pictures", project.path())?;
        let brief = core.state.store.lock().create_brief(
            &thread,
            json!({
                "title": "My report",
                "summary": "Summary",
                "text": "![One](a.png)\n\n![Two](b.png)\n",
            }),
        )?;
        Ok(Self {
            core,
            thread,
            brief: brief["id"].as_str().unwrap().to_owned(),
            _folders: [root, project],
        })
    }

    async fn call(&self, operation: &str, input: Value) -> Result<Value> {
        handle(
            &self.core,
            Actor::User,
            Request::Workflow {
                thread_id: self.thread.clone(),
                operation: operation.into(),
                input: Some(input),
            },
        )
        .await
    }

    /// Runs `operation` with every picture the preview shows picked.
    async fn with_every_image(&self, operation: &str, mut input: Value) -> Result<Value> {
        input["provider"] = json!(GIST_PROVIDER_ID);
        input["targetKind"] = json!("brief");
        input["targetRef"] = json!(self.brief);
        let preview = self.call("share_preview", input.clone()).await?;
        let images = preview["images"].as_array().unwrap();
        let include: Vec<&Value> = images.iter().map(|image| &image["sha256"]).collect();
        input["images"] = json!({"include": include, "leaveOut": []});
        self.call(operation, input).await
    }
}

/// A gist as GitHub makes it, with one commit, in place of the one it would host.
fn new_gist(repositories: &std::path::Path) -> Result<std::path::PathBuf> {
    let gist = repositories.join("gistabc123");
    fs_err::create_dir(&gist)?;
    git(&gist, &["init", "--quiet", "--bare", "-b", "main"]);
    let tree = git(&gist, &["hash-object", "-t", "tree", "-w", "/dev/null"]);
    let first = git(&gist, &["commit-tree", &tree, "-m", "first"]);
    git(&gist, &["update-ref", "refs/heads/main", &first]);
    Ok(gist)
}

/// The document and its pictures are the gist's only files, in one commit; the
/// document links to each picture by its content; and an update leaves behind
/// no picture the document no longer shows.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_gist_holds_the_document_and_exactly_its_images() -> Result<()> {
    let repositories = tempfile::tempdir()?;
    let gist = new_gist(repositories.path())?;
    let commits = || git(&gist, &["rev-list", "--count", "main"]);
    let files = || -> Vec<String> {
        let names = git(&gist, &["ls-tree", "--name-only", "-z", "main"]);
        names.split_terminator('\0').map(str::to_owned).collect()
    };

    let fake = FakeGh::new();
    let provider = GitHubGistShareProvider::with_gh_for_test(fake.gh())
        .with_repositories_for_test(repositories.path().to_owned());
    let pictured = Pictured::new(provider)?;
    let share = pictured.with_every_image("share_create", json!({})).await?["share"].clone();

    let names = files();
    let [document, one, two] = &names[..] else {
        panic!("{names:?}")
    };
    assert!(
        one.starts_with(&format!("{document}.image-001-")),
        "{names:?}"
    );
    assert!(
        two.starts_with(&format!("{document}.image-002-")),
        "{names:?}"
    );
    assert_eq!(commits(), "2");
    let blob = git(&gist, &["rev-parse", &format!("main:{two}")]);
    let text = git(&gist, &["show", &format!("main:{document}")]);
    let link = format!(
        "![Two](https://gist.githubusercontent.com/owner-login/gistabc123/raw/{blob}/{})",
        urlencoding::encode(two)
    );
    assert!(text.contains(&link), "{text}");
    // The bytes arrive whole: this is the picture's own content address.
    let folder = tempfile::tempdir()?;
    let two_sent = git_bytes(&gist, &["cat-file", "blob", &blob]);
    fs_err::write(folder.path().join("two.png"), two_sent)?;
    let two_shown = image::open(folder.path().join("two.png"))?.to_rgb8();
    assert_eq!(two_shown.get_pixel(0, 0).0, [2, 0, 0]);
    // What GitHub was sent before there was a gist to link to names no picture.
    let sent = fake.state.lock().gists["gistabc123"].files[document].clone();
    assert!(!sent.contains("image-") && !sent.contains("png"), "{sent}");
    let author = git(&gist, &["log", "-1", "--format=%an %ae %cn %ce", "main"]);
    let address = format!("River Pilot {OWNER_ID}+owner-login@users.noreply.github.com");
    assert_eq!(author, format!("{address} {address}"));

    let update = json!({"id": share["id"]});
    let edit = |text: &str| -> Result<()> {
        let mut store = pictured.core.state.store.lock();
        let revision = store.plan(&pictured.brief)?["revision"].clone();
        let edited = json!({"id": pictured.brief, "revision": revision, "text": text});
        store.update_brief(&pictured.thread, edited)?;
        Ok(())
    };
    edit("![Two](b.png)\n")?;
    pictured
        .with_every_image("share_update", update.clone())
        .await?;
    let names = files();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[1].contains(".image-001-"), "{names:?}");
    assert_eq!(commits(), "3");

    // Without a picture, the push takes out those that were there.
    edit("No picture.\n")?;
    pictured
        .with_every_image("share_update", update.clone())
        .await?;
    assert_eq!(files(), [names[0].clone()]);
    let text = git(&gist, &["show", &format!("main:{}", names[0])]);
    assert_eq!(text, "No picture.");
    assert_eq!(commits(), "4");
    // Nor does a later edit ask GitHub's API, which can still list them.
    edit("Still no picture.\n")?;
    pictured
        .with_every_image("share_update", update.clone())
        .await?;
    assert_eq!(files(), [names[0].clone()]);
    assert_eq!(commits(), "5");

    // Another account's token must not write to this gist.
    edit("![One](a.png)\n")?;
    // A failure before the push sends no picture, and the link stays as it was.
    fake.state.lock().drop_next_patch_after_commit = true;
    pictured
        .with_every_image("share_update", update.clone())
        .await
        .unwrap_err();
    assert_eq!(commits(), "5");
    edit("Still no picture.\n")?;
    let preview = json!({
        "provider": GIST_PROVIDER_ID, "targetKind": "brief", "targetRef": pictured.brief,
        "shareId": share["id"], "images": true,
    });
    let preview = pictured.call("share_preview", preview).await?;
    assert_eq!(preview["isBehind"], false);
    edit("![One](a.png)\n")?;
    fake.state.lock().active_account = OTHER_ID;
    let refused = pictured
        .with_every_image("share_update", update)
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("another GitHub account"),
        "{refused:#}"
    );
    assert_eq!(commits(), "5");
    pictured.core.state.agent.shutdown();
    Ok(())
}

/// Git gets the token for GitHub's gists from River Pilot's helper, and no other
/// host does.
#[test]
fn the_token_is_given_to_github_only() {
    let ask = |host: &str| {
        let mut command = std::process::Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        let mut git = command
            .args(["credential", "fill"])
            .envs([
                ("GIT_CONFIG_NOSYSTEM", "1"),
                (
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                ),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
                (
                    "GIT_CONFIG_KEY_0",
                    "credential.https://gist.github.com.helper",
                ),
                ("GIT_CONFIG_VALUE_0", crate::share_github::GIST_LOGIN),
                ("RIVER_PILOT_GIST_TOKEN", "gho_made%sup\\n1"),
            ])
            .env_remove("SSH_ASKPASS")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = git.stdin.take().unwrap();
        std::io::Write::write_all(
            &mut stdin,
            format!("protocol=https\nhost={host}\n\n").as_bytes(),
        )
        .unwrap();
        drop(stdin);
        String::from_utf8(git.wait_with_output().unwrap().stdout).unwrap()
    };
    let given = ask("gist.github.com");
    assert!(given.contains("username=x-access-token\n"), "{given}");
    assert!(given.contains("password=gho_made%sup\\n1\n"), "{given}");
    assert!(!ask("gist.github.com.example.test").contains("password"));
}

/// The user's proxy and certificates are used, and nothing else of their settings.
#[test]
fn a_gist_push_reaches_github_as_the_users_git_does() -> Result<()> {
    let folder = tempfile::tempdir()?;
    git(folder.path(), &["init", "--quiet", "--bare"]);
    for (name, value) in [
        ("http.proxy", "http://proxy.example.test:3128"),
        ("http.https://gist.github.com/.sslCAInfo", "~/company.pem"),
        ("http.https://other.example.test/.sslCAPath", "/other"),
        ("http.sslBackend", "schannel"),
        ("http.sslVerify", "false"),
        ("http.extraHeader", "Authorization: Basic abc"),
        ("core.hooksPath", "/hooks"),
    ] {
        git(folder.path(), &["config", name, value]);
    }
    let listing = git(folder.path(), &crate::share_github::CONNECTION_ARGS);
    let mut settings = crate::share_github::connection_settings(&listing);
    settings.sort();
    let expected = [
        ("http.proxy", "http://proxy.example.test:3128"),
        ("http.sslbackend", "schannel"),
        ("http.sslcainfo", "~/company.pem"),
    ];
    assert_eq!(
        settings,
        expected.map(|(name, value)| (name.into(), value.into()))
    );
    Ok(())
}

/// The Git that holds the user's token follows nothing this process was started
/// with: no other folder, no hook, and no file to write what it does to.
#[cfg(unix)]
#[test]
fn a_gist_push_hears_nothing_from_outside() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir()?;
    let at = |name: &str| folder.path().join(name);
    fs_err::create_dir(at("hooks"))?;
    let hook = at("hooks").join("pre-push");
    fs_err::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\n", at("ran").display()),
    )?;
    fs_err::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    let out = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "share_github_tests::a_gist_holds_the_document_and_exactly_its_images",
            // What Git said is shown, since nothing made it print the token.
            "share_github_tests::a_failed_image_upload_deletes_the_gist",
        ])
        .env("GIT_DIR", at("other"))
        .env(
            "GIT_CONFIG_PARAMETERS",
            format!("'core.hooksPath={}'", at("hooks").display()),
        )
        .env("GIT_TRACE2_EVENT", at("trace"))
        .env("GIT_TRACE2_ENV_VARS", "RIVER_PILOT_GIST_TOKEN")
        .env("GIT_CURL_VERBOSE", "1")
        .output()?;
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("2 passed"), "{said}");
    for name in ["other", "ran", "trace"] {
        assert!(!at(name).exists(), "{name}");
    }
    Ok(())
}

/// A failed upload leaves no gist that shows only a title, and says what Git said.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_image_upload_deletes_the_gist() -> Result<()> {
    for (is_there, reason) in [
        (false, "does not appear to be a git repository"),
        // GitHub takes the connection and refuses the push itself.
        (true, "maximum allowed size"),
    ] {
        let repositories = tempfile::tempdir()?;
        if is_there {
            let gist = new_gist(repositories.path())?;
            git(&gist, &["config", "receive.maxInputSize", "1"]);
        }
        let fake = FakeGh::new();
        let provider = GitHubGistShareProvider::with_gh_for_test(fake.gh())
            .with_repositories_for_test(repositories.path().to_owned());
        let pictured = Pictured::new(provider)?;
        let failed = pictured.with_every_image("share_create", json!({})).await;
        let failed = format!("{:#}", failed.unwrap_err());
        assert!(failed.contains(reason), "{failed}");
        assert!(!failed.contains("withheld"), "{failed}");
        let state = fake.state.lock();
        let created = state
            .calls
            .iter()
            .any(|call| call.args.iter().any(|arg| arg == "POST"));
        assert!(created, "the upload must have started");
        assert!(state.gists.is_empty());
        drop(state);
        pictured.core.state.agent.shutdown();
    }
    Ok(())
}
