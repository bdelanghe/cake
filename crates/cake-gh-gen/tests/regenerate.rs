//! The committed wire types are exactly what the committed subset generates: a spec bump is
//! `cake-gh-gen subset` + `generate` in one reviewed PR, never a hand edit.

use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn generated_rs_is_what_the_subset_generates() {
    let subset: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("crates/cake-gh/spec/github-subset.json")).unwrap(),
    )
    .unwrap();
    let want = cake_gh_gen::generate(&subset).unwrap();
    let have = std::fs::read_to_string(root().join("crates/cake-gh/src/generated.rs")).unwrap();
    assert!(
        want == have,
        "crates/cake-gh/src/generated.rs differs from what the subset generates: run `cargo run -p cake-gh-gen -- generate`"
    );
}

#[test]
fn the_subset_names_its_pinned_source_and_every_operation_cake_uses() {
    let subset: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("crates/cake-gh/spec/github-subset.json")).unwrap(),
    )
    .unwrap();
    assert!(
        subset["$comment"]
            .as_str()
            .unwrap()
            .contains("c66e298030d4070b70a569dcd4268b3a041b5380")
    );
    for d in [
        "pull-request",
        "pull-request-simple",
        "pull-request-stack-minimal",
        "pull-request-stack",
        "pulls-create-body",
        "pulls-update-body",
        "check-runs-list",
    ] {
        assert!(subset["definitions"].get(d).is_some(), "{d}");
    }
}
