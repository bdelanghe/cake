use cake_core::shelf::{DEFAULT_STALE_AFTER, Shelf, classify, parse_age};

const DAY: u64 = 24 * 3600;

#[test]
fn fresh_under_seven_days_stale_from_seven_days() {
    assert_eq!(DEFAULT_STALE_AFTER, 7 * DAY);
    assert_eq!(classify(0, DEFAULT_STALE_AFTER), Shelf::Fresh);
    assert_eq!(classify(7 * DAY - 1, DEFAULT_STALE_AFTER), Shelf::Fresh);
    assert_eq!(classify(7 * DAY, DEFAULT_STALE_AFTER), Shelf::Stale);
    assert_eq!(classify(30 * DAY, DEFAULT_STALE_AFTER), Shelf::Stale);
}

#[test]
fn the_threshold_is_overridable() {
    assert_eq!(classify(2 * DAY, DAY), Shelf::Stale);
    assert_eq!(classify(2 * DAY, 3 * DAY), Shelf::Fresh);
}

#[test]
fn ages_parse_as_s_m_h_d_w_and_refuse_nonsense() {
    assert_eq!(parse_age("7d").unwrap(), 7 * DAY);
    assert_eq!(parse_age("36h").unwrap(), 36 * 3600);
    assert_eq!(parse_age("2w").unwrap(), 14 * DAY);
    assert_eq!(parse_age("90m").unwrap(), 5400);
    assert_eq!(parse_age("45s").unwrap(), 45);
    for bad in ["", "d", "7", "7x", "-1d", "1.5d", "7 d"] {
        assert!(parse_age(bad).is_err(), "{bad:?}");
    }
}

// ---- the For-you list, the fridge clock and dates -------------------------------------------

use cake_core::shelf::{Clock, FRIDGE_STILL_WANT_AFTER, foryou, fridge_review, parse_date};

const DAY_S: u64 = 24 * 3600;

fn clock(id: &str, baked_days_ago: u64, now: u64) -> Clock {
    Clock {
        slice: id.into(),
        baked: Some(now - baked_days_ago * DAY_S),
        stale_after: DEFAULT_STALE_AFTER,
        pr: None,
    }
}

#[test]
fn dates_parse_to_midnight_utc_and_refuse_nonsense() {
    assert_eq!(parse_date("1970-01-01").unwrap(), 0);
    assert_eq!(parse_date("1970-01-02").unwrap(), DAY_S);
    assert_eq!(parse_date("2026-10-24").unwrap(), 1_792_800_000);
    assert_eq!(
        parse_date("2024-02-29").unwrap() + DAY_S,
        parse_date("2024-03-01").unwrap()
    );
    for bad in [
        "",
        "2026-13-01",
        "2026-02-30",
        "26-10-24",
        "2026/10/24",
        "2026-10-2x",
    ] {
        assert!(parse_date(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_foryou_list_is_the_stale_slices_oldest_first_with_three_choices() {
    let now = 1_800_000_000;
    let mut c = vec![
        clock("pr/fresh", 2, now),
        clock("pr/old", 30, now),
        clock("pr/stale", 9, now),
    ];
    c[2].pr = Some(7);
    let list = foryou(&c, now);
    let ids: Vec<_> = list.iter().map(|f| f.slice.as_str()).collect();
    assert_eq!(
        ids,
        ["pr/old", "pr/stale"],
        "fresh is not listed; oldest first"
    );
    assert_eq!(list[0].age_days, 30);
    assert_eq!(list[1].age_days, 9);
    assert_eq!(list[1].pr, Some(7));
    assert_eq!(list[1].choices, ["land", "fridge", "toss"]);
    assert!(
        list[1].line.contains("pr/stale")
            && list[1].line.contains("9 days")
            && list[1].line.contains("PR #7"),
        "{}",
        list[1].line
    );
}

#[test]
fn a_per_slice_threshold_and_an_unknown_age_are_honored() {
    let now = 1_800_000_000;
    let mut c = vec![clock("pr/a", 2, now), clock("pr/b", 10, now)];
    c[0].stale_after = DAY; // this slice goes stale after a day
    c[1].stale_after = 30 * DAY_S; // and this one only after a month
    let ids: Vec<_> = foryou(&c, now).into_iter().map(|f| f.slice).collect();
    assert_eq!(ids, ["pr/a"]);
    // a slice with no known age is not guessed stale
    let unknown = Clock {
        slice: "pr/x".into(),
        baked: None,
        stale_after: DAY,
        pr: None,
    };
    assert!(foryou(&[unknown], now).is_empty());
}

#[test]
fn the_fridge_stops_the_clock_and_asks_again_only_after_ninety_days() {
    assert_eq!(FRIDGE_STILL_WANT_AFTER, 90 * DAY_S);
    let now = 1_800_000_000;
    let day = |n: u64| Some(now - n * DAY_S);
    assert!(
        fridge_review(None, now).is_none(),
        "no 'since': nothing to say"
    );
    let young = fridge_review(day(30), now).unwrap();
    assert_eq!(young.age_days, 30);
    assert!(!young.still_want, "kept on purpose, quiet");
    let old = fridge_review(day(90), now).unwrap();
    assert!(old.still_want, "90 days: still want this?");
    assert!(fridge_review(day(120), now).unwrap().still_want);
}
