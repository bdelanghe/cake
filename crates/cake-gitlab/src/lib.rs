//! GitLab as a `cake_forge::Forge`, over REST v4. cake holds no credential: it sends unauthenticated
//! requests to a proxy (`--gitlab-api URL`, else `CAKE_GITLAB_API`; the instance root, to which
//! `/api/v4` is added) that holds the token and adds it.
//!
//! How cake's vocabulary maps:
//! - a change request is a merge request, numbered by its `iid`; the project is the URL-encoded
//!   `group/project` path;
//! - draft state is the `Draft:` title prefix (the API has no field to set it): a change request's
//!   title here is the title without the prefix;
//! - checks are the jobs of the commit's latest pipeline (`allow_failure` jobs are not required);
//! - review state is the merge request's approvals (GitLab has no "changes requested" state);
//! - assignees and reviewers are set with quick actions in a note (`/assign @user`), because the
//!   API takes user ids and cake names logins.
//!
//! What GitLab cannot do, said as `cake_forge::Unsupported`: native stacks (a chain is kept by each
//! merge request's target branch), merging past branch rules (`bypass_rules`), and a signed-commit
//! check when the project's push rule cannot be read. A merge is synchronous here (GitLab has no
//! asynchronous merge call).

use anyhow::{Result, bail};
use cake_forge::proxy;
use cake_forge::{
    BranchLookup, BranchTip, Capabilities, ChangeRequest, CheckRun, CheckStatus, Checks, Forge,
    Merge, MergeOutcome, MergeView, Op, Plan, PlanStep, Records, Ref, SliceStatus, Snapshot,
    Unsupported,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The environment variable that says where the GitLab-shaped proxy is.
pub const API_ENV: &str = "CAKE_GITLAB_API";

const NAME: &str = "GitLab";

/// One REST request, relative to `/api/v4`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Value,
    /// the slice it serves; its create reply's `iid` is the slice's number
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
}

/// Percent-encode everything but unreserved characters (a project path is one segment).
pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn project(repo: &str) -> String {
    format!("/projects/{}", enc(repo))
}

/// The title without a `Draft:` marker, and whether it had one.
pub fn strip_draft(title: &str) -> (bool, String) {
    let t = title.trim();
    let lower = t.to_ascii_lowercase();
    for p in ["draft:", "[draft]", "(draft)"] {
        if lower.starts_with(p) {
            return (true, t[p.len()..].trim_start().to_string());
        }
    }
    (false, t.to_string())
}

fn with_draft(title: &str, draft: bool) -> String {
    if draft {
        format!("Draft: {title}")
    } else {
        title.to_string()
    }
}

/// A merge request (a list element, or the reply to a create, get or update) as cake's own type.
pub fn change_from(v: &Value) -> Result<ChangeRequest> {
    let Some(number) = v["iid"].as_u64() else {
        bail!("not a merge request (no iid): {v}");
    };
    let strs = |k: &str, f: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| {
                if f.is_empty() {
                    x.as_str().map(String::from)
                } else {
                    x[f].as_str().map(String::from)
                }
            })
            .collect()
    };
    let (prefixed, bare) = strip_draft(v["title"].as_str().unwrap_or(""));
    Ok(ChangeRequest {
        number,
        head: v["source_branch"].as_str().unwrap_or("").into(),
        base: v["target_branch"].as_str().unwrap_or("").into(),
        title: bare.clone(),
        body: v["description"].as_str().unwrap_or("").into(),
        draft: v["draft"].as_bool().unwrap_or(prefixed),
        state: match v["state"].as_str().unwrap_or("") {
            "opened" => "open".into(),
            s => s.into(),
        },
        handle: bare,
        assignees: strs("assignees", "username"),
        reviewers: strs("reviewers", "username"),
        labels: strs("labels", ""),
        head_sha: v["sha"].as_str().unwrap_or("").into(),
    })
}

/// A pipeline job as a check run: (status, conclusion) in cake's terms.
pub fn job_run(j: &Value) -> CheckRun {
    let allow_failure = j["allow_failure"].as_bool().unwrap_or(false);
    let (status, conclusion) = match j["status"].as_str().unwrap_or("") {
        "success" => ("completed", "success"),
        "failed" if allow_failure => ("completed", "neutral"),
        "failed" => ("completed", "failure"),
        "canceled" | "canceling" => ("completed", "cancelled"),
        "skipped" => ("completed", "skipped"),
        // a manual job is not running and not failing
        "manual" => ("completed", "neutral"),
        _ => ("in_progress", ""),
    };
    CheckRun {
        name: j["name"].as_str().unwrap_or("").into(),
        status: status.into(),
        conclusion: conclusion.into(),
        url: j["web_url"].as_str().unwrap_or("").into(),
    }
}

fn placeholder(r: &Ref) -> String {
    match r {
        Ref::Number(n) => n.to_string(),
        Ref::Slice(s) => format!("{{mr:{s}}}"),
    }
}

fn substitute(path: &str, made: &[(String, u64)]) -> Result<String> {
    let mut out = path.to_string();
    while let Some(i) = out.find("{mr:") {
        let j = out[i..]
            .find('}')
            .map(|j| i + j)
            .ok_or_else(|| anyhow::anyhow!("{path}: unclosed {{mr:"))?;
        let id = &out[i + 4..j];
        let Some((_, n)) = made.iter().find(|(s, _)| s == id) else {
            bail!("{path} refers to {id}, which has no merge request yet");
        };
        out.replace_range(i..=j, &n.to_string());
    }
    Ok(out)
}

/// GitLab's requests for neutral operations, in order. `Err(Unsupported)` for a stack operation.
pub fn translate(repo: &str, ops: &[Op]) -> Result<Vec<Request>> {
    let prj = project(repo);
    let mut reqs = Vec::new();
    // the bare title each slice's merge request will have, as this plan sets it (a draft toggle
    // must not put back a title an earlier step changed)
    let mut titles: std::collections::BTreeMap<String, String> = Default::default();
    let req = |slice: &str, method: &str, path: String, body: Value| Request {
        method: method.into(),
        path,
        body,
        slice: Some(slice.to_string()),
    };
    for op in ops {
        match op {
            Op::Open(w) => {
                titles.insert(w.slice.clone(), w.title.clone());
                reqs.push(req(
                    &w.slice,
                    "POST",
                    format!("{prj}/merge_requests"),
                    json!({
                        "source_branch": w.head,
                        "target_branch": w.base,
                        "title": with_draft(&w.title, w.draft),
                        "description": w.body,
                    }),
                ));
            }
            Op::Edit {
                slice,
                number,
                draft,
                base,
                title,
                body,
            } => {
                let mut b = serde_json::Map::new();
                if let Some(base) = base {
                    b.insert("target_branch".into(), json!(base));
                }
                if let Some(t) = title {
                    titles.insert(slice.clone(), t.clone());
                    b.insert("title".into(), json!(with_draft(t, *draft)));
                }
                if let Some(d) = body {
                    b.insert("description".into(), json!(d));
                }
                reqs.push(req(
                    slice,
                    "PUT",
                    format!("{prj}/merge_requests/{number}"),
                    Value::Object(b),
                ));
            }
            Op::Draft {
                slice,
                target,
                handle,
                draft,
            } => {
                let bare = titles.get(slice).unwrap_or(handle);
                reqs.push(req(
                    slice,
                    "PUT",
                    format!("{prj}/merge_requests/{}", placeholder(target)),
                    json!({ "title": with_draft(bare, *draft) }),
                ));
            }
            Op::Assignees {
                slice,
                target,
                add,
                remove,
            } => note_actions(&mut reqs, &req, &prj, slice, target, "assign", "unassign", add, remove),
            Op::Reviewers {
                slice,
                target,
                add,
                remove,
            } => note_actions(
                &mut reqs,
                &req,
                &prj,
                slice,
                target,
                "assign_reviewer",
                "unassign_reviewer",
                add,
                remove,
            ),
            Op::Labels { slice, target, set } => reqs.push(req(
                slice,
                "PUT",
                format!("{prj}/merge_requests/{}", placeholder(target)),
                json!({ "labels": set.join(",") }),
            )),
            Op::Stack(_) | Op::StackAdd { .. } | Op::Unstack { .. } => {
                return Err(Unsupported::new(NAME, "native stacks"));
            }
        }
    }
    Ok(reqs)
}

/// Quick actions in a note: the API takes user ids, a note takes logins.
#[allow(clippy::too_many_arguments)]
fn note_actions(
    reqs: &mut Vec<Request>,
    req: &dyn Fn(&str, &str, String, Value) -> Request,
    prj: &str,
    slice: &str,
    target: &Ref,
    add_action: &str,
    remove_action: &str,
    add: &[String],
    remove: &[String],
) {
    let path = format!("{prj}/merge_requests/{}/notes", placeholder(target));
    let line = |action: &str, who: &[String]| {
        format!(
            "/{action} {}",
            who.iter().map(|w| format!("@{w}")).collect::<Vec<_>>().join(" ")
        )
    };
    if !add.is_empty() {
        reqs.push(req(slice, "POST", path.clone(), json!({ "body": line(add_action, add) })));
    }
    if !remove.is_empty() {
        reqs.push(req(slice, "POST", path, json!({ "body": line(remove_action, remove) })));
    }
}

/// GitLab, reached through the proxy at `api` (`--gitlab-api`) or `CAKE_GITLAB_API`.
pub struct Gitlab {
    api: Option<String>,
}

impl Gitlab {
    pub fn new(api: Option<&str>) -> Gitlab {
        Gitlab {
            api: api.map(str::to_string),
        }
    }

    fn root(&self) -> Result<String> {
        proxy::resolve_root("GitLab API", API_ENV, None, self.api.as_deref(), |k| {
            std::env::var(k).ok()
        })
    }

    fn send(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value)> {
        let url = format!("{}/api/v4{path}", self.root()?);
        proxy::send(
            &url,
            method,
            &format!("{method} {path}"),
            &[("Accept", "application/json")],
            body,
        )
    }

    /// One GET: the JSON body of a 2xx.
    fn get(&self, path: &str) -> Result<Value> {
        let (st, v) = self.send("GET", path, &Value::Null)?;
        if st >= 300 {
            bail!("GET {path} -> {st}: {v}");
        }
        Ok(v)
    }

    /// Every element of a list endpoint, 100 a page until a short page.
    fn get_all(&self, path: &str) -> Result<Vec<Value>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = vec![];
        for page in 1.. {
            let v = self.get(&format!("{path}{sep}per_page=100&page={page}"))?;
            let items = v
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("{path}: not a list"))?;
            let n = items.len();
            all.extend(items.iter().cloned());
            if n < 100 {
                break;
            }
        }
        Ok(all)
    }

    /// The jobs of the latest pipeline on `sha`; none when no pipeline ran.
    fn jobs(&self, repo: &str, sha: &str) -> Result<Vec<Value>> {
        let prj = project(repo);
        let pipes = self.get(&format!("{prj}/pipelines?sha={}&per_page=1", enc(sha)))?;
        let Some(id) = pipes.get(0).and_then(|p| p["id"].as_u64()) else {
            return Ok(vec![]);
        };
        self.get_all(&format!("{prj}/pipelines/{id}/jobs"))
    }

    fn request(&self, repo: &str, merge: &Merge) -> Request {
        let mut body = json!({ "sha": merge.head_sha, "squash": true });
        if let Some(m) = &merge.commit_message {
            body["squash_commit_message"] = json!(m);
        }
        Request {
            method: "PUT".into(),
            path: format!("{}/merge_requests/{}/merge", project(repo), merge.number),
            body,
            slice: None,
        }
    }
}

impl Forge for Gitlab {
    fn name(&self) -> &'static str {
        NAME
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { stacks: false }
    }

    fn is_live(&self) -> bool {
        true
    }

    fn read(&self, repo: &str, heads: &[String]) -> Result<(Snapshot, Records)> {
        let mut changes = vec![];
        for h in heads {
            changes.extend(self.get_all(&format!(
                "{}/merge_requests?source_branch={}&state=opened",
                project(repo),
                enc(h)
            ))?);
        }
        let records = Records {
            changes,
            stacks: vec![],
        };
        Ok((self.parse(&records)?, records))
    }

    fn parse(&self, records: &Records) -> Result<Snapshot> {
        let flat = |v: &Value| -> Vec<Value> {
            match v {
                Value::Array(a) => a.clone(),
                v => vec![v.clone()],
            }
        };
        let changes = records
            .changes
            .iter()
            .flat_map(flat)
            .map(|v| change_from(&v))
            .collect::<Result<Vec<_>>>()?;
        Ok(Snapshot {
            changes,
            stacks: vec![],
        })
    }

    fn status(
        &self,
        repo: &str,
        slices: &[(String, String)],
        open: &[ChangeRequest],
    ) -> Result<Vec<SliceStatus>> {
        let prj = project(repo);
        let mut out = vec![];
        for (slice, branch) in slices {
            let Some(p) = open.iter().find(|p| p.head == *branch) else {
                out.push(SliceStatus {
                    slice: slice.clone(),
                    branch: branch.clone(),
                    pr: None,
                    state: "none".into(),
                    draft: false,
                    mergeable: None,
                    merge_state: String::new(),
                    checks: vec![],
                    review_decision: "NONE".into(),
                });
                continue;
            };
            let n = p.number;
            // the list omits what the single merge request has
            let one = self.get(&format!("{prj}/merge_requests/{n}"))?;
            let detailed = one["detailed_merge_status"].as_str().unwrap_or("").to_string();
            let mergeable = match detailed.as_str() {
                "checking" | "unchecked" | "preparing" | "" => None,
                _ => Some(!one["has_conflicts"].as_bool().unwrap_or(false)),
            };
            let checks = match one["head_pipeline"]["id"].as_u64() {
                Some(id) => self
                    .get_all(&format!("{prj}/pipelines/{id}/jobs"))?
                    .iter()
                    .map(|j| {
                        let r = job_run(j);
                        CheckStatus {
                            required: !j["allow_failure"].as_bool().unwrap_or(false),
                            name: r.name,
                            status: r.status,
                            conclusion: r.conclusion,
                        }
                    })
                    .collect(),
                None => vec![],
            };
            let approvals = self.get(&format!("{prj}/merge_requests/{n}/approvals"))?;
            let review_decision = if approvals["approved"].as_bool().unwrap_or(false) {
                "APPROVED"
            } else if !p.reviewers.is_empty() {
                "REVIEW_REQUIRED"
            } else {
                "NONE"
            };
            out.push(SliceStatus {
                slice: slice.clone(),
                branch: branch.clone(),
                pr: Some(n),
                state: if one["state"] == "opened" {
                    "open".into()
                } else {
                    one["state"].as_str().unwrap_or("").into()
                },
                draft: one["draft"].as_bool().unwrap_or(p.draft),
                mergeable,
                merge_state: detailed,
                checks,
                review_decision: review_decision.into(),
            });
        }
        Ok(out)
    }

    fn translate(&self, repo: &str, ops: &[Op]) -> Result<Plan> {
        translate(repo, ops)?
            .into_iter()
            .map(|r| PlanStep::new(r.slice.clone(), &r))
            .collect()
    }

    fn change_url(&self, repo: &str, number: u64) -> String {
        match self.root() {
            Ok(root) => format!("{root}/{repo}/-/merge_requests/{number}"),
            Err(_) => format!("{repo}!{number}"),
        }
    }

    fn show(&self, step: &PlanStep) -> String {
        match serde_json::from_str::<Request>(step.wire.get()) {
            Ok(r) => format!("{} {}\n  {}", r.method, r.path, r.body),
            Err(_) => step.wire.get().to_string(),
        }
    }

    fn apply(&self, _repo: &str, plan: &Plan) -> Result<Vec<(String, u64)>> {
        let mut made: Vec<(String, u64)> = Vec::new();
        for step in plan {
            let r: Request = serde_json::from_str(step.wire.get())?;
            let path = substitute(&r.path, &made)?;
            let (status, reply) = self.send(&r.method, &path, &r.body)?;
            if status >= 300 {
                bail!("{} {} -> {status}: {reply}", r.method, r.path);
            }
            if let (Some(id), Some(n)) = (&r.slice, reply["iid"].as_u64())
                && !made.iter().any(|(s, _)| s == id)
            {
                made.push((id.clone(), n));
            }
        }
        Ok(made)
    }

    fn unsigned_commit_blockers(&self, repo: &str, _branch: &str) -> Result<Vec<String>> {
        let (st, v) = self.send("GET", &format!("{}/push_rule", project(repo)), &Value::Null)?;
        match st {
            200 if v["reject_unsigned_commits"].as_bool() == Some(true) => {
                Ok(vec!["the project's push rule (reject unsigned commits)".into()])
            }
            200 => Ok(vec![]),
            // no push rule to read: signed-commit enforcement cannot be ruled out, and an empty
            // list would let a send go ahead on that guess
            404 => Err(Unsupported::new(
                NAME,
                "checking for a signed-commit rule (the project's push rule cannot be read)",
            )),
            _ => bail!("GET push_rule for {repo} -> {st}: {v}"),
        }
    }

    fn branch_tip(&self, repo: &str, branch: &str) -> Result<BranchLookup> {
        let (st, v) = self.send(
            "GET",
            &format!("{}/repository/branches/{}", project(repo), enc(branch)),
            &Value::Null,
        )?;
        if st != 200 {
            return Ok(BranchLookup::Missing {
                why: st.to_string(),
            });
        }
        // GitLab's branch reply names the commit, not its tree
        Ok(BranchLookup::Found(BranchTip {
            commit: v["commit"]["id"].as_str().unwrap_or("").to_string(),
            tree: None,
        }))
    }

    fn checks(
        &self,
        repo: &str,
        sha: &str,
        accept: Option<&str>,
    ) -> Result<(Vec<CheckRun>, Checks)> {
        let runs: Vec<CheckRun> = self.jobs(repo, sha)?.iter().map(job_run).collect();
        let verdict = Checks::from_runs(&runs, accept);
        Ok((runs, verdict))
    }

    fn green_check_times(&self, repo: &str, sha: &str, name: &str) -> Result<Vec<String>> {
        Ok(self
            .jobs(repo, sha)?
            .iter()
            .filter(|j| j["name"] == name && j["status"] == "success")
            .filter_map(|j| j["finished_at"].as_str().map(String::from))
            .collect())
    }

    fn merge_base(&self, repo: &str, trunk: &str, head: &str) -> Result<String> {
        let v = self.get(&format!(
            "{}/repository/merge_base?refs%5B%5D={}&refs%5B%5D={}",
            project(repo),
            enc(trunk),
            enc(head)
        ))?;
        v["id"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("merge base of {trunk} and {head}: none"))
    }

    fn stack_of(&self, _repo: &str, _number: u64) -> Result<Option<u64>> {
        // no native stacks: no change request is in one
        Ok(None)
    }

    fn merged_at(&self, repo: &str, number: u64) -> Result<Option<String>> {
        Ok(self.get(&format!("{}/merge_requests/{number}", project(repo)))?["merged_at"]
            .as_str()
            .map(String::from))
    }

    fn describe_merge(&self, repo: &str, merge: &Merge) -> MergeView {
        let r = self.request(repo, merge);
        MergeView {
            headline: format!("{} {}", r.method, r.path),
            body: r.body.to_string(),
            detail: serde_json::to_value(&r).unwrap_or(Value::Null),
        }
    }

    fn merge(&self, repo: &str, merge: &Merge) -> Result<MergeOutcome> {
        if merge.bypass_rules {
            return Err(Unsupported::new(NAME, "merging past a project's rules (bypass_rules)"));
        }
        let r = self.request(repo, merge);
        let (st, v) = self.send(&r.method, &r.path, &r.body)?;
        if st >= 300 {
            let why = v["message"]
                .as_str()
                .or(v["error"].as_str())
                .map(String::from)
                .unwrap_or_else(|| v.to_string());
            return Ok(MergeOutcome {
                status: "refused".into(),
                reason: Some(why.clone()),
                summary: why,
                detail: json!({ "status": "refused", "http": st, "reason": v }),
            });
        }
        // the merge is synchronous: the reply is the merge request, merged or not
        let merged = v["state"] == "merged";
        Ok(MergeOutcome {
            status: if merged { "merged" } else { "pending" }.into(),
            reason: (!merged).then(|| format!("state is {}", v["state"])),
            summary: v["state"].as_str().unwrap_or("").into(),
            detail: v,
        })
    }

    fn comment(&self, repo: &str, number: u64, text: &str) -> Result<()> {
        let (st, v) = self.send(
            "POST",
            &format!("{}/merge_requests/{number}/notes", project(repo)),
            &json!({ "body": text }),
        )?;
        if st >= 300 {
            bail!("{st}: {v}");
        }
        Ok(())
    }
}
