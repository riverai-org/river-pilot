//! Replies a window refetches on every change, sent as the difference from
//! the copy it already holds.
//!
//! A reply carries `token`, naming its content. A client that sends that
//! token back as `since` gets `{"delta": true, "token", "changes"}` with
//! only the sections that changed: a whole `value`, or for a list of keyed
//! rows the changed `rows` and, when the keys or their order changed, the
//! new `order`. An unknown token (a restarted daemon, an evicted base, a
//! client that sends none) gets the whole reply.

use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    sync::LazyLock,
};

use parking_lot::Mutex;
use serde_json::{Map, Value, json};

/// Bases kept for `since`; older tokens get a whole reply.
const KEPT: usize = 64;

/// One reply's sections as hashes, so a later reply can be diffed against it.
struct Base(HashMap<String, Section>);

enum Section {
    Value(u64),
    Rows {
        order: Vec<String>,
        rows: HashMap<String, u64>,
    },
}

#[derive(Default)]
struct Bases {
    by_token: HashMap<String, Base>,
    order: VecDeque<String>,
}

static BASES: LazyLock<Mutex<Bases>> = LazyLock::new(Mutex::default);

/// `reply` for a client holding the copy named `since`. `keyed` lists the
/// sections that are arrays of rows and the field that keys each row;
/// `always` lists small sections sent on every delta, changed or not.
pub fn reply(reply: Value, since: Option<&str>, keyed: &[(&str, &str)], always: &[&str]) -> Value {
    let Value::Object(mut sections) = reply else {
        return reply;
    };
    let (token, base) = summarize(&sections, keyed, always);
    let mut bases = BASES.lock();
    let changes = since
        .and_then(|since| bases.by_token.get(since))
        .map(|held| changes(&sections, held, &base, keyed, always));
    if !bases.by_token.contains_key(&token) {
        bases.by_token.insert(token.clone(), base);
        bases.order.push_back(token.clone());
        while bases.order.len() > KEPT {
            if let Some(evicted) = bases.order.pop_front() {
                bases.by_token.remove(&evicted);
            }
        }
    }
    drop(bases);
    match changes {
        Some(changes) => json!({"delta": true, "token": token, "changes": changes}),
        None => {
            sections.insert("token".into(), json!(token));
            Value::Object(sections)
        }
    }
}

fn summarize(
    sections: &Map<String, Value>,
    keyed: &[(&str, &str)],
    always: &[&str],
) -> (String, Base) {
    let mut base = HashMap::new();
    let mut whole = DefaultHasher::new();
    for (name, value) in sections {
        if always.contains(&name.as_str()) {
            continue;
        }
        let section = match keyed_rows(name, value, keyed) {
            Some((key, rows)) => {
                let mut order = Vec::with_capacity(rows.len());
                let mut hashes = HashMap::with_capacity(rows.len());
                for row in rows {
                    let id = row[key].to_string();
                    hashes.insert(id.clone(), hash(row));
                    order.push(id);
                }
                Section::Rows {
                    order,
                    rows: hashes,
                }
            }
            None => Section::Value(hash(value)),
        };
        name.hash(&mut whole);
        match &section {
            Section::Value(value) => value.hash(&mut whole),
            Section::Rows { order, rows } => {
                for id in order {
                    id.hash(&mut whole);
                    rows[id].hash(&mut whole);
                }
            }
        }
        base.insert(name.clone(), section);
    }
    (format!("{:016x}", whole.finish()), Base(base))
}

fn changes(
    sections: &Map<String, Value>,
    held: &Base,
    current: &Base,
    keyed: &[(&str, &str)],
    always: &[&str],
) -> Map<String, Value> {
    let mut changes = Map::new();
    for (name, value) in sections {
        if always.contains(&name.as_str()) {
            changes.insert(name.clone(), json!({ "value": value }));
            continue;
        }
        match (held.0.get(name), &current.0[name]) {
            (Some(Section::Value(before)), Section::Value(now)) if before == now => {}
            (
                Some(Section::Rows {
                    order: before_order,
                    rows: before_rows,
                }),
                Section::Rows { order, rows },
            ) => {
                let Some((key, list)) = keyed_rows(name, value, keyed) else {
                    continue;
                };
                let changed: Vec<&Value> = list
                    .iter()
                    .filter(|row| {
                        let id = row[key].to_string();
                        before_rows.get(&id) != Some(&rows[&id])
                    })
                    .collect();
                if changed.is_empty() && before_order == order {
                    continue;
                }
                let mut change = json!({ "key": key, "rows": changed });
                if before_order != order {
                    change["order"] = json!(list.iter().map(|row| &row[key]).collect::<Vec<_>>());
                }
                changes.insert(name.clone(), change);
            }
            _ => {
                changes.insert(name.clone(), json!({ "value": value }));
            }
        }
    }
    changes
}

/// The key field and rows of `value` when `name` is a keyed section and
/// every row carries the key; otherwise the section diffs as one value.
fn keyed_rows<'v, 'k>(
    name: &str,
    value: &'v Value,
    keyed: &[(&str, &'k str)],
) -> Option<(&'k str, &'v Vec<Value>)> {
    let key = keyed
        .iter()
        .find(|(section, _)| *section == name)
        .map(|(_, key)| *key)?;
    let rows = value.as_array()?;
    rows.iter()
        .all(|row| row.get(key).is_some_and(|id| !id.is_null()))
        .then_some((key, rows))
}

fn hash(value: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.to_string().hash(&mut hasher);
    hasher.finish()
}
