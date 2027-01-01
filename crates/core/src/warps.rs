/// Peer link capability indicating a daemon persists and inherits
/// `Warp::standing_orders` on its threads.
pub const WARP_STANDING_ORDERS_CAPABILITY: &str = "warp-standing-orders";

/// Verifies every remote host in `hosts` is connected and advertises
/// [`WARP_STANDING_ORDERS_CAPABILITY`] before applying or joining non-empty
/// warp standing orders across hosts.
pub(crate) fn require_warp_orders_support<'a>(
    core: &Core,
    hosts: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let own = core.state.host.as_str();
    let mut seen = std::collections::HashSet::new();
    for host in hosts {
        if host.is_empty() || host == own || !seen.insert(host) {
            continue;
        }
        let Some(peer) = core.state.peers.get(host) else {
            bail!(
                "Cannot use warp standing orders while remote host {host} is offline or unlinked; connect and update River Pilot on {host} first"
            );
        };
        if !peer.session.connected() {
            bail!(
                "Cannot use warp standing orders while {} ({host}) is offline",
                peer.name
            );
        }
        if !peer.runs(WARP_STANDING_ORDERS_CAPABILITY) {
            bail!(
                "{} ({host}) runs an older River Pilot that ignores warp standing orders; update River Pilot there before setting or joining ordered warps",
                peer.name
            );
        }
    }
    Ok(())
}

/// Verifies every known linked host (configured in `hosts.toml`, registered in
/// `Peers` even if currently disconnected, or hosting any warp member) is
/// connected and advertises [`WARP_STANDING_ORDERS_CAPABILITY`] before setting
/// non-empty warp standing orders.
pub(crate) fn require_local_peers_support_warp_orders<'a>(
    core: &Core,
    store: &Store,
    extra_hosts: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    if let Some(name) = core
        .state
        .peers
        .unready_personal_peer_names()
        .into_iter()
        .next()
    {
        bail!(
            "Cannot set warp standing orders while linked host {name:?} is disconnected or outdated; connect and update River Pilot on {name:?} first"
        );
    }
    let mut shared_hosts = store.remembered_shared_hosts().unwrap_or_default();
    for peer in core.state.peers.all() {
        if peer.is_shared() {
            shared_hosts.insert(peer.host.clone());
        } else {
            shared_hosts.remove(&peer.host);
        }
    }
    let mut host_ids: Vec<String> = extra_hosts.into_iter().map(str::to_owned).collect();
    host_ids.extend(core.state.peers.personal_peer_host_ids());
    host_ids.extend(
        store
            .threads()?
            .into_iter()
            .filter(|t| t.host != core.state.host)
            .map(|t| t.host),
    );
    host_ids.extend(store.remembered_peer_hosts()?);
    host_ids.retain(|host| !shared_hosts.contains(host));
    let refs: Vec<&str> = host_ids.iter().map(String::as_str).collect();
    require_warp_orders_support(core, refs)
}

/// Transitive compatibility gate across multi-hop linked meshes (`A–B–C`):
/// checks every direct peer of this host, then queries every connected peer
/// not yet in `visited` so downstream legacy/offline hosts block setting warp
/// standing orders before any warp update can be relayed.
pub(crate) fn require_mesh_supports_warp_orders<'a>(
    core: &'a Core,
    visited: &'a mut HashSet<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        {
            let store = core.state.store.lock();
            require_local_peers_support_warp_orders(core, &store, [])?;
        }
        visited.insert(core.state.host.clone());
        let peer_ids: Vec<String> = core
            .state
            .peers
            .personal_peer_host_ids()
            .into_iter()
            .filter(|id| !visited.contains(id))
            .collect();
        for peer_id in peer_ids {
            if visited.contains(&peer_id) {
                continue;
            }
            let Some(peer) = core.state.peers.get(&peer_id) else {
                bail!(
                    "Cannot set warp standing orders while linked host {peer_id} is offline; connect and update River Pilot there first"
                );
            };
            if !peer.session.connected() {
                bail!(
                    "Cannot set warp standing orders while {} ({peer_id}) is offline; connect and update River Pilot there first",
                    peer.name
                );
            }
            if !peer.runs(WARP_STANDING_ORDERS_CAPABILITY) {
                bail!(
                    "{} ({peer_id}) runs an older River Pilot that ignores warp standing orders; update River Pilot there before setting warp standing orders",
                    peer.name
                );
            }
            visited.insert(peer_id.clone());
            let visited_list: Vec<&str> = visited.iter().map(String::as_str).collect();
            let req = crate::session::Request::PeerEvent {
                id: format!("warp-orders-ready-{}", Uuid::new_v4()),
                body: json!({"op": "warp_orders_ready", "visited": visited_list}),
            };
            crate::peers::forward(core, &peer_id, req)
                .await
                .with_context(|| {
                    format!("checking downstream peers of {} ({peer_id})", peer.name)
                })?;
        }
        Ok(())
    })
}

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};
use uuid::Uuid;

use crate::{
    app::Core,
    delegation::{PeerKind, RequestState},
    journal::JournalActor,
    model::{Delegation, Placement, Role, Status, Thread},
    queue::{Delivery, QueueState},
    store::{Store, rows},
    warp_budget::WarpBudget,
};

const COLORS: u8 = 14;
/// Longest `warp wait` goes without re-reading its threads when no commit
/// on the store's write connection wakes it (`log::COMMITTED`).
const WAIT_RECHECK: Duration = Duration::from_secs(5);
/// Least time between two reads of a `warp wait`'s threads: the commits of
/// a streaming turn come every few milliseconds, and one read covers all
/// that came before it.
const WAIT_COALESCE: Duration = Duration::from_millis(25);
pub(crate) const READER_PERMITS: usize = 4;

/// Which row gives a warp its place. An unmarked move must keep the order
/// older phones and the desktop use, even if a replica's child arrived first.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WarpAnchor {
    #[default]
    Member,
    Root,
}

impl WarpAnchor {
    pub(crate) fn is_member(&self) -> bool {
        *self == Self::Member
    }
}

// Resolve the same links once for finding the drop target and writing the
// order. A reviewer and a delegated sibling must keep their relative order.
enum Families {
    Stored,
    Displayed(HashMap<String, String>),
}

impl Families {
    fn parent<'a>(&'a self, thread: &'a Thread) -> Option<&'a str> {
        match self {
            Self::Stored => thread.parent.as_deref(),
            Self::Displayed(parents) => parents.get(&thread.id).map(String::as_str),
        }
    }

    fn displayed(threads: &[Thread]) -> Self {
        let rows: HashMap<_, _> = threads
            .iter()
            .filter(|t| !t.deleted)
            .map(|t| (&t.id, t))
            .collect();
        let mut parents = HashMap::new();
        for &child in rows.values() {
            // Like threadTree.ts, only a reviewer's cycle check follows authors.
            let reviewer = child.parent.is_none();
            let above = |row: &Thread| {
                let id = match &row.role {
                    Some(Role::Reviewer { author }) if reviewer => author,
                    _ => row.parent.as_ref()?,
                };
                rows.get(id).copied()
            };
            let Some(parent) = above(child) else { continue };
            if child.warp != parent.warp
                || (child.placement != parent.placement
                    && (reviewer || child.delegation != Some(Delegation::Finished)))
            {
                continue;
            }
            let mut seen = HashSet::from([&child.id]);
            if std::iter::successors(Some(parent), |row| above(row)).all(|row| seen.insert(&row.id))
            {
                parents.insert(child.id.clone(), parent.id.clone());
            }
        }
        Self::Displayed(parents)
    }
}

/// A named group of threads. Membership is `Thread::warp`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Warp {
    pub id: String,
    pub name: String,
    pub color: u8,
    #[serde(default, skip_serializing_if = "crate::style::WarpStyle::is_empty")]
    pub style: crate::style::WarpStyle,
    /// The host id of the shared daemon that owns this warp, for one copied
    /// from a shared daemon linked one way: it holds only that host's
    /// threads, and no personal warp is merged with it. Written into the
    /// warp's body, as it replicates, and kept in `shared_warps` too, which
    /// `Store::warps` reads first: a body written again without it (by an
    /// older build or a peer) keeps its owner.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "sharedHost"
    )]
    pub shared_host: Option<String>,
    /// Lane-wide standing orders inherited live by every thread in this warp
    /// on each turn via `Durable::ThreadInstructions`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "standingOrders"
    )]
    pub standing_orders: Option<String>,
    /// The warp's token budget on this host (`warp_budget`). Read from its own
    /// table, whatever a stored body or a peer's copy says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<WarpBudget>,
}

impl Warp {
    pub fn standing_orders_str(&self) -> &str {
        self.standing_orders.as_deref().unwrap_or("")
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WarpOp {
    List,
    Create {
        name: String,
    },
    SetOrders {
        /// Warp id or name. set_orders: the warp whose standing orders to set; omit for this thread's warp. dissolve: the warp to remove; threads, parent relationships, files, and worktrees are preserved. assign: omit to take the thread out of its warp. spawn: the warp to spawn into; omit for this thread's warp. Another warp than this thread's needs relationship=top_level and a thread that acts for the user.
        warp: Option<String>,
        /// Lane-wide standing orders inherited live by every thread in the warp; empty clears.
        standing_orders: String,
    },
    Dissolve {
        /// Warp id or name. set_orders: the warp whose standing orders to set; omit for this thread's warp. dissolve: the warp to remove; threads, parent relationships, files, and worktrees are preserved. assign: omit to take the thread out of its warp. spawn: the warp to spawn into; omit for this thread's warp. Another warp than this thread's needs relationship=top_level and a thread that acts for the user.
        warp: String,
    },
    Assign {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        thread: Option<String>,
        /// Warp id or name. set_orders: the warp whose standing orders to set; omit for this thread's warp. dissolve: the warp to remove; threads, parent relationships, files, and worktrees are preserved. assign: omit to take the thread out of its warp. spawn: the warp to spawn into; omit for this thread's warp. Another warp than this thread's needs relationship=top_level and a thread that acts for the user.
        warp: Option<String>,
        /// assign: true also moves the warp above every other thread in the thread's placement.
        #[serde(default)]
        top: bool,
        /// spawn: the linked host to create the thread on, by name or id; omit for this thread's host. assign with top, and act with move_thread or move_warp: the host whose sidebar to reorder, by name; omit for this thread's host. Sidebar order belongs to each host, not to a thread's owner.
        host: Option<String>,
    },
    Spawn {
        /// The new thread's name in the sidebar; ≤40 characters, with task details in prompt.
        #[serde(deserialize_with = "crate::tools::deserialize_title")]
        title: String,
        /// The new thread's first message: everything it needs, since it starts with no context.
        prompt: String,
        /// Warp id or name. set_orders: the warp whose standing orders to set; omit for this thread's warp. dissolve: the warp to remove; threads, parent relationships, files, and worktrees are preserved. assign: omit to take the thread out of its warp. spawn: the warp to spawn into; omit for this thread's warp. Another warp than this thread's needs relationship=top_level and a thread that acts for the user.
        warp: Option<String>,
        /// spawn: create a warp with this name and spawn into it; relationship=top_level, and only for a thread that acts for the user.
        new_warp: Option<String>,
        /// spawn: working directory; omit to share this thread's worktree. With host, a folder on that host; omit for its default folder.
        cwd: Option<String>,
        /// spawn: the linked host to create the thread on, by name or id; omit for this thread's host. assign with top, and act with move_thread or move_warp: the host whose sidebar to reorder, by name; omit for this thread's host. Sidebar order belongs to each host, not to a thread's owner.
        host: Option<String>,
        /// spawn: a listed model ID or a unique nickname; a nickname matching several versions of one family resolves to the configured reviewer model when it is one of them, else to the latest. Omit for this thread's model, or for role=reviewer the configured reviewer model, gpt-6-astra by default.
        model: Option<String>,
        /// spawn: reasoning effort; omit for this thread's effort, or for role=reviewer the configured reviewer effort if one is set.
        effort: Option<String>,
        /// Tokens; one of the model's listed tiers (e.g. 1000000 for a 1m window); omit for the model's default.
        context_window: Option<u64>,
        /// child (default): a delegated child accepted with finish. top_level: an independent sibling in the warp; its result still returns to this request's caller.
        #[serde(default)]
        relationship: SpawnRelationship,
        /// Keep the thread alive with a heartbeat tick every tick_minutes.
        persistent: Option<SpawnPersistence>,
        /// reviewer: recorded in the thread's first message as "Role: reviewer".
        role: Option<SpawnRole>,
    },
    Finish {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        thread: String,
    },
    Acknowledge {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        thread: String,
        /// acknowledge: the result reviewed, as the child's delivery id (shown by read_thread and warp wait while it awaits review). A result the child has since replaced is refused, so review the current one first.
        delivery: String,
    },
    Act {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        thread: String,
        /// act: what the user could do on that thread, as {"action": name, ...fields}: resume (request), stop, roll (note: it clears that thread's history and scratchpad, keeps its instructions, standing orders, watches, board and PRs, and has it rebuild from live state; never this thread), kill_thread, kill_thread_and_tools, cancel_tool (call), send_queued/edit_queued/delete_queued (request), set_placement (placement), set_hold (hold), set_persistent (persistent), set_unread (unread), dismiss_alert, dismiss_error, retry_setup, dismiss_setup, recreate_worktree; and, only when you act for the user, build_plan (id, revision), approve, set_model, set_title, set_instructions, make_independent, set_parent (parent: a thread in the same warp and sidebar section, on the same computer, that this thread, which has no parent, becomes a child of; make_independent undoes it), set_reports_to (thread, or null to clear), dismiss_need, restore_need, move_thread (position among the placement's other threads; warp, omit to keep its warp) and move_warp (warp, the thread's warp; placement; before, a thread outside the warp, or null for last).
        action: Value,
        /// spawn: the linked host to create the thread on, by name or id; omit for this thread's host. assign with top, and act with move_thread or move_warp: the host whose sidebar to reorder, by name; omit for this thread's host. Sidebar order belongs to each host, not to a thread's owner.
        host: Option<String>,
    },
    Report {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        #[serde(default)]
        thread: Option<String>,
    },
    Send {
        /// Thread ID. assign: omit for this thread. finish: your delegated child whose result you accept; no history or files are removed. acknowledge: your delegated child whose latest delivery you reviewed; the delegation continues and its next delivery awaits review again. act: the thread to act on. send: any thread, in any warp. report: the thread this one answers to; omit it to stop reporting to any thread.
        thread: String,
        /// send: the message.
        text: String,
        /// request starts work with an automatic result. message/blocker are reliable events. review is a reliable event carrying an advisory peer review: non-binding findings the recipient weighs and adopts, adapts, or rejects at its discretion. progress replaces pending progress for the same request.
        #[serde(default)]
        kind: SendKind,
        /// Request ID for progress. Omit to use this thread's active request from the recipient.
        request: Option<String>,
    },
    Wait {
        /// wait: thread IDs in this thread's warp, or any non-retired threads when this thread acts for the user.
        threads: Vec<String>,
        /// wait: report the current state after this long. Default 30, max 360.
        timeout_minutes: Option<u64>,
    },
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SpawnRelationship {
    #[default]
    Child,
    TopLevel,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub struct SpawnPersistence {
    pub tick_minutes: u64,
}

#[derive(Clone, Copy, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SpawnRole {
    Reviewer,
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendKind {
    Request,
    #[default]
    Message,
    Progress,
    Blocker,
    Review,
}

impl Store {
    pub fn warps(&self) -> Result<Vec<Warp>> {
        let mut query = self.conn.prepare(
            "SELECT w.body, s.host_id, b.token_limit, b.used FROM warps w LEFT JOIN shared_warps s ON s.warp_id = w.id LEFT JOIN warp_budgets b ON b.warp_id = w.id ORDER BY w.rowid",
        )?;
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    warp_budget(row)?,
                ))
            })?
            .map(|row| {
                let (body, shared_host, budget) = row?;
                owned_warp(&body, shared_host, budget)
            })
            .collect()
    }

    pub fn warp(&self, id: &str) -> Result<Warp> {
        let (body, shared_host, budget): (String, Option<String>, _) = self
            .conn
            .query_row(
                "SELECT w.body, s.host_id, b.token_limit, b.used FROM warps w LEFT JOIN shared_warps s ON s.warp_id = w.id LEFT JOIN warp_budgets b ON b.warp_id = w.id WHERE w.id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, warp_budget(row)?)),
            )
            .optional()?
            .with_context(|| format!("Warp not found: {id}"))?;
        owned_warp(&body, shared_host, budget)
    }

    /// The warp a tool argument names: its id, else its unique name, else its
    /// unique name ignoring case.
    pub fn resolve_warp(&self, id_or_name: &str) -> Result<Warp> {
        let warps = self.warps()?;
        if let Some(warp) = warps.iter().find(|warp| warp.id == id_or_name) {
            return Ok(warp.clone());
        }
        let mut named: Vec<&Warp> = warps
            .iter()
            .filter(|warp| warp.name == id_or_name)
            .collect();
        if named.is_empty() {
            let wanted = id_or_name.to_lowercase();
            named = warps
                .iter()
                .filter(|warp| warp.name.to_lowercase() == wanted)
                .collect();
        }
        match named.as_slice() {
            [] => bail!("No warp has the id or name {id_or_name:?}"),
            [warp] => Ok((*warp).clone()),
            several => bail!(
                "Several warps are named {id_or_name:?}; pass the warp id: {}",
                several
                    .iter()
                    .map(|warp| format!("{} ({})", warp.name, warp.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    pub(crate) fn save_warp(&self, warp: &Warp) -> Result<()> {
        let body = serde_json::to_string(warp)?;
        crate::store::atomically_conn(&self.conn, "save_warp", |conn| {
            conn.execute(
                "INSERT INTO warps VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                params![warp.id, &body],
            )?;
            if let Some(host) = &warp.shared_host {
                conn.execute(
                    "INSERT INTO shared_warps(warp_id, host_id) VALUES(?1,?2) ON CONFLICT(warp_id) DO UPDATE SET host_id=excluded.host_id",
                    params![warp.id, host],
                )?;
            }
            Ok(())
        })
    }

    pub(crate) fn new_warp(&self, name: &str) -> Result<Warp> {
        let used: HashSet<u8> = self.warps()?.iter().map(|w| w.color).collect();
        Ok(Warp {
            id: Uuid::new_v4().to_string(),
            name: warp_name(name)?,
            color: (0..COLORS)
                .find(|color| !used.contains(color))
                .unwrap_or((used.len() % usize::from(COLORS)) as u8),
            style: crate::style::WarpStyle::default(),
            shared_host: None,
            standing_orders: None,
            budget: None,
        })
    }

    /// Refuses a new warp name that a warp of this daemon's already has, in
    /// any case. A shared daemon's warps are named on that daemon.
    pub fn refuse_taken_warp_name(&self, name: &str) -> Result<()> {
        let wanted = warp_name(name)?.to_lowercase();
        if let Some(warp) = self
            .warps()?
            .into_iter()
            .find(|warp| warp.shared_host.is_none() && warp.name.to_lowercase() == wanted)
        {
            bail!(
                "A warp named {:?} already exists (id {}); assign threads to it or choose another name",
                warp.name,
                warp.id
            );
        }
        Ok(())
    }

    pub fn create_warp(&mut self, name: &str) -> Result<Warp> {
        let warp = self.new_warp(name)?;
        self.save_warp(&warp)?;
        Ok(warp)
    }

    pub fn update_warp(&mut self, id: &str, name: Option<&str>, color: Option<u8>) -> Result<Warp> {
        let mut warp = self.warp(id)?;
        if let Some(name) = name {
            warp.name = warp_name(name)?;
        }
        if let Some(color) = color {
            warp.color = color % COLORS;
        }
        self.save_warp(&warp)?;
        Ok(warp)
    }

    pub fn set_warp_standing_orders(&mut self, id: &str, standing_orders: &str) -> Result<Warp> {
        let trimmed = standing_orders.trim();
        if trimmed.len() > crate::instructions::MAX_BYTES {
            bail!(
                "Warp standing orders are {} bytes; the limit is {} bytes. Trim them before saving",
                trimmed.len(),
                crate::instructions::MAX_BYTES
            );
        }
        let warp = self.warp(id)?;
        for member in self.members_of(&[warp.id.as_str()])? {
            if member.placement == Placement::Retired {
                continue;
            }
            let effective = crate::instructions::composed_with_warp(
                &member.instructions,
                trimmed,
                &member.standing_orders,
            )
            .len();
            if effective > crate::instructions::MAX_BYTES {
                bail!(
                    "Warp standing orders would push thread {} effective instructions to {effective} bytes (limit {} bytes). Trim them before saving",
                    member.id,
                    crate::instructions::MAX_BYTES
                );
            }
        }
        let mut warp = warp;
        warp.standing_orders = Some(trimmed.to_owned());
        let body = serde_json::to_string(&warp)?;
        crate::store::atomically_conn(&self.conn, "set_warp_standing_orders", |conn| {
            conn.execute(
                "INSERT INTO warps VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                params![warp.id, &body],
            )?;
            if let Some(host) = &warp.shared_host {
                conn.execute(
                    "INSERT INTO shared_warps(warp_id, host_id) VALUES(?1,?2) ON CONFLICT(warp_id) DO UPDATE SET host_id=excluded.host_id",
                    params![warp.id, host],
                )?;
            }
            crate::store::sync_flag_schema_version_conn(conn)?;
            Ok(())
        })?;
        Ok(warp)
    }

    /// Dissolves a warp. Its threads keep their places, unwarped. The journal
    /// gets one `warp_dissolved` entry instead of a move per thread.
    pub fn delete_warp(&mut self, id: &str) -> Result<Vec<Thread>> {
        let warp = self.warps()?.into_iter().find(|warp| warp.id == id);
        let mut members = self.members_of(&[id])?;
        for member in &members {
            crate::delegation::keeps_pin(member, member.placement, None)?;
        }
        let retired = members
            .iter()
            .filter(|t| t.placement == Placement::Retired)
            .count();
        // Commit under `PRAGMA synchronous = FULL` (+ macOS `fullfsync = ON`)
        // so SQLite flushes `-wal` before updating `-shm` visibility; no
        // independent replication reader can observe a permanent
        // `dissolved_warps` tombstone before the dissolution is durable.
        self.with_durable_commit(|store| {
            let tx = store.conn.transaction()?;
            if let Some(warp) = warp {
                let data = json!({"warp":warp.id,"warpName":warp.name,"threads":members.len(),"retired":retired});
                tx.execute(
                    "INSERT INTO journal(thread_id,kind,text,data) SELECT thread_id,'warp_dissolved','Warp dissolved',?1 FROM journal_actor WHERE singleton=1 AND (thread_id IS NULL OR thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1))",
                    [serde_json::to_string(&data)?],
                )?;
            }
            dissolve(&tx, &[id], &mut members)?;
            tx.commit()?;
            Ok(members)
        })
    }

    /// The ids of every warp this store has seen dissolved, here or on a
    /// linked host.
    pub fn dissolved_warps(&self) -> Result<Vec<String>> {
        self.conn
            .prepare("SELECT id FROM dissolved_warps ORDER BY rowid")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()
            .context("reading dissolved warps")
    }

    /// Dissolves here the warps another host dissolved, and settles any
    /// warp or membership that came back since its warp was dissolved: an
    /// older build or a stale peer may have written one. No journal entry:
    /// the host that dissolved a warp wrote it. Returns the threads that
    /// left a warp, or `None` when nothing changed.
    /// A shared daemon's warps are no personal host's to dissolve: they
    /// are left alone.
    pub fn forget_dissolved_warps(&mut self, ids: &[String]) -> Result<Option<Vec<Thread>>> {
        Ok(self
            .forget_dissolved_warps_with_ids(ids)?
            .map(|(members, _)| members))
    }

    pub(crate) fn forget_dissolved_warps_with_ids(
        &mut self,
        ids: &[String],
    ) -> Result<Option<(Vec<Thread>, Vec<String>)>> {
        let shared_ids = self.shared_warp_ids()?;
        let known: Vec<String> = self
            .dissolved_warps()?
            .into_iter()
            .filter(|id| !shared_ids.contains(id))
            .collect();
        let mut dissolved: Vec<&str> = known.iter().map(String::as_str).collect();
        let learned: Vec<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| !shared_ids.contains(*id) && !dissolved.contains(id))
            .collect();
        dissolved.extend(&learned);
        let present = self
            .warps()?
            .iter()
            .any(|warp| warp.shared_host.is_none() && dissolved.contains(&warp.id.as_str()));
        let mut members = self.members_of(&dissolved)?;
        if learned.is_empty() && !present && members.is_empty() {
            return Ok(None);
        }
        let accepted: Vec<String> = dissolved.iter().map(|s| (*s).to_owned()).collect();
        let tx = self.conn.savepoint()?;
        dissolve(&tx, &dissolved, &mut members)?;
        tx.commit()?;
        Ok(Some((members, accepted)))
    }

    /// Makes the warps shared daemon `peer` owns personal warps again: the
    /// user removed it and added it back as a personal host. The warps it
    /// dissolved while shared are dissolved here like any other.
    pub(crate) fn clear_shared_warps_for_peer(&self, peer: &str) -> Result<()> {
        crate::store::atomically_conn(&self.conn, "clear_shared_warps", |conn| {
            let ids: Vec<String> = conn
                .prepare("SELECT warp_id FROM shared_warps WHERE host_id=?1")?
                .query_map([peer], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for id in &ids {
                if let Some(body) = conn
                    .query_row("SELECT body FROM warps WHERE id=?1", [id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?
                    && let Ok(mut warp) = serde_json::from_str::<Warp>(&body)
                    && warp.shared_host.as_deref() == Some(peer)
                {
                    warp.shared_host = None;
                    conn.execute(
                        "UPDATE warps SET body=?2 WHERE id=?1",
                        params![warp.id, serde_json::to_string(&warp)?],
                    )?;
                }
            }
            conn.execute(
                "INSERT OR IGNORE INTO dissolved_warps(id) SELECT warp_id FROM shared_dissolved_warps WHERE host_id=?1",
                [peer],
            )?;
            conn.execute(
                "DELETE FROM shared_dissolved_warps WHERE host_id=?1",
                [peer],
            )?;
            conn.execute("DELETE FROM shared_warps WHERE host_id=?1", [peer])?;
            Ok(())
        })
    }

    /// Gives `peer`, a personal host that is now a shared daemon, the warps
    /// here whose live threads are all its own: they are its warps, which
    /// it named while it linked two ways. A warp dissolved here, or with a
    /// thread of another host's, stays as it is.
    pub(crate) fn reconcile_shared_warps_for_peer(&self, peer: &str) -> Result<()> {
        if !self.remembered_observed(peer)? {
            return Ok(());
        }
        let dissolved: HashSet<String> = self.dissolved_warps()?.into_iter().collect();
        for mut warp in self.warps()? {
            if warp.shared_host.is_some() || dissolved.contains(&warp.id) {
                continue;
            }
            let hosts: Vec<String> = self
                .conn
                .prepare(
                    "SELECT DISTINCT json_extract(body,'$.host') FROM threads \
                     WHERE json_extract(body,'$.warp')=?1 \
                     AND coalesce(json_extract(body,'$.deleted'), 0)=0",
                )?
                .query_map([&warp.id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if hosts.len() == 1 && hosts[0] == peer {
                warp.shared_host = Some(peer.to_owned());
                self.save_warp(&warp)?;
            }
        }
        Ok(())
    }

    /// Whether a shared daemon owns warp `id` here.
    pub(crate) fn is_shared_warp(&self, id: &str) -> Result<bool> {
        Ok(self.shared_warp_owner(id)?.is_some())
    }

    /// The host id of the shared daemon that owns warp `id` here, if one
    /// does (`shared_warps`), whether or not the warp is still here.
    pub(crate) fn shared_warp_owner(&self, id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT host_id FROM shared_warps WHERE warp_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Whether a shared daemon dissolved warp `id` (`shared_dissolved_warps`).
    pub(crate) fn is_shared_dissolved_warp(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM shared_dissolved_warps WHERE warp_id=?1",
                [id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Dissolves here the warps shared daemon `peer` says it dissolved,
    /// among those it owns here: a warp it does not own is not its to
    /// dissolve, whatever it names. Each is remembered as dissolved by it
    /// (`shared_dissolved_warps`), so a stale copy never brings it back, and
    /// its threads in one leave it. Returns those threads, or `None` when
    /// nothing changed.
    pub fn forget_dissolved_warps_for_shared(
        &mut self,
        peer: &str,
        ids: &[String],
    ) -> Result<Option<Vec<Thread>>> {
        Ok(self
            .forget_dissolved_warps_for_shared_with_ids(peer, ids)?
            .map(|(members, _)| members))
    }

    pub(crate) fn forget_dissolved_warps_for_shared_with_ids(
        &mut self,
        peer: &str,
        ids: &[String],
    ) -> Result<Option<(Vec<Thread>, Vec<String>)>> {
        let owned: HashSet<String> = self
            .conn
            .prepare("SELECT warp_id FROM shared_warps WHERE host_id=?1")?
            .query_map([peer], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let known: HashSet<String> = self
            .conn
            .prepare("SELECT warp_id FROM shared_dissolved_warps WHERE host_id=?1")?
            .query_map([peer], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let targeted: Vec<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| owned.contains(*id))
            .collect();
        let learned = targeted.iter().any(|id| !known.contains(*id));
        let present = self.warps()?.iter().any(|warp| {
            warp.shared_host.as_deref() == Some(peer) && targeted.contains(&warp.id.as_str())
        });
        let mut members: Vec<Thread> = self
            .threads()?
            .into_iter()
            .filter(|thread| {
                thread.host == peer
                    && thread
                        .warp
                        .as_deref()
                        .is_some_and(|warp| targeted.contains(&warp))
            })
            .collect();
        if !learned && !present && members.is_empty() {
            return Ok(None);
        }
        let accepted: Vec<String> = targeted.iter().map(|s| (*s).to_owned()).collect();
        let tx = self.conn.savepoint()?;
        for id in &targeted {
            tx.execute("DELETE FROM warps WHERE id=?1", [id])?;
            tx.execute(
                "INSERT OR IGNORE INTO shared_dissolved_warps(warp_id, host_id) VALUES(?1,?2)",
                params![id, peer],
            )?;
        }
        for thread in &mut members {
            thread.warp = None;
            tx.execute(
                "UPDATE threads SET body=?2 WHERE id=?1",
                params![thread.id, serde_json::to_string(thread)?],
            )?;
        }
        tx.commit()?;
        Ok(Some((members, accepted)))
    }

    fn shared_warp_ids(&self) -> Result<HashSet<String>> {
        self.conn
            .prepare("SELECT warp_id FROM shared_warps")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    /// Whether `id` names a dissolved warp.
    pub fn warp_dissolved(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM dissolved_warps WHERE id=?1",
                [id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub(crate) fn members_of(&self, warps: &[&str]) -> Result<Vec<Thread>> {
        Ok(self
            .threads()?
            .into_iter()
            .filter(|t| t.warp.as_deref().is_some_and(|warp| warps.contains(&warp)))
            .collect())
    }

    /// Counts a move of thread `id` a user made in `threads`, the rows the
    /// move wrote: `hub_rev` here, and `rev` too where this daemon owns it.
    pub fn count_move(&mut self, id: &str, mut threads: Vec<Thread>) -> Result<Vec<Thread>> {
        if let Some(thread) = threads.iter_mut().find(|thread| thread.id == id) {
            thread.hub_rev += 1;
            if self.owns(thread) {
                thread.rev += 1;
            }
            self.save_thread(thread)?;
        }
        Ok(threads)
    }

    pub fn reorder_warp(
        &mut self,
        warp: &str,
        placement: Placement,
        before: Option<&str>,
    ) -> Result<Vec<Thread>> {
        self.reorder_warp_at(warp, placement, before, WarpAnchor::Member)
    }

    pub(crate) fn reorder_warp_at(
        &mut self,
        warp: &str,
        placement: Placement,
        before: Option<&str>,
        anchor: WarpAnchor,
    ) -> Result<Vec<Thread>> {
        self.warp(warp)?;
        let mut threads = self.threads()?;
        let families = if anchor == WarpAnchor::Root && placement != Placement::Retired {
            let families = Families::displayed(&threads);
            // Stable: the first root anchors each warp, even if a child arrived first.
            threads.sort_by_cached_key(|t| families.parent(t).is_some());
            families
        } else {
            Families::Stored
        };
        let (members, mut rest): (Vec<_>, Vec<_>) = threads
            .into_iter()
            .filter(|thread| thread.placement == placement && !thread.deleted)
            .partition(|thread| thread.warp.as_deref() == Some(warp));
        if members.is_empty() {
            bail!("Warp {warp} has no threads in {placement:?}");
        }
        let position = if let Some(before) = before {
            let target = rest
                .iter()
                .position(|thread| thread.id == before)
                .with_context(|| {
                    format!("Warp drop target {before} is not outside warp {warp} in {placement:?}")
                })?;
            let inside_family = families
                .parent(&rest[target])
                .is_some_and(|id| rest.iter().any(|thread| thread.id == id));
            if inside_family {
                bail!("Cannot move a warp inside a delegated thread family");
            }
            rest[target]
                .warp
                .as_ref()
                .and_then(|warp| {
                    rest.iter()
                        .position(|thread| thread.warp.as_ref() == Some(warp))
                })
                .unwrap_or(target)
        } else {
            rest.len()
        };
        rest.splice(position..position, members);
        self.write_order_at(rest, Vec::new(), None, &families)
    }

    /// Puts a thread in `warp`, then moves that warp above every other
    /// thread in the thread's placement. Returns every thread either step
    /// changed, including family members in other placements.
    /// Both steps commit together or not at all (`Store::atomically`).
    pub(crate) fn set_thread_warp_first(
        &mut self,
        id: &str,
        warp: &str,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<Vec<Thread>> {
        self.atomically("assign_warp_first", |s| {
            let mut out = s.set_thread_warp(id, Some(warp), None, gate)?;
            let pl = s.thread(id)?.placement;
            let f = |t: &Thread| t.placement == pl && !t.deleted && t.warp.as_deref() != Some(warp);
            if let Some(first) = s.threads()?.into_iter().find(f) {
                let raised = s.reorder_warp(warp, pl, Some(&first.id))?;
                out.retain(|t| !raised.iter().any(|r| r.id == t.id));
                out.extend(raised);
            }
            Ok(out)
        })
    }

    /// Renumbers one placement's threads, keeping each warp's threads together.
    /// Retired is left as it is: `Store::patch` appends each thread that
    /// retires after every other, so retiring one rewrites no other row.
    pub fn arrange(&mut self, placement: Placement) -> Result<Vec<Thread>> {
        if placement == Placement::Retired {
            return Ok(Vec::new());
        }
        let list = self
            .threads()?
            .into_iter()
            .filter(|t| t.placement == placement)
            .collect();
        self.write_order(list, Vec::new(), None)
    }

    /// Stores `list` as one placement's order. Outside Retired, a warp's
    /// threads are pulled up to its first thread in the list, so every warp
    /// is one contiguous run, and positions count from 0. Retired, which the
    /// sidebar shows by recency, not by warp, keeps the positions its threads
    /// hold and gives the moved ones positions between their new neighbours
    /// (`retired_slots`), so a move rewrites only the threads it moved.
    /// Returns the threads of `list` whose position changed.
    pub(crate) fn write_order(
        &mut self,
        list: Vec<Thread>,
        moved: Vec<Thread>,
        vacated_warp: Option<&str>,
    ) -> Result<Vec<Thread>> {
        self.write_order_at(list, moved, vacated_warp, &Families::Stored)
    }

    fn write_order_at(
        &mut self,
        list: Vec<Thread>,
        moved: Vec<Thread>,
        vacated_warp: Option<&str>,
        families: &Families,
    ) -> Result<Vec<Thread>> {
        let runs = list
            .first()
            .is_some_and(|thread| thread.placement != Placement::Retired);
        let mut ordered = Vec::with_capacity(list.len());
        let mut placed = HashSet::new();
        for (index, thread) in list.iter().enumerate() {
            match thread.warp.as_ref().filter(|_| runs) {
                None => ordered.push(thread.clone()),
                Some(warp) if placed.insert(warp.clone()) => ordered.extend(
                    list[index..]
                        .iter()
                        .filter(|t| t.warp.as_ref() == Some(warp))
                        .cloned(),
                ),
                Some(_) => {}
            }
        }
        let mut children: HashMap<&str, Vec<&Thread>> = HashMap::new();
        for thread in &ordered {
            if let Some(parent) = families.parent(thread) {
                children.entry(parent).or_default().push(thread);
            }
        }
        let mut family_order = Vec::with_capacity(ordered.len());
        let mut emitted = HashSet::new();
        for thread in &ordered {
            let mut root = thread;
            let mut ancestors = HashSet::new();
            while let Some(parent) = families
                .parent(root)
                .and_then(|id| ordered.iter().find(|thread| thread.id == id))
            {
                if !ancestors.insert(root.id.clone()) {
                    bail!("Parent cycle in thread ordering");
                }
                root = parent;
            }
            append_family(root, &children, &mut emitted, &mut family_order);
        }
        let slots = if runs {
            (0..family_order.len() as i64).collect()
        } else {
            retired_slots(
                &family_order
                    .iter()
                    .map(|thread| thread.position)
                    .collect::<Vec<_>>(),
            )
        };
        let listed: HashSet<&str> = family_order
            .iter()
            .chain(&moved)
            .map(|thread| thread.id.as_str())
            .collect();
        let held: HashMap<String, (Thread, String)> = self
            .threads()?
            .into_iter()
            .filter(|thread| listed.contains(thread.id.as_str()))
            .map(|thread| {
                let body = serde_json::to_string(&thread)?;
                Ok((thread.id.clone(), (thread, body)))
            })
            .collect::<Result<_>>()?;
        // A savepoint, so that it nests in a caller's (`Store::atomically`).
        let tx = self.conn.savepoint()?;
        // A row is written only when it differs from the one held: every
        // write is a change-log entry that each peer and window is sent.
        let write = |thread: &Thread| -> Result<()> {
            let body = serde_json::to_string(thread)?;
            let old = held.get(&thread.id);
            if let Some((old, _)) = old {
                crate::delegation::keeps_pin(old, thread.placement, thread.warp.as_deref())?;
            }
            if old.map(|(_, body)| body) != Some(&body) {
                tx.execute(
                    "UPDATE threads SET body=?2 WHERE id=?1 AND json_extract(body,'$.deleted') IS NOT 1",
                    params![thread.id, body],
                )?;
            }
            Ok(())
        };
        for thread in &moved {
            write(thread)?;
        }
        let mut reordered = Vec::new();
        for (mut thread, position) in family_order.into_iter().zip(slots) {
            let shifted = thread.position != position;
            thread.position = position;
            write(&thread)?;
            if shifted {
                reordered.push(thread);
            }
        }
        // Empty here is not empty everywhere: a host linked through a peer
        // may still have threads in it. So no tombstone; only a dissolve
        // ends a warp on every host.
        if let Some(warp) = vacated_warp {
            tx.execute(
                "DELETE FROM warps WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM threads WHERE json_extract(body,'$.warp')=?1)",
                [warp],
            )?;
        }
        tx.commit()?;
        Ok(reordered)
    }

    /// The thread's turn ended or it is blocked on the user, and no queued
    /// message is about to start another turn.
    pub fn settled(&self, id: &str) -> Result<bool> {
        let thread = self.thread(id)?;
        if matches!(thread.status, Status::Running | Status::Delegating) {
            return Ok(false);
        }
        if thread.status == Status::Idle && !thread.queue_paused && self.unresolved_work(id)? {
            return Ok(false);
        }
        Ok(thread.status == Status::Waiting
            || thread.queue_paused
            || thread.placement == Placement::Retired
            || !self
                .queued(Some(id))?
                .iter()
                .any(|message| message.state != QueueState::Editing))
    }

    fn wait_report(&self, id: &str, since: &str) -> Result<Value> {
        let thread = self.thread(id)?;
        let milestones = rows(
            &self.conn,
            "SELECT body FROM milestones WHERE thread_id=?1 AND json_extract(body,'$.at')>=?2 ORDER BY rowid",
            params![id, since],
        )?;
        Ok(json!({
            "id": id,
            "title": thread.title,
            "status": thread.status,
            "settled": self.settled(id)?,
            "parent": thread.parent,
            "delegation": thread.delegation,
            "delivery": thread.delivery,
            "milestones": milestones,
        }))
    }
}

/// Spacing between Retired positions that `retired_slots` and
/// `Store::patch` leave where they can, so a later move lands in a gap.
pub(crate) const RETIRED_GAP: i64 = 1024;

/// New positions for Retired threads whose current `positions` are listed
/// in their new order: distinct, increasing, and changing as few as either
/// `spaced_slots` or the current positions sorted into the new order do.
pub(crate) fn retired_slots(positions: &[i64]) -> Vec<i64> {
    let spaced = spaced_slots(positions);
    let mut sorted = positions.to_vec();
    sorted.sort_unstable();
    for index in 1..sorted.len() {
        sorted[index] = sorted[index].max(sorted[index - 1].saturating_add(1));
    }
    let changed = |slots: &[i64]| {
        slots
            .iter()
            .zip(positions)
            .filter(|(slot, position)| slot != position)
            .count()
    };
    if changed(&sorted) < changed(&spaced) && sorted.windows(2).all(|pair| pair[0] < pair[1]) {
        sorted
    } else {
        spaced
    }
}

/// The longest increasing run of current positions stays; each run of the
/// others takes positions in the gap between the kept neighbours around
/// it, widened over neighbours until the gap is wide enough.
fn spaced_slots(positions: &[i64]) -> Vec<i64> {
    let count = positions.len();
    let mut kept = vec![false; count];
    for index in longest_increasing(positions) {
        kept[index] = true;
    }
    let mut slots = positions.to_vec();
    let mut start = 0;
    while start < count {
        if kept[start] {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < count && !kept[end] {
            end += 1;
        }
        let mut grow_left = true;
        loop {
            let low = start.checked_sub(1).map(|index| slots[index]);
            let high = (end < count).then(|| positions[end]);
            if room(low, high) >= (end - start) as i128 {
                place(&mut slots[start..end], low, high);
                break;
            }
            if (grow_left && start > 0) || end == count {
                start -= 1;
            } else {
                end += 1;
                while end < count && !kept[end] {
                    end += 1;
                }
            }
            grow_left = !grow_left;
        }
        start = end;
    }
    slots
}

/// How many positions lie strictly between `low` and `high`, either of
/// which may be open.
fn room(low: Option<i64>, high: Option<i64>) -> i128 {
    let low = low.map_or(i128::from(i64::MIN) - 1, i128::from);
    let high = high.map_or(i128::from(i64::MAX) + 1, i128::from);
    high - low - 1
}

/// Fills `slots` with increasing positions strictly between `low` and
/// `high`, `RETIRED_GAP` apart when the room allows, else spread evenly.
fn place(slots: &mut [i64], low: Option<i64>, high: Option<i64>) {
    let count = slots.len() as i128;
    let gap = i128::from(RETIRED_GAP);
    let (first, step) = match (low, high) {
        (None, None) => (0, gap),
        (Some(low), None) if room(Some(low), None) >= count * gap => (i128::from(low) + gap, gap),
        (None, Some(high)) if room(None, Some(high)) >= count * gap => {
            (i128::from(high) - count * gap, gap)
        }
        _ => {
            let low = low.map_or(i128::from(i64::MIN) - 1, i128::from);
            let high = high.map_or(i128::from(i64::MAX) + 1, i128::from);
            let step = (high - low) / (count + 1);
            (low + step, step)
        }
    };
    for (index, slot) in slots.iter_mut().enumerate() {
        *slot = i64::try_from(first + step * index as i128).expect("position within i64");
    }
}

/// The indexes of one longest strictly increasing subsequence of `values`.
fn longest_increasing(values: &[i64]) -> Vec<usize> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![usize::MAX; values.len()];
    for (index, value) in values.iter().enumerate() {
        let at = tails.partition_point(|&tail| values[tail] < *value);
        if at > 0 {
            previous[index] = tails[at - 1];
        }
        if at == tails.len() {
            tails.push(index);
        } else {
            tails[at] = index;
        }
    }
    let mut sequence = Vec::with_capacity(tails.len());
    let mut at = tails.last().copied();
    while let Some(index) = at {
        sequence.push(index);
        at = Some(previous[index]).filter(|&index| index != usize::MAX);
    }
    sequence.reverse();
    sequence
}

fn append_family(
    thread: &Thread,
    children: &HashMap<&str, Vec<&Thread>>,
    emitted: &mut HashSet<String>,
    ordered: &mut Vec<Thread>,
) {
    if !emitted.insert(thread.id.clone()) {
        return;
    }
    ordered.push(thread.clone());
    for child in children.get(thread.id.as_str()).into_iter().flatten() {
        append_family(child, children, emitted, ordered);
    }
}

/// The budget columns of a row `Store::warps` reads, when the warp has one.
fn warp_budget(row: &rusqlite::Row) -> rusqlite::Result<Option<WarpBudget>> {
    let (limit, used): (Option<i64>, Option<i64>) = (row.get(2)?, row.get(3)?);
    Ok(limit.zip(used).map(|(limit, used)| WarpBudget {
        limit: limit.unsigned_abs(),
        used: used.unsigned_abs(),
    }))
}

/// A warp as `warps` stores it: its body, owned by the shared daemon
/// `shared_host` names when `shared_warps` lists it, else by the one its
/// body names, if any.
fn owned_warp(body: &str, shared_host: Option<String>, budget: Option<WarpBudget>) -> Result<Warp> {
    let mut warp: Warp = serde_json::from_str(body).context("decoding warp")?;
    warp.budget = budget;
    if shared_host.is_some() {
        warp.shared_host = shared_host;
    }
    Ok(warp)
}

fn warp_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("Warp name must not be empty");
    }
    Ok(name.to_owned())
}

/// A thread the caller may message or wait on: one in its warp, or, for a
/// caller the user marked as acting for them, any thread that is not
/// retired. Never the caller itself.
pub fn sibling(store: &Store, caller: &str, id: &str) -> Result<Thread> {
    if id == caller {
        bail!("A thread cannot wait on itself");
    }
    let own = store.thread(caller)?;
    let thread = store.thread(id)?;
    if own.delegate {
        if thread.placement == Placement::Retired {
            bail!("Thread {id} is retired");
        }
        return Ok(thread);
    }
    let warp = own.warp.context("This thread is not in a warp")?;
    if thread.warp.as_deref() != Some(warp.as_str()) {
        bail!("Thread {id} is not in this thread's warp");
    }
    Ok(thread)
}

pub(crate) fn union_local_flags(
    store: &Store,
    ids: &[&str],
) -> Result<std::collections::BTreeSet<String>> {
    let mut flags = std::collections::BTreeSet::new();
    for id in ids {
        if let Some(thread) = store.find_thread(id)? {
            flags.extend(thread.flags.iter().cloned());
            flags.extend(crate::modules::inherited_thread_flags(&store.host, &thread));
        }
    }
    Ok(flags)
}

/// The caller's model, as the caller's host split it for a spawn it
/// forwards: one of its providers, by id, and the model id that provider
/// serves. A host that predates it ignores it.
#[derive(Debug, Deserialize, Serialize)]
struct InheritedModel {
    provider: String,
    model: String,
}

/// The host that must run `op` because it acts on a thread owned there,
/// with the input to send it: a spawn onto a named host, or a send,
/// finish, or assign aimed at a replica. The host in a spawn is rewritten
/// to the owner's id so the owner creates the thread itself.
fn foreign_target(
    core: &Core,
    caller: &str,
    op: &WarpOp,
    mut input: Value,
) -> Result<Option<(String, Value)>> {
    let own = core.state.host.clone();
    Ok(match op {
        WarpOp::Spawn {
            host: Some(host),
            warp,
            model,
            role,
            ..
        } => {
            if *host == own || host.trim().is_empty() {
                return Ok(None);
            }
            let has_orders = {
                let store = core.state.store.lock();
                let target_warp = match warp.as_deref() {
                    Some(w) => store.resolve_warp(w).ok(),
                    None => store
                        .thread(caller)
                        .ok()
                        .and_then(|t| t.warp)
                        .and_then(|wid| store.warp(&wid).ok()),
                };
                target_warp.is_some_and(|w| !w.standing_orders_str().is_empty())
            };
            let peer = linked_host(core, host)?;
            if has_orders {
                require_warp_orders_support(core, [peer.host.as_str()])?;
            }
            let (caller_flags, inherited_set, caller_model) = {
                let store = core.state.store.lock();
                match store.find_thread(caller)? {
                    Some(parent) => {
                        let inherited =
                            crate::modules::inherited_thread_flags(&store.host, &parent);
                        let mut required = parent.flags.clone();
                        required.extend(inherited.iter().cloned());
                        (required, inherited, parent.model)
                    }
                    None => Default::default(),
                }
            };
            // Only this host knows that its reference's first segment names
            // one of its providers, not a model id with a slash in it.
            if model.is_none() && role.is_none() {
                let config = core.state.config.lock();
                if let Some((provider, id)) =
                    crate::provider::split(&config.providers, &caller_model)
                {
                    input["inheritedModel"] = json!(InheritedModel {
                        provider: provider.id.clone(),
                        model: id.to_owned(),
                    });
                }
            }
            crate::handoff::require_peer_supports_flags(&peer, &caller_flags)?;
            if !caller_flags.is_empty() {
                input["requiredFlags"] = json!(caller_flags);
            }
            if !inherited_set.is_empty() {
                let inherited: Vec<String> = inherited_set.into_iter().collect();
                input["inheritedFlags"] = json!(inherited);
            }
            input["host"] = json!(peer.host);
            Some((peer.host.clone(), input))
        }
        WarpOp::Act { action, .. }
            if action["action"]
                .as_str()
                .is_some_and(|name| DISPLAY_ACTIONS.contains(&name)) =>
        {
            None
        }
        WarpOp::Send {
            thread,
            kind: SendKind::Request,
            ..
        }
        | WarpOp::Finish { thread }
        | WarpOp::Acknowledge { thread, .. }
        | WarpOp::Act { thread, .. }
        | WarpOp::Assign {
            thread: Some(thread),
            ..
        } => match crate::peers::owner(core, thread) {
            crate::peers::Owner::Peer(host) => {
                if let WarpOp::Assign {
                    warp: Some(target_warp),
                    ..
                } = op
                {
                    let has_orders = core
                        .state
                        .store
                        .lock()
                        .resolve_warp(target_warp)
                        .ok()
                        .is_some_and(|w| !w.standing_orders_str().is_empty());
                    if has_orders {
                        require_warp_orders_support(core, [host.as_str()])?;
                    }
                }
                if let WarpOp::Act { action, .. } = op
                    && action["action"].as_str() == Some("set_instructions")
                {
                    require_warp_orders_support(core, [host.as_str()])?;
                }
                // A new parent's settings go with the call too.
                let parent = match op {
                    WarpOp::Act { action, .. } if action["action"] == "set_parent" => {
                        action["parent"].as_str()
                    }
                    _ => None,
                };
                let required = {
                    let store = core.state.store.lock();
                    let ids: Vec<&str> = [caller, thread.as_str()]
                        .into_iter()
                        .chain(parent)
                        .collect();
                    union_local_flags(&store, &ids)?
                };
                if !required.is_empty() {
                    let peer = linked_host(core, &host)?;
                    crate::handoff::require_peer_supports_flags(&peer, &required)?;
                    input["requiredFlags"] = json!(required);
                }
                Some((host, input))
            }
            _ => None,
        },
        _ => None,
    })
}

fn peer_warp_if(
    p: &crate::peers::Peer,
    who: &str,
    mut input: Value,
    flags: &std::collections::BTreeSet<String>,
) -> Option<crate::session::Request> {
    if !(p.runs(crate::link::TEAM_SHARING_HUMAN_APPROVAL) && p.runs(crate::link::SIDEBAR_ORDER)) {
        return None;
    }
    if !flags.is_empty() {
        input["requiredFlags"] = json!(flags);
    }
    Some(crate::session::Request::Warp {
        caller: who.to_owned(),
        input,
    })
}

fn require_approval_peer(p: &crate::peers::Peer) -> Result<()> {
    let (n, le) = (&p.name, crate::link::LINK_ERROR);
    let ts = p
        .capability(crate::link::TEAM_SHARING)
        .with_context(|| format!("{le}{n} is offline; wait for it to reconnect"))?;
    let ok = !ts || p.runs(crate::link::TEAM_SHARING_HUMAN_APPROVAL);
    let msg = "cannot enforce team-sharing approval";
    anyhow::ensure!(ok, "Update River Pilot on {n}: {msg}");
    Ok(())
}

fn check_remote_agent_move(st: &Store, id: &str, warp: Option<&str>, local_ok: bool) -> Result<()> {
    let t = st.thread(id)?;
    let res = warp.map(|w| st.resolve_warp(w).map_or_else(|_| w.to_owned(), |r| r.id));
    let chg = res.as_deref() != t.warp.as_deref();
    let peer = crate::team_sharing::tool::family_has_peer_owned(st, id)?;
    let bad = (peer && res.is_some()) || (chg && (peer || !local_ok));
    let msg = "Only the human user can move a peer-owned thread across warps";
    anyhow::ensure!(!bad, "{msg}");
    Ok(())
}

pub(crate) fn raise_pos(
    c: &Core,
    a: JournalActor,
    r: (&str, usize, Option<&str>),
) -> Result<Value> {
    let (id, pos, w) = r;
    let out = c.state.store.lock().with_journal_actor(a, |s| {
        s.atomically("raise_position", |s| {
            let mut out = s.reorder_positions(id, pos)?;
            let t = s.thread(id)?;
            if let Some(w) = w.filter(|w| t.warp.as_deref() != Some(*w))
                && let Ok(r) = s.reorder_warp(w, t.placement, Some(id))
            {
                out.retain(|x| !r.iter().any(|y| y.id == x.id));
                out.extend(r);
            }
            Ok(out)
        })
    })?;
    emit_threads(c, &out)?;
    Ok(json!(out))
}

/// Puts `id` in `warp` on the thread's owner, then raises it in `host`'s sidebar
/// without altering any thread's warp membership (requiring `TEAM_SHARING_HUMAN_APPROVAL`
/// or `SIDEBAR_RAISE_ONLY` on remote peers and failing closed on older peers).
async fn assign_and_raise(
    core: &Core,
    caller: &str,
    id: &str,
    warp: Option<&str>,
    host: &str,
    raise_only: bool,
) -> Result<Value> {
    let (own, warp) = {
        let st = core.state.store.lock();
        let w = warp.map(|w| match st.resolve_warp(w) {
            Ok(r) => Ok(r.id),
            Err(_) if raise_only => Ok(w.to_owned()),
            Err(e) => Err(e),
        });
        (st.host.clone(), w.transpose()?)
    };
    let remote = (host != own)
        .then(|| linked_host(core, host))
        .transpose()?
        .is_some_and(|p| p.host != own);
    let build = || -> Result<_> {
        let peer = linked_host(core, host)?;
        require_approval_peer(&peer)?;
        let flags = union_local_flags(&core.state.store.lock(), &[caller, id])?;
        crate::handoff::require_peer_supports_flags(&peer, &flags)?;
        let inp = json!({"op": "assign", "thread": id, "warp": warp, "top": true, "host": peer.host, "raiseOnly": true});
        let req = match peer_warp_if(&peer, caller, inp, &flags) {
            Some(req) => req,
            None if peer.runs(crate::link::SIDEBAR_RAISE_ONLY) => crate::session::Request::Act {
                action: crate::action::Action::MoveThread {
                    id: id.to_owned(),
                    position: 0,
                    warp: warp.clone(),
                    raise_only: true,
                },
            },
            None => anyhow::bail!(
                "Update River Pilot on {}: cannot enforce position-only sidebar raise",
                peer.name
            ),
        };
        Ok((peer, req, flags))
    };
    if remote {
        build()?;
    }
    let assigned = if raise_only {
        json!({})
    } else {
        let req = json!({"op": "assign", "thread": id, "warp": warp});
        Box::pin(execute(core, caller, req)).await?
    };
    if remote {
        let (peer, req, flags) = build()?;
        peer.call_requiring_flags(req, flags)
            .await
            .with_context(|| format!("raising the warp in {}'s sidebar", peer.name))?;
    } else {
        let a = JournalActor::Thread(caller.to_owned());
        raise_pos(core, a, (id, 0, warp.as_deref()))?;
    }
    Ok(assigned)
}

/// The linked host named `host`, by name or id.
fn linked_host(core: &Core, host: &str) -> Result<std::sync::Arc<crate::peers::Peer>> {
    let peers = &core.state.peers;
    peers
        .by_name(host)
        .or_else(|| peers.get(host))
        .with_context(|| {
            format!(
                "{}{host} is not linked to this daemon; add it in Settings → Hosts or wait for it to come back",
                crate::link::LINK_ERROR
            )
        })
}

/// Actions that change a host's sidebar order. Only a thread acting for the
/// user may run them. They run on the host `host` names, which need not own
/// the thread: `move_warp` goes as the action itself (`SIDEBAR_ORDER`), while
/// `move_thread` forwards via `Request::Warp` (`TEAM_SHARING_HUMAN_APPROVAL`) or
/// position-only `Action::MoveThread { raise_only: true }` (`SIDEBAR_RAISE_ONLY`).
const DISPLAY_ACTIONS: [&str; 2] = ["move_thread", "move_warp"];

/// The workspace setup controls, which are workflow operations rather than
/// `Action`s but are one click in the interface all the same.
const SETUP_ACTIONS: [&str; 3] = ["retry_setup", "dismiss_setup", "recreate_worktree"];

/// Workflow operations only a thread acting for the user may run on
/// another thread: Build starts the owner on a reviewed plan as the user.
const FOR_USER_WORKFLOW: [&str; 1] = ["build_plan"];

/// Actions that speak for the user or grant authority stay with the user.
const USER_ONLY_ACTIONS: [&str; 3] = ["publish_thread", "unpublish_thread", "set_delegate"];

/// `caller` does on `target` what the user could do there with one click,
/// by the authority `Store::authority_over` finds, and the target's work
/// log says who did it.
async fn act(
    core: &Core,
    caller: &str,
    target: &str,
    mut action: Value,
    host: Option<&str>,
) -> Result<Value> {
    let name = action["action"]
        .as_str()
        .context("act needs action.action, the name of what to do")?
        .to_owned();
    if USER_ONLY_ACTIONS.contains(&name.as_str()) {
        bail!(
            "{name} stays with the user because it speaks for them or grants authority; ask the user to do it"
        );
    }
    let (authority, caller_title) = {
        let store = core.state.store.lock();
        let thread = store.thread(target)?;
        let authority = store.authority_over(caller, &thread)?.with_context(|| {
            format!(
                "Only a thread acting for the user, or {target}'s parent or captain, may {name} on {target}; {caller} is none of these"
            )
        })?;
        (authority, store.thread(caller)?.title)
    };
    if (FOR_USER_WORKFLOW.contains(&name.as_str()) || DISPLAY_ACTIONS.contains(&name.as_str()))
        && authority != crate::delegation::Authority::ActsForUser
    {
        bail!(
            "A thread that is {target}'s {} may not {name}; only a thread acting for the user may",
            authority.label()
        );
    }
    let result = if SETUP_ACTIONS.contains(&name.as_str())
        || FOR_USER_WORKFLOW.contains(&name.as_str())
    {
        if let Some(fields) = action.as_object_mut() {
            fields.remove("action");
        }
        Box::pin(crate::workflow::execute(core, target, &name, action, false)).await?
    } else {
        let raw_action = action.clone();
        let thread = core.state.store.lock().thread(target)?;
        match name.as_str() {
            "move_thread" if action.get("warp").is_none() => {
                action["warp"] = json!(thread.warp);
            }
            "move_warp" if action["warp"].as_str() != thread.warp.as_deref() => {
                bail!(
                    "move_warp moves {target}'s own warp; pass warp: {:?}",
                    thread.warp
                );
            }
            _ => {}
        }
        if name != "move_warp" {
            action["id"] = json!(target);
        }
        let parsed: crate::action::Action = serde_json::from_value(action)
            .with_context(|| format!("Invalid {name} action for act"))?;
        if name != "move_warp" && parsed.thread_id() != Some(target) {
            bail!("{name} is not an action on one thread");
        }
        let own = core.state.host.clone();
        let elsewhere = match host.filter(|_| DISPLAY_ACTIONS.contains(&name.as_str())) {
            Some(host) if host != own && !host.is_empty() => {
                Some(linked_host(core, host)?).filter(|peer| peer.host != own)
            }
            _ => None,
        };
        if let Some(peer) = elsewhere {
            let required = union_local_flags(&core.state.store.lock(), &[caller, target])?;
            crate::handoff::require_peer_supports_flags(&peer, &required)?;
            use crate::{action::Action::MoveThread, session::Request::Act};
            let mut req = Act { action: parsed };
            if let Act {
                action:
                    MoveThread {
                        id,
                        warp,
                        raise_only,
                        ..
                    },
            } = &mut req
            {
                require_approval_peer(&peer)?;
                let inp = json!({"op": "act", "thread": target, "action": raw_action});
                if let Some(fwd) = peer_warp_if(&peer, caller, inp, &required) {
                    if raw_action.get("warp").is_some() {
                        check_remote_agent_move(
                            &core.state.reader.lock(),
                            id,
                            warp.as_deref(),
                            false,
                        )?;
                    }
                    req = fwd;
                } else if peer.runs(crate::link::SIDEBAR_RAISE_ONLY) {
                    anyhow::ensure!(
                        raw_action.get("warp").is_none(),
                        "Only the human user can change warp membership on shared host {}",
                        peer.name
                    );
                    *raise_only = true;
                } else {
                    anyhow::bail!(
                        "Update River Pilot on {}: cannot enforce position-only sidebar reorder",
                        peer.name
                    );
                }
            }
            peer.call_requiring_flags(req, required)
                .await
                .with_context(|| format!("{name} in {}'s sidebar", peer.name))?
        } else {
            Box::pin(crate::action::dispatch(
                core,
                crate::action::Actor::OnBehalf {
                    agent: caller.to_owned(),
                    authority,
                },
                parsed,
            ))
            .await?
        }
    };
    core.state.store.lock().journal(
        target,
        "on_behalf",
        &format!(
            "{} by {caller_title} ({})",
            name.replace('_', " "),
            authority.label()
        ),
        json!({"actor": caller, "authority": authority, "action": name}),
    )?;
    let _ = core.emit("river-pilot-changed", target);
    Ok(result)
}

fn summary(thread: &Thread) -> Value {
    json!({
        "id": thread.id,
        "title": thread.title,
        "status": thread.status,
        "placement": thread.placement,
        "cwd": thread.cwd,
        "parent": thread.parent,
        "delegation": thread.delegation,
        "delivery": thread.delivery,
        "role": thread.role,
        "model": thread.model,
        "contextWindow": thread.context_window,
    })
}

/// Removes `warps` and records them as dissolved, so a linked host's copy
/// of one is never taken back. Their threads keep their places, unwarped.
fn dissolve(conn: &rusqlite::Connection, warps: &[&str], members: &mut [Thread]) -> Result<()> {
    for warp in warps {
        conn.execute("DELETE FROM warps WHERE id=?1", [warp])?;
        conn.execute("DELETE FROM warp_budgets WHERE warp_id=?1", [warp])?;
        conn.execute("INSERT OR IGNORE INTO dissolved_warps VALUES(?1)", [warp])?;
    }
    for thread in members {
        thread.warp = None;
        conn.execute(
            "UPDATE threads SET body=?2 WHERE id=?1 AND json_extract(body,'$.deleted') IS NOT 1",
            params![thread.id, serde_json::to_string(thread)?],
        )?;
    }
    Ok(())
}

/// The event that carries every dissolved warp id to linked hosts, which
/// dissolve their own copies. A host that predates it ignores it.
pub const DISSOLVED_WARPS: &str = "river-pilot-dissolved-warps";

pub fn emit_warps(core: &Core) -> Result<()> {
    let (warps, dissolved) = {
        let store = core.state.store.lock();
        (store.warps()?, store.dissolved_warps()?)
    };
    crate::warp_budget::withdraw_stale(core, &warps);
    core.emit("river-pilot-warps", &warps)?;
    core.emit(DISSOLVED_WARPS, &dissolved)?;
    Ok(())
}

pub fn emit_threads(core: &Core, threads: &[Thread]) -> Result<()> {
    let _order = ANNOUNCE.lock();
    let views = {
        let store = core.state.store.lock();
        let mut live = Vec::with_capacity(threads.len());
        for thread in threads {
            if let Some(stored) = store.find_thread(&thread.id)? {
                live.push(stored);
            }
        }
        store.views(&live)?
    };
    for thread in views {
        core.emit(
            "river-pilot-event",
            json!({"kind":"thread","threadId":thread.id,"thread":thread}),
        )?;
    }
    Ok(())
}

/// Orders thread announcements against deletions. `emit_threads` holds it
/// from its existence check through its events, and a deletion holds it from
/// the delete through its `threadDeleted`, so a thread read before it was
/// deleted is never announced after that event. Hold it with no store lock
/// and without calling `emit_threads`.
pub(crate) static ANNOUNCE: crate::store_lock::TimedMutex<()> =
    crate::store_lock::TimedMutex::new(());

/// The `river-pilot-event` that replaces the UI's copy of `thread`.
pub fn thread_event(store: &Store, thread: &Thread) -> Result<Value> {
    Ok(json!({"kind":"thread","threadId":thread.id,"thread":store.view(thread)?}))
}

pub fn emit_thread(core: &Core, thread: &Thread) -> Result<()> {
    if thread.placement != Placement::Retired {
        return emit_threads(core, std::slice::from_ref(thread));
    }
    let threads = {
        let state = &core.state;
        let store = state.store.lock();
        let family = store.family(&thread.id)?;
        store
            .threads()?
            .into_iter()
            .filter(|thread| family.contains(&thread.id))
            .collect::<Vec<_>>()
    };
    emit_threads(core, &threads)
}

pub async fn execute_for_peer(
    core: &Core,
    actor: &crate::action::Actor,
    policy: &crate::session::CallPolicy,
    caller: &str,
    input: Value,
) -> Result<Value> {
    let op: WarpOp = serde_json::from_value(input.clone()).context("Invalid warp request")?;
    let own_host = core.state.host.clone();
    // Never forward a peer's `Request::Warp` transitively to a third host.
    match &op {
        WarpOp::Assign {
            top: true,
            host: Some(host),
            ..
        } if !host.trim().is_empty() && *host != own_host => {
            bail!(
                "{} may not forward warp assign to another linked host ({host})",
                actor.describe()
            );
        }
        WarpOp::Spawn {
            host: Some(host), ..
        } if !host.trim().is_empty() && *host != own_host => {
            bail!(
                "{} may not forward warp spawn to another linked host ({host})",
                actor.describe()
            );
        }
        WarpOp::Act {
            action,
            host: Some(host),
            ..
        } if !host.trim().is_empty()
            && *host != own_host
            && action["action"]
                .as_str()
                .is_some_and(|name| DISPLAY_ACTIONS.contains(&name)) =>
        {
            bail!(
                "{} may not forward warp act to another linked host ({host})",
                actor.describe()
            );
        }
        _ => {}
    }

    let flag_seq_before = crate::store::current_flag_enable_seq();
    let mut tracked_ids: Vec<String> = vec![caller.to_owned()];
    {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        if let Some(caller_thread) = reader.find_thread(caller)? {
            policy.require_thread_flags(actor, &caller_thread.flags)?;
        }
        if reader.is_running_external_team_turn(caller)?
            && matches!(
                op,
                WarpOp::Spawn { .. }
                    | WarpOp::Send { .. }
                    | WarpOp::Assign { .. }
                    | WarpOp::Act { .. }
                    | WarpOp::Create { .. }
                    | WarpOp::SetOrders { .. }
                    | WarpOp::Dissolve { .. }
            )
        {
            bail!("External team turns cannot spawn, message, or modify warps");
        }
        for field in [&input["inheritedFlags"], &input["requiredFlags"]] {
            if let Some(arr) = field.as_array() {
                let flags: std::collections::BTreeSet<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                policy.require_thread_flags(actor, &flags)?;
            }
        }
        match &op {
            WarpOp::List | WarpOp::Create { .. } | WarpOp::Spawn { .. } => {}
            WarpOp::SetOrders { warp, .. } => {
                let target = match warp.as_deref() {
                    Some(w) => reader.resolve_warp(w)?.id,
                    None => reader
                        .thread(caller)?
                        .warp
                        .context("Caller is not in a warp; pass warp explicitly")?,
                };
                for member in reader.members_of(&[target.as_str()])? {
                    policy.require_thread_flags(actor, &member.flags)?;
                    tracked_ids.push(member.id);
                }
            }
            WarpOp::Dissolve { warp } => {
                let resolved = reader.resolve_warp(warp)?;
                for member in reader.members_of(&[resolved.id.as_str()])? {
                    policy.require_thread_flags(actor, &member.flags)?;
                    tracked_ids.push(member.id);
                }
            }
            WarpOp::Assign {
                thread, top, host, ..
            } => {
                let id = thread.as_deref().unwrap_or(caller);
                let target = reader.thread(id)?;
                let raise = *top
                    && host.as_deref() == Some(own_host.as_str())
                    && input["raiseOnly"].as_bool() == Some(true);
                anyhow::ensure!(
                    raise || reader.owns(&target),
                    "Thread {id} is not owned by this host"
                );
                policy.require_thread_flags(actor, &target.flags)?;
                tracked_ids.push(id.to_owned());
                for fam_id in reader.family(id)? {
                    if let Some(member) = reader.find_thread(&fam_id)? {
                        policy.require_thread_flags(actor, &member.flags)?;
                    }
                    tracked_ids.push(fam_id);
                }
            }
            WarpOp::Act { thread, action, .. } => {
                let target = reader.thread(thread)?;
                let act_name = action["action"].as_str().unwrap_or_default();
                if !DISPLAY_ACTIONS.contains(&act_name) {
                    anyhow::ensure!(
                        reader.owns(&target),
                        "Thread {thread} is not owned by this host"
                    );
                }
                policy.require_thread_flags(actor, &target.flags)?;
                tracked_ids.push(thread.clone());
                if act_name == "move_warp"
                    && let Some(wid) = action["warp"].as_str()
                {
                    for member in reader.members_of(&[wid])? {
                        policy.require_thread_flags(actor, &member.flags)?;
                        tracked_ids.push(member.id);
                    }
                }
                if act_name == "set_parent"
                    && let Some(parent) = action["parent"].as_str()
                {
                    if let Some(parent) = reader.find_thread(parent)? {
                        policy.require_thread_flags(actor, &parent.flags)?;
                    }
                    tracked_ids.push(parent.to_owned());
                }
            }
            WarpOp::Finish { thread }
            | WarpOp::Acknowledge { thread, .. }
            | WarpOp::Send { thread, .. } => {
                let target = reader.thread(thread)?;
                anyhow::ensure!(
                    reader.owns(&target),
                    "Thread {thread} is not owned by this host"
                );
                policy.require_thread_flags(actor, &target.flags)?;
                tracked_ids.push(thread.clone());
            }
            WarpOp::Report { thread } => {
                let own = reader.thread(caller)?;
                anyhow::ensure!(
                    reader.owns(&own),
                    "Thread {caller} is not owned by this host"
                );
                policy.require_thread_flags(actor, &own.flags)?;
                if let Some(target_id) = thread.as_deref() {
                    if let Some(target) = reader.find_thread(target_id)? {
                        policy.require_thread_flags(actor, &target.flags)?;
                    }
                    tracked_ids.push(target_id.to_owned());
                }
            }
            WarpOp::Wait { threads, .. } => {
                for id in threads {
                    let target = reader.thread(id)?;
                    anyhow::ensure!(
                        reader.owns(&target),
                        "Thread {id} is not owned by this host"
                    );
                    policy.require_thread_flags(actor, &target.flags)?;
                    tracked_ids.push(id.clone());
                }
            }
        }
    }

    let is_list = matches!(op, WarpOp::List);
    let check_root_id = matches!(
        op,
        WarpOp::Assign { .. }
            | WarpOp::Spawn { .. }
            | WarpOp::Act { .. }
            | WarpOp::Finish { .. }
            | WarpOp::Acknowledge { .. }
    );
    let mut reply = Box::pin(execute_inner(core, caller, input, true)).await?;
    let non_owned = crate::session::sanitize_peer_thread_reply(
        core,
        actor,
        policy,
        flag_seq_before,
        &tracked_ids,
        check_root_id,
        &mut reply,
    )?;

    if is_list {
        if let Some(unwarped) = reply["unwarped"].as_array_mut() {
            unwarped.retain(|entry| {
                entry["id"]
                    .as_str()
                    .is_none_or(|id| !non_owned.contains(id))
            });
        }
        if let Some(warps) = reply["warps"].as_array_mut() {
            for warp in warps {
                if let Some(members) = warp["threads"].as_array_mut() {
                    members.retain(|entry| {
                        entry["id"]
                            .as_str()
                            .is_none_or(|id| !non_owned.contains(id))
                    });
                }
            }
        }
    }

    Ok(reply)
}

pub async fn execute(core: &Core, caller: &str, input: Value) -> Result<Value> {
    execute_inner(core, caller, input, false).await
}

async fn execute_inner(core: &Core, caller: &str, input: Value, from_peer: bool) -> Result<Value> {
    let op: WarpOp = serde_json::from_value(input.clone()).context("Invalid warp request")?;
    if matches!(
        op,
        WarpOp::Spawn { .. }
            | WarpOp::Send { .. }
            | WarpOp::Assign { .. }
            | WarpOp::Act { .. }
            | WarpOp::Create { .. }
            | WarpOp::SetOrders { .. }
            | WarpOp::Dissolve { .. }
    ) && core
        .state
        .store
        .lock()
        .is_running_external_team_turn(caller)?
    {
        bail!("External team turns cannot spawn, message, or modify warps");
    }
    if let WarpOp::Assign {
        thread,
        warp,
        top: true,
        host: Some(host),
    } = &op
        && !host.is_empty()
    {
        let id = thread.as_deref().unwrap_or(caller);
        let raise_only =
            from_peer && input["raiseOnly"].as_bool() == Some(true) && *host == core.state.host;
        return assign_and_raise(core, caller, id, warp.as_deref(), host, raise_only).await;
    }
    if let Some((host, mut input)) = foreign_target(core, caller, &op, input.clone())? {
        if matches!(
            op,
            WarpOp::Assign { warp: Some(_), .. } | WarpOp::Spawn { .. }
        ) {
            require_approval_peer(&*linked_host(core, &host)?)?;
        }
        let field = match op {
            WarpOp::Spawn { .. } => Some("prompt"),
            WarpOp::Send { .. } => Some("text"),
            _ => None,
        };
        if let Some(field) = field
            && let Some(text) = input[field].as_str()
        {
            let quoted = crate::mentions::with_linked_items(
                &core.state.reader.lock(),
                caller,
                None,
                text,
                crate::mentions::REFERENCED_BYTES,
            )?;
            input[field] = json!(quoted);
        }
        return crate::peers::forward(
            core,
            &host,
            crate::session::Request::Warp {
                caller: caller.to_owned(),
                input,
            },
        )
        .await;
    }
    let forwarded_inherited_flags = input.get("inheritedFlags").cloned();
    let state = &core.state;
    match op {
        WarpOp::List => {
            let reader_state = state.clone();
            let caller_id = caller.to_owned();
            tokio::task::spawn_blocking(move || {
                let store = reader_state.reader.lock();
                let threads = store.threads()?;
                let warps: Vec<Value> = store
                    .warps()?
                    .into_iter()
                    .map(|warp| {
                        let members: Vec<Value> = threads
                            .iter()
                            .filter(|t| t.warp.as_deref() == Some(warp.id.as_str()))
                            .map(summary)
                            .collect();
                        let mut listed =
                            json!({"id": warp.id, "name": warp.name, "threads": members});
                        if !warp.style.is_empty() {
                            listed["style"] = json!(warp.style);
                        }
                        if !warp.standing_orders_str().is_empty() {
                            listed["standingOrders"] = json!(warp.standing_orders_str());
                        }
                        listed
                    })
                    .collect();
                let unwarped: Vec<Value> = threads
                    .iter()
                    .filter(|t| {
                        t.warp.is_none() && t.parent.is_none() && t.placement != Placement::Retired
                    })
                    .map(summary)
                    .collect();
                Ok(json!({
                    "thread": caller_id,
                    "warp": store.thread(&caller_id)?.warp,
                    "warps": warps,
                    "unwarped": unwarped,
                }))
            })
            .await
            .context("Joining warp list")?
        }
        WarpOp::Create { name } => {
            let warp = {
                let mut store = state.store.lock();
                store.refuse_taken_warp_name(&name)?;
                store.create_warp(&name)?
            };
            emit_warps(core)?;
            Ok(json!(warp))
        }
        WarpOp::SetOrders {
            warp,
            standing_orders,
        } => {
            // Authorize caller, resolve target warp, and expand/validate standing orders
            // BEFORE broadcasting `warp_orders_ready` so rejected calls never fence peer DBs.
            let pre_expanded = {
                let store = state.store.lock();
                let resolved = authorize_warp_orders_caller(&store, caller, warp.as_deref())?;
                let expanded = expand_warp_standing_orders(&store, caller, &standing_orders)?;
                if !expanded.trim().is_empty() {
                    let members = store.members_of(&[resolved.id.as_str()])?;
                    check_warp_orders_budget_preview(&members, &expanded)?;
                }
                expanded
            };
            if !pre_expanded.trim().is_empty() {
                let mut visited = HashSet::new();
                require_mesh_supports_warp_orders(core, &mut visited).await?;
            }
            let updated = {
                let mut store = state.store.lock();
                // Recheck authority after awaiting peer readiness in case membership changed.
                let resolved = authorize_warp_orders_caller(&store, caller, warp.as_deref())?;
                let expanded = expand_warp_standing_orders(&store, caller, &standing_orders)?;
                if !expanded.trim().is_empty() {
                    require_local_peers_support_warp_orders(core, &store, [])?;
                }
                store.set_warp_standing_orders(&resolved.id, &expanded)?
            };
            emit_warps(core)?;
            Ok(json!(updated))
        }
        WarpOp::Dissolve { warp } => {
            let (warp, threads, stop_external) = {
                let mut store = state.store.lock();
                let resolved = store.resolve_warp(&warp)?;
                if resolved.shared_host.is_some() {
                    bail!("Cannot dissolve a warp owned by a shared host from a personal thread");
                }
                let warp = resolved.id;
                store.keep_budgeted_warp(&warp)?;
                let threads = store
                    .with_journal_actor(JournalActor::Thread(caller.to_owned()), |store| {
                        store.delete_warp(&warp)
                    })?;
                let stop_external =
                    match crate::team_sharing::on_warp_deleted(core, &mut store, &warp) {
                        Ok(rev) => rev,
                        Err(error) => {
                            tracing::warn!(
                                warp = %warp,
                                error = %format!("{error:#}"),
                                "revoking team shares for dissolved warp"
                            );
                            crate::team_sharing::RevokedExternalTurns::default()
                        }
                    };
                (warp, threads, stop_external)
            };
            if !stop_external.is_empty() {
                crate::team_sharing::finish_revoked_external_turns(core, &stop_external).await;
            }
            crate::phones::configure(core);
            emit_threads(core, &threads)?;
            emit_warps(core)?;
            Ok(json!({"dissolved":warp,"threads":threads.iter().map(summary).collect::<Vec<_>>()}))
        }
        WarpOp::Assign {
            thread, warp, top, ..
        } => {
            let id = thread.unwrap_or_else(|| caller.to_owned());
            let warp = warp
                .map(|w| state.store.lock().resolve_warp(&w).map(|w| w.id))
                .transpose()?;
            let auth = match warp.as_deref() {
                Some(w) => {
                    crate::team_sharing::tool::gate_warp_assign(core, caller, &id, w).await?
                }
                None => crate::team_sharing::tool::WarpWriteAuth::unshared_only(),
            };
            let threads = {
                let g = crate::team_sharing::rpcs::lock_share_mutations();
                let mut store = state.store.lock();
                store.keep_in_budgeted_warp(&id, warp.as_deref())?;
                store.with_journal_actor(JournalActor::Thread(caller.to_owned()), |s| match warp
                    .as_deref()
                {
                    Some(w) if top => s.set_thread_warp_first(&id, w, (&auth, &g)),
                    w => s.set_thread_warp(&id, w, None, (&auth, &g)),
                })?
            };
            emit_warps(core)?;
            emit_threads(core, &threads)?;
            crate::delegation::flush_watches(core, Some(caller));
            Ok(summary(&state.store.lock().thread(&id)?))
        }
        WarpOp::Spawn {
            title,
            prompt,
            warp,
            new_warp,
            cwd,
            host,
            model,
            effort,
            context_window,
            relationship,
            persistent,
            role,
        } => {
            let parent = state.store.lock().thread(caller)?;
            crate::legacy::require_local(&parent, "Spawning a thread")?;
            let parent_model = if parent.model.is_empty() {
                state.config.lock().default_model.clone()
            } else {
                parent.model.clone()
            };
            let model = match (model, role) {
                (Some(name), _) => {
                    let config = state.config.lock().clone();
                    state
                        .catalog
                        .resolve(&config, &name)
                        .await?
                        .with_context(|| format!("No listed model matches {name:?}"))?
                }
                (None, Some(SpawnRole::Reviewer)) => {
                    let config = state.config.lock().clone();
                    state.catalog.reviewer(&config).await?
                }
                (None, None) => {
                    let config = state.config.lock().clone();
                    let foreign =
                        serde_json::from_value::<InheritedModel>(input["inheritedModel"].clone())
                            .ok()
                            .filter(|inherited| {
                                parent_model
                                    == format!("{}/{}", inherited.provider, inherited.model)
                                    && crate::provider::split(&config.providers, &parent_model)
                                        .is_none()
                            });
                    match foreign {
                        Some(inherited) => {
                            state
                                .catalog
                                .inherited(&config, &inherited.provider, &inherited.model)
                                .await?
                        }
                        None => parent_model,
                    }
                }
            };
            state
                .config
                .lock()
                .validate_context_window(&model, context_window)?;
            let warp = match (warp, new_warp) {
                (Some(_), Some(_)) => bail!("Pass warp or new_warp, not both"),
                (None, None) => parent.warp.clone().context(
                    "This thread is not in a warp: create one, assign this thread to it, then spawn",
                )?,
                (Some(named), None) => state.store.lock().resolve_warp(&named)?.id,
                (None, Some(name)) => {
                    if !parent.delegate {
                        bail!("Only a thread that acts for the user can spawn into a new warp");
                    }
                    state.store.lock().keep_in_budgeted_warp(caller, None)?;
                    let warp = {
                        let mut store = state.store.lock();
                        store.refuse_taken_warp_name(&name)?;
                        store.create_warp(&name)?
                    };
                    emit_warps(core)?;
                    warp.id
                }
            };
            // Checked before the child is made: a shared daemon's warp holds
            // only that host's threads.
            if state
                .store
                .lock()
                .warp(&warp)
                .is_ok_and(|warp| warp.shared_host.is_some())
            {
                bail!("Cannot spawn a thread into a warp owned by a shared host");
            }
            if parent.warp.as_deref() != Some(&warp) {
                if !parent.delegate {
                    bail!(
                        "Only a thread that acts for the user can spawn into another warp; this thread does not act for the user"
                    );
                }
                state
                    .store
                    .lock()
                    .keep_in_budgeted_warp(caller, Some(&warp))?;
                if relationship == SpawnRelationship::Child {
                    bail!(
                        "A delegated child must share its parent's warp; use relationship: top_level to spawn into another warp"
                    );
                }
            }
            let fwd = forwarded_inherited_flags.as_ref();
            let spawn_auth =
                crate::team_sharing::tool::gate_warp_spawn(core, &warp, &title, &parent, fwd)
                    .await?;
            let id = Uuid::new_v4().to_string();
            // The child's counts before it exists, so a Stop on it at any
            // point after it appears applies to its first request.
            let epochs = crate::agent::Epochs::NEW;
            let cwd = spawn_cwd(cwd, host.as_deref(), parent.cwd);
            let effort = match (effort, role) {
                (Some(effort), _) => effort,
                (None, Some(SpawnRole::Reviewer)) => {
                    let config = state.config.lock().clone();
                    let effort = if config.review_effort.effort.is_empty() {
                        parent.effort
                    } else {
                        config.review_effort.effort.clone()
                    };
                    state.catalog.reviewer_effort(&config, &model, effort).await
                }
                (None, None) => parent.effort,
            };
            let mut create_input = json!({
                "title": title,
                "cwd": cwd,
                "model": model,
                "effort": effort,
                "contextWindow": context_window,
                "creator": caller,
                "warp": warp,
            });
            if let Some(inherited) = forwarded_inherited_flags {
                create_input["inheritedFlags"] = inherited;
            }
            Box::pin(crate::workflow::create_thread(
                core,
                &id,
                create_input,
                true,
                false,
                &spawn_auth,
                |st| {
                    if relationship == SpawnRelationship::Child {
                        st.delegate(&id, caller)?;
                    }
                    if persistent.is_some() || role == Some(SpawnRole::Reviewer) {
                        let mut t = st.thread(&id)?;
                        t.persistent = persistent
                            .map(|p| crate::model::Persistence::new(p.tick_minutes.max(1) * 60));
                        if role == Some(SpawnRole::Reviewer) {
                            t.role = Some(Role::Reviewer {
                                author: caller.to_owned(),
                            });
                        }
                        st.save_thread(&t)?;
                    }
                    Ok(())
                },
            ))
            .await?;
            crate::workflow::announce_change(core, &id, "create")?;
            if relationship == SpawnRelationship::Child {
                let caller_thread = state.store.lock().thread(caller)?;
                emit_thread(core, &caller_thread)?;
            }
            #[cfg(test)]
            crate::action::action_pause::at(caller, "spawned").await;
            let mut prompt = match role {
                Some(SpawnRole::Reviewer) => format!("Role: reviewer\n\n{prompt}"),
                None => prompt,
            };
            crate::hosted_search::strip_markers(&mut prompt);
            let (request, _) = crate::queue::submit(
                core,
                &id,
                prompt,
                Vec::new(),
                Vec::new(),
                Delivery::Queue,
                crate::queue::RequestOrigin::Send {
                    from: Some(caller.to_owned()),
                    request: None,
                },
                epochs,
            )?;
            state.store.lock().record_spawn(caller, &id, &request)?;
            let mut result = summary(&state.store.lock().thread(&id)?);
            result["requestId"] = json!(request);
            Ok(result)
        }
        WarpOp::Act {
            thread,
            action,
            host,
        } => act(core, caller, &thread, action, host.as_deref()).await,
        WarpOp::Finish { thread } => {
            let finished = state
                .store
                .lock()
                .finish_delegation(&thread, Some(caller))?;
            emit_thread(core, &finished)?;
            crate::delegation::retired(core, &thread);
            state.agent.wake_recipients(core, &thread)?;
            Ok(summary(&finished))
        }
        WarpOp::Acknowledge { thread, delivery } => {
            let acknowledged = state
                .store
                .lock()
                .acknowledge_result(&thread, caller, &delivery)?;
            emit_thread(core, &acknowledged)?;
            let mut result = summary(&acknowledged);
            result["acknowledgedDelivery"] = json!(delivery);
            result["note"] = json!(
                "The delegation continues: the child keeps its parent, placement, and persistence, and its next delivery awaits review again. Use finish when its work is done."
            );
            Ok(result)
        }
        WarpOp::Report { thread } => {
            if let Some(target) = thread.as_deref() {
                crate::peers::reject_shared_thread(
                    core,
                    target,
                    "reporting to a thread on a shared host",
                )?;
            }
            let own = state.store.lock().set_reports_to(caller, thread.clone())?;
            emit_thread(core, &own)?;
            Ok(match thread {
                Some(thread) => json!({
                    "thread": caller,
                    "reportsTo": thread,
                    "note": "notify_user from this thread now goes to that thread as a peer event instead of the user, unless the user marks this thread as acting for them or typed the message it answers.",
                }),
                None => json!({
                    "thread": caller,
                    "reportsTo": null,
                    "note": "This thread reports to no thread; notify_user reaches the user again.",
                }),
            })
        }
        WarpOp::Send {
            thread,
            mut text,
            kind,
            request,
        } => {
            // The recipient's counts as the request is sent, before anything
            // changes: a Stop after it applies to the request's delivery.
            let epochs = state.agent.epochs(&thread);
            if thread == caller {
                bail!("A thread cannot message itself");
            }
            crate::hosted_search::strip_markers(&mut text);
            if let Some(r) =
                crate::team_sharing::try_send_ext_warp(core, caller, &thread, kind, &text).await?
            {
                return Ok(r);
            }
            {
                let store = state.store.lock();
                let target = store.thread(&thread)?;
                crate::modules::allow_warp_send(&store, caller, &target)?;
            }
            if matches!(kind, SendKind::Request) {
                let (request, _) = crate::queue::submit(
                    core,
                    &thread,
                    text,
                    Vec::new(),
                    Vec::new(),
                    Delivery::Steer,
                    crate::queue::RequestOrigin::Send {
                        from: Some(caller.to_owned()),
                        request: None,
                    },
                    epochs,
                )?;
                return Ok(json!({"thread":thread,"delivery":"request","requestId":request}));
            }
            let review = matches!(kind, SendKind::Review);
            let kind = match kind {
                SendKind::Progress => PeerKind::Progress,
                SendKind::Blocker => PeerKind::Blocker,
                _ => PeerKind::Message,
            };
            crate::peers::reject_shared_thread(core, &thread, "cross-host peer messaging")?;
            crate::pr_report::prefetch(core, caller, &text).await;
            let event = {
                let mut store = state.store.lock();
                let request = match request {
                    Some(request) => Some(request),
                    None => store.requests(caller, RequestState::Active)?.into_iter().rev().find(|request| matches!(&request.caller, crate::delegation::Caller::Thread { thread: recipient } if recipient == &thread)).map(|request| request.id),
                };
                store.post_peer_as(&thread, caller, request.as_deref(), kind, review, &text)?
            };
            crate::delegation::emit_peers(core, &thread, std::slice::from_ref(&event));
            state.agent.wake_peer(core, &thread)?;
            Ok(json!({"thread":thread,"delivery":"event","event":event.id}))
        }
        WarpOp::Wait {
            threads,
            timeout_minutes,
        } => {
            if threads.is_empty() {
                bail!("Name at least one thread to wait for");
            }
            let since = {
                let store = state.store.lock();
                for id in &threads {
                    sibling(&store, caller, id)?;
                }
                store.now()?
            };
            let deadline =
                Instant::now() + Duration::from_secs(timeout_minutes.unwrap_or(30).min(360) * 60);
            loop {
                let mut committed = std::pin::pin!(crate::log::COMMITTED.notified());
                committed.as_mut().enable();
                let permit = state
                    .wait_reader
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("semaphore closed");
                let reader_state = state.clone();
                let wait_threads = threads.clone();
                let settled = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let reader = reader_state.reader.lock();
                    let _snapshot = reader.conn.unchecked_transaction()?;
                    wait_threads
                        .iter()
                        .map(|id| reader.settled(id))
                        .collect::<Result<Vec<_>>>()
                })
                .await
                .context("Joining reader task")??;
                let read = Instant::now();
                if settled.into_iter().all(|done| done) || read >= deadline {
                    break;
                }
                let _ = tokio::time::timeout((deadline - read).min(WAIT_RECHECK), committed).await;
                tokio::time::sleep_until((read + WAIT_COALESCE).min(deadline)).await;
            }
            let mut store = state.store.lock();
            let report = threads
                .iter()
                .map(|id| store.wait_report(id, &since))
                .collect::<Result<Vec<_>>>()?;
            let (events, _) = store.take_peers(caller, Some(&threads))?;
            drop(store);
            crate::delegation::emit_peers(core, caller, &events);
            Ok(json!({"threads": report, "events":events}))
        }
    }
}

fn spawn_cwd(cwd: Option<String>, host: Option<&str>, parent_cwd: String) -> String {
    match (
        cwd.filter(|dir| !dir.trim().is_empty()),
        host.filter(|h| !h.trim().is_empty()),
    ) {
        (Some(cwd), _) => cwd,
        (None, Some(_)) => String::new(),
        (None, None) => parent_cwd,
    }
}

fn authorize_warp_orders_caller(store: &Store, caller: &str, warp: Option<&str>) -> Result<Warp> {
    let caller_thread = store.thread(caller)?;
    let resolved = match warp {
        Some(w) => store.resolve_warp(w)?,
        None => {
            let wid = caller_thread
                .warp
                .as_deref()
                .context("Caller is not in a warp; pass warp explicitly")?;
            store.warp(wid)?
        }
    };
    if resolved.shared_host.is_some() {
        bail!(
            "Cannot update standing orders on a warp owned by a shared host from a personal thread"
        );
    }
    let members = store.members_of(&[resolved.id.as_str()])?;
    let has_delegate_member = members
        .iter()
        .any(|m| m.placement != Placement::Retired && m.delegate);
    let active_others: Vec<&crate::model::Thread> = members
        .iter()
        .filter(|m| m.id != caller_thread.id && m.placement != Placement::Retired)
        .collect();
    let has_direct_report = active_others
        .iter()
        .any(|m| m.reports_to.as_deref() == Some(caller_thread.id.as_str()));
    let governs_all = has_direct_report
        && active_others.iter().all(|m| {
            store
                .authority_over(&caller_thread.id, m)
                .ok()
                .flatten()
                .is_some()
        });
    let in_warp_captain = caller_thread.placement != Placement::Retired
        && caller_thread.warp.as_deref() == Some(resolved.id.as_str())
        && !has_delegate_member
        && governs_all;
    if !caller_thread.delegate && !in_warp_captain {
        bail!(
            "Only a thread that acts for the user or a captain with authority over every active member in the warp may update warp standing orders"
        );
    }
    Ok(resolved)
}

fn expand_warp_standing_orders(store: &Store, caller: &str, raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        Ok(String::new())
    } else {
        crate::mentions::with_linked_items(
            store,
            caller,
            None,
            raw.trim(),
            crate::mentions::REFERENCED_BYTES,
        )
    }
}

fn check_warp_orders_budget_preview(members: &[crate::model::Thread], orders: &str) -> Result<()> {
    let trimmed = orders.trim();
    if trimmed.len() > crate::instructions::MAX_BYTES {
        bail!(
            "Standing orders exceed {} bytes ({} bytes)",
            crate::instructions::MAX_BYTES,
            trimmed.len()
        );
    }
    for member in members {
        if member.placement == Placement::Retired {
            continue;
        }
        let thread_orders = if member.instructions_file.is_some() {
            member.standing_orders.as_str()
        } else {
            ""
        };
        let combined =
            crate::instructions::composed_with_warp(&member.instructions, trimmed, thread_orders)
                .len();
        if combined > crate::instructions::MAX_BYTES {
            bail!(
                "Warp standing orders would push thread {} effective instructions to {combined} bytes (limit {} bytes)",
                member.id,
                crate::instructions::MAX_BYTES
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_spawn_cwd_or_host_inherits_parent_workspace() {
        let parent = "/work/repo".to_owned();
        assert_eq!(spawn_cwd(None, None, parent.clone()), "/work/repo");
        assert_eq!(
            spawn_cwd(Some(String::new()), None, parent.clone()),
            "/work/repo"
        );
        assert_eq!(
            spawn_cwd(Some("   ".into()), None, parent.clone()),
            "/work/repo"
        );
        assert_eq!(spawn_cwd(None, Some(""), parent.clone()), "/work/repo");
        assert_eq!(spawn_cwd(None, Some("   "), parent.clone()), "/work/repo");
        assert_eq!(
            spawn_cwd(Some("  ".into()), Some("  "), parent.clone()),
            "/work/repo"
        );
        // Non-empty remote host without cwd uses that host's default workspace (empty string).
        assert_eq!(spawn_cwd(None, Some("remote-box"), parent.clone()), "");
        // Explicit cwd wins.
        assert_eq!(
            spawn_cwd(Some("/work/other".into()), None, parent),
            "/work/other"
        );
    }

    #[tokio::test]
    async fn foreign_target_ignores_blank_or_whitespace_host() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = crate::store::Store::open(root.path())?;
        let state = std::sync::Arc::new(crate::app::State::new(
            crate::app::Install {
                root: root.path().into(),
                resource_dir: root.path().into(),
                system_config_dir: root.path().into(),
                version: "test".into(),
            },
            store,
            crate::config::Config::default(),
            None,
        )?);
        struct Quiet;
        impl crate::app::Events for Quiet {
            fn emit(&self, _: &str, _: Value) -> Result<()> {
                Ok(())
            }
        }
        let core = Core::new(
            state,
            std::sync::Arc::new(Quiet),
            std::sync::Arc::new(crate::app::NoopPlatform),
        );
        for blank in ["", "   "] {
            let input = json!({
                "op": "spawn",
                "title": "t",
                "prompt": "p",
                "host": blank,
            });
            let op: WarpOp = serde_json::from_value(input.clone())?;
            assert!(
                foreign_target(&core, "caller", &op, input)?.is_none(),
                "{blank:?}"
            );
        }
        Ok(())
    }
}
