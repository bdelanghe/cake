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
