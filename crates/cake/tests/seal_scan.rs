//! Source scans that keep the seal by construction (DESIGN-cake-land-seal, section 3).
//!
//! (a) Outside `cake-core/src/pinned_tools.rs`, no non-test code starts a program with
//!     `Command::new`. The one other site, in cake-sign, is the Touch ID signer gate, and the
//!     scan proves its shape: the spawn sits in a function that bails before it unless the build
//!     is a test build.
//! (b) From `cake/src/land_prs.rs`, follow every module it can reach (`crate::m`, `super::m`,
//!     `cake_core::m`, `cake_gh::m`, `cake_sign::m`, also inside `{..}` groups) and assert that no
//!     reachable module's non-test code names an escape (`caller_named`, `caller_program`, a
//!     chitin gate and so on). The scan is a module-level over-approximation: a module counts as
//!     reachable when any of its text names the next one, whether or not any call path gets
//!     there. That is stronger than a call graph, so it can only fail where a call graph passes,
//!     never the other way round.
//!
//! No allowlist: a hit is moved out of the reachable set or removed. std only, no regex.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

/// The text before the first `#[cfg(test)]` that is followed by a `mod` line, with comment lines
/// dropped.
fn non_test(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let mut cut = lines.len();
    for i in 0..lines.len() {
        if lines[i].trim() != "#[cfg(test)]" {
            continue;
        }
        let next = lines[i + 1..]
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.starts_with("#[") && !l.is_empty());
        if next.is_some_and(|l| l.starts_with("mod ") || l.starts_with("pub mod ")) {
            cut = i;
            break;
        }
    }
    lines[..cut]
        .iter()
        .filter(|l| !l.trim_start().starts_with("//"))
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Byte offsets where `word` occurs with no identifier character on either side.
fn word_hits(text: &str, word: &str) -> Vec<usize> {
    let mut hits = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find(word) {
        let at = from + i;
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        if !before.is_some_and(is_ident) && !after.is_some_and(is_ident) {
            hits.push(at);
        }
        from = at + word.len();
    }
    hits
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

#[test]
fn only_pinned_tools_and_the_signer_gate_start_programs() {
    let root = root();
    let mut files = Vec::new();
    for c in ["cake", "cake-core", "cake-gh", "cake-sign"] {
        rs_files(&root.join("crates").join(c).join("src"), &mut files);
    }
    // any other crate too
    if let Ok(rd) = fs::read_dir(root.join("crates")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !["cake", "cake-core", "cake-gh", "cake-sign"].contains(&n.as_str()) {
                rs_files(&e.path().join("src"), &mut files);
            }
        }
    }
    assert!(files.len() > 20, "found only {} source files; wrong root?", files.len());

    let mut sites = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        if rel.ends_with("crates/cake-core/src/pinned_tools.rs") {
            continue;
        }
        let text = non_test(&fs::read_to_string(f).unwrap());
        for at in word_hits(&text, "Command::new") {
            sites.push((rel.clone(), line_of(&text, at), text.clone(), at));
        }
    }

    // Only the signer gate may remain, and it must be the release-refusing one.
    let others: Vec<String> = sites
        .iter()
        .filter(|(rel, ..)| !rel.ends_with("crates/cake-sign/src/lib.rs"))
        .map(|(rel, line, ..)| format!("{rel}:{line}"))
        .collect();
    assert!(
        others.is_empty(),
        "Command::new outside pinned_tools in non-test code: {others:?}"
    );

    let signer: Vec<_> = sites
        .iter()
        .filter(|(rel, ..)| rel.ends_with("crates/cake-sign/src/lib.rs"))
        .collect();
    assert_eq!(signer.len(), 1, "cake-sign must have exactly one spawn: {signer:?}");
    let (_, _, text, at) = signer[0];
    let head = &text[..*at];
    let fn_at = head.rfind("fn ").expect("the spawn sits in a function");
    let body = &text[fn_at..*at];
    assert!(
        body.starts_with("fn signer_command("),
        "the cake-sign spawn must sit in signer_command, found: {}",
        &body[..body.len().min(60)]
    );
    let bail_at = body.find("bail!(").expect("signer_command must bail before it spawns");
    let guard = &body[..bail_at];
    assert!(
        guard.contains("if !test_build"),
        "signer_command must refuse unless test_build before it spawns"
    );
    // The only caller outside tests hands in the compile-time flag.
    assert!(
        text.contains("signer_command(signer, SIGNER_TEST_BUILD)"),
        "signer_command must be called with SIGNER_TEST_BUILD"
    );
    assert!(
        text.contains("const SIGNER_TEST_BUILD: bool = cfg!(any(test, feature = \"test-signers\"));"),
        "SIGNER_TEST_BUILD must be false in a build that is not a test build"
    );
}

const BANNED: &[&str] = &[
    "caller_named",
    "caller_named_on_path",
    "caller_program",
    "chitin_for_tests",
    "chitin_command",
    "chitin_word_pinned",
    "signer_command",
];

const CRATES: &[(&str, &str)] = &[
    ("cake", "cake"),
    ("cake_core", "cake-core"),
    ("cake_gh", "cake-gh"),
    ("cake_sign", "cake-sign"),
];

/// A module's source: `m.rs` or `m/mod.rs`, plus every `.rs` file under `m/`. File names are
/// matched in exact case by listing the directory (a case-insensitive disk would resolve `Cut.rs`).
fn module_files(src: &Path, m: &str) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(src) else { return Vec::new() };
    let names: BTreeSet<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    let mut out = Vec::new();
    if names.contains(&format!("{m}.rs")) {
        out.push(src.join(format!("{m}.rs")));
    }
    if names.contains(m) && src.join(m).is_dir() {
        rs_files(&src.join(m), &mut out);
    }
    out
}

/// Identifiers that follow `prefix` (`crate::`, `cake_core::` ...), looking through one `{..}`
/// group with nested groups (`cake_core::{a, b::{c, d}}` yields `a`, `b`).
fn after_prefix(text: &str, prefix: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find(prefix) {
        let at = from + i;
        from = at + prefix.len();
        if text[..at].chars().next_back().is_some_and(is_ident) {
            continue; // `xcrate::`
        }
        let rest = &text[from..];
        if let Some(group) = rest.strip_prefix('{') {
            let mut depth = 1;
            let mut item = String::new();
            let mut at_start = true;
            for c in group.chars() {
                match c {
                    '{' => {
                        depth += 1;
                        at_start = false;
                    }
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    ',' if depth == 1 => {
                        if !item.is_empty() {
                            found.push(std::mem::take(&mut item));
                        }
                        at_start = true;
                    }
                    c if depth == 1 && at_start && is_ident(c) => item.push(c),
                    c if depth == 1 && c.is_whitespace() && item.is_empty() => {}
                    _ => at_start = false,
                }
            }
            if !item.is_empty() {
                found.push(item);
            }
        } else {
            let id: String = rest.chars().take_while(|c| is_ident(*c)).collect();
            if !id.is_empty() {
                found.push(id);
            }
        }
    }
    found
}

#[test]
fn nothing_land_prs_reaches_can_use_a_caller_named_program_or_a_chitin_gate() {
    let root = root();
    let src_of = |c: &str| root.join("crates").join(c).join("src");

    // node = (crate dir, module); `lib` / `main` stand for the crate root file
    type Node = (String, String);
    let start: Node = ("cake".into(), "land_prs".into());
    let mut seen: BTreeMap<Node, Vec<PathBuf>> = BTreeMap::new();
    let mut todo = vec![start.clone()];

    while let Some(node) = todo.pop() {
        if seen.contains_key(&node) {
            continue;
        }
        let (krate, m) = &node;
        let src = src_of(krate);
        let mut files = module_files(&src, m);
        if files.is_empty() {
            let root_file = if krate == "cake" { "main.rs" } else { "lib.rs" };
            files.push(src.join(root_file));
        }
        let mut next: Vec<Node> = Vec::new();
        for f in &files {
            let text = non_test(&fs::read_to_string(f).unwrap_or_default());
            // `crate::` and `super::` stay in this crate; the named crates cross over.
            for prefix in ["crate::", "super::"] {
                for id in after_prefix(&text, prefix) {
                    next.push((krate.clone(), id));
                }
            }
            for (name, dir) in CRATES {
                if *dir == krate.as_str() {
                    continue;
                }
                for id in after_prefix(&text, &format!("{name}::")) {
                    next.push((dir.to_string(), id));
                }
            }
        }
        seen.insert(node, files);
        for (k, id) in next {
            let n: Node = if module_files(&src_of(&k), &id).is_empty() {
                // not a module: an item of the crate root file
                (k, if src_of_has_main(&src_of(&k)) { "main".into() } else { "lib".into() })
            } else {
                (k, id)
            };
            if !seen.contains_key(&n) {
                todo.push(n);
            }
        }
    }

    let reachable: Vec<String> = seen.keys().map(|(k, m)| format!("{k}::{m}")).collect();
    assert!(seen.len() > 5, "reachability found too little: {reachable:?}");

    let mut hits = Vec::new();
    for ((k, m), files) in &seen {
        for f in files {
            let rel = f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/");
            if rel.ends_with("crates/cake-core/src/pinned_tools.rs") {
                continue;
            }
            let text = non_test(&fs::read_to_string(f).unwrap_or_default());
            for w in BANNED {
                for at in word_hits(&text, w) {
                    hits.push(format!("{k}::{m} ({rel}:{}) uses {w}", line_of(&text, at)));
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "land_prs reaches an escape: {hits:#?}\nreachable modules: {reachable:#?}"
    );
}

/// A binary crate root (`main.rs`) rather than a library root.
fn src_of_has_main(src: &Path) -> bool {
    src.join("main.rs").is_file() && !src.join("lib.rs").is_file()
}
