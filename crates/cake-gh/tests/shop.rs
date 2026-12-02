//! `cake shop`: the reads, against recorded replies (`tests/golden/github/shop`, and the toolpath
//! PR list the other goldens already hold). The plan file and the branch list are not recorded
//! goldens: `getter` answers them inline, in the shape GitHub documents for the contents and
//! branches endpoints (recording them takes a run of `RECORD.sh` against GitHub).

mod common;

use cake_gh::shop::{count_slices, html, iso_day, open_prs, other_wips, plan_slices, render, repos, shop, shop_one};
use common::golden;
use serde_json::{Value, json};

/// base64, in lines as GitHub sends it, of a plan with a `[meta]` table and two `[[slice]]` tables
/// (the second header carries spaces and a comment).
const PLAN_BASE64: &str = "W21ldGFdCmJhc2UgPSAnbWFpbicKCltbc2xpY2VdXQppZCA9ICdvbmUnCnRp\ndGxlID0gJ2ZlYXQ6IG9uZScKCltbc2xpY2VdXSAgIyB0aGUgc2Vjb25kCmlk\nID0gJ3R3bycKdGl0bGUgPSAnZmVhdDogdHdvJwo=\n";

/// A GitHub that answers from the goldens: bdelanghe's repos (cake has the branch, brand does not,
/// one is archived) and cake's compare, tip and open PRs; and, inline, cake's branch list (one
/// other wip branch) and a two-slice plan at `cake/live/pr.toml` as the contents API sends a file.
/// Anything else is a 404, as on GitHub.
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
        "/repos/bdelanghe/cake/branches" => json!([
            { "name": "main" },
            { "name": "wip/bdelanghe" },
            { "name": "wip/old" },
            { "name": "wipe" },
        ]),
        "/repos/bdelanghe/cake/contents/cake/live/pr.toml" => json!({
            "type": "file",
            "encoding": "base64",
            "content": PLAN_BASE64,
        }),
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
    // the plan committed on the branch, and the repo's other wip branches
    assert_eq!(r.plan_slices, Some(2));
    assert_eq!(r.other_wips, ["wip/old"]);
    assert!(!r.other_wips_more);
}

#[test]
fn one_repo_is_read_without_listing_the_owner_or_asking_who_the_caller_is() {
    let mut asked: Vec<String> = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        asked.push(p.into());
        if p == "/repos/bdelanghe/cake" {
            let all = golden("github/shop/repos-bdelanghe.json");
            return Ok(all.as_array().unwrap().iter().find(|r| r["name"] == "cake").unwrap().clone());
        }
        getter(p)
    };
    let rows = shop_one(&mut get, "bdelanghe/cake", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].repo, "cake");
    assert_eq!(rows[0].plan_slices, Some(2));
    // a workflow's own token cannot read /user or list the owner's repos, and no other repo is asked about
    assert!(
        asked.iter().all(|p| p != "/user" && !p.starts_with("/user/repos") && p.contains("bdelanghe/cake")),
        "{asked:?}"
    );
}

#[test]
fn a_branch_without_a_plan_file_has_no_slice_count_and_a_snapshot_says_null() {
    // the contents lookup is a 404: the plan is absent, which is not a failure
    let mut get = |p: &str| -> anyhow::Result<Value> {
        if p.contains("/contents/") {
            anyhow::bail!("GET {p} -> 404: not found");
        }
        getter(p)
    };
    assert_eq!(plan_slices(&mut get, "bdelanghe/cake", "wip/bdelanghe").unwrap(), None);
    let rows = shop(&mut get, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows[0].plan_slices, None);
    let v = serde_json::to_value(&rows[0]).unwrap();
    assert!(v["plan_slices"].is_null(), "{v}");
    assert_eq!(v["other_wips"], json!(["wip/old"]));
    assert_eq!(v["other_wips_more"], json!(false));
    assert!(render("bdelanghe", "wip/bdelanghe", &rows).contains("no plan at cake/live/pr.toml"));
}

#[test]
fn the_plan_is_asked_for_at_the_branch_and_any_other_failure_is_an_error() {
    let mut asked: Vec<String> = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        asked.push(p.into());
        getter(p)
    };
    assert_eq!(plan_slices(&mut get, "bdelanghe/cake", "wip/bdelanghe").unwrap(), Some(2));
    assert_eq!(asked, ["/repos/bdelanghe/cake/contents/cake/live/pr.toml?ref=wip%2Fbdelanghe"]);
    let mut boom = |p: &str| -> anyhow::Result<Value> { anyhow::bail!("GET {p} -> 500: boom") };
    assert!(plan_slices(&mut boom, "bdelanghe/cake", "wip/bdelanghe").is_err());
    // a reply that is not a file (a directory listing has no content) is an error, never a count
    let mut dir = |_: &str| -> anyhow::Result<Value> { Ok(json!([])) };
    assert!(plan_slices(&mut dir, "bdelanghe/cake", "wip/bdelanghe").is_err());
}

#[test]
fn slices_are_counted_by_their_table_headers() {
    assert_eq!(count_slices(""), 0);
    assert_eq!(count_slices("[meta]\nbase = 'main'\n[fridge]\ntake = []\n"), 0);
    assert_eq!(count_slices("[[slice]]\nid='a'\n  [[ slice ]] # two\nid='b'\n# [[slice]]\n"), 2);
}

#[test]
fn other_wip_branches_are_named_up_to_a_cap_and_then_only_said_to_be_more() {
    // 25 other wip branches, the branch itself and main: 20 are named, in GitHub's order
    let mut list: Vec<Value> = vec![json!({ "name": "main" }), json!({ "name": "wip/bdelanghe" })];
    for i in 0..25 {
        list.push(json!({ "name": format!("wip/other-{i:02}") }));
    }
    let all = Value::Array(list);
    let mut get = |p: &str| -> anyhow::Result<Value> {
        // one short page: the list ends there
        assert!(p.starts_with("/repos/o/r/branches?"), "{p}");
        Ok(all.clone())
    };
    let (names, more) = other_wips(&mut get, "o/r", "wip/bdelanghe").unwrap();
    assert_eq!(names.len(), 20);
    assert_eq!((names[0].as_str(), names[19].as_str()), ("wip/other-00", "wip/other-19"));
    assert!(more);
    assert!(!names.iter().any(|n| n == "wip/bdelanghe" || n == "main"));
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
         cake: diverged, 3 ahead, 16 behind main, last commit 2026-11-10, open PRs: 0 ready, 0 draft, 2 slice(s) planned, other wip branches: wip/old\n"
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
    assert!(page.contains("<th scope=\"col\">Plan</th><th scope=\"col\">Other wip branches</th>"));
    assert!(page.contains("<td>2 slice(s) planned</td><td>wip/old</td></tr>"), "{page}");
    for banned in ["<script", "http://", "https://", "<link", "src=", "@import"] {
        assert!(!page.contains(banned), "{banned}");
    }
}

#[test]
fn the_day_of_unix_seconds() {
    assert_eq!(iso_day(0), "1970-01-01");
    assert_eq!(iso_day(1_795_392_000), "2026-11-23");
}
