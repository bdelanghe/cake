//! cake-gh's GitHub wire types, generated. Two steps, both deterministic:
//!
//! 1. [`subset`]: from GitHub's OpenAPI description (github/rest-api-description, pinned by commit),
//!    the JSON Schema of what cake reads and sends: the reply schemas of the operations in
//!    [`OPERATIONS`] and their request bodies, with every schema they reference. OpenAPI's
//!    `nullable` becomes JSON Schema's `null`, `$ref`s point into `definitions`, and string formats
//!    are dropped (they stay `String`). Written to `crates/cake-gh/spec/github-subset.json`.
//! 2. [`generate`]: typify turns the subset into `crates/cake-gh/src/generated.rs`.
//!
//! `cargo run -p cake-gh-gen -- subset <api.github.com.json> <commit>` then `-- generate`. The test
//! regenerates from the committed subset and fails on any difference.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

/// (method, path template, name of the reply type, name of the request body type)
pub const OPERATIONS: &[(&str, &str, &str, &str)] = &[
    (
        "post",
        "/repos/{owner}/{repo}/pulls",
        "",
        "pulls-create-body",
    ),
    ("get", "/repos/{owner}/{repo}/pulls/{pull_number}", "", ""),
    (
        "patch",
        "/repos/{owner}/{repo}/pulls/{pull_number}",
        "",
        "pulls-update-body",
    ),
    ("get", "/repos/{owner}/{repo}/pulls", "", ""),
    (
        "post",
        "/repos/{owner}/{repo}/pulls/{pull_number}/requested_reviewers",
        "",
        "pulls-request-reviewers-body",
    ),
    (
        "delete",
        "/repos/{owner}/{repo}/pulls/{pull_number}/requested_reviewers",
        "",
        "pulls-remove-requested-reviewers-body",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/issues/{issue_number}/assignees",
        "",
        "issues-add-assignees-body",
    ),
    (
        "delete",
        "/repos/{owner}/{repo}/issues/{issue_number}/assignees",
        "",
        "issues-remove-assignees-body",
    ),
    (
        "put",
        "/repos/{owner}/{repo}/issues/{issue_number}/labels",
        "",
        "issues-set-labels-body",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/issues/{issue_number}/labels",
        "",
        "issues-add-labels-body",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/statuses/{sha}",
        "",
        "repos-create-commit-status-body",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/stacks",
        // not `pull-request-stack`: that is the description's name for a PR's `stack` field
        // (base, size, position), a different shape
        "stack",
        "stacks-create-body",
    ),
    ("get", "/repos/{owner}/{repo}/stacks", "", ""),
    (
        "post",
        "/repos/{owner}/{repo}/stacks/{stack_number}/add",
        "",
        "stacks-add-body",
    ),
    (
        "put",
        "/repos/{owner}/{repo}/pulls/{pull_number}/merge-async",
        "",
        "pulls-merge-async-body",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/commits/{ref}/check-runs",
        "check-runs-list",
        "",
    ),
    ("get", "/repos/{owner}/{repo}/branches/{branch}", "", ""),
    (
        "post",
        "/repos/{owner}/{repo}/issues/{issue_number}/comments",
        "",
        "issues-create-comment-body",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/rules/branches/{branch}",
        "",
        "",
    ),
];

/// Fields the description calls required strings but GitHub sends as `null`: (definition, path to
/// the property schema, the reply that shows it). Each becomes `[type, null]` and leaves `required`.
pub const DEVIATIONS: &[(&str, &[&str], &str)] = &[
    (
        "pull-request-simple",
        &["properties", "labels", "items", "properties", "description"],
        "a label made without a description is null (crates/cake-gh/tests/golden/github/cake/pulls-134-label.json)",
    ),
    (
        "pull-request-stack",
        &["properties", "base", "properties", "sha"],
        "a closed PR's stack base sha is null (crates/cake-gh/tests/golden/github/cake/pulls-3-stacked.json)",
    ),
    (
        "auto-merge",
        &["properties", "commit_message"],
        "measured 2026-10-29 on a private repo PR armed by an App: auto_merge.commit_message null",
    ),
    (
        "auto-merge",
        &["properties", "commit_title"],
        "measured 2026-10-29 on a private repo PR armed by an App: auto_merge.commit_title null",
    ),
];

/// The `required` list of the object holding the last key of `path` in definition `def`.
fn parent_required<'a>(
    defs: &'a mut Map<String, Value>,
    def: &str,
    path: &[&str],
) -> Option<&'a mut Vec<Value>> {
    let mut at = defs.get_mut(def)?;
    // path ends …, "properties", <name>: the object is two keys up
    for k in &path[..path.len() - 2] {
        at = at.get_mut(*k)?;
    }
    at.get_mut("required")?.as_array_mut()
}

/// OpenAPI 3.0 to JSON Schema for typify: `nullable`, `$ref` targets (a reference to a nullable
/// definition may be null), string formats, and no `title` (typify names types by title, and
/// GitHub gives a schema and its nullable twin the same one).
fn convert(v: &Value, nullable_defs: &[String]) -> Value {
    match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, x) in o {
                match k.as_str() {
                    // property names are data, not keywords: a property may be called `title`
                    "properties" => {
                        let props: Map<String, Value> = x
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(n, s)| (n.clone(), convert(s, nullable_defs)))
                            .collect();
                        out.insert(k.clone(), Value::Object(props));
                    }
                    "nullable" | "example" | "examples" | "x-github" | "discriminator"
                    | "title" => {}
                    "format" if o.get("type") == Some(&json!("string")) => {}
                    "$ref" => {
                        let name = x.as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
                        let r = json!({ "$ref": format!("#/definitions/{name}") });
                        if nullable_defs.iter().any(|n| n == name) {
                            return json!({ "anyOf": [r, { "type": "null" }] });
                        }
                        out.insert(k.clone(), r["$ref"].clone());
                    }
                    _ => {
                        out.insert(k.clone(), convert(x, nullable_defs));
                    }
                }
            }
            if o.get("nullable") == Some(&json!(true)) {
                return match out.get("type").cloned() {
                    Some(Value::String(t)) if !out.contains_key("$ref") => {
                        out.insert("type".into(), json!([t, "null"]));
                        Value::Object(out)
                    }
                    _ => json!({ "anyOf": [Value::Object(out), { "type": "null" }] }),
                };
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| convert(x, nullable_defs)).collect()),
        v => v.clone(),
    }
}

fn refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if let Some(r) = o.get("$ref").and_then(Value::as_str) {
                out.push(r.rsplit('/').next().unwrap_or("").to_string());
            }
            o.values().for_each(|x| refs(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
        _ => {}
    }
}

/// The subset (a JSON Schema document) of `spec` (the full api.github.com.json) at `commit`.
pub fn subset(spec: &Value, commit: &str) -> Result<Value> {
    let schemas = &spec["components"]["schemas"];
    // a definition that is nullable is defined non-null; a reference to it may be null
    let nullable: Vec<String> = schemas
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, s)| s["nullable"] == json!(true))
        .map(|(n, _)| n.clone())
        .collect();
    let definition = |s: &Value| {
        let mut s = s.clone();
        if let Some(o) = s.as_object_mut() {
            o.remove("nullable");
        }
        convert(&s, &nullable)
    };
    let mut defs = Map::new();
    let mut todo: Vec<String> = vec![];
    for (method, path, reply_name, body_name) in OPERATIONS {
        let op = &spec["paths"][path][method];
        if op.is_null() {
            bail!("{method} {path} is not in the description");
        }
        for (code, r) in op["responses"].as_object().into_iter().flatten() {
            if !code.starts_with('2') {
                continue;
            }
            let s = &r["content"]["application/json"]["schema"];
            if s.is_null() {
                continue;
            }
            refs(s, &mut todo);
            if !reply_name.is_empty() && s.get("$ref").is_none() {
                defs.insert(reply_name.to_string(), definition(s));
            }
        }
        if !body_name.is_empty() {
            let s = &op["requestBody"]["content"]["application/json"]["schema"];
            if s.is_null() {
                bail!("{method} {path} has no JSON request body");
            }
            refs(s, &mut todo);
            defs.insert(body_name.to_string(), definition(s));
        }
    }
    while let Some(name) = todo.pop() {
        if defs.contains_key(&name) {
            continue;
        }
        let s = schemas
            .get(&name)
            .with_context(|| format!("components.schemas.{name} is missing"))?;
        refs(s, &mut todo);
        defs.insert(name, definition(s));
    }
    // where GitHub's replies differ from its description, measured and recorded (each with the golden
    // that shows it): the reply wins
    for (def, path, why) in DEVIATIONS {
        let mut at = defs
            .get_mut(*def)
            .with_context(|| format!("deviation: no definition {def}"))?;
        for k in path.iter() {
            at = at
                .get_mut(*k)
                .with_context(|| format!("deviation: {def} has no {}", path.join(".")))?;
        }
        let t = at["type"].clone();
        at["type"] = json!([t, "null"]);
        at["$comment"] = json!(format!("nullable: {why}"));
        if let Some(req) = parent_required(&mut defs, def, path) {
            req.retain(|r| r != path.last().unwrap());
        }
    }
    // sorted keys: the same description gives the same file
    let defs: Map<String, Value> = {
        let mut v: Vec<_> = defs.into_iter().collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v.into_iter().collect()
    };
    Ok(json!({
        "$comment": format!("cake-gh wire types: a subset of github/rest-api-description {commit} (descriptions/api.github.com/api.github.com.json), made by cake-gh-gen; regenerate, do not edit"),
        "definitions": defs,
    }))
}

/// Rust for the subset, by typify.
pub fn generate(subset: &Value) -> Result<String> {
    let root: schemars::schema::RootSchema = serde_json::from_value(subset.clone())?;
    let mut space =
        typify::TypeSpace::new(typify::TypeSpaceSettings::default().with_struct_builder(false));
    space.add_root_schema(root)?;
    let file: syn::File = syn::parse2(space.to_stream())?;
    let commit = subset["$comment"].as_str().unwrap_or("");
    Ok(format!(
        "//! GENERATED by cake-gh-gen from crates/cake-gh/spec/github-subset.json; do not edit.\n//! {commit}\n#![allow(clippy::all, dead_code, unused_imports, irrefutable_let_patterns)]\n\n{}",
        prettyplease::unparse(&file)
    ))
}
