//! `cake shop`: every repo of an owner that has a given branch (`wip/<user>`), and where that
//! branch stands against the repo's default branch. Reads only: the repo listing through the same
//! caller-supplied `get` as `cake fetch` and `cake status`, the rest through GraphQL, one read per
//! [`BATCH`] repos ([`shop_of`]). With each row come two facts the shop page words: how
//! many slices the plan committed on the branch holds (`cake/live/pr.toml`), and the repo's other
//! `wip/` branches.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bakehouse::Post;
use crate::read::{Get, enc, get_all};

/// One repo that has the branch. Read back from a kept snapshot by the incremental refresh
/// ([`crate::shop_since`]); a field an older snapshot lacks comes back empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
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
    #[serde(default)]
    pub other_wips: Vec<String>,
    /// There are more other wip branches than `other_wips` names.
    #[serde(default)]
    pub other_wips_more: bool,
    /// The plan's slices labelled [`TAKE_AWAY`]`<repo>`: ideas cut here for another repo, never
    /// served here. Empty when the plan has none, is absent, or does not parse.
    #[serde(default)]
    pub take_aways: Vec<TakeAway>,
}

/// One open pull request by the user: a slice that is out of the cake, whether or not a plan cut it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub draft: bool,
    /// the branch it is served from (GitHub's `head.ref`)
    pub head_ref: String,
    /// its checks at the head, as GitHub rolls them up, in lower case (`success`, `failure`,
    /// `pending`, `error`, `expected`); `None` when it has none
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<String>,
    /// when GitHub last saw it change (`updatedAt`, ISO 8601): what makes it hot for a day
    /// ([`crate::shop_since::HOT_SECS`]). `None` in an older snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// The label that makes a slice a take-away for another repo: `take-away:<repo>`.
pub const TAKE_AWAY: &str = "take-away:";

/// One slice of a plan that is an idea for another repo of the same owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// How many repos one GraphQL read of [`shop_of`] covers: aliases `r0` to `r49`.
pub const BATCH: usize = 50;

/// How many open pull requests of a repo [`shop_of`] reads (its first page, newest first): the
/// user's among them are the ones the row names.
pub const PULLS_READ: usize = 100;

/// What [`shop_of`] reads of repo `i` of a batch, aliased `r<i>`: the branch's tip (its date, and
/// how it compares with the default branch `$d<i>`), the plan at the branch, the repo's `wip/`
/// branches (one more than can be named besides the branch itself) and its open pull requests.
/// `compare` runs from the branch to the default branch, so its `aheadBy` is what the default
/// branch has that the branch does not: GitHub's compare `behind_by` of `default...branch`.
fn heads_fields(i: usize) -> String {
    format!(
        "r{i}:repository(owner:$owner,name:$n{i}){{\
         wip:ref(qualifiedName:$ref){{target{{... on Commit{{committedDate}}}} compare(headRef:$d{i}){{aheadBy behindBy status}}}} \
         plan:object(expression:$plan){{... on Blob{{text}}}} \
         wips:refs(refPrefix:\"refs/heads/wip/\",first:{wips},orderBy:{{field:ALPHABETICAL,direction:ASC}}){{totalCount nodes{{name}}}} \
         pullRequests(states:OPEN,first:{PULLS_READ},orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{number title isDraft headRefName updatedAt author{{login}} commits(last:1){{nodes{{commit{{statusCheckRollup{{state}}}}}}}}}}}}}}",
        wips = OTHER_WIPS_MAX + 2,
    )
}

/// The `data` of a raw GraphQL reply to a [`heads_query`], when its only errors are repos not found
/// (each on a path that is one `r<i>` alias, which `data` then has as null, and [`shop_of`]
/// skips): a repo deleted, renamed or unreadable since it was listed is not a failed snapshot. Any
/// other error, a NOT_FOUND deeper in a repo included, is an error.
pub fn heads_data(reply: &Value) -> Result<Value> {
    let missing = |e: &Value| {
        e["type"] == "NOT_FOUND"
            && e["path"].as_array().is_some_and(|p| p.len() == 1 && p[0].as_str().is_some_and(|a| a.starts_with('r')))
    };
    match reply["errors"].as_array() {
        Some(errs) if !errs.iter().all(missing) => anyhow::bail!("POST /graphql: {reply}"),
        _ if !reply["errors"].is_null() && !reply["errors"].is_array() => anyhow::bail!("POST /graphql: {reply}"),
        _ => Ok(reply["data"].clone()),
    }
}

/// The one GraphQL read of a batch of repo names (each with its default branch): the query and
/// its variables.
pub fn heads_query(owner: &str, branch: &str, batch: &[(&str, &str)]) -> Value {
    let mut decl = String::from("$owner:String!,$ref:String!,$plan:String!");
    let mut fields = String::new();
    let mut vars = serde_json::Map::new();
    vars.insert("owner".into(), json!(owner));
    vars.insert("ref".into(), json!(format!("refs/heads/{branch}")));
    vars.insert("plan".into(), json!(format!("{branch}:{PLAN_PATH}")));
    for (i, (name, default)) in batch.iter().enumerate() {
        decl.push_str(&format!(",$n{i}:String!,$d{i}:String!"));
        fields.push_str(&heads_fields(i));
        fields.push(' ');
        vars.insert(format!("n{i}"), json!(name));
        vars.insert(format!("d{i}"), json!(default));
    }
    json!({"query": format!("query({decl}){{{fields}}}"), "variables": vars})
}

/// What one repo's part of a [`heads_query`] reply says.
#[derive(Debug, Clone, PartialEq)]
pub struct Heads {
    /// the branch's tip, `None` when the repo has no such branch
    pub tip: Option<Tip>,
    /// the plan's text at the branch, `None` when there is no such file (or no branch)
    pub plan: Option<String>,
    /// the repo's other `wip/` branches, at most [`OTHER_WIPS_MAX`], and whether there are more
    pub other_wips: (Vec<String>, bool),
    /// the user's open pull requests there, newest first
    pub pulls: Vec<Pull>,
}

/// Where the branch stands: as GitHub's REST compare of `default...branch` words it.
#[derive(Debug, Clone, PartialEq)]
pub struct Tip {
    pub ahead_by: u64,
    pub behind_by: u64,
    /// ahead, behind, diverged or identical
    pub status: String,
    /// committer date of the tip (ISO 8601)
    pub last_commit: String,
}

/// One repo's part of a [`heads_query`] reply (`r<i>`); `None` when the repo is null (gone, or not
/// readable). A plan that is there but not a text file is an error, never a count.
pub fn heads(repo: &Value, branch: &str, user: &str) -> Result<Option<Heads>> {
    if repo.is_null() {
        return Ok(None);
    }
    let wip = &repo["wip"];
    if !wip.is_null() && wip["compare"].is_null() {
        // GitHub could not compare the branch with the default branch (no common history): an
        // error, never a row that says nothing is ahead or behind
        anyhow::bail!("{branch}: no compare with the default branch");
    }
    let tip = (!wip.is_null()).then(|| {
        let c = &wip["compare"];
        // the compare runs the other way (branch to default): its ahead is the branch's behind
        let status = match c["status"].as_str().unwrap_or("") {
            "AHEAD" => "behind",
            "BEHIND" => "ahead",
            "DIVERGED" => "diverged",
            "IDENTICAL" => "identical",
            _ => "",
        };
        Tip {
            ahead_by: c["behindBy"].as_u64().unwrap_or(0),
            behind_by: c["aheadBy"].as_u64().unwrap_or(0),
            status: status.into(),
            last_commit: wip["target"]["committedDate"].as_str().unwrap_or("").into(),
        }
    });
    let plan = match &repo["plan"] {
        Value::Null => None,
        p => Some(
            p["text"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{PLAN_PATH} at {branch}: not a text file"))?
                .to_string(),
        ),
    };
    let mut wips: Vec<String> = repo["wips"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["name"].as_str())
        .map(|n| format!("wip/{n}"))
        .filter(|n| n != branch)
        .collect();
    // every wip branch the repo has, less the branch itself when it is one of them
    let total = repo["wips"]["totalCount"].as_u64().unwrap_or(0);
    let others = total.saturating_sub(u64::from(tip.is_some() && branch.starts_with("wip/")));
    let more = others > OTHER_WIPS_MAX as u64 || wips.len() > OTHER_WIPS_MAX;
    wips.truncate(OTHER_WIPS_MAX);
    let pulls = repo["pullRequests"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["author"]["login"] == user)
        .map(|p| Pull {
            number: p["number"].as_u64().unwrap_or(0),
            title: p["title"].as_str().unwrap_or("").into(),
            draft: p["isDraft"] == true,
            head_ref: p["headRefName"].as_str().unwrap_or("").into(),
            checks: p["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"]
                .as_str()
                .map(str::to_lowercase),
            updated_at: p["updatedAt"].as_str().map(str::to_string),
        })
        .collect();
    Ok(Some(Heads { tip, plan, other_wips: (wips, more), pulls }))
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LooseBranch {
    pub name: String,
    /// commits it has that the default branch does not
    pub ahead_by: u64,
    /// the day of its tip commit (`YYYY-MM-DD`)
    pub last_commit: String,
}

/// The loose branches of one repo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    Ok(loose_since(post, owner, repos, branch, user, now, None)?.0)
}

/// How long a [`LooseSeen`] may stand in for a read: a repo nobody pushed to is not read again
/// within this long of the last full read. What changes with no push shows up this late at most:
/// a pull request opened on a loose branch, a branch crossing [`LOOSE_GRACE_SECS`]. Fifteen
/// minutes is the shop loop's own interval, so a snapshot is never staler than the loop allowed.
pub const LOOSE_REUSE_SECS: u64 = 900;

/// What a [`loose`] read saw, kept in the snapshot as `loose_seen` so the next read can skip the
/// repos nobody pushed to since: when the last full read was made, and, for every repo it asked
/// (one with nothing loose too), that repo's `pushed_at` then and the row it found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LooseSeen {
    pub at: u64,
    pub repos: std::collections::BTreeMap<String, LooseSeenRepo>,
}

/// One repo of a [`LooseSeen`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LooseSeenRepo {
    pub pushed_at: String,
    /// `None`: nothing loose there
    pub row: Option<LooseRow>,
}

/// [`loose`], reusing `prior` (the last read's [`LooseSeen`]) for every repo whose `pushed_at` has
/// not moved, while `prior` is under [`LOOSE_REUSE_SECS`] old; an older one, or none, reads every
/// repo again. Returns the rows and what this read saw, for the next one.
pub fn loose_since(
    post: Post,
    owner: &str,
    repos: &[Value],
    branch: &str,
    user: &str,
    now: u64,
    prior: Option<&LooseSeen>,
) -> Result<(Vec<LooseRow>, LooseSeen)> {
    let prior = prior.filter(|p| now.saturating_sub(p.at) < LOOSE_REUSE_SECS);
    let mut seen = LooseSeen { at: prior.map_or(now, |p| p.at), repos: Default::default() };
    let since = iso_day(now.saturating_sub(LOOSE_DAYS * 86400));
    let settled = iso_second(now.saturating_sub(LOOSE_GRACE_SECS));
    let is = |login: &Value| login.as_str().is_some_and(|l| l.eq_ignore_ascii_case(user));
    let mut out = vec![];
    for r in repos {
        let (Some(name), Some(default)) = (r["name"].as_str(), r["default_branch"].as_str()) else {
            continue;
        };
        let pushed_at = r["pushed_at"].as_str().unwrap_or("");
        if day(pushed_at) < since.as_str() {
            continue;
        }
        if let Some(s) = prior.and_then(|p| p.repos.get(name)).filter(|s| s.pushed_at == pushed_at) {
            out.extend(s.row.clone());
            seen.repos.insert(name.to_string(), s.clone());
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
        let row = (!named.is_empty() || older > 0).then(|| LooseRow {
            repo: name.to_string(),
            branches: named.into_iter().map(|(_, b)| b).collect(),
            older,
            more: refs["totalCount"].as_u64().unwrap_or(0) > nodes.len() as u64,
        });
        out.extend(row.clone());
        seen.repos.insert(name.to_string(), LooseSeenRepo { pushed_at: pushed_at.to_string(), row });
    }
    Ok((out, seen))
}

/// A repo's default branch with the kinds of rule on it, and one page of its open pull requests,
/// newest first, each with its author, whether it is a draft, its base, whether it merges cleanly, what
/// review has decided, the signature of every commit (the first 100), and its head commit's
/// checks. Only rulesets are read; classic branch protection is not, so a repo that asks for
/// signed commits that way has nothing on the counter.
const COUNTER_QUERY: &str = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){defaultBranchRef{name rules(first:100){nodes{type}}} pullRequests(states:OPEN,first:100,orderBy:{field:CREATED_AT,direction:DESC}){totalCount nodes{number isDraft baseRefName mergeable reviewDecision author{login} labels(first:20){nodes{name}} all:commits(first:100){totalCount nodes{commit{signature{isValid}}}} head:commits(last:1){nodes{commit{oid statusCheckRollup{state}}}}}}}}";

/// What a pull request waits on next, named by the Changeling section that holds it
/// (bdelanghe/home `programs/changelist-sections.nix`), so its pipeline feed can place a pull
/// request by cake's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Step {
    /// labelled `held` or `no-automerge`: his word decides, whatever else it waits on
    #[serde(rename = "To sign")]
    Sign,
    /// a check failed, it conflicts with its base (where Changeling's rules have no conflict
    /// query: its To fix is "rebase through cake"), or review asked for changes
    #[serde(rename = "To fix")]
    Fix,
    /// a draft whose checks passed and that merges cleanly
    #[serde(rename = "To mark ready")]
    MarkReady,
    /// a check is still running
    #[serde(rename = "To wait on CI")]
    WaitOnCi,
    /// ready, on the default branch, merges cleanly, review not needed or not blocking, checks
    /// passed: auto-merge, or the land run when a commit is unsigned
    #[serde(rename = "To merge")]
    Merge,
}

/// One pull request of his and its next step.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepRow {
    /// the repo's name, without its owner
    pub repo: String,
    pub number: u64,
    pub step: Step,
    /// the head commit the step was read at, so whoever acts on it can check the head has not moved
    pub head: Option<String>,
}

/// The next step of one pull request node of `COUNTER_QUERY`, from its own fields and the repo's
/// default branch. None where no step is known: review required (who is asked is not read), a
/// pull request on another base (a stack), or a state none of the steps covers. A step is given
/// only where one is known. Labels come first, as Changeling's To sign comes first.
pub fn next_step(pr: &Value, default: &str) -> Option<Step> {
    let labels = pr["labels"]["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if labels.iter().any(|l| l["name"] == "held" || l["name"] == "no-automerge") {
        return Some(Step::Sign);
    }
    by_state(pr, default)
}

/// [`next_step`] from the pull request's state alone, labels aside.
fn by_state(pr: &Value, default: &str) -> Option<Step> {
    let checks = &pr["head"]["nodes"][0]["commit"]["statusCheckRollup"]["state"];
    let failed = checks == "FAILURE" || checks == "ERROR";
    let running = checks == "PENDING" || checks == "EXPECTED";
    let passed = checks == "SUCCESS";
    let conflict = pr["mergeable"] == "CONFLICTING";
    if failed || conflict || pr["reviewDecision"] == "CHANGES_REQUESTED" {
        return Some(Step::Fix);
    }
    if running {
        return Some(Step::WaitOnCi);
    }
    if !passed {
        return None;
    }
    if pr["isDraft"] == true {
        return Some(Step::MarkReady);
    }
    (pr["isDraft"] == false && pr["baseRefName"] == default && pr["reviewDecision"] != "REVIEW_REQUIRED")
        .then_some(Step::Merge)
}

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
    Ok(counter_and_steps(post, owner, names, user)?.0)
}

/// [`counter`], and from the same reads the next step of each of his open pull requests in those
/// repos ([`next_step`]), in each repo newest first. The counter is the pull requests whose state
/// alone is `To merge` (a held one stays on it, as before) in a repo whose default branch requires
/// signed commits, that have a commit without a valid signature.
pub fn counter_and_steps(
    post: Post,
    owner: &str,
    names: &[String],
    user: &str,
) -> Result<(Vec<CounterRow>, Vec<StepRow>)> {
    let mut out = vec![];
    let mut steps = vec![];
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
        let mut numbers: Vec<u64> = vec![];
        for p in nodes {
            let (Some(number), true) =
                (p["number"].as_u64(), p["author"]["login"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(user)))
            else {
                continue;
            };
            let all = &p["all"];
            let commits = all["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let unsigned = commits.is_empty()
                || all["totalCount"].as_u64().unwrap_or(0) > commits.len() as u64
                || commits.iter().any(|c| c["commit"]["signature"]["isValid"] != true);
            if by_state(p, default) == Some(Step::Merge) && signed_only && unsigned {
                numbers.push(number);
            }
            let Some(step) = next_step(p, default) else {
                continue;
            };
            steps.push(StepRow {
                repo: name.clone(),
                number,
                step,
                head: p["head"]["nodes"][0]["commit"]["oid"].as_str().map(str::to_string),
            });
        }
        if !numbers.is_empty() {
            out.push(CounterRow {
                repo: name.clone(),
                numbers,
                more: repo["pullRequests"]["totalCount"].as_u64().unwrap_or(0) > nodes.len() as u64,
            });
        }
    }
    Ok((out, steps))
}

/// A repo of the owner that does not have the branch but where the user has open PRs: work that is
/// ordinary pull requests, not a wip. It has no plan and no compare, only what the repo listing
/// and its PR list say.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// One row per repo of `owner` that has `branch`; a repo without it is skipped, any failure is an
/// error. The repo listing is read through `get`, the rest through `post` ([`shop_of`]).
pub fn shop(get: Get, post: Post, owner: &str, branch: &str, user: &str) -> Result<Vec<ShopRow>> {
    Ok(shop_all(get, post, owner, branch, user)?.0)
}

/// [`shop`]'s rows, and beside them every repo of `owner` without `branch` where `user` has an
/// open PR ([`NoWipRow`]). The bakehouse policy does not apply to these.
pub fn shop_all(get: Get, post: Post, owner: &str, branch: &str, user: &str) -> Result<(Vec<ShopRow>, Vec<NoWipRow>)> {
    let listed = repos(get, owner, user)?;
    shop_of(post, owner, branch, user, &listed)
}

/// The shop of ONE repo (`owner/name`): its row, or no row when it lacks `branch`. It never lists
/// the owner's repos and never asks who the caller is (`/user`), so a token that sees only this
/// repo (a workflow's own `GITHUB_TOKEN`) is enough, and no other repo of the owner is read. `user`
/// is whose open PRs are counted. The repo object is read through `get`, the rest through `post`
/// ([`shop_of`], one GraphQL read).
pub fn shop_one(
    get: Get,
    post: Post,
    repo: &str,
    branch: &str,
    user: &str,
) -> Result<Vec<ShopRow>> {
    let owner = repo.split('/').next().unwrap_or_default();
    let r = get(&format!("/repos/{repo}"))?;
    Ok(shop_of(post, owner, branch, user, std::slice::from_ref(&r))?.0)
}

/// [`shop_all`] over a repo listing already read ([`repos`]), so a caller that needs the listing
/// for something else as well reads it once. One GraphQL read ([`heads_query`]) for every
/// [`BATCH`] repos, never one call per repo: the branch's tip and compare, the plan, the other
/// wip branches and the open pull requests all come in it. A repo the reply has as null (gone
/// since it was listed, or not readable) is skipped: a `post` that reads GitHub passes such a
/// reply on through [`heads_data`] rather than failing on the error beside it. Of a repo with over [`PULLS_READ`] open pull
/// requests only the newest that many are read.
pub fn shop_of(
    post: Post,
    owner: &str,
    branch: &str,
    user: &str,
    listed: &[Value],
) -> Result<(Vec<ShopRow>, Vec<NoWipRow>)> {
    let mut rows = vec![];
    let mut no_wip = vec![];
    for chunk in listed.chunks(BATCH) {
        let names: Vec<(&str, &str)> = chunk
            .iter()
            .map(|r| (r["name"].as_str().unwrap_or_default(), r["default_branch"].as_str().unwrap_or_default()))
            .collect();
        let data = post(&heads_query(owner, branch, &names))?;
        for (i, r) in chunk.iter().enumerate() {
            let (name, default) = (names[i].0.to_string(), names[i].1.to_string());
            let Some(h) = heads(&data[format!("r{i}")], branch, user)
                .map_err(|e| anyhow::anyhow!("GraphQL repository({owner}/{name}): {e}"))?
            else {
                continue;
            };
            let Some(tip) = h.tip else {
                if !h.pulls.is_empty() {
                    no_wip.push(NoWipRow {
                        repo: name,
                        default_branch: default,
                        pulls: h.pulls,
                        private: r["private"].as_bool().unwrap_or(false),
                        description: r["description"].as_str().map(str::to_string),
                        language: r["language"].as_str().map(str::to_string),
                        pushed_at: r["pushed_at"].as_str().unwrap_or("").into(),
                    });
                }
                continue;
            };
            let (prs_ready, prs_draft) = count_pulls(&h.pulls);
            let (wips, wips_more) = h.other_wips;
            rows.push(ShopRow {
                repo: name,
                default_branch: default,
                ahead_by: tip.ahead_by,
                behind_by: tip.behind_by,
                status: tip.status,
                last_commit: tip.last_commit,
                prs_ready,
                prs_draft,
                pulls: h.pulls,
                private: r["private"].as_bool().unwrap_or(false),
                description: r["description"].as_str().map(str::to_string),
                language: r["language"].as_str().map(str::to_string),
                pushed_at: r["pushed_at"].as_str().unwrap_or("").into(),
                plan_slices: h.plan.as_deref().map(count_slices),
                other_wips: wips,
                other_wips_more: wips_more,
                take_aways: h.plan.as_deref().map(take_aways).unwrap_or_default(),
            });
        }
    }
    Ok((rows, no_wip))
}

/// Unix seconds as GitHub writes a moment: `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn iso_second(unix: u64) -> String {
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
