use cake_core::cut::Cut;
use cake_core::lock::{Lock, Step, stale, stamp};

fn lock(steps: &[(&str, &str, Option<u64>)]) -> Lock {
    Lock {
        plan_sha256: "p".into(),
        base: "b".into(),
        wip: "w".into(),
        final_tree: "t".into(),
        steps: steps
            .iter()
            .map(|(o, t, b)| Step {
                owner: (*o).into(),
                tree: (*t).into(),
                baked: *b,
            })
            .collect(),
        selectors: vec![],
    }
}

#[test]
fn stamp_gives_new_slices_now_keeps_earlier_baked_times_and_never_stamps_the_fridge() {
    let prev = lock(&[("pr/1", "a", Some(100)), ("fridge", "b", None)]);
    let mut now = lock(&[
        ("pr/1", "a2", None),
        ("pr/2", "c", None),
        ("fridge", "d", None),
    ]);
    stamp(&mut now, Some(&prev), 5000);
    let baked: Vec<_> = now.steps.iter().map(|s| s.baked).collect();
    assert_eq!(
        baked,
        [Some(100), Some(5000), None],
        "re-slicing keeps pr/1's age"
    );
    let mut first = lock(&[("pr/1", "a", None), ("fridge", "b", None)]);
    stamp(&mut first, None, 7);
    assert_eq!(first.steps[0].baked, Some(7));
    assert_eq!(first.steps[1].baked, None);
}

#[test]
fn baked_times_are_not_part_of_whether_a_lock_is_stale() {
    let on_disk = lock(&[("pr/1", "a", Some(100))]);
    let fresh = lock(&[("pr/1", "a", None)]);
    assert!(stale(&on_disk, &fresh).is_empty());
    let moved = lock(&[("pr/1", "other", None)]);
    assert!(!stale(&on_disk, &moved).is_empty());
}

#[test]
fn baked_round_trips_through_the_lock_file_and_old_locks_still_parse() {
    let l = lock(&[("pr/1", "a", Some(100)), ("fridge", "b", None)]);
    let text = l.to_toml();
    assert!(text.contains("baked = 100"));
    assert!(!text.contains("baked = null"));
    assert_eq!(Lock::parse(&text).unwrap(), l);
    let old =
        "plan_sha256='p'\nbase='b'\nwip='w'\nfinal_tree='t'\n[[steps]]\nowner='pr/1'\ntree='a'\n";
    assert_eq!(Lock::parse(old).unwrap().steps[0].baked, None);
}

#[test]
fn the_plan_can_set_how_long_before_stale_and_when_the_fridge_was_filled() {
    let c = Cut::parse(
        "[meta]\nbase='main'\nstale_after='14d'\n[[slice]]\nid='a'\ntitle='t'\ntake=['x']\nstale_after='3d'\n[[slice]]\nid='b'\ntitle='t'\ntake=['y']\n[fridge]\ntake=[]\nsince='2026-10-01'\n",
    )
    .unwrap();
    assert_eq!(c.meta.stale_after.as_deref(), Some("14d"));
    assert_eq!(c.slices[0].stale_after.as_deref(), Some("3d"));
    assert_eq!(c.slices[1].stale_after, None);
    assert_eq!(c.fridge.since.as_deref(), Some("2026-10-01"));
}
