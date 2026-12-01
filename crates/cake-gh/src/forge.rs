//! GitHub as a `cake_forge::Forge`: cake's neutral operations translated to GitHub's requests, and
//! GitHub's replies read back as cake's own types.

use anyhow::{Result, bail};
use cake_forge::{
    BranchLookup, BranchTip, Capabilities, ChangeRequest, CheckRun, Checks, Forge, Merge,
    MergeOutcome, MergeView, Op, Plan, PlanStep, Records, Snapshot, SliceStatus,
};
use serde_json::{Value, json};

use crate::client::{self, run_plan};
use crate::read::{self, enc};
use crate::{CAPABILITIES, FromGithub, Request, Stack, flatten, land, signature_rules, translate};

/// GitHub, reached as `spec` says: `api` (or `gh`, its older spelling) is the real API over HTTPS,
/// `http://127.0.0.1:PORT` a loopback fakehub.
pub struct Github {
    spec: String,
    /// `--github-api`
    api: Option<String>,
}

impl Github {
    pub fn new(spec: &str, api: Option<&str>) -> Github {
        Github {
            spec: spec.to_string(),
            api: api.map(str::to_string),
        }
    }

    /// The proxy this talks to (see [`client::root_for`]); an error names what is missing.
    fn root(&self) -> Result<String> {
        client::root_for(&self.spec, self.api.as_deref(), |k| std::env::var(k).ok())
    }

    fn send(&self, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
        client::send_to(
            &self.root()?,
            &Request {
                method: method.into(),
                path,
                body,
                slice: None,
            },
        )
    }

    /// One GET: the JSON body of a 2xx.
    fn get(&self, path: &str) -> Result<Value> {
        let (st, v) = self.send("GET", path.to_string(), Value::Null)?;
        if st >= 300 {
            bail!("GET {path} -> {st}: {v}");
        }
        Ok(v)
    }

    fn check_runs(&self, repo: &str, sha: &str, query: &str) -> Result<Value> {
        self.get(&format!("/repos/{repo}/commits/{sha}/check-runs{query}"))
    }
}

impl Forge for Github {
    fn name(&self) -> &'static str {
        "GitHub"
    }

    fn capabilities(&self) -> Capabilities {
        CAPABILITIES
    }

    fn is_live(&self) -> bool {
        client::is_api(&self.spec)
    }

    fn read(&self, repo: &str, heads: &[String]) -> Result<(Snapshot, Records)> {
        let (open, stacks) = read::fetch(&mut |p| self.get(p), repo, heads)?;
        let records = Records {
            changes: open,
            stacks,
        };
        Ok((self.parse(&records)?, records))
    }

    fn parse(&self, records: &Records) -> Result<Snapshot> {
        let changes = records
            .changes
            .iter()
            .flat_map(|v| flatten(v))
            .map(ChangeRequest::from_github)
            .collect::<Result<Vec<_>>>()?;
        let stacks = records
            .stacks
            .iter()
            .flat_map(|v| flatten(v))
            .map(Stack::from_github)
            .collect::<Result<Vec<_>>>()?;
        Ok(Snapshot { changes, stacks })
    }

    fn status(
        &self,
        repo: &str,
        slices: &[(String, String)],
        open: &[ChangeRequest],
    ) -> Result<Vec<SliceStatus>> {
        read::status(&mut |p| self.get(p), repo, slices, open)
    }

    fn translate(&self, repo: &str, ops: &[Op]) -> Result<Plan> {
        translate(repo, ops)
            .into_iter()
            .map(|r| PlanStep::new(r.slice.clone(), &r))
            .collect()
    }

    fn change_url(&self, repo: &str, number: u64) -> String {
        format!("https://github.com/{repo}/pull/{number}")
    }

    fn show(&self, step: &PlanStep) -> String {
        match serde_json::from_str::<Request>(step.wire.get()) {
            Ok(r) => format!("{} {}\n  {}", r.method, r.path, r.body),
            Err(_) => step.wire.get().to_string(),
        }
    }

    fn apply(&self, _repo: &str, plan: &Plan) -> Result<Vec<(String, u64)>> {
        let reqs = plan
            .iter()
            .map(|s| Ok(serde_json::from_str::<Request>(s.wire.get())?))
            .collect::<Result<Vec<_>>>()?;
        // a slice's later requests (its labels, its draft state) answer with the same number
        let mut made: Vec<(String, u64)> = vec![];
        for (slice, n) in run_plan(&self.root()?, &reqs)? {
            if !made.iter().any(|(s, _)| *s == slice) {
                made.push((slice, n));
            }
        }
        Ok(made)
    }

    fn unsigned_commit_blockers(&self, repo: &str, branch: &str) -> Result<Vec<String>> {
        let (st, v) = self.send("GET", format!("/repos/{repo}/rules/branches/{branch}"), Value::Null)?;
        if st != 200 {
            bail!("GET rules for {branch} -> {st}: {v}");
        }
        signature_rules(&v)
    }

    fn branch_tip(&self, repo: &str, branch: &str) -> Result<BranchLookup> {
        let (st, v) = self.send("GET", format!("/repos/{repo}/branches/{branch}"), Value::Null)?;
        if st != 200 {
            return Ok(BranchLookup::Missing { why: st.to_string() });
        }
        Ok(BranchLookup::Found(BranchTip {
            commit: v["commit"]["sha"].as_str().unwrap_or("").to_string(),
            tree: v["commit"]["commit"]["tree"]["sha"]
                .as_str()
                .map(String::from),
        }))
    }

    fn checks(
        &self,
        repo: &str,
        sha: &str,
        accept: Option<&str>,
    ) -> Result<(Vec<CheckRun>, Checks)> {
        let v = self.check_runs(repo, sha, "")?;
        let runs = land::runs(&v)?;
        let verdict = Checks::from_runs(&runs, accept);
        Ok((runs, verdict))
    }

    fn green_check_times(&self, repo: &str, sha: &str, name: &str) -> Result<Vec<String>> {
        let v = self.check_runs(repo, sha, &format!("?check_name={}", enc(name)))?;
        Ok(v["check_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["conclusion"] == "success")
            .filter_map(|c| c["completed_at"].as_str().map(String::from))
            .collect())
    }

    fn merge_base(&self, repo: &str, trunk: &str, head: &str) -> Result<String> {
        let cmp = self.get(&format!("/repos/{repo}/compare/{trunk}...{head}"))?;
        cmp["merge_base_commit"]["sha"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("compare {trunk}...{head}: no merge base"))
    }

    fn stack_of(&self, repo: &str, number: u64) -> Result<Option<u64>> {
        Ok(self.get(&format!("/repos/{repo}/pulls/{number}"))?["stack"]["number"].as_u64())
    }

    fn merged_at(&self, repo: &str, number: u64) -> Result<Option<String>> {
        Ok(self.get(&format!("/repos/{repo}/pulls/{number}"))?["merged_at"]
            .as_str()
            .map(String::from))
    }

    fn describe_merge(&self, repo: &str, merge: &Merge) -> MergeView {
        let r = land::merge_request(repo, merge);
        MergeView {
            headline: format!("{} {}", r.method, r.path),
            body: r.body.to_string(),
            detail: serde_json::to_value(&r).unwrap_or(Value::Null),
        }
    }

    fn merge(&self, repo: &str, merge: &Merge) -> Result<MergeOutcome> {
        let req = land::merge_request(repo, merge);
        let (st, v) = self.send(&req.method, req.path.clone(), req.body.clone())?;
        let (status, reply) = if st >= 300 {
            ("refused".to_string(), json!({ "status": "refused", "reason": v, "http": st }))
        } else {
            // the merge happens in the background: ask until it is merged or failed
            let uuid = v["details"]["uuid"].as_str().unwrap_or("").to_string();
            let mut last = Value::Null;
            for _ in 0..30 {
                let r = self.get(&format!("{}/{uuid}", req.path))?;
                if r["status"] != "pending" {
                    last = r;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(4));
            }
            (
                last["status"].as_str().unwrap_or("pending").to_string(),
                last,
            )
        };
        let reason = (status != "merged").then(|| {
            reply["reason"]["details"]["message"]
                .as_str()
                .or(reply["details"]["message"].as_str())
                .map(String::from)
                .unwrap_or_else(|| reply.to_string())
        });
        Ok(MergeOutcome {
            status,
            reason,
            summary: reply["details"].to_string(),
            detail: reply,
        })
    }

    fn comment(&self, repo: &str, number: u64, text: &str) -> Result<()> {
        let (st, v) = self.send(
            "POST",
            format!("/repos/{repo}/issues/{number}/comments"),
            json!({ "body": text }),
        )?;
        if st >= 300 {
            bail!("{st}: {v}");
        }
        Ok(())
    }
}
