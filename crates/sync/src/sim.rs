//! A seeded simulation of a client cache on a slow, lossy link to a fake
//! host that serves the contract from memory. The host keeps a change
//! log, newest change per row, and answers `directory`, `sync`, `turns`
//! and `body` as `crates/core/src/sync.rs` and `item_pages.rs` do.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    cache::Cache,
    client::{Client, Policy},
    wire::{Call, Host},
};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap_or(0)
    }

    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
}

#[derive(Clone)]
struct Logged {
    seq: i64,
    thread: String,
    row: Option<String>,
}

pub struct Thread {
    pub position: i64,
    pub title: String,
    pub retired: bool,
    pub needs: bool,
    pub turns: BTreeMap<i64, String>,
    next_seq: i64,
    last_bytes: usize,
}

pub struct FakeHost {
    pub generation: String,
    pub head: i64,
    changes: BTreeMap<i64, (String, String)>,
    rows: HashMap<(String, String), Logged>,
    pub threads: BTreeMap<String, Thread>,
    /// Serves `turns` as a host from before `limitRows` did.
    pub ignores_rows: bool,
    /// How many `turns` calls to refuse, as a host that disconnects.
    pub refuse_turns: usize,
    /// Bytes added to every directory row's title.
    pub pad: usize,
    /// How many times each item was rewritten.
    editions: HashMap<String, u64>,
    /// Serves `body` as a host from before `hash` did.
    pub omits_hash: bool,
    rng: Rng,
}

const MAX_BYTES: usize = 60 * 1024;
const HOST_ID: &str = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e";

fn limit(args: &Value) -> usize {
    args["limitBytes"]
        .as_u64()
        .map_or(16 * 1024, |limit| limit as usize)
        .clamp(1024, MAX_BYTES)
}

fn entry(seq: i64, tbl: &str, key: &str, row: Option<&str>) -> String {
    format!(
        r#"{{"seq":{seq},"tbl":{},"key":{},"row":{}}}"#,
        json!(tbl),
        json!(key),
        row.unwrap_or("null")
    )
}

/// An item's `part` in its `edition`: up to 200 KB of mixed one- and
/// multi-byte characters, fixed by its id and edition.
fn output(item: &str, part: &str, edition: u64) -> String {
    let seed = item
        .bytes()
        .chain(part.bytes())
        .fold(edition, |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u64::from(byte))
        });
    let mut rng = Rng::new(seed);
    let bytes = rng.below(200_000);
    let mut text = String::with_capacity(bytes + 4);
    while text.len() < bytes {
        text.push(['a', 'b', ' ', 'é', '∑', '\n'][rng.below(6)]);
    }
    text
}

fn id(n: u64) -> String {
    format!(
        "{:08x}-0000-4000-8000-{:012x}",
        n >> 16,
        n & 0xffff_ffff_ffff
    )
}

impl FakeHost {
    pub fn new(seed: u64, threads: usize, turns: usize) -> FakeHost {
        let mut host = FakeHost {
            generation: format!("{seed:016x}"),
            head: 0,
            changes: BTreeMap::new(),
            rows: HashMap::new(),
            threads: BTreeMap::new(),
            ignores_rows: false,
            refuse_turns: 0,
            pad: 0,
            editions: HashMap::new(),
            omits_hash: false,
            rng: Rng::new(seed),
        };
        for _ in 0..threads {
            let thread = host.create();
            for _ in 0..turns {
                host.append(&thread);
            }
        }
        host
    }

    fn log(&mut self, tbl: &str, key: String, thread: &str, row: Option<String>) {
        self.head += 1;
        let at = (tbl.to_owned(), key);
        if let Some(old) = self.rows.get(&at) {
            self.changes.remove(&old.seq);
        }
        self.changes.insert(self.head, at.clone());
        let logged = Logged {
            seq: self.head,
            thread: thread.to_owned(),
            row,
        };
        self.rows.insert(at, logged);
    }

    fn list(&mut self, id: &str) {
        let thread = &self.threads[id];
        let row = json!({"id": id, "body": {
            "id": id, "host": HOST_ID,
            "title": format!("{}{}", thread.title, " ".repeat(self.pad)),
            "placement": if thread.retired { "retired" } else { "active" },
            "position": thread.position, "warp": null, "parent": null,
            "status": if thread.needs { "waiting" } else { "idle" }, "compacting": false,
            "last": {"seq": thread.next_seq - 1, "kind": "assistant", "at": "2026-11-14T20:01:00.000Z",
                "text": "s".repeat(thread.last_bytes)},
        }});
        self.log("directory", id.to_owned(), id, Some(row.to_string()));
    }

    /// A row's `body` bytes drawn from a real store's: median 1,429,
    /// p90 2,036, p99 2,965, max 4,880.
    fn body_bytes(&mut self) -> usize {
        const QUANTILES: [(f64, f64); 5] = [
            (0.0, 300.0),
            (0.5, 1429.0),
            (0.9, 2036.0),
            (0.99, 2965.0),
            (1.0, 4880.0),
        ];
        let u = (self.rng.next() >> 11) as f64 / (1u64 << 53) as f64;
        let i = QUANTILES
            .iter()
            .position(|(q, _)| *q >= u)
            .unwrap_or(4)
            .max(1);
        let ((q0, b0), (q1, b1)) = (QUANTILES[i - 1], QUANTILES[i]);
        (b0 + (u - q0) / (q1 - q0) * (b1 - b0)) as usize
    }

    /// A row of a prompt, runs of work with prose between them, and a
    /// reply, every string at most 1 KiB, to a `body` of the drawn size.
    fn turn_row(&mut self, thread: &str, seq: i64) -> (i64, String) {
        let target = self.body_bytes();
        let at = "2026-11-14T20:00:00.000Z";
        let asked = "a".repeat(20 + self.rng.below(300));
        let mut entries = vec![
            json!({"kind": "user", "id": format!("{thread}-{seq}-u"), "seq": seq,
            "at": at, "state": "complete", "message": {"type": "text"}, "text": asked}),
        ];
        let mut next = seq + 1;
        let size = |entries: &Vec<Value>| json!({"entries": entries}).to_string().len();
        loop {
            let events = 1 + self.rng.below(12) as i64;
            entries.push(
                json!({"kind": "work", "id": format!("{thread}-{next}-w"), "seq": next,
                "through": next + events - 1, "events": events, "startAt": at, "endAt": at,
                "unfinished": 0, "lastTool": "bash"}),
            );
            next += events;
            let room = target.saturating_sub(size(&entries) + 140);
            let said = "s".repeat(room.clamp(20, 1024));
            let reply = room <= 1024;
            entries.push(
                json!({"kind": "assistant", "id": format!("{thread}-{next}-a"), "seq": next,
                "at": at, "state": "complete", "reply": reply, "text": said}),
            );
            next += 1;
            if reply {
                break;
            }
        }
        let items = next - seq;
        let row = json!({"thread_id": thread, "seq": seq, "through": next - 1, "items": items,
            "shown": entries.len() / 2 + 1, "body": {"entries": entries}});
        (items, row.to_string())
    }

    pub fn create(&mut self) -> String {
        let id = id(self.rng.next());
        let position = self
            .threads
            .values()
            .map(|thread| thread.position)
            .min()
            .unwrap_or(0)
            - 1;
        let thread = Thread {
            position,
            title: format!("Thread {}", self.threads.len()),
            last_bytes: 40 + self.rng.below(121),
            retired: false,
            needs: false,
            turns: BTreeMap::new(),
            next_seq: 1,
        };
        self.threads.insert(id.clone(), thread);
        self.list(&id);
        id
    }

    pub fn append(&mut self, id: &str) {
        let seq = self.threads[id].next_seq;
        let (items, row) = self.turn_row(id, seq);
        let thread = self.threads.get_mut(id).expect("a known thread");
        thread.next_seq += items;
        thread.turns.insert(seq, row.clone());
        self.log("turns", json!([id, seq]).to_string(), id, Some(row));
        self.list(id);
    }

    /// A refold of the newest row: rewritten, or deleted when `delete`.
    pub fn refold(&mut self, id: &str, delete: bool) {
        let Some(&seq) = self.threads[id].turns.keys().next_back() else {
            return;
        };
        let row = (!delete).then(|| self.turn_row(id, seq).1);
        let thread = self.threads.get_mut(id).expect("a known thread");
        match &row {
            Some(row) => thread.turns.insert(seq, row.clone()),
            None => thread.turns.remove(&seq),
        };
        self.log("turns", json!([id, seq]).to_string(), id, row);
    }

    /// Rewrites the tool output of the item that opens the thread's newest
    /// turns row. As on the real host, whose rows leave tool output out,
    /// the row does not change, so nothing is logged.
    pub fn rewrite(&mut self, id: &str) {
        if let Some(&seq) = self.threads[id].turns.keys().next_back() {
            *self.editions.entry(format!("{id}-{seq}")).or_default() += 1;
        }
    }

    pub fn rename(&mut self, id: &str) {
        let thread = self.threads.get_mut(id).expect("a known thread");
        thread.title.push('!');
        self.list(id);
    }

    /// Moves a thread to the top of the list.
    pub fn raise(&mut self, id: &str) {
        let top = self
            .threads
            .values()
            .map(|thread| thread.position)
            .min()
            .unwrap_or(0);
        self.threads.get_mut(id).expect("a known thread").position = top - 1;
        self.list(id);
    }

    pub fn set_needs(&mut self, id: &str, needs: bool) {
        self.threads.get_mut(id).expect("a known thread").needs = needs;
        self.list(id);
    }

    pub fn retire(&mut self, id: &str) {
        self.threads.get_mut(id).expect("a known thread").retired = true;
        self.list(id);
    }

    /// A store restored from a snapshot: a new generation, its log from 1.
    /// A snapshot older than the newest thread does not have it.
    pub fn restore(&mut self, older: bool) {
        if older && let Some(newest) = self.listed().first().cloned() {
            self.threads.remove(&newest);
        }
        self.generation = format!("{:016x}", self.rng.next());
        self.head = 0;
        self.changes.clear();
        self.rows.clear();
        let ids: Vec<String> = self.threads.keys().cloned().collect();
        for id in ids {
            self.list(&id);
            let turns: Vec<(i64, String)> = self.threads[&id]
                .turns
                .iter()
                .map(|(seq, row)| (*seq, row.clone()))
                .collect();
            for (seq, row) in turns {
                self.log("turns", json!([id, seq]).to_string(), &id, Some(row));
            }
        }
    }

    /// One random change, weighted toward the threads at the top.
    pub fn churn(&mut self, rng: &mut Rng) {
        let live: Vec<String> = self.listed();
        if live.is_empty() {
            self.create();
            return;
        }
        let thread = live[rng.below(live.len().min(12))].clone();
        match rng.below(100) {
            0..40 => self.append(&thread),
            40..60 => self.refold(&thread, false),
            60..63 => self.refold(&thread, true),
            63..85 => self.rename(&thread),
            85..92 => self.set_needs(&thread, rng.chance(0.5)),
            92..96 => self.retire(&thread),
            _ => {
                self.create();
            }
        }
    }

    /// Non-retired threads in sidebar order.
    pub fn listed(&self) -> Vec<String> {
        let mut listed: Vec<(i64, &String)> = self
            .threads
            .iter()
            .filter(|(_, thread)| !thread.retired)
            .map(|(id, thread)| (thread.position, id))
            .collect();
        listed.sort();
        listed.into_iter().map(|(_, id)| id.clone()).collect()
    }

    pub fn output(&self, item: &str, part: &str) -> String {
        output(item, part, self.editions.get(item).copied().unwrap_or(0))
    }

    fn body(&self, args: &Value) -> Result<String> {
        let item = args["itemId"].as_str().context("an itemId")?;
        let part = args["part"].as_str().context("a part")?;
        let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0))?;
        let whole = self.output(item, part);
        ensure!(
            whole.is_char_boundary(offset),
            "Offset {offset} is not the start of a character in the {} bytes of item {item}",
            whole.len()
        );
        let mut end = whole.len().min(offset + limit(args));
        while !whole.is_char_boundary(end) {
            end -= 1;
        }
        let mut reply = json!({"threadId": args["threadId"], "itemId": item, "bytes": whole.len(),
            "offset": offset, "text": whole[offset..end], "next": (end < whole.len()).then_some(end)});
        if !self.omits_hash {
            reply["hash"] = json!(hex::encode(Sha256::digest(whole.as_bytes())));
        }
        Ok(reply.to_string())
    }

    pub fn directory_row(&self, id: &str) -> Option<&str> {
        self.rows
            .get(&("directory".to_owned(), id.to_owned()))?
            .row
            .as_deref()
    }

    fn directory(&self, args: &Value) -> Result<String> {
        #[derive(Deserialize)]
        struct Args {
            after: Option<(i64, String)>,
        }
        let Args { after } = serde_json::from_value(args.clone())?;
        let limit = limit(args);
        let mut entries = Vec::new();
        let (mut held, mut next, mut last) = (0, None, None);
        for id in self.listed() {
            let position = self.threads[&id].position;
            if after
                .as_ref()
                .is_some_and(|after| (position, &id) <= (after.0, &after.1))
            {
                continue;
            }
            if held >= limit {
                next = last;
                break;
            }
            let entry = entry(self.head, "directory", &id, self.directory_row(&id));
            held += entry.len();
            entries.push(entry);
            last = Some((position, id));
        }
        Ok(format!(
            r#"{{"entries":[{}],"through":{},"generation":{},"next":{}}}"#,
            entries.join(","),
            self.head,
            json!(self.generation),
            json!(next)
        ))
    }

    fn sync(&self, args: &Value) -> Result<String> {
        #[derive(Deserialize)]
        struct Args {
            generation: String,
            after: i64,
            want: Vec<String>,
        }
        let Args {
            generation,
            after,
            want,
        } = serde_json::from_value(args.clone())?;
        if generation != self.generation || after > self.head {
            return Ok(r#"{"rebase":true}"#.to_owned());
        }
        let limit = limit(args);
        let (mut entries, mut held, mut through, mut more) = (Vec::new(), 0, self.head, false);
        for (seq, at) in self.changes.range(after + 1..) {
            let logged = &self.rows[at];
            if at.0 == "turns" && !want.contains(&logged.thread) {
                continue;
            }
            if held >= limit {
                more = true;
                break;
            }
            let entry = entry(*seq, &at.0, &at.1, logged.row.as_deref());
            held += entry.len();
            entries.push(entry);
            through = *seq;
        }
        if !more {
            through = self.head;
        }
        Ok(format!(
            r#"{{"entries":[{}],"through":{through},"generation":{},"more":{more}}}"#,
            entries.join(","),
            json!(self.generation)
        ))
    }

    fn newest(&self, ids: &[Value], args: &Value) -> Result<String> {
        let rows = match args["limitRows"].as_u64() {
            Some(rows) if !self.ignores_rows => rows as usize,
            _ => usize::MAX,
        };
        let limit = limit(args);
        let (mut entries, mut held, mut rest) = (Vec::new(), 0, Vec::new());
        for id in ids {
            let id = id.as_str().context("a thread id")?;
            if held >= limit {
                rest.push(id);
                continue;
            }
            let Some(thread) = self.threads.get(id).filter(|thread| !thread.retired) else {
                continue;
            };
            for (seq, row) in thread.turns.iter().rev().take(rows) {
                if held >= limit {
                    break;
                }
                let entry = entry(self.head, "turns", &json!([id, seq]).to_string(), Some(row));
                held += entry.len();
                entries.push(entry);
            }
        }
        Ok(format!(
            r#"{{"entries":[{}],"asOf":{},"generation":{},"before":null,"rest":{}}}"#,
            entries.join(","),
            self.head,
            json!(self.generation),
            json!(rest)
        ))
    }

    fn turns(&self, args: &Value) -> Result<String> {
        if let Some(ids) = args["threadIds"].as_array() {
            return self.newest(ids, args);
        }
        let thread = args["threadId"].as_str().context("a threadId")?;
        let before = args["before"].as_i64().unwrap_or(i64::MAX);
        let turns = &self.threads.get(thread).context("no such thread")?.turns;
        let limit = limit(args);
        let (mut entries, mut held, mut last, mut next) = (Vec::new(), 0, None, None);
        let rows = match args["limitRows"].as_u64() {
            Some(rows) if !self.ignores_rows => rows as usize,
            _ => usize::MAX,
        };
        for (seq, row) in turns.range(..before).rev() {
            if held >= limit || entries.len() >= rows {
                next = last;
                break;
            }
            let entry = entry(
                self.head,
                "turns",
                &json!([thread, seq]).to_string(),
                Some(row),
            );
            held += entry.len();
            entries.push(entry);
            last = Some(*seq);
        }
        Ok(format!(
            r#"{{"entries":[{}],"asOf":{},"generation":{},"before":{},"rest":[]}}"#,
            entries.join(","),
            self.head,
            json!(self.generation),
            json!(next)
        ))
    }
}

impl Host for FakeHost {
    fn call(&mut self, name: &str, args: &Value) -> Result<String> {
        match name {
            "directory" => self.directory(args),
            "sync" => self.sync(args),
            "turns" if self.refuse_turns > 0 => {
                self.refuse_turns -= 1;
                bail!("the host disconnected")
            }
            "turns" => self.turns(args),
            "body" => self.body(args),
            _ => bail!("no call {name}"),
        }
    }
}

/// A link with a round trip, a rate, and a chance that a reply is cut
/// off partway, after which the client reconnects.
pub struct Link {
    pub rtt_ms: f64,
    pub bytes_per_ms: f64,
    pub drop: f64,
    pub rng: Rng,
    pub clock_ms: f64,
    pub calls: usize,
    pub bytes: usize,
    pub largest_reply: usize,
}

impl Link {
    /// 100 kbit/s with a 2 s round trip.
    pub fn slow(seed: u64, drop: f64) -> Link {
        Link {
            rtt_ms: 2000.0,
            bytes_per_ms: 100_000.0 / 8.0 / 1000.0,
            drop,
            rng: Rng::new(seed),
            clock_ms: 0.0,
            calls: 0,
            bytes: 0,
            largest_reply: 0,
        }
    }

    pub fn carry(&mut self, host: &mut impl Host, call: &Call) -> Result<Delivery> {
        let args = serde_json::to_value(call)?;
        self.calls += 1;
        let (id, relay_host) = (self.calls, HOST_ID);
        let request = json!({"type": "call", "host": relay_host, "id": id, "call": call.name(),
            "args": args})
        .to_string();
        let reply = match host.call(call.name(), &args) {
            Ok(reply) => reply,
            Err(error) => {
                let refusal = json!({"type": "error", "host": relay_host, "id": id,
                    "error": format!("{error:#}")});
                self.bytes += request.len() + refusal.to_string().len();
                self.clock_ms += self.rtt_ms;
                return Ok(Delivery::Refused);
            }
        };
        let framed = format!(
            r#"{{"type":"result","host":{},"id":{id},"result":{reply}}}"#,
            json!(relay_host)
        );
        let arrived = if self.rng.chance(self.drop) {
            self.rng.below(framed.len())
        } else {
            framed.len()
        };
        self.bytes += request.len() + arrived;
        self.clock_ms += self.rtt_ms + (request.len() + arrived) as f64 / self.bytes_per_ms;
        if arrived < framed.len() {
            let start = framed.len() - reply.len() - 1;
            let mut cut = arrived.saturating_sub(start).min(reply.len() - 1);
            while !reply.is_char_boundary(cut) {
                cut -= 1;
            }
            return Ok(Delivery::Cut(reply[..cut].to_owned()));
        }
        self.largest_reply = self.largest_reply.max(framed.len());
        Ok(Delivery::Reply(reply))
    }
}

/// What came back over the link.
pub enum Delivery {
    Reply(String),
    /// The start of a reply cut off partway; the client reconnects.
    Cut(String),
    /// The host answered with an error.
    Refused,
}

impl Delivery {
    pub fn reply(self) -> Result<String> {
        match self {
            Delivery::Reply(reply) => Ok(reply),
            Delivery::Cut(_) => bail!("the reply was cut off"),
            Delivery::Refused => bail!("the host refused the call"),
        }
    }
}

pub fn policy() -> Policy {
    Policy {
        wanted: 30,
        first_page: 6912,
        page: 16 * 1024,
    }
}

pub fn client(dir: &tempfile::TempDir, budget: i64, window: i64) -> Result<Client> {
    let cache = Cache::open(&dir.path().join("cache.sqlite"), "vm-ada", budget, window)?;
    Ok(Client::new(cache, policy()))
}

/// What the checks have seen: the newest seq of every row, and the most
/// bytes the cache held.
#[derive(Default)]
pub struct Seen {
    seqs: HashMap<(String, String), i64>,
    pub most_held: i64,
    generation: Option<String>,
}

impl Seen {
    /// Every row fits the budget, and no row is older than one seen before.
    pub fn check(&mut self, client: &Client) -> Result<()> {
        let held = client.cache.held()?;
        ensure!(
            held <= client.cache.budget(),
            "the cache holds {held} bytes over its budget of {}",
            client.cache.budget()
        );
        self.most_held = self.most_held.max(held);
        let generation = client.cache.meta()?.generation;
        if generation != self.generation {
            self.seqs.clear();
            self.generation = generation;
        }
        for tbl in ["directory", "turns"] {
            for (key, seq, _) in client.cache.rows(tbl)? {
                let seen = self
                    .seqs
                    .entry((tbl.to_owned(), key.clone()))
                    .or_insert(seq);
                ensure!(
                    *seen <= seq,
                    "the {tbl} row {key} moved back from seq {seen} to {seq}"
                );
                *seen = seq;
            }
        }
        Ok(())
    }
}

/// Runs the client until it wants nothing more, changing the host before
/// each call with probability `churn`. Returns the calls made.
pub fn settle(
    client: &mut Client,
    host: &mut FakeHost,
    link: &mut Link,
    seen: &mut Seen,
    churn: f64,
) -> Result<usize> {
    let mut churner = Rng::new(link.rng.next());
    for calls in 0..10_000 {
        if churner.chance(churn) {
            host.churn(&mut churner);
        }
        let Some(call) = client.next_call()? else {
            return Ok(calls);
        };
        match link.carry(host, &call)? {
            Delivery::Reply(reply) => client.reply(&call, &reply)?,
            Delivery::Cut(start) => {
                ensure!(
                    client.reply(&call, &start).is_err(),
                    "the client took a reply cut off after {} bytes",
                    start.len()
                );
                client.behind();
            }
            Delivery::Refused => client.refused(&call)?,
        }
        seen.check(client)?;
    }
    bail!("the client did not settle in 10,000 calls")
}

/// What the cache holds is what the host serves: every held directory
/// row, the whole directory unless it is paged, and each wanted thread's
/// turns from where they are held.
pub fn converged(client: &Client, host: &FakeHost) -> Result<()> {
    ensure!(
        client.cache.meta()?.cursor == Some(host.head),
        "the cursor {:?} is not the host's head {}",
        client.cache.meta()?.cursor,
        host.head
    );
    let directory = client.cache.rows("directory")?;
    for (key, _, body) in &directory {
        ensure!(
            host.directory_row(key) == Some(body.as_str()),
            "the directory row {key} is not the host's"
        );
    }
    if !client.cache.meta()?.paged {
        ensure!(
            directory.len() == host.listed().len(),
            "the cache lists {} threads, the host {}",
            directory.len(),
            host.listed().len()
        );
    }
    let turns = client.cache.rows("turns")?;
    let window = client.cache.meta()?.window;
    let mut held = 0;
    for thread in client.cache.wanted()? {
        let from = thread.held_from.context("a wanted thread with no turns")?;
        ensure!(
            from == 0 || thread.rows >= window,
            "thread {} holds {} turns of a window of {window}",
            thread.id,
            thread.rows
        );
        for (seq, row) in host.threads[&thread.id].turns.range(from..) {
            let key = json!([thread.id, seq]).to_string();
            ensure!(
                turns.iter().any(|(k, _, body)| *k == key && body == row),
                "the turns row {key} is not held as the host has it"
            );
            held += 1;
        }
    }
    ensure!(
        held == turns.len(),
        "the cache holds turns it does not cover"
    );
    ensure!(
        client.cache.rows("fetch")?.is_empty(),
        "a fetch is under way at rest"
    );
    for (key, total, body) in client.cache.rows("body")? {
        let (thread, row, item, part): (String, i64, String, String) = serde_json::from_str(&key)?;
        let held = json!([thread, row]).to_string();
        ensure!(
            turns.iter().any(|(k, _, _)| *k == held),
            "the body {key} outlived its turns row"
        );
        let whole = host.output(&item, &part);
        ensure!(
            whole.starts_with(&body) && total == i64::try_from(whole.len())?,
            "the body {key} is not the host's"
        );
        ensure!(
            body.len() == whole.len() || host.omits_hash,
            "the body {key} holds {} of {} bytes from a host that sends `hash`",
            body.len(),
            whole.len()
        );
    }
    Ok(())
}

/// What the host says the cache must hold for the threads the user
/// opened, most recent last: the newest `window` turns of each of the
/// last `wanted` that are still listed.
pub fn holds_opened(
    client: &Client,
    host: &FakeHost,
    opened: &[String],
    wanted: usize,
    window: usize,
) -> Result<()> {
    let turns: Vec<String> = client
        .cache
        .rows("turns")?
        .into_iter()
        .map(|(key, _, _)| key)
        .collect();
    let mut seen = Vec::new();
    for thread in opened.iter().rev() {
        if seen.contains(thread) {
            continue;
        }
        seen.push(thread.clone());
        if seen.len() > wanted {
            break;
        }
        let Some(listed) = host.threads.get(thread).filter(|listed| !listed.retired) else {
            continue;
        };
        for seq in listed.turns.keys().rev().take(window) {
            let key = json!([thread, seq]).to_string();
            ensure!(
                turns.contains(&key),
                "opened thread {thread} lacks its turns row {seq}"
            );
        }
    }
    Ok(())
}
