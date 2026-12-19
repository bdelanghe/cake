//! `cake shop --out` as a patch (`shop_since.rs`): which repos a run reads again, and what it keeps
//! of the last snapshot. GitHub is answered here in the shape `heads_query` asks for, from a small
//! world of repos given per test; every GraphQL read records the repos it named, so a test can say
//! which tier read what, and that a repo kept was never asked for.

use std::collections::BTreeSet;

use cake_gh::shop::{CounterRow, Pull};
use cake_gh::shop_since::{
    OVERLAP_SECS, Prior, SeenRepo, ShopSeen, changed_repos, counter_fresh, counter_patch, hot_pull, parse_only, patch,
    shop_pr, shop_since, touched, updated_since,
};
use serde_json::{Value, json};

/// 2025-12-13T00:00:00Z: the moment the first run began.
const T0: u64 = 1_765_584_000;
/// Long before any run: a pull request updated then is not hot.
const OLD: &str = "2025-01-01T00:00:00Z";

fn listing(name: &str, pushed_at: &str) -> Value {
    json!({ "name": name, "default_branch": "main", "private": false, "pushed_at": pushed_at })
}

/// One pull request of bdelanghe as GraphQL sends it.
fn pr(number: u64, title: &str, updated_at: &str, checks: Option<&str>) -> Value {
    json!({
        "number": number,
        "title": title,
        "isDraft": false,
        "headRefName": format!("pr/{number}"),
        "updatedAt": updated_at,
        "author": { "login": "bdelanghe" },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": checks.map(|s| json!({ "state": s })) } }] },
    })
}

/// A repo's part of the GraphQL reply: with the wip branch when `wip`, and these open pull requests.
fn repo(wip: bool, prs: Vec<Value>) -> Value {
    json!({
        "wip": wip.then(|| json!({
            "target": { "committedDate": OLD },
            "compare": { "aheadBy": 0, "behindBy": 1, "status": "BEHIND" },
        })),
        "plan": null,
        "wips": { "totalCount": 0, "nodes": [] },
        "pullRequests": { "nodes": prs },
    })
}

/// A GraphQL poster over `world` that records, in `asked`, each repo a read named.
fn poster<'a>(
    world: &'a dyn Fn(&str) -> Value,
    asked: &'a mut Vec<String>,
) -> impl FnMut(&Value) -> anyhow::Result<Value> + 'a {
    move |q: &Value| {
        let mut data = serde_json::Map::new();
        for (k, v) in q["variables"].as_object().unwrap() {
            if let Some(i) = k.strip_prefix('n') {
                let name = v.as_str().unwrap();
                asked.push(name.to_string());
                data.insert(format!("r{i}"), world(name));
            }
        }
        Ok(Value::Object(data))
    }
}

/// A search reply naming pull requests of these (repo, updated_at).
fn found(items: &[(&str, &str)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(r, at)| json!({ "repository_url": format!("https://api.github.com/repos/bdelanghe/{r}"), "updated_at": at }))
        .collect();
    json!({ "total_count": items.len(), "incomplete_results": false, "items": items })
}

fn no_get(p: &str) -> anyhow::Result<Value> {
    panic!("no REST read expected, got GET {p}")
}

fn not_hot(_: &Value) -> anyhow::Result<Value> {
    panic!("a cold start reads through the cold tier")
}

fn not_cold(_: &Value) -> anyhow::Result<Value> {
    panic!("nothing is cold yet")
}

fn names(v: &[Value]) -> Vec<String> {
    v.iter().map(|r| r["name"].as_str().unwrap().to_string()).collect()
}

/// The world of the first run: `a` and `b` have the wip, one old pull request each; `c` has no wip
/// and one open pull request.
fn world0(name: &str) -> Value {
    match name {
        "a" => repo(true, vec![pr(1, "a one", OLD, Some("SUCCESS")), pr(2, "a two", OLD, Some("SUCCESS"))]),
        "b" => repo(true, vec![pr(3, "b three", OLD, Some("SUCCESS"))]),
        "c" => repo(false, vec![pr(5, "c five", OLD, None)]),
        _ => Value::Null,
    }
}

fn listed() -> Vec<Value> {
    vec![listing("a", OLD), listing("b", OLD), listing("c", OLD)]
}

/// The snapshot a cold start at [`T0`] writes, read back as the next run's prior.
fn first_run() -> Prior {
    let world: &dyn Fn(&str) -> Value = &world0;
    let mut asked = vec![];
    let since = shop_since(
        &mut no_get,
        &mut not_hot,
        &mut poster(world, &mut asked),
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        None,
        &BTreeSet::new(),
        T0,
        3_600,
    )
    .unwrap();
    let snapshot = json!({
        "owner": "bdelanghe",
        "branch": "wip/bdelanghe",
        "repos": since.rows,
        "no_wip": since.no_wip,
        "shop_seen": since.seen,
    });
    Prior::from_snapshot(&snapshot, "bdelanghe", "wip/bdelanghe").expect("the snapshot reads back")
}

fn titles(prior_rows: &[cake_gh::shop::ShopRow], repo: &str) -> Vec<String> {
    prior_rows.iter().filter(|r| r.repo == repo).flat_map(|r| r.pulls.iter().map(|p| p.title.clone())).collect()
}

#[test]
fn a_cold_start_reads_every_repo_and_starts_the_cursor() {
    let world: &dyn Fn(&str) -> Value = &world0;
    let mut asked = vec![];
    let since = shop_since(
        &mut no_get,
        &mut not_hot,
        &mut poster(world, &mut asked),
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        None,
        &BTreeSet::new(),
        T0,
        3_600,
    )
    .unwrap();
    assert_eq!(asked, ["a", "b", "c"]);
    assert_eq!(since.read, None, "a full sweep");
    assert_eq!((since.seen.cursor, since.seen.full_at), (T0, T0));
    assert_eq!(since.seen.repos.len(), 3);
    assert_eq!(since.rows.iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(since.no_wip.iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), ["c"]);
    // the pull request's updatedAt is kept, for the next run's tiers
    assert_eq!(since.rows[0].pulls[0].updated_at.as_deref(), Some(OLD));
    // and a snapshot with no shop_seen, or another owner's, is no prior: a full sweep again
    assert!(Prior::from_snapshot(&json!({ "owner": "bdelanghe", "branch": "wip/bdelanghe", "repos": [] }), "bdelanghe", "wip/bdelanghe").is_none());
    let other = json!({ "owner": "empathic", "branch": "wip/bdelanghe", "repos": [], "shop_seen": since.seen });
    assert!(Prior::from_snapshot(&other, "bdelanghe", "wip/bdelanghe").is_none());
}

#[test]
fn a_patch_reads_the_changed_repo_and_keeps_the_unchanged_one() {
    let prior = first_run();
    let now = T0 + 600;
    // since the first run: a's #2 was retitled and a #4 opened; b changed too, but the search does
    // not name it, so this run must not see it
    let world = |name: &str| match name {
        "a" => repo(
            true,
            vec![
                pr(1, "a one", OLD, Some("SUCCESS")),
                pr(2, "a two, retitled", "2025-12-13T00:09:00Z", Some("SUCCESS")),
                pr(4, "a four", "2025-12-13T00:08:00Z", Some("SUCCESS")),
            ],
        ),
        "b" => repo(true, vec![pr(3, "b three, unseen", OLD, Some("SUCCESS"))]),
        n => world0(n),
    };
    let mut asked = vec![];
    let mut searched = vec![];
    let since = shop_since(
        &mut |p: &str| {
            searched.push(p.to_string());
            Ok(found(&[("a", "2025-12-13T00:09:00Z"), ("a", "2025-12-13T00:08:00Z")]))
        },
        &mut poster(&world, &mut asked),
        &mut not_cold,
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        Some(prior),
        &BTreeSet::new(),
        now,
        3_600,
    )
    .unwrap();
    assert_eq!(searched.len(), 1, "one search per owner");
    assert_eq!(asked, ["a"], "only the repo the search named is read again");
    assert_eq!(since.read, Some(BTreeSet::from(["a".to_string()])));
    assert_eq!((since.hot, since.cold), (1, 0));
    assert_eq!(titles(&since.rows, "a"), ["a one", "a two, retitled", "a four"]);
    assert_eq!(titles(&since.rows, "b"), ["b three"], "b is kept as the last snapshot had it");
    assert_eq!(since.no_wip.len(), 1, "c is kept");
    // the cursor moves to this run; a's read moves, b's stays at the first run
    assert_eq!(since.seen.cursor, now);
    assert_eq!(since.seen.full_at, T0);
    assert_eq!(since.seen.repos["a"].read_at, now);
    assert_eq!(since.seen.repos["b"].read_at, T0);
}

#[test]
fn a_pull_request_closed_since_the_cursor_leaves_the_snapshot() {
    let prior = first_run();
    // a's #2 merged, c's only pull request closed (c has no wip, so it has no row left at all);
    // GitHub's search still names both, as it does closed ones
    let world = |name: &str| match name {
        "a" => repo(true, vec![pr(1, "a one", OLD, Some("SUCCESS"))]),
        "c" => repo(false, vec![]),
        n => world0(n),
    };
    let mut asked = vec![];
    let since = shop_since(
        &mut |_: &str| Ok(found(&[("a", "2025-12-13T00:05:00Z"), ("c", "2025-12-13T00:04:00Z")])),
        &mut poster(&world, &mut asked),
        &mut not_cold,
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        Some(prior),
        &BTreeSet::new(),
        T0 + 600,
        3_600,
    )
    .unwrap();
    assert_eq!(asked, ["a", "c"]);
    assert_eq!(titles(&since.rows, "a"), ["a one"]);
    assert_eq!(since.rows.iter().find(|r| r.repo == "a").unwrap().prs_ready, 1);
    assert!(since.no_wip.is_empty(), "{:?}", since.no_wip);
    // and a repo gone from the listing (deleted, archived) leaves with its rows, unread
    let prior = first_run();
    let mut asked = vec![];
    let since = shop_since(
        &mut |_: &str| Ok(found(&[])),
        &mut poster(&world0, &mut asked),
        &mut not_cold,
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &[listing("a", OLD), listing("c", OLD)],
        Some(prior),
        &BTreeSet::new(),
        T0 + 600,
        3_600,
    )
    .unwrap();
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(since.rows.iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), ["a"]);
    assert!(!since.seen.repos.contains_key("b"));
}

#[test]
fn the_search_reaches_back_past_the_cursor_by_the_overlap() {
    let mut path = String::new();
    let items = updated_since(
        &mut |p: &str| {
            path = p.to_string();
            Ok(found(&[("a", "2025-12-13T00:09:00Z")]))
        },
        "bdelanghe",
        "bdelanghe",
        T0,
    )
    .unwrap();
    assert_eq!(OVERLAP_SECS, 120);
    // updated:>=2025-12-12T23:58:00Z, two minutes before the cursor; closed ones too, newest first
    assert!(path.starts_with("/search/issues?q="), "{path}");
    assert!(path.contains("updated%3A%3E%3D2025-12-12T23%3A58%3A00Z"), "{path}");
    assert!(path.contains("is%3Apr") && path.contains("user%3Abdelanghe") && !path.contains("is%3Aopen"), "{path}");
    assert!(path.contains("&sort=updated&order=desc&per_page=100"), "{path}");
    assert_eq!(items.map(|i| i.len()), Some(1));
    // more than one page, or a search GitHub cut short: no list, so every repo is read again
    let more = updated_since(
        &mut |_: &str| Ok(json!({ "total_count": 101, "incomplete_results": false, "items": [] })),
        "bdelanghe",
        "bdelanghe",
        T0,
    )
    .unwrap();
    assert_eq!(more, None);
    let cut = updated_since(
        &mut |_: &str| Ok(json!({ "total_count": 0, "incomplete_results": true, "items": [] })),
        "bdelanghe",
        "bdelanghe",
        T0,
    )
    .unwrap();
    assert_eq!(cut, None);

    // a pull request in the overlap counts unless the repo's last read began after it was updated
    // (less the overlap): that read already saw it
    let seen = ShopSeen {
        cursor: T0,
        full_at: T0,
        repos: [
            ("a".to_string(), SeenRepo { pushed_at: OLD.into(), read_at: T0 }),
            ("b".to_string(), SeenRepo { pushed_at: OLD.into(), read_at: T0 }),
        ]
        .into(),
    };
    let items = found(&[
        ("a", "2025-12-12T23:59:00Z"), // a minute before a's read: within the overlap, counted
        ("b", "2025-12-12T23:55:00Z"), // five minutes before b's read: already seen
        ("new", "2025-12-12T23:00:00Z"), // never read: counted
    ]);
    let changed = changed_repos(items["items"].as_array().unwrap(), &seen);
    assert_eq!(changed, BTreeSet::from(["a".to_string(), "new".to_string()]));
}

#[test]
fn hot_is_named_checks_not_final_or_updated_in_the_last_day() {
    let now = T0;
    let p = |checks: Option<&str>, updated: Option<&str>| Pull {
        number: 7,
        title: "t".into(),
        draft: false,
        head_ref: "pr/7".into(),
        checks: checks.map(str::to_string),
        updated_at: updated.map(str::to_string),
    };
    let none = BTreeSet::new();
    let named = BTreeSet::from(["a#7".to_string()]);
    assert!(!hot_pull("a", &p(Some("success"), Some(OLD)), &none, now));
    assert!(!hot_pull("a", &p(Some("failure"), None), &none, now), "an older snapshot's pull request, final");
    assert!(hot_pull("a", &p(Some("success"), Some(OLD)), &named, now), "on the counter or a land run's head");
    assert!(!hot_pull("b", &p(Some("success"), Some(OLD)), &named, now), "a#7, not b#7");
    assert!(hot_pull("a", &p(Some("pending"), Some(OLD)), &none, now));
    assert!(hot_pull("a", &p(Some("expected"), Some(OLD)), &none, now));
    assert!(hot_pull("a", &p(Some("success"), Some("2025-12-12T00:00:00Z")), &none, now), "a day ago to the second");
    assert!(!hot_pull("a", &p(Some("success"), Some("2025-12-11T23:59:59Z")), &none, now));
}

#[test]
fn a_repo_is_hot_when_new_pushed_to_searched_or_holding_a_hot_pull_request() {
    let prior = first_run();
    let none = BTreeSet::new();
    let now = T0 + 600;
    // nothing touched: nothing read
    let (hot, cold) = touched(&listed(), &prior, Some(&none), &none, now, 3_600);
    assert!(hot.is_empty() && cold.is_empty());
    // a new repo, and one pushed to since its last read (its pushed_at moved)
    let moved = vec![listing("a", OLD), listing("b", "2025-12-13T00:07:00Z"), listing("c", OLD), listing("d", OLD)];
    let (hot, _) = touched(&moved, &prior, Some(&none), &none, now, 3_600);
    assert_eq!(names(&hot), ["b", "d"]);
    // the search named it, or there was no list (too many): every repo
    let (hot, _) = touched(&listed(), &prior, Some(&BTreeSet::from(["c".to_string()])), &none, now, 3_600);
    assert_eq!(names(&hot), ["c"]);
    let (hot, _) = touched(&listed(), &prior, None, &none, now, 3_600);
    assert_eq!(names(&hot), ["a", "b", "c"]);
    // a pull request on the counter, or a land run's head, makes its repo hot
    let (hot, _) = touched(&listed(), &prior, Some(&none), &BTreeSet::from(["b#3".to_string()]), now, 3_600);
    assert_eq!(names(&hot), ["b"]);
}

#[test]
fn a_cold_repo_waits_the_hour_unless_an_event_names_it() {
    let world = |name: &str| match name {
        "b" => repo(true, vec![pr(3, "b three, later", OLD, Some("SUCCESS"))]),
        n => world0(n),
    };
    // half an hour on, nothing named: nothing read, and the cursor still moves
    let mut hot_asked = vec![];
    let mut cold_asked = vec![];
    let since = shop_since(
        &mut |_: &str| Ok(found(&[])),
        &mut poster(&world, &mut hot_asked),
        &mut poster(&world, &mut cold_asked),
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        Some(first_run()),
        &BTreeSet::new(),
        T0 + 1_800,
        3_600,
    )
    .unwrap();
    assert!(hot_asked.is_empty() && cold_asked.is_empty(), "{hot_asked:?} {cold_asked:?}");
    assert_eq!(titles(&since.rows, "b"), ["b three"]);
    assert_eq!(since.seen.cursor, T0 + 1_800);

    // an event names b#3 then: b alone is read again, through the event's reads, and the cursor stays
    let mut asked = vec![];
    let mut got = vec![];
    let ev = shop_pr(
        &mut |p: &str| {
            got.push(p.to_string());
            Ok(listing("b", OLD))
        },
        &mut poster(&world, &mut asked),
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        "b",
        first_run(),
        T0 + 1_800,
    )
    .unwrap();
    assert_eq!(got, ["/repos/bdelanghe/b"]);
    assert_eq!(asked, ["b"]);
    assert_eq!(titles(&ev.rows, "b"), ["b three, later"]);
    assert_eq!(titles(&ev.rows, "a"), ["a one", "a two"], "a is kept");
    assert_eq!(ev.seen.cursor, T0);
    assert_eq!(ev.seen.repos["b"].read_at, T0 + 1_800);
    assert_eq!(parse_only("bdelanghe", "bdelanghe/b#3"), Some(("b".to_string(), 3)));
    assert_eq!(parse_only("bdelanghe", "b#3"), Some(("b".to_string(), 3)));
    assert_eq!(parse_only("bdelanghe", "empathic/b#3"), None);
    assert_eq!(parse_only("bdelanghe", "bdelanghe/b"), None);

    // an hour on, every repo whose last read is an hour old is read, through the cold tier
    let mut hot_asked = vec![];
    let mut cold_asked = vec![];
    let since = shop_since(
        &mut |_: &str| Ok(found(&[])),
        &mut poster(&world, &mut hot_asked),
        &mut poster(&world, &mut cold_asked),
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        Some(first_run()),
        &BTreeSet::new(),
        T0 + 3_600,
        3_600,
    )
    .unwrap();
    assert!(hot_asked.is_empty(), "{hot_asked:?}");
    assert_eq!(cold_asked, ["a", "b", "c"]);
    assert_eq!((since.hot, since.cold), (0, 3));
    assert_eq!(titles(&since.rows, "b"), ["b three, later"]);
}

#[test]
fn a_failed_search_reads_only_what_is_hot_and_keeps_the_cursor() {
    let mut asked = vec![];
    let since = shop_since(
        &mut |_: &str| anyhow::bail!("GET /search/issues -> 403: rate limited"),
        &mut poster(&world0, &mut asked),
        &mut not_cold,
        "bdelanghe",
        "wip/bdelanghe",
        "bdelanghe",
        &listed(),
        Some(first_run()),
        &BTreeSet::new(),
        T0 + 600,
        3_600,
    )
    .unwrap();
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(since.seen.cursor, T0, "the next run asks again from the same cursor");
    assert!(since.search_error.as_deref().is_some_and(|e| e.contains("403")), "{:?}", since.search_error);
}

#[test]
fn the_counter_is_read_again_only_for_repos_read_again() {
    let plated = vec!["a".to_string(), "b".to_string()];
    let last = json!([{ "repo": "a", "numbers": [1], "more": false }, { "repo": "b", "numbers": [3], "more": false }]);
    let read = BTreeSet::from(["a".to_string()]);
    let fresh = counter_fresh(&last, &plated, Some(&read));
    assert_eq!(fresh, ["a"]);
    // a full sweep, or no counter last time: all of them
    assert_eq!(counter_fresh(&last, &plated, None), plated);
    assert_eq!(counter_fresh(&Value::Null, &plated, Some(&read)), plated);
    // a's #1 left the counter, b keeps its row; a repo no longer plated drops out
    let rows = json!([CounterRow { repo: "b".into(), numbers: vec![9], more: false }]);
    assert_eq!(counter_patch(&last, &plated, &fresh, &rows), json!([{ "repo": "b", "numbers": [3], "more": false }]));
    let rows = json!([CounterRow { repo: "a".into(), numbers: vec![2], more: false }]);
    assert_eq!(
        counter_patch(&last, &["a".to_string()], &fresh, &rows),
        json!([{ "repo": "a", "numbers": [2], "more": false }])
    );
    // `next` has a row per pull request: a repo read again has all of its rows replaced
    let last = json!([
        { "repo": "a", "number": 1, "step": "To merge" },
        { "repo": "a", "number": 2, "step": "To fix" },
        { "repo": "b", "number": 3, "step": "To merge" },
    ]);
    let now = json!([{ "repo": "a", "number": 2, "step": "To merge" }]);
    assert_eq!(
        counter_patch(&last, &plated, &fresh, &now),
        json!([{ "repo": "a", "number": 2, "step": "To merge" }, { "repo": "b", "number": 3, "step": "To merge" }])
    );
}

#[test]
fn patch_takes_out_what_was_read_or_left_and_sorts_by_repo() {
    let prior = first_run();
    let (rows, no_wip) = patch(
        prior.rows.clone(),
        prior.no_wip.clone(),
        &BTreeSet::from(["b".to_string()]),
        &BTreeSet::from(["c".to_string()]),
        vec![],
        vec![],
    );
    assert_eq!(rows.iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), ["a"]);
    assert!(no_wip.is_empty());
    let (rows, _) = patch(vec![], vec![], &BTreeSet::new(), &BTreeSet::new(), prior.rows.into_iter().rev().collect(), vec![]);
    assert_eq!(rows.iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), ["a", "b"]);
}
