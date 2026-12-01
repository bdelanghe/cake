//! `cake shop`: every repo of an owner that has a given branch (`wip/<user>`), and where that
//! branch stands against the repo's default branch. Reads only, through the same caller-supplied
//! `get` as `cake fetch` and `cake status`.

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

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
    /// From the repo listing already fetched by `repos`: no extra call per repo.
    pub private: bool,
    pub description: Option<String>,
    pub language: Option<String>,
    /// when the repo was last pushed to, any branch (ISO 8601); from the repo listing
    pub pushed_at: String,
}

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

/// (ready, draft): the open PRs of `repo` whose author is `user`.
pub fn open_prs(get: Get, repo: &str, user: &str) -> Result<(u64, u64)> {
    let (mut ready, mut draft) = (0, 0);
    for p in get_all(get, &format!("/repos/{repo}/pulls?state=open"), None)? {
        if p["user"]["login"] != user {
            continue;
        }
        if p["draft"] == true {
            draft += 1;
        } else {
            ready += 1;
        }
    }
    Ok((ready, draft))
}

/// One row per repo of `owner` that has `branch`; a repo without it is skipped (its branch lookup
/// is a 404), any other failure is an error.
pub fn shop(get: Get, owner: &str, branch: &str, user: &str) -> Result<Vec<ShopRow>> {
    let mut rows = vec![];
    for r in repos(get, owner, user)? {
        let name = r["name"].as_str().unwrap_or_default().to_string();
        let default = r["default_branch"].as_str().unwrap_or_default().to_string();
        let repo = format!("{owner}/{name}");
        let tip = match get(&format!("/repos/{repo}/branches/{}", enc(branch).replace("%2F", "/"))) {
            Ok(v) => v,
            Err(e) if is_not_found(&e) => continue,
            Err(e) => return Err(e),
        };
        let cmp = get(&compare_path(&repo, &default, branch))?;
        let (prs_ready, prs_draft) = open_prs(get, &repo, user)?;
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
            private: r["private"].as_bool().unwrap_or(false),
            description: r["description"].as_str().map(str::to_string),
            language: r["language"].as_str().map(str::to_string),
            pushed_at: r["pushed_at"].as_str().unwrap_or("").into(),
        });
    }
    Ok(rows)
}

/// `YYYY-MM-DD` of an ISO timestamp.
fn day(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

/// The text form: one plain sentence-like line per repo (no columns, nothing to realign).
pub fn render(owner: &str, branch: &str, rows: &[ShopRow]) -> String {
    let mut s = format!("{owner}: {} repo(s) with {branch}\n", rows.len());
    for r in rows {
        s.push_str(&format!(
            "{}: {}, {} ahead, {} behind {}, last commit {}, open PRs: {} ready, {} draft\n",
            r.repo,
            r.status,
            r.ahead_by,
            r.behind_by,
            r.default_branch,
            day(&r.last_commit),
            r.prs_ready,
            r.prs_draft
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
        "<table>\n<caption>{} repo(s) of {} with {}</caption>\n<thead>\n<tr><th scope=\"col\">Repo</th><th scope=\"col\">Status</th><th scope=\"col\">Ahead</th><th scope=\"col\">Behind</th><th scope=\"col\">Against</th><th scope=\"col\">Last commit</th><th scope=\"col\">Ready PRs</th><th scope=\"col\">Draft PRs</th></tr>\n</thead>\n<tbody>\n",
        rows.len(),
        esc(owner),
        esc(branch)
    ));
    for r in rows {
        s.push_str(&format!(
            "<tr><th scope=\"row\">{}</th><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>\n",
            esc(&r.repo),
            esc(&r.status),
            r.ahead_by,
            r.behind_by,
            esc(&r.default_branch),
            esc(day(&r.last_commit)),
            r.prs_ready,
            r.prs_draft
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
