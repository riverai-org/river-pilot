use std::{collections::HashSet, time::Duration};

use anyhow::{Context, Result, bail};
use rusqlite::params;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    app::Core,
    peer_reads::{self, READ_BOUND},
    records::is_id_prefix,
    store::{Store, rows},
};

#[derive(Deserialize, JsonSchema)]
pub struct CreateBrief {
    pub title: String,
    /// One sentence the Briefs list shows under the title.
    pub summary: String,
    /// The brief's Markdown body.
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateBrief {
    pub id: String,
    pub revision: u64,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadBrief {
    /// The brief to read in full; omit to list every brief, newest first.
    pub id: Option<String>,
}

#[derive(Deserialize)]
pub struct SetBriefState {
    pub id: String,
    pub unread: Option<bool>,
    pub archived: Option<bool>,
}

impl Store {
    pub fn create_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: CreateBrief = serde_json::from_value(input).context("Invalid brief")?;
        self.update_artifact(
            owner,
            &json!({
                "kind": "brief", "revision": 0, "title": input.title,
                "summary": input.summary, "text": input.text,
                "unread": true, "archived": false,
            }),
        )
    }

    pub fn update_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: UpdateBrief = serde_json::from_value(input).context("Invalid brief update")?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        if brief["revision"].as_u64() != Some(input.revision) {
            bail!("This brief changed since you read it. Read the latest revision before saving.");
        }
        for (field, value) in [
            ("title", input.title),
            ("summary", input.summary),
            ("text", input.text),
        ] {
            if let Some(value) = value {
                brief[field] = json!(value);
            }
        }
        // A new revision from the agent brings new content to read while keeping archive status.
        brief["unread"] = json!(true);
        self.update_artifact(owner, &brief)
    }

    /// Updates a brief's read/archived state in place without creating a new
    /// revision or changing its timestamp, so users can triage briefs while
    /// the owning thread is busy.
    pub fn set_brief_state(&mut self, owner: &str, input: Value) -> Result<Value> {
        self.writable(owner)?;
        let input: SetBriefState =
            serde_json::from_value(input).context("Invalid brief state update")?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        let mut changed = false;
        if let Some(unread) = input.unread
            && brief["unread"].as_bool() != Some(unread)
        {
            brief["unread"] = json!(unread);
            changed = true;
        }
        if let Some(archived) = input.archived
            && brief["archived"].as_bool() != Some(archived)
        {
            brief["archived"] = json!(archived);
            changed = true;
        }
        if !changed {
            return Ok(brief);
        }
        self.conn.execute(
            "UPDATE artifacts SET body=?2 WHERE id=?1",
            params![input.id, brief.to_string()],
        )?;
        Ok(brief)
    }
}

/// One brief in full by `id` (or unique prefix / `brief:<id>`), or every
/// brief on this host and its linked peers, newest first, without bodies.
pub async fn read(core: &Core, input: Value) -> Result<Value> {
    read_for(core, None, input).await
}

/// Like [`read`], applying any extension-supplied thread read scope for `caller`.
pub async fn read_for(core: &Core, caller: Option<&str>, input: Value) -> Result<Value> {
    read_for_with_bound(core, caller, input, READ_BOUND).await
}

#[cfg(test)]
pub(crate) async fn read_with_bound(core: &Core, input: Value, bound: Duration) -> Result<Value> {
    read_for_with_bound(core, None, input, bound).await
}

#[cfg(test)]
static TEST_BRIEFS_MID_TX_HOOK: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    parking_lot::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_test_briefs_mid_tx_hook(hook: Box<dyn FnOnce() + Send>) {
    *TEST_BRIEFS_MID_TX_HOOK.lock() = Some(hook);
}

#[cfg(test)]
fn run_test_briefs_mid_tx_hook() {
    let hook = TEST_BRIEFS_MID_TX_HOOK.lock().take();
    if let Some(hook) = hook {
        hook();
    }
}

async fn read_for_with_bound(
    core: &Core,
    caller: Option<&str>,
    input: Value,
    bound: Duration,
) -> Result<Value> {
    let input: ReadBrief = serde_json::from_value(input).context("Invalid brief read")?;
    if let Some(id) = input.id {
        return read_one(core, caller, &id, bound).await;
    }
    let (allowed, local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        #[cfg(test)]
        run_test_briefs_mid_tx_hook();
        let mut local_index = reader.plan_summaries()?;
        if allowed.is_some() {
            crate::workflow::filter_restricted_plan_index(&reader, &mut local_index)?;
        }
        (allowed, local_index)
    };
    let restricted = allowed.is_some();
    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    let mut index = peer_reads::plans_scoped_from_local(
        core,
        local_index,
        bound,
        true,
        host_filter.as_ref(),
        restricted,
    )
    .await?
    .index;
    let briefs: Vec<Value> = index["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|artifact| artifact["kind"] == "brief")
        .filter(|artifact| {
            allowed.as_ref().is_none_or(|threads| {
                artifact["threadId"]
                    .as_str()
                    .is_some_and(|thread| threads.contains(thread))
            })
        })
        .cloned()
        .collect();
    Ok(json!({"briefs": briefs, "unreachable": index["unreachable"].take()}))
}

fn remote_owners(core: &Core, threads: &HashSet<String>) -> HashSet<String> {
    threads
        .iter()
        .filter_map(|thread| peer_reads::remote_owner(core, thread))
        .collect()
}

async fn read_one(core: &Core, caller: Option<&str>, raw: &str, bound: Duration) -> Result<Value> {
    let raw = raw.trim();
    let id = strip_brief_scheme(raw);
    if id.is_empty() {
        bail!("No brief {raw}");
    }
    let is_prefix = is_id_prefix(id) && id.len() < 36;
    let mut local_briefs = Vec::new();
    let mut blocked_exact = false;
    let mut exact_non_brief = false;
    let mut exact_peer: Option<(String, String, String, bool)> = None;
    let (allowed, prefix_local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        let restricted = allowed.is_some();
        #[cfg(test)]
        run_test_briefs_mid_tx_hook();
        let local_matches = reader.plans_matching(id)?;
        for item in local_matches {
            let Some(thread) = item["threadId"].as_str() else {
                continue;
            };
            let exact = item["id"]
                .as_str()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
            let is_brief = item["kind"] == "brief";
            match crate::peers::owner(core, thread) {
                crate::peers::Owner::Here => {
                    if is_brief {
                        if allowed
                            .as_ref()
                            .is_none_or(|threads| threads.contains(thread))
                        {
                            if restricted {
                                let local_thread = reader.find_thread(thread)?;
                                let Some(local_thread) = local_thread else {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                };
                                if crate::modules::allow_restricted_flags(&local_thread.flags)
                                    .is_err()
                                {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                }
                            }
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            blocked_exact = true;
                        }
                    } else if exact {
                        exact_non_brief = true;
                    }
                }
                crate::peers::Owner::Peer(host) if exact => {
                    if let Some(full_id) = item["id"].as_str() {
                        exact_peer = Some((host, full_id.to_owned(), thread.to_owned(), is_brief));
                    }
                }
                crate::peers::Owner::Peer(_) => {}
                crate::peers::Owner::Unknown => {
                    if !restricted {
                        if is_brief {
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            exact_non_brief = true;
                        }
                    }
                }
            }
        }
        let prefix_index = if is_prefix {
            let mut idx = reader.plan_summaries()?;
            if restricted {
                crate::workflow::filter_restricted_plan_index(&reader, &mut idx)?;
            }
            Some(idx)
        } else {
            None
        };
        (allowed, prefix_index)
    };
    let restricted = allowed.is_some();
    if local_briefs.len() > 1 {
        bail!("Brief prefix {id} is ambiguous");
    }
    if blocked_exact {
        bail!("Brief {id} is outside this session's readable scope");
    }
    if exact_non_brief {
        bail!("No brief {id}");
    }
    if let Some((host, full_id, thread, is_brief)) = exact_peer {
        if let Some(ref threads) = allowed
            && !threads.contains(&thread)
        {
            if is_brief {
                bail!("Brief {id} is outside this session's readable scope");
            }
            bail!("No brief {id}");
        }
        let brief =
            peer_reads::plan_from_host_scoped(core, &host, &full_id, bound, restricted).await?;
        return validate_remote_brief(brief, id, allowed.as_ref());
    }

    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    if let Some(prefix_index) = prefix_local_index {
        if local_briefs.len() == 1 && !peer_reads::has_linked_peers(core, host_filter.as_ref()) {
            return Ok(local_briefs.remove(0));
        }
        if host_filter.as_ref().is_some_and(HashSet::is_empty) {
            bail!("No brief {id}");
        }
        let scoped = peer_reads::plans_scoped_from_local(
            core,
            prefix_index,
            bound,
            true,
            host_filter.as_ref(),
            restricted,
        )
        .await?;
        let needle = id.to_ascii_lowercase();
        let matches: Vec<&Value> = scoped.index["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|artifact| artifact["kind"] == "brief")
            .filter(|artifact| {
                allowed.as_ref().is_none_or(|threads| {
                    artifact["threadId"]
                        .as_str()
                        .is_some_and(|thread| threads.contains(thread))
                })
            })
            .filter(|artifact| {
                artifact["id"]
                    .as_str()
                    .is_some_and(|candidate| candidate.to_ascii_lowercase().starts_with(&needle))
            })
            .collect();
        return match matches.len() {
            0 => {
                if let Some(error) = peer_reads::unreachable_error(&scoped.index["unreachable"]) {
                    bail!("{error}");
                }
                bail!("No brief {id}");
            }
            1 => {
                if !scoped.peer_failures.is_empty() {
                    bail!("{}", scoped.peer_failures.join("; "));
                }
                let full_id = matches[0]["id"].as_str().unwrap_or(id);
                if local_briefs.len() == 1 && local_briefs[0]["id"].as_str() == Some(full_id) {
                    return Ok(local_briefs.remove(0));
                }
                let brief = if let Some(host) = matches[0]["threadId"]
                    .as_str()
                    .and_then(|thread| peer_reads::remote_owner(core, thread))
                {
                    peer_reads::plan_from_host_scoped(core, &host, full_id, bound, restricted)
                        .await?
                } else {
                    peer_reads::plan_from_peers_scoped(
                        core,
                        full_id,
                        bound,
                        host_filter.as_ref(),
                        restricted,
                    )
                    .await?
                };
                validate_remote_brief(brief, id, allowed.as_ref())
            }
            _ => bail!("Brief prefix {id} is ambiguous"),
        };
    }
    if local_briefs.len() == 1 {
        return Ok(local_briefs.remove(0));
    }
    if host_filter.as_ref().is_some_and(HashSet::is_empty) {
        bail!("No brief {id}");
    }
    let lookup_id = if is_id_prefix(id) {
        id.to_ascii_lowercase()
    } else {
        id.to_owned()
    };
    let brief = peer_reads::plan_from_peers_scoped(
        core,
        &lookup_id,
        bound,
        host_filter.as_ref(),
        restricted,
    )
    .await?;
    validate_remote_brief(brief, id, allowed.as_ref())
}

fn strip_brief_scheme(id: &str) -> &str {
    match id.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("brief:") => id[6..].trim(),
        _ => id,
    }
}

fn validate_remote_brief(
    brief: Value,
    id: &str,
    allowed: Option<&HashSet<String>>,
) -> Result<Value> {
    if brief["kind"] != "brief" {
        bail!("No brief {id}");
    }
    if let Some(threads) = allowed
        && !brief["threadId"]
            .as_str()
            .is_some_and(|thread| threads.contains(thread))
    {
        bail!("Brief {id} is outside this session's readable scope");
    }
    Ok(brief)
}
