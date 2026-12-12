//! The README's example plan is a real plan: it parses, and says what the README says it does.

use cake_core::cut::Cut;

fn example() -> String {
    let readme = include_str!("../../../docs/reference.md");
    let start = readme
        .find("```toml\n")
        .expect("the README has an example plan")
        + "```toml\n".len();
    let end = start + readme[start..].find("```").expect("the example is closed");
    readme[start..end].to_string()
}

#[test]
fn the_readme_example_plan_parses_with_every_key_it_shows() {
    let c = Cut::parse(&example()).unwrap();
    assert_eq!(c.meta.base.as_deref(), Some("main"));
    assert_eq!(c.meta.gate.as_deref(), Some("cargo test"));
    assert_eq!(c.meta.check.as_deref(), Some("cargo test {crates}"));
    assert_eq!(
        c.meta.check_provides.get("qualifier").map(String::as_str),
        Some("pr/cli")
    );
    assert_eq!(c.meta.check_reads, vec![".gitleaks.toml"]);
    assert_eq!(c.meta.stale_after.as_deref(), Some("14d"));
    assert_eq!(c.slices.len(), 2);
    let core = &c.slices[0];
    assert_eq!(core.id, "pr/core");
    assert_eq!(core.outcome.as_deref(), Some("Hunks get stable ids"));
    assert_eq!(core.take, vec!["crates/core/**"]);
    assert_eq!(core.proves.len(), 1);
    assert!(core.prose.is_some());
    let cli = &c.slices[1];
    assert_eq!(cli.base.as_deref(), Some("pr/core"));
    // every PR opens ready, so the example names no draft
    assert_eq!(cli.draft, None);
    assert_eq!(cli.reviewers.as_deref(), Some(&["octocat".to_string()][..]));
    assert_eq!(
        cli.check.as_deref(),
        Some("cargo test {crates} -- --include-ignored")
    );
    assert_eq!(c.fridge.never, vec![".qual/**"]);
    assert_eq!(c.fridge.why.as_deref(), Some("not for review"));
}
