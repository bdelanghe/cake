use cake_core::cut::Cut;
use cake_core::lock::{Lock, Step};
use cake_core::shelf::report;

const DAY: u64 = 24 * 3600;
const NOW: u64 = 1_792_800_000 + 40 * DAY; // 2026-12-03

fn cut(extra_meta: &str, slice_b: &str, fridge: &str) -> Cut {
    Cut::parse(&format!(
        "[meta]\nbase='main'\n{extra_meta}\n[[slice]]\nid='pr/a'\ntitle='a'\ntake=['x']\n[[slice]]\nid='pr/b'\ntitle='b'\ntake=['y']\n{slice_b}\n[fridge]\ntake=[]\n{fridge}\n"
    ))
    .unwrap()
}

fn lock(a: Option<u64>, b: Option<u64>) -> Lock {
    let step = |o: &str, baked| Step {
        owner: o.into(),
        tree: "t".into(),
        baked,
    };
    Lock {
        plan_sha256: "p".into(),
        base: "b".into(),
        wip: "w".into(),
        final_tree: "t".into(),
        steps: vec![step("pr/a", a), step("pr/b", b), step("fridge", None)],
        selectors: vec![],
    }
}

#[test]
fn each_slice_is_fresh_or_stale_by_age_with_the_plans_default_and_overrides() {
    let l = lock(Some(NOW - 2 * DAY), Some(NOW - 10 * DAY));
    let r = report(&cut("", "", ""), Some(&l), NOW).unwrap();
    let st: Vec<_> = r
        .owners
        .iter()
        .map(|o| (o.owner.as_str(), o.state))
        .collect();
    assert_eq!(
        st,
        [("pr/a", "fresh"), ("pr/b", "stale")],
        "the fridge is not a slice"
    );
    assert_eq!(r.owners[1].age_days, Some(10));
    assert_eq!(r.foryou.len(), 1);
    assert_eq!(r.foryou[0].slice, "pr/b");
    // the plan raises the default; a slice lowers its own
    let r = report(&cut("stale_after='30d'", "", ""), Some(&l), NOW).unwrap();
    assert!(r.foryou.is_empty());
    let r = report(
        &cut("stale_after='30d'", "stale_after='1d'", ""),
        Some(&lock(Some(NOW - 2 * DAY), Some(NOW - 2 * DAY))),
        NOW,
    )
    .unwrap();
    // the override line follows pr/b's take, so it belongs to pr/b: stale at 2 days, while pr/a keeps 30d
    let st: Vec<_> = r
        .owners
        .iter()
        .map(|o| (o.owner.as_str(), o.state))
        .collect();
    assert_eq!(st, [("pr/a", "fresh"), ("pr/b", "stale")]);
    assert_eq!(r.owners[1].stale_after_days, 1);
}

#[test]
fn a_slice_with_no_baked_time_is_unknown_not_guessed_stale() {
    let r = report(
        &cut("", "", ""),
        Some(&lock(None, Some(NOW - 20 * DAY))),
        NOW,
    )
    .unwrap();
    assert_eq!(r.owners[0].state, "unknown");
    assert_eq!(r.owners[0].age_days, None);
    assert_eq!(
        r.foryou
            .iter()
            .map(|f| f.slice.as_str())
            .collect::<Vec<_>>(),
        ["pr/b"]
    );
    let r = report(&cut("", "", ""), None, NOW).unwrap();
    assert!(r.owners.iter().all(|o| o.state == "unknown"), "no lock yet");
}

#[test]
fn the_fridge_reports_its_reason_and_asks_again_after_ninety_days() {
    let l = lock(Some(NOW - 2 * DAY), Some(NOW - 2 * DAY));
    let young = report(
        &cut("", "", "why='waiting on review'\nsince='2026-11-20'"),
        Some(&l),
        NOW,
    )
    .unwrap();
    let f = young.fridge.unwrap();
    assert_eq!(f.why.as_deref(), Some("waiting on review"));
    assert!(!f.review.unwrap().still_want);
    let old = report(&cut("", "", "since='2026-08-01'"), Some(&l), NOW).unwrap();
    assert!(old.fridge.unwrap().review.unwrap().still_want);
    assert!(
        report(&cut("", "", ""), Some(&l), NOW)
            .unwrap()
            .fridge
            .unwrap()
            .review
            .is_none()
    );
}

#[test]
fn a_bad_threshold_or_date_is_an_error_naming_it() {
    let l = lock(Some(NOW), Some(NOW));
    let e = report(&cut("stale_after='soon'", "", ""), Some(&l), NOW)
        .unwrap_err()
        .to_string();
    assert!(e.contains("soon"), "{e}");
    let e = report(&cut("", "", "since='yesterday'"), Some(&l), NOW)
        .unwrap_err()
        .to_string();
    assert!(e.contains("yesterday"), "{e}");
}
