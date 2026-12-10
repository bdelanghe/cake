//! `cake shop`: every repo of an owner that has a given branch (`wip/<user>`), and where that
//! branch stands against the repo's default branch. Reads only, through the same caller-supplied
//! `get` as `cake fetch` and `cake status`. With each row come two facts the shop page words: how
//! many slices the plan committed on the branch holds (`cake/live/pr.toml`), and the repo's other
//! `wip/` branches.

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bakehouse::Post;
use crate::read::{Get, enc, get_all};

/// One repo that has the branch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShopRow {
    pub repo: String,
    pub default_branch: String,
    pub ahead_by: u64,
    pub behind_by: u64,
    /// GitHub's compare status of `default...branch`: ahead, behind, diverged or identical
    pub status: String,
    /// committer date of the branch's tip (ISO 8601)
    pub last_commit: String,
    /// open PRs by the user in this repo
    pub prs_ready: u64,
    pub prs_draft: u64,
    /// Each of those open PRs, in GitHub's order: what the counts above count. A reader of an older
    /// snapshot, which has no such field, has only the counts.
    pub pulls: Vec<Pull>,
    /// From the repo listing already fetched by `repos`: no extra call per repo.
    pub private: bool,
    pub description: Option<String>,
    pub language: Option<String>,
    /// when the repo was last pushed to, any branch (ISO 8601); from the repo listing
    pub pushed_at: String,
    /// The `[[slice]]` tables in `cake/live/pr.toml` at the branch; `None` when the branch has no
    /// such file. A reader of an older snapshot, which has no such field, treats it as unknown.
    pub plan_slices: Option<u64>,
    /// The repo's other branches named `wip/...` (never `branch` itself), in GitHub's order, at
    /// most [`OTHER_WIPS_MAX`] of them.
    pub other_wips: Vec<String>,
    /// There are more other wip branches than `other_wips` names.
    pub other_wips_more: bool,
    /// The plan's slices labelled [`TAKE_AWAY`]`<repo>`: ideas cut here for another repo, never
    /// served here. Empty when the plan has none, is absent, or does not parse.
    pub take_aways: Vec<TakeAway>,
}

/// One open pull request by the user: a slice that is out of the cake, whether or not a plan cut it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub draft: bool,
    /// the branch it is served from (GitHub's `head.ref`)
    pub head_ref: String,
}

/// The label that makes a slice a take-away for another repo: `take-away:<repo>`.
pub const TAKE_AWAY: &str = "take-away:";

/// One slice of a plan that is an idea for another repo of the same owner.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TakeAway {
    /// the slice id, e.g. `01:agent-loop`
    pub slice: String,
    /// the slice's title, as the plan has it
    pub title: String,
    /// the repo it is a take-away for (the label after [`TAKE_AWAY`])
    pub for_repo: String,
}

/// The take-aways of a plan's text: every slice with a [`TAKE_AWAY`] label, once per label, in
/// plan order. A plan that does not parse as a plan (`Cut::parse`: a `[fridge]` table is
/// required) has none; its slices are still counted by [`count_slices`].
pub fn take_aways(plan: &str) -> Vec<TakeAway> {
    let Ok(cut) = cake_core::cut::Cut::parse(plan) else {
        return vec![];
    };
    cut.slices
        .iter()
        .flat_map(|s| {
            s.labels
                .iter()
                .flatten()
                .filter_map(|l| l.strip_prefix(TAKE_AWAY))
                .filter(|r| !r.is_empty())
                .map(|r| TakeAway {
                    slice: s.id.clone(),
                    title: s.title.clone(),
                    for_repo: r.to_string(),
                })
        })
        .collect()
}

/// Where a repo keeps its committed plan.
pub const PLAN_PATH: &str = "cake/live/pr.toml";

/// How many other wip branches a row names before it only says there are more.
pub const OTHER_WIPS_MAX: usize = 20;

/// `compare/{base}...{head}`: branch names keep their `/`, which GitHub reads as part of the name.
fn compare_path(repo: &str, base: &str, head: &str) -> String {
    let seg = |s: &str| enc(s).replace("%2F", "/");
    format!("/repos/{repo}/compare/{}...{}?per_page=1", seg(base), seg(head))
}

/// Whether `e` is a GET that came back 404 (`gh_get` words it `GET path -> 404: ...`).
fn is_not_found(e: &anyhow::Error) -> bool {
    e.to_string().contains("-> 404")
}

/// The non-archived repos of `owner`, each the raw repo object (name, default branch, visibility,
/// description, language, last pushed, and anything else GitHub sent): the caller's own repos
/// (private ones too) when `owner` is `user`, else the organization's, else the user's public
/// ones. Kept as the raw value so a caller can read more of it without a second call per repo.
pub fn repos(get: Get, owner: &str, user: &str) -> Result<Vec<Value>> {
    let list = if owner == user {
        get_all(get, "/user/repos?affiliation=owner", None)?
    } else {
        match get_all(get, &format!("/orgs/{}/repos?type=all", enc(owner)), None) {
            Ok(l) => l,
            Err(e) if is_not_found(&e) => {
                get_all(get, &format!("/users/{}/repos", enc(owner)), None)?
            }
            Err(e) => return Err(e),
        }
    };
    let mut out: Vec<Value> = list
        .into_iter()
        .filter(|r| r["archived"] != true && r["name"].is_string() && r["default_branch"].is_string())
        .collect();
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(out)
}

/// Standard base64 (what the contents API sends, broken into lines): `None` for a byte outside
/// the alphabet. Padding and whitespace are skipped.
fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

/// The `[[slice]]` table headers in a plan's text, counted by line (a header may carry spaces and
/// a trailing comment). Not a TOML parse: a plan that does not parse still has its slices counted.
pub fn count_slices(plan: &str) -> u64 {
    plan.lines()
        .filter(|l| {
            let head: String = l.split('#').next().unwrap_or("").split_whitespace().collect();
            head == "[[slice]]"
        })
        .count() as u64
}

/// The slices of the plan committed at `branch` of `repo` ([`PLAN_PATH`], read through the
/// contents API); `None` when the branch has no such file (a 404).
pub fn plan_slices(get: Get, repo: &str, branch: &str) -> Result<Option<u64>> {
    Ok(plan_text(get, repo, branch)?.map(|t| count_slices(&t)))
}

/// The text of the plan committed at `branch` of `repo` ([`PLAN_PATH`], read through the contents
/// API); `None` when the branch has no such file (a 404).
pub fn plan_text(get: Get, repo: &str, branch: &str) -> Result<Option<String>> {
    let path = format!("/repos/{repo}/contents/{PLAN_PATH}?ref={}", enc(branch));
    let v = match get(&path) {
        Ok(v) => v,
        Err(e) if is_not_found(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let bytes = v["content"]
        .as_str()
        .and_then(base64)
        .ok_or_else(|| anyhow::anyhow!("GET {path}: no base64 file content"))?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The other branches of `repo` named `wip/...` (not `branch`), at most [`OTHER_WIPS_MAX`] names,
/// and whether there are more.
pub fn other_wips(get: Get, repo: &str, branch: &str) -> Result<(Vec<String>, bool)> {
    let list = get_all(get, &format!("/repos/{repo}/branches"), None)?;
    let mut names: Vec<String> = list
        .iter()
        .filter_map(|b| b["name"].as_str())
        .filter(|n| n.starts_with("wip/") && *n != branch)
        .map(str::to_string)
        .collect();
    let more = names.len() > OTHER_WIPS_MAX;
    names.truncate(OTHER_WIPS_MAX);
    Ok((names, more))
}

/// The open PRs of `repo` whose author is `user`, in GitHub's order.
pub fn open_pulls(get: Get, repo: &str, user: &str) -> Result<Vec<Pull>> {
    Ok(get_all(get, &format!("/repos/{repo}/pulls?state=open"), None)?
        .iter()
        .filter(|p| p["user"]["login"] == user)
        .map(|p| Pull {
            number: p["number"].as_u64().unwrap_or(0),
            title: p["title"].as_str().unwrap_or("").into(),
            draft: p["draft"] == true,
            head_ref: p["head"]["ref"].as_str().unwrap_or("").into(),
        })
        .collect())
}

/// (ready, draft): how many of `pulls` are ready for review and how many are drafts.
pub fn count_pulls(pulls: &[Pull]) -> (u64, u64) {
    let draft = pulls.iter().filter(|p| p.draft).count() as u64;
    (pulls.len() as u64 - draft, draft)
}

/// How many days back a merged pull request still counts as eaten.
pub const EATEN_DAYS: u64 = 7;

/// How many eaten pull requests one snapshot names: one page of the search.
pub const EATEN_MAX: usize = 100;

/// One pull request by the user that was merged lately: a slice that has been eaten.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Eaten {
    /// the repo's name, without its owner
    pub repo: String,
    pub number: u64,
    pub title: String,
    /// the day it was merged (`YYYY-MM-DD`)
    pub merged: String,
}

/// The pull requests of `user` in `owner`'s repos merged on or after the day [`EATEN_DAYS`] days
/// before `now` (unix seconds), latest activity first (not in the order they merged), and whether
/// there are more than the [`EATEN_MAX`] named or the search stopped early. One read for the whole
/// owner (the issue search), not one per repo. The search leaves out what the token cannot see.
pub fn eaten(get: Get, owner: &str, user: &str, now: u64) -> Result<(Vec<Eaten>, bool)> {
    let since = iso_day(now.saturating_sub(EATEN_DAYS * 86400));
    let q = format!("is:pr is:merged author:{user} user:{owner} merged:>={since}");
    let path = format!("/search/issues?q={}&sort=updated&order=desc&per_page={EATEN_MAX}", enc(&q));
    let v = get(&path)?;
    let items = v["items"].as_array().ok_or_else(|| anyhow::anyhow!("GET {path}: no items"))?;
    let out: Vec<Eaten> = items
        .iter()
        .map(|i| Eaten {
            repo: i["repository_url"].as_str().and_then(|u| u.rsplit('/').next()).unwrap_or("").to_string(),
            number: i["number"].as_u64().unwrap_or(0),
            title: i["title"].as_str().unwrap_or("").to_string(),
            merged: day(i["pull_request"]["merged_at"].as_str().or(i["closed_at"].as_str()).unwrap_or(""))
                .to_string(),
        })
        .collect();
    // a search that ran out of time says so and sends what it had: that is "more" too
    let more = v["total_count"].as_u64().unwrap_or(0) > out.len() as u64 || v["incomplete_results"] == true;
    Ok((out, more))
}

/// How many days back a loose branch's tip still gets it named; an older one is only counted.
pub const LOOSE_DAYS: u64 = 30;

/// How old a branch's tip must be before the branch can be loose: a branch just pushed is given
/// the time to get its pull request.
pub const LOOSE_GRACE_SECS: u64 = 86400;

/// Branches that are never loose, by prefix: the wip branches (the shop names those already) and
/// the ones cake makes for itself (a backup of a wip, the side ref of a stand).
pub const LOOSE_NOT: [&str; 3] = ["wip/", "backup/", "stand/"];

/// One page of a repo's branches, in GitHub's order (which is not by date), each with how many
/// pull requests (of any state) it has had, how far it is ahead of the default branch, and who made its tip.
/// `compare` runs from the branch to the default branch, so its `behindBy` is what the branch has
/// that the default branch does not.
const LOOSE_QUERY: &str = "query($owner:String!,$name:String!,$default:String!){repository(owner:$owner,name:$name){refs(refPrefix:\"refs/heads/\",first:100,orderBy:{field:TAG_COMMIT_DATE,direction:DESC}){totalCount nodes{name associatedPullRequests(first:1){totalCount} compare(headRef:$default){behindBy} target{... on Commit{committedDate author{user{login}} committer{user{login}}}}}}}}";

/// A branch that was cut and never served: commits ahead of the default branch, no pull request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LooseBranch {
    pub name: String,
    /// commits it has that the default branch does not
    pub ahead_by: u64,
    /// the day of its tip commit (`YYYY-MM-DD`)
    pub last_commit: String,
}

/// The loose branches of one repo.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LooseRow {
    /// the repo's name, without its owner
    pub repo: String,
    /// those whose tip is from the last [`LOOSE_DAYS`] days, latest tip first
    pub branches: Vec<LooseBranch>,
    /// how many more are older than that: counted, never named
    pub older: u64,
    /// the repo has more branches than the one page read (100), so there may be more of either
    pub more: bool,
}

/// The loose branches of `user` in `repos` (as [`repos`] lists them): a branch that is ahead of
/// the default branch, has never had a pull request, is not `branch`, the default branch or one
/// of [`LOOSE_NOT`], and whose tip commit `user` wrote or committed over [`LOOSE_GRACE_SECS`] ago.
/// Only a repo pushed to in the last [`LOOSE_DAYS`] days is asked, one GraphQL read each; a repo
/// that is gone by then (a null `repository`) is skipped, and a repo with none is left out.
///
/// Limits, all on the quiet side: the age is the tip commit's date, not the day it was pushed; a
/// commit whose email GitHub ties to no account has no login, so it is nobody's; and of a repo
/// with more than one page of branches only that page is read (`more` says so).
pub fn loose(post: Post, owner: &str, repos: &[Value], branch: &str, user: &str, now: u64) -> Result<Vec<LooseRow>> {
    let since = iso_day(now.saturating_sub(LOOSE_DAYS * 86400));
    let settled = iso_second(now.saturating_sub(LOOSE_GRACE_SECS));
    let is = |login: &Value| login.as_str().is_some_and(|l| l.eq_ignore_ascii_case(user));
    let mut out = vec![];
    for r in repos {
        let (Some(name), Some(default)) = (r["name"].as_str(), r["default_branch"].as_str()) else {
            continue;
        };
        if day(r["pushed_at"].as_str().unwrap_or("")) < since.as_str() {
            continue;
        }
        let data = post(&json!({"query": LOOSE_QUERY, "variables": {"owner": owner, "name": name, "default": default}}))?;
        if data["repository"].is_null() {
            continue;
        }
        let refs = &data["repository"]["refs"];
        let Some(nodes) = refs["nodes"].as_array() else {
            anyhow::bail!("GraphQL repository({owner}/{name}).refs: no branches in the reply");
        };
        let mut older = 0;
        // (the tip's whole timestamp, the branch): sorted below, since GitHub's order is not by date
        let mut named: Vec<(&str, LooseBranch)> = vec![];
        for n in nodes {
            let b = n["name"].as_str().unwrap_or("");
            let ahead_by = n["compare"]["behindBy"].as_u64().unwrap_or(0);
            let tip = &n["target"];
            let at = tip["committedDate"].as_str().unwrap_or("");
            let his = is(&tip["author"]["user"]["login"]) || is(&tip["committer"]["user"]["login"]);
            let served = n["associatedPullRequests"]["totalCount"].as_u64().unwrap_or(0) > 0;
            let never = b.is_empty() || b == default || b == branch || LOOSE_NOT.iter().any(|p| b.starts_with(*p));
            if never || ahead_by == 0 || !his || served || at > settled.as_str() {
                continue;
            }
            if day(at) < since.as_str() {
                older += 1;
            } else {
                named.push((at, LooseBranch { name: b.to_string(), ahead_by, last_commit: day(at).to_string() }));
            }
        }
        named.sort_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        if !named.is_empty() || older > 0 {
            out.push(LooseRow {
                repo: name.to_string(),
                branches: named.into_iter().map(|(_, b)| b).collect(),
                older,
                more: refs["totalCount"].as_u64().unwrap_or(0) > nodes.len() as u64,
            });
        }
    }
    Ok(out)
}

/// A repo's default branch with the kinds of rule on it, and one page of its open pull requests,
/// newest first, each with its author, whether it is a draft, its base, whether it merges cleanly, what
/// review has decided, the signature of every commit (the first 100), and its head commit's
/// checks. Only rulesets are read; classic branch protection is not, so a repo that asks for
/// signed commits that way has nothing on the counter.
const COUNTER_QUERY: &str = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){defaultBranchRef{name rules(first:100){nodes{type}}} pullRequests(states:OPEN,first:100,orderBy:{field:CREATED_AT,direction:DESC}){totalCount nodes{number isDraft baseRefName mergeable reviewDecision author{login} all:commits(first:100){totalCount nodes{commit{signature{isValid}}}} head:commits(last:1){nodes{commit{statusCheckRollup{state}}}}}}}}";

/// The pull requests of one repo that are on the counter: plated, and waiting only for his key.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CounterRow {
    /// the repo's name, without its owner
    pub repo: String,
    /// the numbers of those pull requests, newest first; never empty
    pub numbers: Vec<u64>,
    /// the repo has more open pull requests than the one page read (100), so there may be more
    pub more: bool,
}

/// For each repo of `owner` named in `names`, the open pull requests of `user` that wait only on
/// his key: ready for review, on the default branch, no conflict with it, no review asked for or
/// asking for changes, every check that reported on the head commit passed, the default branch's
/// rules require signed commits, and at least one of its commits has no valid signature (a pull
/// request of over 100 commits counts as having one). One GraphQL read for each name; a repo with
/// none is left out.
///
/// What this cannot see: a required check that never reported (the rollup only holds checks that
/// did), and a stack, where every pull request targets the default branch, so a child is counted
/// while its parent is still open. A null `repository` is skipped, but `gh` fails the whole read
/// when a repo has gone, so in practice that is an error for the caller to report.
pub fn counter(post: Post, owner: &str, names: &[String], user: &str) -> Result<Vec<CounterRow>> {
    let mut out = vec![];
    for name in names {
        let data = post(&json!({"query": COUNTER_QUERY, "variables": {"owner": owner, "name": name}}))?;
        let repo = &data["repository"];
        if repo.is_null() {
            continue;
        }
        let Some(nodes) = repo["pullRequests"]["nodes"].as_array() else {
            anyhow::bail!("GraphQL repository({owner}/{name}).pullRequests: no pull requests in the reply");
        };
        let default = repo["defaultBranchRef"]["name"].as_str().unwrap_or("");
        let signed_only = repo["defaultBranchRef"]["rules"]["nodes"]
            .as_array()
            .is_some_and(|rules| rules.iter().any(|r| r["type"] == "REQUIRED_SIGNATURES"));
        if !signed_only {
            continue;
        }
        let numbers: Vec<u64> = nodes
            .iter()
            .filter(|p| {
                let head = &p["head"]["nodes"][0]["commit"];
                let all = &p["all"];
                let commits = all["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let unsigned = commits.is_empty()
                    || all["totalCount"].as_u64().unwrap_or(0) > commits.len() as u64
                    || commits.iter().any(|c| c["commit"]["signature"]["isValid"] != true);
                p["author"]["login"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(user))
                    && p["isDraft"] == false
                    && p["baseRefName"] == default
                    && p["mergeable"] != "CONFLICTING"
                    && p["reviewDecision"] != "REVIEW_REQUIRED"
                    && p["reviewDecision"] != "CHANGES_REQUESTED"
                    && head["statusCheckRollup"]["state"] == "SUCCESS"
                    && unsigned
            })
            .filter_map(|p| p["number"].as_u64())
            .collect();
        if !numbers.is_empty() {
            out.push(CounterRow {
                repo: name.clone(),
                numbers,
                more: repo["pullRequests"]["totalCount"].as_u64().unwrap_or(0) > nodes.len() as u64,
            });
        }
    }
    Ok(out)
}

/// (ready, draft): the open PRs of `repo` whose author is `user`.
pub fn open_prs(get: Get, repo: &str, user: &str) -> Result<(u64, u64)> {
    Ok(count_pulls(&open_pulls(get, repo, user)?))
}

/// A repo of the owner that does not have the branch but where the user has open PRs: work that is
/// ordinary pull requests, not a wip. It has no plan and no compare, only what the repo listing
/// and its PR list say.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoWipRow {
    pub repo: String,
    pub default_branch: String,
    /// the user's open PRs there, in GitHub's order; never empty
    pub pulls: Vec<Pull>,
    pub private: bool,
    pub description: Option<String>,
    pub language: Option<String>,
    /// when the repo was last pushed to, any branch (ISO 8601); from the repo listing
    pub pushed_at: String,
}

/// One row per repo of `owner` that has `branch`; a repo without it is skipped (its branch lookup
/// is a 404), any other failure is an error.
pub fn shop(get: Get, owner: &str, branch: &str, user: &str) -> Result<Vec<ShopRow>> {
    Ok(shop_all(get, owner, branch, user)?.0)
}

/// [`shop`]'s rows, and beside them every repo of `owner` without `branch` where `user` has an
/// open PR ([`NoWipRow`]). At least one more read (the open PRs, paged) for each repo without the
/// branch; a 404 there skips the repo, any other failure is an error. The bakehouse policy does
/// not apply to these.
pub fn shop_all(get: Get, owner: &str, branch: &str, user: &str) -> Result<(Vec<ShopRow>, Vec<NoWipRow>)> {
    let listed = repos(get, owner, user)?;
    shop_of(get, owner, branch, user, &listed)
}

/// [`shop_all`] over a repo listing already read ([`repos`]), so a caller that needs the listing
/// for something else as well reads it once.
pub fn shop_of(
    get: Get,
    owner: &str,
    branch: &str,
    user: &str,
    listed: &[Value],
) -> Result<(Vec<ShopRow>, Vec<NoWipRow>)> {
    let mut rows = vec![];
    let mut no_wip = vec![];
    for r in listed {
        let name = r["name"].as_str().unwrap_or_default().to_string();
        let default = r["default_branch"].as_str().unwrap_or_default().to_string();
        let repo = format!("{owner}/{name}");
        let tip = match get(&format!("/repos/{repo}/branches/{}", enc(branch).replace("%2F", "/"))) {
            Ok(v) => v,
            Err(e) if is_not_found(&e) => {
                // a repo that answers 404 here too (gone, or not readable) is skipped, as its branch was
                let pulls = match open_pulls(get, &repo, user) {
                    Ok(p) => p,
                    Err(e) if is_not_found(&e) => continue,
                    Err(e) => return Err(e),
                };
                if !pulls.is_empty() {
                    no_wip.push(NoWipRow {
                        repo: name,
                        default_branch: default,
                        pulls,
                        private: r["private"].as_bool().unwrap_or(false),
                        description: r["description"].as_str().map(str::to_string),
                        language: r["language"].as_str().map(str::to_string),
                        pushed_at: r["pushed_at"].as_str().unwrap_or("").into(),
                    });
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        let cmp = get(&compare_path(&repo, &default, branch))?;
        let pulls = open_pulls(get, &repo, user)?;
        let (prs_ready, prs_draft) = count_pulls(&pulls);
        let plan = plan_text(get, &repo, branch)?;
        let (wips, wips_more) = other_wips(get, &repo, branch)?;
        rows.push(ShopRow {
            repo: name,
            default_branch: default,
            ahead_by: cmp["ahead_by"].as_u64().unwrap_or(0),
            behind_by: cmp["behind_by"].as_u64().unwrap_or(0),
            status: cmp["status"].as_str().unwrap_or("").into(),
            last_commit: tip["commit"]["commit"]["committer"]["date"]
                .as_str()
                .unwrap_or("")
                .into(),
            prs_ready,
            prs_draft,
            pulls,
            private: r["private"].as_bool().unwrap_or(false),
            description: r["description"].as_str().map(str::to_string),
            language: r["language"].as_str().map(str::to_string),
            pushed_at: r["pushed_at"].as_str().unwrap_or("").into(),
            plan_slices: plan.as_deref().map(count_slices),
            other_wips: wips,
            other_wips_more: wips_more,
            take_aways: plan.as_deref().map(take_aways).unwrap_or_default(),
        });
    }
    Ok((rows, no_wip))
}

/// Unix seconds as GitHub writes a moment: `YYYY-MM-DDTHH:MM:SSZ`.
fn iso_second(unix: u64) -> String {
    format!("{}T{:02}:{:02}:{:02}Z", iso_day(unix), unix % 86400 / 3600, unix % 3600 / 60, unix % 60)
}

/// `YYYY-MM-DD` of an ISO timestamp.
fn day(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

/// The plan fact in words: how many slices, or that the branch has no plan file.
fn plan_words(r: &ShopRow) -> String {
    match r.plan_slices {
        Some(n) => format!("{n} slice(s) planned"),
        None => format!("no plan at {PLAN_PATH}"),
    }
}

/// The other wip branches in words: their names, `and more` past the cap, `none` when alone.
fn other_wips_words(r: &ShopRow) -> String {
    if r.other_wips.is_empty() {
        return "none".into();
    }
    let more = if r.other_wips_more { " and more" } else { "" };
    format!("{}{more}", r.other_wips.join(", "))
}

/// The text form: one plain sentence-like line per repo (no columns, nothing to realign).
pub fn render(owner: &str, branch: &str, rows: &[ShopRow]) -> String {
    let mut s = format!("{owner}: {} repo(s) with {branch}\n", rows.len());
    for r in rows {
        s.push_str(&format!(
            "{}: {}, {} ahead, {} behind {}, last commit {}, open PRs: {} ready, {} draft, {}, other wip branches: {}\n",
            r.repo,
            r.status,
            r.ahead_by,
            r.behind_by,
            r.default_branch,
            day(&r.last_commit),
            r.prs_ready,
            r.prs_draft,
            plan_words(r),
            other_wips_words(r)
        ));
    }
    s
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// One self-contained page: no script, no external asset, a real table with a caption and column
/// headers, and each repo name a row header. `generated` is shown as text (an ISO date).
pub fn html(owner: &str, branch: &str, rows: &[ShopRow], generated: &str) -> String {
    let mut s = String::new();
    s.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    s.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    s.push_str("<title>Cake shop</title>\n<style>\n");
    s.push_str(":root{color-scheme:light dark}\n");
    s.push_str("body{font:1rem/1.5 system-ui,sans-serif;margin:1rem auto;max-width:60rem;padding:0 1rem}\n");
    s.push_str("table{border-collapse:collapse;width:100%}\n");
    s.push_str("caption{text-align:left;font-weight:bold;padding:.5rem 0}\n");
    s.push_str("th,td{border:1px solid;padding:.4rem .6rem;text-align:left}\n");
    s.push_str("td.n{text-align:right}\n</style>\n</head>\n<body>\n<main>\n<h1>Cake shop</h1>\n");
    s.push_str(&format!(
        "<p>Branch {} of every {} repo that has it, against that repo's default branch. Generated {}.</p>\n",
        esc(branch),
        esc(owner),
        esc(generated)
    ));
    s.push_str(&format!(
        "<table>\n<caption>{} repo(s) of {} with {}</caption>\n<thead>\n<tr><th scope=\"col\">Repo</th><th scope=\"col\">Status</th><th scope=\"col\">Ahead</th><th scope=\"col\">Behind</th><th scope=\"col\">Against</th><th scope=\"col\">Last commit</th><th scope=\"col\">Ready PRs</th><th scope=\"col\">Draft PRs</th><th scope=\"col\">Plan</th><th scope=\"col\">Other wip branches</th></tr>\n</thead>\n<tbody>\n",
        rows.len(),
        esc(owner),
        esc(branch)
    ));
    for r in rows {
        s.push_str(&format!(
            "<tr><th scope=\"row\">{}</th><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td><td>{}</td></tr>\n",
            esc(&r.repo),
            esc(&r.status),
            r.ahead_by,
            r.behind_by,
            esc(&r.default_branch),
            esc(day(&r.last_commit)),
            r.prs_ready,
            r.prs_draft,
            esc(&plan_words(r)),
            esc(&other_wips_words(r))
        ));
    }
    s.push_str("</tbody>\n</table>\n</main>\n</body>\n</html>\n");
    s
}

/// `YYYY-MM-DD` (UTC) of unix seconds.
pub fn iso_day(unix: u64) -> String {
    let z = (unix / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The login of the authenticated user.
pub fn login(get: Get) -> Result<String> {
    let v: Value = get("/user")?;
    v["login"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("GET /user: no login"))
}
