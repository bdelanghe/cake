//! `cake shop`'s bakehouse: the GraphQL read, paged, against replies in the shape GitHub sends
//! for `bakehouse::QUERY` (field names and nesting as a real reply of 2026-12-01 had them).

use cake_gh::bakehouse::{Policy, Serve, art, bakehouse, cake, fnv1a, join};
use cake_gh::shop::{ShopRow, take_aways};
use serde_json::{Value, json};

/// 2026-12-02T00:00:00Z
const NOW: u64 = 1_796_169_600;

fn node(name: &str, committed: Option<&str>, extra: Value) -> Value {
    let mut n = json!({
        "name": name,
        "isPrivate": false,
        "isFork": false,
        "isMirror": false,
        "viewerPermission": "ADMIN",
        "descriptionHTML": "<div></div>",
        "defaultBranchRef": committed.map(|d| json!({"name": "main", "target": {"committedDate": d}})),
        "languages": {"totalSize": 0, "edges": []},
        "repositoryTopics": {"nodes": []},
        "crates": null,
        "packages": null,
    });
    for (k, v) in extra.as_object().unwrap() {
        n[k] = v.clone();
    }
    n
}

/// Two pages: the first names a cursor, the second does not. Five repos: a fresh one with
/// languages, topics, packages and a description; an older fork; a mirror; a read-only one; one
/// whose default branch is empty.
fn pages() -> Vec<Value> {
    let page = |nodes: Vec<Value>, next: Option<&str>| {
        json!({"repositoryOwner": {"__typename": "Organization", "login": "acme", "repositories": {
            "totalCount": 5,
            "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
            "nodes": nodes,
        }}})
    };
    vec![
        page(
            vec![
                node(
                    "old-fork",
                    Some("2026-10-01T00:00:00Z"),
                    json!({"isFork": true}),
                ),
                node(
                    "lamp",
                    Some("2026-11-30T21:43:43Z"),
                    json!({
                        "viewerPermission": "MAINTAIN",
                        "descriptionHTML": "<div>A <g-emoji alias=\"cake\">🍰</g-emoji> <code>cli</code></div>",
                        "languages": {"totalSize": 1000, "edges": [
                            {"size": 754, "node": {"name": "Rust", "color": "#dea584"}},
                            {"size": 246, "node": {"name": "Nix", "color": "#7e7eff"}},
                        ]},
                        "repositoryTopics": {"nodes": [{"topic": {"name": "terminal"}}, {"topic": {"name": "agents"}}]},
                        "crates": {"entries": [
                            {"name": "lamp-core", "type": "tree"},
                            {"name": "README.md", "type": "blob"},
                            {"name": ".hidden", "type": "tree"},
                        ]},
                        "packages": {"entries": [{"name": "web", "type": "tree"}]},
                    }),
                ),
            ],
            Some("CURSOR1"),
        ),
        page(
            vec![
                node(
                    "a-mirror",
                    Some("2026-11-29T00:00:00Z"),
                    json!({"isMirror": true}),
                ),
                node(
                    "kiln",
                    Some("2026-11-20T00:00:00Z"),
                    json!({"viewerPermission": "READ"}),
                ),
                node("empty", None, json!({})),
            ],
            None,
        ),
    ]
}

/// A GraphQL `post` answering [`pages`] by cursor, and the cursors it was asked for.
fn run(policy: Policy) -> (cake_gh::bakehouse::Bakehouse, Vec<Value>) {
    let mut asked = vec![];
    let ps = pages();
    let bh = bakehouse(
        &mut |q: &Value| {
            assert_eq!(q["variables"]["login"], "acme");
            assert!(q["query"].as_str().unwrap().contains("isArchived: false"));
            asked.push(q["variables"]["after"].clone());
            Ok(if q["variables"]["after"].is_null() {
                ps[0].clone()
            } else {
                ps[1].clone()
            })
        },
        "acme",
        policy,
        NOW,
    )
    .unwrap();
    (bh, asked)
}

#[test]
fn every_page_is_read_and_the_window_is_ranked_by_the_default_branchs_last_commit() {
    let (bh, asked) = run(Policy::default());
    assert_eq!(asked, [Value::Null, json!("CURSOR1")]);
    assert_eq!(
        (bh.owner.as_str(), bh.kind.as_str(), bh.seen),
        ("acme", "Organization", 5)
    );
    let names: Vec<&str> = bh.cakes.iter().map(|c| c.name.as_str()).collect();
    // newest first; a repo with no commit last
    assert_eq!(names, ["lamp", "a-mirror", "kiln", "old-fork", "empty"]);
    assert_eq!(bh.left_out, Default::default());
}

#[test]
fn chips_packages_and_githubs_own_rendered_description_come_from_the_read() {
    let (bh, _) = run(Policy::default());
    let c = &bh.cakes[0];
    assert_eq!(c.name, "lamp");
    let langs: Vec<(&str, Option<&str>, u64)> = c
        .languages
        .iter()
        .map(|l| (l.name.as_str(), l.color.as_deref(), l.percent))
        .collect();
    assert_eq!(
        langs,
        [("Rust", Some("#dea584"), 75), ("Nix", Some("#7e7eff"), 25)]
    );
    assert_eq!(c.topics, ["terminal", "agents"]);
    // directories only, no dot directories
    assert_eq!(c.packages, ["crates/lamp-core", "packages/web"]);
    assert_eq!(
        c.description_html.as_deref(),
        Some("<div>A <g-emoji alias=\"cake\">🍰</g-emoji> <code>cli</code></div>")
    );
    // GitHub's empty description is no description
    assert_eq!(bh.cakes[1].description_html, None);
}

#[test]
fn a_repo_without_push_rights_cannot_be_served_yet() {
    let (bh, _) = run(Policy::default());
    let by = |n: &str| bh.cakes.iter().find(|c| c.name == n).unwrap();
    assert_eq!(
        (by("kiln").permission.as_str(), by("kiln").serve),
        ("READ", Serve::CannotYet)
    );
    assert_eq!(by("lamp").serve, Serve::Can);
    let v = serde_json::to_value(by("kiln")).unwrap();
    assert_eq!(v["serve"], "cannot-yet");
}

#[test]
fn the_policy_leaves_out_mirrors_forks_and_stale_repos_and_counts_each() {
    let (bh, _) = run(Policy {
        no_forks: true,
        no_mirrors: true,
        recent_days: Some(21),
    });
    let names: Vec<&str> = bh.cakes.iter().map(|c| c.name.as_str()).collect();
    // kiln (12 days) stays; old-fork is a fork first; empty has no commit, so it is stale
    assert_eq!(names, ["lamp", "kiln"]);
    assert_eq!(
        (bh.left_out.mirrors, bh.left_out.forks, bh.left_out.stale),
        (1, 1, 1)
    );
    assert_eq!(bh.recent_days, Some(21));
    assert_eq!(bh.seen, 5);
}

#[test]
fn a_missing_owner_is_an_error() {
    let e = bakehouse(
        &mut |_: &Value| Ok(json!({"repositoryOwner": null})),
        "nobody",
        Policy::default(),
        NOW,
    )
    .unwrap_err();
    assert!(e.to_string().contains("nobody"), "{e}");
}

#[test]
fn the_storefront_art_is_seeded_from_the_owner_alone() {
    // FNV-1a 64 of the empty string and of "a": the published test vectors
    assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a("a"), 0xaf63_dc4c_8601_ec8c);
    let a = art("acme");
    assert_eq!(a, art("acme"));
    assert_ne!(a.seed, art("dana").seed);
    assert!(
        a.hue < 360 && (5..=9).contains(&a.stripes) && (2..=4).contains(&a.panes) && a.sign < 4
    );
    let v = serde_json::to_value(a).unwrap();
    assert_eq!(v["seed"].as_str().unwrap().len(), 16);
}

const SCRAPBOOK_PLAN: &str = r#"
[meta]
base = "d44a724"

[[slice]]
id = "01:agent-loop"
title = "sketch-loop: an agentic loop"
labels = ["take-away:lamp"]

[[slice]]
id = "02:tui-is-a-caller"
title = "sketch-tui: a terminal UI"
labels = ["draft", "take-away:kiln"]

[fridge]
take = ["cake/live/**"]
"#;

fn row(repo: &str, plan: Option<&str>) -> ShopRow {
    ShopRow {
        repo: repo.into(),
        default_branch: "main".into(),
        ahead_by: 0,
        behind_by: 0,
        status: "ahead".into(),
        last_commit: String::new(),
        prs_ready: 0,
        prs_draft: 0,
        pulls: vec![],
        private: true,
        description: None,
        language: None,
        pushed_at: String::new(),
        plan_slices: plan.map(cake_gh::shop::count_slices),
        other_wips: vec![],
        other_wips_more: false,
        take_aways: plan.map(take_aways).unwrap_or_default(),
    }
}

#[test]
fn take_aways_are_the_plans_take_away_labels() {
    let t = take_aways(SCRAPBOOK_PLAN);
    let got: Vec<(&str, &str)> = t
        .iter()
        .map(|t| (t.slice.as_str(), t.for_repo.as_str()))
        .collect();
    assert_eq!(
        got,
        [("01:agent-loop", "lamp"), ("02:tui-is-a-caller", "kiln")]
    );
    assert_eq!(t[0].title, "sketch-loop: an agentic loop");
    assert!(take_aways("not = [toml").is_empty());
}

#[test]
fn a_plan_of_only_take_aways_is_never_served_and_each_idea_lands_on_its_repo() {
    let mut ps = pages();
    // the take-away repo itself is in the window
    ps[1]["repositoryOwner"]["repositories"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(node("scrapbook", Some("2026-11-28T00:00:00Z"), json!({})));
    let mut bh = bakehouse(
        &mut |q: &Value| {
            Ok(if q["variables"]["after"].is_null() {
                ps[0].clone()
            } else {
                ps[1].clone()
            })
        },
        "acme",
        Policy::default(),
        NOW,
    )
    .unwrap();
    join(
        &mut bh,
        &[row("scrapbook", Some(SCRAPBOOK_PLAN)), row("lamp", None)],
    );
    let by = |n: &str| bh.cakes.iter().find(|c| c.name == n).unwrap().clone();
    assert_eq!(by("scrapbook").serve, Serve::Never);
    assert_eq!(by("lamp").take_aways_in.len(), 1);
    assert_eq!(by("lamp").take_aways_in[0].from, "scrapbook");
    assert_eq!(by("lamp").take_aways_in[0].slice, "01:agent-loop");
    assert_eq!(by("kiln").take_aways_in[0].slice, "02:tui-is-a-caller");
    // a take-away does not change whether the receiving repo can be served
    assert_eq!(by("kiln").serve, Serve::CannotYet);
    assert_eq!(by("lamp").serve, Serve::Can);
}

#[test]
fn a_node_with_nothing_optional_is_still_a_cake() {
    let c = cake(&json!({"name": "bare"}));
    assert_eq!(c.name, "bare");
    assert_eq!((c.last_commit, c.default_branch), (None, None));
    assert_eq!(c.serve, Serve::CannotYet);
    assert!(c.languages.is_empty() && c.topics.is_empty() && c.packages.is_empty());
}
