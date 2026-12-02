//! A bakehouse: everything an owner (a GitHub user or organization) bakes, as the shop's
//! storefront shows it. One GraphQL read, paged: every non-archived repo the token can see, each
//! with its default branch's last commit (the rank), whether it is a fork or a mirror, the push
//! rights the token has (whether cake could serve there at all), its languages and topics (the
//! chips, with GitHub's own language colours), the packages of its workspace (`crates/*` and
//! `packages/*` on the default branch: the boxes), and its description as GitHub renders it (so
//! the page shows GitHub's markdown without rendering any itself).
//!
//! Nothing here is words for the page: counts, flags, names and GitHub's own HTML. The page words
//! them. Which repos stand in the window is the owner's [`Policy`]: forks, mirrors, and a recency
//! window on the last commit; what is left out is counted, never silently dropped.
//!
//! GitHub's package registry is not read: listing it needs the `read:packages` scope, which the
//! fleet's tokens do not carry. A workspace's packages are what the repo itself declares.

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

/// One GraphQL request: the body (`query`, `variables`) in, the reply's `data` out. A reply with
/// `errors` is the caller's error to raise.
pub type Post<'a> = &'a mut dyn FnMut(&Value) -> Result<Value>;

/// Which of an owner's repos stand in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Policy {
    /// leave out forks
    pub no_forks: bool,
    /// leave out mirrors
    pub no_mirrors: bool,
    /// leave out repos whose default branch's last commit is older than this many days
    pub recent_days: Option<u64>,
}

/// A language chip: GitHub's name and colour (linguist's), and its share of the repo's code.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Chip {
    pub name: String,
    pub color: Option<String>,
    /// whole percent of the repo's bytes, as GitHub's language bar rounds
    pub percent: u64,
}

/// Whether cake could serve slices in a repo, from what the token may do there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Serve {
    /// push rights: a slice's branch can be pushed and its PR opened
    Can,
    /// read only (no push rights yet): its cake can be cut but not served
    CannotYet,
    /// every slice of the plan on its wip is a take-away for another repo: nothing is served here
    Never,
}

/// A take-away another repo of the owner holds for this one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TakeAwayIn {
    /// the repo whose plan holds it
    pub from: String,
    pub slice: String,
    pub title: String,
}

/// One repo in the window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cake {
    pub name: String,
    pub private: bool,
    pub fork: bool,
    pub mirror: bool,
    pub default_branch: Option<String>,
    /// committer date of the default branch's tip (ISO 8601): the rank
    pub last_commit: Option<String>,
    /// GitHub's `viewerPermission` for the token: ADMIN, MAINTAIN, WRITE, TRIAGE or READ
    pub permission: String,
    pub serve: Serve,
    /// the description as GitHub renders it (`descriptionHTML`), read when the snapshot is taken;
    /// `None` when the repo has no description
    pub description_html: Option<String>,
    pub languages: Vec<Chip>,
    pub topics: Vec<String>,
    /// `crates/<name>` and `packages/<name>` directories on the default branch
    pub packages: Vec<String>,
    /// take-aways other repos' plans hold for this one ([`join`])
    pub take_aways_in: Vec<TakeAwayIn>,
}

/// Joins the shop rows (each repo's wip and its plan) into the storefront: every take-away a
/// plan labels for a repo in the window is listed on that repo's cake, and a repo whose plan is
/// all take-aways (as many as its slices, at least one) is never served.
pub fn join(bh: &mut Bakehouse, rows: &[crate::shop::ShopRow]) {
    for r in rows {
        let slices: std::collections::BTreeSet<&str> =
            r.take_aways.iter().map(|t| t.slice.as_str()).collect();
        let all_take_aways = !slices.is_empty() && r.plan_slices == Some(slices.len() as u64);
        match bh.cakes.iter_mut().find(|c| c.name == r.repo) {
            Some(c) if all_take_aways => c.serve = Serve::Never,
            _ => {}
        }
        for t in &r.take_aways {
            if let Some(c) = bh.cakes.iter_mut().find(|c| c.name == t.for_repo) {
                c.take_aways_in.push(TakeAwayIn {
                    from: r.repo.clone(),
                    slice: t.slice.clone(),
                    title: t.title.clone(),
                });
            }
        }
    }
}

/// What the policy left out of the window, by reason (a repo is counted under its first reason:
/// mirror, then fork, then stale).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct LeftOut {
    pub mirrors: u64,
    pub forks: u64,
    pub stale: u64,
}

/// The storefront's art, seeded from the owner's name: the same owner always gets the same
/// storefront, two owners almost never the same one. Numbers only; the page draws them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Art {
    /// FNV-1a 64 of the owner's login, hex
    #[serde(serialize_with = "hex")]
    pub seed: u64,
    /// the awning's hue, 0..360
    pub hue: u64,
    /// awning stripes, 5..=9
    pub stripes: u64,
    /// window panes, 2..=4
    pub panes: u64,
    /// which of four sign shapes (0..4)
    pub sign: u64,
}

fn hex<S: serde::Serializer>(v: &u64, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&format!("{v:016x}"))
}

/// FNV-1a, 64 bit: small, stable across builds and platforms (unlike `DefaultHasher`).
pub fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The art for `owner`'s storefront.
pub fn art(owner: &str) -> Art {
    let seed = fnv1a(owner);
    Art {
        seed,
        hue: seed % 360,
        stripes: 5 + (seed >> 16) % 5,
        panes: 2 + (seed >> 24) % 3,
        sign: (seed >> 32) % 4,
    }
}

/// One owner's storefront.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bakehouse {
    pub owner: String,
    /// GitHub's `__typename`: `User` or `Organization`
    pub kind: String,
    /// non-archived repos the token can see (GitHub's `totalCount`)
    pub seen: u64,
    pub left_out: LeftOut,
    /// the recency window applied, in days
    pub recent_days: Option<u64>,
    pub art: Art,
    /// the window, most recent last commit first (name breaks a tie; no commit sorts last)
    pub cakes: Vec<Cake>,
}

/// The query: one page of an owner's non-archived repos, with what a storefront shows of each.
pub const QUERY: &str = "query($login: String!, $after: String) { repositoryOwner(login: $login) { __typename login repositories(first: 50, after: $after, ownerAffiliations: OWNER, isArchived: false) { totalCount pageInfo { hasNextPage endCursor } nodes { name isPrivate isFork isMirror viewerPermission descriptionHTML defaultBranchRef { name target { ... on Commit { committedDate } } } languages(first: 6, orderBy: {field: SIZE, direction: DESC}) { totalSize edges { size node { name color } } } repositoryTopics(first: 12) { nodes { topic { name } } } crates: object(expression: \"HEAD:crates\") { ... on Tree { entries { name type } } } packages: object(expression: \"HEAD:packages\") { ... on Tree { entries { name type } } } } } } }";

/// The directory entries of a tree object (`crates:` or `packages:` in [`QUERY`]), prefixed.
fn dirs(tree: &Value, prefix: &str) -> Vec<String> {
    tree["entries"]
        .as_array()
        .map(|es| {
            es.iter()
                .filter(|e| e["type"] == "tree")
                .filter_map(|e| e["name"].as_str())
                .filter(|n| !n.starts_with('.'))
                .map(|n| format!("{prefix}/{n}"))
                .collect()
        })
        .unwrap_or_default()
}

/// GitHub's `descriptionHTML` wraps even an empty description in a `<div>`: `None` for that.
fn description(html: &Value) -> Option<String> {
    let h = html.as_str()?.trim();
    let inner = h
        .strip_prefix("<div>")
        .and_then(|r| r.strip_suffix("</div>"))
        .unwrap_or(h);
    (!inner.trim().is_empty()).then(|| h.to_string())
}

/// One repo node of [`QUERY`] as a cake.
pub fn cake(n: &Value) -> Cake {
    let total = n["languages"]["totalSize"].as_u64().unwrap_or(0);
    let languages = n["languages"]["edges"]
        .as_array()
        .map(|es| {
            es.iter()
                .filter_map(|e| {
                    Some(Chip {
                        name: e["node"]["name"].as_str()?.to_string(),
                        color: e["node"]["color"].as_str().map(str::to_string),
                        percent: if total == 0 {
                            0
                        } else {
                            (e["size"].as_u64().unwrap_or(0) * 100 + total / 2) / total
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let topics = n["repositoryTopics"]["nodes"]
        .as_array()
        .map(|ts| {
            ts.iter()
                .filter_map(|t| t["topic"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut packages = dirs(&n["crates"], "crates");
    packages.extend(dirs(&n["packages"], "packages"));
    let permission = n["viewerPermission"].as_str().unwrap_or("READ").to_string();
    let serve = if matches!(permission.as_str(), "ADMIN" | "MAINTAIN" | "WRITE") {
        Serve::Can
    } else {
        Serve::CannotYet
    };
    Cake {
        name: n["name"].as_str().unwrap_or_default().to_string(),
        private: n["isPrivate"] == true,
        fork: n["isFork"] == true,
        mirror: n["isMirror"] == true,
        default_branch: n["defaultBranchRef"]["name"].as_str().map(str::to_string),
        last_commit: n["defaultBranchRef"]["target"]["committedDate"]
            .as_str()
            .map(str::to_string),
        permission,
        serve,
        description_html: description(&n["descriptionHTML"]),
        languages,
        topics,
        packages,
        take_aways_in: vec![],
    }
}

/// Days from 1970-01-01 to the `YYYY-MM-DD` that starts `iso`; `None` when it does not parse.
fn epoch_day(iso: &str) -> Option<i64> {
    let y: i64 = iso.get(0..4)?.parse().ok()?;
    let m: i64 = iso.get(5..7)?.parse().ok()?;
    let d: i64 = iso.get(8..10)?.parse().ok()?;
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

/// `owner`'s storefront as of `now` (unix seconds): every page of [`QUERY`], the policy applied,
/// ranked by the default branch's last commit.
pub fn bakehouse(post: Post, owner: &str, policy: Policy, now: u64) -> Result<Bakehouse> {
    let mut nodes: Vec<Value> = vec![];
    let mut kind: String;
    let mut seen: u64;
    let mut after = Value::Null;
    loop {
        let data = post(&json!({"query": QUERY, "variables": {"login": owner, "after": after}}))?;
        let o = &data["repositoryOwner"];
        if o.is_null() {
            bail!("GraphQL repositoryOwner({owner}): no such owner, or the token cannot see it");
        }
        kind = o["__typename"].as_str().unwrap_or_default().to_string();
        let repos = &o["repositories"];
        seen = repos["totalCount"].as_u64().unwrap_or(0);
        nodes.extend(repos["nodes"].as_array().cloned().unwrap_or_default());
        if repos["pageInfo"]["hasNextPage"] != true {
            break;
        }
        after = repos["pageInfo"]["endCursor"].clone();
        if after.is_null() {
            return Err(anyhow!(
                "GraphQL repositories({owner}): a next page with no cursor"
            ));
        }
    }
    let today = (now / 86400) as i64;
    let mut left_out = LeftOut::default();
    let mut cakes: Vec<Cake> = vec![];
    for c in nodes.iter().map(cake) {
        if policy.no_mirrors && c.mirror {
            left_out.mirrors += 1;
        } else if policy.no_forks && c.fork {
            left_out.forks += 1;
        } else if policy.recent_days.is_some_and(|days| {
            c.last_commit
                .as_deref()
                .and_then(epoch_day)
                .is_none_or(|d| today - d > days as i64)
        }) {
            left_out.stale += 1;
        } else {
            cakes.push(c);
        }
    }
    // most recent first; a repo with no commit (an empty default branch) last; then by name
    cakes.sort_by(|a, b| {
        b.last_commit
            .cmp(&a.last_commit)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Bakehouse {
        owner: owner.to_string(),
        kind,
        seen,
        left_out,
        recent_days: policy.recent_days,
        art: art(owner),
        cakes,
    })
}
