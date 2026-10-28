//! GitHub for cake. What `cake serve pr` sends (typed requests, built offline so `--dry-run` can
//! print them) and fakehub's state machine (what a GitHub that speaks only these routes does).
//!
//! GitHub facts this encodes, checked against GitHub's published OpenAPI description
//! (github/rest-api-description c66e298, extract in `tests/golden/openapi/pulls-and-stacks.json`)
//! and against recorded real responses (`tests/golden/github/`):
//! - a PR is `POST /repos/{o}/{r}/pulls` (`head` and `base` required; `title`, `body`, `draft`),
//!   retargeted or retitled by `PATCH /repos/{o}/{r}/pulls/{n}` (`base`, `title`, `body`, `state`),
//!   found by `GET /repos/{o}/{r}/pulls?head=owner:ref&state=open`;
//! - a native Stack is `POST /repos/{o}/{r}/stacks {"pull_requests":[bottom..top]}` (2 to 100 PR
//!   numbers, each PR's base the head of the one below), extended by `.../stacks/{n}/add` (from the
//!   current top upward), listed by `GET .../stacks?pull_request=N`; `.../stacks/{n}/unstack` takes
//!   no body and removes every unmerged PR (204 when none remain). Stacks merge bottom-up only, so
//!   independent slices are separate PRs on the base branch, not part of one stack.

pub mod client;
#[cfg(feature = "fake")]
pub mod fakehub;

use anyhow::{Result, bail};
use cake_core::cut::Cut;
use serde::Serialize;
use serde_json::{Value, json};

/// One HTTP request to the GitHub REST API.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Value,
    /// The slice id a create-PR request is for; the stack requests refer to it as `{"$pr": id}`
    /// until the PR numbers exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
}

/// The branch a slice's PR is opened from: the plan's `head_prefix` (default `cake/`), then its id.
pub fn head_of(cut: &Cut, slice_id: &str) -> String {
    format!(
        "{}{slice_id}",
        cut.meta.head_prefix.as_deref().unwrap_or("cake/")
    )
}

/// The PR one slice wants.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub slice: String,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// What every slice wants, in order, and the chains (indexes into the wants, bottom to top): each
/// slice is based on the PR below it (or the base branch); a slice whose `base` is the base branch
/// starts its own chain. The fridge is never a PR.
pub fn wants(cut: &Cut) -> Result<(Vec<Want>, Vec<Vec<usize>>)> {
    let trunk = cut.meta.base.clone().unwrap_or_else(|| "main".to_string());
    // the branch a PR on the base goes into: `[meta] trunk`, else the base itself
    let branch = cut.meta.trunk.clone().unwrap_or_else(|| trunk.clone());
    let mut out = Vec::new();
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for (i, s) in cut.slices.iter().enumerate() {
        let parent: Option<&str> = match s.base.as_deref() {
            Some(b) if b == trunk || b == branch || b == "main" => None,
            Some(b) => Some(b),
            None if i > 0 => Some(cut.slices[i - 1].id.as_str()),
            None => None,
        };
        let base = match parent {
            Some(p) => {
                if !cut.slices[..i].iter().any(|x| x.id == p) {
                    bail!("{}: base {p} is not an earlier slice", s.id);
                }
                head_of(cut, p)
            }
            None => branch.clone(),
        };
        match parent {
            None => chains.push(vec![i]),
            Some(p) => {
                let Some(chain) = chains
                    .iter_mut()
                    .find(|c| c.last().is_some_and(|&j| cut.slices[j].id == p))
                else {
                    bail!(
                        "{}: stacks are linear; {p} already has a slice on top of it",
                        s.id
                    );
                };
                chain.push(i);
            }
        }
        out.push(Want {
            slice: s.id.clone(),
            head: head_of(cut, &s.id),
            base,
            title: s.title.clone(),
            body: s.body.clone().unwrap_or_default(),
            draft: s.draft.unwrap_or(false),
        });
    }
    Ok((out, chains))
}

fn create_pr(repo: &str, w: &Want) -> Request {
    Request {
        method: "POST".into(),
        path: format!("/repos/{repo}/pulls"),
        body: {
            let mut b = json!({ "title": w.title, "body": w.body, "head": w.head, "base": w.base });
            if w.draft {
                b["draft"] = json!(true);
            }
            b
        },
        slice: Some(w.slice.clone()),
    }
}

fn create_stack(repo: &str, items: Vec<Value>) -> Request {
    Request {
        method: "POST".into(),
        path: format!("/repos/{repo}/stacks"),
        body: json!({ "pull_requests": items }),
        slice: None,
    }
}

/// The requests that serve the cake's slices as new PRs on `repo` (`owner/name`): one PR per slice
/// in order, then one native Stack per chain of two or more.
pub fn plan_pr(cut: &Cut, repo: &str) -> Result<Vec<Request>> {
    let (ws, chains) = wants(cut)?;
    let mut reqs: Vec<Request> = ws.iter().map(|w| create_pr(repo, w)).collect();
    for chain in chains.iter().filter(|c| c.len() >= 2) {
        let items = chain
            .iter()
            .map(|&i| json!({ "$pr": ws[i].slice }))
            .collect();
        reqs.push(create_stack(repo, items));
    }
    Ok(reqs)
}

/// One way GitHub differs from what the cake serves.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Difference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// `pr` (no open PR), `base`, `title`, `body`, `draft`, `stack`, `unserved` (an open PR on a
    /// slice's branch that no slice serves)
    pub field: String,
    pub github: Value,
    pub cake: Value,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let who = match (&self.pr, &self.slice) {
            (Some(n), Some(s)) => format!("#{n} {s}"),
            (None, Some(s)) => s.clone(),
            (Some(n), None) => format!("#{n}"),
            (None, None) => "stack".into(),
        };
        let show = |v: &Value| match v {
            Value::String(s) if s.len() > 60 || s.contains('\n') => {
                format!("({} chars)", s.chars().count())
            }
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        write!(
            f,
            "{who}: {}: github {} -> cake {}",
            self.field,
            show(&self.github),
            show(&self.cake)
        )
    }
}

/// What serving onto an existing GitHub state takes: the requests, in order, and every difference
/// they settle (or, for `draft`, only name: the REST API cannot change it).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Update {
    pub requests: Vec<Request>,
    pub differences: Vec<Difference>,
}

/// Serve the cake onto what is already open on `repo`: a slice whose head has an open PR keeps it
/// (`PATCH` only the fields that differ: base, title, body); a slice without one gets a new PR.
/// Each chain of two or more becomes a native Stack: kept when an existing stack already is the
/// chain, extended with `add` when it is the chain's bottom, else unstacked and made again. `open`
/// is the open PRs (`GET .../pulls?state=open`), `stacks` the repository's stacks.
pub fn plan_update(cut: &Cut, repo: &str, open: &[Pr], stacks: &[Stack]) -> Result<Update> {
    let (ws, chains) = wants(cut)?;
    let mut reqs = Vec::new();
    let mut diffs = Vec::new();
    // slice -> its PR's number, when one is open
    let mut number: Vec<Option<u64>> = Vec::new();
    for w in &ws {
        let Some(p) = open.iter().find(|p| p.head == w.head && p.state == "open") else {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                pr: None,
                field: "pr".into(),
                github: Value::Null,
                cake: json!(format!("{} into {}", w.head, w.base)),
            });
            reqs.push(create_pr(repo, w));
            number.push(None);
            continue;
        };
        let mut patch = serde_json::Map::new();
        // a footer an app appended to the body is GitHub's, not the cake's: compared without it,
        // and kept when the body is patched
        let (gh_body, footer) = app_footer(&p.body);
        for (field, github, cake) in [
            ("base", p.base.as_str(), w.base.as_str()),
            ("title", &p.title, &w.title),
            ("body", gh_body, &w.body),
        ] {
            if github.trim_end() != cake.trim_end() {
                let sent = if field == "body" && !footer.is_empty() {
                    format!("{}\n\n{footer}", cake.trim_end())
                } else {
                    cake.to_string()
                };
                patch.insert(field.into(), json!(sent));
                diffs.push(Difference {
                    slice: Some(w.slice.clone()),
                    pr: Some(p.number),
                    field: field.into(),
                    github: json!(github),
                    cake: json!(cake),
                });
            }
        }
        // named only: PATCH .../pulls/{n} has no draft field in the published description
        if p.draft != w.draft {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                pr: Some(p.number),
                field: "draft".into(),
                github: json!(p.draft),
                cake: json!(w.draft),
            });
        }
        if !patch.is_empty() {
            reqs.push(Request {
                method: "PATCH".into(),
                path: format!("/repos/{repo}/pulls/{}", p.number),
                body: Value::Object(patch),
                slice: Some(w.slice.clone()),
            });
        }
        number.push(Some(p.number));
    }
    // an open PR stacked on a slice's branch that no slice serves (a slice dropped from the cake):
    // named, never closed
    for p in open.iter().filter(|p| p.state == "open") {
        if !ws.iter().any(|w| w.head == p.head) && ws.iter().any(|w| w.head == p.base) {
            diffs.push(Difference {
                slice: None,
                pr: Some(p.number),
                field: "unserved".into(),
                github: json!(format!("{} on {}", p.head, p.base)),
                cake: Value::Null,
            });
        }
    }
    let item = |i: usize| match number[i] {
        Some(n) => json!(n),
        None => json!({ "$pr": ws[i].slice }),
    };
    for chain in chains.iter().filter(|c| c.len() >= 2) {
        let want: Vec<Value> = chain.iter().map(|&i| item(i)).collect();
        let known: Vec<u64> = chain.iter().filter_map(|&i| number[i]).collect();
        let held = stacks
            .iter()
            .find(|s| s.pull_requests.iter().any(|n| known.contains(n)));
        let Some(s) = held else {
            diffs.push(Difference {
                slice: None,
                pr: None,
                field: "stack".into(),
                github: Value::Null,
                cake: json!(want),
            });
            reqs.push(create_stack(repo, want));
            continue;
        };
        let have: Vec<Value> = s.pull_requests.iter().map(|n| json!(n)).collect();
        if have == want {
            continue;
        }
        diffs.push(Difference {
            slice: None,
            pr: Some(s.number),
            field: "stack".into(),
            github: json!(have),
            cake: json!(want),
        });
        if want.starts_with(&have) {
            reqs.push(Request {
                method: "POST".into(),
                path: format!("/repos/{repo}/stacks/{}/add", s.number),
                body: json!({ "pull_requests": want[have.len()..] }),
                slice: None,
            });
        } else {
            reqs.push(Request {
                method: "POST".into(),
                path: format!("/repos/{repo}/stacks/{}/unstack", s.number),
                body: Value::Null,
                slice: None,
            });
            reqs.push(create_stack(repo, want));
        }
    }
    Ok(Update {
        requests: reqs,
        differences: diffs,
    })
}

/// `body` split before a footer an app appended: the last `<!-- NAME:footer -->` whose
/// `<!-- /NAME:footer -->` closes the body (on toolpath, codesmith's; golden
/// `github/toolpath/pulls-head-pr-01-convo-breakdowns.json`). No footer: (`body`, "").
pub fn app_footer(body: &str) -> (&str, &str) {
    let end = body.trim_end();
    let Some(close) = end.rfind("<!-- /") else {
        return (body, "");
    };
    let Some(name) = end[close + 6..]
        .strip_suffix(":footer -->")
        .filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
    else {
        return (body, "");
    };
    match end.rfind(&format!("<!-- {name}:footer -->")) {
        Some(open) => (&body[..open], &body[open..]),
        None => (body, ""),
    }
}

/// A JSON array of GitHub objects, or an array of such arrays (one recorded reply per lookup,
/// joined): flattened, in order.
pub fn flatten(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().flat_map(flatten).collect(),
        v => vec![v],
    }
}

/// Replace every `{"$pr": slice id}` in a stack body with the PR number made for that slice.
pub fn substitute(body: &mut Value, made: &[(String, u64)]) -> Result<()> {
    if let Some(list) = body.get_mut("pull_requests").and_then(Value::as_array_mut) {
        for item in list.iter_mut() {
            if let Some(id) = item.get("$pr").and_then(Value::as_str) {
                let Some((_, n)) = made.iter().find(|(s, _)| s == id) else {
                    bail!("stack refers to {id}, which has no PR yet");
                };
                *item = json!(n);
            }
        }
    }
    Ok(())
}

/// A pull request, as much of it as cake reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub number: u64,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// `open` or `closed`
    pub state: String,
}

impl Pr {
    /// One element of `GET /repos/{o}/{r}/pulls` (or the reply to a create): `number`, `head.ref`,
    /// `base.ref`, `title`, `body` (null when empty), `draft`, `state`.
    pub fn from_github(v: &Value) -> Result<Pr> {
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
        Ok(Pr {
            number: v["number"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("a pull request without a number: {v}"))?,
            head: s("/head/ref").ok_or_else(|| anyhow::anyhow!("no head.ref"))?,
            base: s("/base/ref").ok_or_else(|| anyhow::anyhow!("no base.ref"))?,
            title: s("/title").unwrap_or_default(),
            body: s("/body").unwrap_or_default(),
            draft: v["draft"].as_bool().unwrap_or(false),
            state: s("/state").unwrap_or_else(|| "open".into()),
        })
    }

    /// The pull-request-minimal fields (`id`, `number`, `url`, `head`, `base`) plus what cake reads.
    /// Shas are not known to the fake: they are empty.
    fn to_github(&self, repo: &str) -> Value {
        let side = |r: &str| json!({ "ref": r, "sha": "", "repo": { "id": 1, "url": format!("https://api.github.com/repos/{repo}"), "name": repo.rsplit('/').next().unwrap_or(repo) } });
        json!({
            "id": self.number,
            "number": self.number,
            "url": format!("https://api.github.com/repos/{repo}/pulls/{}", self.number),
            "html_url": format!("https://github.com/{repo}/pull/{}", self.number),
            "head": side(&self.head),
            "base": side(&self.base),
            "title": self.title,
            "body": if self.body.is_empty() { Value::Null } else { json!(self.body) },
            "draft": self.draft,
            "state": self.state,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub number: u64,
    /// Bottom to top.
    pub pull_requests: Vec<u64>,
}

impl Stack {
    /// One element of `GET /repos/{o}/{r}/stacks` (pull-request-stack-minimal) or a stack reply.
    pub fn from_github(v: &Value) -> Result<Stack> {
        let number = v["number"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("a stack without a number: {v}"))?;
        let pull_requests = v["pull_requests"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("stack {number} has no pull_requests"))?
            .iter()
            .map(|p| {
                p["number"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("stack {number}: an entry without a number"))
            })
            .collect::<Result<_>>()?;
        Ok(Stack {
            number,
            pull_requests,
        })
    }
}

/// fakehub's state: PRs and Stacks, changed only by the routes `cake serve pr` uses.
///
/// Numbers: a stack's number comes from the same sequence as the repository's issues and PRs (on
/// empathic/toolpath, stacks #344, #352 and #357 sit between PRs; golden
/// `github/toolpath/stacks.json`), so the fake numbers both from one counter.
#[derive(Debug, Default)]
pub struct Fake {
    prs: Vec<Pr>,
    stacks: Vec<Stack>,
    last_number: u64,
}

/// A 422 the way GitHub words one: `message` and `documentation_url` are required.
fn invalid(message: impl Into<String>) -> (u16, Value) {
    (
        422,
        json!({ "message": message.into(), "documentation_url": "https://docs.github.com/rest/pulls/stacks" }),
    )
}

fn not_found(message: impl Into<String>) -> (u16, Value) {
    (
        404,
        json!({ "message": message.into(), "documentation_url": "https://docs.github.com/rest" }),
    )
}

impl Fake {
    pub fn stacks(&self) -> &[Stack] {
        &self.stacks
    }
    pub fn prs(&self) -> &[Pr] {
        &self.prs
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    /// Run a plan: create the PRs, then the stacks with the real numbers in place of `{"$pr": id}`.
    /// Returns (slice id, PR number) in creation order.
    pub fn run(&mut self, reqs: &[Request]) -> Result<Vec<(String, u64)>> {
        let mut made: Vec<(String, u64)> = Vec::new();
        for r in reqs {
            let mut body = r.body.clone();
            substitute(&mut body, &made)?;
            let (status, reply) = self.handle(&r.method, &r.path, body)?;
            if status >= 300 {
                bail!("{} {} -> {status}: {reply}", r.method, r.path);
            }
            if let (Some(id), Some(n)) = (&r.slice, reply.get("number").and_then(Value::as_u64)) {
                made.push((id.clone(), n));
            }
        }
        Ok(made)
    }

    /// The pull-request-stack shape: `id`, `number`, `node_id`, `url`, `base.ref` (the bottom PR's
    /// base), `open`, `created_at`, and each PR's `number`, `state`, `draft`, `merged_at`, `head`.
    fn stack_json(&self, repo: &str, s: &Stack) -> Value {
        let pr = |n: u64| self.prs.iter().find(|p| p.number == n);
        let base = s
            .pull_requests
            .first()
            .and_then(|&n| pr(n))
            .map(|p| p.base.clone())
            .unwrap_or_default();
        json!({
            "id": s.number,
            "number": s.number,
            "node_id": format!("fakehub-stack-{}", s.number),
            "url": format!("https://api.github.com/repos/{repo}/stacks/{}", s.number),
            "base": { "ref": base },
            "open": s.pull_requests.iter().any(|&n| pr(n).is_some_and(|p| p.state == "open")),
            "created_at": "1970-01-01T00:00:00Z",
            "pull_requests": s.pull_requests.iter().filter_map(|&n| pr(n)).map(|p| json!({
                "number": p.number,
                "state": p.state,
                "draft": p.draft,
                "merged_at": null,
                "head": { "ref": p.head, "sha": "" },
            })).collect::<Vec<_>>(),
        })
    }

    /// One request; `path` may carry a query string. Returns (status, JSON body; `Null` for a 204).
    /// Unknown routes are a 404 that names the route. Shapes: the operations in
    /// `tests/golden/openapi/pulls-and-stacks.json`.
    pub fn handle(&mut self, method: &str, path: &str, body: Value) -> Result<(u16, Value)> {
        let (route, query) = path.split_once('?').unwrap_or((path, ""));
        let param = |k: &str| {
            query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        };
        let segs: Vec<&str> = route.trim_matches('/').split('/').collect();
        let (repo, rest): (String, &[&str]) = if segs.len() >= 3 && segs[0] == "repos" {
            (format!("{}/{}", segs[1], segs[2]), &segs[3..])
        } else {
            (String::new(), &[])
        };
        let str_of = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
        match (method, rest) {
            ("POST", ["pulls"]) => {
                // required: head, base
                let (Some(head), Some(base)) = (str_of("head"), str_of("base")) else {
                    return Ok(invalid("head and base are required"));
                };
                if self
                    .prs
                    .iter()
                    .any(|p| p.head == head && p.base == base && p.state == "open")
                {
                    return Ok(invalid(format!(
                        "A pull request already exists for {head} into {base}."
                    )));
                }
                let pr = Pr {
                    number: self.next_number(),
                    head,
                    base,
                    title: str_of("title").unwrap_or_default(),
                    body: str_of("body").unwrap_or_default(),
                    draft: body["draft"].as_bool().unwrap_or(false),
                    state: "open".into(),
                };
                let reply = pr.to_github(&repo);
                self.prs.push(pr);
                Ok((201, reply))
            }
            // query: state (open|closed|all, default open), head (`owner:ref`), base
            ("GET", ["pulls"]) => {
                let state = param("state").unwrap_or_else(|| "open".into());
                let head = param("head")
                    .map(|h| h.split_once(':').map(|(_, r)| r.to_string()).unwrap_or(h));
                let base = param("base");
                let list: Vec<Value> = self
                    .prs
                    .iter()
                    .filter(|p| state == "all" || p.state == state)
                    .filter(|p| head.as_ref().is_none_or(|h| &p.head == h))
                    .filter(|p| base.as_ref().is_none_or(|b| &p.base == b))
                    .map(|p| p.to_github(&repo))
                    .collect();
                Ok((200, json!(list)))
            }
            ("GET", ["pulls", n]) => {
                let n: u64 = n.parse()?;
                Ok(match self.prs.iter().find(|p| p.number == n) {
                    Some(p) => (200, p.to_github(&repo)),
                    None => not_found(format!("no pull request {n}")),
                })
            }
            // title, body, state, base; no field is required
            ("PATCH", ["pulls", n]) => {
                let n: u64 = n.parse()?;
                let Some(ix) = self.prs.iter().position(|p| p.number == n) else {
                    return Ok(not_found(format!("no pull request {n}")));
                };
                if let Some(s) = str_of("state")
                    && s != "open"
                    && s != "closed"
                {
                    return Ok(invalid(format!("state is open or closed, not {s}")));
                }
                let p = &mut self.prs[ix];
                for (k, field) in [
                    ("title", &mut p.title),
                    ("body", &mut p.body),
                    ("base", &mut p.base),
                    ("state", &mut p.state),
                ] {
                    if let Some(v) = body.get(k).and_then(Value::as_str) {
                        *field = v.to_string();
                    }
                }
                Ok((200, self.prs[ix].to_github(&repo)))
            }
            ("POST", ["stacks"]) => {
                let nums = numbers(&body)?;
                // minItems 2, maxItems 100
                if !(2..=100).contains(&nums.len()) {
                    return Ok(invalid(format!(
                        "a stack holds 2 to 100 pull requests, not {}",
                        nums.len()
                    )));
                }
                if let Err(why) = self.check_chain(&nums, None) {
                    return Ok(invalid(why));
                }
                let s = Stack {
                    number: self.next_number(),
                    pull_requests: nums,
                };
                let reply = self.stack_json(&repo, &s);
                self.stacks.push(s);
                Ok((201, reply))
            }
            // query: pull_request (the stack holding that PR)
            ("GET", ["stacks"]) => {
                let want: Option<u64> = param("pull_request").and_then(|n| n.parse().ok());
                let list: Vec<Value> = self
                    .stacks
                    .iter()
                    .filter(|s| want.is_none_or(|n| s.pull_requests.contains(&n)))
                    .map(|s| self.stack_json(&repo, s))
                    .collect();
                Ok((200, json!(list)))
            }
            ("GET", ["stacks", n]) => {
                let n: u64 = n.parse()?;
                Ok(match self.stacks.iter().find(|s| s.number == n) {
                    Some(s) => (200, self.stack_json(&repo, s)),
                    None => not_found(format!("no stack {n}")),
                })
            }
            // minItems 1, from the current top upward; 200 with the stack
            ("POST", ["stacks", n, "add"]) => {
                let n: u64 = n.parse()?;
                let nums = numbers(&body)?;
                let Some(ix) = self.stacks.iter().position(|s| s.number == n) else {
                    return Ok(not_found(format!("no stack {n}")));
                };
                if !(1..=100).contains(&nums.len()) {
                    return Ok(invalid("add 1 to 100 pull requests"));
                }
                let tail = *self.stacks[ix]
                    .pull_requests
                    .last()
                    .expect("stacks are never empty");
                if let Err(why) = self.check_chain(&nums, Some(tail)) {
                    return Ok(invalid(why));
                }
                self.stacks[ix].pull_requests.extend(nums);
                Ok((200, self.stack_json(&repo, &self.stacks[ix])))
            }
            // no body; removes every unmerged PR (the fake merges nothing), so the stack dissolves: 204
            ("POST", ["stacks", n, "unstack"]) => {
                let n: u64 = n.parse()?;
                let before = self.stacks.len();
                self.stacks.retain(|s| s.number != n);
                if self.stacks.len() == before {
                    return Ok(not_found(format!("no stack {n}")));
                }
                Ok((204, Value::Null))
            }
            // GET /user: changelist's dev-token login reads `login`
            ("GET", []) if route == "/user" => Ok((200, json!({ "login": "fakehub", "id": 1 }))),
            _ => Ok(not_found(format!("fakehub: no route for {method} {path}"))),
        }
    }

    /// `nums` bottom to top: every PR exists, none is already in a stack, and each is based on the
    /// branch of the one below (the first on `below`'s branch when extending a stack).
    fn check_chain(&self, nums: &[u64], below: Option<u64>) -> std::result::Result<(), String> {
        if nums.is_empty() {
            return Err("pull_requests is empty".into());
        }
        let pr = |n: u64| self.prs.iter().find(|p| p.number == n);
        let mut prev: Option<&Pr> = below.and_then(pr);
        for &n in nums {
            let Some(p) = pr(n) else {
                return Err(format!("PR #{n} does not exist"));
            };
            if self.stacks.iter().any(|s| s.pull_requests.contains(&n)) {
                return Err(format!("PR #{n} is already in a stack"));
            }
            if let Some(below) = prev
                && p.base != below.head
            {
                return Err(format!(
                    "PR #{n} is based on {}, not on the branch of the PR below it ({})",
                    p.base, below.head
                ));
            }
            prev = Some(p);
        }
        Ok(())
    }
}

fn numbers(body: &Value) -> Result<Vec<u64>> {
    let Some(list) = body.get("pull_requests").and_then(Value::as_array) else {
        bail!("body has no pull_requests array");
    };
    list.iter()
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| anyhow::anyhow!("pull_requests holds PR numbers"))
        })
        .collect()
}
