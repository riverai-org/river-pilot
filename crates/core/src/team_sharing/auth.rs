//! Single source of truth for external team share authorization and read-only
//! external projection via `core.state.reader` (`store_lock::Readers`).
//!
//! Both `authorize_external_team_turn` and inbound external read RPCs
//! (`ExternalTeamAuthContext`) call [`evaluate_share_access`] — zero parallel
//! authorization paths.

use std::{collections::BTreeSet, fmt};

use anyhow::Result;
use serde_json::Value;

use super::{
    AudienceKind, EXTERNAL_DTO_VERSION, EXTERNAL_PAYLOAD_BUDGET_BYTES, ExternalBrief,
    ExternalGrantSummary, ExternalGrantsList, ExternalReadThreadResponse, ExternalThreadRecords,
    ExternalThreadState, ExternalThreadSummary, ExternalTranscriptPage, ExternalWarpThreads,
    RecipientKind, SharePermission, ShareTargetKind, TeamShare, TeamSharingConfig, TeamSharingDb,
    project_external_read_thread,
};
use crate::{
    app::Core,
    model::Thread,
    records::{ReadThread, ThreadView, is_id_prefix},
    store::Store,
};

const MAX_ANCESTOR_DEPTH: usize = 64;

pub type AuthOutcome<T> = std::result::Result<T, AuthDenyReason>;

#[cfg(test)]
type ExternalReadMidTxHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static TEST_EXTERNAL_READ_MID_TX_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<String, ExternalReadMidTxHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_external_read_mid_tx_hook(
    host: &str,
    hook: ExternalReadMidTxHook,
) -> crate::test_hooks::ScopedHookGuard<String, ExternalReadMidTxHook> {
    TEST_EXTERNAL_READ_MID_TX_HOOKS.set(host.to_owned(), hook)
}

#[cfg(test)]
fn run_test_external_read_mid_tx_hook(host: &str) {
    TEST_EXTERNAL_READ_MID_TX_HOOKS.run(host);
}

/// Authenticated identity of an external teammate caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCallerIdentity {
    pub peer_id: String,
    pub email: Option<String>,
    pub company_domain: Option<String>,
    pub verified_org: bool,
}

impl ExternalCallerIdentity {
    pub fn peer(peer_id: impl Into<String>) -> Self {
        Self {
            peer_id: peer_id.into(),
            email: None,
            company_domain: None,
            verified_org: false,
        }
    }

    pub fn hosted_staff(
        peer_id: impl Into<String>,
        email: impl Into<String>,
        company_domain: impl Into<String>,
        owner_company_domain: Option<&str>,
    ) -> Self {
        let domain = company_domain.into().trim().to_ascii_lowercase();
        let email = email.into().trim().to_ascii_lowercase();
        let owner = owner_company_domain
            .map(|o| o.trim().to_ascii_lowercase())
            .filter(|o| !o.is_empty());
        let ed = split_email(&email).map(|(_, d)| d);
        let verified_org = owner.as_deref().is_some_and(|own| {
            !domain.is_empty()
                && email_matches_company_domain(&email, own)
                && (domain == own || ed == Some(own))
        });
        Self {
            peer_id: peer_id.into(),
            email: Some(email),
            company_domain: if verified_org {
                owner
            } else {
                (!domain.is_empty()).then_some(domain)
            },
            verified_org,
        }
    }

    /// Canonical organization domain derived solely from this identity's verified email and
    /// `company_domain` claims (handles both subdomain emails and canonicalized alias sign-ins).
    pub fn canonical_org_domain(&self) -> Option<String> {
        let cd = self
            .company_domain
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let em = self
            .email
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        match (split_email(&em), cd) {
            (Some(_), Some(c)) if email_matches_company_domain(&em, &c) => Some(c),
            (Some((_, ed)), Some(_)) => Some(ed.to_owned()),
            (None, Some(c)) => Some(c),
            _ => None,
        }
    }

    /// Reconstructs caller identity strictly from persisted claims on a stored
    /// [`crate::delegation::ExternalTeamCaller`]. Legacy rows without `email` or
    /// `verified_org` fail closed for `Emails` and `Org` audiences without
    /// inventing verification.
    pub(crate) fn from_stored_caller(stored: &crate::delegation::ExternalTeamCaller) -> Self {
        let email = stored
            .email
            .as_deref()
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty());
        let company_domain = stored
            .company_domain
            .as_deref()
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty());
        let domain_consistent = match (&email, &company_domain) {
            (Some(e), Some(d)) => email_matches_company_domain(e, d),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        Self {
            peer_id: stored.peer_id.clone(),
            email,
            company_domain,
            verified_org: stored.verified_org && domain_consistent,
        }
    }
}

fn split_email(email: &str) -> Option<(&str, &str)> {
    let (local, ed) = email.split_once('@')?;
    let clean = |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control());
    let ok = clean(local)
        && clean(ed)
        && !ed.contains('@')
        && !ed.starts_with('.')
        && !ed.ends_with('.')
        && !ed.contains("..");
    ok.then_some((local, ed))
}

fn email_matches_company_domain(email: &str, domain: &str) -> bool {
    let Some((_, ed)) = split_email(email) else {
        return false;
    };
    !domain.is_empty()
        && (ed == domain || (ed.len() > domain.len() + 1 && ed.ends_with(&format!(".{domain}"))))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalAccessMode {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug)]
pub struct ShareAccessRequest<'a> {
    pub caller: &'a ExternalCallerIdentity,
    pub share_id: &'a str,
    pub target_thread_id: &'a str,
    pub mode: ExternalAccessMode,
    pub min_share_set_version: Option<i64>,
}

/// Parameters for [`ExternalTeamAuthContext::read_thread`] (always read-only).
#[derive(Clone, Copy)]
pub struct ExternalReadThreadQuery<'a> {
    pub caller: &'a ExternalCallerIdentity,
    pub share_id: &'a str,
    pub thread_id: &'a str,
    pub view: ThreadView,
    pub before: Option<i64>,
    pub min_share_set_version: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthDenyReason {
    SharingOff,
    ShareNotFound,
    StaleShareVersion {
        current_version: i64,
    },
    PeerNotAdmitted,
    PermissionDenied,
    WritesPaused,
    ThreadNotOwned,
    ThreadBlocked,
    ThreadDelegateReadOnly,
    MemoryAgentForbidden,
    MemoryWithheld,
    /// Returned for both missing threads and threads outside the share so
    /// uncovered thread IDs never leak existence or attributes.
    TargetNotCovered,
}

impl fmt::Display for AuthDenyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::SharingOff => "Team sharing is turned off on this host",
            Self::ShareNotFound => "Team share was revoked or does not exist",
            Self::StaleShareVersion { current_version } => {
                return write!(f, "Host share set version ({current_version}) is stale");
            }
            Self::PeerNotAdmitted => "Caller is not admitted by this team share",
            Self::PermissionDenied => "Team share does not grant write permission",
            Self::WritesPaused => "Writes are currently paused for this team share",
            Self::ThreadNotOwned => "Thread is not owned by this host",
            Self::ThreadBlocked => "Thread is excluded from team sharing",
            Self::ThreadDelegateReadOnly => "Threads acting for the user are read-only externally",
            Self::MemoryAgentForbidden => "The memory agent thread cannot be shared externally",
            Self::MemoryWithheld => "Thread history withholds personal memory",
            Self::TargetNotCovered => "Thread is not covered by this team share",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for AuthDenyReason {}

#[derive(Clone, Debug)]
pub struct AuthorizedShareAccess {
    pub share: TeamShare,
    pub share_set_version: i64,
    pub thread: Thread,
}

pub fn share_admits_caller(share: &TeamShare, caller: &ExternalCallerIdentity) -> bool {
    match share.audience_kind {
        AudienceKind::Org => caller.verified_org,
        AudienceKind::Peers => share
            .acl
            .iter()
            .any(|e| e.kind == RecipientKind::Peer && e.id == caller.peer_id),
        AudienceKind::Emails => caller.email.as_deref().is_some_and(|email| {
            share
                .acl
                .iter()
                .any(|e| e.kind == RecipientKind::Email && e.id.eq_ignore_ascii_case(email))
        }),
    }
}

pub(super) fn effective_permission(share: &TeamShare, thread: &Thread) -> SharePermission {
    if super::share_covers_thread(share, thread)
        && share.permission == SharePermission::Write
        && !share.writes_paused
        && !thread.delegate
    {
        SharePermission::Write
    } else {
        SharePermission::Read
    }
}

pub(super) fn visible_warp(share: &TeamShare, thread_warp: Option<&str>) -> Option<String> {
    if share.target_kind == ShareTargetKind::Warp && thread_warp == Some(share.target_id.as_str()) {
        Some(share.target_id.clone())
    } else {
        None
    }
}

fn caller_version(db: &TeamSharingDb, caller: &ExternalCallerIdentity) -> Result<i64> {
    if caller.email.is_some() || caller.verified_org {
        db.applied_version()
    } else {
        db.share_set_version()
    }
}

fn check_share_header(
    db: &TeamSharingDb,
    config: &TeamSharingConfig,
    caller: &ExternalCallerIdentity,
    share_id: &str,
    min_ver: Option<i64>,
) -> Result<AuthOutcome<(TeamShare, i64)>> {
    if config.iroh_enabled == Some(false) {
        return Ok(Err(AuthDenyReason::SharingOff));
    }
    let version = caller_version(db, caller)?;
    if min_ver.is_some_and(|req| version < req) {
        return Ok(Err(AuthDenyReason::StaleShareVersion {
            current_version: version,
        }));
    }
    let Some(share) = db.get_share(share_id)? else {
        return Ok(Err(AuthDenyReason::ShareNotFound));
    };
    if !share_admits_caller(&share, caller) {
        return Ok(Err(AuthDenyReason::PeerNotAdmitted));
    }
    if share.audience_kind != AudienceKind::Peers
        && db.directory_policy_freshness_error()?.is_some()
    {
        return Ok(Err(AuthDenyReason::SharingOff));
    }
    Ok(Ok((share, version)))
}

fn check_thread_eligible(store: &Store, thread: &Thread) -> Result<AuthOutcome<()>> {
    if thread.deleted {
        return Ok(Err(AuthDenyReason::TargetNotCovered));
    }
    if thread.memory_agent {
        return Ok(Err(AuthDenyReason::MemoryAgentForbidden));
    }
    if !store.owns(thread)
        || thread.moved_to.is_some()
        || thread.remote.is_some()
        || thread.published.is_some()
    {
        return Ok(Err(AuthDenyReason::ThreadNotOwned));
    }
    if crate::artifact_shares::is_thread_blocked_for_sharing(thread) {
        return Ok(Err(AuthDenyReason::ThreadBlocked));
    }
    if store.memory_withheld(&thread.id)? {
        return Ok(Err(AuthDenyReason::MemoryWithheld));
    }
    Ok(Ok(()))
}

pub(super) fn is_shareable_local_thread(store: &Store, t: &Thread) -> Result<bool> {
    Ok(!t.deleted
        && !t.memory_agent
        && t.published.is_none()
        && store.owns(t)
        && t.moved_to.is_none()
        && t.remote.is_none()
        && !crate::artifact_shares::is_thread_blocked_for_sharing(t)
        && !store.memory_withheld(&t.id)?)
}

/// Returns `Ok(true)` if `share` covers `target` directly or via an unbroken
/// chain of non-deleted, non-blocked, non-memory-withheld ancestors.
pub fn share_covers_thread_with_ancestry(
    store: &Store,
    share: &TeamShare,
    target: &Thread,
) -> Result<bool> {
    if super::share_covers_thread(share, target) {
        return Ok(true);
    }
    let mut visited = BTreeSet::from([target.id.clone()]);
    let mut next_parent = target.parent.clone();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(parent_id) = next_parent else {
            return Ok(false);
        };
        if !visited.insert(parent_id.clone()) {
            return Ok(false);
        }
        let Some(anc) = store.find_thread(&parent_id)? else {
            return Ok(false);
        };
        if !is_shareable_local_thread(store, &anc)? {
            return Ok(false);
        }
        if super::share_covers_thread(share, &anc) {
            return Ok(true);
        }
        next_parent = anc.parent;
    }
    Ok(false)
}

/// Single authoritative authorization check for every external team operation.
/// Checks coverage BEFORE inspecting thread-private attributes so missing or
/// uncovered thread IDs always return the single opaque `TargetNotCovered`.
pub fn evaluate_share_access(
    store: &Store,
    db: &TeamSharingDb,
    config: &TeamSharingConfig,
    req: ShareAccessRequest<'_>,
) -> Result<AuthOutcome<AuthorizedShareAccess>> {
    let (share, share_set_version) = match check_share_header(
        db,
        config,
        req.caller,
        req.share_id,
        req.min_share_set_version,
    )? {
        Ok(pair) => pair,
        Err(reason) => return Ok(Err(reason)),
    };
    let Some(thread) = store.find_thread(req.target_thread_id)? else {
        return Ok(Err(AuthDenyReason::TargetNotCovered));
    };
    let covered = match req.mode {
        ExternalAccessMode::Read => share_covers_thread_with_ancestry(store, &share, &thread)?,
        // External Write turns require direct thread or direct warp coverage so
        // sharing a parent thread never silently grants write authority over
        // delegated/sub-agent child threads beneath it.
        ExternalAccessMode::Write => super::share_covers_thread(&share, &thread),
    };
    if !covered {
        return Ok(Err(AuthDenyReason::TargetNotCovered));
    }
    if let Err(reason) = check_thread_eligible(store, &thread)? {
        return Ok(Err(reason));
    }
    if req.mode == ExternalAccessMode::Write {
        if share.permission != SharePermission::Write {
            return Ok(Err(AuthDenyReason::PermissionDenied));
        }
        if share.writes_paused {
            return Ok(Err(AuthDenyReason::WritesPaused));
        }
        if thread.delegate {
            return Ok(Err(AuthDenyReason::ThreadDelegateReadOnly));
        }
    }
    Ok(Ok(AuthorizedShareAccess {
        share,
        share_set_version,
        thread,
    }))
}

struct ReadEnv<'a> {
    store: &'a Store,
    db: &'a TeamSharingDb,
    cfg: &'a TeamSharingConfig,
    share: &'a TeamShare,
    version: i64,
}

impl ReadEnv<'_> {
    fn check_read(
        &self,
        caller: &ExternalCallerIdentity,
        target_thread_id: &str,
        min_ver: Option<i64>,
    ) -> Result<AuthOutcome<AuthorizedShareAccess>> {
        evaluate_share_access(
            self.store,
            self.db,
            self.cfg,
            ShareAccessRequest {
                caller,
                share_id: &self.share.id,
                target_thread_id,
                mode: ExternalAccessMode::Read,
                min_share_set_version: min_ver,
            },
        )
    }

    fn strip_uncovered_refs(&self, caller: &ExternalCallerIdentity, obj: &mut Value) -> Result<()> {
        if let Some(pid) = obj.get("parent").and_then(Value::as_str)
            && self.check_read(caller, pid, None)?.is_err()
            && let Some(map) = obj.as_object_mut()
        {
            map.remove("parent");
        }
        if obj
            .get("warp")
            .and_then(Value::as_str)
            .is_some_and(|wid| visible_warp(self.share, Some(wid)).is_none())
            && let Some(map) = obj.as_object_mut()
        {
            map.remove("warp");
        }
        Ok(())
    }

    fn filter_state_children(
        &self,
        caller: &ExternalCallerIdentity,
        state: &mut Value,
    ) -> Result<()> {
        self.strip_uncovered_refs(caller, state)?;
        let Some(children) = state.get_mut("children").and_then(Value::as_array_mut) else {
            return Ok(());
        };
        let mut kept = Vec::with_capacity(children.len());
        for mut child in std::mem::take(children) {
            if let Some(cid) = child["threadId"].as_str()
                && self.check_read(caller, cid, None)?.is_ok()
            {
                self.filter_state_children(caller, &mut child)?;
                kept.push(child);
            }
        }
        *children = kept;
        Ok(())
    }
}

/// Read-only authorization & projection facade reusing `core.state.reader`
/// (`store_lock::Readers`) and read-only SQLite sidecar connections, with a
/// post-snapshot committed re-check before returning any bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExternalTeamAuthContext;

impl ExternalTeamAuthContext {
    fn open_read_pair(core: &Core) -> Result<AuthOutcome<(TeamSharingConfig, TeamSharingDb)>> {
        let config = core.state.config.lock().team_sharing;
        if config.iroh_enabled == Some(false) {
            return Ok(Err(AuthDenyReason::SharingOff));
        }
        let Some(db) = TeamSharingDb::open_if_exists_read_only(&core.state.root)? else {
            return Ok(Err(AuthDenyReason::ShareNotFound));
        };
        Ok(Ok((config, db)))
    }

    fn run_verified_read<T, Out>(
        core: &Core,
        caller: &ExternalCallerIdentity,
        share_id: &str,
        min_ver: Option<i64>,
        read_fn: impl FnOnce(&ReadEnv<'_>) -> Result<AuthOutcome<T>>,
        verify_fn: impl FnOnce(&ReadEnv<'_>, T) -> Result<AuthOutcome<Out>>,
    ) -> Result<AuthOutcome<Out>> {
        let (cfg, db) = match Self::open_read_pair(core)? {
            Ok(pair) => pair,
            Err(r) => return Ok(Err(r)),
        };
        let reader = core.state.reader.lock();
        let (pre_ver, payload) = {
            let _snap = reader
                .conn
                .is_autocommit()
                .then(|| reader.conn.unchecked_transaction())
                .transpose()?;
            let (share, ver) = match check_share_header(&db, &cfg, caller, share_id, min_ver)? {
                Ok(pair) => pair,
                Err(r) => return Ok(Err(r)),
            };
            let env = ReadEnv {
                store: &reader,
                db: &db,
                cfg: &cfg,
                share: &share,
                version: ver,
            };
            let val = match read_fn(&env)? {
                Ok(val) => val,
                Err(r) => return Ok(Err(r)),
            };
            // Hook fires AFTER `read_fn` has materialized the WAL read snapshot
            // and succeeded, so race tests prove the post-snapshot re-check itself.
            #[cfg(test)]
            run_test_external_read_mid_tx_hook(&core.state.host);
            (ver, val)
        };
        // Snapshot closed: re-check live committed state in both DBs before emitting bytes.
        let (fresh_cfg, fresh_db) = match Self::open_read_pair(core)? {
            Ok(pair) => pair,
            Err(r) => return Ok(Err(r)),
        };
        let (fresh_share, fresh_ver) =
            match check_share_header(&fresh_db, &fresh_cfg, caller, share_id, min_ver)? {
                Ok(pair) => pair,
                Err(r) => return Ok(Err(r)),
            };
        let env = ReadEnv {
            store: &reader,
            db: &fresh_db,
            cfg: &fresh_cfg,
            share: &fresh_share,
            version: fresh_ver.max(pre_ver),
        };
        verify_fn(&env, payload)
    }

    pub fn read_thread(
        &self,
        core: &Core,
        q: ExternalReadThreadQuery<'_>,
    ) -> Result<AuthOutcome<ExternalReadThreadResponse>> {
        Self::run_verified_read(
            core,
            q.caller,
            q.share_id,
            q.min_share_set_version,
            |env| {
                if let Err(r) = env.check_read(q.caller, q.thread_id, q.min_share_set_version)? {
                    return Ok(Err(r));
                }
                let raw = env.store.read_thread_with_scope(
                    "",
                    true,
                    ReadThread {
                        id: Some(q.thread_id.to_owned()),
                        view: Some(q.view),
                        before: q.before,
                    },
                )?;
                Ok(Ok(project_external_read_thread(q.view, &raw)))
            },
            |env, mut projected| {
                if let Err(r) = env.check_read(q.caller, q.thread_id, q.min_share_set_version)? {
                    return Ok(Err(r));
                }
                let resp = match q.view {
                    ThreadView::Records => {
                        if let Some(thread) = projected.get_mut("thread") {
                            env.strip_uncovered_refs(q.caller, thread)?;
                        }
                        ExternalReadThreadResponse::Records(ExternalThreadRecords::from_projected(
                            q.share_id,
                            env.version,
                            projected,
                            EXTERNAL_PAYLOAD_BUDGET_BYTES,
                        )?)
                    }
                    ThreadView::State => {
                        env.filter_state_children(q.caller, &mut projected)?;
                        ExternalReadThreadResponse::State(ExternalThreadState::from_projected(
                            q.share_id,
                            env.version,
                            projected,
                            EXTERNAL_PAYLOAD_BUDGET_BYTES,
                        )?)
                    }
                    ThreadView::Transcript => ExternalReadThreadResponse::Transcript(
                        ExternalTranscriptPage::from_projected(
                            q.share_id,
                            env.version,
                            &projected,
                            EXTERNAL_PAYLOAD_BUDGET_BYTES,
                        )?,
                    ),
                };
                Ok(Ok(resp))
            },
        )
    }

    pub fn list_warp_threads(
        &self,
        core: &Core,
        caller: &ExternalCallerIdentity,
        share_id: &str,
        min_ver: Option<i64>,
    ) -> Result<AuthOutcome<ExternalWarpThreads>> {
        Self::run_verified_read(
            core,
            caller,
            share_id,
            min_ver,
            |env| {
                let mut ids = Vec::new();
                for t in env.store.threads()? {
                    if env.check_read(caller, &t.id, min_ver)?.is_ok() {
                        ids.push(t.id);
                    }
                }
                Ok(Ok(ids))
            },
            |env, ids| {
                let mut verified = Vec::with_capacity(ids.len());
                let mut visible_ids = BTreeSet::new();
                for tid in ids {
                    if let Ok(a) = env.check_read(caller, &tid, min_ver)? {
                        visible_ids.insert(a.thread.id.clone());
                        verified.push(a);
                    }
                }
                let threads = verified
                    .into_iter()
                    .map(|a| {
                        let perm = effective_permission(&a.share, &a.thread);
                        let parent = a.thread.parent.clone().filter(|p| visible_ids.contains(p));
                        let warp = visible_warp(&a.share, a.thread.warp.as_deref());
                        ExternalThreadSummary::from_thread(&a.thread, parent, warp, perm)
                    })
                    .collect();
                Ok(Ok(ExternalWarpThreads {
                    version: EXTERNAL_DTO_VERSION,
                    share_id: env.share.id.clone(),
                    share_set_version: env.version,
                    target_kind: env.share.target_kind,
                    target_id: env.share.target_id.clone(),
                    truncated: false,
                    threads,
                }
                .bounded(EXTERNAL_PAYLOAD_BUDGET_BYTES)?))
            },
        )
    }

    /// Reads one brief owned by a thread covered by `share_id`, filtering to
    /// authorized briefs BEFORE checking prefix ambiguity and re-checking live
    /// brief existence post-snapshot.
    pub fn read_brief(
        &self,
        core: &Core,
        caller: &ExternalCallerIdentity,
        share_id: &str,
        raw_brief_id: &str,
        min_ver: Option<i64>,
    ) -> Result<AuthOutcome<Option<ExternalBrief>>> {
        let brief_id = raw_brief_id
            .trim()
            .strip_prefix("brief:")
            .unwrap_or(raw_brief_id.trim())
            .trim()
            .to_owned();
        if brief_id.is_empty() {
            return Ok(Ok(None));
        }
        Self::run_verified_read(
            core,
            caller,
            share_id,
            min_ver,
            |env| {
                let mut exact = None;
                let mut prefixes = Vec::new();
                for item in env.store.plans_matching(&brief_id)? {
                    if item["kind"].as_str() != Some("brief")
                        || item["trashed"].as_bool() == Some(true)
                    {
                        continue;
                    }
                    let Some(owner) = item["threadId"].as_str() else {
                        continue;
                    };
                    if env.check_read(caller, owner, min_ver)?.is_err() {
                        continue;
                    }
                    if item["id"]
                        .as_str()
                        .is_some_and(|c| c.eq_ignore_ascii_case(&brief_id))
                    {
                        exact = Some((owner.to_owned(), item));
                        break;
                    }
                    if is_id_prefix(&brief_id) {
                        prefixes.push((owner.to_owned(), item));
                    }
                }
                Ok(Ok(exact.or_else(|| {
                    (prefixes.len() == 1).then(|| prefixes.pop().unwrap())
                })))
            },
            |env, chosen| {
                let Some((owner, artifact)) = chosen else {
                    return Ok(Ok(None));
                };
                if let Err(r) = env.check_read(caller, &owner, min_ver)? {
                    return Ok(Err(r));
                }
                // Re-check post-snapshot that the brief itself was not trashed or deleted.
                let Some(art_id) = artifact["id"].as_str() else {
                    return Ok(Ok(None));
                };
                let still_live = env.store.plans_matching(art_id)?.into_iter().any(|item| {
                    item["id"].as_str() == Some(art_id)
                        && item["kind"].as_str() == Some("brief")
                        && item["trashed"].as_bool() != Some(true)
                });
                if !still_live {
                    return Ok(Ok(None));
                }
                Ok(Ok(Some(ExternalBrief::from_artifact(
                    share_id,
                    env.version,
                    &artifact,
                    EXTERNAL_PAYLOAD_BUDGET_BYTES,
                )?)))
            },
        )
    }

    pub fn list_grants_for_caller(
        &self,
        core: &Core,
        caller: &ExternalCallerIdentity,
    ) -> Result<AuthOutcome<ExternalGrantsList>> {
        let (_, db) = match Self::open_read_pair(core)? {
            Ok(pair) => pair,
            Err(AuthDenyReason::ShareNotFound) => {
                return Ok(Ok(ExternalGrantsList {
                    version: EXTERNAL_DTO_VERSION,
                    share_set_version: 0,
                    truncated: false,
                    grants: Vec::new(),
                }));
            }
            Err(r) => return Ok(Err(r)),
        };
        let reader = core.state.reader.lock();
        let (pre_ver, candidates) = {
            let ver = caller_version(&db, caller)?;
            let mut ids = Vec::new();
            for share in db.list_shares()? {
                if share_admits_caller(&share, caller) {
                    ids.push(share.id);
                }
            }
            #[cfg(test)]
            run_test_external_read_mid_tx_hook(&core.state.host);
            (ver, ids)
        };
        // Post-snapshot committed re-check on both DBs and live config.
        let (fresh_cfg, fresh_db) = match Self::open_read_pair(core)? {
            Ok(pair) => pair,
            Err(AuthDenyReason::ShareNotFound) => {
                return Ok(Ok(ExternalGrantsList {
                    version: EXTERNAL_DTO_VERSION,
                    share_set_version: pre_ver,
                    truncated: false,
                    grants: Vec::new(),
                }));
            }
            Err(r) => return Ok(Err(r)),
        };
        let share_set_version = caller_version(&fresh_db, caller)?.max(pre_ver);
        let mut grants = Vec::new();
        let hosted_stale = fresh_db.directory_policy_freshness_error()?.is_some();
        for sid in candidates {
            let Some(share) = fresh_db.get_share(&sid)? else {
                continue;
            };
            if !share_admits_caller(&share, caller)
                || (share.audience_kind != AudienceKind::Peers && hosted_stale)
            {
                continue;
            }
            let title = match share.target_kind {
                ShareTargetKind::Thread => {
                    let q = ShareAccessRequest {
                        caller,
                        share_id: &share.id,
                        target_thread_id: &share.target_id,
                        mode: ExternalAccessMode::Read,
                        min_share_set_version: None,
                    };
                    match evaluate_share_access(&reader, &fresh_db, &fresh_cfg, q)? {
                        Ok(a) => a.thread.title,
                        Err(_) => continue,
                    }
                }
                ShareTargetKind::Warp => match reader.warp(&share.target_id) {
                    Ok(w) if w.shared_host.is_none() => w.name,
                    _ => continue,
                },
            };
            grants.push(ExternalGrantSummary {
                share_id: share.id,
                target_kind: share.target_kind,
                target_id: share.target_id,
                title,
                permission: share.permission,
                writes_paused: share.writes_paused,
                version: share.version,
                host_ids: share.host_ids,
            });
        }
        Ok(Ok(ExternalGrantsList {
            version: EXTERNAL_DTO_VERSION,
            share_set_version,
            truncated: false,
            grants,
        }
        .bounded(EXTERNAL_PAYLOAD_BUDGET_BYTES)?))
    }
}
