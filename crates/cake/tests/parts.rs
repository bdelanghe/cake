//! `cake ui parts`: writes one HTML fragment per component and state (plus `ui.css` and
//! `parts.json`) for Storybook, rendered by the same functions `cake serve ui`'s pages use.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn run(out: &Path) {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .args(["ui", "parts", "--out"])
        .arg(out)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn writes_ui_css_and_parts_json_plus_every_part_file() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("parts");
    run(&out);

    assert!(out.join("ui.css").is_file(), "ui.css missing");
    let css = std::fs::read_to_string(out.join("ui.css")).unwrap();
    assert!(css.contains(":root{--ink:"), "ui.css: tokens on :root");
    assert!(css.contains(".chip.pinned"), "ui.css: component rules, not just tokens");

    let index: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(out.join("parts.json")).unwrap()).unwrap();
    assert!(index.len() >= 15, "expected a healthy number of parts, got {}", index.len());

    // every component named in the task shows up at least once
    let names: HashSet<&str> = index.iter().map(|p| p["name"].as_str().unwrap()).collect();
    for want in [
        "target-card",
        "repo-card",
        "slice-row",
        "chip",
        "how-it-works",
        "difference-line",
        "notice",
        "mark",
    ] {
        assert!(names.contains(want), "no part named {want:?} in parts.json: {names:?}");
    }

    for p in &index {
        let name = p["name"].as_str().unwrap();
        let state = p["state"].as_str().unwrap();
        let file = p["file"].as_str().unwrap();
        let description = p["description"].as_str().unwrap();
        assert!(!description.is_empty(), "{name}.{state}: empty description");

        let path = out.join(file);
        let html = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?} missing: {e}"));
        assert!(!html.trim().is_empty(), "{file}: fragment is empty");

        // no unescaped fixture markup: the fixtures in parts.rs deliberately carry "<ids>",
        // "<wip>", "<notes>" and "<owner>" to prove escaping survived the round trip.
        for raw in ["<ids>", "<wip>", "<notes>", "<owner>"] {
            assert!(!html.contains(raw), "{file}: unescaped fixture markup {raw:?} leaked into the fragment: {html}");
        }
        // every literal "<" in the fragment opens a real tag or an entity, never bare fixture text
        for (i, _) in html.match_indices('<') {
            let rest = &html[i..];
            assert!(
                rest.starts_with("</") || rest[1..].chars().next().is_some_and(|c| c.is_ascii_alphabetic()),
                "{file}: a '<' at byte {i} opens neither a tag nor a closing tag: {rest}"
            );
        }
    }
}

#[test]
fn parts_json_files_are_unique_and_every_one_exists() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("parts");
    run(&out);
    let index: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(out.join("parts.json")).unwrap()).unwrap();
    let files: HashSet<&str> = index.iter().map(|p| p["file"].as_str().unwrap()).collect();
    assert_eq!(files.len(), index.len(), "parts.json lists a file more than once");
    for f in &files {
        assert!(out.join(f).is_file(), "{f}: listed in parts.json but not written");
    }
}
