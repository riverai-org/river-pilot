use std::{collections::HashSet, time::Duration};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use rusqlite::params;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    app::Core,
    delegation::{PeerEvent, PeerKind, insert_peer},
    model::{FailedOn, Placement, Status, Thread},
    queue::{Delivery, RequestOrigin},
    store::{Store, rows},
};

const FIRST_PROBE: Duration = Duration::from_secs(60);
const MAX_PROBE: Duration = Duration::from_secs(300);

/// Starts probing `base_url` unless a probe is already running for it. The
/// probe reports the threads that failed on the endpoint to their watchers,
/// coalesced per probe interval, and resumes every one of them once the
/// endpoint answers.
pub fn watch(core: &Core, base_url: String) {
    if !core.state.gateway_probes.lock().insert(base_url.clone()) {
        return;
    }
    let core = core.clone();
    core.clone().runtime().spawn(async move {
        probe(&core, &base_url).await;
        core.state.gateway_probes.lock().remove(&base_url);
    });
}

/// Resumes probing for the endpoints that threads were left failed on,
/// after a launch.
pub fn start(core: &Core) {
    let endpoints = core.state.store.lock().gateway_endpoints();
    match endpoints {
        Ok(endpoints) => {
            for base_url in endpoints {
                watch(core, base_url);
            }
        }
        Err(error) => error!(%error, "reading threads that failed on a model gateway"),
    }
}

async fn probe(core: &Core, base_url: &str) {
    let mut announced = HashSet::new();
    let mut wait = FIRST_PROBE;
    loop {
        tokio::time::sleep(wait).await;
        announce(core, base_url, &mut announced);
        if river_pilot_harness::responses::reachable(base_url).await {
            break;
        }
        info!(base_url, ?wait, "model gateway still unreachable");
        wait = (wait * 2).min(MAX_PROBE);
    }
    resume(core, base_url).await;
}

fn announce(core: &Core, base_url: &str, announced: &mut HashSet<String>) {
    let digests = (|| -> Result<_> {
        let mut store = core.state.store.lock();
        let failed: Vec<Thread> = store
            .gateway_failed(base_url)?
            .into_iter()
            .filter(|thread| announced.insert(thread.id.clone()))
            .collect();
        store.gateway_digest(&failed, |listing| {
            format!(
                "Model gateway {base_url} unreachable: {} watched thread{} failed ({listing}). River Pilot will resume them when it answers.",
                failed.len(),
                if failed.len() == 1 { "" } else { "s" }
            )
        })
    })();
    match digests {
        Ok(digests) => crate::delegation::deliver_watches(core, digests),
        Err(error) => warn!(%error, base_url, "reporting a model gateway outage to watchers"),
    }
}

pub(crate) async fn resume(core: &Core, base_url: &str) {
    let result = async {
        let failed = core.state.store.lock().gateway_failed(base_url)?;
        let mut resumed = Vec::new();
        for candidate in failed {
            let id = candidate.id.as_str();
            let guard = core.state.agent.lock_delivery(id).await?;
            // The counts as this resume decides, read with the thread under
            // the store's lock, where a Stop raises them: a Stop after them
            // leaves the thread as the Stop left it.
            let (thread, epochs) = {
                let store = core.state.store.lock();
                (store.thread(id)?, core.state.agent.epochs(id))
            };
            // The outage paused the queue; a Stop or Stop All the user chose
            // since is the user's, and recovery leaves it for Resume.
            if thread.status != Status::Failed
                || thread.placement == Placement::Retired
                || thread.stopped_by_user
                || thread.stopped_by_all
                || !matches!(thread.failed_on.as_ref(), Some(FailedOn::Gateway { base_url: failed_url, .. }) if failed_url == base_url)
            {
                continue;
            }
            let outcome = if core.state.store.lock().gateway_resume_needed(id)? {
                crate::queue::submit(
                    core,
                    id,
                    String::new(),
                    Vec::new(),
                    Vec::new(),
                    Delivery::Queue,
                    RequestOrigin::Resume {
                        request: Uuid::new_v4().to_string(),
                    },
                    epochs,
                )
                .map(|_| ())
            } else {
                {
                    let mut store = core.state.store.lock();
                    if let Some(checked) = store.check_outage_recovery(id)? {
                        core.state.agent.release_queue(&mut store, checked, epochs)?;
                    }
                }
                crate::queue::advance(core, id, None, Delivery::Queue, epochs);
                Ok(())
            };
            drop(guard);
            match outcome {
                Ok(()) => resumed.push(thread),
                Err(error) => {
                    warn!(%error, thread = id, "resuming a thread after a gateway outage")
                }
            }
        }
        let now = Local::now();
        let digests = core.state.store.lock().gateway_digest(&resumed, |listing| {
            format!(
                "Model gateway {base_url} answered at {}; River Pilot resumed {} watched thread{} ({listing}).",
                now.format("%H:%M"),
                resumed.len(),
                if resumed.len() == 1 { "" } else { "s" }
            )
        })?;
        crate::delegation::deliver_watches(core, digests);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        crate::errors::internal(
            core,
            None,
            "Resuming threads after the model gateway outage failed",
            &error,
        );
    }
}

pub(crate) fn resume_prompt(since: &str, now: &str) -> Result<String> {
    let since = DateTime::parse_from_rfc3339(since)
        .context("Parsing the outage start")?
        .with_timezone(&Local);
    let now = DateTime::parse_from_rfc3339(now)
        .context("Parsing the recovery time")?
        .with_timezone(&Local);
    Ok(format!(
        "Model gateway was unreachable {}–{}; resuming. Check state before repeating actions.",
        since.format("%H:%M"),
        now.format("%H:%M")
    ))
}

impl Store {
    /// Threads sitting failed on the model endpoint at `base_url`.
    pub fn gateway_failed(&self, base_url: &str) -> Result<Vec<Thread>> {
        rows(
            &self.conn,
            "SELECT body FROM threads WHERE json_extract(body,'$.status')='failed' AND json_extract(body,'$.failedOn.kind')='gateway' AND json_extract(body,'$.failedOn.baseUrl')=?1 AND json_extract(body,'$.placement')!='retired' ORDER BY rowid",
            [base_url],
        )?
        .into_iter()
        .map(|value| serde_json::from_value(value).context("Thread failed on a gateway"))
        .collect()
    }

    /// Whether the gateway probe queues a resume request for `id`, or a
    /// request already queued (a persistent thread's tick, a message sent
    /// while it was failed) starts its next turn instead.
    pub fn gateway_resume_needed(&self, id: &str) -> Result<bool> {
        Ok(self.queued(Some(id))?.is_empty())
    }

    /// The endpoints any thread is left failed on.
    pub fn gateway_endpoints(&self) -> Result<Vec<String>> {
        Ok(rows(
            &self.conn,
            "SELECT DISTINCT json_quote(json_extract(body,'$.failedOn.baseUrl')) FROM threads WHERE json_extract(body,'$.status')='failed' AND json_extract(body,'$.failedOn.kind')='gateway' AND json_extract(body,'$.placement')!='retired'",
            [],
        )?
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect())
    }

    /// One watch digest per subscriber covering every thread in `threads`
    /// it watches; `text` gets the listing of those threads.
    pub fn gateway_digest(
        &mut self,
        threads: &[Thread],
        text: impl Fn(&str) -> String,
    ) -> Result<Vec<(String, PeerEvent)>> {
        let mut per_subscriber: Vec<(String, Vec<&Thread>)> = Vec::new();
        for thread in threads {
            if self.deleted(&thread.id)? {
                continue;
            }
            for subscriber in self.watchers(&thread.id)? {
                match per_subscriber
                    .iter_mut()
                    .find(|(known, _)| *known == subscriber)
                {
                    Some((_, watched)) => watched.push(thread),
                    None => per_subscriber.push((subscriber, vec![thread])),
                }
            }
        }
        if per_subscriber.is_empty() {
            return Ok(Vec::new());
        }
        let at = self.now()?;
        let tx = self.conn.transaction()?;
        let mut digests = Vec::with_capacity(per_subscriber.len());
        for (subscriber, watched) in per_subscriber {
            let listing = watched
                .iter()
                .map(|thread| format!("\"{}\" ({})", thread.title, thread.id))
                .collect::<Vec<_>>()
                .join(", ");
            let from = watched[0].id.clone();
            let event = PeerEvent {
                id: Uuid::new_v4().to_string(),
                from: from.clone(),
                request_id: None,
                kind: PeerKind::Watch,
                text: text(&listing),
                at: at.clone(),
                part: None,
                parts: None,
                delegate: watched[0].delegate,
                pr_status: None,
            };
            tx.execute("DELETE FROM peer_inbox WHERE recipient=?1 AND consumed=0 AND json_extract(body,'$.from')=?2 AND json_extract(body,'$.kind')='watch'", params![subscriber, from])?;
            tx.execute(
                "UPDATE threads SET body=json_remove(body,'$.sleep') WHERE id=?1 AND json_extract(body,'$.sleep.pending')=1",
                [&subscriber],
            )?;
            insert_peer(&tx, &self.host, &subscriber, &event)?;
            digests.push((subscriber, event));
        }
        tx.commit()?;
        Ok(digests)
    }
}
