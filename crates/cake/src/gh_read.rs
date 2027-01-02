//! `cake gh read`: many pull requests in ONE GraphQL query, for jobs (Praxis sends the GitHub reads
//! a job makes through here instead of calling gh itself).
//!
//! The account's hourly limits are shared by every session, every job and Bobby's own terminal, so
//! a read spends only under `cake budget`'s rule (budget.rs): it reads `GET /rate_limit` (outside
//! the hourly limits) first, and a background read that would cut into the reserve kept for runs
//! under the owner's key is refused before anything is sent: exit 75 (EX_TEMPFAIL), and the message
//! says what is left and when it resets. There is no second ledger: GitHub's own count is the one
//! count, so spending outside cake is seen too.
//!
//! `cake gh read --github-repo o/r [--pr N]... [--head BRANCH]... [--for background|key-run]
//! [--github gh] [--json]`: state, merged, draft, review decision, reviews (author and link) and
//! the head commit's check rollup of each pull request; and for each head branch its open pull
//! requests. There is no `cake gh` for writes: a job writes through cake's own verbs.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;

/// The exit status of a read the budget refused (EX_TEMPFAIL): nothing was sent.
pub const REFUSED: i32 = 75;
/// At most this many pull requests and head branches in one read.
pub const MAX_PER_READ: usize = 100;

const PR_FIELDS: &str = "number url state merged isDraft reviewDecision headRefName headRefOid reviews(first: 100) { nodes { author { login } url } } commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }";

/// `--github-repo`'s owner and name; anything but `owner/name` is an error.
pub fn owner_name(repo: &str) -> Result<(&str, &str)> {
    repo.split_once('/')
        .filter(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/'))
        .ok_or_else(|| anyhow!("--github-repo is owner/name, got {repo:?}"))
}

/// The one GraphQL query that reads every pull request in `prs` and the open pull requests of every
/// branch in `heads`, with GitHub's `rateLimit`. The repository and branches go in as variables.
pub fn query(repo: &str, prs: &[u64], heads: &[String]) -> Result<Value> {
    let (owner, name) = owner_name(repo)?;
    if prs.is_empty() && heads.is_empty() {
        bail!("cake gh read needs --pr N or --head BRANCH (repeatable)");
    }
    if prs.len() + heads.len() > MAX_PER_READ {
        bail!("cake gh read reads at most {MAX_PER_READ} pull requests and branches at once");
    }
    let mut decl = vec!["$owner: String!".to_string(), "$name: String!".to_string()];
    let mut vars = json!({"owner": owner, "name": name});
    let mut fields = String::new();
    for (i, n) in prs.iter().enumerate() {
        fields.push_str(&format!(" p{i}: pullRequest(number: {n}) {{ {PR_FIELDS} }}"));
    }
    for (i, h) in heads.iter().enumerate() {
        decl.push(format!("$h{i}: String!"));
        vars[format!("h{i}")] = json!(h);
        fields.push_str(&format!(
            " h{i}: pullRequests(headRefName: $h{i}, states: OPEN, first: 10) {{ nodes {{ number url }} }}"
        ));
    }
    let q = format!(
        "query({}) {{ rateLimit {{ cost limit used remaining resetAt }} repository(owner: $owner, name: $name) {{{fields} }} }}",
        decl.join(", ")
    );
    Ok(json!({"query": q, "variables": vars}))
}

/// The read's answer, from the query's `data`.
pub fn answer(repo: &str, data: &Value, prs: &[u64], heads: &[String]) -> Value {
    let r = &data["repository"];
    let prs: Vec<Value> = (0..prs.len())
        .map(|i| {
            let p = &r[format!("p{i}")];
            let reviews: Vec<Value> = p["reviews"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| json!({"login": n["author"]["login"], "url": n["url"]}))
                .collect();
            json!({
                "number": p["number"],
                "url": p["url"],
                "state": p["state"],
                "merged": p["merged"],
                "draft": p["isDraft"],
                "review_decision": p["reviewDecision"],
                "reviews": reviews,
                "head": p["headRefName"],
                "head_sha": p["headRefOid"],
                "checks": p["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"],
            })
        })
        .collect();
    let heads: Vec<Value> = heads
        .iter()
        .enumerate()
        .map(|(i, h)| json!({"head": h, "open": r[format!("h{i}")]["nodes"].as_array().cloned().unwrap_or_default()}))
        .collect();
    json!({"repo": repo, "prs": prs, "heads": heads, "rate_limit": data["rateLimit"]})
}

/// May `who` spend a read now? `cake budget`'s rule on the GraphQL pool; when not, the refusal,
/// which says what is left and when it resets.
pub fn may_read(pools: &[budget::Pool], who: budget::Caller, now: u64) -> Result<(), String> {
    may_spend(pools, "graphql", who, now)
}

/// May `who` spend from the pool named `name` (`rest` or `graphql`) now? `cake budget`'s rule;
/// when not, the refusal, which says what is left and when it resets.
pub fn may_spend(
    pools: &[budget::Pool],
    name: &str,
    who: budget::Caller,
    now: u64,
) -> Result<(), String> {
    let Some(pool) = pools.iter().find(|p| p.name == name) else {
        let label = if name == "graphql" { "GraphQL" } else { "REST" };
        return Err(format!("GitHub's rate limit names no {label} pool; nothing was sent"));
    };
    match budget::verdict(pool, who) {
        budget::Verdict::Go => Ok(()),
        budget::Verdict::Wait { .. } => Err(format!(
            "the shared GitHub budget is spent: {}; nothing was sent",
            budget::line(pool, who, now)
        )),
    }
}

/// `cake gh read ...`: the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    if args.get(1).map(String::as_str) != Some("read") {
        bail!(
            "usage: cake gh read --github-repo o/r [--pr N]... [--head BRANCH]... [--for background|key-run] [--github gh] [--json], or cake gh checks --github-repo o/r --head SHA [--for background|key-run] [--json] (there is no `cake gh {}`: a job writes through cake's own verbs)",
            args.get(1).map(String::as_str).unwrap_or("")
        );
    }
    let flag = |name: &str| -> Vec<String> {
        args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
    };
    let repo = flag("--github-repo").pop().unwrap_or_default();
    let prs = flag("--pr")
        .iter()
        .map(|n| n.parse::<u64>().map_err(|_| anyhow!("--pr takes a pull request number, got {n:?}")))
        .collect::<Result<Vec<_>>>()?;
    let heads = flag("--head");
    let body = query(&repo, &prs, &heads)?;
    let who = match flag("--for").pop().as_deref() {
        None | Some("background") => budget::Caller::Background,
        Some("key-run") => budget::Caller::KeyRun,
        Some(other) => bail!("--for takes `background` or `key-run`, not {other:?}"),
    };
    let url = cake_gh::client::base(flag("--github").pop().as_deref());
    // a rate limit that cannot be read is not taken as room left
    let pools = budget::read(&url)
        .map_err(|e| anyhow!("cake gh read: could not read GitHub's rate limit ({e}); nothing was sent"))?;
    if let Err(why) = may_read(&pools, who, now) {
        eprintln!("cake gh read: {why}");
        return Ok(REFUSED);
    }
    let data = crate::gh_graphql(&cake_gh::client::Client::ambient(&url), &body)?;
    let a = answer(&repo, &data, &prs, &heads);
    if as_json {
        println!("{a}");
    } else {
        for p in a["prs"].as_array().into_iter().flatten() {
            println!(
                "{repo}#{} {} draft {} review {} checks {} {}",
                p["number"],
                p["state"].as_str().unwrap_or("?"),
                p["draft"],
                p["review_decision"].as_str().unwrap_or("none"),
                p["checks"].as_str().unwrap_or("none"),
                p["url"].as_str().unwrap_or("")
            );
        }
        for h in a["heads"].as_array().into_iter().flatten() {
            let open: Vec<&str> =
                h["open"].as_array().into_iter().flatten().filter_map(|n| n["url"].as_str()).collect();
            println!(
                "{}: {}",
                h["head"].as_str().unwrap_or(""),
                if open.is_empty() { "no open pull request".to_string() } else { open.join(" ") }
            );
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::{Caller, Pool};

    const NOW: u64 = 1_797_001_911;

    fn pools(rest: u64, graphql: u64) -> Vec<Pool> {
        vec![
            Pool { name: "rest".into(), limit: 5000, remaining: rest, reset: 1_797_002_411 },
            Pool { name: "graphql".into(), limit: 5000, remaining: graphql, reset: 1_797_002_448 },
        ]
    }

    #[test]
    fn a_background_read_at_the_reserve_is_refused_and_says_when_it_resets() {
        let why = may_read(&pools(5000, 1500), Caller::Background, NOW).unwrap_err();
        assert!(why.starts_with("the shared GitHub budget is spent: wait: graphql 1500 of 5000 left"), "{why}");
        assert!(why.contains("kept for runs under the owner's key") && why.contains("resets"), "{why}");
        assert!(why.ends_with("; nothing was sent"), "{why}");
        assert!(may_read(&pools(5000, 1501), Caller::Background, NOW).is_ok());
    }

    #[test]
    fn a_key_run_reads_inside_the_reserve_but_not_from_an_empty_pool() {
        assert!(may_read(&pools(5000, 1500), Caller::KeyRun, NOW).is_ok());
        assert!(may_read(&pools(5000, 0), Caller::KeyRun, NOW).is_err());
    }

    #[test]
    fn only_the_graphql_pool_decides_a_read() {
        assert!(may_read(&pools(0, 5000), Caller::Background, NOW).is_ok());
        let rest_only = vec![pools(5000, 5000).remove(0)];
        assert!(may_read(&rest_only, Caller::KeyRun, NOW).unwrap_err().contains("no GraphQL pool"));
    }

    #[test]
    fn many_pull_requests_are_one_query_with_the_branches_as_variables() {
        let q = query("o/r", &[7, 8, 9], &["wip/x\" injected".into()]).unwrap();
        let text = q["query"].as_str().unwrap();
        for f in [
            "p0: pullRequest(number: 7)",
            "p1: pullRequest(number: 8)",
            "p2: pullRequest(number: 9)",
            "h0: pullRequests(headRefName: $h0",
            "rateLimit {",
        ] {
            assert!(text.contains(f), "{f}: {text}");
        }
        assert!(!text.contains("injected"), "a branch name is a variable, never query text");
        assert_eq!(q["variables"], json!({"owner": "o", "name": "r", "h0": "wip/x\" injected"}));
        assert!(query("o/r", &[], &[]).is_err());
        assert!(query("or", &[7], &[]).is_err());
        assert!(query("o/r", &(0..101).collect::<Vec<u64>>(), &[]).is_err());
    }

    #[test]
    fn the_answer_names_each_pull_request_and_branch() {
        let data = json!({"rateLimit": {"cost": 1, "used": 3}, "repository": {
            "p0": {"number": 7, "url": "https://github.com/o/r/pull/7", "state": "MERGED", "merged": true, "isDraft": false, "reviewDecision": "APPROVED", "headRefName": "a", "headRefOid": "abc",
                   "reviews": {"nodes": [{"author": {"login": "BDelanghe"}, "url": "https://github.com/o/r/pull/7#pullrequestreview-1"}]},
                   "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]}},
            "h0": {"nodes": [{"number": 8, "url": "https://github.com/o/r/pull/8"}]}}});
        let a = answer("o/r", &data, &[7], &["wip/x".into()]);
        assert_eq!(a["prs"][0]["state"], "MERGED");
        assert_eq!(a["prs"][0]["checks"], "SUCCESS");
        assert_eq!(a["prs"][0]["reviews"][0]["login"], "BDelanghe");
        assert_eq!(a["heads"][0], json!({"head": "wip/x", "open": [{"number": 8, "url": "https://github.com/o/r/pull/8"}]}));
        assert_eq!(a["rate_limit"]["used"], 3);
    }
}
