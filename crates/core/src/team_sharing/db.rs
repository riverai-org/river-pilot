//! Sidecar SQLite store (`<root>/team-sharing.sqlite`) for core team sharing.
//! Disjoint from `threads.sqlite` and downstream `team.sqlite`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, ToSql, Transaction, TransactionBehavior, params,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tracing::warn;
use uuid::Uuid;

pub const DB_FILE: &str = "team-sharing.sqlite";
pub const SCHEMA_VERSION: i64 = 2;
/// Rollback fence version raised ONLY while a local-history clear has a pending
/// server-side host clear (`META_PENDING_HOST_CLEAR_SEQ > 0`), preventing pre-3b-2c-3b
/// binaries (`SCHEMA_VERSION = 2`) from opening the DB and bypassing the clear.
/// Lowered atomically back to [`SCHEMA_VERSION`] once the coordinator confirms the clear.
pub const HOST_CLEAR_FENCE_SCHEMA_VERSION: i64 = 3;
pub const DB_SIDECARS: [&str; 3] = [
    DB_FILE,
    "team-sharing.sqlite-wal",
    "team-sharing.sqlite-shm",
];

const META_SHARE_SET_VERSION: &str = "share_set_version";
const META_APPLIED_VERSION: &str = "applied_version";
const META_HOST_ID: &str = "host_id";
const META_DIRECTORY_OWNER: &str = "directory_owner";
const META_DIRECTORY_LAST_SYNC_MS: &str = "directory_last_sync_ms";
const META_HOST_CLEAR_SEQ: &str = "host_clear_seq";
const META_PENDING_HOST_CLEAR_SEQ: &str = "pending_host_clear_seq";
const PENDING_HOST_CLEAR_MSG: &str =
    "Hosted team sharing paused: clearing this computer's shares with the team directory.";

/// Maximum age of a reconciled hosted policy snapshot before cached hosted permissions
/// fail closed (15 minutes — matches the coordinator's 15-minute peer attestation JWT TTL
/// so cached permissions never outlive one attestation window when the coordinator is unreachable).
pub const HOSTED_POLICY_FRESHNESS_MS: i64 = 15 * 60 * 1_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS team_shares(id TEXT PRIMARY KEY,target_kind TEXT NOT NULL CHECK(target_kind IN ('thread','warp')),target_id TEXT NOT NULL,host_ids_json TEXT NOT NULL,audience_kind TEXT NOT NULL CHECK(audience_kind IN ('org','emails','peers')),permission TEXT NOT NULL CHECK(permission IN ('read','write')),writes_paused INTEGER NOT NULL DEFAULT 0 CHECK(writes_paused IN (0,1)),version INTEGER NOT NULL,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,UNIQUE(target_kind,target_id));
CREATE TABLE IF NOT EXISTS team_share_acl(share_id TEXT NOT NULL REFERENCES team_shares(id) ON DELETE CASCADE,recipient_kind TEXT NOT NULL CHECK(recipient_kind IN ('email','peer')),recipient_id TEXT NOT NULL,PRIMARY KEY(share_id,recipient_kind,recipient_id));
CREATE INDEX IF NOT EXISTS team_share_acl_recipient ON team_share_acl(recipient_kind,recipient_id);
CREATE TABLE IF NOT EXISTS team_share_revocations(target_kind TEXT NOT NULL CHECK(target_kind IN ('thread','warp')),target_id TEXT NOT NULL,revoked_version INTEGER NOT NULL,revoked_at_ms INTEGER NOT NULL,PRIMARY KEY(target_kind,target_id));
CREATE TABLE IF NOT EXISTS team_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS remote_routes(namespace TEXT NOT NULL,root_share_id TEXT NOT NULL,version INTEGER NOT NULL,object_kind TEXT NOT NULL,object_id TEXT NOT NULL,owner_id TEXT NOT NULL,host_id TEXT NOT NULL,expires_at_ms INTEGER NOT NULL,PRIMARY KEY(namespace,root_share_id,object_kind,object_id));
CREATE INDEX IF NOT EXISTS remote_routes_object ON remote_routes(object_kind,object_id);
CREATE INDEX IF NOT EXISTS remote_routes_expires ON remote_routes(expires_at_ms);
CREATE TABLE IF NOT EXISTS remote_request_routes(request_id TEXT PRIMARY KEY,peer_id TEXT NOT NULL,caller_thread_id TEXT NOT NULL,share_id TEXT NOT NULL,deadline_ms INTEGER NOT NULL,state TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS remote_request_routes_caller ON remote_request_routes(caller_thread_id);
CREATE INDEX IF NOT EXISTS remote_request_routes_share ON remote_request_routes(share_id);
CREATE TABLE IF NOT EXISTS team_reply_outbox(request_id TEXT PRIMARY KEY,peer_id TEXT NOT NULL,payload_json TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,next_retry_ms INTEGER NOT NULL,deadline_ms INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS team_reply_outbox_retry ON team_reply_outbox(next_retry_ms);
CREATE TABLE IF NOT EXISTS share_activity(share_id TEXT PRIMARY KEY,last_read_at_ms INTEGER,last_request_at_ms INTEGER,last_request_peer TEXT);
CREATE TABLE IF NOT EXISTS directory_share_versions(target_kind TEXT NOT NULL CHECK(target_kind IN ('thread','warp')),target_id TEXT NOT NULL,remote_share_id TEXT NOT NULL DEFAULT '',remote_version INTEGER NOT NULL DEFAULT 0,policy_version INTEGER NOT NULL DEFAULT 0,applied_remote_version INTEGER NOT NULL DEFAULT 0,revoked_remote_version INTEGER NOT NULL DEFAULT 0,applied_revoked_version INTEGER NOT NULL DEFAULT 0,local_pending INTEGER NOT NULL DEFAULT 0,pending_kind TEXT NOT NULL DEFAULT '',pending_gen INTEGER NOT NULL DEFAULT 0,pending_expected_version INTEGER,pending_observed_version INTEGER NOT NULL DEFAULT 0,ever_published INTEGER NOT NULL DEFAULT 0,cleared_unconfirmed_revoke INTEGER NOT NULL DEFAULT 0,synced_local_version INTEGER NOT NULL DEFAULT 0,policy_digest TEXT NOT NULL DEFAULT '',pending_policy_digest TEXT NOT NULL DEFAULT '',PRIMARY KEY(target_kind,target_id));
CREATE TRIGGER IF NOT EXISTS dir_share_versions_clear_on_reset AFTER DELETE ON team_meta WHEN OLD.key='host_id' BEGIN DELETE FROM directory_share_versions; END;
CREATE TABLE IF NOT EXISTS hosted_peer_relays(peer_id TEXT PRIMARY KEY,relays_json TEXT NOT NULL,updated_at_ms INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS hosted_peer_relays_clear_on_reset AFTER DELETE ON team_meta WHEN OLD.key='host_id' BEGIN DELETE FROM hosted_peer_relays; END;
";

const STALE_SHARE: &str = "Team share changed or was revoked while awaiting approval";
pub(crate) type ExpVer<'a> = Option<Option<(&'a str, i64)>>;
type OptShare = Result<Option<TeamShare>>;

const SHARE_JSON_SQL: &str = "SELECT json_object('id',id,'targetKind',target_kind,'targetId',target_id,'hostIds',json(host_ids_json),'audienceKind',audience_kind,'permission',permission,'writesPaused',json(CASE WHEN writes_paused!=0 THEN 'true' ELSE 'false' END),'version',version,'createdAtMs',created_at_ms,'updatedAtMs',updated_at_ms,'acl',json((SELECT json_group_array(json_object('kind',recipient_kind,'id',recipient_id)) FROM team_share_acl WHERE share_id=team_shares.id))) FROM team_shares";

macro_rules! sql_enum {
    ($name:ident { $($(#[$meta:meta])* $variant:ident => $str:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$meta])* $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $str),+ } }
            pub fn parse(raw: &str) -> Result<Self> {
                match raw { $($str => Ok(Self::$variant),)+ other => bail!("Invalid {} {other:?}", stringify!($name)) }
            }
        }
    };
}

sql_enum!(ShareTargetKind { Thread => "thread", Warp => "warp" });
sql_enum!(AudienceKind { #[serde(alias = "company")] Org => "org", Emails => "emails", Peers => "peers" });
sql_enum!(SharePermission { Read => "read", Write => "write" });
sql_enum!(RecipientKind { Email => "email", Peer => "peer" });

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct AclRecipient {
    pub kind: RecipientKind,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamShare {
    pub id: String,
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    pub host_ids: Vec<String>,
    pub audience_kind: AudienceKind,
    pub permission: SharePermission,
    pub writes_paused: bool,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub acl: Vec<AclRecipient>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertShareInput {
    pub id: Option<String>,
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    #[serde(default)]
    pub host_ids: Vec<String>,
    pub audience_kind: AudienceKind,
    #[serde(default = "default_share_read")]
    pub permission: SharePermission,
    #[serde(default)]
    pub writes_paused: bool,
    #[serde(default)]
    pub acl: Vec<AclRecipient>,
}

fn default_share_read() -> SharePermission {
    SharePermission::Read
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareRevocation {
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    pub revoked_version: i64,
    pub revoked_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRoute {
    pub namespace: String,
    pub root_share_id: String,
    pub version: i64,
    pub object_kind: String,
    pub object_id: String,
    pub owner_id: String,
    pub host_id: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRequestRoute {
    pub request_id: String,
    pub peer_id: String,
    pub caller_thread_id: String,
    pub share_id: String,
    pub deadline_ms: i64,
    pub state: String,
}

#[derive(Clone, Debug)]
pub struct ShareMemberRouteSync<'a> {
    pub namespace: &'a str,
    pub root_share_id: &'a str,
    pub root_thread_id: Option<&'a str>,
    pub routes: &'a [RemoteRoute],
    pub allowed_hosts: &'a [String],
    pub min_version: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamReplyOutboxEntry {
    pub request_id: String,
    pub peer_id: String,
    pub payload_json: String,
    pub attempts: i64,
    pub next_retry_ms: i64,
    pub deadline_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareActivity {
    pub share_id: String,
    pub last_read_at_ms: Option<i64>,
    pub last_request_at_ms: Option<i64>,
    pub last_request_peer: Option<String>,
}

pub struct TeamSharingDb {
    conn: Connection,
}

pub fn db_path(root: &Path) -> PathBuf {
    root.join(DB_FILE)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn open_conn(path: &Path, flags: OpenFlags) -> Result<Connection> {
    open_conn_with_max(path, flags, HOST_CLEAR_FENCE_SCHEMA_VERSION)
}

fn open_conn_with_max(path: &Path, flags: OpenFlags, max_ver: i64) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(ver <= max_ver, "Unsupported team-sharing DB v{ver}");
    if !flags.contains(OpenFlags::SQLITE_OPEN_READ_ONLY) {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;",
        )?;
        conn.execute_batch(SCHEMA)?;
        if ver < SCHEMA_VERSION {
            conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
        }
    }
    Ok(conn)
}

fn query_json<T: DeserializeOwned>(
    conn: &Connection,
    sql: &str,
    args: &[&dyn ToSql],
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare(sql)?;
    let rows: Vec<String> = stmt
        .query_map(args, |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|raw| Ok(serde_json::from_str(&raw)?))
        .collect()
}

fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM team_meta WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}

fn write_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO team_meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

// Confirmed remote state is defined strictly from server-confirmed fields
// (`applied_version`, `remote_version`, `revoked_remote_version`, `remote_share_id`),
// never from local intent (`ever_published`) or inbound side effects (`hosted_peer_relays`).
fn owner_block_reason_conn(conn: &Connection, current_sub: Option<&str>) -> Result<Option<String>> {
    if let Some(prev) = read_meta(conn, META_DIRECTORY_OWNER)?
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok((current_sub != Some(prev)).then(|| {
            if read_meta_i64(conn, META_PENDING_HOST_CLEAR_SEQ).unwrap_or(0) > 0 {
                "Hosted team sharing stopped: signed in with a different account while a previous account's host clear is pending. Sign back in with the original account or run a full reset.".into()
            } else {
                "Hosted team sharing stopped: signed in with a different account. Sign back in with the original account or clear local team history.".into()
            }
        }));
    }
    let has_tbl: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='directory_share_versions')",
        [],
        |r| r.get(0),
    )?;
    let pending_clear = read_meta_i64(conn, META_PENDING_HOST_CLEAR_SEQ)? > 0;
    let confirmed = pending_clear
        || read_meta_i64(conn, META_APPLIED_VERSION)? > 0
        || (has_tbl
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM directory_share_versions WHERE remote_version>0 OR revoked_remote_version>0 OR remote_share_id!='')",
                [],
                |r| r.get(0),
            )?);
    Ok(confirmed.then(|| {
        if pending_clear {
            "Hosted team sharing stopped: original account binding is missing while a host clear is pending. Run a full reset.".into()
        } else {
            "Hosted team sharing stopped: missing account binding for synced directory state.".into()
        }
    }))
}

fn check_bind_owner_tx(tx: &Transaction<'_>, owner: &str, bind: bool) -> Result<()> {
    let owner = owner.trim();
    ensure!(
        !owner.is_empty() && !owner.chars().any(char::is_control),
        "Invalid team directory account subject"
    );
    if let Some(msg) = owner_block_reason_conn(tx, Some(owner))? {
        anyhow::bail!("{msg}");
    }
    let has_owner = read_meta(tx, META_DIRECTORY_OWNER)?
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if bind && !has_owner {
        write_meta(tx, META_DIRECTORY_OWNER, owner)?;
    }
    Ok(())
}

fn insert_routes_conn(conn: &Connection, routes: &[RemoteRoute]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO remote_routes(namespace,root_share_id,version,object_kind,object_id,owner_id,host_id,expires_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
    )?;
    for r in routes {
        stmt.execute(params![
            &r.namespace,
            &r.root_share_id,
            r.version,
            &r.object_kind,
            &r.object_id,
            &r.owner_id,
            &r.host_id,
            r.expires_at_ms
        ])?;
    }
    Ok(())
}

fn bump_version(conn: &Connection) -> Result<i64> {
    let max_existing: i64 = conn.query_row(
        "SELECT max(coalesce((SELECT max(version) FROM team_shares),0), coalesce((SELECT max(revoked_version) FROM team_share_revocations),0))",
        [],
        |r| r.get(0),
    )?;
    let meta = read_meta(conn, META_SHARE_SET_VERSION)?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let next = meta.max(max_existing).saturating_add(1);
    write_meta(conn, META_SHARE_SET_VERSION, &next.to_string())?;
    Ok(next)
}

fn normalize_acl(audience: AudienceKind, raw: Vec<AclRecipient>) -> Result<Vec<AclRecipient>> {
    let mut out = BTreeSet::new();
    for entry in raw {
        let id = match entry.kind {
            RecipientKind::Email => entry.id.trim().to_ascii_lowercase(),
            RecipientKind::Peer => entry.id.trim().to_owned(),
        };
        let valid = !id.is_empty()
            && !id.chars().any(char::is_whitespace)
            && (entry.kind == RecipientKind::Peer || id.contains('@'));
        ensure!(valid, "Invalid team share recipient {:?}", entry.id);
        ensure!(
            matches!(
                (audience, entry.kind),
                (AudienceKind::Emails, RecipientKind::Email)
                    | (AudienceKind::Peers, RecipientKind::Peer)
            ),
            "ACL kind {:?} incompatible with audience {:?}",
            entry.kind,
            audience
        );
        out.insert(AclRecipient {
            kind: entry.kind,
            id,
        });
    }
    ensure!(
        audience == AudienceKind::Org || !out.is_empty(),
        "Audience {audience:?} requires at least one ACL recipient"
    );
    Ok(out.into_iter().collect())
}

pub(crate) fn normalize_host_ids(raw: Vec<String>) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for id in raw {
        let trimmed = id.trim().to_owned();
        ensure!(
            !trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace),
            "Invalid team share host_id {id:?}"
        );
        if seen.insert(trimmed.clone()) {
            out.push(trimmed);
        }
    }
    ensure!(!out.is_empty(), "Team share requires at least one host_id");
    Ok(out)
}

pub(crate) fn remove_sidecars(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let owned = crate::reset_fs::Owned::resolve(root, crate::reset_fs::home().as_deref())?;
    for name in DB_SIDECARS {
        crate::reset_fs::remove_owned(&owned, &root.join(name))?;
    }
    Ok(())
}

/// Removes stale `<root>/team-sharing.sqlite` if its recorded `host_id` differs.
/// Opens read-only so startup never mutates an off-by-default sidecar.
pub fn reconcile_host_identity(root: &Path, host_id: &str) -> Result<bool> {
    let _g = super::rpcs::lock_share_mutations();
    reconcile_host_identity_unlocked(root, host_id)
}

fn reconcile_host_identity_unlocked(root: &Path, host_id: &str) -> Result<bool> {
    let peers_wiped = super::reconcile_peers_host_identity(root, host_id)?;
    let path = db_path(root);
    if !path.exists() {
        return Ok(peers_wiped);
    }
    let mismatch = {
        let conn = open_conn(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let has_meta: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_meta')",
            [],
            |r| r.get(0),
        )?;
        has_meta && read_meta(&conn, META_HOST_ID)?.is_some_and(|recorded| recorded != host_id)
    };
    if mismatch {
        remove_sidecars(root)?;
        super::sync_active_shares_fence_at(root)?;
        return Ok(true);
    }
    Ok(peers_wiped)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectorySnapshotShare {
    pub id: String,
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    pub host_ids: Vec<String>,
    pub audience_kind: AudienceKind,
    pub emails: Vec<String>,
    pub permission: SharePermission,
    pub writes_paused: bool,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectorySnapshotRevocation {
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    pub revoked_version: i64,
    pub revoked_at_ms: i64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDirectorySync {
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    pub remote_share_id: String,
    pub pending_kind: String,
    pub expected_version: Option<i64>,
    pub pending_gen: i64,
}

const PENDING_JSON_SQL: &str = "SELECT json_object('targetKind',target_kind,'targetId',target_id,'remoteShareId',remote_share_id,'pendingKind',pending_kind,'expectedVersion',pending_expected_version,'pendingGen',pending_gen) FROM directory_share_versions WHERE local_pending=1";

pub struct AppliedDirectorySnapshot {
    pub share_set_version: i64,
    pub revoked_share_ids: Vec<String>,
    pub updated_share_ids: Vec<String>,
    pub revoked_pending_targets: Vec<(ShareTargetKind, String)>,
    pub changed: bool,
}

#[derive(Default, Deserialize)]
struct DirVerRow {
    rid: String,
    rv: i64,
    policy_rv: i64,
    applied_rv: i64,
    rev: i64,
    applied_rev: i64,
    pending: i64,
    kind: String,
    pgen: i64,
    exp_ver: Option<i64>,
    observed_ver: i64,
    ever_pub: i64,
    cleared_unconfirmed_revoke: i64,
    synced_lv: i64,
    policy_digest: String,
    pending_digest: String,
}

fn parse_pending_digests(raw: &str) -> BTreeMap<i64, String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn push_pending_digest(raw: &str, pgen: i64, digest: &str) -> String {
    let mut map = parse_pending_digests(raw);
    map.insert(pgen, digest.to_owned());
    while map.len() > 16 {
        if let Some(&oldest) = map.keys().next() {
            map.remove(&oldest);
        }
    }
    serde_json::to_string(&map).unwrap_or_default()
}

fn share_policy_digest(
    aud: AudienceKind,
    perm: SharePermission,
    hosts: &[String],
    emails: &[String],
) -> String {
    let h: BTreeSet<&str> = hosts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let e: BTreeSet<String> = if aud == AudienceKind::Emails {
        emails
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        BTreeSet::new()
    };
    hex::encode(Sha256::digest(
        serde_json::to_vec(&(aud.as_str(), perm.as_str(), h, e)).unwrap_or_default(),
    ))
}

fn local_share_policy_digest_tx(
    tx: &Transaction<'_>,
    kind: &str,
    tid: &str,
) -> Result<Option<String>> {
    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT id,audience_kind,permission,host_ids_json FROM team_shares WHERE target_kind=?1 AND target_id=?2 AND audience_kind!='peers'",
            params![kind, tid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((sid, aud_s, perm_s, hosts_json)) = row else {
        return Ok(None);
    };
    let (aud, perm) = (
        AudienceKind::parse(&aud_s)?,
        SharePermission::parse(&perm_s)?,
    );
    let hosts: Vec<String> = serde_json::from_str(&hosts_json).unwrap_or_default();
    let emails: Vec<String> = if aud == AudienceKind::Emails {
        tx.prepare(
            "SELECT recipient_id FROM team_share_acl WHERE share_id=?1 AND recipient_kind='email'",
        )?
        .query_map([&sid], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?
    } else {
        Vec::new()
    };
    Ok(Some(share_policy_digest(aud, perm, &hosts, &emails)))
}

fn read_dir_ver(tx: &Transaction<'_>, kind: &str, tid: &str) -> Result<Option<DirVerRow>> {
    const Q: &str = "SELECT json_object('rid',remote_share_id,'rv',remote_version,'policy_rv',policy_version,'applied_rv',applied_remote_version,'rev',revoked_remote_version,'applied_rev',applied_revoked_version,'pending',local_pending,'kind',pending_kind,'pgen',pending_gen,'exp_ver',pending_expected_version,'observed_ver',pending_observed_version,'ever_pub',ever_published,'cleared_unconfirmed_revoke',cleared_unconfirmed_revoke,'synced_lv',synced_local_version,'policy_digest',policy_digest,'pending_digest',pending_policy_digest) FROM directory_share_versions WHERE target_kind=?1 AND target_id=?2";
    Ok(query_json(tx, Q, &[&kind, &tid])?.pop())
}

fn read_meta_i64(conn: &Connection, key: &str) -> Result<i64> {
    Ok(read_meta(conn, key)?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0))
}

impl TeamSharingDb {
    pub fn open(root: &Path, host_id: &str) -> Result<Self> {
        ensure!(!host_id.trim().is_empty(), "host_id must not be empty");
        if let Err(err) = reconcile_host_identity_unlocked(root, host_id) {
            warn!(error = %format!("{err:#}"), "read-only host identity check failed; falling back to read-write check");
        }
        let path = db_path(root);
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conn = open_conn(&path, flags)?;
        if read_meta(&conn, META_HOST_ID)?.is_some_and(|recorded| recorded != host_id) {
            drop(conn);
            remove_sidecars(root)?;
            super::sync_active_shares_fence_at(root)?;
            conn = open_conn(&path, flags)?;
        }
        for name in DB_SIDECARS {
            let sidecar = root.join(name);
            if sidecar.exists()
                && let Err(err) = crate::iroh_key::exclude_from_backups(&sidecar)
            {
                warn!(path = %sidecar.display(), error = %format!("{err:#}"), "could not exclude team-sharing sidecar from backups");
            }
        }
        if read_meta(&conn, META_HOST_ID)?.is_none() {
            write_meta(&conn, META_HOST_ID, host_id)?;
        }
        Ok(Self { conn })
    }

    pub fn open_if_exists(root: &Path) -> Result<Option<Self>> {
        let path = db_path(root);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(Self {
            conn: open_conn(
                &path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?,
        }))
    }

    /// Opens an existing sidecar read-only (`SQLITE_OPEN_READ_ONLY`) so
    /// external read paths never take write locks or mutate WAL state.
    pub fn open_if_exists_read_only(root: &Path) -> Result<Option<Self>> {
        let path = db_path(root);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(Self {
            conn: open_conn(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?,
        }))
    }

    fn write_tx(&mut self) -> Result<Transaction<'_>> {
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    pub(crate) fn durable<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        #[cfg(target_os = "macos")]
        let _ = self.conn.pragma_update(None, "fullfsync", true);
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let q = "PRAGMA wal_checkpoint(TRUNCATE);";
        let r = f(self).and_then(|v| {
            self.conn.execute_batch(q)?;
            Ok(v)
        });
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        #[cfg(target_os = "macos")]
        let _ = self.conn.pragma_update(None, "fullfsync", false);
        r
    }

    fn query_one<T: DeserializeOwned>(&self, sql: &str, args: &[&dyn ToSql]) -> Result<Option<T>> {
        Ok(query_json(&self.conn, sql, args)?.pop())
    }

    pub fn host_id(&self) -> Result<Option<String>> {
        read_meta(&self.conn, META_HOST_ID)
    }

    pub fn share_set_version(&self) -> Result<i64> {
        read_meta_i64(&self.conn, META_SHARE_SET_VERSION)
    }

    pub fn applied_version(&self) -> Result<i64> {
        read_meta_i64(&self.conn, META_APPLIED_VERSION)
    }

    pub fn set_applied_version(&mut self, version: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO team_meta(key, value) VALUES(?1, CAST(?2 AS TEXT))
             ON CONFLICT(key) DO UPDATE SET value = CAST(max(CAST(value AS INTEGER), ?2) AS TEXT)",
            params![META_APPLIED_VERSION, version],
        )?;
        Ok(())
    }

    pub fn has_any_shares(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM team_shares)", [], |r| r.get(0))?)
    }

    /// Returns a plain user-facing reason if hosted directory access must fail closed for
    /// `current_sub`, or `None` when unbound-safe or owned by `current_sub`.
    pub fn directory_owner_block_reason(
        &self,
        current_sub: Option<&str>,
    ) -> Result<Option<String>> {
        owner_block_reason_conn(&self.conn, current_sub)
    }

    pub fn directory_last_sync_ms(&self) -> Result<i64> {
        read_meta_i64(&self.conn, META_DIRECTORY_LAST_SYNC_MS)
    }

    /// Returns a plain user-facing reason if owner-bound cached hosted permissions are older
    /// than [`HOSTED_POLICY_FRESHNESS_MS`] or a server-side host clear is still pending, so
    /// cached permissions fail closed until the clear finishes and policy refreshes.
    pub fn directory_policy_freshness_error(&self) -> Result<Option<String>> {
        if let Some(reason) = self.pending_host_clear_error()? {
            return Ok(Some(reason));
        }
        let bound = read_meta(&self.conn, META_DIRECTORY_OWNER)?
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !bound {
            return Ok(None);
        }
        let last_sync = read_meta_i64(&self.conn, META_DIRECTORY_LAST_SYNC_MS)?;
        let stale =
            last_sync <= 0 || now_ms().saturating_sub(last_sync) > HOSTED_POLICY_FRESHNESS_MS;
        Ok(stale.then(|| {
            "Hosted team sharing paused: cached permissions expired. Sync with the team directory to refresh.".into()
        }))
    }

    pub fn pending_host_clear(&self) -> Result<Option<(String, i64)>> {
        let seq = read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)?;
        if seq <= 0 {
            return Ok(None);
        }
        let host = read_meta(&self.conn, META_HOST_ID)?
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .context("Pending host clear is missing host_id")?;
        Ok(Some((host, seq)))
    }

    pub fn pending_host_clear_error(&self) -> Result<Option<String>> {
        Ok(
            (read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)? > 0)
                .then(|| PENDING_HOST_CLEAR_MSG.to_owned()),
        )
    }

    /// True whenever `threads.sqlite`'s active-share rollback fence (`user_version = 8`) must
    /// stay armed — either active shares exist OR a server-side host clear is still pending, so
    /// older pre-team-sharing binaries (which check only `threads.sqlite` `user_version`) cannot
    /// open the store and wipe `team_meta` before the clear finishes.
    pub fn requires_active_share_fence(&self) -> Result<bool> {
        Ok(self.has_any_shares()? || read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)? > 0)
    }

    /// True if `clear_history_preserving_identity` will arm a pending server-side host clear,
    /// so callers can durably raise `threads.sqlite`'s `user_version = 8` rollback fence BEFORE
    /// committing the pending clear to `team-sharing.sqlite`.
    pub fn needs_server_clear(&self) -> Result<bool> {
        let prev_owner = read_meta(&self.conn, META_DIRECTORY_OWNER)?
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let has_tbl: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='directory_share_versions')",
            [],
            |r| r.get(0),
        )?;
        let had_server_state: bool = has_tbl
            && self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM directory_share_versions \
                 WHERE remote_version > 0 OR revoked_remote_version > 0 OR remote_share_id != '' OR ever_published != 0)",
                [],
                |r| r.get(0),
            )?;
        let prev_applied = read_meta_i64(&self.conn, META_APPLIED_VERSION)?;
        let prev_pending = read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)?;
        Ok(prev_owner.is_some() || prev_applied > 0 || had_server_state || prev_pending > 0)
    }

    /// Returns `(host_id, clear_seq)` if this DB has ever used hosted directory sharing and needs
    /// a best-effort server-side clear before `Scope::Everything` revokes OAuth sessions.
    pub fn reset_host_clear_target(&self) -> Result<Option<(String, i64)>> {
        if !self.needs_server_clear()? {
            return Ok(None);
        }
        let Some(host) = read_meta(&self.conn, META_HOST_ID)?
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let prev_pending = read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)?;
        let prev_clear = read_meta_i64(&self.conn, META_HOST_CLEAR_SEQ)?;
        let seq = if prev_pending > 0 {
            prev_pending
        } else {
            prev_clear.saturating_add(1).max(1)
        };
        Ok(Some((host, seq)))
    }

    /// Advances an in-flight pending host clear watermark when the coordinator reports a higher
    /// `last_clear_seq` (e.g. after restoring an older local DB backup).
    pub fn advance_pending_host_clear_seq(
        &mut self,
        expected_seq: i64,
        next_seq: i64,
    ) -> Result<bool> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let cur = read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)?;
            if cur != expected_seq || next_seq <= expected_seq {
                return Ok(false);
            }
            let hi = read_meta_i64(&tx, META_HOST_CLEAR_SEQ)?.max(next_seq);
            write_meta(&tx, META_HOST_CLEAR_SEQ, &hi.to_string())?;
            write_meta(&tx, META_PENDING_HOST_CLEAR_SEQ, &next_seq.to_string())?;
            tx.execute_batch(&format!(
                "PRAGMA user_version={HOST_CLEAR_FENCE_SCHEMA_VERSION};"
            ))?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Atomically clears the pending host-clear marker and lowers the `user_version = 3` rollback
    /// fence back to [`SCHEMA_VERSION`] ONLY when `expected_seq` still matches the active pending
    /// clear (preserving any newer clear requested while the HTTP call was in flight).
    pub fn ack_host_clear(&mut self, expected_seq: i64, server_clear_seq: i64) -> Result<bool> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let cur = read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)?;
            if cur != expected_seq {
                return Ok(false);
            }
            let hi = read_meta_i64(&tx, META_HOST_CLEAR_SEQ)?
                .max(expected_seq)
                .max(server_clear_seq);
            write_meta(&tx, META_HOST_CLEAR_SEQ, &hi.to_string())?;
            tx.execute(
                "DELETE FROM team_meta WHERE key IN (?1,?2,?3)",
                params![
                    META_PENDING_HOST_CLEAR_SEQ,
                    META_APPLIED_VERSION,
                    META_DIRECTORY_LAST_SYNC_MS
                ],
            )?;
            let has_hosted: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM team_shares WHERE audience_kind!='peers') OR EXISTS(SELECT 1 FROM directory_share_versions)",
                [],
                |r| r.get(0),
            )?;
            if !has_hosted {
                tx.execute(
                    "DELETE FROM team_meta WHERE key=?1",
                    [META_DIRECTORY_OWNER],
                )?;
            }
            tx.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
            tx.commit()?;
            Ok(true)
        })
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Opens an existing DB enforcing an explicit maximum schema version (used by rollback tests
    /// to simulate a pre-3b-2c-3b binary whose `SCHEMA_VERSION` is 2).
    pub fn open_if_exists_with_max_schema(
        root: &Path,
        read_only: bool,
        max_ver: i64,
    ) -> Result<Option<Self>> {
        let path = db_path(root);
        if !path.exists() {
            return Ok(None);
        }
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
        };
        let conn = open_conn_with_max(&path, flags, max_ver)?;
        Ok(Some(Self { conn }))
    }

    /// Verifies (and optionally binds) `team_meta['directory_owner']` inside `team-sharing.sqlite`.
    pub fn check_or_bind_directory_owner(&mut self, owner: &str, bind: bool) -> Result<()> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            check_bind_owner_tx(&tx, owner, bind)?;
            tx.commit()?;
            Ok(())
        })
    }

    fn query_shares(&self, sql: &str, args: &[&dyn ToSql]) -> Result<Vec<TeamShare>> {
        let mut shares: Vec<TeamShare> = query_json(&self.conn, sql, args)?;
        for share in &mut shares {
            share.acl.sort();
        }
        Ok(shares)
    }

    pub fn get_share(&self, share_id: &str) -> Result<Option<TeamShare>> {
        Ok(self
            .query_shares(&format!("{SHARE_JSON_SQL} WHERE id=?1"), &[&share_id])?
            .pop())
    }

    pub fn get_share_by_target(
        &self,
        kind: ShareTargetKind,
        target_id: &str,
    ) -> Result<Option<TeamShare>> {
        let k = kind.as_str();
        Ok(self
            .query_shares(
                &format!("{SHARE_JSON_SQL} WHERE target_kind=?1 AND target_id=?2"),
                &[&k, &target_id],
            )?
            .pop())
    }

    pub fn list_shares(&self) -> Result<Vec<TeamShare>> {
        self.query_shares(
            &format!("{SHARE_JSON_SQL} ORDER BY created_at_ms ASC, id ASC"),
            &[],
        )
    }

    pub fn upsert_share(&mut self, input: UpsertShareInput) -> Result<TeamShare> {
        self.upsert_if(input, None)
    }
    pub(crate) fn upsert_if(&mut self, i: UpsertShareInput, exp: ExpVer<'_>) -> Result<TeamShare> {
        let target_id = i.target_id.trim().to_owned();
        ensure!(!target_id.is_empty(), "target_id must not be empty");
        let host_ids = normalize_host_ids(i.host_ids)?;
        let host_ids_json = serde_json::to_string(&host_ids)?;
        let acl = normalize_acl(i.audience_kind, i.acl)?;
        let (now, tx) = (now_ms(), self.write_tx()?);
        if i.audience_kind != AudienceKind::Peers
            && read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)? > 0
        {
            bail!("{PENDING_HOST_CLEAR_MSG}");
        }
        let q = "SELECT id,version,created_at_ms,audience_kind FROM team_shares WHERE target_kind=?1 AND target_id=?2";
        let cur: Option<(String, i64, i64, String)> = tx
            .query_row(q, params![i.target_kind.as_str(), &target_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        if let Some(exp) = exp {
            let got = cur.as_ref().map(|(id, v, _, _)| (id.as_str(), *v));
            ensure!(got == exp, "{STALE_SHARE}");
        }
        let prev_non_peers = cur
            .as_ref()
            .filter(|(_, _, _, aud)| aud != "peers")
            .map(|(id, _, _, _)| id.clone());
        let def = || (i.id.unwrap_or_else(|| Uuid::new_v4().to_string()), now);
        let (id, created_at_ms) = cur.map(|(id, _, ts, _)| (id, ts)).unwrap_or_else(def);
        let version = bump_version(&tx)?;
        tx.execute(
            "INSERT INTO team_shares(id,target_kind,target_id,host_ids_json,audience_kind,permission,writes_paused,version,created_at_ms,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(target_kind,target_id) DO UPDATE SET host_ids_json=excluded.host_ids_json,audience_kind=excluded.audience_kind,permission=excluded.permission,writes_paused=excluded.writes_paused,version=excluded.version,updated_at_ms=excluded.updated_at_ms",
            params![&id, i.target_kind.as_str(), &target_id, &host_ids_json, i.audience_kind.as_str(), i.permission.as_str(), i64::from(i.writes_paused), version, created_at_ms, now],
        )?;
        tx.execute("DELETE FROM team_share_acl WHERE share_id=?1", [&id])?;
        let acl_q =
            "INSERT INTO team_share_acl(share_id,recipient_kind,recipient_id) VALUES(?1,?2,?3)";
        for r in &acl {
            tx.execute(acl_q, params![&id, r.kind.as_str(), &r.id])?;
        }
        let del_r = "DELETE FROM team_share_revocations WHERE target_kind=?1 AND target_id=?2";
        tx.execute(del_r, params![i.target_kind.as_str(), &target_id])?;
        let (op, has_prev) = if i.audience_kind == AudienceKind::Peers {
            ("revoke", prev_non_peers.is_some())
        } else {
            ("upsert", false)
        };
        if op == "upsert" || has_prev {
            Self::mark_dir_pending_tx(
                &tx,
                (i.target_kind.as_str(), &target_id),
                op,
                None,
                version,
                None,
            )?;
        }
        tx.commit()?;
        self.get_share(&id)?.context("upserted team share missing")
    }

    pub fn set_writes_paused(&mut self, share_id: &str, paused: bool) -> Result<Option<TeamShare>> {
        self.pause_if(share_id, paused, None)
    }
    pub(crate) fn pause_if(&mut self, id: &str, p: bool, exp: Option<i64>) -> OptShare {
        let tx = self.write_tx()?;
        let cur: Option<(i64, String, String, String)> = tx
            .query_row(
                "SELECT version,target_kind,target_id,audience_kind FROM team_shares WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        ensure!(
            exp.is_none_or(|e| cur.as_ref().map(|c| c.0) == Some(e)),
            "{STALE_SHARE}"
        );
        let Some((prev_ver, tk, tid, aud)) = cur else {
            return Ok(None);
        };
        let ver = bump_version(&tx)?;
        let q = "UPDATE team_shares SET writes_paused=?2,version=?3,updated_at_ms=?4 WHERE id=?1";
        tx.execute(q, params![id, i64::from(p), ver, now_ms()])?;
        if aud != "peers" {
            Self::mark_dir_pending_tx(&tx, (&tk, &tid), "pause", None, ver, Some(prev_ver))?;
        }
        tx.commit()?;
        self.get_share(id)
    }

    fn record_local_revocation(
        tx: &Transaction<'_>,
        kind: &str,
        tid: &str,
        ver: i64,
        at: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO team_share_revocations(target_kind,target_id,revoked_version,revoked_at_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(target_kind,target_id) DO UPDATE SET revoked_version=MAX(revoked_version,excluded.revoked_version),revoked_at_ms=MAX(revoked_at_ms,excluded.revoked_at_ms)",
            params![kind, tid, ver, at],
        )?;
        Ok(())
    }

    fn mark_dir_pending_tx(
        tx: &Transaction<'_>,
        (kind, tid): (&str, &str),
        op_kind: &str,
        fallback_remote_id: Option<&str>,
        local_ver: i64,
        prev_local_ver: Option<i64>,
    ) -> Result<i64> {
        let cur = read_dir_ver(tx, kind, tid)?.unwrap_or_default();
        let next_gen = cur.pgen.saturating_add(1);
        let revoked_locally = op_kind == "revoke";
        let already_revoked_remotely = cur.rev >= cur.rv && cur.applied_rev >= cur.rev;
        if revoked_locally
            && cur.ever_pub == 0
            && cur.rid.is_empty()
            && fallback_remote_id.is_none()
            && already_revoked_remotely
        {
            tx.execute(
                "INSERT INTO directory_share_versions(target_kind,target_id,remote_share_id,remote_version,revoked_remote_version,local_pending,pending_kind,pending_gen,pending_expected_version,pending_observed_version,ever_published,synced_local_version,pending_policy_digest) VALUES(?1,?2,'',0,0,0,'',?3,NULL,0,0,?4,'') ON CONFLICT(target_kind,target_id) DO UPDATE SET remote_share_id='',local_pending=0,pending_kind='',pending_gen=excluded.pending_gen,pending_expected_version=NULL,pending_observed_version=0,ever_published=0,synced_local_version=excluded.synced_local_version,pending_policy_digest=''",
                params![kind, tid, next_gen, local_ver],
            )?;
            return Ok(next_gen);
        }
        let rollback_dirty = prev_local_ver.is_some_and(|pv| pv > cur.synced_lv);
        let next_kind = if op_kind == "pause"
            && ((cur.pending != 0 && cur.kind == "upsert") || rollback_dirty)
        {
            "upsert"
        } else {
            op_kind
        };
        let rid = if cur.rid.is_empty() {
            fallback_remote_id.unwrap_or("").to_owned()
        } else {
            cur.rid
        };
        let next_rev = if revoked_locally && cur.rv > 0 {
            cur.rev.max(cur.rv)
        } else {
            cur.rev
        };
        let observed_ver = cur.rv.max(cur.rev);
        let base_ver = if next_kind == "pause" {
            observed_ver
        } else {
            cur.policy_rv.max(cur.rev)
        };
        let exp_ver = (base_ver > 0).then_some(base_ver);
        let next_pdig = if next_kind == "revoke" {
            String::new()
        } else if next_kind == "upsert"
            && let Some(d) = local_share_policy_digest_tx(tx, kind, tid)?
        {
            push_pending_digest(&cur.pending_digest, next_gen, &d)
        } else {
            cur.pending_digest
        };
        tx.execute(
            "INSERT INTO directory_share_versions(target_kind,target_id,remote_share_id,remote_version,revoked_remote_version,local_pending,pending_kind,pending_gen,pending_expected_version,pending_observed_version,ever_published,cleared_unconfirmed_revoke,synced_local_version,pending_policy_digest) VALUES(?1,?2,?3,?4,?5,1,?6,?7,?8,?12,?9,0,?10,?11) ON CONFLICT(target_kind,target_id) DO UPDATE SET remote_share_id=excluded.remote_share_id,revoked_remote_version=MAX(revoked_remote_version,excluded.revoked_remote_version),local_pending=1,pending_kind=excluded.pending_kind,pending_gen=excluded.pending_gen,pending_expected_version=excluded.pending_expected_version,pending_observed_version=excluded.pending_observed_version,synced_local_version=excluded.synced_local_version,pending_policy_digest=excluded.pending_policy_digest",
            params![kind, tid, rid, cur.rv, next_rev, next_kind, next_gen, exp_ver, cur.ever_pub, local_ver, next_pdig, observed_ver],
        )?;
        Ok(next_gen)
    }

    fn revoke_row(tx: &Transaction<'_>, sid: &str, kind: &str, tid: &str) -> Result<(i64, i64)> {
        let aud: Option<String> = tx
            .query_row(
                "SELECT audience_kind FROM team_shares WHERE id=?1",
                [sid],
                |r| r.get(0),
            )
            .optional()?;
        let (ver, at) = (bump_version(tx)?, now_ms());
        tx.execute("DELETE FROM team_shares WHERE id=?1", [sid])?;
        tx.execute("DELETE FROM share_activity WHERE share_id=?1", [sid])?;
        Self::record_local_revocation(tx, kind, tid, ver, at)?;
        if aud.as_deref().is_some_and(|a| a != "peers") {
            Self::mark_dir_pending_tx(tx, (kind, tid), "revoke", None, ver, None)?;
        }
        Ok((ver, at))
    }

    /// Unconditionally revokes `share_id`, cascading ACL deletion and bumping `share_set_version`.
    pub fn revoke_share(&mut self, share_id: &str) -> Result<Option<ShareRevocation>> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let q = "SELECT target_kind,target_id FROM team_shares WHERE id=?1";
            let row: Option<(String, String)> = tx
                .query_row(q, [share_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((kind_raw, target_id)) = row else {
                return Ok(None);
            };
            let target_kind = ShareTargetKind::parse(&kind_raw)?;
            let (revoked_version, revoked_at_ms) =
                Self::revoke_row(&tx, share_id, &kind_raw, &target_id)?;
            tx.commit()?;
            Ok(Some(ShareRevocation {
                target_kind,
                target_id,
                revoked_version,
                revoked_at_ms,
            }))
        })
    }

    pub fn revoke_by_target(
        &mut self,
        kind: ShareTargetKind,
        target_id: &str,
    ) -> Result<Option<ShareRevocation>> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM team_shares WHERE target_kind=?1 AND target_id=?2",
                params![kind.as_str(), target_id],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.revoke_share(&id),
            None => Ok(None),
        }
    }

    pub fn get_revocation(
        &self,
        kind: ShareTargetKind,
        target_id: &str,
    ) -> Result<Option<ShareRevocation>> {
        let k = kind.as_str();
        self.query_one(
            "SELECT json_object('targetKind',target_kind,'targetId',target_id,'revokedVersion',revoked_version,'revokedAtMs',revoked_at_ms) FROM team_share_revocations WHERE target_kind=?1 AND target_id=?2",
            &[&k, &target_id],
        )
    }

    /// Lists every `(target_kind, target_id)` currently recorded in
    /// `team_share_revocations` so checkouts that were previously shared remain
    /// sandboxed for Git helper inspection even after a share is revoked.
    pub(crate) fn list_revoked_targets(&self) -> Result<Vec<(ShareTargetKind, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT target_kind, target_id FROM team_share_revocations")?;
        let rows = stmt.query_map([], |row| {
            let kind: String = row.get(0)?;
            let id: String = row.get(1)?;
            Ok((kind, id))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind_raw, id) = row?;
            out.push((ShareTargetKind::parse(&kind_raw)?, id));
        }
        Ok(out)
    }

    pub fn replace_remote_routes_for_owner(
        &mut self,
        namespace: &str,
        owner_id: &str,
        routes: &[RemoteRoute],
        preserve_share_ids: &[String],
        preserve_unlisted_shares: bool,
        now_ms: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM remote_routes WHERE namespace=?1 AND owner_id=?2 AND expires_at_ms <= ?3",
            params![namespace, owner_id, now_ms],
        )?;
        let mut incoming_ver: BTreeMap<&str, i64> = BTreeMap::new();
        for r in routes {
            incoming_ver
                .entry(r.root_share_id.as_str())
                .and_modify(|v| *v = (*v).max(r.version))
                .or_insert(r.version);
        }
        let mut stale_shares: BTreeSet<&str> = BTreeSet::new();
        for (&sid, &ver) in &incoming_ver {
            let cur: Option<i64> = tx.query_row(
                "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND owner_id=?2 AND root_share_id=?3",
                params![namespace, owner_id, sid],
                |r| r.get(0),
            )?;
            if cur.is_some_and(|v| v > ver) {
                stale_shares.insert(sid);
            }
        }
        let saw_stale = !stale_shares.is_empty();
        let listed: BTreeSet<&str> = routes.iter().map(|r| r.root_share_id.as_str()).collect();
        let active: BTreeSet<&str> = listed
            .iter()
            .copied()
            .chain(preserve_share_ids.iter().map(String::as_str))
            .collect();
        let existing: Vec<(String, String)> = tx
            .prepare(
                "SELECT DISTINCT root_share_id, object_kind FROM remote_routes WHERE namespace=?1 AND owner_id=?2",
            )?
            .query_map(params![namespace, owner_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (sid, kind) in existing {
            if stale_shares.contains(sid.as_str())
                || ((preserve_unlisted_shares || saw_stale) && !listed.contains(sid.as_str()))
            {
                continue;
            }
            let drop_row = if kind == "brief" {
                !active.contains(sid.as_str())
            } else {
                !preserve_share_ids.contains(&sid)
            };
            if drop_row {
                tx.execute(
                    "DELETE FROM remote_routes WHERE namespace=?1 AND owner_id=?2 AND root_share_id=?3 AND object_kind=?4",
                    params![namespace, owner_id, sid, kind],
                )?;
            }
        }
        for (&sid, &ver) in &incoming_ver {
            if !stale_shares.contains(sid) {
                tx.execute(
                    "UPDATE remote_routes SET version = MAX(version, ?4) WHERE namespace=?1 AND owner_id=?2 AND root_share_id=?3",
                    params![namespace, owner_id, sid, ver],
                )?;
            }
        }
        let fresh_routes: Vec<RemoteRoute> = routes
            .iter()
            .filter(|r| !stale_shares.contains(r.root_share_id.as_str()))
            .cloned()
            .collect();
        insert_routes_conn(&tx, &fresh_routes)?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_remote_routes_batch(&mut self, routes: &[RemoteRoute]) -> Result<()> {
        let tx = self.conn.transaction()?;
        insert_routes_conn(&tx, routes)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_remote_routes_for_owner(
        &mut self,
        namespace: &str,
        owner_id: &str,
    ) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM remote_routes WHERE namespace=?1 AND owner_id=?2",
            params![namespace, owner_id],
        )?)
    }

    pub fn delete_all_oss_remote_routes(&mut self) -> Result<usize> {
        Ok(self
            .conn
            .execute("DELETE FROM remote_routes WHERE namespace LIKE 'oss:%'", [])?)
    }

    pub fn remove_peer_acl_and_routes(&mut self, peer_id: &str) -> Result<bool> {
        let ns = super::oss_namespace(peer_id);
        let now = chrono::Utc::now().timestamp_millis();
        self.durable(|db| {
            let tx = db.write_tx()?;
            let affected: Vec<String> = tx
                .prepare("SELECT DISTINCT share_id FROM team_share_acl WHERE recipient_kind='peer' AND recipient_id=?1")?
                .query_map([peer_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let acl_removed = tx.execute(
                "DELETE FROM team_share_acl WHERE recipient_kind='peer' AND recipient_id=?1",
                [peer_id],
            )?;
            if !affected.is_empty() {
                let ver = bump_version(&tx)?;
                for sid in &affected {
                    tx.execute(
                        "UPDATE team_shares SET version=?1, updated_at_ms=?2 WHERE id=?3",
                        params![ver, now, sid],
                    )?;
                }
            }
            tx.execute("DELETE FROM remote_routes WHERE namespace=?1 AND owner_id=?2", params![ns, peer_id])?;
            tx.execute("DELETE FROM team_reply_outbox WHERE peer_id=?1", [peer_id])?;
            tx.execute("DELETE FROM remote_request_routes WHERE peer_id=?1", [peer_id])?;
            tx.commit()?;
            Ok(acl_removed > 0)
        })
    }

    pub fn directory_pending_state(
        &self,
        kind: ShareTargetKind,
        target_id: &str,
    ) -> Result<Option<PendingDirectorySync>> {
        let k = kind.as_str();
        self.query_one(
            &format!("{PENDING_JSON_SQL} AND target_kind=?1 AND target_id=?2"),
            &[&k, &target_id],
        )
    }

    /// Atomically verifies `pending_gen` is still current and durably claims an outbound
    /// Coordinator publish before awaiting network I/O (`ever_published=1`, never fabricating
    /// a local UUID as `remote_share_id`); returns `false` if superseded or revoked.
    pub fn claim_directory_publish(
        &mut self,
        kind: ShareTargetKind,
        target_id: &str,
        expected_gen: i64,
    ) -> Result<bool> {
        self.durable(|db| {
            let (tx, tk) = (db.write_tx()?, kind.as_str());
            let Some(cur) = read_dir_ver(&tx, tk, target_id)? else {
                return Ok(false);
            };
            if cur.pending == 0 || cur.pgen != expected_gen {
                return Ok(false);
            }
            let next_pdig = if cur.kind == "upsert"
                && let Some(d) = local_share_policy_digest_tx(&tx, tk, target_id)?
            {
                push_pending_digest(&cur.pending_digest, expected_gen, &d)
            } else {
                cur.pending_digest
            };
            let n = tx.execute(
                "UPDATE directory_share_versions SET ever_published=1,pending_policy_digest=?4 WHERE target_kind=?1 AND target_id=?2 AND local_pending=1 AND pending_gen=?3",
                params![tk, target_id, expected_gen, next_pdig],
            )?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    /// Persists the Coordinator's authoritative mutation acknowledgement (`op_kind` =
    /// `"upsert" | "pause" | "revoke"`): never advances `applied_remote_version`, never
    /// advances `pending_expected_version` from a pause-only ACK, records
    /// `applied_revoked_version` ONLY for a matching-generation revoke ACK, and clears
    /// `local_pending` ONLY when `pending_gen == expected_gen` and `op_kind` covers
    /// the live `pending_kind`.
    pub fn ack_directory_local_pending(
        &mut self,
        kind: ShareTargetKind,
        target_id: &str,
        expected_gen: i64,
        ack: Option<&super::DirectoryMutationAck>,
        op_kind: &str,
    ) -> Result<bool> {
        self.durable(|db| {
            let (tx, tk) = (db.write_tx()?, kind.as_str());
            let Some(mut cur) = read_dir_ver(&tx, tk, target_id)? else {
                return Ok(false);
            };
            let (max_known, same_gen) = (cur.rv.max(cur.rev), cur.pgen == expected_gen);
            let (is_revoke, is_pause) = (op_kind == "revoke", op_kind == "pause");
            if let Some(a) = ack {
                let ver = a.version.filter(|v| *v > 0);
                let ver_adv = ver.is_some_and(|v| v > max_known);
                let policy_adv = !is_pause && ver.is_some_and(|v| v > cur.policy_rv.max(cur.rev));
                let sid_ok = ver_adv || policy_adv || (ver.is_none() && same_gen);
                if let Some(sid) = a.share_id.as_deref().filter(|s| !s.is_empty() && sid_ok) {
                    (cur.rid, cur.ever_pub) = (sid.to_owned(), 1);
                }
                if let Some(v) = ver {
                    if ver_adv {
                        (cur.rv, cur.ever_pub) = (v, 1);
                    }
                    if policy_adv {
                        (cur.policy_rv, cur.ever_pub) = (v, 1);
                        let mut map = parse_pending_digests(&cur.pending_digest);
                        cur.policy_digest = map.remove(&expected_gen).unwrap_or_default();
                        map.retain(|&g, _| g > expected_gen);
                        cur.pending_digest = if map.is_empty() {
                            String::new()
                        } else {
                            serde_json::to_string(&map).unwrap_or_default()
                        };
                        if cur.pending != 0 {
                            cur.exp_ver = Some(cur.exp_ver.unwrap_or(0).max(v));
                        }
                    }
                }
                if let Some(rv) = a.revoked_version.filter(|v| *v > max_known) {
                    (cur.rev, cur.rid, cur.policy_digest) = (rv, String::new(), String::new());
                    if is_revoke && same_gen {
                        cur.applied_rev = cur.applied_rev.max(rv);
                    }
                    if cur.pending != 0 {
                        cur.exp_ver = Some(cur.exp_ver.unwrap_or(0).max(rv));
                    }
                }
            }
            let allow_clear = cur.pending != 0 && same_gen && (!is_pause || cur.kind == "pause");
            if allow_clear {
                (
                    cur.pending,
                    cur.kind,
                    cur.pending_digest,
                    cur.observed_ver,
                    cur.cleared_unconfirmed_revoke,
                ) = (0, String::new(), String::new(), 0, 0);
                if is_revoke {
                    (cur.rid, cur.policy_digest, cur.ever_pub) = (String::new(), String::new(), 0);
                } else {
                    cur.ever_pub = 1;
                }
            }
            // If a late upsert/pause ACK confirms a remote share (`!rid.is_empty()`) after an
            // overlapping empty snapshot cleared this host's unconfirmed local revoke/Peers switch
            // (`cleared_unconfirmed_revoke != 0`), immediately re-arm a pending remote revoke —
            // never firing on remote host-removal (`grants_no_local_access`), where the share
            // remains active on other hosts.
            if !is_revoke
                && !cur.rid.is_empty()
                && cur.rv > cur.rev
                && cur.cleared_unconfirmed_revoke != 0
            {
                let has_local_hosted: i64 = tx.query_row(
                    "SELECT count(*) FROM team_shares WHERE target_kind=?1 AND target_id=?2 AND audience_kind!='peers'",
                    params![tk, target_id],
                    |r| r.get(0),
                )?;
                if has_local_hosted == 0 && (cur.pending == 0 || cur.kind != "revoke") {
                    cur.pending = 1;
                    cur.kind = "revoke".into();
                    cur.pgen = cur.pgen.saturating_add(1);
                    cur.rev = cur.rev.max(cur.rv);
                    cur.ever_pub = 1;
                    cur.cleared_unconfirmed_revoke = 0;
                    cur.pending_digest.clear();
                }
            }
            tx.execute(
                "UPDATE directory_share_versions SET remote_share_id=?3,remote_version=?4,policy_version=?5,revoked_remote_version=?6,applied_revoked_version=?7,local_pending=?8,pending_kind=?9,pending_gen=?15,pending_expected_version=?10,pending_observed_version=?14,ever_published=?11,cleared_unconfirmed_revoke=?16,policy_digest=?12,pending_policy_digest=?13 WHERE target_kind=?1 AND target_id=?2",
                params![tk, target_id, cur.rid, cur.rv, cur.policy_rv, cur.rev, cur.applied_rev, cur.pending, cur.kind, cur.exp_ver, cur.ever_pub, cur.policy_digest, cur.pending_digest, cur.observed_ver, cur.pgen, cur.cleared_unconfirmed_revoke],
            )?;
            tx.commit()?;
            Ok(allow_clear)
        })
    }

    /// Enqueues any pre-upgrade or rollback-created/edited/revoked non-`Peers` share so
    /// `team.directory.sync` publishes changes written by a pre-3b-2a schema-v2 binary even
    /// when a `directory_share_versions` row (such as a remote tombstone) already exists.
    pub fn enqueue_untracked_directory_shares(&mut self) -> Result<()> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            tx.execute(
                "INSERT OR IGNORE INTO directory_share_versions(target_kind,target_id,remote_share_id,remote_version,policy_version,applied_remote_version,revoked_remote_version,applied_revoked_version,local_pending,pending_kind,pending_gen,pending_expected_version,ever_published,synced_local_version) SELECT target_kind,target_id,'',0,0,0,0,0,1,'upsert',1,NULL,0,version FROM team_shares WHERE audience_kind!='peers'",
                [],
            )?;
            tx.execute(
                "UPDATE directory_share_versions SET local_pending=1,pending_kind='upsert',pending_gen=pending_gen+1,pending_expected_version=CASE WHEN MAX(policy_version,revoked_remote_version)>0 THEN MAX(policy_version,revoked_remote_version) ELSE NULL END,pending_observed_version=MAX(remote_version,revoked_remote_version),synced_local_version=(SELECT s.version FROM team_shares s WHERE s.target_kind=directory_share_versions.target_kind AND s.target_id=directory_share_versions.target_id) WHERE local_pending=0 AND EXISTS(SELECT 1 FROM team_shares s WHERE s.target_kind=directory_share_versions.target_kind AND s.target_id=directory_share_versions.target_id AND s.audience_kind!='peers' AND s.version>directory_share_versions.synced_local_version)",
                [],
            )?;
            tx.execute(
                "UPDATE directory_share_versions SET local_pending=1,pending_kind='revoke',pending_gen=pending_gen+1,revoked_remote_version=MAX(revoked_remote_version,remote_version),synced_local_version=(SELECT r.revoked_version FROM team_share_revocations r WHERE r.target_kind=directory_share_versions.target_kind AND r.target_id=directory_share_versions.target_id) WHERE (local_pending=0 OR pending_kind!='revoke') AND (remote_version>revoked_remote_version OR ever_published=1) AND NOT EXISTS(SELECT 1 FROM team_shares s WHERE s.target_kind=directory_share_versions.target_kind AND s.target_id=directory_share_versions.target_id) AND EXISTS(SELECT 1 FROM team_share_revocations r WHERE r.target_kind=directory_share_versions.target_kind AND r.target_id=directory_share_versions.target_id AND r.revoked_version>directory_share_versions.synced_local_version)",
                [],
            )?;
            let upserts: Vec<(String, String, i64, String)> = tx
                .prepare("SELECT target_kind,target_id,pending_gen,pending_policy_digest FROM directory_share_versions WHERE local_pending=1 AND pending_kind='upsert'")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (tk, tid, pgen, raw) in upserts {
                if !parse_pending_digests(&raw).contains_key(&pgen)
                    && let Some(d) = local_share_policy_digest_tx(&tx, &tk, &tid)?
                {
                    let next = push_pending_digest(&raw, pgen, &d);
                    tx.execute(
                        "UPDATE directory_share_versions SET pending_policy_digest=?3 WHERE target_kind=?1 AND target_id=?2",
                        params![&tk, &tid, &next],
                    )?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_pending_directory_sync(&self) -> Result<Vec<PendingDirectorySync>> {
        query_json(
            &self.conn,
            &format!("{PENDING_JSON_SQL} ORDER BY target_kind, target_id"),
            &[],
        )
    }

    fn drop_local(
        tx: &Transaction<'_>,
        sid: String,
        (tk, tid): (&str, &str),
        at: i64,
        revoked: &mut Vec<String>,
    ) -> Result<i64> {
        tx.execute("DELETE FROM team_shares WHERE id=?1", [&sid])?;
        tx.execute("DELETE FROM share_activity WHERE share_id=?1", [&sid])?;
        let lv = bump_version(tx)?;
        Self::record_local_revocation(tx, tk, tid, lv, at)?;
        revoked.push(sid);
        Ok(lv)
    }

    fn replace_email_acl_tx<'a>(
        tx: &Transaction<'_>,
        sid: &str,
        emails: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        tx.execute("DELETE FROM team_share_acl WHERE share_id=?1", [sid])?;
        for e in emails {
            tx.execute(
                "INSERT INTO team_share_acl(share_id,recipient_kind,recipient_id) VALUES(?1,'email',?2)",
                params![sid, e],
            )?;
        }
        Ok(())
    }

    fn save_dir_ver(
        tx: &Transaction<'_>,
        (tk, tid): (&str, &str),
        rid: &str,
        (rv, rev_v, lv): (i64, i64, i64),
        digest: &str,
    ) -> Result<()> {
        let ever_pub = i64::from(!rid.is_empty());
        tx.execute(
            "INSERT INTO directory_share_versions(target_kind,target_id,remote_share_id,remote_version,policy_version,applied_remote_version,revoked_remote_version,applied_revoked_version,local_pending,pending_kind,pending_gen,pending_observed_version,ever_published,cleared_unconfirmed_revoke,synced_local_version,policy_digest,pending_policy_digest) VALUES(?1,?2,?3,?4,?4,?4,?5,?5,0,'',1,0,?8,0,?6,?7,'') ON CONFLICT(target_kind,target_id) DO UPDATE SET remote_share_id=excluded.remote_share_id,remote_version=MAX(remote_version,excluded.remote_version),policy_version=MAX(policy_version,excluded.policy_version),applied_remote_version=MAX(applied_remote_version,excluded.applied_remote_version),revoked_remote_version=CASE WHEN excluded.revoked_remote_version>0 THEN MAX(revoked_remote_version,excluded.revoked_remote_version) ELSE 0 END,applied_revoked_version=CASE WHEN excluded.applied_revoked_version>0 THEN MAX(applied_revoked_version,excluded.applied_revoked_version) ELSE 0 END,local_pending=0,pending_kind='',pending_gen=pending_gen+1,pending_observed_version=0,ever_published=excluded.ever_published,cleared_unconfirmed_revoke=0,synced_local_version=excluded.synced_local_version,policy_digest=excluded.policy_digest,pending_policy_digest=''",
            params![tk, tid, rid, rv, rev_v, lv, digest, ever_pub],
        )?;
        Ok(())
    }

    fn write_remote_share_tx(
        tx: &Transaction<'_>,
        s: &DirectorySnapshotShare,
        tk: &str,
        old_id: Option<&str>,
        paused: bool,
        revoked_ids: &mut Vec<String>,
    ) -> Result<i64> {
        let hosts_json = serde_json::to_string(&normalize_host_ids(s.host_ids.clone())?)?;
        let acl = normalize_acl(
            s.audience_kind,
            s.emails
                .iter()
                .map(|id| AclRecipient {
                    kind: RecipientKind::Email,
                    id: id.clone(),
                })
                .collect(),
        )?;
        if let Some(old) = old_id.filter(|o| *o != s.id) {
            tx.execute("DELETE FROM team_shares WHERE id=?1", [old])?;
            revoked_ids.push(old.to_owned());
        }
        let lv = bump_version(tx)?;
        tx.execute(
            "INSERT INTO team_shares(id,target_kind,target_id,host_ids_json,audience_kind,permission,writes_paused,version,created_at_ms,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(target_kind,target_id) DO UPDATE SET id=excluded.id,host_ids_json=excluded.host_ids_json,audience_kind=excluded.audience_kind,permission=excluded.permission,writes_paused=excluded.writes_paused,version=excluded.version,updated_at_ms=excluded.updated_at_ms",
            params![&s.id, tk, &s.target_id, &hosts_json, s.audience_kind.as_str(), s.permission.as_str(), i64::from(paused), lv, s.created_at_ms, s.updated_at_ms],
        )?;
        Self::replace_email_acl_tx(tx, &s.id, acl.iter().map(|r| r.id.as_str()))?;
        tx.execute(
            "DELETE FROM team_share_revocations WHERE target_kind=?1 AND target_id=?2",
            params![tk, &s.target_id],
        )?;
        Ok(lv)
    }

    fn intersect_local_tx(
        tx: &Transaction<'_>,
        s: &DirectorySnapshotShare,
        local_host: &str,
        (lid, lperm, lpaused, lhosts): (&str, &str, bool, &str),
        now: i64,
    ) -> Result<(bool, Option<i64>)> {
        let next_paused = lpaused || s.writes_paused;
        let next_perm = if lperm == "read" || s.permission == SharePermission::Read {
            "read"
        } else {
            "write"
        };
        let rem_h: BTreeSet<&str> = s
            .host_ids
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .collect();
        let cur_h: Vec<String> = serde_json::from_str(lhosts).unwrap_or_default();
        let kept_h: Vec<&String> = cur_h
            .iter()
            .filter(|h| rem_h.contains(h.as_str()))
            .collect();
        let mut chg = kept_h.len() != cur_h.len();
        let mut empty = chg && !kept_h.iter().any(|h| h.as_str() == local_host);
        let next_hosts = if chg && !empty {
            serde_json::to_string(&kept_h)?
        } else {
            lhosts.to_owned()
        };
        if !empty && s.audience_kind == AudienceKind::Emails {
            let rem_e: BTreeSet<String> = s
                .emails
                .iter()
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
            let mut stmt = tx.prepare("SELECT recipient_id FROM team_share_acl WHERE share_id=?1 AND recipient_kind='email'")?;
            let cur_e: Vec<String> = stmt
                .query_map([lid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let kept_e: Vec<&str> = cur_e
                .iter()
                .map(String::as_str)
                .filter(|e| rem_e.contains(*e))
                .collect();
            if kept_e.len() != cur_e.len() {
                (chg, empty) = (true, kept_e.is_empty());
                if !empty {
                    Self::replace_email_acl_tx(tx, lid, kept_e)?;
                }
            }
        }
        if empty {
            return Ok((true, None));
        }
        if !chg && next_paused == lpaused && next_perm == lperm {
            return Ok((false, None));
        }
        let lv = bump_version(tx)?;
        tx.execute(
            "UPDATE team_shares SET host_ids_json=?2,permission=?3,writes_paused=?4,version=?5,updated_at_ms=?6 WHERE id=?1",
            params![lid, &next_hosts, next_perm, i64::from(next_paused), lv, now],
        )?;
        Ok((false, Some(lv)))
    }

    /// Monotonically reconciles a Coordinator `/shares/mine` snapshot into local
    /// `team_shares` using Coordinator-scoped versions (`directory_share_versions`)
    /// decoupled from local `team_shares.version`: preserves local `Peers` shares,
    /// preserves pending/rollback local restrictions while enforcing stricter remote
    /// restrictions (withholding `applied_version` only for unresolved rows), records
    /// local tombstones on every removal, and orders revocations/re-shares by version.
    pub fn apply_directory_snapshot(
        &mut self,
        local_host: &str,
        remote_version: i64,
        shares: &[DirectorySnapshotShare],
        revocations: &[DirectorySnapshotRevocation],
    ) -> Result<AppliedDirectorySnapshot> {
        self.apply_directory_snapshot_for_owner(
            local_host,
            None,
            remote_version,
            shares,
            revocations,
        )
    }

    pub fn apply_directory_snapshot_for_owner(
        &mut self,
        local_host: &str,
        owner: Option<&str>,
        remote_version: i64,
        shares: &[DirectorySnapshotShare],
        revocations: &[DirectorySnapshotRevocation],
    ) -> Result<AppliedDirectorySnapshot> {
        self.durable(|db| {
            let (tx, now) = (db.write_tx()?, now_ms());
            if read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)? > 0 {
                bail!("{PENDING_HOST_CLEAR_MSG}");
            }
            if let Some(owner) = owner {
                let has_hosted: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM team_shares WHERE audience_kind!='peers') OR EXISTS(SELECT 1 FROM directory_share_versions)",
                    [],
                    |r| r.get(0),
                )?;
                let bind = remote_version > 0 || !shares.is_empty() || !revocations.is_empty() || has_hosted;
                check_bind_owner_tx(&tx, owner, bind)?;
            }
            let (mut revoked_ids, mut updated_ids, mut revoked_pending) =
                (Vec::new(), Vec::new(), Vec::new());
            let (mut changed, mut all_applied) = (false, true);
            let local_applied = read_meta_i64(&tx, META_APPLIED_VERSION)?;
            let max_dir_remote: i64 = tx.query_row(
                "SELECT COALESCE(MAX(MAX(remote_version, revoked_remote_version)), 0) FROM directory_share_versions",
                [],
                |r| r.get(0),
            )?;
            if owner.is_some() && remote_version >= local_applied.max(max_dir_remote) {
                write_meta(&tx, META_DIRECTORY_LAST_SYNC_MS, &now.to_string())?;
            }
            let mut local_ver = read_meta_i64(&tx, META_SHARE_SET_VERSION)?;

            for rev in revocations {
                let (tk, tid) = (rev.target_kind.as_str(), rev.target_id.as_str());
                let d = read_dir_ver(&tx, tk, tid)?.unwrap_or_default();
                if rev.revoked_version < d.rv || rev.revoked_version <= d.applied_rev {
                    continue;
                }
                let row: Option<String> = tx
                    .query_row(
                        "SELECT id FROM team_shares WHERE target_kind=?1 AND target_id=?2 AND audience_kind!='peers'",
                        params![tk, tid],
                        |r| r.get(0),
                    )
                    .optional()?;
                // Always enforce remote revocations fail-closed; when a pending local upsert
                // was dropped by the revocation, report the target so the caller surfaces a
                // Needs-you notice instead of discarding the user's share silently.
                if let Some(sid) = row {
                    if d.pending != 0 && d.kind == "upsert" {
                        revoked_pending.push((rev.target_kind, rev.target_id.clone()));
                    }
                    local_ver =
                        Self::drop_local(&tx, sid, (tk, tid), rev.revoked_at_ms, &mut revoked_ids)?;
                    changed = true;
                }
                Self::save_dir_ver(&tx, (tk, tid), "", (d.rv, rev.revoked_version, local_ver), "")?;
            }

            let (mut seen_remote_ids, mut seen_targets) = (BTreeSet::new(), BTreeSet::new());
            for s in shares {
                if s.audience_kind == AudienceKind::Peers {
                    continue;
                }
                seen_remote_ids.insert(s.id.clone());
                let (tk, tid) = (s.target_kind.as_str(), s.target_id.as_str());
                seen_targets.insert((tk, tid));
                let d = read_dir_ver(&tx, tk, tid)?.unwrap_or_default();
                if s.version <= d.rev || s.version < d.applied_rv {
                    continue;
                }
                if s.version < d.rv && s.version <= d.policy_rv {
                    all_applied = false;
                    continue;
                }
                let stale_vs_ack = s.version > d.policy_rv && s.version < d.rv;
                let grants_no_local_access = !s.host_ids.iter().any(|h| h.trim() == local_host)
                    || (s.audience_kind == AudienceKind::Emails && s.emails.is_empty());
                let cur_local: Option<(String, String, String, i64, i64, String)> = tx
                    .query_row(
                        "SELECT id,audience_kind,permission,writes_paused,version,host_ids_json FROM team_shares WHERE target_kind=?1 AND target_id=?2",
                        params![tk, tid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                    )
                    .optional()?;
                if cur_local.as_ref().is_some_and(|(_, aud, ..)| aud == "peers") {
                    if d.pending != 0
                        || d.rv > 0
                        || d.ever_pub != 0
                        || d.cleared_unconfirmed_revoke != 0
                    {
                        all_applied = false;
                        tx.execute(
                            "UPDATE directory_share_versions SET remote_share_id=?3,remote_version=MAX(remote_version,?4),local_pending=1,pending_kind='revoke',pending_gen=pending_gen+1,ever_published=1,cleared_unconfirmed_revoke=0 WHERE target_kind=?1 AND target_id=?2",
                            params![tk, tid, &s.id, s.version],
                        )?;
                    }
                    continue;
                }
                let rolled_back_edit = cur_local.as_ref().is_some_and(|(.., lv, _)| *lv > d.synced_lv);
                if (d.pending == 0 || d.kind != "revoke")
                    && cur_local.is_none()
                    && (d.rv > 0 || d.ever_pub != 0 || d.cleared_unconfirmed_revoke != 0)
                    && let Some(rev_lv) = tx
                        .query_row("SELECT revoked_version FROM team_share_revocations WHERE target_kind=?1 AND target_id=?2", params![tk, tid], |r| r.get::<_, i64>(0))
                        .optional()?
                        .filter(|rv| *rv > d.synced_lv || d.cleared_unconfirmed_revoke != 0)
                {
                    Self::mark_dir_pending_tx(&tx, (tk, tid), "revoke", Some(&s.id), rev_lv, None)?;
                    all_applied = false;
                    continue;
                }
                if rolled_back_edit {
                    let lv = cur_local.as_ref().map_or(local_ver, |(.., lv, _)| *lv);
                    Self::mark_dir_pending_tx(&tx, (tk, tid), "upsert", None, lv, None)?;
                }
                let pkind = if rolled_back_edit { "upsert" } else { d.kind.as_str() };
                let snap_digest = share_policy_digest(s.audience_kind, s.permission, &s.host_ids, &s.emails);
                if d.pending != 0 || rolled_back_edit || stale_vs_ack {
                    if (d.pending != 0 || rolled_back_edit) && d.applied_rv > 0 && s.version == d.applied_rv {
                        all_applied = false;
                        continue;
                    }
                    if grants_no_local_access && pkind != "revoke" {
                        if let Some((lid, ..)) = cur_local {
                            local_ver = Self::drop_local(&tx, lid, (tk, tid), s.updated_at_ms, &mut revoked_ids)?;
                            changed = true;
                        }
                        if !stale_vs_ack {
                            Self::save_dir_ver(&tx, (tk, tid), &s.id, (s.version, 0, local_ver), "")?;
                        } else {
                            all_applied = false;
                            tx.execute(
                                "UPDATE directory_share_versions SET local_pending=0,pending_kind='',policy_version=MAX(policy_version,?3),synced_local_version=?4,policy_digest='',pending_policy_digest='' WHERE target_kind=?1 AND target_id=?2",
                                params![tk, tid, s.version, local_ver],
                            )?;
                        }
                        continue;
                    }
                    // Snapshot at or below our own ACK'd version with an identical policy digest
                    // proves zero unseen remote ACL edits (e.g. our own pause/upsert ACK): rebase
                    // `expected_version` without discarding a pending local edit or unpause —
                    // comparing `s.version` against `pending_observed_version` (`max(rv, rev)`
                    // recorded when the local change was marked, including our own ACK'd pause) so
                    // unpauses after our own pause survive while unseen emergency pauses still win.
                    let local_paused = cur_local.as_ref().is_some_and(|(_, _, _, lp, ..)| *lp != 0);
                    let observed_ver = if rolled_back_edit {
                        d.rv.max(d.rev)
                    } else {
                        d.observed_ver
                    };
                    let unseen_pause = !local_paused && s.writes_paused && s.version > observed_ver;
                    let stale_unpause = pkind == "pause" && unseen_pause;
                    if pkind != "revoke"
                        && !stale_unpause
                        && s.version <= d.rv
                        && !d.policy_digest.is_empty()
                        && snap_digest == d.policy_digest
                    {
                        all_applied = false;
                        let mut gen_bump = 0_i64;
                        let mut next_synced =
                            cur_local.as_ref().map_or(local_ver, |(.., lv, _)| *lv);
                        let cur_pdig = read_dir_ver(&tx, tk, tid)?
                            .map(|r| (r.pgen, r.pending_digest))
                            .unwrap_or((d.pgen, d.pending_digest.clone()));
                        let mut next_pdig = cur_pdig.1.clone();
                        if unseen_pause && let Some((lid, ..)) = cur_local {
                            local_ver = bump_version(&tx)?;
                            next_synced = local_ver;
                            tx.execute(
                                "UPDATE team_shares SET writes_paused=1,version=?2,updated_at_ms=?3 WHERE id=?1",
                                params![&lid, local_ver, now],
                            )?;
                            updated_ids.push(lid);
                            changed = true;
                            gen_bump = 1;
                            if let Some(dig) = local_share_policy_digest_tx(&tx, tk, tid)? {
                                next_pdig = push_pending_digest(&cur_pdig.1, cur_pdig.0 + 1, &dig);
                            }
                        }
                        let (app_v, exp_v) = if s.version == d.rv { (s.version, s.version) } else { (0, 0) };
                        tx.execute(
                            "UPDATE directory_share_versions SET remote_share_id=CASE WHEN ?3!='' AND ?4>=remote_version THEN ?3 ELSE remote_share_id END,policy_version=MAX(policy_version,?4),applied_remote_version=MAX(applied_remote_version,?5),pending_expected_version=CASE WHEN local_pending=1 AND ?6>0 THEN MAX(COALESCE(pending_expected_version,0),?6) ELSE pending_expected_version END,pending_observed_version=MAX(pending_observed_version,?5),pending_gen=pending_gen+?7,synced_local_version=MAX(synced_local_version,?8),pending_policy_digest=?9,ever_published=1 WHERE target_kind=?1 AND target_id=?2",
                            params![tk, tid, &s.id, s.version, app_v, exp_v, gen_bump, next_synced, &next_pdig],
                        )?;
                        continue;
                    }
                    if d.pending != 0 && d.kind == "pause" && !rolled_back_edit && !stale_vs_ack {
                        let keep_paused =
                            cur_local.as_ref().is_some_and(|(_, _, _, lp, ..)| *lp != 0) || s.writes_paused;
                        let old_id = cur_local.as_ref().map(|(id, ..)| id.as_str());
                        local_ver = Self::write_remote_share_tx(&tx, s, tk, old_id, keep_paused, &mut revoked_ids)?;
                        if keep_paused == s.writes_paused {
                            Self::save_dir_ver(&tx, (tk, tid), &s.id, (s.version, 0, local_ver), &snap_digest)?;
                        } else {
                            all_applied = false;
                            tx.execute(
                                "UPDATE directory_share_versions SET remote_share_id=?3,remote_version=MAX(remote_version,?4),policy_version=MAX(policy_version,?4),pending_expected_version=MAX(COALESCE(pending_expected_version,0),?4),pending_gen=pending_gen+1,ever_published=1,synced_local_version=?5,policy_digest=?6 WHERE target_kind=?1 AND target_id=?2",
                                params![tk, tid, &s.id, s.version, local_ver, &snap_digest],
                            )?;
                        }
                        updated_ids.push(s.id.clone());
                        changed = true;
                        continue;
                    }
                    all_applied = false;
                    let has_local_conflict = (d.pending != 0 && d.kind != "pause") || rolled_back_edit;
                    let (mut synced_v, mut promote_revoke) = (local_ver, false);
                    if let Some((lid, laud, lperm, lpaused, lv, lhosts_json)) = cur_local {
                        synced_v = lv;
                        let cross_audience = laud != s.audience_kind.as_str();
                        if cross_audience || grants_no_local_access {
                            local_ver = Self::drop_local(&tx, lid, (tk, tid), s.updated_at_ms, &mut revoked_ids)?;
                            synced_v = local_ver;
                            changed = true;
                            promote_revoke = cross_audience && has_local_conflict;
                        } else {
                            let (empty, new_lv) = Self::intersect_local_tx(
                                &tx,
                                s,
                                local_host,
                                (&lid, &lperm, lpaused != 0, &lhosts_json),
                                now,
                            )?;
                            if empty {
                                local_ver = Self::drop_local(&tx, lid, (tk, tid), now, &mut revoked_ids)?;
                                synced_v = local_ver;
                                changed = true;
                                promote_revoke = has_local_conflict;
                            } else if let Some(nlv) = new_lv {
                                (local_ver, synced_v, changed) = (nlv, nlv, true);
                                updated_ids.push(lid);
                            }
                        }
                    }
                    let gen_bump = i64::from(has_local_conflict || promote_revoke);
                    let cur_pdig = read_dir_ver(&tx, tk, tid)?
                        .map(|r| (r.pgen, r.pending_digest))
                        .unwrap_or((d.pgen, d.pending_digest.clone()));
                    let next_pdig = if promote_revoke {
                        String::new()
                    } else if gen_bump > 0
                        && pkind == "upsert"
                        && let Some(dig) = local_share_policy_digest_tx(&tx, tk, tid)?
                    {
                        push_pending_digest(&cur_pdig.1, cur_pdig.0 + gen_bump, &dig)
                    } else {
                        cur_pdig.1
                    };
                    tx.execute(
                        "UPDATE directory_share_versions SET remote_share_id=CASE WHEN ?3!='' AND ?4>=remote_version THEN ?3 ELSE remote_share_id END,remote_version=MAX(remote_version,?4),policy_version=MAX(policy_version,?4),local_pending=CASE WHEN ?7!=0 THEN 1 ELSE local_pending END,pending_kind=CASE WHEN ?7!=0 THEN 'revoke' ELSE pending_kind END,pending_expected_version=CASE WHEN ?7!=0 OR local_pending=1 THEN MAX(COALESCE(pending_expected_version,0),?4) ELSE pending_expected_version END,pending_gen=pending_gen+?6,ever_published=1,synced_local_version=?5,policy_digest=?8,pending_policy_digest=?9 WHERE target_kind=?1 AND target_id=?2",
                        params![tk, tid, &s.id, s.version, synced_v, gen_bump, i64::from(promote_revoke), &snap_digest, &next_pdig],
                    )?;
                    continue;
                }
                if d.applied_rv > 0
                    && s.version == d.applied_rv
                    && cur_local.as_ref().is_some_and(|(id, ..)| id == &s.id)
                {
                    continue;
                }
                if d.rv == 0
                    && d.rev == 0
                    && cur_local.is_none()
                    && tx
                        .query_row("SELECT revoked_at_ms FROM team_share_revocations WHERE target_kind=?1 AND target_id=?2", params![tk, tid], |r| r.get::<_, i64>(0))
                        .optional()?
                        .is_some_and(|ts| ts >= s.updated_at_ms)
                {
                    continue;
                }
                if grants_no_local_access {
                    if let Some((old_id, ..)) = cur_local {
                        local_ver = Self::drop_local(&tx, old_id, (tk, tid), s.updated_at_ms, &mut revoked_ids)?;
                        changed = true;
                    }
                    Self::save_dir_ver(&tx, (tk, tid), &s.id, (s.version, 0, local_ver), "")?;
                    continue;
                }
                let old_id = cur_local.as_ref().map(|(id, ..)| id.as_str());
                local_ver = Self::write_remote_share_tx(&tx, s, tk, old_id, s.writes_paused, &mut revoked_ids)?;
                Self::save_dir_ver(&tx, (tk, tid), &s.id, (s.version, 0, local_ver), &snap_digest)?;
                updated_ids.push(s.id.clone());
                changed = true;
            }

            if remote_version >= local_applied {
                // Any pending revoke without a confirmed server share ID (`remote_share_id=''`,
                // e.g. a claimed first publish that failed before reaching the Coordinator) is
                // resolved cleanly once an authoritative snapshot confirms the target is absent.
                let unconfirmed: Vec<(String, String)> = tx
                    .prepare("SELECT target_kind,target_id FROM directory_share_versions WHERE local_pending=1 AND pending_kind='revoke' AND remote_share_id=''")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                for (tk, tid) in unconfirmed {
                    if !seen_targets.contains(&(tk.as_str(), tid.as_str())) {
                        tx.execute(
                            "UPDATE directory_share_versions SET local_pending=0,pending_kind='',ever_published=0,cleared_unconfirmed_revoke=1,pending_observed_version=0,pending_gen=pending_gen+1,pending_policy_digest='' WHERE target_kind=?1 AND target_id=?2",
                            params![&tk, &tid],
                        )?;
                    }
                }
            }

            if local_applied > 0 && remote_version > local_applied {
                let stale: Vec<(String, String, String)> = tx
                    .prepare(
                        "SELECT s.id,d.target_kind,d.target_id FROM directory_share_versions d JOIN team_shares s ON s.target_kind=d.target_kind AND s.target_id=d.target_id WHERE s.audience_kind!='peers' AND d.local_pending=0 AND d.applied_remote_version>0 AND d.applied_remote_version<=?1 AND d.remote_version<=?2",
                    )?
                    .query_map(params![local_applied, remote_version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                for (sid, tk, tid) in stale {
                    if !seen_remote_ids.contains(&sid) {
                        local_ver = Self::drop_local(&tx, sid, (&tk, &tid), now, &mut revoked_ids)?;
                        Self::save_dir_ver(&tx, (&tk, &tid), "", (0, remote_version, local_ver), "")?;
                        changed = true;
                    }
                }
            }

            if all_applied && remote_version > local_applied {
                tx.execute(
                    "INSERT INTO team_meta(key,value) VALUES(?1,CAST(?2 AS TEXT)) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    params![META_APPLIED_VERSION, remote_version],
                )?;
            }
            tx.commit()?;
            Ok(AppliedDirectorySnapshot {
                share_set_version: local_ver,
                revoked_share_ids: revoked_ids,
                updated_share_ids: updated_ids,
                revoked_pending_targets: revoked_pending,
                changed,
            })
        })
    }

    pub fn upsert_remote_route(&mut self, r: &RemoteRoute) -> Result<()> {
        insert_routes_conn(&self.conn, std::slice::from_ref(r))
    }

    pub fn list_remote_routes(&self, namespace: &str) -> Result<Vec<RemoteRoute>> {
        query_json(
            &self.conn,
            "SELECT json_object('namespace',namespace,'rootShareId',root_share_id,'version',version,'objectKind',object_kind,'objectId',object_id,'ownerId',owner_id,'hostId',host_id,'expiresAtMs',expires_at_ms) FROM remote_routes WHERE namespace=?1 ORDER BY root_share_id,object_kind,object_id",
            &[&namespace],
        )
    }

    pub fn list_remote_routes_for_object(
        &self,
        namespace: &str,
        object_kind: &str,
        object_id: &str,
        now: i64,
    ) -> Result<Vec<RemoteRoute>> {
        query_json(
            &self.conn,
            "SELECT json_object('namespace',namespace,'rootShareId',root_share_id,'version',version,'objectKind',object_kind,'objectId',object_id,'ownerId',owner_id,'hostId',host_id,'expiresAtMs',expires_at_ms) FROM remote_routes WHERE namespace=?1 AND object_kind=?2 AND object_id=?3 AND expires_at_ms>?4 ORDER BY version DESC, root_share_id ASC",
            &[&namespace, &object_kind, &object_id, &now],
        )
    }

    pub fn list_active_remote_routes(&self, namespace: &str, now: i64) -> Result<Vec<RemoteRoute>> {
        query_json(
            &self.conn,
            "SELECT json_object('namespace',namespace,'rootShareId',root_share_id,'version',version,'objectKind',object_kind,'objectId',object_id,'ownerId',owner_id,'hostId',host_id,'expiresAtMs',expires_at_ms) FROM remote_routes WHERE namespace=?1 AND expires_at_ms>?2 ORDER BY version DESC, root_share_id ASC, object_kind ASC, object_id ASC",
            &[&namespace, &now],
        )
    }

    pub fn active_remote_routes(&self, k: &str, id: &str, now: i64) -> Result<Vec<RemoteRoute>> {
        const SQL: &str = "SELECT json_object('namespace',namespace,'rootShareId',root_share_id,'version',version,'objectKind',object_kind,'objectId',object_id,'ownerId',owner_id,'hostId',host_id,'expiresAtMs',expires_at_ms) FROM remote_routes WHERE object_kind=?1 AND object_id=?2 AND expires_at_ms>?3 ORDER BY version DESC, root_share_id ASC";
        query_json(&self.conn, SQL, &[&k, &id, &now])
    }

    pub fn active_remote_routes_for_share(
        &self,
        root_share_id: &str,
        now: i64,
    ) -> Result<Vec<RemoteRoute>> {
        const SQL: &str = "SELECT json_object('namespace',namespace,'rootShareId',root_share_id,'version',version,'objectKind',object_kind,'objectId',object_id,'ownerId',owner_id,'hostId',host_id,'expiresAtMs',expires_at_ms) FROM remote_routes WHERE root_share_id=?1 AND expires_at_ms>?2 ORDER BY CASE object_kind WHEN 'share' THEN 0 WHEN 'warp' THEN 1 ELSE 2 END, version DESC, namespace ASC";
        query_json(&self.conn, SQL, &[&root_share_id, &now])
    }

    /// Atomically refreshes discovered member `"thread"` routes for one `(namespace, root_share_id)`.
    /// Requires the share root to still exist and refuses to write if a newer share version
    /// (`MAX(version) > min_version`) is already cached. When `allowed_hosts` is non-empty,
    /// cached `"thread"` (except `root_thread_id`) and `"brief"` rows for removed hosts outside
    /// `allowed_hosts` are pruned, and surviving rows have `version` raised to at least
    /// `min_version`. Omitted same-version member threads are never heuristically deleted
    /// (preventing overlapping same-version lookups from erasing newly added threads; remote
    /// hosts enforce live thread authorization and routes expire with `ROUTE_LEASE_MS`).
    pub fn replace_share_member_routes(&mut self, s: &ShareMemberRouteSync<'_>) -> Result<()> {
        let tx = self.conn.transaction()?;
        // Require the share root to still exist so an in-flight `op=members` completing after a
        // concurrent revocation/eviction never resurrects orphan `"thread"` routes.
        let root_sql = if s.namespace.starts_with("dir:") {
            "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND root_share_id=?2 AND object_kind IN ('share','warp')"
        } else {
            "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND root_share_id=?2"
        };
        let root_ver: Option<i64> =
            tx.query_row(root_sql, params![s.namespace, s.root_share_id], |r| {
                r.get(0)
            })?;
        if root_ver.is_none() {
            return Ok(());
        }
        let current_ver: Option<i64> = tx.query_row(
            "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND root_share_id=?2",
            params![s.namespace, s.root_share_id],
            |r| r.get(0),
        )?;
        if current_ver.is_some_and(|v| v > s.min_version) {
            return Ok(());
        }
        if !s.allowed_hosts.is_empty() {
            let allow: BTreeSet<&str> = s.allowed_hosts.iter().map(String::as_str).collect();
            let existing: Vec<(String, String, String)> = tx
                .prepare(
                    "SELECT object_kind, object_id, host_id FROM remote_routes WHERE namespace=?1 AND root_share_id=?2 AND object_kind IN ('thread','brief')",
                )?
                .query_map(params![s.namespace, s.root_share_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for (kind, oid, hid) in existing {
                if kind == "thread" && s.root_thread_id == Some(oid.as_str()) {
                    continue;
                }
                if !allow.contains(hid.as_str()) {
                    tx.execute(
                        "DELETE FROM remote_routes WHERE namespace=?1 AND root_share_id=?2 AND object_kind=?3 AND object_id=?4",
                        params![s.namespace, s.root_share_id, kind, oid],
                    )?;
                }
            }
        }
        tx.execute(
            "UPDATE remote_routes SET version = MAX(version, ?3) WHERE namespace=?1 AND root_share_id=?2",
            params![s.namespace, s.root_share_id, s.min_version],
        )?;
        insert_routes_conn(&tx, s.routes)?;
        tx.commit()?;
        Ok(())
    }

    /// Atomically reconciles cached `remote_routes` for one hosted directory `namespace`
    /// after `dir.list_shares()`: prunes expired rows, skips shares whose cached
    /// `MAX(version)` exceeds the incoming version, bumps `version = MAX(version, ver)` on
    /// preserved member/brief rows, evicts cached `"thread"`/`"brief"` rows pointing at
    /// removed hosts when `host_ids` is non-empty, and upserts the fresh share/target root
    /// routes. Omitted shares are not heuristically deleted (preventing lagging directory
    /// replicas from erasing newly discovered shares; confirmed `not_found`/`revoked` RPC
    /// responses evict revoked shares immediately and leases expire via `ROUTE_LEASE_MS`).
    pub fn sync_hosted_directory_routes(
        &mut self,
        namespace: &str,
        active_shares: &[(String, i64, Vec<String>)],
        routes: &[RemoteRoute],
        now_ms: i64,
    ) -> Result<()> {
        self.sync_hosted_directory_routes_for_owner(namespace, None, active_shares, routes, now_ms)
    }

    pub fn sync_hosted_directory_routes_for_owner(
        &mut self,
        namespace: &str,
        owner_check: Option<Option<&str>>,
        active_shares: &[(String, i64, Vec<String>)],
        routes: &[RemoteRoute],
        now_ms: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        if read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)? > 0 {
            return Ok(());
        }
        if let Some(sub) = owner_check
            && owner_block_reason_conn(&tx, sub)?.is_some()
        {
            return Ok(());
        }
        tx.execute(
            "DELETE FROM remote_routes WHERE namespace=?1 AND expires_at_ms <= ?2",
            params![namespace, now_ms],
        )?;
        let mut stale_shares: BTreeSet<&str> = BTreeSet::new();
        for (sid, ver, _) in active_shares {
            let cur: Option<i64> = tx.query_row(
                "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND root_share_id=?2",
                params![namespace, sid],
                |r| r.get(0),
            )?;
            if cur.is_some_and(|v| v > *ver) {
                stale_shares.insert(sid.as_str());
            }
        }
        for (sid, ver, host_ids) in active_shares {
            if stale_shares.contains(sid.as_str()) {
                continue;
            }
            tx.execute(
                "UPDATE remote_routes SET version = MAX(version, ?3) WHERE namespace=?1 AND root_share_id=?2",
                params![namespace, sid, ver],
            )?;
            if !host_ids.is_empty() {
                let allow: BTreeSet<&str> = host_ids.iter().map(String::as_str).collect();
                let cached: Vec<(String, String, String)> = tx
                    .prepare(
                        "SELECT object_kind, object_id, host_id FROM remote_routes WHERE namespace=?1 AND root_share_id=?2 AND object_kind IN ('thread','brief')",
                    )?
                    .query_map(params![namespace, sid], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (kind, oid, hid) in cached {
                    if !allow.contains(hid.as_str()) {
                        tx.execute(
                            "DELETE FROM remote_routes WHERE namespace=?1 AND root_share_id=?2 AND object_kind=?3 AND object_id=?4",
                            params![namespace, sid, kind, oid],
                        )?;
                    }
                }
            }
        }
        let fresh_routes: Vec<RemoteRoute> = routes
            .iter()
            .filter(|r| !stale_shares.contains(r.root_share_id.as_str()))
            .cloned()
            .collect();
        insert_routes_conn(&tx, &fresh_routes)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_remote_routes_for_share(
        &mut self,
        namespace: &str,
        root_share_id: &str,
        max_version: i64,
    ) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let current_ver: Option<i64> = tx.query_row(
            "SELECT MAX(version) FROM remote_routes WHERE namespace=?1 AND root_share_id=?2",
            params![namespace, root_share_id],
            |r| r.get(0),
        )?;
        if current_ver.is_some_and(|v| v > max_version) {
            return Ok(0);
        }
        let n = tx.execute(
            "DELETE FROM remote_routes WHERE namespace=?1 AND root_share_id=?2",
            params![namespace, root_share_id],
        )?;
        tx.commit()?;
        Ok(n)
    }

    pub fn prune_expired_routes(&mut self, now: i64) -> Result<usize> {
        Ok(self
            .conn
            .execute("DELETE FROM remote_routes WHERE expires_at_ms<=?1", [now])?)
    }

    pub fn upsert_request_route(&mut self, r: &RemoteRequestRoute) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO remote_request_routes(request_id,peer_id,caller_thread_id,share_id,deadline_ms,state) VALUES(?1,?2,?3,?4,?5,?6)",
            params![&r.request_id, &r.peer_id, &r.caller_thread_id, &r.share_id, r.deadline_ms, &r.state],
        )?;
        Ok(())
    }

    /// Commits a pending outbound request route via `TeamSharingDb::durable` (`synchronous=FULL`,
    /// macOS `fullfsync=ON`, and WAL checkpoint) so power loss cannot lose an accepted reply route.
    pub fn upsert_request_route_durable(&mut self, r: &RemoteRequestRoute) -> Result<()> {
        self.durable(|db| db.upsert_request_route(r))
    }

    pub fn get_request_route(&self, id: &str) -> Result<Option<RemoteRequestRoute>> {
        self.query_one(
            "SELECT json_object('requestId',request_id,'peerId',peer_id,'callerThreadId',caller_thread_id,'shareId',share_id,'deadlineMs',deadline_ms,'state',state) FROM remote_request_routes WHERE request_id=?1",
            &[&id],
        )
    }

    pub fn delete_request_route(&mut self, id: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM remote_request_routes WHERE request_id=?1",
            [id],
        )? > 0)
    }

    pub fn upsert_hosted_peer_relays(&mut self, peer_id: &str, relays: &[String]) -> Result<()> {
        let json = serde_json::to_string(relays)?;
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO hosted_peer_relays(peer_id,relays_json,updated_at_ms) VALUES(?1,?2,?3) ON CONFLICT(peer_id) DO UPDATE SET relays_json=excluded.relays_json,updated_at_ms=excluded.updated_at_ms",
            params![peer_id, json, now],
        )?;
        self.conn.execute(
            "DELETE FROM hosted_peer_relays WHERE peer_id NOT IN (SELECT peer_id FROM hosted_peer_relays ORDER BY updated_at_ms DESC, peer_id ASC LIMIT 256)",
            [],
        )?;
        Ok(())
    }

    pub fn hosted_peer_relays(&self, peer_id: &str) -> Result<Vec<String>> {
        let q = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='hosted_peer_relays')";
        if !self.conn.query_row(q, [], |r| r.get::<_, bool>(0))? {
            return Ok(Vec::new());
        }
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT relays_json FROM hosted_peer_relays WHERE peer_id=?1",
                [peer_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    pub fn has_pending_hosted_request_routes(&self, now: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM remote_request_routes WHERE state='pending_hosted' AND deadline_ms>?1)",
            [now],
            |r| r.get(0),
        )?)
    }

    pub fn prune_expired_pending_hosted_routes(&mut self, now: i64) -> Result<Option<i64>> {
        self.conn.execute(
            "DELETE FROM remote_request_routes WHERE state='pending_hosted' AND deadline_ms<=?1",
            [now],
        )?;
        Ok(self.conn.query_row(
            "SELECT MIN(deadline_ms) FROM remote_request_routes WHERE state='pending_hosted'",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )?)
    }

    pub fn enqueue_reply(&mut self, e: &TeamReplyOutboxEntry) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO team_reply_outbox(request_id,peer_id,payload_json,attempts,next_retry_ms,deadline_ms) VALUES(?1,?2,?3,?4,?5,?6)",
            params![&e.request_id, &e.peer_id, &e.payload_json, e.attempts, e.next_retry_ms, e.deadline_ms],
        )?;
        Ok(())
    }

    pub fn due_replies(&self, now: i64) -> Result<Vec<TeamReplyOutboxEntry>> {
        query_json(
            &self.conn,
            "SELECT json_object('requestId',request_id,'peerId',peer_id,'payloadJson',payload_json,'attempts',attempts,'nextRetryMs',next_retry_ms,'deadlineMs',deadline_ms) FROM team_reply_outbox WHERE next_retry_ms<=?1 ORDER BY next_retry_ms ASC,request_id ASC",
            &[&now],
        )
    }

    pub fn mark_reply_attempt(&mut self, id: &str, next_retry_ms: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE team_reply_outbox SET attempts=attempts+1,next_retry_ms=?2 WHERE request_id=?1",
            params![id, next_retry_ms],
        )? > 0)
    }

    pub fn ack_reply(&mut self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM team_reply_outbox WHERE request_id=?1", [id])?
            > 0)
    }

    pub fn record_share_read(&mut self, share_id: &str, at_ms: i64) -> Result<()> {
        self.conn.execute("INSERT INTO share_activity(share_id,last_read_at_ms) VALUES(?1,?2) ON CONFLICT(share_id) DO UPDATE SET last_read_at_ms=excluded.last_read_at_ms", params![share_id, at_ms])?;
        Ok(())
    }

    pub fn record_share_request(&mut self, share_id: &str, peer: &str, at_ms: i64) -> Result<()> {
        self.conn.execute("INSERT INTO share_activity(share_id,last_request_at_ms,last_request_peer) VALUES(?1,?2,?3) ON CONFLICT(share_id) DO UPDATE SET last_request_at_ms=excluded.last_request_at_ms,last_request_peer=excluded.last_request_peer", params![share_id, at_ms, peer])?;
        Ok(())
    }

    pub fn get_share_activity(&self, share_id: &str) -> Result<Option<ShareActivity>> {
        self.query_one(
            "SELECT json_object('shareId',share_id,'lastReadAtMs',last_read_at_ms,'lastRequestAtMs',last_request_at_ms,'lastRequestPeer',last_request_peer) FROM share_activity WHERE share_id=?1",
            &[&share_id],
        )
    }

    /// Erases all user/share identifiers (including revocation target IDs) for
    /// local history deletion while advancing the monotonic `share_set_version`
    /// so peers synchronizing with this host observe the newer empty share set.
    /// When this daemon has ever participated in hosted directory sharing, also
    /// arms a durable monotonic `pending_host_clear_seq` and raises the
    /// `user_version = 3` rollback fence atomically so offline local erasure
    /// succeeds immediately while hosted sharing fails closed until the server
    /// confirms the clear.
    pub fn clear_history_preserving_identity(&mut self) -> Result<()> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let (next_ver, host_id) = (bump_version(&tx)?, read_meta(&tx, META_HOST_ID)?);
            let prev_owner = read_meta(&tx, META_DIRECTORY_OWNER)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let had_server_state: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM directory_share_versions \
                 WHERE remote_version > 0 OR revoked_remote_version > 0 OR remote_share_id != '' OR ever_published != 0)",
                [],
                |r| r.get(0),
            )?;
            let prev_applied = read_meta_i64(&tx, META_APPLIED_VERSION)?;
            let prev_clear_seq = read_meta_i64(&tx, META_HOST_CLEAR_SEQ)?;
            let prev_pending_seq = read_meta_i64(&tx, META_PENDING_HOST_CLEAR_SEQ)?;
            let needs_server_clear =
                prev_owner.is_some() || prev_applied > 0 || had_server_state || prev_pending_seq > 0;
            tx.execute_batch("DELETE FROM team_share_acl; DELETE FROM team_shares; DELETE FROM team_share_revocations; DELETE FROM directory_share_versions; DELETE FROM hosted_peer_relays; DELETE FROM remote_routes; DELETE FROM remote_request_routes; DELETE FROM team_reply_outbox; DELETE FROM share_activity; DELETE FROM team_meta;")?;
            write_meta(&tx, META_SHARE_SET_VERSION, &next_ver.to_string())?;
            if let Some(host) = host_id {
                write_meta(&tx, META_HOST_ID, &host)?;
            }
            if needs_server_clear {
                let next_clear_seq = prev_clear_seq.max(prev_pending_seq).saturating_add(1).max(1);
                write_meta(&tx, META_HOST_CLEAR_SEQ, &next_clear_seq.to_string())?;
                write_meta(
                    &tx,
                    META_PENDING_HOST_CLEAR_SEQ,
                    &next_clear_seq.to_string(),
                )?;
                if let Some(owner) = prev_owner {
                    write_meta(&tx, META_DIRECTORY_OWNER, &owner)?;
                }
                tx.execute_batch(&format!(
                    "PRAGMA user_version={HOST_CLEAR_FENCE_SCHEMA_VERSION};"
                ))?;
            } else if prev_clear_seq > 0 {
                write_meta(&tx, META_HOST_CLEAR_SEQ, &prev_clear_seq.to_string())?;
            }
            tx.commit()?;
            if let Err(err) = db.conn.execute_batch("VACUUM;") {
                warn!(error = %format!("{err:#}"), "could not VACUUM team-sharing.sqlite after history clear");
            }
            Ok(())
        })
    }

    pub(crate) fn purge_thread(&mut self, thread_id: &str) -> Result<()> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let q = "SELECT id FROM team_shares WHERE target_kind='thread' AND target_id=?1";
            if let Some(sid) = tx
                .query_row(q, [thread_id], |r| r.get::<_, String>(0))
                .optional()?
            {
                Self::revoke_row(&tx, &sid, "thread", thread_id)?;
            }
            let r1 = "DELETE FROM remote_request_routes WHERE caller_thread_id=?1";
            let r2 = "DELETE FROM remote_routes WHERE object_kind='thread' AND object_id=?1";
            tx.execute(r1, [thread_id])?;
            tx.execute(r2, [thread_id])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn blocking_move_entries(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (sql, label) in [
            ("SELECT count(*) FROM team_shares", "active team share(s)"),
            (
                "SELECT count(*) FROM team_reply_outbox",
                "unsent team-sharing reply(ies)",
            ),
        ] {
            let n: i64 = self.conn.query_row(sql, [], |r| r.get(0))?;
            if n > 0 {
                out.push(format!("{n} {label}"));
            }
        }
        let n: i64 = self.conn.query_row(
            "SELECT count(*) FROM remote_request_routes WHERE state='pending_hosted' AND deadline_ms>?1",
            [now_ms()],
            |r| r.get(0),
        )?;
        if n > 0 {
            out.push(format!("{n} pending hosted team request route(s)"));
        }
        if read_meta_i64(&self.conn, META_PENDING_HOST_CLEAR_SEQ)? > 0 {
            out.push("1 pending hosted team host clear".into());
        }
        Ok(out)
    }

    pub(crate) fn clear_move_entries(&mut self) -> Result<Vec<String>> {
        self.durable(|db| {
            let tx = db.write_tx()?;
            let mut cleared = Vec::new();
            let n: i64 = tx.query_row("SELECT count(*) FROM team_shares", [], |r| r.get(0))?;
            if n > 0 {
                let non_peers: Vec<(String, String)> = tx
                    .prepare(
                        "SELECT target_kind, target_id FROM team_shares WHERE audience_kind!='peers'",
                    )?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let (v, at) = (bump_version(&tx)?, now_ms());
                let sql = "INSERT OR REPLACE INTO team_share_revocations(target_kind,target_id,revoked_version,revoked_at_ms) SELECT target_kind,target_id,?1,?2 FROM team_shares";
                tx.execute(sql, params![v, at])?;
                for (tk, tid) in non_peers {
                    Self::mark_dir_pending_tx(&tx, (&tk, &tid), "revoke", None, v, None)?;
                }
                tx.execute("DELETE FROM team_shares", [])?;
                cleared.push(format!("{n} active team share(s)"));
            }
            for (sql, label) in [
                ("DELETE FROM team_reply_outbox", "unsent team-sharing reply(ies)"),
                ("DELETE FROM remote_request_routes", "pending team request route(s)"),
            ] {
                let n = tx.execute(sql, [])?;
                if n > 0 {
                    cleared.push(format!("{n} {label}"));
                }
            }
            tx.execute("DELETE FROM share_activity", [])?;
            tx.execute("DELETE FROM hosted_peer_relays", [])?;
            tx.commit()?;
            Ok(cleared)
        })
    }

    #[cfg(test)]
    pub(crate) fn exec_batch_for_test(&self, sql: &str) -> Result<()> {
        self.conn.execute_batch(sql)?;
        Ok(())
    }
}
