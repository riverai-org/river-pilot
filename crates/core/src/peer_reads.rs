//! Reads of records that stay on the host that owns their thread: plans and
//! notes (`artifacts`) are not replicated, so the hub asks the owner. Each
//! peer call is bounded by `READ_BOUND`; an owner that does not answer is
//! an error naming it, never a missing record.

use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::{Result, anyhow, bail};
use futures_util::{
    future::join_all,
    stream::{FuturesUnordered, StreamExt},
};
use serde_json::{Value, json};

use crate::{app::Core, link::LINK_ERROR, peers::Peer, session::Request};

/// How long a read waits for a peer before naming it unreachable.
pub const READ_BOUND: Duration = Duration::from_secs(5);

struct Answer {
    host: String,
    name: String,
    value: Result<Value>,
}

pub(crate) struct ScopedPlans {
    pub index: Value,
    pub peer_failures: Vec<String>,
}

/// One plan or note by id or unique prefix: this daemon's copy when it owns
/// the thread, else the owner's. A copy from a host that does not own the
/// plan's thread is ignored. `null` only when every host that could own it
/// answered without it.
pub async fn plan(core: &Core, id: &str, bound: Duration) -> Result<Value> {
    plan_hinted(core, id, None, bound).await
}

/// Like [`plan`], optionally using a caller-supplied `thread_id` hint to ask
/// the owning peer directly before falling back to linked-peer fan-out.
pub async fn plan_hinted(
    core: &Core,
    id: &str,
    thread_id: Option<&str>,
    bound: Duration,
) -> Result<Value> {
    let local_matches = core.state.reader.lock().plans_matching(id)?;
    let mut owned_here = Vec::new();
    let mut exact_peer = None;
    for item in local_matches {
        let Some(thread) = item["threadId"].as_str() else {
            continue;
        };
        let exact = item["id"]
            .as_str()
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
        match owner_of(core, thread) {
            Owner::Here => {
                if exact {
                    return Ok(item);
                }
                owned_here.push(item);
            }
            Owner::Peer(host) if exact => {
                if let Some(full_id) = item["id"].as_str() {
                    exact_peer = Some((host, full_id.to_owned()));
                }
            }
            Owner::Peer(_) => {}
        }
    }
    if owned_here.len() > 1 {
        bail!("Plan prefix {id} is ambiguous");
    }
    if let Some((host, full_id)) = exact_peer {
        return plan_from_host(core, &host, &full_id, bound).await;
    }
    if crate::records::is_id_prefix(id) && id.len() < 36 {
        if owned_here.len() == 1 && !has_linked_peers(core, None) {
            return Ok(owned_here.remove(0));
        }
        let scoped = plans_scoped(core, bound, true, None).await?;
        let needle = id.to_ascii_lowercase();
        let matches: Vec<&Value> = scoped.index["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|plan| {
                plan["id"]
                    .as_str()
                    .is_some_and(|candidate| candidate.to_ascii_lowercase().starts_with(&needle))
            })
            .collect();
        return match matches.len() {
            0 => match unreachable_error(&scoped.index["unreachable"]) {
                Some(error) => bail!("{error}"),
                None => Ok(Value::Null),
            },
            1 => {
                if !scoped.peer_failures.is_empty() {
                    bail!("{}", scoped.peer_failures.join("; "));
                }
                let full_id = matches[0]["id"].as_str().unwrap_or(id);
                if owned_here.len() == 1 && owned_here[0]["id"].as_str() == Some(full_id) {
                    return Ok(owned_here.remove(0));
                }
                if let Some(host) = matches[0]["threadId"]
                    .as_str()
                    .and_then(|thread| remote_owner(core, thread))
                {
                    plan_from_host(core, &host, full_id, bound).await
                } else {
                    plan_from_peers(core, full_id, bound, None).await
                }
            }
            _ => bail!("Plan prefix {id} is ambiguous"),
        };
    }
    if owned_here.len() == 1 {
        return Ok(owned_here.remove(0));
    }
    let lookup_id = if crate::records::is_id_prefix(id) {
        id.to_ascii_lowercase()
    } else {
        id.to_owned()
    };
    if let Some(host) = thread_id.and_then(|thread| remote_owner(core, thread)) {
        return plan_with_hinted_host(core, &host, &lookup_id, bound).await;
    }
    plan_from_peers(core, &lookup_id, bound, None).await
}

/// Queries the hinted owning host first (zero sibling-peer fan-out in the
/// common case), but limits its exclusive head start when other linked peers
/// exist so a stale hint to a hanging host still falls back to healthy peers
/// within the same `bound` deadline.
async fn plan_with_hinted_host(
    core: &Core,
    hint_host: &str,
    id: &str,
    bound: Duration,
) -> Result<Value> {
    let other_peers: Vec<Arc<Peer>> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| peer.host != hint_host)
        .collect();
    let mut failures: Vec<String> = unlinked(core)
        .into_iter()
        .map(|host| unreachable(&short(&host), "not linked to this daemon"))
        .collect();
    let Some(hint_peer) = core.state.peers.get(hint_host) else {
        if other_peers.is_empty() {
            bail!(
                "{}",
                unreachable(&short(hint_host), "not linked to this daemon")
            );
        }
        return match plan_from_peers(
            core,
            id,
            bound,
            Some(&other_peers.iter().map(|peer| peer.host.clone()).collect()),
        )
        .await
        {
            Ok(plan) if !plan.is_null() => Ok(plan),
            Ok(_) => bail!(
                "{}",
                unreachable(&short(hint_host), "not linked to this daemon")
            ),
            Err(error) => Err(error),
        };
    };

    if other_peers.is_empty() {
        return match plan_from_host(core, hint_host, id, bound).await {
            Ok(plan) if !plan.is_null() => Ok(plan),
            Ok(_) if !failures.is_empty() => bail!("{}", failures.join("; ")),
            other => other,
        };
    }

    let deadline = tokio::time::Instant::now() + bound;
    let input = json!({"id": id, "local": true, "restrictedRead": false});
    let mut pending: FuturesUnordered<_> = FuturesUnordered::new();
    pending.push(ask_one(hint_peer, "plan", input.clone(), bound));

    let head_start = (bound / 2).min(Duration::from_millis(500));
    tokio::select! {
        maybe_answer = pending.next() => {
            if let Some(answer) = maybe_answer {
                match answer.value {
                    Ok(plan) if owned_by(core, &plan, &answer.host) => return Ok(plan),
                    Ok(_) => {}
                    Err(error) => failures.push(unreachable(&answer.name, &format!("{error:#}"))),
                }
            }
        }
        () = tokio::time::sleep(head_start) => {}
    }

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if !remaining.is_zero() {
        for peer in other_peers {
            pending.push(ask_one(peer, "plan", input.clone(), remaining));
        }
    }

    while let Some(answer) = pending.next().await {
        match answer.value {
            Ok(plan) if owned_by(core, &plan, &answer.host) => return Ok(plan),
            Ok(_) => {}
            Err(error) => failures.push(unreachable(&answer.name, &format!("{error:#}"))),
        }
    }
    if failures.is_empty() {
        Ok(Value::Null)
    } else {
        bail!("{}", failures.join("; "))
    }
}

pub(crate) async fn plan_from_host(
    core: &Core,
    host: &str,
    id: &str,
    bound: Duration,
) -> Result<Value> {
    plan_from_host_scoped(core, host, id, bound, false).await
}

pub(crate) async fn plan_from_host_scoped(
    core: &Core,
    host: &str,
    id: &str,
    bound: Duration,
    restricted: bool,
) -> Result<Value> {
    let Some(peer) = core.state.peers.get(host) else {
        bail!("{}", unreachable(&short(host), "not linked to this daemon"));
    };
    let mut failures = Vec::new();
    for answer in ask(
        vec![peer],
        "plan",
        json!({"id": id, "local": true, "restrictedRead": restricted}),
        bound,
    )
    .await
    {
        match answer.value {
            Ok(plan) if owned_by(core, &plan, &answer.host) => {
                return Ok(with_host(plan, &answer.host));
            }
            Ok(_) => {}
            Err(error) => failures.push(unreachable(&answer.name, &format!("{error:#}"))),
        }
    }
    if failures.is_empty() {
        Ok(Value::Null)
    } else {
        bail!("{}", failures.join("; "))
    }
}

pub(crate) async fn plan_from_peers(
    core: &Core,
    id: &str,
    bound: Duration,
    hosts: Option<&HashSet<String>>,
) -> Result<Value> {
    plan_from_peers_scoped(core, id, bound, hosts, false).await
}

pub(crate) async fn plan_from_peers_scoped(
    core: &Core,
    id: &str,
    bound: Duration,
    hosts: Option<&HashSet<String>>,
    restricted: bool,
) -> Result<Value> {
    let peers: Vec<Arc<Peer>> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| hosts.is_none_or(|allowed| allowed.contains(&peer.host)))
        .collect();
    let mut failures: Vec<String> = unlinked(core)
        .into_iter()
        .filter(|host| hosts.is_none_or(|allowed| allowed.contains(host)))
        .map(|host| unreachable(&short(&host), "not linked to this daemon"))
        .collect();
    let input = json!({"id": id, "local": true, "restrictedRead": restricted});
    let mut pending: FuturesUnordered<_> = peers
        .into_iter()
        .map(|peer| ask_one(peer, "plan", input.clone(), bound))
        .collect();
    while let Some(answer) = pending.next().await {
        match answer.value {
            Ok(plan) if owned_by(core, &plan, &answer.host) => {
                return Ok(with_host(plan, &answer.host));
            }
            Ok(_) => {}
            Err(error) => failures.push(unreachable(&answer.name, &format!("{error:#}"))),
        }
    }
    if failures.is_empty() {
        Ok(Value::Null)
    } else {
        bail!("{}", failures.join("; "))
    }
}

/// Every plan and note: this daemon's for the threads it owns, and each
/// linked peer's for the threads that peer owns. With `summaries`, each
/// plan is a `plans::plan_summary`, whatever a peer sent, and `threads`
/// lists only the threads that own a plan. Hosts that did not answer, or
/// own replica threads here without a link, are listed in `unreachable`.
pub async fn plans(core: &Core, bound: Duration, summaries: bool) -> Result<Value> {
    Ok(plans_scoped(core, bound, summaries, None).await?.index)
}

pub(crate) async fn plans_scoped(
    core: &Core,
    bound: Duration,
    summaries: bool,
    hosts: Option<&HashSet<String>>,
) -> Result<ScopedPlans> {
    plans_scoped_with_privacy(core, bound, summaries, hosts, false).await
}

pub(crate) async fn plans_scoped_with_privacy(
    core: &Core,
    bound: Duration,
    summaries: bool,
    hosts: Option<&HashSet<String>>,
    restricted: bool,
) -> Result<ScopedPlans> {
    let index = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let mut index = if summaries {
            reader.plan_summaries()?
        } else {
            reader.plans()?
        };
        if restricted {
            crate::workflow::filter_restricted_plan_index(&reader, &mut index)?;
        }
        index
    };
    plans_scoped_from_local(core, index, bound, summaries, hosts, restricted).await
}

pub(crate) async fn plans_scoped_from_local(
    core: &Core,
    mut index: Value,
    bound: Duration,
    summaries: bool,
    hosts: Option<&HashSet<String>>,
    restricted: bool,
) -> Result<ScopedPlans> {
    let own = core.state.host.clone();
    let mut plans = owned_plans(&index, &own);
    let mut peer_threads = Vec::new();
    let mut unreachable_hosts: Vec<Value> = unlinked(core)
        .into_iter()
        .filter(|host| hosts.is_none_or(|allowed| allowed.contains(host)))
        .map(|host| json!({"name": short(&host), "error": "not linked to this daemon"}))
        .collect();
    let mut peer_failures = Vec::new();
    let peers: Vec<Arc<Peer>> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| hosts.is_none_or(|allowed| allowed.contains(&peer.host)))
        .collect();
    for answer in ask(
        peers,
        "plans",
        json!({"local": true, "summaries": summaries, "restrictedRead": restricted}),
        bound,
    )
    .await
    {
        match answer.value {
            Ok(theirs) => {
                plans.extend(
                    owned_plans(&theirs, &answer.host)
                        .into_iter()
                        .filter(|plan| owned_by(core, plan, &answer.host))
                        .map(|plan| {
                            let plan = if summaries {
                                crate::plans::plan_summary(plan)
                            } else {
                                plan
                            };
                            with_host(plan, &answer.host)
                        }),
                );
                if summaries {
                    peer_threads.extend(theirs["threads"].as_array().cloned().unwrap_or_default());
                }
            }
            Err(error) => {
                let message = format!("{error:#}");
                peer_failures.push(unreachable(&answer.name, &message));
                unreachable_hosts.push(json!({
                    "name": answer.name,
                    "error": message.trim_start_matches(LINK_ERROR)
                }));
            }
        }
    }
    plans.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    if summaries {
        index["threads"] = json!(owners(core, &plans, peer_threads)?);
    }
    index["plans"] = json!(plans);
    index["unreachable"] = json!(unreachable_hosts);
    Ok(ScopedPlans {
        index,
        peer_failures,
    })
}

pub(crate) fn has_linked_peers(core: &Core, hosts: Option<&HashSet<String>>) -> bool {
    core.state
        .peers
        .all()
        .iter()
        .any(|peer| hosts.is_none_or(|allowed| allowed.contains(&peer.host)))
}

pub(crate) fn remote_owner(core: &Core, thread: &str) -> Option<String> {
    match crate::peers::owner(core, thread) {
        crate::peers::Owner::Peer(host) => Some(host),
        crate::peers::Owner::Here | crate::peers::Owner::Unknown => None,
    }
}

pub(crate) fn unreachable_error(unreachable_list: &Value) -> Option<String> {
    let failures: Vec<String> = unreachable_list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(unreachable(
                entry["name"].as_str()?,
                entry["error"].as_str()?,
            ))
        })
        .collect();
    (!failures.is_empty()).then(|| failures.join("; "))
}

/// The threads that own `plans`, as `plans::thread_summary`: this daemon's
/// copy of each, else the copy a peer sent beside its plans.
fn owners(core: &Core, plans: &[Value], peer_threads: Vec<Value>) -> Result<Vec<Value>> {
    let wanted: HashSet<&str> = plans
        .iter()
        .filter_map(|plan| plan["threadId"].as_str())
        .collect();
    let mut threads: Vec<Value> = core
        .state
        .reader
        .lock()
        .threads()?
        .iter()
        .filter(|thread| wanted.contains(thread.id.as_str()))
        .map(|thread| Ok(crate::plans::thread_summary(&serde_json::to_value(thread)?)))
        .collect::<Result<_>>()?;
    let mut listed: HashSet<String> = threads
        .iter()
        .filter_map(|thread| thread["id"].as_str().map(str::to_owned))
        .collect();
    for thread in peer_threads {
        let Some(id) = thread["id"].as_str() else {
            continue;
        };
        if wanted.contains(id) && listed.insert(id.to_owned()) {
            threads.push(crate::plans::thread_summary(&thread));
        }
    }
    Ok(threads)
}

/// Records `host` on a peer's plan or brief so follow-up writes (such as
/// `set_brief_state`) route directly to its owner even before the hub
/// replicates that thread. Overwrites any stale `host` value after handoffs.
fn with_host(mut plan: Value, host: &str) -> Value {
    if let Some(fields) = plan.as_object_mut() {
        fields.insert("host".into(), json!(host));
    }
    plan
}

/// Whether `plan` came from the host that owns its thread, as this daemon's
/// replicas record it. A thread this daemon does not know counts as owned
/// by whoever answered.
fn owned_by(core: &Core, plan: &Value, host: &str) -> bool {
    let Some(thread) = plan["threadId"].as_str() else {
        return false;
    };
    match crate::peers::owner(core, thread) {
        crate::peers::Owner::Peer(owner) => owner == host,
        crate::peers::Owner::Here => false,
        crate::peers::Owner::Unknown => true,
    }
}

/// The hosts that own replica threads here but have no link.
fn unlinked(core: &Core) -> Vec<String> {
    let linked: HashSet<String> = core
        .state
        .peers
        .all()
        .iter()
        .map(|peer| peer.host.clone())
        .collect();
    let mut hosts: Vec<String> = core
        .state
        .store
        .lock()
        .replicas
        .lock()
        .values()
        .filter(|host| !linked.contains(*host))
        .cloned()
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The plans in `index` whose thread `host` owns, by the threads listed
/// beside them. A plan whose thread is not listed counts as `host`'s.
fn owned_plans(index: &Value, host: &str) -> Vec<Value> {
    let threads = index["threads"].as_array().cloned().unwrap_or_default();
    index["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|plan| {
            threads
                .iter()
                .find(|thread| thread["id"] == plan["threadId"])
                .is_none_or(|thread| thread["host"].as_str().is_none_or(|owner| owner == host))
        })
        .cloned()
        .collect()
}

enum Owner {
    Here,
    Peer(String),
}

fn owner_of(core: &Core, thread: &str) -> Owner {
    match crate::peers::owner(core, thread) {
        crate::peers::Owner::Peer(host) => Owner::Peer(host),
        crate::peers::Owner::Here | crate::peers::Owner::Unknown => Owner::Here,
    }
}

async fn ask_one(peer: Arc<Peer>, operation: &str, input: Value, bound: Duration) -> Answer {
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: operation.to_owned(),
        input: Some(input),
    };
    let value = match tokio::time::timeout(bound, peer.call(request)).await {
        Ok(value) => value,
        Err(_) => Err(anyhow!("did not answer within {}s", bound.as_secs_f32())),
    };
    Answer {
        host: peer.host.clone(),
        name: peer.name.clone(),
        value,
    }
}

async fn ask(peers: Vec<Arc<Peer>>, operation: &str, input: Value, bound: Duration) -> Vec<Answer> {
    join_all(
        peers
            .into_iter()
            .map(|peer| ask_one(peer, operation, input.clone(), bound)),
    )
    .await
}

fn unreachable(name: &str, error: &str) -> String {
    let error = error.trim_start_matches(LINK_ERROR);
    format!("{LINK_ERROR}{name} unreachable: {error}")
}

fn short(host: &str) -> String {
    host.chars().take(8).collect()
}
