//! Shared by the GitHub-shape tests: the goldens, and a checker for requests against the published
//! OpenAPI description.
#![allow(dead_code)]

use std::path::PathBuf;

use cake_gh::FromGithub as _;
use cake_gh::{Pr, Request};
use serde_json::{Value, json};

pub fn golden(rel: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(rel);
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}")))
        .unwrap()
}

pub fn spec() -> Value {
    golden("openapi/pulls-and-stacks.json")
}

/// The operation for `method path` (path may carry a query), or why there is none.
pub fn operation<'a>(spec: &'a Value, method: &str, path: &str) -> Result<&'a Value, String> {
    let path = path.split('?').next().unwrap();
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    for (tmpl, ops) in spec["paths"].as_object().unwrap() {
        let t: Vec<&str> = tmpl.trim_matches('/').split('/').collect();
        let fits = t.len() == segs.len()
            && t.iter().zip(&segs).all(|(t, s)| {
                if t.starts_with('{') {
                    // an integer path parameter must be digits
                    !matches!(*t, "{pull_number}" | "{stack_number}" | "{issue_number}")
                        || s.bytes().all(|b| b.is_ascii_digit())
                } else {
                    t == s
                }
            });
        if fits {
            return ops
                .get(method.to_ascii_lowercase())
                .ok_or_else(|| format!("{tmpl} has no {method}"));
        }
    }
    Err(format!("no published path for {path}"))
}

pub fn type_ok(schema: &Value, v: &Value) -> Result<(), String> {
    let ok = match schema["type"].as_str() {
        Some("string") => v.is_string() || (schema["nullable"] == true && v.is_null()),
        Some("integer") => v.is_u64() || v.is_i64(),
        Some("boolean") => v.is_boolean(),
        Some("array") => {
            let a = v.as_array().ok_or("not an array")?;
            if let Some(min) = schema["minItems"].as_u64()
                && (a.len() as u64) < min
            {
                return Err(format!("{} items, minItems {min}", a.len()));
            }
            if let Some(max) = schema["maxItems"].as_u64()
                && (a.len() as u64) > max
            {
                return Err(format!("{} items, maxItems {max}", a.len()));
            }
            for x in a {
                type_ok(&schema["items"], x)?;
            }
            true
        }
        Some("object") | None => true,
        Some(t) => return Err(format!("type {t} not checked here")),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{v} is not a {}", schema["type"]))
    }
}

/// `req` against the published description: the route exists, the body has every required field,
/// no field the description does not name, and each field's type and array bounds. A body
/// described by `oneOf` conforms when one alternative does.
pub fn conforms(spec: &Value, req: &Request) -> Result<(), String> {
    let op = operation(spec, &req.method, &req.path)?;
    let id = op["operationId"].as_str().unwrap_or("?");
    let schema = &op["requestBody"];
    if schema.is_null() || (schema["nullable"] == true && req.body.is_null()) {
        return if req.body.is_null() || req.body == json!({}) {
            Ok(())
        } else {
            Err(format!("{id} takes no body, got {}", req.body))
        };
    }
    match schema["oneOf"].as_array() {
        Some(alts) => {
            let why: Vec<String> = alts
                .iter()
                .map(|a| body_conforms(a, &req.body).err().unwrap_or_default())
                .collect();
            if why.iter().any(String::is_empty) {
                Ok(())
            } else {
                Err(format!("{id}: no alternative fits: {}", why.join("; ")))
            }
        }
        None => body_conforms(schema, &req.body).map_err(|e| format!("{id}: {e}")),
    }
}

fn body_conforms(schema: &Value, body: &Value) -> Result<(), String> {
    if schema["type"] == "array" {
        return type_ok(schema, body);
    }
    let body = body.as_object().ok_or("body is not an object")?;
    for r in schema["required"].as_array().into_iter().flatten() {
        if !body.contains_key(r.as_str().unwrap()) {
            return Err(format!("{r} is required"));
        }
    }
    for (k, v) in body {
        let prop = &schema["properties"][k];
        if prop.is_null() {
            return Err(format!("no property {k}"));
        }
        type_ok(prop, v).map_err(|e| format!("{k}: {e}"))?;
    }
    Ok(())
}

/// The toolpath stack as GitHub reported it (GET pulls?head=... per branch, recorded 2026-10-28).
pub fn toolpath_open_stack() -> Vec<Pr> {
    [
        "pr-01-convo-breakdowns",
        "pr-02-goldens-core",
        "pr-06-resume-fixes",
        "pr-07-insta-goldens",
        "pr-08-resume-opencode",
        "pr-09-antigravity-format",
        "pr-10-opencode-session-ids",
        "pr-11-harness-formats",
        "pr-12-goldens-all-harnesses",
        "pr-13-webmock",
        "pr-14-claims-audit",
        "pr-15-no-secrets",
    ]
    .iter()
    .map(|b| {
        let v = golden(&format!("github/toolpath/pulls-head-{b}.json"));
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 1, "{b}: one open PR per head");
        Pr::from_github(&list[0]).unwrap()
    })
    .collect()
}

pub fn golden_text(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}"))
}
