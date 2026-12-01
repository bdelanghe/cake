//! `cake shop`: the reads, against recorded replies (`tests/golden/github/shop`, and the toolpath
//! PR list the other goldens already hold).

mod common;

use cake_gh::shop::{html, iso_day, open_prs, render, repos, shop};
use common::golden;
use serde_json::{Value, json};

/// A GitHub that answers from the goldens: bdelanghe's repos (cake has the branch, brand does not,
/// one is archived) and cake's compare, tip and open PRs. Anything else is a 404, as on GitHub.
fn getter(p: &str) -> anyhow::Result<Value> {
    let path = p.split('?').next().unwrap();
    Ok(match path {
        "/user" => json!({ "login": "bdelanghe" }),
        "/user/repos" => golden("github/shop/repos-bdelanghe.json"),
        "/repos/bdelanghe/cake/branches/wip/bdelanghe" => {
            golden("github/shop/branch-cake-wip-bdelanghe.json")
        }
        "/repos/bdelanghe/cake/compare/main...wip/bdelanghe" => {
            golden("github/shop/compare-cake-main-wip-bdelanghe.json")
        }
        "/repos/bdelanghe/cake/pulls" => golden("github/shop/pulls-cake-open.json"),
        _ => anyhow::bail!("GET {p} -> 404: not found"),
    })
}

#[test]
fn the_shop_has_one_row_per_unarchived_repo_that_has_the_branch() {
    let rows = shop(&mut getter, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    // bdelanghe.github.io is archived, brand has no wip/bdelanghe
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.repo, "cake");
    assert_eq!(r.default_branch, "main");
    assert_eq!((r.ahead_by, r.behind_by, r.status.as_str()), (3, 16, "diverged"));
    assert_eq!(r.last_commit, "2026-11-10T02:52:36Z");
    assert_eq!((r.prs_ready, r.prs_draft), (0, 0));
    // from the repo listing already fetched by `repos`, no extra call per repo
    assert!(r.private);
    assert_eq!(r.description.as_deref(), Some("The unhinged wip planning tool"));
    assert_eq!(r.language.as_deref(), Some("Rust"));
    assert_eq!(r.pushed_at, "2026-11-10T02:52:36Z");
}

#[test]
fn archived_repos_are_not_listed() {
    let list = repos(&mut getter, "bdelanghe", "bdelanghe").unwrap();
    let names: Vec<&str> = list.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["brand", "cake"]);
}

#[test]
fn an_organization_is_read_before_a_users_public_repos() {
    let mut asked: Vec<String> = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        asked.push(p.into());
        if p.starts_with("/orgs/") {
            anyhow::bail!("GET {p} -> 404: not found");
        }
        Ok(json!([]))
    };
    repos(&mut get, "someone", "bdelanghe").unwrap();
    assert!(asked[0].starts_with("/orgs/someone/repos"), "{asked:?}");
    assert!(asked[1].starts_with("/users/someone/repos"), "{asked:?}");
}

#[test]
fn a_failure_that_is_not_a_missing_branch_is_an_error() {
    let mut get = |p: &str| -> anyhow::Result<Value> {
        if p.contains("/branches/") {
            anyhow::bail!("GET {p} -> 500: boom");
        }
        getter(p)
    };
    assert!(shop(&mut get, "bdelanghe", "wip/bdelanghe", "bdelanghe").is_err());
}

#[test]
fn open_prs_count_the_users_ready_and_draft_ones_only() {
    // toolpath's recorded open stack: #359 ready, #360..#370 draft, all by bdelanghe
    let mut prs: Vec<Value> = vec![];
    for b in [
        "pr-01-convo-breakdowns",
        "pr-02-goldens-core",
        "pr-06-resume-fixes",
        "pr-07-insta-goldens",
        "pr-08-resume-opencode",
        "pr-09-antigravity-format",
        "pr-10-opencode-session-ids",
        "pr-11-harness-formats",
        "pr-12-goldens-all-harnesses",
        "pr-13-webmock",
        "pr-14-claims-audit",
        "pr-15-no-secrets",
    ] {
        prs.extend(
            golden(&format!("github/toolpath/pulls-head-{b}.json"))
                .as_array()
                .unwrap()
                .clone(),
        );
    }
    let all = Value::Array(prs);
    let mut get = |_: &str| -> anyhow::Result<Value> { Ok(all.clone()) };
    assert_eq!(open_prs(&mut get, "empathic/toolpath", "bdelanghe").unwrap(), (1, 11));
    assert_eq!(open_prs(&mut get, "empathic/toolpath", "someone-else").unwrap(), (0, 0));
}

#[test]
fn the_text_names_everything_in_a_line_per_repo() {
    let rows = shop(&mut getter, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(
        render("bdelanghe", "wip/bdelanghe", &rows),
        "bdelanghe: 1 repo(s) with wip/bdelanghe\n\
         cake: diverged, 3 ahead, 16 behind main, last commit 2026-11-10, open PRs: 0 ready, 0 draft\n"
    );
}

#[test]
fn the_page_is_one_file_with_a_real_table_and_nothing_to_fetch_or_run() {
    let rows = shop(&mut getter, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    let page = html("bdelanghe", "wip/<x>", &rows, "2026-11-23");
    assert!(page.contains("<title>Cake shop</title>"));
    assert!(page.contains("<caption>1 repo(s) of bdelanghe with wip/&lt;x&gt;</caption>"));
    assert!(page.contains("<th scope=\"col\">Behind</th>"));
    assert!(page.contains("<th scope=\"row\">cake</th><td>diverged</td><td class=\"n\">3</td><td class=\"n\">16</td>"));
    for banned in ["<script", "http://", "https://", "<link", "src=", "@import"] {
        assert!(!page.contains(banned), "{banned}");
    }
}

#[test]
fn the_day_of_unix_seconds() {
    assert_eq!(iso_day(0), "1970-01-01");
    assert_eq!(iso_day(1_795_392_000), "2026-11-23");
}
