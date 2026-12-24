//! `team_share` agent tool, human-only approval gate, and `warp` / `delegate` widening gate.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{rpcs::*, *};
use crate::{action::Actor, app::Core, model::*, plans::DelegatePlan, store::Store};

pub const HUMAN_ONLY_APPROVAL_PREFIX: &str = "team-share-human-only:";
pub fn is_human_only_approval_id(req_id: &str) -> bool {
    let tail = req_id.split_once(':').map_or(req_id, |(_, r)| r);
    req_id.starts_with(HUMAN_ONLY_APPROVAL_PREFIX) || tail.starts_with(HUMAN_ONLY_APPROVAL_PREFIX)
}
type IdSet = BTreeSet<String>;
type AuthRes = Result<WarpWriteAuth>;
type WAuth = WarpWriteAuth;
type WTarget<'a> = WarpWriteTarget<'a>;
type OptV<'a> = Option<&'a Value>;
pub(crate) type WarpGate<'a> = (&'a WarpWriteAuth, &'a ShareMutationGuard);
const DRIFT: &str = "Warp sharing exposure changed before commit; fresh human approval is required";
const MOVE_SH: &str = "Only the human user can move into a shared warp";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WarpWriteAuth(AuthKind);
#[derive(Clone, Debug, PartialEq, Eq)]
enum AuthKind {
    HumanDirect,
    HumanApproved(String, String, i64, IdSet),
    NewUnsharedWarp,
    UnsharedOnly,
}
pub(crate) enum WarpWriteTarget<'a> {
    Move(&'a str),
    Create(&'a IdSet),
    Delegate(&'a str, bool),
}
impl WarpWriteAuth {
    pub(crate) fn for_actor(c: &Core, st: &Store, a: &Actor) -> Self {
        let ok = allow_human_in(c, Some(st), a);
        Self(if ok {
            AuthKind::HumanDirect
        } else {
            AuthKind::UnsharedOnly
        })
    }
    pub(crate) fn new_unshared_warp() -> Self {
        Self(AuthKind::NewUnsharedWarp)
    }
    pub(crate) fn unshared_only() -> Self {
        Self(AuthKind::UnsharedOnly)
    }
    fn approved(w: String, s: &TeamShare, ids: IdSet) -> Self {
        Self(AuthKind::HumanApproved(w, s.id.clone(), s.version, ids))
    }
}
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_gate() -> (WarpWriteAuth, ShareMutationGuard) {
    (
        WarpWriteAuth(AuthKind::HumanDirect),
        test_guard_already_locked(),
    )
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TeamShareOp {
    Share,
    Update,
    Revoke,
    PauseWrites,
    List,
    /// Inspect one local or teammate share's authorized member threads on demand (one targeted
    /// owner request, populating member thread routes for `read_thread` / `warp send`).
    Members,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TeamShareScope {
    All,
    Mine,
    Direct,
    Company,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct TeamShareArgs {
    pub op: TeamShareOp,
    /// Share ID for `update`, `revoke`, `pause_writes`, or `members` (also accepts `share_id`).
    #[serde(alias = "share_id")]
    pub id: Option<String>,
    pub target_kind: Option<ShareTargetKind>,
    pub target_id: Option<String>,
    pub audience_kind: Option<AudienceKind>,
    pub permission: Option<SharePermission>,
    pub acl: Option<Vec<AclRecipient>>,
    pub host_ids: Option<Vec<String>>,
    #[serde(alias = "writes_paused")]
    pub paused: Option<bool>,
    /// `list`: case-insensitive substring filter on share ID, target ID, owner, title, or summary.
    pub query: Option<String>,
    /// `list` / `members`: owner filter (`"me"`, local host ID, or teammate owner substring;
    /// disambiguates `members` when two teammates share the same share ID).
    pub owner: Option<String>,
    /// `list`: scope filter (`all`, `mine`, `direct`, or `company`).
    pub scope: Option<TeamShareScope>,
    /// `list`: max shares to return (default 50, clamped to 1..=200).
    pub limit: Option<usize>,
}

pub fn requires_widening_approval(prev: Option<&TeamShare>, up: &UpsertShareInput) -> bool {
    use SharePermission::Write;
    let Some(o) = prev else {
        return true;
    };
    let aud = up.audience_kind != o.audience_kind;
    let new_a = up.acl.iter().any(|e| !o.acl.contains(e));
    let new_h = up.host_ids.iter().any(|h| !o.host_ids.contains(h));
    let unp = o.writes_paused && !up.writes_paused;
    let to_write = up.permission == Write && (o.permission != Write || unp);
    aud || new_a || new_h || to_write
}
fn share_prompt_summary(tk: ShareTargetKind, title: &str, up: &UpsertShareInput) -> String {
    let kind = if tk == ShareTargetKind::Warp {
        "warp"
    } else {
        "thread"
    };
    let perm = if up.permission == SharePermission::Write {
        "read/write"
    } else {
        "read-only"
    };
    let who = match up.audience_kind {
        AudienceKind::Org => "everyone in your organization (Company)".to_owned(),
        AudienceKind::Emails | AudienceKind::Peers => {
            let list = up
                .acl
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if list.is_empty() {
                "(none)".to_owned()
            } else {
                list
            }
        }
    };
    format!(
        "{}: Share {kind} \"{title}\" ({}) with {who} ({perm})?",
        crate::tools::TEAM_SHARE,
        up.target_id
    )
}
async fn ask_human(c: &Core, thread: &str, tool: &str, body: Value) -> Result<()> {
    let id = format!("{HUMAN_ONLY_APPROVAL_PREFIX}{}", Uuid::new_v4());
    let p = serde_json::to_string_pretty(&body).unwrap_or_default();
    let (ag, r) = (&c.state.agent, Some(ApprovalRule::Share));
    let ok = ag.approval(c, thread, &id, format!("{tool}\n{p}"), r).await;
    ensure!(ok, "Team sharing widening declined");
    Ok(())
}
fn is_shared(c: &Core) -> bool {
    c.state.config.lock().shared_daemon.enabled || c.state.peers.is_shared()
}
pub(crate) fn tool_available(c: &Core) -> bool {
    sharing_on(c) && !is_shared(c)
}
fn req_share(c: &Core, raw: Option<&str>) -> Result<TeamShare> {
    let id = non_empty(raw.context("id")?, "id")?;
    let s = ro(c, |d| d.get_share(id))?.flatten();
    s.context("Team share not found")
}
fn check_access(st: &Store, who: &str, s: &TeamShare) -> Result<()> {
    let th = s.target_kind == ShareTargetKind::Thread;
    let allow = crate::modules::readable_threads(st, who)?;
    let ok = allow.is_none_or(|a| th && a.contains(&s.target_id));
    ensure!(ok, "Restricted sessions cannot manage this share");
    if th && st.find_thread(&s.target_id)?.is_some() {
        crate::modules::allow_thread_read(st, who, &s.target_id)?;
    }
    Ok(())
}

async fn upsert_tool(c: &Core, thread: &str, a: TeamShareArgs) -> Result<Value> {
    use {AudienceKind::Org, SharePermission::*};
    ensure!(sharing_on(c), "Team sharing is turned off");
    let (r, upd) = (&c.state.reader, a.op == TeamShareOp::Update);
    let mut prev = upd.then(|| req_share(c, a.id.as_deref())).transpose()?;
    let (tk, raw) = match &prev {
        Some(s) => (s.target_kind, s.target_id.clone()),
        None => (
            a.target_kind.context("target_kind")?,
            a.target_id.context("target_id")?,
        ),
    };
    let ip = a.permission.unwrap_or(Read);
    let (cid, title) = validate_target(&r.lock(), Some(thread), (tk, &raw, ip, upd))?;
    if prev.is_none() {
        prev = ro(c, |d| d.get_share_by_target(tk, &cid))?.flatten();
    }
    let p = prev.as_ref();
    let perm = a.permission.or(p.map(|s| s.permission)).unwrap_or(Read);
    if a.permission.is_none() && perm == Write {
        validate_target(&r.lock(), Some(thread), (tk, &cid, perm, true))?;
    }
    let pa = p.map(|s| s.audience_kind);
    let aud = a.audience_kind.or(pa).context("audience_kind")?;
    let mut acl = a.acl.unwrap_or_else(|| p.map_or(vec![], |s| s.acl.clone()));
    if aud == Org {
        acl.clear();
    }
    let hs = p.map_or(vec![], |s| s.host_ids.clone());
    let mut host_ids = a.host_ids.unwrap_or(hs);
    if host_ids.is_empty() {
        host_ids.push(c.state.host.clone());
    }
    let host_ids = super::db::normalize_host_ids(host_ids)?;
    let up = UpsertShareInput {
        id: p.map(|s| s.id.clone()),
        target_kind: tk,
        target_id: cid,
        audience_kind: aud,
        permission: perm,
        writes_paused: a.paused.or(p.map(|s| s.writes_paused)).unwrap_or(false),
        host_ids,
        acl,
    };
    if aud != AudienceKind::Peers
        && let Some(reason) = TeamSharingDb::open_if_exists_read_only(&c.state.root)?
            .and_then(|d| d.pending_host_clear_error().transpose())
            .transpose()?
    {
        bail!("{reason}");
    }
    if requires_widening_approval(p, &up) {
        let op = if upd { "update" } else { "share" };
        let summary = share_prompt_summary(tk, &title, &up);
        let b = json!({"op": op, "targetKind": tk, "targetId": up.target_id, "targetTitle": title, "audienceKind": aud, "permission": perm, "writesPaused": up.writes_paused, "hostIds": up.host_ids, "acl": up.acl});
        ask_human(c, thread, &summary, b).await?;
    }
    let exp = p.map(|s| (s.id.clone(), s.version));
    let out = upsert_live(c, Some(thread), up, Some(exp.as_ref())).await?;
    Ok(share_out(out))
}

pub(crate) async fn execute_tool(c: &Core, thread: &str, input: Value) -> Result<Value> {
    use TeamShareOp::*;
    let r = &c.state.reader;
    let ext = r.lock().is_running_external_team_turn(thread)?;
    ensure!(!ext, "External turns cannot manage shares");
    let sh = is_shared(c);
    ensure!(!sh, "Team sharing is unavailable on a shared daemon");
    let a: TeamShareArgs = serde_json::from_value(input).context("Invalid team_share args")?;
    match a.op {
        Share | Update => upsert_tool(c, thread, a).await,
        List => list_tool(c, thread, a).await,
        Members => members_tool(c, thread, a).await,
        Revoke => {
            let id = non_empty(a.id.as_deref().context("id")?, "id")?;
            if let Some(s) = ro(c, |d| d.get_share(id))?.flatten() {
                check_access(&r.lock(), thread, &s)?;
            }
            let (revoked, ver) = revoke_live(c, id).await?;
            Ok(json!({"revoked": revoked, "shareSetVersion": ver}))
        }
        PauseWrites => {
            let (paused, ex) = (a.paused.context("paused")?, req_share(c, a.id.as_deref())?);
            check_access(&r.lock(), thread, &ex)?;
            if !paused && ex.permission == SharePermission::Write && ex.writes_paused {
                let b = json!({"op": "pause_writes", "id": ex.id, "targetId": ex.target_id, "writesPaused": false});
                ask_human(c, thread, crate::tools::TEAM_SHARE, b).await?;
            }
            let exp = (!paused).then_some(ex.version);
            let out = pause_live(c, &ex.id, paused, exp).await?;
            Ok(share_out(out))
        }
    }
}

async fn list_tool(c: &Core, caller: &str, a: TeamShareArgs) -> Result<Value> {
    list_tool_with_budget(c, caller, a, std::time::Duration::from_secs(15)).await
}

#[cfg(test)]
pub(super) async fn execute_list_with_budget_for_test(
    c: &Core,
    caller: &str,
    input: Value,
    total_budget: std::time::Duration,
) -> Result<Value> {
    let a: TeamShareArgs = serde_json::from_value(input).context("Invalid team_share args")?;
    list_tool_with_budget(c, caller, a, total_budget).await
}

/// Lists local, paired-peer (`ListGrants` only), and hosted-directory (`list_shares` only)
/// shares in deterministic order without per-share `ListWarpThreads` fanout. Call
/// `team_share(op="members", id=<share_id>)` to inspect one share's member threads on demand.
async fn list_tool_with_budget(
    c: &Core,
    caller: &str,
    a: TeamShareArgs,
    total_budget: std::time::Duration,
) -> Result<Value> {
    use {AudienceKind::*, ShareTargetKind as K, TeamShareScope::*};
    let q = a.query.unwrap_or_default().trim().to_ascii_lowercase();
    let ow = a.owner.unwrap_or_default().trim().to_ascii_lowercase();
    let (sc, cap) = (a.scope.unwrap_or(All), a.limit.unwrap_or(50).clamp(1, 200));
    let hit = |h: &[&str]| q.is_empty() || h.iter().any(|s| s.to_ascii_lowercase().contains(&q));
    let (allowed, ext_ok) = {
        let st = c.state.reader.lock();
        (
            crate::modules::readable_threads(&st, caller)?,
            super::routing::caller_may_access_external(&st, caller)?,
        )
    };
    let (mut unreach, mut unreach_peers, mut source_truncated) = (Vec::new(), Vec::new(), false);
    let mut all_items: Vec<Value> = Vec::new();
    let me = ow.is_empty() || ow == "me" || ow == c.state.host.to_ascii_lowercase();
    if matches!(sc, All | Mine) && me {
        let st = c.state.reader.lock();
        let mut local = ro(c, |d| d.list_shares())?.unwrap_or_default();
        local.sort_by(|a, b| a.id.cmp(&b.id));
        for s in local {
            let (th, tid) = (s.target_kind == K::Thread, &s.target_id);
            if allowed.as_ref().is_some_and(|a| !th || !a.contains(tid)) {
                continue;
            }
            let t = if th {
                st.find_thread(tid)?.map(|t| t.title)
            } else {
                st.warp(tid).ok().map(|w| w.name)
            };
            if hit(&[&s.id, tid, t.as_deref().unwrap_or("")]) {
                all_items.push(json!(s));
            }
        }
    }
    if ext_ok && sc != Mine && ow != "me" && sharing_on(c) {
        let mut dirs: Vec<_> = directories()
            .into_iter()
            .filter(|d| d.is_available(c))
            .collect();
        dirs.sort_by_key(|d| d.id());
        let query_peers = matches!(sc, All | Direct)
            && TeamPeersConfig::has_any_peers_for_host(&c.state.root, &c.state.host)
                .unwrap_or(false);
        if query_peers {
            let peer_budget = if dirs.is_empty() {
                total_budget
            } else {
                total_budget / 2
            };
            match shared_transport(c)
                .list_grants_across_peers_with_budget(peer_budget)
                .await
            {
                Ok(mut rep) => {
                    source_truncated |= rep.truncated;
                    unreach_peers.extend(
                        rep.unreachable
                            .into_iter()
                            .map(|u| json!({"peerId": u.peer_id, "error": u.error})),
                    );
                    rep.grants.sort_by(|a, b| {
                        (&a.owner_id, &a.share_id).cmp(&(&b.owner_id, &b.share_id))
                    });
                    for s in rep.grants {
                        let o_ok = ow.is_empty() || s.owner_id.to_ascii_lowercase().contains(&ow);
                        if o_ok && hit(&[&s.share_id, &s.target_id, &s.owner_id, &s.title]) {
                            all_items.push(
                                json!({"external": true, "framedListing": frame_share_listing(&s)?}),
                            );
                        }
                    }
                }
                Err(e) => unreach_peers.push(json!({"error": e.to_string()})),
            }
        }
        let dir_budget = if query_peers {
            total_budget / 2
        } else {
            total_budget
        };
        let list_deadline = tokio::time::Instant::now() + dir_budget;
        let total_dirs = dirs.len();
        let mut hosted: Vec<(&'static str, DirectoryShare)> = Vec::new();
        for (dir_idx, dir) in dirs.into_iter().enumerate() {
            let remaining_dirs = (total_dirs - dir_idx).max(1) as u32;
            let now_dir = tokio::time::Instant::now();
            let rem_list = list_deadline.saturating_duration_since(now_dir);
            let dir_deadline = now_dir + rem_list / remaining_dirs;
            let list = match tokio::time::timeout_at(dir_deadline, dir.list_shares(c)).await {
                Ok(Ok(l)) => l,
                Ok(Err(e)) => {
                    unreach.push(json!({"directoryId": dir.id(), "label": dir.label(), "error": e.to_string()}));
                    continue;
                }
                Err(_) => {
                    unreach.push(json!({"directoryId": dir.id(), "label": dir.label(), "error": "Directory discovery timed out"}));
                    source_truncated = true;
                    continue;
                }
            };
            let ns = format!("dir:{}", dir.id());
            let hosted_now =
                sharing_on(c) && c.state.config.lock().team_sharing.hosted_directory_enabled;
            if hosted_now {
                let owner_check = dir.owner_subject(c);
                let _ = super::iroh_transport::sync_hosted_directory_routes_for_owner(
                    &c.state.root,
                    &c.state.host,
                    ns,
                    owner_check,
                    &list,
                )
                .await;
            }
            for s in list {
                let sc_ok = sc == All
                    || (sc == Company && s.audience_kind == Some(Org))
                    || (sc == Direct && matches!(s.audience_kind, Some(Emails | Peers)));
                let sum = s.summary.as_deref().unwrap_or("");
                if sc_ok
                    && (ow.is_empty() || s.owner_id.to_ascii_lowercase().contains(&ow))
                    && hit(&[&s.share_id, &s.target_id, &s.owner_id, &s.title, sum])
                {
                    hosted.push((dir.id(), s));
                }
            }
        }
        hosted.sort_by(|a, b| {
            (a.0, &a.1.share_id, &a.1.target_id).cmp(&(b.0, &b.1.share_id, &b.1.target_id))
        });
        for (_, s) in hosted {
            all_items.push(json!({"external": true, "framedListing": frame_share_listing(&s)?}));
        }
    }
    let capped = all_items.len() > cap;
    all_items.truncate(cap);
    Ok(json!({
        "shares": all_items,
        "unreachableDirectories": unreach,
        "unreachablePeers": unreach_peers,
        "truncated": capped || source_truncated
    }))
}

/// Inspects one local or teammate share's member threads on demand (one targeted owner
/// request, populating member thread routes for subsequent `read_thread` / `warp send`).
async fn members_tool(c: &Core, caller: &str, a: TeamShareArgs) -> Result<Value> {
    ensure!(sharing_on(c), "Team sharing is turned off");
    let share_id = non_empty(a.id.as_deref().context("id")?, "id")?;
    let ow = a.owner.unwrap_or_default().trim().to_ascii_lowercase();
    let me = ow.is_empty() || ow == "me" || ow == c.state.host.to_ascii_lowercase();
    if me && let Some(local) = ro(c, |d| d.get_share(share_id))?.flatten() {
        let st = c.state.reader.lock();
        check_access(&st, caller, &local)?;
        let allowed = crate::modules::readable_threads(&st, caller)?;
        let mut verified = Vec::new();
        let mut visible_ids = BTreeSet::new();
        for t in st.threads()? {
            if allowed.as_ref().is_some_and(|set| !set.contains(&t.id))
                || crate::modules::allow_thread_read(&st, caller, &t.id).is_err()
            {
                continue;
            }
            if super::auth::is_shareable_local_thread(&st, &t)?
                && super::auth::share_covers_thread_with_ancestry(&st, &local, &t)?
            {
                visible_ids.insert(t.id.clone());
                verified.push(t);
            }
        }
        let threads: Vec<ExternalThreadSummary> = verified
            .into_iter()
            .map(|t| {
                let perm = super::auth::effective_permission(&local, &t);
                let parent = t.parent.clone().filter(|p| visible_ids.contains(p));
                let warp = super::auth::visible_warp(&local, t.warp.as_deref());
                ExternalThreadSummary::from_thread(&t, parent, warp, perm)
            })
            .collect();
        return Ok(json!({
            "external": false,
            "shareId": local.id,
            "targetKind": local.target_kind,
            "targetId": local.target_id,
            "threads": threads,
            "truncated": false
        }));
    }
    if ow == "me" {
        bail!("Team share not found");
    }
    ensure!(
        super::routing::caller_may_access_external(&c.state.reader.lock(), caller)?,
        "Restricted sessions cannot inspect teammate shares"
    );
    let now = chrono::Utc::now().timestamp_millis();
    let mut routes =
        ro(c, |d| d.active_remote_routes_for_share(share_id, now))?.unwrap_or_default();
    routes.retain(|r| {
        if r.namespace.starts_with("dir:") {
            // Hosted multi-host shares carry their full host_ids allowlist ONLY on share/warp
            // root rows; never fall back to single-host member thread rows after root expiry.
            matches!(r.object_kind.as_str(), "share" | "warp")
        } else if r.namespace.starts_with("oss:") {
            r.owner_id
                .parse::<river_pilot_net::EndpointId>()
                .ok()
                .is_some_and(|ep| is_known_peer_in_memory(&c.state.root, &c.state.host, &ep))
        } else {
            true
        }
    });
    if !ow.is_empty() {
        routes.retain(|r| r.owner_id.to_ascii_lowercase().contains(&ow));
    }
    let mut seen_owners = BTreeSet::new();
    let mut unique: Vec<RemoteRoute> = Vec::new();
    for r in routes {
        if seen_owners.insert((r.namespace.clone(), r.owner_id.clone())) {
            unique.push(r);
        }
    }
    if unique.is_empty() {
        bail!(
            "Team share \"{share_id}\" not found in local discovery cache; call team_share(op=\"list\") first"
        );
    }
    if unique.len() > 1 {
        let owners: Vec<&str> = unique.iter().map(|r| r.owner_id.as_str()).collect();
        bail!(
            "Multiple teammates share id \"{share_id}\" (owners: {}); pass owner to disambiguate",
            owners.join(", ")
        );
    }
    let route = unique.into_iter().next().unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let disc = shared_transport(c)
        .discover_share_members(&route, deadline)
        .await?;
    let raw = serde_json::to_string(&json!({
        "shareId": disc.share_id,
        "ownerId": disc.owner_id,
        "threads": disc.threads,
        "truncated": disc.truncated
    }))?;
    let framed = frame_external_context(
        ExternalContextKind::ShareListing,
        &disc.owner_id,
        &disc.share_id,
        &raw,
    );
    Ok(json!({
        "external": true,
        "framedMembers": framed,
        "truncated": disc.truncated,
        "errors": disc.errors
    }))
}

fn wid_of(st: &Store, w: &str) -> String {
    st.resolve_warp(w).map_or_else(|_| w.to_owned(), |r| r.id)
}
fn warp_share_at(root: &Path, wid: &str) -> Result<Option<TeamShare>> {
    let db = TeamSharingDb::open_if_exists_read_only(root)?;
    let r = db.map(|d| d.get_share_by_target(ShareTargetKind::Warp, wid));
    Ok(r.transpose()?.flatten())
}
fn family_exposure(st: &Store, tid: &str, wid: &str) -> Result<(IdSet, Vec<Value>)> {
    let (mut ids, mut rows) = (IdSet::new(), Vec::new());
    for id in st.family(tid)? {
        let Some(m) = st.find_thread(&id)? else {
            continue;
        };
        let ok = m.warp.as_deref() != Some(wid) && st.owns(&m) && m.moved_to.is_none();
        if ok && preflight_share_thread_with_store(st, &m).is_ok() {
            ids.insert(m.id.clone());
            rows.push(json!({"id": m.id, "title": m.title}));
        }
    }
    Ok((ids, rows))
}
fn excl(host: &str, flags: &IdSet) -> bool {
    crate::artifact_shares::is_flags_blocked_for_sharing_for_host(Some(host), flags)
}
fn approval_thread(c: &Core, caller: &str, fallback: Option<&str>) -> Result<String> {
    let st = c.state.reader.lock();
    if st.find_thread(caller)?.is_some_and(|t| st.owns(&t)) {
        return Ok(caller.to_owned());
    }
    if let Some(id) = fallback
        && let Some(t) = st.find_thread(id)?
        && st.owns(&t)
        && st.writable(id).is_ok()
    {
        let idle = t.status == Status::Idle && !t.active_turn && !c.state.agent.is_busy(id);
        let msg = "Cannot prompt for team-sharing widening on a forwarded cross-host warp operation while target thread is busy; retry once idle or run on the owning host";
        ensure!(idle, "{msg}");
        return Ok(id.to_owned());
    }
    let msg = "Cannot prompt for team-sharing widening on a forwarded cross-host warp operation when the caller thread is owned by another host; run on the owning host";
    bail!("{msg}")
}
pub(crate) fn allow_human_in(c: &Core, st: Option<&Store>, actor: &Actor) -> bool {
    let (s, cap) = (&c.state, crate::link::TEAM_SHARING_HUMAN_APPROVAL);
    match actor {
        Actor::User | Actor::RemoteControl => !is_shared(c),
        Actor::Peer(h) => {
            let rem = match st {
                Some(st) => st.remembered_shared(h),
                None => s.reader.lock().remembered_shared(h),
            };
            let p = s.peers.get(h);
            let ok = p.is_some_and(|p| !p.is_shared() && p.runs(cap));
            !is_shared(c) && !rem.unwrap_or(true) && ok
        }
        _ => false,
    }
}
pub(crate) fn family_has_peer_owned(st: &Store, id: &str) -> Result<bool> {
    let is_p = |m: Thread| !st.owns(&m) || m.moved_to.is_some();
    for mid in st.family(id)? {
        if st.find_thread(&mid)?.is_some_and(is_p) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn authorize_warp_write(
    st: &Store,
    g: WarpGate<'_>,
    t: WTarget<'_>,
    w: OptS<'_>,
) -> Result<()> {
    use {AuthKind::*, WarpWriteTarget::*};
    let (a, wid) = (&g.0.0, w.map(|w| wid_of(st, w)));
    if let Move(id) = &t
        && let Some(th) = st.find_thread(id)?
        && th.warp.as_deref() != wid.as_deref()
    {
        let bad = match a {
            UnsharedOnly | HumanApproved(..) => family_has_peer_owned(st, id)?,
            HumanDirect | NewUnsharedWarp => false,
        };
        let msg = "Only the human user can move a peer-owned thread across warps";
        ensure!(!bad, "{msg}");
    }
    let (Some(wid), false) = (wid, matches!(a, HumanDirect)) else {
        return Ok(());
    };
    let Some(cur) = warp_share_at(st.data_root(), &wid)? else {
        return Ok(());
    };
    let ap = match a {
        NewUnsharedWarp => bail!("{DRIFT}"),
        UnsharedOnly => None,
        HumanApproved(w, sid, ver, ids) => Some((w, sid, *ver, ids)),
        HumanDirect => unreachable!(),
    };
    let same = ap.is_some_and(|(w, sid, ver, _)| wid == *w && cur.id == *sid && cur.version == ver);
    match t {
        Move(id) => {
            let ids = family_exposure(st, id, &wid)?.0;
            let ok = ids.is_empty()
                || (same && ap.is_some_and(|(_, _, _, a)| ids.iter().all(|t| a.contains(t))));
            ensure!(ok, "{}", if ap.is_some() { DRIFT } else { MOVE_SH });
        }
        Create(f) => ensure!(excl(&st.host, f) || same, "{DRIFT}"),
        Delegate(src, nw) => {
            let f = crate::modules::inherited_thread_flags(&st.host, &st.thread(src)?);
            ensure!(!nw && (excl(&st.host, &f) || same), "{DRIFT}");
        }
    }
    Ok(())
}
async fn ask_warp(c: &Core, on: &str, s: &TeamShare, wid: &str, mut b: Value) -> Result<()> {
    let wn = {
        let r = c.state.reader.lock();
        r.warp(wid).map_or(String::new(), |w| w.name)
    };
    (b["shareId"], b["shareVersion"], b["warpId"], b["warpName"]) =
        (json!(s.id), json!(s.version), json!(wid), json!(wn));
    ask_human(c, on, "warp", b).await
}
pub(crate) async fn gate_warp_assign(c: &Core, who: &str, id: &str, w: &str) -> AuthRes {
    let wid = wid_of(&c.state.reader.lock(), w);
    let Some(s) = warp_share_at(&c.state.root, &wid)? else {
        return Ok(WAuth::unshared_only());
    };
    let (ids, rows) = family_exposure(&c.state.reader.lock(), id, &wid)?;
    if !ids.is_empty() {
        let on = approval_thread(c, who, Some(id))?;
        let mut b = json!({"op": "assign", "newlySharedThreads": rows});
        if on != who {
            b["callerThread"] = json!(who);
        }
        ask_warp(c, &on, &s, &wid, b).await?;
    }
    Ok(WAuth::approved(wid, &s, ids))
}
pub(crate) async fn gate_warp_spawn(
    c: &Core,
    w: &str,
    t: &str,
    p: &Thread,
    f: OptV<'_>,
) -> AuthRes {
    let mut flags = crate::modules::inherited_thread_flags(&c.state.host, p);
    if let Some(arr) = f.and_then(Value::as_array) {
        flags.extend(arr.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let w = wid_of(&c.state.reader.lock(), w);
    if let Some(s) = warp_share_at(&c.state.root, &w)?
        && !excl(&c.state.host, &flags)
    {
        let on = approval_thread(c, &p.id, None)?;
        ask_warp(c, &on, &s, &w, json!({"op": "spawn", "title": t})).await?;
        return Ok(WAuth::approved(w, &s, IdSet::new()));
    }
    Ok(WAuth::unshared_only())
}
pub(crate) async fn gate_delegate_plan(c: &Core, id: &str, r: &DelegatePlan) -> AuthRes {
    if r.prompt.trim().is_empty() {
        return Ok(WAuth::unshared_only());
    }
    let (rdr, src) = (&c.state.reader, c.state.reader.lock().thread(id)?);
    let Some(w) = src.warp.clone() else {
        return Ok(WAuth::new_unshared_warp());
    };
    let mut t = r.title.clone().unwrap_or_default();
    let f = crate::modules::inherited_thread_flags(&c.state.host, &src);
    if t.is_empty() && !excl(&c.state.host, &f) && warp_share_at(&c.state.root, &w)?.is_some() {
        let p = rdr.lock().reviewed_plan(id, &r.plan, r.revision)?;
        t = p["title"].as_str().unwrap_or("").into();
    }
    gate_warp_spawn(c, &w, &t, &src, None).await
}
