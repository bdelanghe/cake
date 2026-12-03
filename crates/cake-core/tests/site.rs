//! `[meta.site]`: cake's own site is linked from cake's own PRs only.

use cake_core::cut::Cut;

fn parse(repo: &str, url: &str, live: bool) -> anyhow::Result<Cut> {
    Cut::parse(&format!(
        "[meta]\nbase='main'\n[meta.site]\nrepo='{repo}'\nurl='{url}'\ntext='Visit'\nlive={live}\n[fridge]\ntake=[]\n"
    ))
}

#[test]
fn another_repo_that_links_cakes_site_is_refused() {
    for url in [
        "https://cake.place",
        "https://cake.place/shop",
        "https://CAKE.place.",
        "https://cake.place:443/",
        "https://x@cake.place/",
        "https://www.cake.place?a=b",
        "cake.place",
    ] {
        for live in [true, false] {
            let e = parse("o/r", url, live).expect_err(url).to_string();
            assert!(e.contains("only bdelanghe/cake links it"), "{e}");
        }
    }
}

#[test]
fn cake_links_its_site_and_another_repo_links_its_own() {
    for (repo, url) in [
        ("bdelanghe/cake", "https://cake.place"),
        ("Bdelanghe/Cake", "https://cake.place"),
        ("o/r", "https://example.test"),
        ("o/r", "https://notcake.place"),
        ("o/r", "https://cake.place.example.test"),
    ] {
        assert!(parse(repo, url, true).is_ok(), "{repo} {url}");
    }
}
