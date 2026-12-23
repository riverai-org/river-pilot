//! External team-share route resolution (`remote_routes`) and untrusted context framing.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, bail, ensure};
use parking_lot::RwLock;
use river_pilot_harness::tools::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::records::{ReadThread, ThreadView};
use crate::{app::Core, store::Store, warps::SendKind};

pub type ExtFut<'a, T> = BoxFuture<'a, Result<T>>;
pub type ExtThread = ExternalReadThreadResponse;
type ExtT = Arc<dyn ExternalTeamTransport>;
type ExtCtx = ExternalContextKind;
type OptVal = Result<Option<Value>>;
type Route = RemoteRoute;
type F<'a, T> = ExtFut<'a, T>;
type R<'a> = &'a Route;
type S<'a> = &'a str;

pub trait ExternalTeamTransport: Send + Sync + 'static {
    fn read_thread<'a>(&'a self, r: R<'a>, v: ThreadView, b: Option<i64>) -> F<'a, ExtThread>;
    fn read_brief<'a>(&'a self, r: R<'a>, id: S<'a>) -> F<'a, Option<ExternalBrief>>;
    fn warp_send<'a>(&'a self, r: R<'a>, f: S<'a>, q: S<'a>, k: ExtCtx, t: S<'a>) -> F<'a, Value>;
}
static TRANSPORTS: OnceLock<RwLock<HashMap<Option<String>, ExtT>>> = OnceLock::new();

pub fn set_external_transport(host: Option<String>, t: Option<ExtT>) {
    let mut g = TRANSPORTS.get_or_init(Default::default).write();
    if let Some(t) = t {
        g.insert(host, t);
    } else {
        g.remove(&host);
    }
}
pub(crate) fn caller_may_access_external(st: &Store, who: &str) -> Result<bool> {
    if who.is_empty() || st.is_running_external_team_turn(who)? {
        return Ok(false);
    }
    let ok = st.find_thread(who)?.is_some_and(|t| t.published.is_none());
    Ok(ok && crate::modules::readable_threads(st, who)?.is_none())
}
pub fn resolve_external_route(root: &Path, kind: &str, id: &str) -> Result<Option<Route>> {
    resolve_external_route_inner(root, None, kind, id)
}
fn resolve_external_route_inner(
    root: &Path,
    host_id: Option<&str>,
    kind: &str,
    id: &str,
) -> Result<Option<Route>> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let Some(db) = TeamSharingDb::open_if_exists_read_only(root)? else {
        return Ok(None);
    };
    let mut rs = db.active_remote_routes(kind, id, chrono::Utc::now().timestamp_millis())?;
    if let Some(host) = host_id {
        rs.retain(|r| {
            !r.namespace.starts_with("oss:")
                || r.owner_id
                    .parse::<river_pilot_net::EndpointId>()
                    .ok()
                    .is_some_and(|ep| super::peers_config::is_known_peer_in_memory(root, host, &ep))
        });
    }
    let Some(f) = rs.first() else {
        return Ok(None);
    };
    let same = rs[1..]
        .iter()
        .all(|r| r.owner_id == f.owner_id && r.namespace == f.namespace);
    ensure!(same, "Ambiguous external {kind} route for {id}");
    Ok(rs.into_iter().next())
}
fn pick(c: &Core, who: &str, kind: &str, id: &str, send: bool) -> Result<Option<(Route, ExtT)>> {
    let loc_t = kind == "thread" && c.state.reader.lock().find_thread(id)?.is_some();
    if who.is_empty() || !tool::tool_available(c) || loc_t {
        return Ok(None);
    }
    let Some(r) = resolve_external_route_inner(&c.state.root, Some(&c.state.host), kind, id)?
    else {
        return Ok(None);
    };
    let host = {
        let st = c.state.reader.lock();
        let ok = caller_may_access_external(&st, who)?;
        ensure!(ok, "Restricted sessions cannot access team shares");
        if send {
            let mut t = st.thread(who)?;
            preflight_share_thread_with_store(&st, &t)?;
            (t.id, t.host) = (
                r.object_id.clone(),
                super::decode_route_hosts(&r.host_id)
                    .into_iter()
                    .next()
                    .unwrap_or_default(),
            );
            (t.published, t.parent, t.warp) = (None, None, None);
            t.flags.clear();
            crate::modules::allow_warp_send(&st, who, &t)?;
        }
        st.host.clone()
    };
    let tr = if r.namespace.starts_with("oss:") {
        TRANSPORTS
            .get()
            .and_then(|m| m.read().get(&Some(host)).cloned())
            .or_else(|| {
                TeamPeersConfig::has_any_peers_for_host(&c.state.root, &c.state.host)
                    .ok()
                    .filter(|has| *has)
                    .map(|_| shared_transport(c) as ExtT)
            })
    } else if let Some(dir_id) = r.namespace.strip_prefix("dir:") {
        TRANSPORTS
            .get()
            .and_then(|m| {
                let g = m.read();
                g.get(&Some(host)).or_else(|| g.get(&None)).cloned()
            })
            .or_else(|| {
                let hosted_on = c.state.config.lock().team_sharing.hosted_directory_enabled;
                (hosted_on
                    && super::directories()
                        .iter()
                        .any(|d| d.id() == dir_id && d.is_available(c)))
                .then(|| shared_transport(c) as ExtT)
            })
    } else {
        TRANSPORTS.get().and_then(|m| {
            let g = m.read();
            g.get(&Some(host)).or_else(|| g.get(&None)).cloned()
        })
    };
    let Some(tr) = tr else {
        bail!("No external transport for {} ({})", r.object_id, r.owner_id);
    };
    Ok(Some((r, tr)))
}
fn wrap(k: ExtCtx, peer: &str, share: &str, v: &impl Serialize) -> Result<Value> {
    let raw = serde_json::to_string(v)?;
    Ok(json!({"external": true, "context": frame_external_context(k, peer, share, &raw)}))
}
pub fn frame_read_thread(peer: &str, share: &str, r: &ExtThread) -> Result<Value> {
    wrap(ExtCtx::ReadThread, peer, share, r)
}
pub fn frame_read_brief(peer: &str, share: &str, b: &ExternalBrief) -> Result<Value> {
    wrap(ExtCtx::ReadBrief, peer, share, b)
}
pub fn frame_share_listing(s: &DirectoryShare) -> Result<String> {
    let (raw, p, id) = (serde_json::to_string(s)?, &s.owner_id, &s.share_id);
    Ok(frame_external_context(ExtCtx::ShareListing, p, id, &raw))
}
pub(crate) async fn try_read_ext_thread(c: &Core, who: &str, id: &str, req: &ReadThread) -> OptVal {
    let Some((r, t)) = pick(c, who, "thread", id, false)? else {
        return Ok(None);
    };
    let v = req.view.unwrap_or_default();
    let ok = req.before.is_none() || matches!(v, ThreadView::Transcript);
    ensure!(ok, "before is only supported with view=transcript");
    let resp = t.read_thread(&r, v, req.before).await?;
    let out = frame_read_thread(&r.owner_id, &r.root_share_id, &resp)?;
    Ok(Some(out))
}
pub(crate) async fn try_read_ext_brief(c: &Core, who: Option<&str>, id: &str) -> OptVal {
    let Some((r, t)) = pick(c, who.unwrap_or(""), "brief", id, false)? else {
        return Ok(None);
    };
    let Some(b) = t.read_brief(&r, id).await? else {
        bail!("External brief {id} unavailable");
    };
    Ok(Some(frame_read_brief(&r.owner_id, &r.root_share_id, &b)?))
}
pub(crate) async fn try_send_ext_warp(c: &Core, w: &str, id: &str, k: SendKind, t: &str) -> OptVal {
    let Some((r, tr)) = pick(c, w, "thread", id, true)? else {
        return Ok(None);
    };
    let ext = match k {
        SendKind::Request => ExtCtx::Request,
        SendKind::Message => ExtCtx::Message,
        _ => bail!("External warp send supports only request or message"),
    };
    let req = Uuid::new_v4().to_string();
    let del = tr.warp_send(&r, w, &req, ext, t).await?;
    let raw = serde_json::to_string(&json!({"thread": r.object_id, "delivery": del}))?;
    let ctx = frame_external_context(ExtCtx::Reply, &r.owner_id, &r.root_share_id, &raw);
    let out = json!({"external": true, "requestId": req, "context": ctx});
    Ok(Some(out))
}
