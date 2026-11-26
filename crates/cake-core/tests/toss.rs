use cake_core::cut::Cut;
use cake_core::plan::{toss_slice, untoss};

const PLAN: &str = r#"
[[slice]]
id = "pr/1"
title = "one"
take = ["a.txt"]

[fridge]
take = ["b.txt"]
why = "not yet"
since = "2026-11-01"
never = ["cake/live/", "notes.md~TODO"]
"#;

#[test]
fn tossing_the_fridge_empties_take_and_keeps_never() {
    let (new, taken) = toss_slice(PLAN, "fridge").unwrap();
    let cut = Cut::parse(&new).unwrap();
    assert!(cut.fridge.take.is_empty());
    // what no slice may serve is a protection, not fridge contents: a toss keeps it
    assert_eq!(cut.fridge.never, ["cake/live/", "notes.md~TODO"]);
    // and undo still brings the whole fridge back
    let back = Cut::parse(&untoss(&new, &taken).unwrap()).unwrap();
    assert_eq!(back.fridge.take, ["b.txt"]);
    assert_eq!(back.fridge.never, ["cake/live/", "notes.md~TODO"]);
}
