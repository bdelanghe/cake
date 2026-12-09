//! The trunk is one answer for every verb: `[meta] trunk`, else `[meta] base`, else `main`.

use cake_core::cut::Cut;
use cake_core::resolve::resolve;

#[test]
fn a_slice_based_on_the_named_trunk_resolves() {
    // the plan stands on a remote-tracking ref; its PRs go into develop
    let cut = Cut::parse(
        "[meta]\nbase = 'origin/develop'\ntrunk = 'develop'\n\
         [[slice]]\nid = 'one'\ntitle = 'one'\nbase = 'develop'\ntake = []\n\
         [fridge]\ntake = []\n",
    )
    .unwrap();
    let r = resolve(&[], &cut);
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(cut.trunk(), "develop");
}

#[test]
fn the_trunk_falls_back_to_the_base_then_main() {
    let on = |meta: &str| {
        Cut::parse(&format!("[meta]\n{meta}\n[fridge]\ntake = []\n"))
            .unwrap()
            .trunk()
            .to_string()
    };
    assert_eq!(on("base = 'origin/main'\ntrunk = 'main'"), "main");
    assert_eq!(on("base = 'develop'"), "develop");
    assert_eq!(on(""), "main");
}
