//! GitHub for cake. What `cake serve pr` sends (typed requests, built offline so `--dry-run` can
//! print them) and fakehub's state machine (what a GitHub that speaks only these routes does).
//!
//! GitHub facts this encodes (from Bobby's notes, endpoints from gh-stack, MIT): a native Stack is
//! `POST repos/{o}/{r}/stacks {"pull_requests":[bottom..top]}`, extended by `.../stacks/{n}/add`
//! and removed by `.../stacks/{n}/unstack`; stacks merge bottom-up only, so independent slices are
//! separate PRs on the base branch, not part of one stack. NOT yet checked against GitHub's
//! OpenAPI description (pinning it is waiting on approved sources).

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

/// The branch a slice's PR is opened from.
pub fn head_of(slice_id: &str) -> String {
    format!("cake/{slice_id}")
}

/// The requests that serve the cake's slices as PRs on `repo` (`owner/name`): one PR per slice in
/// order, each based on the PR below it (or the base branch), then one native Stack per chain of
/// two or more. The fridge is never a PR. A slice whose `base` is the base branch starts its own
/// chain.
pub fn plan_pr(cut: &Cut, repo: &str) -> Result<Vec<Request>> {
    let trunk = cut.meta.base.clone().unwrap_or_else(|| "main".to_string());
    let mut reqs = Vec::new();
    let mut stacks: Vec<Vec<&str>> = Vec::new();
    for (i, s) in cut.slices.iter().enumerate() {
        let parent: Option<&str> = match s.base.as_deref() {
            Some(b) if b == trunk || b == "main" => None,
            Some(b) => Some(b),
            None if i > 0 => Some(cut.slices[i - 1].id.as_str()),
            None => None,
        };
        let base = match parent {
            Some(p) => {
                if !cut.slices[..i].iter().any(|x| x.id == p) {
                    bail!("{}: base {p} is not an earlier slice", s.id);
                }
                head_of(p)
            }
            None => trunk.clone(),
        };
        reqs.push(Request {
            method: "POST".into(),
            path: format!("/repos/{repo}/pulls"),
            body: json!({
                "title": s.title,
                "body": s.body.clone().unwrap_or_default(),
                "head": head_of(&s.id),
                "base": base,
            }),
            slice: Some(s.id.clone()),
        });
        match parent {
            None => stacks.push(vec![s.id.as_str()]),
            Some(p) => {
                let Some(chain) = stacks.iter_mut().find(|c| c.last() == Some(&p)) else {
                    bail!(
                        "{}: stacks are linear; {p} already has a slice on top of it",
                        s.id
                    );
                };
                chain.push(s.id.as_str());
            }
        }
    }
    for chain in stacks.iter().filter(|c| c.len() >= 2) {
        reqs.push(Request {
            method: "POST".into(),
            path: format!("/repos/{repo}/stacks"),
            body: json!({ "pull_requests": chain.iter().map(|id| json!({"$pr": id})).collect::<Vec<_>>() }),
            slice: None,
        });
    }
    Ok(reqs)
}

/// Replace every `{"$pr": slice id}` in a stack body with the PR number made for that slice.
pub(crate) fn substitute(body: &mut Value, made: &[(String, u64)]) -> Result<()> {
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

#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub number: u64,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub number: u64,
    /// Bottom to top.
    pub pull_requests: Vec<u64>,
}

/// fakehub's state: PRs and Stacks, changed only by the routes `cake serve pr` uses.
#[derive(Debug, Default)]
pub struct Fake {
    prs: Vec<Pr>,
    stacks: Vec<Stack>,
    next_stack: u64,
}

impl Fake {
    pub fn stacks(&self) -> &[Stack] {
        &self.stacks
    }
    pub fn prs(&self) -> &[Pr] {
        &self.prs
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

    /// One request. Returns (status, JSON body); unknown routes are a 404 that names the route.
    pub fn handle(&mut self, method: &str, path: &str, body: Value) -> Result<(u16, Value)> {
        let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
        let rest: &[&str] = if segs.len() >= 3 && segs[0] == "repos" {
            &segs[3..]
        } else {
            &[]
        };
        match (method, rest) {
            ("POST", ["pulls"]) => {
                let s = |k: &str| {
                    body.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                let pr = Pr {
                    number: self.prs.len() as u64 + 1,
                    head: s("head"),
                    base: s("base"),
                    title: s("title"),
                    body: s("body"),
                };
                let n = pr.number;
                self.prs.push(pr);
                Ok((201, json!({ "number": n })))
            }
            ("POST", ["stacks"]) => {
                let nums = numbers(&body)?;
                if let Err(why) = self.check_chain(&nums, None) {
                    return Ok((422, json!({ "message": why })));
                }
                self.next_stack += 1;
                let number = self.next_stack;
                self.stacks.push(Stack {
                    number,
                    pull_requests: nums,
                });
                Ok((201, json!({ "number": number })))
            }
            ("POST", ["stacks", n, "add"]) => {
                let n: u64 = n.parse()?;
                let nums = numbers(&body)?;
                let Some(ix) = self.stacks.iter().position(|s| s.number == n) else {
                    return Ok((404, json!({ "message": format!("no stack {n}") })));
                };
                let tail = *self.stacks[ix]
                    .pull_requests
                    .last()
                    .expect("stacks are never empty");
                if let Err(why) = self.check_chain(&nums, Some(tail)) {
                    return Ok((422, json!({ "message": why })));
                }
                self.stacks[ix].pull_requests.extend(nums);
                Ok((200, json!({ "number": n })))
            }
            ("POST", ["stacks", n, "unstack"]) => {
                let n: u64 = n.parse()?;
                let before = self.stacks.len();
                self.stacks.retain(|s| s.number != n);
                if self.stacks.len() == before {
                    return Ok((404, json!({ "message": format!("no stack {n}") })));
                }
                Ok((200, json!({})))
            }
            // UNVERIFIED, fakehub-only: list the stacks so a human can see what was served.
            ("GET", ["stacks"]) => Ok((
                200,
                json!(
                    self.stacks
                        .iter()
                        .map(|s| json!({ "number": s.number, "pull_requests": s.pull_requests }))
                        .collect::<Vec<_>>()
                ),
            )),
            // UNVERIFIED shape: changelist's dev-token login calls `GET {api}/user` and needs a login.
            ("GET", []) if path == "/user" => Ok((200, json!({ "login": "fakehub", "id": 1 }))),
            _ => Ok((
                404,
                json!({ "message": format!("fakehub: no route for {method} {path}") }),
            )),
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
