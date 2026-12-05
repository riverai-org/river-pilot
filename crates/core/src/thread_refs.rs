//! Which fields of the calls a window makes name a thread. A field that
//! holds a thread id is marked in its type's schema with [`mark`], and
//! [`paths`] and [`variant_paths`] list a schema's marked fields. The
//! desktop app's test writes them to `apps/desktop/src/threadRefs.json`
//! (`apps/desktop/src-tauri/src/thread_references.rs`), which the window's
//! registry of thread references must match (`apps/desktop/src/threadRefs.ts`):
//! the window sends nothing naming a thread its host has not confirmed.

use std::collections::{BTreeMap, BTreeSet};

use schemars::Schema;
use serde_json::{Map, Value};

/// The `format` of a string that is a thread id.
pub const FORMAT: &str = "thread-id";

/// Marks a field as naming a thread: a string, an optional one, or each
/// string of a list. Use as `#[schemars(transform = thread_refs::mark)]`.
pub fn mark(schema: &mut Schema) {
    let list = schema.get("type").and_then(Value::as_str) == Some("array");
    let target = if list {
        schema.get_mut("items").and_then(Value::as_object_mut)
    } else {
        schema.as_object_mut()
    };
    if let Some(target) = target {
        target.insert("format".to_owned(), FORMAT.into());
    }
}

/// The marked fields of `schema`, a struct's: dotted paths, with `[]` for
/// each string of a list.
pub fn paths(schema: &Schema) -> BTreeSet<String> {
    let defs = definitions(schema);
    let mut found = BTreeSet::new();
    walk(schema.as_value(), &defs, "", &mut found, &mut Vec::new());
    found
}

/// The marked fields of each variant of `schema`, an enum tagged by `tag`
/// (`#[serde(tag = ...)]`), by the tag's value; variants naming no thread
/// are left out.
pub fn variant_paths(schema: &Schema, tag: &str) -> BTreeMap<String, BTreeSet<String>> {
    let defs = definitions(schema);
    let mut variants = BTreeMap::new();
    for variant in schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = tag_value(variant, tag) else {
            continue;
        };
        let mut found = BTreeSet::new();
        walk(variant, &defs, "", &mut found, &mut Vec::new());
        if !found.is_empty() {
            variants.insert(name, found);
        }
    }
    variants
}

/// Every field of `schema` called one of `names` that is not marked, as a
/// path: a field named for a thread that does not say it holds one.
pub fn unmarked(schema: &Schema, names: &[&str]) -> BTreeSet<String> {
    let defs = definitions(schema);
    let mut found = BTreeSet::new();
    unmarked_in(
        schema.as_value(),
        &defs,
        "",
        names,
        &mut found,
        &mut Vec::new(),
    );
    found
}

fn definitions(schema: &Schema) -> Map<String, Value> {
    schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn tag_value(variant: &Value, tag: &str) -> Option<String> {
    let property = &variant["properties"][tag];
    property["const"]
        .as_str()
        .or_else(|| property["enum"][0].as_str())
        .map(str::to_owned)
}

fn join(path: &str, field: &str) -> String {
    if path.is_empty() {
        field.to_owned()
    } else {
        format!("{path}.{field}")
    }
}

/// The definition `value` refers to, once per path through `refs`, so a
/// recursive type ends.
fn referred<'a>(
    value: &Value,
    defs: &'a Map<String, Value>,
    refs: &[String],
) -> Option<(String, &'a Value)> {
    let name = value["$ref"].as_str()?.strip_prefix("#/$defs/")?;
    if refs.iter().any(|seen| seen == name) {
        return None;
    }
    defs.get(name)
        .map(|definition| (name.to_owned(), definition))
}

const ALTERNATIVES: [&str; 3] = ["anyOf", "oneOf", "allOf"];

fn walk(
    value: &Value,
    defs: &Map<String, Value>,
    path: &str,
    found: &mut BTreeSet<String>,
    refs: &mut Vec<String>,
) {
    if value["format"].as_str() == Some(FORMAT) {
        found.insert(path.to_owned());
    }
    if let Some((name, definition)) = referred(value, defs, refs) {
        refs.push(name);
        walk(definition, defs, path, found, refs);
        refs.pop();
    }
    for key in ALTERNATIVES {
        for alternative in value[key].as_array().into_iter().flatten() {
            walk(alternative, defs, path, found, refs);
        }
    }
    for (field, schema) in value["properties"].as_object().into_iter().flatten() {
        walk(schema, defs, &join(path, field), found, refs);
    }
    if value.get("items").is_some() {
        walk(&value["items"], defs, &format!("{path}[]"), found, refs);
    }
}

fn unmarked_in(
    value: &Value,
    defs: &Map<String, Value>,
    path: &str,
    names: &[&str],
    found: &mut BTreeSet<String>,
    refs: &mut Vec<String>,
) {
    if let Some((name, definition)) = referred(value, defs, refs) {
        refs.push(name);
        unmarked_in(definition, defs, path, names, found, refs);
        refs.pop();
    }
    for key in ALTERNATIVES {
        for alternative in value[key].as_array().into_iter().flatten() {
            unmarked_in(alternative, defs, path, names, found, refs);
        }
    }
    for (field, schema) in value["properties"].as_object().into_iter().flatten() {
        let inner = join(path, field);
        if names.contains(&field.as_str()) {
            let mut marked = BTreeSet::new();
            walk(schema, defs, "", &mut marked, &mut refs.clone());
            if marked.is_empty() {
                found.insert(inner.clone());
            }
        }
        unmarked_in(schema, defs, &inner, names, found, refs);
    }
    if value.get("items").is_some() {
        unmarked_in(
            &value["items"],
            defs,
            &format!("{path}[]"),
            names,
            found,
            refs,
        );
    }
}

#[cfg(test)]
mod tests {
    use schemars::JsonSchema;
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct Inner {
        #[schemars(transform = mark)]
        thread: String,
        note: String,
    }

    #[derive(Deserialize, JsonSchema)]
    #[serde(
        tag = "action",
        rename_all = "snake_case",
        rename_all_fields = "camelCase"
    )]
    #[allow(dead_code)]
    enum Call {
        One {
            #[schemars(transform = mark)]
            id: String,
            #[schemars(transform = mark)]
            before: Option<String>,
        },
        Many {
            #[schemars(transform = mark)]
            threads: Vec<String>,
            inner: Option<Inner>,
            nested: Vec<Inner>,
        },
        Unmarked {
            thread_id: String,
            name: String,
        },
        Nothing,
    }

    #[test]
    fn lists_every_marked_field_by_variant_however_deep_or_optional() {
        let schema = schemars::schema_for!(Call);
        let paths = variant_paths(&schema, "action");
        let set = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
        assert_eq!(
            paths,
            BTreeMap::from([
                ("one".to_owned(), set(&["before", "id"])),
                (
                    "many".to_owned(),
                    set(&["inner.thread", "nested[].thread", "threads[]"])
                ),
            ])
        );
        assert_eq!(
            unmarked(&schema, &["threadId", "thread"]),
            set(&["threadId"])
        );
        assert_eq!(paths_of_inner(), set(&["thread"]));
    }

    fn paths_of_inner() -> BTreeSet<String> {
        paths(&schemars::schema_for!(Inner))
    }
}
