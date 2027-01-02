//! GitHub for cake. What `cake serve pr` sends (typed requests, built offline so `--dry-run` can
//! print them) and fakehub's state machine (what a GitHub that speaks only these routes does).
//!
//! GitHub facts this encodes, checked against GitHub's published OpenAPI description
//! (github/rest-api-description c66e298, extract in `tests/golden/openapi/pulls-and-stacks.json`)
//! and against recorded real responses (`tests/golden/github/`):
//! - a PR is `POST /repos/{o}/{r}/pulls` (`head` and `base` required; `title`, `body`; never `draft`: every PR opens ready),
//!   retargeted or retitled by `PATCH /repos/{o}/{r}/pulls/{n}` (`base`, `title`, `body`, `state`),
//!   found by `GET /repos/{o}/{r}/pulls?head=owner:ref&state=open`;
//! - a native Stack is `POST /repos/{o}/{r}/stacks {"pull_requests":[bottom..top]}` (2 to 100 PR
//!   numbers, each PR's base the head of the one below), extended by `.../stacks/{n}/add` (from the
//!   current top upward), listed by `GET .../stacks?pull_request=N`; `.../stacks/{n}/unstack` takes
//!   no body and removes every unmerged PR (204 when none remain). Stacks merge bottom-up only, so
//!   independent slices are separate PRs on the base branch, not part of one stack.

pub mod bakehouse;
pub mod client;
pub mod git_data;
#[cfg(feature = "fake")]
pub mod fakehub;
#[cfg(feature = "hub")]
pub mod hub;
pub mod land;
pub mod phase;
pub mod proof;
pub mod read;
pub mod reserve;
pub mod shop;
// written by cake-gh-gen (prettyplease); rustfmt would make it differ from what the generator writes
#[rustfmt::skip]
pub mod generated;

use anyhow::{Result, bail};
use cake_core::{cut::Cut, qual::stack_line};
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

/// The branch a slice's PR is opened from: its `head`, else the plan's `branch` template, else
/// [`Cut::branch_of`] (`head_prefix` + id, else its qual's tag, `:` to `/`). [`Cut::parse`] refused
/// any slice of the plan it could not name, so only an id the plan does not hold falls back, to itself.
pub fn head_of(cut: &Cut, slice_id: &str) -> String {
    let Some((i, s)) = cut
        .slices
        .iter()
        .enumerate()
        .find(|(_, s)| s.id == slice_id)
    else {
        return cut.branch_of(slice_id).unwrap_or_else(|_| slice_id.to_string());
    };
    if let Some(h) = &s.head {
        return h.clone();
    }
    match &cut.meta.branch {
        Some(t) => t
            .replace("{n}", &(i + 1).to_string())
            .replace("{id}", slice_id)
            .replace("{slug}", &slug(s.outcome.as_deref().unwrap_or(slice_id))),
        None => cut.branch_of(slice_id).unwrap_or_else(|_| slice_id.to_string()),
    }
}

/// The first three words of `text`, lowercased, letters and digits only, joined by `-`.
pub fn slug(text: &str) -> String {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join("-")
}

/// The title people read: `<n>/<m> <outcome>` when the slice has an outcome.
pub fn reader_title(n: usize, m: usize, outcome: &str) -> String {
    format!("{n}/{m} {}", outcome.trim())
}

/// The PR one slice wants. The plan holds all of it; GitHub is its projection.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub slice: String,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    /// Hold the people the slice names back: no PR is a draft (an open PR is ready), and nobody is
    /// assigned or asked to review unless the PR's checks are passing right now. It starts set in
    /// every repository; `cake serve pr --update` and `ice --check` clear it for a slice whose open
    /// PR has green checks.
    pub defer_people: bool,
    /// The PR's checks are failing (Bobby 2026-12-12: "make sure nothing in failing is in alex
    /// review"): while people are held back, the ones the slice names come off the PR, and they are
    /// asked again once its checks pass. Anyone else asked stays. `cake serve pr --update` and
    /// `ice --check` set it for a slice whose open PR has a failed check.
    pub withdraw_people: bool,
    /// `None`: not managed (left as GitHub has it)
    pub assignees: Option<Vec<String>>,
    pub reviewers: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
    /// Position in its chain: `n` of `m`, and the branch of the slice above it.
    pub n: usize,
    pub m: usize,
    pub above: Option<String>,
    /// The full `record-id@commit-id` pairs for the quals used to derive the title and body.
    pub pins: Vec<String>,
    /// In a repository with typed words (`cake_core::words`): the squash commit's message, and the
    /// checked pull request the title and body are views of.
    pub commit: Option<String>,
    pub object: Option<Value>,
    /// There too: why the slice is held.
    pub held: Option<String>,
}

/// Every slice's PR in order, and the chains (indexes into `list`, bottom to top).
#[derive(Debug, Clone, PartialEq)]
pub struct Wants {
    pub list: Vec<Want>,
    pub chains: Vec<Vec<usize>>,
}

/// What every slice wants: each slice is based on the PR below it (or the base branch); a slice
/// whose `base` is the base branch starts its own chain. The fridge is never a PR. Titles and
/// bodies are the plan's; `cake serve pr` replaces them with the derived ones.
pub fn wants(cut: &Cut) -> Result<Wants> {
    // the branch a PR on the base goes into
    let branch = cut.trunk().to_string();
    let mut out = Vec::new();
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for (i, s) in cut.slices.iter().enumerate() {
        let parent: Option<&str> = match s.base.as_deref() {
            Some(b) if cut.is_trunk(b) => None,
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
        // a slice's branch is never a trunk: no pull request is opened from one, and nothing
        // that reads this plan goes on to push there
        let head = head_of(cut, &s.id);
        cake_core::trunk::refuse(&format!("slice {}", s.id), &head, &[branch.as_str()])?;
        out.push(Want {
            slice: s.id.clone(),
            head,
            base,
            title: s.title.clone(),
            body: s.body.clone().unwrap_or_default(),
            defer_people: true,
            withdraw_people: false,
            assignees: s.assignees.clone(),
            reviewers: s.reviewers.clone(),
            labels: s.labels.clone(),
            n: 1,
            m: 1,
            above: None,
            pins: vec![],
            commit: None,
            object: None,
            held: None,
        });
    }
    for c in &chains {
        for (k, &i) in c.iter().enumerate() {
            out[i].n = k + 1;
            out[i].m = c.len();
            out[i].above = c.get(k + 1).map(|&j| head_of(cut, &cut.slices[j].id));
        }
    }
    Ok(Wants { list: out, chains })
}

fn create_pr(repo: &str, w: &Want) -> Request {
    Request {
        method: "POST".into(),
        path: format!("/repos/{repo}/pulls"),
        body: {
            let mut b = json!({ "title": w.title, "body": w.body, "head": w.head, "base": w.base });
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
/// in order (with its assignees, reviewers and labels), then one native Stack per chain of two or
/// more.
pub fn plan_pr(cut: &Cut, repo: &str) -> Result<Vec<Request>> {
    plan_pr_with(&wants(cut)?, repo)
}

pub fn plan_pr_with(ws: &Wants, repo: &str) -> Result<Vec<Request>> {
    let mut reqs = Vec::new();
    for w in &ws.list {
        reqs.push(create_pr(repo, w));
        reqs.extend(state_requests(repo, w, None, &mut vec![]));
    }
    for chain in ws.chains.iter().filter(|c| c.len() >= 2) {
        let items = chain
            .iter()
            .map(|&i| json!({ "$pr": ws.list[i].slice }))
            .collect();
        reqs.push(create_stack(repo, items));
    }
    Ok(reqs)
}

/// `{pr:<slice>}` in a path stands for that slice's PR number until it exists.
fn pr_ref(w: &Want, have: Option<&Pr>) -> String {
    match have {
        Some(p) => p.number.to_string(),
        None => format!("{{pr:{}}}", w.slice),
    }
}

fn sorted(v: &[String]) -> Vec<String> {
    let mut v = v.to_vec();
    v.sort();
    v.dedup();
    v
}

/// The requests that make `have` (the open PR, or `None` for one about to be created) hold `w`'s
/// ready state, assignees, reviewers and labels; each difference is pushed to `diffs`.
fn state_requests(
    repo: &str,
    w: &Want,
    have: Option<&Pr>,
    diffs: &mut Vec<Difference>,
) -> Vec<Request> {
    let n = pr_ref(w, have);
    let empty = Pr {
        number: 0,
        head: w.head.clone(),
        base: w.base.clone(),
        title: w.title.clone(),
        body: w.body.clone(),
        draft: false,
        state: "open".into(),
        node_id: String::new(),
        assignees: vec![],
        reviewers: vec![],
        labels: vec![],
        head_sha: String::new(),
    };
    let p = have.unwrap_or(&empty);
    let mut reqs = vec![];
    let mut differ = |field: &str, github: Value, cake: Value| {
        if have.is_some() {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                pr: Some(p.number),
                field: field.into(),
                github,
                cake,
            });
        }
    };
    let req = |method: &str, path: String, body: Value| Request {
        method: method.into(),
        path,
        body,
        // the slice it serves (a `--only` serve keeps it); its reply is the PR, or GraphQL data
        slice: Some(w.slice.clone()),
    };
    // every PR cake serves is ready for review; a draft left by an earlier cake is marked ready.
    // draft -> ready has no REST field: GitHub's GraphQL mutation, by the PR's node id
    if p.draft {
        differ("draft", json!(true), json!(false));
        let m = "markPullRequestReadyForReview";
        reqs.push(req(
            "POST",
            "/graphql".into(),
            json!({
                "query": format!("mutation($id: ID!) {{ {m}(input: {{pullRequestId: $id}}) {{ pullRequest {{ isDraft }} }} }}"),
                "variables": { "id": p.node_id },
            }),
        ));
    }
    // a slice held back (`defer_people`) needs nobody yet: the people it names are asked once its
    // checks pass, and the people already asked stay. Only an empty list, which says remove them, acts.
    // A held slice whose checks fail (`withdraw_people`) takes the people it names off the PR, and
    // leaves anyone else GitHub has: nobody the cake asked stays asked on a red PR.
    fn named(people: &Option<Vec<String>>, w: &Want, got: &[String]) -> Option<Vec<String>> {
        let l = people.as_ref()?;
        if !w.defer_people || l.is_empty() {
            Some(l.clone())
        } else if w.withdraw_people {
            Some(got.iter().filter(|g| !l.contains(g)).cloned().collect())
        } else {
            None
        }
    }
    if let Some(want) = named(&w.assignees, w, &p.assignees) {
        let (want, got) = (sorted(&want), sorted(&p.assignees));
        if want != got {
            differ("assignees", json!(got), json!(want));
            let add: Vec<&String> = want.iter().filter(|a| !got.contains(a)).collect();
            let del: Vec<&String> = got.iter().filter(|a| !want.contains(a)).collect();
            if !add.is_empty() {
                reqs.push(req(
                    "POST",
                    format!("/repos/{repo}/issues/{n}/assignees"),
                    json!({ "assignees": add }),
                ));
            }
            if !del.is_empty() {
                reqs.push(req(
                    "DELETE",
                    format!("/repos/{repo}/issues/{n}/assignees"),
                    json!({ "assignees": del }),
                ));
            }
        }
    }
    if let Some(want) = named(&w.reviewers, w, &p.reviewers) {
        let (want, got) = (sorted(&want), sorted(&p.reviewers));
        if want != got {
            differ("reviewers", json!(got), json!(want));
            let add: Vec<&String> = want.iter().filter(|a| !got.contains(a)).collect();
            let del: Vec<&String> = got.iter().filter(|a| !want.contains(a)).collect();
            if !add.is_empty() {
                reqs.push(req(
                    "POST",
                    format!("/repos/{repo}/pulls/{n}/requested_reviewers"),
                    json!({ "reviewers": add }),
                ));
            }
            if !del.is_empty() {
                reqs.push(req(
                    "DELETE",
                    format!("/repos/{repo}/pulls/{n}/requested_reviewers"),
                    json!({ "reviewers": del }),
                ));
            }
        }
    }
    // every PR cake serves carries the `cake` label, so what cake cut can be found and checked (Bobby,
    // 2026-12-10): a plan that names labels gets them plus `cake`; one that names none keeps GitHub's
    // and adds `cake`. Set replaces them all, and the list is never empty, so set is always the request.
    let want = with_cake(w.labels.as_ref().unwrap_or(&p.labels));
    let got = sorted(&p.labels);
    if want != got {
        differ("labels", json!(got), json!(want));
        reqs.push(req(
            "PUT",
            format!("/repos/{repo}/issues/{n}/labels"),
            json!({ "labels": want }),
        ));
    }
    reqs
}

/// The label on every PR cake serves.
pub const CAKE_LABEL: &str = "cake";

/// `labels`, sorted, with [`CAKE_LABEL`] among them.
pub fn with_cake(labels: &[String]) -> Vec<String> {
    let mut l = labels.to_vec();
    l.push(CAKE_LABEL.into());
    sorted(&l)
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
/// they settle (a draft left by an earlier cake is marked ready through GraphQL, the one thing REST cannot set).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Update {
    pub requests: Vec<Request>,
    pub differences: Vec<Difference>,
    /// each stack the requests take apart, with the pull requests in it: what the signer is shown
    pub unstacked: Vec<Unstacked>,
}

/// A stack the requests take apart.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unstacked {
    pub stack: u64,
    /// every pull request in it, bottom to top
    pub members: Vec<u64>,
    /// the members that are not a pull request the plan serves (a second open PR from a plan
    /// branch is one): they leave the stack too
    pub outside: Vec<u64>,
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
    let (ws, chains) = (&wants.list, &wants.chains);
    let mut reqs = Vec::new();
    let mut diffs = Vec::new();
    // slice -> its PR's number, when one is open
    let mut number: Vec<Option<u64>> = Vec::new();
    for w in ws {
        let Some(p) = open_pr(open, &w.head) else {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                pr: None,
                field: "pr".into(),
                github: Value::Null,
                cake: json!(format!("{} into {}", w.head, w.base)),
            });
            reqs.push(create_pr(repo, w));
            reqs.extend(state_requests(repo, w, None, &mut diffs));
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
            // a person's ticks are theirs: alone, they are not a difference
            if field == "body" && w.commit.is_some() && plain(github) == cake.trim_end() {
                continue;
            }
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
        if !patch.is_empty() {
            reqs.push(Request {
                method: "PATCH".into(),
                path: format!("/repos/{repo}/pulls/{}", p.number),
                body: Value::Object(patch),
                slice: Some(w.slice.clone()),
            });
        }
        reqs.extend(state_requests(repo, w, Some(p), &mut diffs));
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
    // GitHub refuses a base change on a stacked pull request ("Cannot change the base branch because
    // the pull request is part of a stack."), so such a stack comes apart before any PATCH
    let rebased: Vec<u64> = diffs
        .iter()
        .filter(|d| d.field == "base")
        .filter_map(|d| d.pr)
        .collect();
    let mut apart: Vec<u64> = stacks
        .iter()
        .filter(|s| s.pull_requests.iter().any(|n| rebased.contains(n)))
        .map(|s| s.number)
        .collect();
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
        let moved = apart.contains(&s.number);
        if have == want && !moved {
            continue;
        }
        diffs.push(Difference {
            slice: None,
            pr: Some(s.number),
            field: "stack".into(),
            github: json!(have),
            cake: json!(want),
        });
        if want.starts_with(&have) && !moved {
            reqs.push(Request {
                method: "POST".into(),
                path: format!("/repos/{repo}/stacks/{}/add", s.number),
                body: json!({ "pull_requests": want[have.len()..] }),
                slice: None,
            });
        } else {
            if !moved {
                apart.push(s.number);
            }
            reqs.push(create_stack(repo, want));
        }
    }
    let mut requests: Vec<Request> = apart
        .iter()
        .map(|n| Request {
            method: "POST".into(),
            path: format!("/repos/{repo}/stacks/{n}/unstack"),
            body: Value::Null,
            slice: None,
        })
        .collect();
    requests.extend(reqs);
    let unstacked = apart
        .iter()
        .filter_map(|n| stacks.iter().find(|s| s.number == *n))
        .map(|s| Unstacked {
            stack: s.number,
            members: s.pull_requests.clone(),
            outside: s
                .pull_requests
                .iter()
                .copied()
                // inside only if it is a number the plan itself uses (`number`, one per slice): a
                // second open PR from the same branch is not, though it is on a plan branch
                .filter(|m| !number.contains(&Some(*m)))
                .collect(),
        })
        .collect();
    Ok(Update {
        requests,
        differences: diffs,
        unstacked,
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

/// A live body as cake would have derived it: no app footer, no ticks, plain line ends.
fn plain(body: &str) -> String {
    let b = app_footer(body).0.replace("\r\n", "\n");
    b.replace("[x] ", "[ ] ").replace("[X] ", "[ ] ").trim_end().to_string()
}

/// Which of `p`'s title and description say something `w` does not. A tick is no difference, and nor is
/// which pull requests the stack line names: they change as the stack lands.
pub fn hand_edits(w: &Want, p: &Pr) -> Vec<&'static str> {
    let text = |b: &str| {
        let mut b = plain(b);
        if let Some(line) = stack_line_range(&b).filter(|l| is_stack_line(&b[l.clone()])) {
            b.replace_range(line, "Stack");
        }
        b
    };
    let title = (p.title != w.title).then_some("title");
    let body = (text(&p.body) != text(&w.body)).then_some("description");
    title.into_iter().chain(body).collect()
}

/// `line` is exactly what [`stack_line`] writes, with any numbers and branch names. A name has no space,
/// so no other words fit.
fn is_stack_line(line: &str) -> bool {
    let link = |s: &str| {
        let number = s.strip_prefix('#').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let name = s.strip_prefix('`').and_then(|s| s.strip_suffix('`'));
        number || name.is_some_and(|n| !n.is_empty() && !n.contains(|c: char| c == '`' || c.is_whitespace()))
    };
    let Some(on) = line.strip_prefix("Stack: on ").and_then(|l| l.strip_suffix('.')) else {
        return false;
    };
    match on.split_once(", under ") {
        Some((into, above)) => link(into) && link(above),
        None => link(on),
    }
}

fn stack_line_range(body: &str) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    for line in app_footer(body).0.split_inclusive('\n') {
        if line.starts_with("Stack: ") {
            let text = line.strip_suffix('\n').unwrap_or(line);
            let text = text.strip_suffix('\r').unwrap_or(text);
            return Some(start..start + text.len());
        }
        start += line.len();
    }
    None
}

fn open_pr<'a>(open: &'a [Pr], head: &str) -> Option<&'a Pr> {
    open.iter().find(|p| p.head == head && p.state == "open")
}

/// Render the planned position before comparing the body with GitHub's. Branches outside the
/// cut, including its trunk, have no number here.
pub fn render_stack_lines(wants: &mut Wants, open: &[Pr], keep_live: bool) {
    for chain in &wants.chains {
        let numbers: Vec<_> = chain
            .iter()
            .filter_map(|&i| {
                let w = &wants.list[i];
                Some((w.head.clone(), open_pr(open, &w.head)?.number))
            })
            .collect();
        for &i in chain {
            let w = &mut wants.list[i];
            let Some(range) = stack_line_range(&w.body) else {
                continue;
            };
            let live_line = open_pr(open, &w.head)
                .and_then(|p| stack_line_range(&p.body).map(|range| &p.body[range]));
            let number = |branch: &str| {
                let (_, n) = numbers.iter().find(|(head, _)| head == branch)?;
                // A signed order serves each slice against its own exact request hash. A PR
                // its earlier slice just created must not change a later slice's request.
                if keep_live {
                    let live_line = live_line?;
                    let link = format!("#{n}");
                    if branch == w.base {
                        let into = live_line.strip_prefix("Stack: on ")?;
                        (into
                            .split_once(',')
                            .map_or(into.trim_end_matches('.'), |(base, _)| base)
                            == link)
                            .then_some(*n)
                    } else {
                        live_line
                            .ends_with(&format!(", under {link}."))
                            .then_some(*n)
                    }
                } else {
                    Some(*n)
                }
            };
            let line = stack_line(&w.base, w.above.as_deref(), &number);
            w.body.replace_range(range, &line);
        }
    }
}

/// Put the link edits in the request plan so its hash covers their targets and bodies. They run
/// after creation, when the same slice references used by native stacks can be resolved.
pub fn stack_line_updates(
    wants: &Wants,
    repo: &str,
    open: &[Pr],
    requests: &[Request],
) -> Vec<Request> {
    let pulls = format!("/repos/{repo}/pulls");
    let creates = |w: &Want| {
        requests.iter().find(|r| {
            r.path == pulls && r.method == "POST" && r.slice.as_deref() == Some(w.slice.as_str())
        })
    };
    let mut updates = vec![];
    for chain in &wants.chains {
        let members: Vec<_> = chain.iter().map(|&i| &wants.list[i]).collect();
        let known: Vec<_> = members.iter().map(|w| open_pr(open, &w.head)).collect();
        let created: Vec<_> = members.iter().map(|w| creates(w)).collect();
        if created.iter().all(Option::is_none)
            || known
                .iter()
                .zip(&created)
                .any(|(p, r)| p.is_none() && r.is_none())
        {
            continue;
        }
        for (i, w) in members.iter().enumerate() {
            let below = i.checked_sub(1);
            let above = (i + 1 < members.len()).then_some(i + 1);
            let neighbors = [below, above];
            if !neighbors.iter().flatten().any(|&j| created[j].is_some()) {
                continue;
            }

            let path = format!("{pulls}/{}", pr_ref(w, known[i]));
            let body = created[i]
                .or_else(|| {
                    requests
                        .iter()
                        .find(|r| r.path == path && r.method == "PATCH")
                })
                .and_then(|r| r.body["body"].as_str())
                .or_else(|| known[i].map(|p| p.body.as_str()));
            let Some(body) = body.filter(|b| stack_line_range(b).is_some()) else {
                continue;
            };
            let numbers: serde_json::Map<String, Value> = neighbors
                .into_iter()
                .flatten()
                .map(|j| {
                    let member = members[j];
                    let number = match known[j] {
                        Some(p) => json!(p.number),
                        None => json!({"$pr": member.slice}),
                    };
                    (member.head.clone(), number)
                })
                .collect();
            updates.push(Request {
                method: "PATCH".into(),
                path,
                body: json!({"$stack_line": {
                    "body": body, "into": w.base, "above": w.above, "numbers": numbers
                }}),
                slice: None,
            });
        }
    }
    updates
}

/// A JSON array of GitHub objects, or an array of such arrays (one recorded reply per lookup,
/// joined): flattened, in order.
pub fn flatten(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().flat_map(flatten).collect(),
        v => vec![v],
    }
}

/// Resolve the PR numbers used by native stacks and deferred Stack-line edits in a request body.
pub fn substitute(body: &mut Value, made: &[(String, u64)]) -> Result<()> {
    fn resolve(item: &mut Value, made: &[(String, u64)]) -> Result<()> {
        if let Some(id) = item.get("$pr").and_then(Value::as_str) {
            let Some((_, n)) = made.iter().find(|(s, _)| s == id) else {
                bail!("stack refers to {id}, which has no PR yet");
            };
            *item = json!(n);
        }
        Ok(())
    }

    if let Some(list) = body.get_mut("pull_requests").and_then(Value::as_array_mut) {
        for item in list {
            resolve(item, made)?;
        }
    }
    if let Some(edit) = body.get_mut("$stack_line") {
        if let Some(numbers) = edit["numbers"].as_object_mut() {
            for number in numbers.values_mut() {
                resolve(number, made)?;
            }
        }
        let mut text = edit["body"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("a Stack line edit needs the original PR body"))?
            .to_string();
        let range = stack_line_range(&text)
            .ok_or_else(|| anyhow::anyhow!("a Stack line edit needs an existing Stack line"))?;
        let into = edit["into"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("a Stack line edit needs a base branch"))?;
        let line = stack_line(into, edit["above"].as_str(), &|branch| {
            edit["numbers"][branch].as_u64()
        });
        text.replace_range(range, &line);
        *body = json!({"body": text});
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
    /// for the GraphQL draft/ready mutations
    pub node_id: String,
    /// logins
    pub assignees: Vec<String>,
    /// requested reviewers' logins (a reviewer who has already reviewed is no longer requested)
    pub reviewers: Vec<String>,
    /// label names
    pub labels: Vec<String>,
    /// the head commit (what a merge must still find there)
    pub head_sha: String,
}

impl Pr {
    /// One element of `GET /repos/{o}/{r}/pulls`, or the reply to a create, get or update: parsed
    /// as the generated `pull-request-simple` (every reply that carries a PR is a superset of it).
    pub fn from_github(v: &Value) -> Result<Pr> {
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
            node_id: p.node_id,
            assignees: p.assignees.into_iter().map(|u| u.login).collect(),
            reviewers: p.requested_reviewers.into_iter().map(|u| u.login).collect(),
            labels: p.labels.into_iter().map(|l| l.name).collect(),
            head_sha: p.head.sha,
        })
    }

    /// The reply fakehub gives: a real recorded reply (`tests/golden/github/cake/pulls-create-2.json`,
    /// a `pull-request`) with this PR's fields in place, so it parses as GitHub's does.
    fn to_github(&self, repo: &str) -> Value {
        static TEMPLATE: &str = include_str!("../tests/golden/github/cake/pulls-create-2.json");
        let mut v: Value = serde_json::from_str(TEMPLATE).expect("the recorded reply is JSON");
        let user = v["user"].clone();
        let login = |l: &str| {
            let mut u = user.clone();
            u["login"] = json!(l);
            u
        };
        let n = self.number;
        v["id"] = json!(n);
        v["number"] = json!(n);
        v["node_id"] = json!(self.node_id);
        v["url"] = json!(format!("https://api.github.com/repos/{repo}/pulls/{n}"));
        v["html_url"] = json!(format!("https://github.com/{repo}/pull/{n}"));
        for (side, r) in [("head", &self.head), ("base", &self.base)] {
            v[side]["ref"] = json!(r);
            v[side]["label"] = json!(format!("{}:{r}", repo.split('/').next().unwrap_or("")));
            v[side]["sha"] = json!(if side == "head" {
                self.head_sha.as_str()
            } else {
                ""
            });
        }
        v["title"] = json!(self.title);
        v["body"] = if self.body.is_empty() {
            Value::Null
        } else {
            json!(self.body)
        };
        v["draft"] = json!(self.draft);
        v["state"] = json!(self.state);
        v["assignees"] = json!(self.assignees.iter().map(|l| login(l)).collect::<Vec<_>>());
        v["requested_reviewers"] =
            json!(self.reviewers.iter().map(|l| login(l)).collect::<Vec<_>>());
        v["labels"] = json!(
            self.labels
                .iter()
                .map(|l| json!({ "id": 1, "node_id": "", "url": "", "name": l, "description": "", "color": "ededed", "default": false, "archived_at": null, "archived_by": null }))
                .collect::<Vec<_>>()
        );
        v
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub number: u64,
    /// Bottom to top.
    pub pull_requests: Vec<u64>,
}

impl Stack {
    /// One element of `GET /repos/{o}/{r}/stacks` or a stack reply: parsed as the generated
    /// `pull-request-stack-minimal`.
    pub fn from_github(v: &Value) -> Result<Stack> {
        let s: generated::PullRequestStackMinimal = serde_json::from_value(v.clone())
            .map_err(|e| anyhow::anyhow!("not a stack ({e}): {v}"))?;
        Ok(Stack {
            number: s.number as u64,
            pull_requests: s.pull_requests.iter().map(|p| p.number as u64).collect(),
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
    /// repository -> its git data: refs (full name -> commit) and commits (id -> tree, parents)
    git: std::collections::BTreeMap<String, FakeGit>,
}

/// One repository's git data in [`Fake`]: what the git-data routes and `updateRefs` read and move.
#[derive(Debug, Default)]
struct FakeGit {
    refs: std::collections::BTreeMap<String, String>,
    commits: std::collections::BTreeMap<String, (String, Vec<String>)>,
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
    /// A commit `repo` has (as a push would have put it there): its id, tree and parents.
    pub fn put_commit(&mut self, repo: &str, sha: &str, tree: &str, parents: &[&str]) {
        self.git.entry(repo.to_string()).or_default().commits.insert(
            sha.to_string(),
            (tree.to_string(), parents.iter().map(|p| p.to_string()).collect()),
        );
    }

    /// Point `name` (a full ref name) of `repo` at `sha`.
    pub fn set_ref(&mut self, repo: &str, name: &str, sha: &str) {
        self.git.entry(repo.to_string()).or_default().refs.insert(name.to_string(), sha.to_string());
    }

    /// The commit `name` of `repo` names, if any.
    pub fn ref_of(&self, repo: &str, name: &str) -> Option<String> {
        self.git.get(repo)?.refs.get(name).cloned()
    }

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
        Ok((status, p.to_github(repo)))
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
                    node_id: format!("PR_fakehub_{number}"),
                    assignees: vec![],
                    reviewers: vec![],
                    labels: vec![],
                    head_sha: format!("{number:040x}"),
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
                    Some(p) => {
                        let mut v = p.to_github(&repo);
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
                // GitHub, 2026-12-02: a 422 in these words
                if str_of("base").is_some_and(|b| b != self.prs[ix].base)
                    && self.stacks.iter().any(|s| s.pull_requests.contains(&n))
                {
                    return Ok(invalid(
                        "Cannot change the base branch because the pull request is part of a stack.",
                    ));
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
            ("POST", []) if route == "/graphql" && body["query"].as_str().unwrap_or("").contains("updateRefs") => {
                // updateRefs (input repositoryId, refUpdates [{name, beforeOid, afterOid, force}]):
                // all or nothing; a ref that is not at its beforeOid refuses the whole mutation
                let v = &body["variables"];
                let id = v["repositoryId"].as_str().unwrap_or("");
                let Some(repo) = self.git.keys().find(|r| format!("R_fakehub_{r}") == id).cloned() else {
                    return Ok((200, json!({ "errors": [{ "message": format!("Could not resolve to a node with the global id of '{id}'") }] })));
                };
                let ups = v["refUpdates"].as_array().cloned().unwrap_or_default();
                let g = self.git.entry(repo).or_default();
                for u in &ups {
                    let (name, before, after) = (
                        u["name"].as_str().unwrap_or(""),
                        u["beforeOid"].as_str().unwrap_or(""),
                        u["afterOid"].as_str().unwrap_or(""),
                    );
                    if g.refs.get(name).map(String::as_str) != Some(before) {
                        return Ok((200, json!({ "data": { "updateRefs": null }, "errors": [{ "message": format!("{name} is not at {before}") }] })));
                    }
                    if !g.commits.contains_key(after) {
                        return Ok((200, json!({ "data": { "updateRefs": null }, "errors": [{ "message": format!("no commit {after}") }] })));
                    }
                }
                for u in &ups {
                    g.refs.insert(
                        u["name"].as_str().unwrap_or("").to_string(),
                        u["afterOid"].as_str().unwrap_or("").to_string(),
                    );
                }
                Ok((200, json!({ "data": { "updateRefs": { "clientMutationId": null } } })))
            }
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
                let Some(p) = self.prs.iter_mut().find(|p| p.node_id == id) else {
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
                    .find(|s| s.pull_requests.contains(&n))
                    .map(|s| {
                        s.pull_requests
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
            // git data (a repository with no git data here is not found)
            ("GET", []) if !repo.is_empty() && self.git.contains_key(&repo) => Ok((
                200,
                json!({ "full_name": repo, "default_branch": "main", "node_id": format!("R_fakehub_{repo}") }),
            )),
            ("GET", ["git", "ref", r @ ..]) if self.git.contains_key(&repo) => {
                let name = format!("refs/{}", r.join("/"));
                Ok(match self.git[&repo].refs.get(&name) {
                    Some(sha) => (200, json!({ "ref": name, "object": { "sha": sha, "type": "commit" } })),
                    None => not_found("Not Found"),
                })
            }
            ("GET", ["git", "matching-refs", r @ ..]) if self.git.contains_key(&repo) => {
                let prefix = format!("refs/{}", r.join("/"));
                let refs: Vec<_> = self.git[&repo]
                    .refs
                    .iter()
                    .filter(|(name, _)| name.starts_with(&prefix))
                    .map(|(name, sha)| json!({ "ref": name, "object": { "sha": sha, "type": "commit" } }))
                    .collect();
                Ok((200, json!(refs)))
            }
            ("GET", ["git", "commits", sha]) if self.git.contains_key(&repo) => {
                Ok(match self.git[&repo].commits.get(*sha) {
                    Some((tree, parents)) => (
                        200,
                        json!({ "sha": sha, "tree": { "sha": tree }, "parents": parents.iter().map(|p| json!({ "sha": p })).collect::<Vec<_>>() }),
                    ),
                    None => not_found("Not Found"),
                })
            }
            ("POST", ["git", "commits"]) if self.git.contains_key(&repo) => {
                let person = |k: &str| git_data::Person {
                    name: body[k]["name"].as_str().unwrap_or("").into(),
                    email: body[k]["email"].as_str().unwrap_or("").into(),
                    date: body[k]["date"].as_str().unwrap_or("").into(),
                };
                let parents: Vec<String> = body["parents"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let parts = git_data::CommitParts {
                    tree: str_of("tree").unwrap_or_default(),
                    parents: parents.clone(),
                    author: person("author"),
                    committer: person("committer"),
                    message: str_of("message").unwrap_or_default(),
                    signed: false,
                    other_headers: vec![],
                };
                let sha = match git_data::commit_id(&parts) {
                    Ok(s) => s,
                    Err(e) => return Ok(invalid(format!("{e:#}"))),
                };
                let g = self.git.get_mut(&repo).expect("checked");
                if let Some(p) = parents.iter().find(|p| !g.commits.contains_key(*p)) {
                    return Ok(invalid(format!("Parent SHA {p} does not exist")));
                }
                g.commits.insert(sha.clone(), (parts.tree.clone(), parents));
                Ok((
                    201,
                    json!({ "sha": sha, "tree": { "sha": parts.tree }, "verification": { "verified": false, "reason": "unsigned" } }),
                ))
            }
            ("POST", ["git", "refs"]) if self.git.contains_key(&repo) => {
                let (Some(name), Some(sha)) = (str_of("ref"), str_of("sha")) else {
                    return Ok(invalid("ref and sha are required"));
                };
                let g = self.git.get_mut(&repo).expect("checked");
                if g.refs.contains_key(&name) {
                    return Ok(invalid("Reference already exists"));
                }
                if !g.commits.contains_key(&sha) {
                    return Ok(invalid("Object does not exist"));
                }
                g.refs.insert(name.clone(), sha.clone());
                Ok((201, json!({ "ref": name, "object": { "sha": sha, "type": "commit" } })))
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
