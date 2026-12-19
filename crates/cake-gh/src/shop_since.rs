//! The shop snapshot, refreshed as a patch: each `cake shop --out` run reads again only the repos
//! something touched, and keeps the rest of the snapshot it finds at `--out`.
//!
//! What a run knows from the last one is in the snapshot itself, as `shop_seen` ([`ShopSeen`]),
//! written in the same atomic rename as the rows: a cursor (the moment the last run began), and
//! for every listed repo when it was last read and its `pushed_at` then. A run with no usable
//! snapshot (none, another owner or branch, no `shop_seen`, rows an older cake wrote that do not
//! read back) sweeps every repo, as `cake shop --full` does.
//!
//! A repo is read again when it is touched ([`touched`]), in one of two tiers:
//! - hot, every run: never read before; pushed to since (its `pushed_at` moved, which also catches
//!   its default branch moving); named by the search for pull requests updated since the cursor
//!   ([`updated_since`], one search per owner, closed and merged ones included); or holding a hot
//!   pull request ([`hot_pull`]): updated in the last day ([`HOT_SECS`]), with checks not yet
//!   final, on the counter (what /attention raises), or the head a running land run is at;
//! - cold: everything else, once it was last read [`COLD_SECS`] ago (`--cold-secs`).
//!
//! A repo read again is read whole by [`shop_of`] (its open pull requests only), so a pull request
//! closed or merged since the cursor leaves the snapshot with no step of its own, and a repo that
//! left the listing (deleted, archived) leaves with its rows. One pull request named by an event
//! is read with [`shop_pr`] (`cake shop --only owner/repo#N`), whatever its tier.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bakehouse::Post;
use crate::read::{Get, enc};
use crate::shop::{NoWipRow, Pull, ShopRow, iso_second, shop_of};

/// How far before the cursor each search reaches: GitHub's search index lags a write by a little,
/// and the clock here may be a little off GitHub's. A pull request in the overlap that a repo's
/// last read already saw is not counted again ([`changed_repos`]).
pub const OVERLAP_SECS: u64 = 120;

/// A pull request updated this recently is hot.
pub const HOT_SECS: u64 = 86_400;

/// A cold repo is read again once its last read is this old (the default of `--cold-secs`).
pub const COLD_SECS: u64 = 3_600;

/// How each tier names itself to the cake hub (`X-Cake-Caller`), so /_cake/spend can tell them apart.
pub const CALLER_HOT: &str = "shop-hot";
pub const CALLER_COLD: &str = "shop-cold";
pub const CALLER_EVENT: &str = "shop-event";

/// One page of the search for pull requests updated since the cursor. More than this is a reason
/// to read every repo again, never a reason to page.
pub const SEARCH_MAX: usize = 100;

/// What the last run saw, kept in the snapshot as `shop_seen`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShopSeen {
    /// unix seconds at which the last run began; the next search asks for what was updated since
    /// then, less [`OVERLAP_SECS`]
    pub cursor: u64,
    /// unix seconds of the last full sweep
    pub full_at: u64,
    /// every listed repo, by name
    pub repos: BTreeMap<String, SeenRepo>,
}

/// One repo of a [`ShopSeen`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeenRepo {
    /// its `pushed_at` in the listing when it was last read
    pub pushed_at: String,
    /// unix seconds of its last read
    pub read_at: u64,
}

/// The snapshot a run patches: its rows, and what the run that wrote it saw.
#[derive(Debug, Clone, PartialEq)]
pub struct Prior {
    pub rows: Vec<ShopRow>,
    pub no_wip: Vec<NoWipRow>,
    pub seen: ShopSeen,
}

impl Prior {
    /// The snapshot `v` as a prior for `owner` and `branch`; `None` (a full sweep) when it is for
    /// another owner or branch, has no `shop_seen`, or its rows do not read back.
    pub fn from_snapshot(v: &Value, owner: &str, branch: &str) -> Option<Prior> {
        if v["owner"] != json!(owner) || v["branch"] != json!(branch) {
            return None;
        }
        let seen: ShopSeen = serde_json::from_value(v["shop_seen"].clone()).ok()?;
        if seen.cursor == 0 {
            return None;
        }
        let rows: Vec<ShopRow> = serde_json::from_value(v["repos"].clone()).ok()?;
        let no_wip: Vec<NoWipRow> = match &v["no_wip"] {
            Value::Null => vec![],
            w => serde_json::from_value(w.clone()).ok()?,
        };
        Some(Prior { rows, no_wip, seen })
    }
}

/// The pull requests a snapshot's `counter` names, as `repo#N`: they wait only on his key, which
/// is what /attention raises, so they are hot.
pub fn on_the_counter(snapshot: &Value) -> BTreeSet<String> {
    snapshot["counter"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| {
            let repo = c["repo"].as_str().unwrap_or("");
            c["numbers"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(move |n| format!("{repo}#{n}"))
        })
        .collect()
}

/// Is pull request `p` of `repo` hot at `now`: named in `named` (`repo#N`: on the counter, or the
/// head of a running land run), its checks not final (`pending` or `expected`), or updated in the
/// last [`HOT_SECS`].
pub fn hot_pull(repo: &str, p: &Pull, named: &BTreeSet<String>, now: u64) -> bool {
    let since = iso_second(now.saturating_sub(HOT_SECS));
    named.contains(&format!("{repo}#{}", p.number))
        || matches!(p.checks.as_deref(), Some("pending" | "expected"))
        || p.updated_at.as_deref().is_some_and(|u| u >= since.as_str())
}

/// The pull requests of `user` in `owner`'s repos updated since `cursor` less [`OVERLAP_SECS`],
/// open or not, latest first: one search (its own, smaller rate limit). `None` when there are
/// more than one page holds or the search stopped early: then every repo counts as touched.
pub fn updated_since(get: Get, owner: &str, user: &str, cursor: u64) -> Result<Option<Vec<Value>>> {
    let since = iso_second(cursor.saturating_sub(OVERLAP_SECS));
    let q = format!("is:pr user:{owner} author:{user} updated:>={since}");
    let path = format!("/search/issues?q={}&sort=updated&order=desc&per_page={SEARCH_MAX}", enc(&q));
    let v = get(&path)?;
    let items = v["items"].as_array().ok_or_else(|| anyhow::anyhow!("GET {path}: no items"))?;
    let whole = v["total_count"].as_u64().unwrap_or(0) <= items.len() as u64 && v["incomplete_results"] != true;
    Ok(whole.then(|| items.clone()))
}

/// The repos the search's `items` touch: each item's repo, unless that repo's last read began
/// after the item was updated (less [`OVERLAP_SECS`]), which already saw it.
pub fn changed_repos(items: &[Value], seen: &ShopSeen) -> BTreeSet<String> {
    items
        .iter()
        .filter_map(|i| {
            let repo = i["repository_url"].as_str()?.rsplit('/').next()?;
            let at = i["updated_at"].as_str().unwrap_or("");
            let fresh = match seen.repos.get(repo) {
                None => true,
                Some(s) => at >= iso_second(s.read_at.saturating_sub(OVERLAP_SECS)).as_str(),
            };
            fresh.then(|| repo.to_string())
        })
        .collect()
}

/// The listed repos to read again, as (hot, cold), each in listing order (the module's rules).
/// `changed`: the repos the search touched; `None` touches every repo.
pub fn touched(
    listed: &[Value],
    prior: &Prior,
    changed: Option<&BTreeSet<String>>,
    named: &BTreeSet<String>,
    now: u64,
    cold_secs: u64,
) -> (Vec<Value>, Vec<Value>) {
    let mut hot = vec![];
    let mut cold = vec![];
    for r in listed {
        let Some(name) = r["name"].as_str() else {
            continue;
        };
        let pushed_at = r["pushed_at"].as_str().unwrap_or("");
        let pulls = prior
            .rows
            .iter()
            .filter(|row| row.repo == name)
            .flat_map(|row| row.pulls.iter())
            .chain(prior.no_wip.iter().filter(|row| row.repo == name).flat_map(|row| row.pulls.iter()));
        let seen = prior.seen.repos.get(name);
        let is_hot = seen.is_none_or(|s| s.pushed_at != pushed_at)
            || changed.is_none_or(|c| c.contains(name))
            || pulls.into_iter().any(|p| hot_pull(name, p, named, now));
        if is_hot {
            hot.push(r.clone());
        } else if seen.is_some_and(|s| s.read_at.saturating_add(cold_secs) <= now) {
            cold.push(r.clone());
        }
    }
    (hot, cold)
}

/// The snapshot's rows with every repo in `read` or `gone` taken out and `rows`/`no_wip` (what was
/// read now) put in, by repo name as the listing sorts them. A repo read again whose pull requests
/// all closed, and that has no branch, is left with no row at all.
pub fn patch(
    prior_rows: Vec<ShopRow>,
    prior_no_wip: Vec<NoWipRow>,
    read: &BTreeSet<String>,
    gone: &BTreeSet<String>,
    rows: Vec<ShopRow>,
    no_wip: Vec<NoWipRow>,
) -> (Vec<ShopRow>, Vec<NoWipRow>) {
    let keep = |repo: &str| !read.contains(repo) && !gone.contains(repo);
    let mut out_rows: Vec<ShopRow> = prior_rows.into_iter().filter(|r| keep(r.repo.as_str())).chain(rows).collect();
    let mut out_no_wip: Vec<NoWipRow> =
        prior_no_wip.into_iter().filter(|r| keep(r.repo.as_str())).chain(no_wip).collect();
    out_rows.sort_by(|a, b| a.repo.cmp(&b.repo));
    out_no_wip.sort_by(|a, b| a.repo.cmp(&b.repo));
    (out_rows, out_no_wip)
}

/// What one run read and the snapshot it makes.
#[derive(Debug, Clone, PartialEq)]
pub struct Since {
    pub rows: Vec<ShopRow>,
    pub no_wip: Vec<NoWipRow>,
    pub seen: ShopSeen,
    /// the repos read again; `None` for a full sweep (every repo)
    pub read: Option<BTreeSet<String>>,
    /// how many repos each tier read
    pub hot: usize,
    pub cold: usize,
    /// why the search for updated pull requests failed, when it did: the run went on without it,
    /// and the cursor stayed where it was, so the next run asks again from there
    pub search_error: Option<String>,
}

impl Since {
    /// The run in one line, for the host loop's log.
    pub fn line(&self, owner: &str, listed: usize) -> String {
        let search = match &self.search_error {
            Some(e) => format!("; the search for updated pull requests failed ({e})"),
            None => String::new(),
        };
        match &self.read {
            None => format!("cake shop: {owner}: a full sweep of {listed} repo(s){search}"),
            Some(_) => format!(
                "cake shop: {owner}: {} hot and {} cold repo(s) read again of {listed}, the rest kept{search}",
                self.hot, self.cold
            ),
        }
    }
}

fn seen_repo(r: &Value, now: u64) -> Option<(String, SeenRepo)> {
    let name = r["name"].as_str()?.to_string();
    Some((name, SeenRepo { pushed_at: r["pushed_at"].as_str().unwrap_or("").to_string(), read_at: now }))
}

/// One run over the repo listing `listed` ([`crate::shop::repos`]): with no `prior`, a full sweep
/// through `cold` (as [`shop_of`]); else the search through `get`, then the hot repos through
/// `hot` and the cold ones due through `cold` ([`touched`]), patched into `prior` ([`patch`]).
/// `named`: the `repo#N` that are hot whatever their age ([`hot_pull`]). `now`, the moment this run
/// began, is the next cursor.
#[allow(clippy::too_many_arguments)]
pub fn shop_since(
    get: Get,
    hot: Post,
    cold: Post,
    owner: &str,
    branch: &str,
    user: &str,
    listed: &[Value],
    prior: Option<Prior>,
    named: &BTreeSet<String>,
    now: u64,
    cold_secs: u64,
) -> Result<Since> {
    let Some(prior) = prior else {
        let (rows, no_wip) = shop_of(cold, owner, branch, user, listed)?;
        let seen = ShopSeen { cursor: now, full_at: now, repos: listed.iter().filter_map(|r| seen_repo(r, now)).collect() };
        return Ok(Since { rows, no_wip, seen, read: None, hot: 0, cold: listed.len(), search_error: None });
    };
    let (changed, cursor, search_error) = match updated_since(get, owner, user, prior.seen.cursor) {
        Ok(Some(items)) => (Some(changed_repos(&items, &prior.seen)), now, None),
        Ok(None) => (None, now, None),
        Err(e) => (Some(BTreeSet::new()), prior.seen.cursor, Some(e.to_string())),
    };
    let (hot_listed, cold_listed) = touched(listed, &prior, changed.as_ref(), named, now, cold_secs);
    let (mut rows, mut no_wip) = (vec![], vec![]);
    if !hot_listed.is_empty() {
        let (r, w) = shop_of(hot, owner, branch, user, &hot_listed)?;
        rows.extend(r);
        no_wip.extend(w);
    }
    if !cold_listed.is_empty() {
        let (r, w) = shop_of(cold, owner, branch, user, &cold_listed)?;
        rows.extend(r);
        no_wip.extend(w);
    }
    let read: BTreeSet<String> =
        hot_listed.iter().chain(cold_listed.iter()).filter_map(|r| r["name"].as_str()).map(str::to_string).collect();
    let names: BTreeSet<&str> = listed.iter().filter_map(|r| r["name"].as_str()).collect();
    let gone: BTreeSet<String> = prior
        .rows
        .iter()
        .map(|r| r.repo.clone())
        .chain(prior.no_wip.iter().map(|r| r.repo.clone()))
        .filter(|r| !names.contains(r.as_str()))
        .collect();
    let mut seen = ShopSeen { cursor, full_at: prior.seen.full_at, repos: BTreeMap::new() };
    for r in listed {
        let Some((name, fresh)) = seen_repo(r, now) else {
            continue;
        };
        let kept = prior.seen.repos.get(&name).filter(|_| !read.contains(&name)).cloned();
        seen.repos.insert(name, kept.unwrap_or(fresh));
    }
    let (rows, no_wip) = patch(prior.rows, prior.no_wip, &read, &gone, rows, no_wip);
    Ok(Since { rows, no_wip, seen, read: Some(read), hot: hot_listed.len(), cold: cold_listed.len(), search_error })
}

/// One repo of `owner`, `repo`, read again because an event named a pull request of it, whatever
/// its tier, and patched into `prior`: the repo object through `get` (`GET /repos/{owner}/{repo}`,
/// for its default branch and `pushed_at`), its row through `post` (one [`shop_of`] read). The
/// cursor stays: the next run's search still covers everything since the last full run of it.
#[allow(clippy::too_many_arguments)]
pub fn shop_pr(
    get: Get,
    post: Post,
    owner: &str,
    branch: &str,
    user: &str,
    repo: &str,
    prior: Prior,
    now: u64,
) -> Result<Since> {
    let listed = get(&format!("/repos/{}/{}", enc(owner), enc(repo)))?;
    let (rows, no_wip) = shop_of(post, owner, branch, user, std::slice::from_ref(&listed))?;
    let read: BTreeSet<String> = BTreeSet::from([repo.to_string()]);
    let (rows, no_wip) = patch(prior.rows, prior.no_wip, &read, &BTreeSet::new(), rows, no_wip);
    let mut seen = prior.seen;
    if let Some((_, s)) = seen_repo(&listed, now) {
        seen.repos.insert(repo.to_string(), s);
    }
    Ok(Since { rows, no_wip, seen, read: Some(read), hot: 1, cold: 0, search_error: None })
}

/// `owner/repo#N` (or `repo#N`, taken as `owner`'s) as (repo, N), for `cake shop --only`; `None`
/// when it is not one, or names another owner.
pub fn parse_only(owner: &str, s: &str) -> Option<(String, u64)> {
    let (path, n) = s.rsplit_once('#')?;
    let n: u64 = n.parse().ok()?;
    let repo = match path.split_once('/') {
        Some((o, r)) if o.eq_ignore_ascii_case(owner) => r,
        Some(_) => return None,
        None => path,
    };
    (!repo.is_empty() && !repo.contains('/')).then(|| (repo.to_string(), n))
}

/// The plated repos, which the counter reads ([`crate::shop::counter`]): those with a wip and a
/// ready pull request of his, then those without a wip where one of his is not a draft.
pub fn plated(rows: &[ShopRow], no_wip: &[NoWipRow]) -> Vec<String> {
    let mut out: Vec<String> = rows.iter().filter(|r| r.prs_ready > 0).map(|r| r.repo.clone()).collect();
    out.extend(no_wip.iter().filter(|r| r.pulls.iter().any(|p| !p.draft)).map(|r| r.repo.clone()));
    out
}

/// The plated repos whose counter is read again: those read again (`read`), or all of them on a
/// full sweep or when the last snapshot has no counter (`prior` is its `counter`, not an array).
pub fn counter_fresh(prior: &Value, plated: &[String], read: Option<&BTreeSet<String>>) -> Vec<String> {
    match read {
        Some(read) if prior.is_array() => plated.iter().filter(|r| read.contains(*r)).cloned().collect(),
        _ => plated.to_vec(),
    }
}

/// The snapshot's `counter` or `next` (each a list of rows that name a `repo`), in `plated` order:
/// the rows just read (`rows`) for the repos in `fresh`, the last snapshot's (`prior`) for every
/// other plated repo. A repo no longer plated drops out.
pub fn counter_patch(prior: &Value, plated: &[String], fresh: &[String], rows: &Value) -> Value {
    let of = |v: &Value, name: &String| -> Vec<Value> {
        v.as_array().into_iter().flatten().filter(|r| r["repo"] == json!(name)).cloned().collect()
    };
    let mut out = vec![];
    for name in plated {
        out.extend(if fresh.contains(name) { of(rows, name) } else { of(prior, name) });
    }
    Value::Array(out)
}
