//! `cake shop`: the reads, against recorded replies (`tests/golden/github/shop`, and the toolpath
//! PR list the other goldens already hold). The repo listing is REST (`getter`); everything read
//! per repo is one GraphQL read per batch of repos (`poster`), answered here in the shape of the
//! query `heads_query` sends, with cake's values taken from its recorded branch and compare.

mod common;

use cake_gh::shop::{
    BATCH, Step, count_pulls, count_slices, counter, counter_and_steps, heads, heads_data, html, iso_day, loose, next_step,
    render, repos, shop, shop_all, shop_of, shop_one,
};
use common::golden;
use serde_json::{Value, json};

/// A plan with a `[meta]` table and two `[[slice]]` tables (the second header carries spaces and a
/// comment).
const PLAN: &str = "[meta]\nbase = 'main'\n\n[[slice]]\nid = 'one'\ntitle = 'feat: one'\n\n[[slice]]  # the second\nid = 'two'\ntitle = 'feat: two'\n";

/// A GitHub that answers the REST reads from the goldens: bdelanghe's login and repos (cake has the
/// branch, brand does not, one is archived). Anything else is a 404, as on GitHub.
fn getter(p: &str) -> anyhow::Result<Value> {
    let path = p.split('?').next().unwrap();
    Ok(match path {
        "/user" => json!({ "login": "bdelanghe" }),
        "/user/repos" => golden("github/shop/repos-bdelanghe.json"),
        _ => anyhow::bail!("GET {p} -> 404: not found"),
    })
}

/// One repo's part of the GraphQL reply: cake has wip/bdelanghe (its recorded tip and compare, run
/// from the branch to main, so GitHub's 3 ahead and 16 behind come back the other way round), the
/// two-slice plan and one other wip branch; any other repo has no branch, no plan and no PRs.
fn repo_reply(name: &str) -> Value {
    let tip = golden("github/shop/branch-cake-wip-bdelanghe.json");
    let cmp = golden("github/shop/compare-cake-main-wip-bdelanghe.json");
    match name {
        "cake" => json!({
            "wip": {
                "target": { "committedDate": tip["commit"]["commit"]["committer"]["date"] },
                "compare": { "aheadBy": cmp["behind_by"], "behindBy": cmp["ahead_by"], "status": "DIVERGED" },
            },
            "plan": { "text": PLAN },
            "wips": { "totalCount": 2, "nodes": [{ "name": "bdelanghe" }, { "name": "old" }] },
            "pullRequests": { "nodes": [] },
        }),
        _ => json!({
            "wip": null,
            "plan": null,
            "wips": { "totalCount": 0, "nodes": [] },
            "pullRequests": { "nodes": [] },
        }),
    }
}

/// The reply to one `heads_query`: `r<i>` for each `n<i>` it names, `edit` given each repo's name
/// and reply to change.
fn answer(q: &Value, edit: &dyn Fn(&str, Value) -> Value) -> Value {
    let mut data = serde_json::Map::new();
    for (k, v) in q["variables"].as_object().unwrap() {
        if let Some(i) = k.strip_prefix('n') {
            let name = v.as_str().unwrap();
            data.insert(format!("r{i}"), edit(name, repo_reply(name)));
        }
    }
    Value::Object(data)
}

fn poster(q: &Value) -> anyhow::Result<Value> {
    Ok(answer(q, &|_, r| r))
}

#[test]
fn the_shop_has_one_row_per_unarchived_repo_that_has_the_branch() {
    let rows = shop(&mut getter, &mut poster, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    // bdelanghe.github.io is archived, brand has no wip/bdelanghe
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.repo, "cake");
    assert_eq!(r.default_branch, "main");
    assert_eq!((r.ahead_by, r.behind_by, r.status.as_str()), (3, 16, "diverged"));
    assert_eq!(r.last_commit, "2026-11-10T02:52:36Z");
    assert_eq!((r.prs_ready, r.prs_draft), (0, 0));
    assert!(r.pulls.is_empty());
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

/// `--repo o/r`: one GET of that repo and one GraphQL read naming only it; never `/user`, never the
/// owner's listing (a workflow's own token can do neither).
#[test]
fn one_repo_is_read_without_listing_the_owner_or_asking_who_the_caller_is() {
    let mut gets: Vec<String> = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        gets.push(p.into());
        if p == "/repos/bdelanghe/cake" {
            let all = golden("github/shop/repos-bdelanghe.json");
            return Ok(all
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == "cake")
                .unwrap()
                .clone());
        }
        getter(p)
    };
    let mut asked = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        asked.push(q.clone());
        poster(q)
    };
    let rows = shop_one(
        &mut get,
        &mut post,
        "bdelanghe/cake",
        "wip/bdelanghe",
        "bdelanghe",
    )
    .unwrap();
    drop((get, post));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].repo, "cake");
    assert_eq!(rows[0].plan_slices, Some(2));
    assert_eq!(gets, ["/repos/bdelanghe/cake"]);
    assert_eq!(asked.len(), 1);
    let v = &asked[0]["variables"];
    assert_eq!(
        (&v["owner"], &v["n0"]),
        (&json!("bdelanghe"), &json!("cake"))
    );
    assert!(v.get("n1").is_none(), "no other repo is asked about: {v}");
}

/// Every repo is read in one GraphQL read per batch, never a REST call per repo: the branch, the
/// plan at it and each repo's default branch are variables, never spliced into the query.
#[test]
fn the_repos_are_read_in_one_graphql_read_per_batch() {
    let mut asked = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        asked.push(q.clone());
        poster(q)
    };
    let mut gets = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        gets.push(p.to_string());
        getter(p)
    };
    shop_all(&mut get, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    drop((get, post));
    assert_eq!(gets.len(), 1, "the listing only: {gets:?}");
    assert_eq!(asked.len(), 1);
    let v = &asked[0]["variables"];
    assert_eq!(
        (&v["owner"], &v["ref"], &v["plan"], &v["n0"], &v["d0"], &v["n1"], &v["d1"]),
        (
            &json!("bdelanghe"),
            &json!("refs/heads/wip/bdelanghe"),
            &json!("wip/bdelanghe:cake/live/pr.toml"),
            &json!("brand"),
            &json!("main"),
            &json!("cake"),
            &json!("main")
        )
    );
    let query = asked[0]["query"].as_str().unwrap();
    assert!(query.contains("r1:repository(owner:$owner,name:$n1)"), "{query}");
    assert!(!query.contains("wip/bdelanghe"), "{query}");

    // 120 repos: three reads of 50, 50 and 20
    let listed: Vec<Value> =
        (0..120).map(|i| json!({ "name": format!("r{i:03}"), "default_branch": "main" })).collect();
    let mut sizes = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        sizes.push(q["variables"].as_object().unwrap().keys().filter(|k| k.starts_with('n')).count());
        poster(q)
    };
    let (rows, no_wip) = shop_of(&mut post, "o", "wip/u", "u", &listed).unwrap();
    drop(post);
    assert_eq!(sizes, [BATCH, BATCH, 20]);
    assert!(rows.is_empty() && no_wip.is_empty());
}

#[test]
fn a_branch_without_a_plan_file_has_no_slice_count_and_a_snapshot_says_null() {
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        Ok(answer(q, &|_, mut r| {
            r["plan"] = Value::Null;
            r
        }))
    };
    let rows = shop(&mut getter, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows[0].plan_slices, None);
    let v = serde_json::to_value(&rows[0]).unwrap();
    assert!(v["plan_slices"].is_null(), "{v}");
    assert_eq!(v["other_wips"], json!(["wip/old"]));
    assert_eq!(v["other_wips_more"], json!(false));
    assert!(render("bdelanghe", "wip/bdelanghe", &rows).contains("no plan at cake/live/pr.toml"));
}

#[test]
fn a_plan_that_is_not_a_text_file_and_any_failed_read_are_errors() {
    // a directory (or a binary) at the plan's path: an error, never a count
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        Ok(answer(q, &|_, mut r| {
            if !r["plan"].is_null() {
                r["plan"] = json!({});
            }
            r
        }))
    };
    assert!(shop(&mut getter, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").is_err());
    let mut boom = |_: &Value| -> anyhow::Result<Value> { anyhow::bail!("POST /graphql -> 502: boom") };
    assert!(shop(&mut getter, &mut boom, "bdelanghe", "wip/bdelanghe", "bdelanghe").is_err());
}

#[test]
fn slices_are_counted_by_their_table_headers() {
    assert_eq!(count_slices(""), 0);
    assert_eq!(count_slices("[meta]\nbase = 'main'\n[fridge]\ntake = []\n"), 0);
    assert_eq!(count_slices("[[slice]]\nid='a'\n  [[ slice ]] # two\nid='b'\n# [[slice]]\n"), 2);
}

#[test]
fn other_wip_branches_are_named_up_to_a_cap_and_then_only_said_to_be_more() {
    // 25 other wip branches and the branch itself, of which the read sends the first 22
    let reply = |total: u64| {
        let mut nodes = vec![json!({ "name": "bdelanghe" })];
        nodes.extend((0..21).map(|i| json!({ "name": format!("other-{i:02}") })));
        json!({
            "wip": { "target": { "committedDate": "2026-12-01T00:00:00Z" }, "compare": { "aheadBy": 0, "behindBy": 1, "status": "BEHIND" } },
            "plan": null,
            "wips": { "totalCount": total, "nodes": nodes },
            "pullRequests": { "nodes": [] },
        })
    };
    let h = heads(&reply(26), "wip/bdelanghe", "bdelanghe").unwrap().unwrap();
    let (names, more) = &h.other_wips;
    assert_eq!(names.len(), 20);
    assert_eq!((names[0].as_str(), names[19].as_str()), ("wip/other-00", "wip/other-19"));
    assert!(*more);
    assert!(!names.iter().any(|n| n == "wip/bdelanghe"));
    // one ahead of main, none behind: GitHub's compare of main...wip/bdelanghe says ahead
    let t = h.tip.unwrap();
    assert_eq!((t.ahead_by, t.behind_by, t.status.as_str()), (1, 0, "ahead"));
    // the branch and exactly 20 others: all named, no more
    let mut r = reply(21);
    r["wips"]["nodes"].as_array_mut().unwrap().truncate(21);
    let h = heads(&r, "wip/bdelanghe", "bdelanghe").unwrap().unwrap();
    assert_eq!((h.other_wips.0.len(), h.other_wips.1), (20, false));
    // a repo the reply has as null (gone since it was listed) is skipped
    assert_eq!(heads(&Value::Null, "wip/bdelanghe", "bdelanghe").unwrap(), None);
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
fn open_prs_count_the_users_ready_and_draft_ones_only() {
    // toolpath's recorded open stack: #359 ready, #360..#370 draft, all by bdelanghe; given here
    // as GraphQL sends a pull request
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
        for p in golden(&format!("github/toolpath/pulls-head-{b}.json")).as_array().unwrap() {
            prs.push(json!({
                "number": p["number"],
                "title": p["title"],
                "isDraft": p["draft"],
                "headRefName": p["head"]["ref"],
                "author": { "login": p["user"]["login"] },
            }));
        }
    }
    let mut r = repo_reply("toolpath");
    r["pullRequests"]["nodes"] = Value::Array(prs);
    let pulls = heads(&r, "wip/bdelanghe", "bdelanghe").unwrap().unwrap().pulls;
    assert_eq!(count_pulls(&pulls), (1, 11));
    assert_eq!(pulls.len(), 12);
    assert!(pulls.iter().all(|p| p.number > 0 && !p.title.is_empty() && !p.head_ref.is_empty()), "{pulls:?}");
    // the first of the stack as recorded: #359, the one that is ready, from its own branch
    assert_eq!((pulls[0].number, pulls[0].draft, pulls[0].head_ref.as_str()), (359, false, "pr/01-convo-breakdowns"));
    assert!(heads(&r, "wip/bdelanghe", "someone-else").unwrap().unwrap().pulls.is_empty());
}

#[test]
fn the_text_names_everything_in_a_line_per_repo() {
    let rows = shop(&mut getter, &mut poster, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(
        render("bdelanghe", "wip/bdelanghe", &rows),
        "bdelanghe: 1 repo(s) with wip/bdelanghe\n\
         cake: diverged, 3 ahead, 16 behind main, last commit 2026-11-10, open PRs: 0 ready, 0 draft, 2 slice(s) planned, other wip branches: wip/old\n"
    );
}

#[test]
fn the_page_is_one_file_with_a_real_table_and_nothing_to_fetch_or_run() {
    let rows = shop(&mut getter, &mut poster, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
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

/// A repo without the wip branch where the user has an open pull request is work too: it comes
/// beside the rows, with those pull requests. Someone else's pull request does not make one.
#[test]
fn a_repo_without_the_branch_comes_beside_the_rows_when_the_user_has_an_open_pr_there() {
    // nothing of his open in brand: no such row, and the rows are what `shop` gives
    let (rows, no_wip) = shop_all(&mut getter, &mut poster, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows, shop(&mut getter, &mut poster, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap());
    assert!(no_wip.is_empty(), "{no_wip:?}");

    let brand_pulls = |pulls: Value| {
        move |q: &Value| -> anyhow::Result<Value> {
            Ok(answer(q, &|name, mut r| {
                if name == "brand" {
                    r["pullRequests"]["nodes"] = pulls.clone();
                }
                r
            }))
        }
    };
    let mine = json!({ "number": 7, "title": "A new mark", "isDraft": true, "headRefName": "new-mark", "author": { "login": "bdelanghe" },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] } });
    let theirs = json!({ "number": 8, "title": "Not his", "isDraft": false, "headRefName": "theirs", "author": { "login": "someone-else" } });
    let mut post = brand_pulls(json!([mine, theirs]));
    let (rows, no_wip) = shop_all(&mut getter, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows.len(), 1, "brand is not a row: it has no wip");
    assert_eq!(no_wip.len(), 1);
    let o = &no_wip[0];
    assert_eq!((o.repo.as_str(), o.default_branch.as_str()), ("brand", "main"));
    assert_eq!(o.pulls.len(), 1);
    assert_eq!((o.pulls[0].number, o.pulls[0].title.as_str(), o.pulls[0].draft, o.pulls[0].head_ref.as_str()), (7, "A new mark", true, "new-mark"));
    // the snapshot's shape
    let v = serde_json::to_value(o).unwrap();
    assert_eq!(v["pulls"][0]["head_ref"], json!("new-mark"));
    // its checks at the head, in lower case; none read is no field at all
    assert_eq!(v["pulls"][0]["checks"], json!("success"));

    // only someone else's pull request there: still no such row
    let mut post = brand_pulls(json!([theirs]));
    assert!(shop_all(&mut getter, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap().1.is_empty());

    // brand is null in the reply (gone, or not readable): brand is skipped, cake's row stays
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        Ok(answer(q, &|name, r| if name == "brand" { Value::Null } else { r }))
    };
    let (rows, no_wip) = shop_all(&mut getter, &mut post, "bdelanghe", "wip/bdelanghe", "bdelanghe").unwrap();
    assert_eq!(rows.len(), 1);
    assert!(no_wip.is_empty(), "{no_wip:?}");
}

/// His pull requests merged in the last seven days are one search for the whole owner; each comes
/// with its repo's name and the day it was merged, and a full page says there are more.
#[test]
fn eaten_is_one_search_for_the_owner_and_names_the_repo_and_the_day() {
    let mut asked = vec![];
    let mut get = |p: &str| -> anyhow::Result<Value> {
        asked.push(p.to_string());
        Ok(json!({
            "total_count": 2,
            "items": [
                {
                    "number": 219, "title": "ci: run the unit tests",
                    "repository_url": "https://api.github.com/repos/bdelanghe/cake",
                    "closed_at": "2026-12-09T15:00:00Z",
                    "pull_request": { "merged_at": "2026-12-09T14:59:58Z" },
                },
                {
                    "number": 4, "title": "A new mark",
                    "repository_url": "https://api.github.com/repos/bdelanghe/brand",
                    "closed_at": "2026-12-04T01:02:03Z",
                    "pull_request": {},
                },
            ],
        }))
    };
    // 2026-12-10T00:00:00Z
    let (eaten, more) = cake_gh::shop::eaten(&mut get, "bounded-systems", "bdelanghe", 1_796_860_800).unwrap();
    assert!(!more);
    let got: Vec<(&str, u64, &str, &str)> =
        eaten.iter().map(|e| (e.repo.as_str(), e.number, e.title.as_str(), e.merged.as_str())).collect();
    assert_eq!(
        got,
        vec![("cake", 219, "ci: run the unit tests", "2026-12-09"), ("brand", 4, "A new mark", "2026-12-04")]
    );
    assert_eq!(serde_json::to_value(&eaten[0]).unwrap()["merged"], json!("2026-12-09"));
    drop(get);
    assert_eq!(
        asked,
        vec![
            "/search/issues?q=is%3Apr%20is%3Amerged%20author%3Abdelanghe%20user%3Abounded-systems%20merged%3A%3E%3D2026-12-03&sort=updated&order=desc&per_page=100"
        ]
    );

    // more matches than the page holds: said, not hidden
    let mut get = |_: &str| -> anyhow::Result<Value> { Ok(json!({ "total_count": 140, "items": [] })) };
    assert!(cake_gh::shop::eaten(&mut get, "o", "u", 1_796_860_800).unwrap().1);
    // a search that stopped early says so: that is more too
    let mut get = |_: &str| -> anyhow::Result<Value> { Ok(json!({ "total_count": 0, "incomplete_results": true, "items": [] })) };
    assert!(cake_gh::shop::eaten(&mut get, "o", "u", 1_796_860_800).unwrap().1);
    // a reply with no `items` is an error, never an empty plate
    let mut get = |_: &str| -> anyhow::Result<Value> { Ok(json!({ "message": "Validation Failed" })) };
    assert!(cake_gh::shop::eaten(&mut get, "o", "u", 1_796_860_800).is_err());
}

/// A branch of his that is ahead of the default branch and never had a pull request was cut and
/// never served. Only a repo pushed to lately is asked; an old loose branch is counted, not named;
/// one pushed within the day is given time; cake's own branches never count; latest tip first.
#[test]
fn a_loose_branch_is_his_ahead_and_has_never_had_a_pull_request() {
    let me = json!({ "user": { "login": "bdelanghe" } });
    let them = json!({ "user": { "login": "someone-else" } });
    let node = |name: &str, pulls: u64, ahead: u64, at: &str, who: &Value| {
        json!({
            "name": name,
            "associatedPullRequests": { "totalCount": pulls },
            "compare": { "behindBy": ahead },
            "target": { "committedDate": at, "author": who, "committer": who },
        })
    };
    let mut asked = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        asked.push(q["variables"].clone());
        Ok(json!({ "repository": { "refs": { "totalCount": 13, "nodes": [
            // GitHub's order is not by date: the newest of his loose branches comes back last here
            node("queue-member-invites", 0, 3, "2026-12-08T10:00:00Z", &me),
            node("served-already", 1, 2, "2026-12-08T10:00:00Z", &me),
            node("merged-long-ago", 0, 0, "2026-12-08T10:00:00Z", &me),
            node("not-his", 0, 4, "2026-12-08T10:00:00Z", &them),
            node("main", 0, 0, "2026-12-08T10:00:00Z", &me),
            node("wip/bdelanghe", 0, 72, "2026-12-08T10:00:00Z", &me),
            node("wip/old", 0, 5, "2026-12-08T10:00:00Z", &me),
            node("forgotten", 0, 1, "2026-09-01T10:00:00Z", &me),
            // pushed three hours before the reading: its pull request may be on its way
            node("just-pushed", 0, 2, "2026-12-09T21:00:00Z", &me),
            // cake's own: the backup of a wip, the side ref of a stand
            node("backup/wip-20261208T000000Z", 0, 9, "2026-12-08T00:00:00Z", &me),
            node("stand/wip-bdelanghe", 0, 9, "2026-12-08T00:00:00Z", &me),
            // GitHub compares logins without regard to case
            node("newest", 0, 2, "2026-12-08T23:00:00Z", &json!({ "user": { "login": "BDelanghe" } })),
            // committed by him, written by someone else: his session's work
            json!({
                "name": "committed-by-him",
                "associatedPullRequests": { "totalCount": 0 },
                "compare": { "behindBy": 1 },
                "target": { "committedDate": "2026-11-20T00:00:00Z", "author": { "user": null }, "committer": me },
            }),
        ] } } }))
    };
    let repos = vec![
        // pushed to within thirty days of 2026-12-10: asked
        json!({ "name": "cake", "default_branch": "main", "pushed_at": "2026-12-09T02:52:36Z" }),
        // not pushed to since October: never asked
        json!({ "name": "brand", "default_branch": "main", "pushed_at": "2026-10-01T00:00:00Z" }),
        json!({ "name": "never-pushed", "default_branch": "main", "pushed_at": null }),
    ];
    let rows = loose(&mut post, "bounded-systems", &repos, "wip/bdelanghe", "bdelanghe", 1_796_860_800).unwrap();
    drop(post);
    assert_eq!(asked, vec![json!({ "owner": "bounded-systems", "name": "cake", "default": "main" })]);
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!((r.repo.as_str(), r.older, r.more), ("cake", 1, false));
    let named: Vec<(&str, u64, &str)> =
        r.branches.iter().map(|b| (b.name.as_str(), b.ahead_by, b.last_commit.as_str())).collect();
    assert_eq!(
        named,
        vec![("newest", 2, "2026-12-08"), ("queue-member-invites", 3, "2026-12-08"), ("committed-by-him", 1, "2026-11-20")]
    );
    assert_eq!(serde_json::to_value(r).unwrap()["branches"][0]["ahead_by"], json!(2));

    // a repo with no loose branch is left out, and one with more branches than the page says so
    let mut post = |_: &Value| -> anyhow::Result<Value> {
        Ok(json!({ "repository": { "refs": { "totalCount": 120, "nodes": [node("main", 0, 0, "2026-12-08T10:00:00Z", &me)] } } }))
    };
    assert!(loose(&mut post, "bdelanghe", &repos, "wip/bdelanghe", "bdelanghe", 1_796_860_800).unwrap().is_empty());
    let mut post = |_: &Value| -> anyhow::Result<Value> {
        Ok(json!({ "repository": { "refs": { "totalCount": 120, "nodes": [node("idea", 0, 1, "2026-12-08T10:00:00Z", &me)] } } }))
    };
    assert!(loose(&mut post, "bdelanghe", &repos, "wip/bdelanghe", "bdelanghe", 1_796_860_800).unwrap()[0].more);
    // a repo that has gone since it was listed is skipped; a reply with no branch list is an error
    let mut post = |_: &Value| -> anyhow::Result<Value> { Ok(json!({ "repository": null })) };
    assert!(loose(&mut post, "bdelanghe", &repos, "wip/bdelanghe", "bdelanghe", 1_796_860_800).unwrap().is_empty());
    let mut post = |_: &Value| -> anyhow::Result<Value> { Ok(json!({ "repository": { "refs": null } })) };
    assert!(loose(&mut post, "bdelanghe", &repos, "wip/bdelanghe", "bdelanghe", 1_796_860_800).is_err());
}

/// A repo gone since it was listed comes back null beside a NOT_FOUND on its alias: the rest of
/// the reply stands. Any other error fails the read, and so does a branch GitHub cannot compare.
#[test]
fn only_a_repo_not_found_is_let_through_and_an_uncomparable_branch_is_an_error() {
    let data = json!({ "r0": null, "r1": repo_reply("cake") });
    let gone = json!({ "type": "NOT_FOUND", "path": ["r0"], "message": "Could not resolve to a Repository" });
    let v = heads_data(&json!({ "data": data, "errors": [gone] })).unwrap();
    assert_eq!(v, data);
    assert_eq!(heads_data(&json!({ "data": data })).unwrap(), data);
    // deeper in a repo, or of another kind: an error
    let deep = json!({ "type": "NOT_FOUND", "path": ["r1", "wip", "compare"] });
    assert!(heads_data(&json!({ "data": data, "errors": [deep] })).is_err());
    let timeout = json!({ "message": "timedout", "path": ["r1"] });
    assert!(heads_data(&json!({ "data": data, "errors": [timeout] })).is_err());

    let mut r = repo_reply("cake");
    r["wip"]["compare"] = Value::Null;
    assert!(heads(&r, "wip/bdelanghe", "bdelanghe").is_err());
}

/// A pull request is on the counter when it waits only on his key: his, ready, on the default
/// branch, no conflict, no review in its way, its checks passed, the branch's rules ask for signed
/// commits, and one of its commits is unsigned.
#[test]
fn a_pull_request_on_the_counter_waits_only_on_his_key() {
    let pr = |number: u64, login: &str, draft: bool, base: &str, state: &str, signed: Value| {
        json!({
            "number": number, "isDraft": draft, "baseRefName": base, "author": { "login": login },
            "mergeable": "MERGEABLE", "reviewDecision": null,
            "all": { "totalCount": 1, "nodes": [{ "commit": { "signature": signed } }] },
            "head": { "nodes": [{ "commit": { "statusCheckRollup": { "state": state } } }] },
        })
    };
    let with = |mut p: Value, key: &str, value: Value| {
        p[key] = value;
        p
    };
    let valid = || json!({ "commit": { "signature": { "isValid": true } } });
    let pulls = json!([
        // the head is signed (a merge made on GitHub) but an earlier commit is not: still his key
        with(pr(13, "bdelanghe", false, "main", "SUCCESS", Value::Null), "all", json!({ "totalCount": 2, "nodes": [{ "commit": { "signature": null } }, valid()] })),
        // more commits than the page read: not known to be all signed, so it counts
        with(pr(12, "bdelanghe", false, "main", "SUCCESS", Value::Null), "all", json!({ "totalCount": 101, "nodes": [valid()] })),
        // mergeable not worked out yet, and an approval: neither is in the way
        with(with(pr(11, "bdelanghe", false, "main", "SUCCESS", Value::Null), "mergeable", json!("UNKNOWN")), "reviewDecision", json!("APPROVED")),
        pr(9, "BDelanghe", false, "main", "SUCCESS", Value::Null),
        pr(8, "bdelanghe", false, "main", "SUCCESS", json!({ "isValid": false })),
        // each of these waits on something else, or on nothing
        with(pr(16, "bdelanghe", false, "main", "SUCCESS", Value::Null), "mergeable", json!("CONFLICTING")),
        with(pr(15, "bdelanghe", false, "main", "SUCCESS", Value::Null), "reviewDecision", json!("REVIEW_REQUIRED")),
        with(pr(14, "bdelanghe", false, "main", "SUCCESS", Value::Null), "reviewDecision", json!("CHANGES_REQUESTED")),
        pr(7, "bdelanghe", true, "main", "SUCCESS", Value::Null),
        pr(6, "bdelanghe", false, "main", "PENDING", Value::Null),
        pr(5, "bdelanghe", false, "main", "FAILURE", Value::Null),
        pr(4, "bdelanghe", false, "main", "SUCCESS", json!({ "isValid": true })),
        pr(3, "bdelanghe", false, "some-stack", "SUCCESS", Value::Null),
        pr(2, "someone-else", false, "main", "SUCCESS", Value::Null),
        // no check has run at all: not passed
        json!({ "number": 1, "isDraft": false, "baseRefName": "main", "author": { "login": "bdelanghe" },
            "mergeable": "MERGEABLE", "reviewDecision": null,
            "all": { "totalCount": 1, "nodes": [{ "commit": { "signature": null } }] },
            "head": { "nodes": [{ "commit": { "statusCheckRollup": null } }] } }),
    ]);
    let mut asked = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        let name = q["variables"]["name"].as_str().unwrap().to_string();
        asked.push(q["variables"].clone());
        Ok(match name.as_str() {
            // signed commits required: the five that wait only on his key
            "cake" => json!({ "repository": {
                "defaultBranchRef": { "name": "main", "rules": { "nodes": [{ "type": "PULL_REQUEST" }, { "type": "REQUIRED_SIGNATURES" }] } },
                "pullRequests": { "totalCount": 140, "nodes": pulls },
            } }),
            // no such rule: nothing there waits on a key
            "brand" => json!({ "repository": {
                "defaultBranchRef": { "name": "main", "rules": { "nodes": [{ "type": "PULL_REQUEST" }] } },
                "pullRequests": { "totalCount": 9, "nodes": pulls },
            } }),
            // gone since it was listed
            _ => json!({ "repository": null }),
        })
    };
    let names = vec!["cake".to_string(), "brand".to_string(), "gone".to_string()];
    let rows = counter(&mut post, "bounded-systems", &names, "bdelanghe").unwrap();
    drop(post);
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0], json!({ "owner": "bounded-systems", "name": "cake" }));
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].repo.as_str(), rows[0].numbers.clone(), rows[0].more), ("cake", vec![13, 12, 11, 9, 8], true));
    assert_eq!(serde_json::to_value(&rows[0]).unwrap()["numbers"], json!([13, 12, 11, 9, 8]));
    assert_eq!(serde_json::to_value(&rows[0]).unwrap()["more"], json!(true));

    // a reply with no pull request list is an error, never an empty counter
    let mut post = |_: &Value| -> anyhow::Result<Value> { Ok(json!({ "repository": { "pullRequests": null } })) };
    assert!(counter(&mut post, "o", &names, "u").is_err());
}

/// Each open pull request of his gets the next step Changeling would file it under, from the same
/// fields the counter reads, and only where one is known. The counter is the `To merge` ones that
/// are unsigned in a repo that requires signatures, so the two never disagree.
#[test]
fn each_pull_request_of_his_has_the_step_changeling_files_it_under() {
    let pr = |number: u64, draft: bool, base: &str, state: Value, mergeable: &str, review: Value| {
        json!({
            "number": number, "isDraft": draft, "baseRefName": base, "author": { "login": "bdelanghe" },
            "mergeable": mergeable, "reviewDecision": review,
            "all": { "totalCount": 1, "nodes": [{ "commit": { "signature": null } }] },
            "head": { "nodes": [{ "commit": { "oid": format!("h{number}"), "statusCheckRollup": { "state": state } } }] },
        })
    };
    let s = |x: &str| json!(x);
    let labelled = |mut p: Value, name: &str| {
        p["labels"] = json!({ "nodes": [{ "name": "wip" }, { "name": name }] });
        p
    };
    let cases = [
        (pr(1, false, "main", s("SUCCESS"), "MERGEABLE", Value::Null), Some(Step::Merge)),
        (pr(2, false, "main", s("SUCCESS"), "UNKNOWN", s("APPROVED")), Some(Step::Merge)),
        (pr(3, false, "main", s("FAILURE"), "MERGEABLE", Value::Null), Some(Step::Fix)),
        (pr(4, false, "main", s("ERROR"), "MERGEABLE", Value::Null), Some(Step::Fix)),
        (pr(5, false, "main", s("SUCCESS"), "CONFLICTING", Value::Null), Some(Step::Fix)),
        (pr(6, true, "main", s("PENDING"), "CONFLICTING", Value::Null), Some(Step::Fix)),
        (pr(7, false, "main", s("SUCCESS"), "MERGEABLE", s("CHANGES_REQUESTED")), Some(Step::Fix)),
        (pr(8, true, "main", s("SUCCESS"), "MERGEABLE", Value::Null), Some(Step::MarkReady)),
        (pr(9, false, "main", s("PENDING"), "MERGEABLE", Value::Null), Some(Step::WaitOnCi)),
        (pr(10, true, "main", s("EXPECTED"), "MERGEABLE", Value::Null), Some(Step::WaitOnCi)),
        // not known: who is asked to review is not read, a stack child waits on its parent, no check ran
        (pr(11, false, "main", s("SUCCESS"), "MERGEABLE", s("REVIEW_REQUIRED")), None),
        (pr(12, false, "a-stack", s("SUCCESS"), "MERGEABLE", Value::Null), None),
        (pr(13, false, "main", Value::Null, "MERGEABLE", Value::Null), None),
        // his word first, whatever else it waits on, as Changeling's To sign comes first
        (labelled(pr(15, false, "main", s("SUCCESS"), "MERGEABLE", Value::Null), "held"), Some(Step::Sign)),
        (labelled(pr(16, false, "main", s("FAILURE"), "MERGEABLE", Value::Null), "no-automerge"), Some(Step::Sign)),
        (labelled(pr(17, false, "main", s("SUCCESS"), "MERGEABLE", Value::Null), "cake"), Some(Step::Merge)),
    ];
    for (p, want) in &cases {
        assert_eq!(next_step(p, "main"), *want, "{p}");
    }
    // the names are Changeling's section titles
    assert_eq!(serde_json::to_value(Step::Sign).unwrap(), "To sign");
    assert_eq!(serde_json::to_value(Step::Fix).unwrap(), "To fix");
    assert_eq!(serde_json::to_value(Step::MarkReady).unwrap(), "To mark ready");
    assert_eq!(serde_json::to_value(Step::WaitOnCi).unwrap(), "To wait on CI");
    assert_eq!(serde_json::to_value(Step::Merge).unwrap(), "To merge");

    let mut nodes: Vec<Value> = cases.iter().map(|(p, _)| p.clone()).collect();
    // someone else's pull request has no step of his
    nodes.push(json!({ "number": 14, "isDraft": false, "baseRefName": "main", "author": { "login": "someone" },
        "mergeable": "MERGEABLE", "reviewDecision": null, "all": { "totalCount": 0, "nodes": [] },
        "head": { "nodes": [{ "commit": { "oid": "h14", "statusCheckRollup": { "state": "FAILURE" } } }] } }));
    let mut post = |_: &Value| -> anyhow::Result<Value> {
        Ok(json!({ "repository": {
            "defaultBranchRef": { "name": "main", "rules": { "nodes": [{ "type": "REQUIRED_SIGNATURES" }] } },
            "pullRequests": { "totalCount": 17, "nodes": nodes },
        } }))
    };
    let (rows, steps) = counter_and_steps(&mut post, "o", &["r".to_string()], "bdelanghe").unwrap();
    let got: Vec<(u64, Step)> = steps.iter().map(|r| (r.number, r.step)).collect();
    let want: Vec<(u64, Step)> = cases.iter().filter_map(|(p, w)| w.map(|w| (p["number"].as_u64().unwrap(), w))).collect();
    assert_eq!(got, want);
    assert_eq!(steps[0].head.as_deref(), Some("h1"));
    assert!(steps.iter().all(|r| r.repo == "r"));
    assert_eq!(
        serde_json::to_value(&steps[0]).unwrap(),
        json!({ "repo": "r", "number": 1, "step": "To merge", "head": "h1" })
    );
    // the counter: exactly the unsigned ones whose state is `To merge`; a held one stays on it, as before
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].numbers, vec![1, 2, 15, 17]);
    assert_eq!(counter(&mut post, "o", &["r".to_string()], "bdelanghe").unwrap(), rows);
}

/// A repo nobody pushed to since the last read is not asked again: its row (or that it had none)
/// comes from `loose_seen`. A repo pushed to is asked, and a `loose_seen` from a full read over
/// fifteen minutes ago lends nothing, so whatever changes with no push shows up that late at most.
#[test]
fn a_repo_nobody_pushed_to_since_the_last_read_is_not_asked_again() {
    use cake_gh::shop::{LOOSE_REUSE_SECS, loose_since};
    let me = json!({ "user": { "login": "bdelanghe" } });
    let mut asked: Vec<String> = vec![];
    let mut post = |q: &Value| -> anyhow::Result<Value> {
        let name = q["variables"]["name"].as_str().unwrap().to_string();
        asked.push(name.clone());
        let nodes = if name == "cake" {
            json!([{ "name": "forgot", "associatedPullRequests": { "totalCount": 0 }, "compare": { "behindBy": 2 },
                     "target": { "committedDate": "2026-12-08T10:00:00Z", "author": me, "committer": me } }])
        } else {
            json!([])
        };
        Ok(json!({ "repository": { "refs": { "totalCount": nodes.as_array().unwrap().len(), "nodes": nodes } } }))
    };
    let now = 1_796_860_800;
    let repos = |pie: &str| {
        vec![
            json!({ "name": "cake", "default_branch": "main", "pushed_at": "2026-12-09T02:52:36Z" }),
            json!({ "name": "pie", "default_branch": "main", "pushed_at": pie }),
        ]
    };
    let (first, seen) = loose_since(&mut post, "o", &repos("2026-12-09T00:00:00Z"), "wip/bdelanghe", "bdelanghe", now, None).unwrap();
    assert_eq!(first.len(), 1);
    // a repo with nothing loose is kept too, so it is not asked again either
    assert_eq!(seen.repos.len(), 2);
    assert_eq!(seen.at, now);
    // pie was pushed to, cake was not: only pie is asked, cake's row comes back as it was
    let (again, seen2) =
        loose_since(&mut post, "o", &repos("2026-12-10T00:00:00Z"), "wip/bdelanghe", "bdelanghe", now + 60, Some(&seen)).unwrap();
    assert_eq!(again, first);
    // the full read's time stays, so the next full read is fifteen minutes after it, not after this one
    assert_eq!(seen2.at, now);
    // too old to lend anything: both are asked
    loose_since(&mut post, "o", &repos("2026-12-10T00:00:00Z"), "wip/bdelanghe", "bdelanghe", now + LOOSE_REUSE_SECS, Some(&seen2))
        .unwrap();
    drop(post);
    assert_eq!(asked, vec!["cake", "pie", "pie", "cake", "pie"]);
}
