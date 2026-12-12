//! Receipts of commands. A client names an action with a command of its
//! own making and sends it again, unchanged, until it hears an answer.
//! The host that owns the action's thread keeps a receipt: the action runs
//! once, and a repeat is told so. A receipt says who sent the command and
//! holds nothing the action returned.

use std::future::Future;

use anyhow::{Result, anyhow, bail, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tracing::error;

use crate::{
    action::{Action, Actor},
    app::Core,
    queue::Delivery,
    session::Request,
    store::Store,
};

/// How long a receipt answers repeats.
const KEPT_FOR: &str = "-7 days";
/// How far a command's `at` may be from this host's clock, either way, and
/// still run: well inside `KEPT_FOR`, so a command young enough to run
/// still has its receipt.
const RUN_FOR: chrono::TimeDelta = chrono::TimeDelta::hours(24);
/// The longest command id and action name a receipt takes, in bytes.
const NAME: usize = 128;
/// The longest error a receipt keeps, in bytes.
const ERROR: usize = 4096;

/// What a repeat is told when its host restarted, or its caller went away,
/// while the command ran, and running the action twice may differ from
/// running it once.
pub const INTERRUPTED: &str = "was interrupted while it ran; whether it took effect is unknown";

/// The key of what a repeat of a finished command is answered.
pub const REPEATED: &str = "repeated";

/// What a client names an action with.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Command {
    /// An id the client made.
    pub id: String,
    /// When the user asked, in Unix milliseconds.
    pub at: i64,
}

impl Command {
    /// Refuses a command made too long ago, or too far ahead, for its
    /// receipt to outlive every repeat.
    pub(crate) fn fresh(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty() && self.id.len() <= NAME,
            "a command id is 1 to {NAME} bytes"
        );
        let age = chrono::Utc::now()
            .timestamp_millis()
            .saturating_sub(self.at);
        ensure!(
            age.unsigned_abs() <= RUN_FOR.num_milliseconds().unsigned_abs(),
            "command {} was made more than {} hours from this host's clock; make a new one",
            self.id,
            RUN_FOR.num_hours()
        );
        Ok(())
    }
}

/// The request a command names, as its receipt holds it.
pub(crate) struct Named {
    /// The action.
    name: String,
    /// The SHA-256 of the request, so an id answers for one request only.
    digest: String,
    /// The digests of the same `send` with each other delivery. A phone app
    /// that updates while a command waits in its outbox sends it again with
    /// the delivery the new build writes, and it is still the same request.
    other_deliveries: Vec<String>,
    /// `Request::replay_safe`: a command cut short may run again.
    replay_safe: bool,
}

impl Named {
    pub(crate) fn of(request: &Request) -> Result<Self> {
        let mut other_deliveries = Vec::new();
        if let Request::Act {
            action: Action::Send { delivery, .. },
        } = request
        {
            for other in [Delivery::Queue, Delivery::Steer, Delivery::Now] {
                if other == *delivery {
                    continue;
                }
                let mut request = request.clone();
                if let Request::Act {
                    action: Action::Send { delivery, .. },
                } = &mut request
                {
                    *delivery = other;
                }
                other_deliveries.push(digest(&request)?);
            }
        }
        Ok(Self {
            name: request.label(),
            digest: digest(request)?,
            other_deliveries,
            replay_safe: request.replay_safe(),
        })
    }
}

fn digest(request: &Request) -> Result<String> {
    let written = serde_json::to_vec(&sorted(serde_json::to_value(request)?))?;
    Ok(hex::encode(Sha256::digest(written)))
}

/// `value` with the keys of every object in order: a request holds maps
/// that are written in no fixed order, and equal requests must hash alike.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<(String, Value)> = fields
                .into_iter()
                .map(|(key, value)| (key, sorted(value)))
                .collect();
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(fields.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        value => value,
    }
}

/// Runs `request`, which `actor` named `command`, unless a receipt already
/// answers it.
pub(crate) async fn run(
    core: &Core,
    actor: &Actor,
    command: &str,
    named: Named,
    request: impl Future<Output = Result<Value>>,
) -> Result<Value> {
    let taken = take(&core.state.store.lock(), actor, command, &named)?;
    if let Some(answer) = taken {
        return answer;
    }
    let mut open = Open {
        core,
        command,
        settled: false,
    };
    let result = request.await;
    open.settle(&result)?;
    result
}

/// Marks every command a stopped daemon left running as interrupted.
pub(crate) fn interrupt_all(store: &Store) -> Result<()> {
    store.conn.execute(
        "UPDATE command_receipts SET state='interrupted' WHERE state='accepted'",
        [],
    )?;
    Ok(())
}

/// Records `command` as accepted and returns `None`, or returns the answer
/// its receipt holds for a repeat.
fn take(
    store: &Store,
    actor: &Actor,
    command: &str,
    named: &Named,
) -> Result<Option<Result<Value>>> {
    let Named {
        name,
        digest,
        other_deliveries,
        replay_safe,
    } = named;
    ensure!(name.len() <= NAME, "a command names a known action");
    store.conn.execute(
        "DELETE FROM command_receipts WHERE at < strftime('%Y-%m-%dT%H:%M:%fZ','now',?1)",
        [KEPT_FOR],
    )?;
    let taken = store.conn.execute(
        "INSERT INTO command_receipts(command,author,name,digest) VALUES(?1,?2,?3,?4)
            ON CONFLICT DO NOTHING",
        params![command, serde_json::to_string(actor)?, name, digest],
    )?;
    if taken == 1 {
        return Ok(None);
    }
    let (was, state, error): (String, String, Option<String>) = store.conn.query_row(
        "SELECT digest,state,error FROM command_receipts WHERE command=?1",
        [command],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if was != *digest && !other_deliveries.contains(&was) {
        bail!("command {command} already named another request");
    }
    Ok(Some(match state.as_str() {
        "done" => Ok(json!({REPEATED: true})),
        "failed" => Err(anyhow!(error.unwrap_or_default())),
        "interrupted" if *replay_safe => {
            store.conn.execute(
                "UPDATE command_receipts SET state='accepted' WHERE command=?1",
                [command],
            )?;
            return Ok(None);
        }
        "interrupted" => Err(anyhow!("command {command} {INTERRUPTED}")),
        _ => Err(anyhow!("command still in progress: {command}")),
    }))
}

/// A command that is running. Dropped unsettled, because its caller went
/// away, it leaves the receipt interrupted.
struct Open<'a> {
    core: &'a Core,
    command: &'a str,
    settled: bool,
}

impl Open<'_> {
    fn settle(&mut self, result: &Result<Value>) -> Result<()> {
        let (state, error) = match result {
            Ok(_) => ("done", None),
            Err(error) => {
                let mut text = format!("{error:#}");
                let mut end = text.len().min(ERROR);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                ("failed", Some(text))
            }
        };
        self.core.state.store.lock().conn.execute(
            "UPDATE command_receipts SET state=?2, error=?3 WHERE command=?1",
            params![self.command, state, error],
        )?;
        self.settled = true;
        Ok(())
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let interrupted = self.core.state.store.lock().conn.execute(
            "UPDATE command_receipts SET state='interrupted' WHERE command=?1 AND state='accepted'",
            [self.command],
        );
        if let Err(error) = interrupted {
            error!(
                command = self.command,
                "marking a command interrupted: {error:#}"
            );
        }
    }
}
