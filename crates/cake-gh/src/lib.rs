//! GitHub for cake. What `cake serve pr` sends (typed requests, built offline so `--dry-run` can
//! print them) and fakehub's state machine (what a GitHub that speaks only these routes does). This
//! crate is GitHub's side of `cake_forge::Forge`: cake plans in its own vocabulary (`cake-forge`)
//! and `translate` turns that into the requests below.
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
pub mod forge;
pub mod land;
pub mod read;
// written by cake-gh-gen (prettyplease); rustfmt would make it differ from what the generator writes
#[rustfmt::skip]
pub mod generated;

use anyhow::{Result, bail};
use cake_core::cut::Cut;
pub use cake_forge::ChangeRequest as Pr;
pub use cake_forge::{
    Capabilities, Difference, Op, Ref, Stack, Want, Wants, app_footer, head_of, reader_title, slug,
    wants,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One HTTP request to the GitHub REST API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Value,
    /// The slice id a create-PR request is for; the stack requests refer to it as `{"$pr": id}`
    /// until the PR numbers exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
}

/// GitHub has native stacks.
pub const CAPABILITIES: Capabilities = Capabilities { stacks: true };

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

/// `{pr:<slice>}` in a path stands for that slice's PR number until it exists.
fn pr_ref(r: &Ref) -> String {
    match r {
        Ref::Number(n) => n.to_string(),
        Ref::Slice(s) => format!("{{pr:{s}}}"),
    }
}

fn item(r: &Ref) -> Value {
    match r {
        Ref::Number(n) => json!(n),
        Ref::Slice(s) => json!({ "$pr": s }),
    }
}

/// GitHub's requests for neutral operations, in order. `repo` is `owner/name`.
pub fn translate(repo: &str, ops: &[Op]) -> Vec<Request> {
    let mut reqs = Vec::new();
    for op in ops {
        let req = |slice: &str, method: &str, path: String, body: Value| Request {
            method: method.into(),
            path,
            body,
            // the slice it serves (a `--only` serve keeps it); its reply is the PR, or GraphQL data
            slice: Some(slice.to_string()),
        };
        match op {
            Op::Open(w) => reqs.push(create_pr(repo, w)),
            Op::Edit {
                slice,
                number,
                draft: _,
                base,
                title,
                body,
            } => {
                let mut patch = serde_json::Map::new();
                for (k, v) in [("base", base), ("title", title), ("body", body)] {
                    if let Some(v) = v {
                        patch.insert(k.into(), json!(v));
                    }
                }
                reqs.push(req(
                    slice,
                    "PATCH",
                    format!("/repos/{repo}/pulls/{number}"),
                    Value::Object(patch),
                ));
            }
            // draft <-> ready has no REST field: GitHub's GraphQL mutations, by the PR's node id
            Op::Draft {
                slice,
                handle,
                draft,
                ..
            } => {
                let m = if *draft {
                    "convertPullRequestToDraft"
                } else {
                    "markPullRequestReadyForReview"
                };
                reqs.push(req(
                    slice,
                    "POST",
                    "/graphql".into(),
                    json!({
                        "query": format!("mutation($id: ID!) {{ {m}(input: {{pullRequestId: $id}}) {{ pullRequest {{ isDraft }} }} }}"),
                        "variables": { "id": handle },
                    }),
                ));
            }
            Op::Assignees {
                slice,
                target,
                add,
                remove,
            } => {
                let path = format!("/repos/{repo}/issues/{}/assignees", pr_ref(target));
                if !add.is_empty() {
                    reqs.push(req(slice, "POST", path.clone(), json!({ "assignees": add })));
                }
                if !remove.is_empty() {
                    reqs.push(req(slice, "DELETE", path, json!({ "assignees": remove })));
                }
            }
            Op::Reviewers {
                slice,
                target,
                add,
                remove,
            } => {
                let path = format!("/repos/{repo}/pulls/{}/requested_reviewers", pr_ref(target));
                if !add.is_empty() {
                    reqs.push(req(slice, "POST", path.clone(), json!({ "reviewers": add })));
                }
                if !remove.is_empty() {
                    reqs.push(req(slice, "DELETE", path, json!({ "reviewers": remove })));
                }
            }
            // set replaces them all; none left is a delete (set takes at least one)
            Op::Labels { slice, target, set } => {
                let path = format!("/repos/{repo}/issues/{}/labels", pr_ref(target));
                reqs.push(if set.is_empty() {
                    req(slice, "DELETE", path, Value::Null)
                } else {
                    req(slice, "PUT", path, json!({ "labels": set }))
                });
            }
            Op::Stack(items) => reqs.push(create_stack(repo, items.iter().map(item).collect())),
            Op::StackAdd { stack, items } => reqs.push(Request {
                method: "POST".into(),
                path: format!("/repos/{repo}/stacks/{stack}/add"),
                body: json!({ "pull_requests": items.iter().map(item).collect::<Vec<_>>() }),
                slice: None,
            }),
            Op::Unstack { stack } => reqs.push(Request {
                method: "POST".into(),
                path: format!("/repos/{repo}/stacks/{stack}/unstack"),
                body: Value::Null,
                slice: None,
            }),
        }
    }
    reqs
}

/// The requests that serve the cake's slices as new PRs on `repo` (`owner/name`): one PR per slice
/// in order (with its assignees, reviewers and labels), then one native Stack per chain of two or
/// more.
pub fn plan_pr(cut: &Cut, repo: &str) -> Result<Vec<Request>> {
    plan_pr_with(&wants(cut)?, repo)
}

pub fn plan_pr_with(ws: &Wants, repo: &str) -> Result<Vec<Request>> {
    Ok(translate(repo, &cake_forge::plan_create(ws, CAPABILITIES)))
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
    plan_update_with(&wants(cut)?, repo, open, stacks)
}

pub fn plan_update_with(
    wants: &Wants,
    repo: &str,
    open: &[Pr],
    stacks: &[Stack],
) -> Result<Update> {
    let (ops, differences) = cake_forge::plan_update(wants, open, stacks, CAPABILITIES)?;
    Ok(Update {
        requests: translate(repo, &ops),
        differences,
    })
}

/// A JSON array of GitHub objects, or an array of such arrays (one recorded reply per lookup,
/// joined): flattened, in order.
pub fn flatten(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().flat_map(flatten).collect(),
        v => vec![v],
    }
}

/// Replace every `{"$pr": slice id}` in a stack body, and every `{pr:<slice id>}` in a path, with
/// the PR number made for that slice.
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

/// `path` with each `{pr:<slice id>}` replaced by that slice's PR number.
pub fn substitute_path(path: &str, made: &[(String, u64)]) -> Result<String> {
    let mut out = path.to_string();
    while let Some(i) = out.find("{pr:") {
        let j = out[i..]
            .find('}')
            .map(|j| i + j)
            .ok_or_else(|| anyhow::anyhow!("{path}: unclosed {{pr:"))?;
        let id = &out[i + 4..j];
        let Some((_, n)) = made.iter().find(|(s, _)| s == id) else {
            bail!("{path} refers to {id}, which has no PR yet");
        };
        out.replace_range(i..=j, &n.to_string());
    }
    Ok(out)
}

/// Parsing a GitHub reply into cake's own types.
pub trait FromGithub: Sized {
    fn from_github(v: &Value) -> Result<Self>;
}

impl FromGithub for Pr {
    /// One element of `GET /repos/{o}/{r}/pulls`, or the reply to a create, get or update: parsed
    /// as the generated `pull-request-simple` (every reply that carries a PR is a superset of it).
    fn from_github(v: &Value) -> Result<Pr> {
        let p: generated::PullRequestSimple = serde_json::from_value(v.clone())
            .map_err(|e| anyhow::anyhow!("not a pull request ({e}): {v}"))?;
        Ok(Pr {
            number: p.number as u64,
            head: p.head.ref_,
            base: p.base.ref_,
            title: p.title,
            body: p.body.unwrap_or_default(),
            draft: p.draft.unwrap_or(false),
            state: p.state,
            handle: p.node_id,
            assignees: p.assignees.into_iter().map(|u| u.login).collect(),
            reviewers: p.requested_reviewers.into_iter().map(|u| u.login).collect(),
            labels: p.labels.into_iter().map(|l| l.name).collect(),
            head_sha: p.head.sha,
        })
    }
}

impl FromGithub for Stack {
    /// One element of `GET /repos/{o}/{r}/stacks` or a stack reply: parsed as the generated
    /// `pull-request-stack-minimal`.
    fn from_github(v: &Value) -> Result<Stack> {
        let s: generated::PullRequestStackMinimal = serde_json::from_value(v.clone())
            .map_err(|e| anyhow::anyhow!("not a stack ({e}): {v}"))?;
        Ok(Stack {
            number: s.number as u64,
            changes: s.pull_requests.iter().map(|p| p.number as u64).collect(),
        })
    }
}

/// The reply fakehub gives: a real recorded reply (`tests/golden/github/cake/pulls-create-2.json`,
/// a `pull-request`) with this PR's fields in place, so it parses as GitHub's does.
fn pr_to_github(pr: &Pr, repo: &str) -> Value {
        static TEMPLATE: &str = include_str!("../tests/golden/github/cake/pulls-create-2.json");
        let mut v: Value = serde_json::from_str(TEMPLATE).expect("the recorded reply is JSON");
        let user = v["user"].clone();
        let login = |l: &str| {
            let mut u = user.clone();
            u["login"] = json!(l);
            u
        };
        let n = pr.number;
        v["id"] = json!(n);
        v["number"] = json!(n);
        v["node_id"] = json!(pr.handle);
        v["url"] = json!(format!("https://api.github.com/repos/{repo}/pulls/{n}"));
        v["html_url"] = json!(format!("https://github.com/{repo}/pull/{n}"));
        for (side, r) in [("head", &pr.head), ("base", &pr.base)] {
            v[side]["ref"] = json!(r);
            v[side]["label"] = json!(format!("{}:{r}", repo.split('/').next().unwrap_or("")));
            v[side]["sha"] = json!(if side == "head" {
                pr.head_sha.as_str()
            } else {
                ""
            });
        }
        v["title"] = json!(pr.title);
        v["body"] = if pr.body.is_empty() {
            Value::Null
        } else {
            json!(pr.body)
        };
        v["draft"] = json!(pr.draft);
        v["state"] = json!(pr.state);
        v["assignees"] = json!(pr.assignees.iter().map(|l| login(l)).collect::<Vec<_>>());
        v["requested_reviewers"] =
            json!(pr.reviewers.iter().map(|l| login(l)).collect::<Vec<_>>());
        v["labels"] = json!(
            pr.labels
                .iter()
                .map(|l| json!({ "id": 1, "node_id": "", "url": "", "name": l, "description": "", "color": "ededed", "default": false, "archived_at": null, "archived_by": null }))
                .collect::<Vec<_>>()
        );
    v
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
    /// head sha -> its check runs (name, status, conclusion); set with [`Fake::set_checks`]
    checks: std::collections::BTreeMap<String, Vec<(String, String, Option<String>)>>,
    /// merge-async requests: uuid -> the merge commit sha
    merges: Vec<(String, String)>,
    /// PR number -> (`mergeable`, `mergeable_state`); a PR not here is mergeable and clean
    merge_states: std::collections::BTreeMap<u64, (Option<bool>, String)>,
    /// PR number -> its reviews (reviewer login, state)
    reviews: std::collections::BTreeMap<u64, Vec<(String, String)>>,
    /// branch -> the status checks its rules require
    required: std::collections::BTreeMap<String, Vec<String>>,
}

/// Percent-decode a path segment or query value.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
    /// The check runs GitHub reports for a head commit: (name, status, conclusion).
    pub fn set_checks(&mut self, sha: &str, runs: &[(&str, &str, Option<&str>)]) {
        self.checks.insert(
            sha.to_string(),
            runs.iter()
                .map(|(n, s, c)| (n.to_string(), s.to_string(), c.map(str::to_string)))
                .collect(),
        );
    }

    /// What GitHub reports of PR `n`'s mergeability.
    pub fn set_mergeable(&mut self, n: u64, mergeable: Option<bool>, state: &str) {
        self.merge_states.insert(n, (mergeable, state.to_string()));
    }

    /// PR `n`'s reviews: (reviewer, state: APPROVED, CHANGES_REQUESTED, COMMENTED, …).
    pub fn set_reviews(&mut self, n: u64, reviews: &[(&str, &str)]) {
        self.reviews.insert(
            n,
            reviews
                .iter()
                .map(|(u, s)| (u.to_string(), s.to_string()))
                .collect(),
        );
    }

    /// The status checks the rules of `branch` require.
    pub fn set_required(&mut self, branch: &str, checks: &[&str]) {
        self.required.insert(
            branch.to_string(),
            checks.iter().map(|c| c.to_string()).collect(),
        );
    }

    /// Push a new commit to a PR's head (its checks start over: none).
    pub fn push_head(&mut self, number: u64, sha: &str) {
        if let Some(p) = self.prs.iter_mut().find(|p| p.number == number) {
            p.head_sha = sha.to_string();
        }
    }

    pub fn stacks(&self) -> &[Stack] {
        &self.stacks
    }
    pub fn prs(&self) -> &[Pr] {
        &self.prs
    }

    /// Add or remove the logins in `body[key]` on PR `n`'s list; answers the PR.
    #[allow(clippy::too_many_arguments)]
    fn edit_list(
        &mut self,
        repo: &str,
        n: &str,
        body: &Value,
        key: &str,
        list: impl Fn(&mut Pr) -> &mut Vec<String>,
        add: bool,
        status: u16,
    ) -> Result<(u16, Value)> {
        let n: u64 = n.parse()?;
        let Some(p) = self.prs.iter_mut().find(|p| p.number == n) else {
            return Ok(not_found(format!("no pull request {n}")));
        };
        let names: Vec<String> = body[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let l = list(p);
        if add {
            for x in names {
                if !l.contains(&x) {
                    l.push(x);
                }
            }
        } else {
            l.retain(|x| !names.contains(x));
        }
        Ok((status, pr_to_github(&p, repo)))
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
            let path = substitute_path(&r.path, &made)?;
            let (status, reply) = self.handle(&r.method, &path, body)?;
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
            .changes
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
            "open": s.changes.iter().any(|&n| pr(n).is_some_and(|p| p.state == "open")),
            "created_at": "1970-01-01T00:00:00Z",
            "pull_requests": s.changes.iter().filter_map(|&n| pr(n)).map(|p| json!({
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
                .map(|(_, v)| unescape(v))
        };
        // `page` and `per_page` of a list route (GitHub's default page is 30)
        let page_of = |mut list: Vec<Value>| -> Vec<Value> {
            let per: usize = param("per_page").and_then(|v| v.parse().ok()).unwrap_or(30);
            let page: usize = param("page").and_then(|v| v.parse().ok()).unwrap_or(1);
            list.drain(..(page.saturating_sub(1) * per).min(list.len()));
            list.truncate(per);
            list
        };
        let decoded: Vec<String> = route
            .trim_matches('/')
            .split('/')
            .map(unescape)
            .collect();
        let segs: Vec<&str> = decoded.iter().map(String::as_str).collect();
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
                let number = self.next_number();
                let pr = Pr {
                    number,
                    head,
                    base,
                    title: str_of("title").unwrap_or_default(),
                    body: str_of("body").unwrap_or_default(),
                    draft: body["draft"].as_bool().unwrap_or(false),
                    state: "open".into(),
                    handle: format!("PR_fakehub_{number}"),
                    assignees: vec![],
                    reviewers: vec![],
                    labels: vec![],
                    head_sha: format!("{number:040x}"),
                };
                let reply = pr_to_github(&pr, &repo);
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
                    .map(|p| pr_to_github(p, &repo))
                    .collect();
                Ok((200, json!(list)))
            }
            ("GET", ["pulls", n]) => {
                let n: u64 = n.parse()?;
                Ok(match self.prs.iter().find(|p| p.number == n) {
                    Some(p) => {
                        let mut v = pr_to_github(&p, &repo);
                        let (m, s) = self
                            .merge_states
                            .get(&n)
                            .cloned()
                            .unwrap_or((Some(true), "clean".into()));
                        v["mergeable"] = json!(m);
                        v["mergeable_state"] = json!(s);
                        (200, v)
                    }
                    None => not_found(format!("no pull request {n}")),
                })
            }
            // pulls/list-reviews: the user and state are what cake reads
            ("GET", ["pulls", n, "reviews"]) => {
                let n: u64 = n.parse()?;
                let list: Vec<Value> = self
                    .reviews
                    .get(&n)
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(i, (login, state))| {
                        json!({ "id": i + 1, "user": { "login": login }, "state": state })
                    })
                    .collect();
                Ok((200, json!(page_of(list))))
            }
            // repos/get-branch-rules: the required_status_checks rule of a branch (a branch name
            // may hold slashes)
            ("GET", ["rules", "branches", b @ ..]) => {
                let checks = self.required.get(&b.join("/")).cloned().unwrap_or_default();
                let rules: Vec<Value> = if checks.is_empty() {
                    vec![]
                } else {
                    vec![json!({
                        "type": "required_status_checks",
                        "parameters": {
                            "strict_required_status_checks_policy": false,
                            "required_status_checks": checks.iter().map(|c| json!({ "context": c })).collect::<Vec<_>>(),
                        },
                        "ruleset_source_type": "Repository", "ruleset_source": repo, "ruleset_id": 1,
                    })]
                };
                Ok((200, json!(page_of(rules))))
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
                Ok((200, pr_to_github(&self.prs[ix], &repo)))
            }
            // issues/add-assignees (201) and issues/remove-assignees (200): `assignees`, logins
            (m @ ("POST" | "DELETE"), ["issues", n, "assignees"]) => {
                let add = m == "POST";
                self.edit_list(
                    &repo,
                    n,
                    &body,
                    "assignees",
                    |p| &mut p.assignees,
                    add,
                    if add { 201 } else { 200 },
                )
            }
            // pulls/request-reviewers (201) and pulls/remove-requested-reviewers (200): `reviewers`
            (m @ ("POST" | "DELETE"), ["pulls", n, "requested_reviewers"]) => {
                let add = m == "POST";
                self.edit_list(
                    &repo,
                    n,
                    &body,
                    "reviewers",
                    |p| &mut p.reviewers,
                    add,
                    if add { 201 } else { 200 },
                )
            }
            // issues/set-labels (the `{"labels": [...]}` form; at least one) and remove-all-labels (204)
            ("PUT", ["issues", n, "labels"]) => {
                let n: u64 = n.parse()?;
                let Some(p) = self.prs.iter_mut().find(|p| p.number == n) else {
                    return Ok(not_found(format!("no issue {n}")));
                };
                let Some(list) = body["labels"].as_array().filter(|l| !l.is_empty()) else {
                    return Ok(invalid("labels: at least one label name"));
                };
                p.labels = list
                    .iter()
                    .filter_map(|l| l.as_str().map(str::to_string))
                    .collect();
                let reply: Vec<Value> = p.labels.iter().map(|l| json!({ "name": l })).collect();
                Ok((200, json!(reply)))
            }
            ("DELETE", ["issues", n, "labels"]) => {
                let n: u64 = n.parse()?;
                let Some(p) = self.prs.iter_mut().find(|p| p.number == n) else {
                    return Ok(not_found(format!("no issue {n}")));
                };
                p.labels.clear();
                Ok((204, Value::Null))
            }
            // GitHub's GraphQL answers 200 with `data` or `errors`. Two mutations are modelled (their
            // input is `pullRequestId`, golden graphql/pull-request-draft.graphql); any other
            // operation is an error that names it.
            ("POST", []) if route == "/graphql" => {
                let q = body["query"].as_str().unwrap_or("");
                let id = body["variables"]["id"].as_str().unwrap_or("");
                let draft = if q.contains("markPullRequestReadyForReview") {
                    false
                } else if q.contains("convertPullRequestToDraft") {
                    true
                } else {
                    let op = body["operationName"].as_str().unwrap_or("(none)");
                    return Ok((
                        200,
                        json!({ "errors": [{ "message": format!("fakehub: GraphQL operation {op} is not implemented") }] }),
                    ));
                };
                let Some(p) = self.prs.iter_mut().find(|p| p.handle == id) else {
                    return Ok((
                        200,
                        json!({ "errors": [{ "message": format!("Could not resolve to a node with the global id of '{id}'") }] }),
                    ));
                };
                p.draft = draft;
                let m = if draft {
                    "convertPullRequestToDraft"
                } else {
                    "markPullRequestReadyForReview"
                };
                Ok((
                    200,
                    json!({ "data": { m: { "pullRequest": { "isDraft": draft } } } }),
                ))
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
                    changes: nums,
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
                    .filter(|s| want.is_none_or(|n| s.changes.contains(&n)))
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
                    .changes
                    .last()
                    .expect("stacks are never empty");
                if let Err(why) = self.check_chain(&nums, Some(tail)) {
                    return Ok(invalid(why));
                }
                self.stacks[ix].changes.extend(nums);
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
            // a commit's check runs: the check-runs-list shape
            ("GET", ["commits", sha, "check-runs"]) => {
                let runs: Vec<Value> = self
                    .checks
                    .get(*sha)
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(i, (name, status, conclusion))| {
                        json!({
                            "id": i, "head_sha": sha, "node_id": "", "external_id": null, "url": "", "html_url": null, "details_url": null,
                            "status": status, "conclusion": conclusion, "started_at": null, "completed_at": null,
                            "output": { "title": null, "summary": null, "text": null, "annotations_count": 0, "annotations_url": "" },
                            "name": name, "check_suite": null, "app": null, "pull_requests": [],
                        })
                    })
                    .collect();
                // total_count is all of them; check_runs is the page asked for
                Ok((
                    200,
                    json!({ "total_count": runs.len(), "check_runs": page_of(runs) }),
                ))
            }
            // pulls/merge-async: 202 with a uuid; the merge happens (here: at once) when `sha`
            // is still the head. A stacked PR merges with the open PRs below it, bottom up.
            ("PUT", ["pulls", n, "merge-async"]) => {
                let n: u64 = n.parse()?;
                let Some(p) = self.prs.iter().find(|p| p.number == n).cloned() else {
                    return Ok(not_found(format!("no pull request {n}")));
                };
                if p.state != "open" || p.draft {
                    return Ok((
                        400,
                        json!({ "status": "failed", "details": { "message": "not open, or a draft" } }),
                    ));
                }
                let uuid = format!("fake-merge-{}", self.merges.len() + 1);
                if body["sha"].as_str().is_some_and(|s| s != p.head_sha) {
                    self.merges.push((uuid.clone(), String::new()));
                    return Ok((
                        202,
                        json!({ "status": "pending", "details": { "uuid": uuid } }),
                    ));
                }
                let below: Vec<u64> = self
                    .stacks
                    .iter()
                    .find(|s| s.changes.contains(&n))
                    .map(|s| {
                        s.changes
                            .iter()
                            .take_while(|&&x| x != n)
                            .copied()
                            .collect()
                    })
                    .unwrap_or_default();
                // GitHub bypasses rules only for the bottom-most unmerged PR of a stack (measured
                // 2026-10-29 on bdelanghe/home #864)
                let open_below = below
                    .iter()
                    .any(|m| self.prs.iter().any(|q| q.number == *m && q.state == "open"));
                if body["bypass_rules"] == true && open_below {
                    return Ok((
                        400,
                        json!({ "status": "failed", "details": { "message": "Rules can only be bypassed when merging the bottom-most unmerged pull request in the stack." } }),
                    ));
                }
                for m in below.iter().chain([n].iter()) {
                    if let Some(q) = self
                        .prs
                        .iter_mut()
                        .find(|q| q.number == *m && q.state == "open")
                    {
                        q.state = "closed".into();
                    }
                }
                // GitHub retargets the PR above onto the merged one's base
                let (head, base) = (p.head.clone(), p.base.clone());
                for q in self
                    .prs
                    .iter_mut()
                    .filter(|q| q.state == "open" && q.base == head)
                {
                    q.base = base.clone();
                }
                let sha = format!("{:040x}", 0xfeed0000u64 + n);
                self.merges.push((uuid.clone(), sha));
                Ok((
                    202,
                    json!({ "status": "pending", "details": { "uuid": uuid } }),
                ))
            }
            ("GET", ["pulls", _n, "merge-async", uuid]) => {
                Ok(match self.merges.iter().find(|(u, _)| u == uuid) {
                    None => not_found(format!("no merge request {uuid}")),
                    Some((_, sha)) if sha.is_empty() => (
                        200,
                        json!({ "status": "failed", "details": { "message": "the head moved since the request" } }),
                    ),
                    Some((_, sha)) => (
                        200,
                        json!({ "status": "merged", "details": { "message": "Pull request was merged.", "sha": sha } }),
                    ),
                })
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
            if self.stacks.iter().any(|s| s.changes.contains(&n)) {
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

/// The rules that require signed commits, from a `GET /repos/{o}/{r}/rules/branches/{branch}` reply
/// (parsed as the generated `repository-rule-detailed`): each one's ruleset (`ruleset_source`, or
/// its id). cake's slice commits are deterministic and unsigned (docs/signing.md), so a branch
/// with such a rule cannot take them.
pub fn signature_rules(reply: &Value) -> Result<Vec<String>> {
    let rules: Vec<generated::RepositoryRuleDetailed> = serde_json::from_value(reply.clone())
        .map_err(|e| anyhow::anyhow!("not a list of branch rules ({e}): {reply}"))?;
    Ok(rules
        .iter()
        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
        .filter(|r| r["type"] == "required_signatures")
        .map(|r| {
            r["ruleset_source"]
                .as_str()
                .map(str::to_string)
                .or_else(|| r["ruleset_id"].as_i64().map(|i| format!("ruleset {i}")))
                .unwrap_or_else(|| "a ruleset".into())
        })
        .collect())
}
