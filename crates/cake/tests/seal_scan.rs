//! Source scans that keep the seal by construction (DESIGN-cake-land-seal, section 3).
//!
//! (a) Outside `cake-core/src/pinned_tools.rs`, no non-test code starts a program with
//!     `Command::new`. cake-sign takes its signer command from its caller (crate cake), which builds
//!     it through `cake_core::pinned_tools`, so there is no exception.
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
        // `mod`, `pub mod`, `pub(crate) mod`, `pub(super) mod`: any visibility, then `mod `
        let is_mod = |l: &str| {
            let rest = l.strip_prefix("pub").map_or(l, |r| match r.strip_prefix('(') {
                Some(r) => r.split_once(')').map_or(r, |(_, after)| after),
                None => r,
            });
            rest.trim_start().starts_with("mod ")
        };
        if next.is_some_and(is_mod) {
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
fn only_pinned_tools_start_programs() {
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

    let others: Vec<String> = sites.iter().map(|(rel, line, ..)| format!("{rel}:{line}")).collect();
    assert!(
        others.is_empty(),
        "Command::new outside pinned_tools in non-test code: {others:?}"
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
                let root = if src_of_has_main(&src_of(&k)) { "main" } else { "lib" };
                (k, root.into())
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

/// Every non-test source file of every crate, with its path relative to the workspace root.
fn all_src_files() -> Vec<(String, PathBuf)> {
    let root = root();
    let mut files = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join("crates")) {
        let mut crates: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        crates.sort();
        for c in crates {
            rs_files(&c.join("src"), &mut files);
        }
    }
    assert!(files.len() > 20, "found only {} source files; wrong root?", files.len());
    files
        .into_iter()
        .map(|f| (f.strip_prefix(&root).unwrap_or(&f).to_string_lossy().replace('\\', "/"), f))
        .collect()
}

/// [`non_test`], but a dropped comment line stays as an empty line, so index `i` is line `i + 1`
/// of the file.
fn non_test_lines(src: &str) -> Vec<String> {
    let kept = non_test_cut(src);
    src.lines()
        .take(kept)
        .map(|l| if l.trim_start().starts_with("//") { String::new() } else { l.to_string() })
        .collect()
}

/// How many leading lines of `src` are not test code: [`non_test`]'s cut.
fn non_test_cut(src: &str) -> usize {
    let lines: Vec<&str> = src.lines().collect();
    for i in 0..lines.len() {
        if lines[i].trim() != "#[cfg(test)]" {
            continue;
        }
        let next = lines[i + 1..]
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.starts_with("#[") && !l.is_empty());
        let is_mod = |l: &str| {
            let rest = l.strip_prefix("pub").map_or(l, |r| match r.strip_prefix('(') {
                Some(r) => r.split_once(')').map_or(r, |(_, after)| after),
                None => r,
            });
            rest.trim_start().starts_with("mod ")
        };
        if next.is_some_and(is_mod) {
            return i;
        }
    }
    lines.len()
}

/// F3a: no git cake runs recurses into a submodule, by construction twice over:
/// `pinned_tools::git_env` gives every sealed git `NO_SUBMODULE_RECURSION` as `GIT_CONFIG_COUNT`
/// entries, and every fetch's arguments come from `git_guard::fetch` (`-c` overrides plus
/// `--no-recurse-submodules`). This fails on a `"fetch"`, `"pull"`, `"clone"` or `"submodule"`
/// literal in non-test code anywhere but `git_guard.rs` (unless it is a named site below, with
/// why it is no git argument), on a site that sets or clears the command-scope configuration
/// variables outside `pinned_tools`, and on any `--recurse-submodules`.
#[test]
fn every_git_fetch_goes_through_the_one_wrapper_and_recurses_into_no_submodule() {
    let env = cake_core::pinned_tools::git_env(Path::new("/"));
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_string_lossy().to_string());
    let want = cake_core::pinned_tools::NO_SUBMODULE_RECURSION;
    assert_eq!(get("GIT_CONFIG_COUNT"), Some(want.len().to_string()), "{env:?}");
    for (i, (k, v)) in want.iter().enumerate() {
        assert_eq!(get(&format!("GIT_CONFIG_KEY_{i}")).as_deref(), Some(*k), "{env:?}");
        assert_eq!(get(&format!("GIT_CONFIG_VALUE_{i}")).as_deref(), Some(*v), "{env:?}");
    }
    for k in ["submodule.recurse", "fetch.recurseSubmodules", "push.recurseSubmodules"] {
        assert!(want.iter().any(|(n, _)| *n == k), "{k} missing from NO_SUBMODULE_RECURSION");
    }
    let f = cake_core::git_guard::fetch(&["-q", "origin"]);
    let at = f.iter().position(|a| *a == "fetch").expect("the wrapper names fetch");
    assert!(f[..at].windows(2).any(|w| w == ["-c", "submodule.recurse=false"]), "{f:?}");
    assert!(f[..at].windows(2).any(|w| w == ["-c", "fetch.recurseSubmodules=false"]), "{f:?}");
    assert_eq!(f[at + 1], "--no-recurse-submodules", "{f:?}");
    assert_eq!(&f[f.len() - 2..], ["-q", "origin"], "{f:?}");

    const VERBS: &[&str] = &["\"fetch\"", "\"pull\"", "\"clone\"", "\"submodule\""];
    // (file, text on the hit line, why it is not a git argument)
    const NAMED: &[(&str, &str, &str)] = &[
        ("crates/cake/src/standing.rs", "TRANSIENT_FETCH", "a skip's label in `cake stand --all`'s report"),
        ("crates/cake/src/main.rs", "Some(\"fetch\") =>", "cake's own `fetch` verb, matched on cake's argv"),
        ("crates/cake/src/land_prs.rs", "state.join(\"clone\")", "the state clone's directory name"),
    ];
    let mut bad = Vec::new();
    for (rel, f) in all_src_files() {
        // the hook names git verbs to classify what an agent ran; it runs none
        if rel.ends_with("crates/cake/src/hook.rs") {
            continue;
        }
        let lines = non_test_lines(&fs::read_to_string(&f).unwrap());
        for (i, line) in lines.iter().enumerate() {
            if !rel.ends_with("crates/cake-core/src/pinned_tools.rs") {
                for w in ["GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_", "GIT_CONFIG_PARAMETERS"] {
                    if line.contains(w) {
                        bad.push(format!("{rel}:{} names {w} outside pinned_tools", i + 1));
                    }
                }
            }
            if line.contains("\"--recurse-submodules") {
                bad.push(format!("{rel}:{} asks for --recurse-submodules", i + 1));
            }
            if rel.ends_with("crates/cake-core/src/git_guard.rs") || !VERBS.iter().any(|v| line.contains(v)) {
                continue;
            }
            if NAMED.iter().any(|(nf, text, _)| rel.ends_with(nf) && line.contains(text)) {
                continue;
            }
            bad.push(format!("{rel}:{}: {}", i + 1, line.trim()));
        }
    }
    assert!(
        bad.is_empty(),
        "a git fetch, pull, clone or submodule outside cake_core::git_guard::fetch (route it there, or name the site with why it is no git argument): {bad:#?}"
    );
}

/// F5: on the land, sign and stand paths a commit's ancestry or parents never stands alone as
/// "it landed this head": what a merge holds is decided by its tree (`land_prs`'s `carries`,
/// through `landed_as`, or a tree compared after the ancestry). Every site in these files that
/// reads ancestry (`is_ancestor`, `--is-ancestor`) or parents (`.parents`, `--parents`, `^2`) is
/// named below with what decides instead, and how many there are; a new site, or one more of a
/// named shape, fails until a reviewer names it.
#[test]
fn land_decisions_read_ancestry_only_at_named_sites() {
    const FILES: &[&str] = &[
        "crates/cake/src/land_prs.rs",
        "crates/cake/src/signed.rs",
        "crates/cake/src/signed_plan.rs",
        "crates/cake/src/signed_commits.rs",
        "crates/cake/src/stood.rs",
        "crates/cake/src/standing.rs",
        "crates/cake/src/watch.rs",
        "crates/cake/src/main.rs",
        "crates/cake-gh/src/land.rs",
    ];
    const SHAPES: &[&str] = &["is_ancestor(", "--is-ancestor", ".parents", "\"--parents\"", "^2"];
    // (file, text on the line, how many lines, why it is not "it landed")
    const NAMED: &[(&str, &str, usize, &str)] = &[
        ("land_prs.rs", "f.parents != 1", 1, "refuses a head of more than one parent"),
        ("land_prs.rs", "fn is_ancestor(", 1, "the helper"),
        ("land_prs.rs", "\"--is-ancestor\", a, b", 1, "the helper's git call"),
        ("land_prs.rs", "git merge-base --is-ancestor {}", 1, "the helper's refusal text"),
        ("land_prs.rs", "parts.parents.as_slice()", 1, "inside carries: the tree decides"),
        ("land_prs.rs", "self.is_ancestor(m, tip)", 1, "landed_as: on the trunk; carries decides content"),
        ("land_prs.rs", "made.parents", 3, "a commit cake made is held to the one parent it was built on"),
        ("land_prs.rs", "is_ancestor(became, &tip)", 1, "merged_by_cake: on the trunk; the tree is compared after"),
        ("land_prs.rs", "(&self.git.0, sha)?.parents", 1, "merged_by_cake: the base it was built on; the tree is compared after"),
        ("land_prs.rs", "(&self.git.0, became)?.parents", 1, "merged_by_cake: the tip it landed on; the tree is compared after"),
        ("land_prs.rs", "is_ancestor(base, under)", 1, "merged_by_cake: the trunk moved forward; the tree is compared after"),
        ("land_prs.rs", "is_ancestor(&became, onto)", 1, "landed_on_trunk: on the trunk; landed_as decides content"),
        ("land_prs.rs", "(&self.git.0, head)?.parents", 1, "already-landed facts: the merge_tree result decides"),
        ("land_prs.rs", "is_ancestor(parent, onto)", 1, "already-landed facts: the merge_tree result decides"),
        ("land_prs.rs", "is_ancestor(h, head)", 1, "picks a stacked merge base; the built tree is what is signed"),
        ("land_prs.rs", "is_ancestor(h, onto)", 1, "picks a stacked merge base; the built tree is what is signed"),
        ("signed.rs", "is_ancestor(clone, old, new)", 1, "a push's fast-forward precondition"),
        ("signed_commits.rs", ".parents", 5, "signing keeps each commit's parents; the made commit is held to them"),
        ("stood.rs", "\"--parents\"", 1, "check_merge_stand: the merge plan's tree is compared after"),
        ("stood.rs", "is_ancestor(repo, second, &tip)", 1, "check_merge_stand: the merge plan's tree is compared after"),
        ("standing.rs", "--is-ancestor", 3, "whether origin already holds commits, before a push or an undo"),
        ("watch.rs", "--is-ancestor", 1, "a push race: someone pushed after the stand"),
    ];
    let root = root();
    let mut seen = vec![0usize; NAMED.len()];
    let mut bad = Vec::new();
    for rel in FILES {
        let Ok(src) = fs::read_to_string(root.join(rel)) else {
            bad.push(format!("{rel}: not found (moved? update FILES)"));
            continue;
        };
        for (i, line) in non_test_lines(&src).iter().enumerate() {
            if !SHAPES.iter().any(|s| line.contains(s)) {
                continue;
            }
            match NAMED
                .iter()
                .position(|(f, text, ..)| rel.ends_with(&format!("/{f}")) && line.contains(text))
            {
                Some(k) => seen[k] += 1,
                None => bad.push(format!("{rel}:{}: {}", i + 1, line.trim())),
            }
        }
    }
    for (k, (f, text, n, _)) in NAMED.iter().enumerate() {
        if seen[k] != *n {
            bad.push(format!("{f}: `{text}` is at {} line(s), named for {n}", seen[k]));
        }
    }
    assert!(
        bad.is_empty(),
        "ancestry or parents read on a land path outside the named sites (decide by the tree, through land_prs's carries, or name the site with why): {bad:#?}"
    );
}

/// The non-test body of the `fn name` in `lines` (from its line to the first line that closes at
/// its indent), joined; empty when there is no such fn.
fn fn_body(lines: &[String], name: &str) -> String {
    let open = format!("fn {name}(");
    let Some(at) = lines.iter().position(|l| l.contains(&open)) else {
        return String::new();
    };
    let indent = lines[at].len() - lines[at].trim_start().len();
    let close = format!("{}}}", " ".repeat(indent));
    let end = lines[at..]
        .iter()
        .position(|l| l.starts_with(&close) && l.trim() == "}")
        .map_or(lines.len(), |k| at + k + 1);
    lines[at..end].join("\n")
}

/// F8d: no value cake prints or keeps reaches its sink unredacted, by construction at the sinks.
/// Every printed line goes through `cake_core::seal::emit` (the `redacted_*print*` macros), so
/// this fails on any raw `println!`, `print!`, `eprintln!`, `eprint!` or `dbg!` in non-test code,
/// on a direct `std::io::stdout()`/`stderr()` handle or an inherited stdout or stderr anywhere but
/// the named redacting writers, and on a file opened for writing in crate cake whose writer is not
/// named below: a persisted record or line is named as redacting (and its body must call
/// `seal::redact`/`redact_json`/`redacted_json`) or with why no outside value reaches it. Anchors
/// hold the type and the final printer: the stop's detail and the run's reason are
/// `seal::Redacted`, the run record is `redact_json`ed, and `fn main`'s error is redacted.
#[test]
fn every_print_and_persisted_record_passes_through_redaction() {
    // (file, how many, why the raw macro is there)
    const RAW_PRINT_OK: &[(&str, usize, &str)] = &[
        (
            "crates/cake-sign/src/serve.rs",
            2,
            "cake-sign has no cake-core dependency; the lines say a sign request's id and cake's own queued text, never git's or GitHub's words",
        ),
        ("crates/cake-gh-gen/src/main.rs", 2, "build-time code generator, not shipped and run on no landing"),
    ];
    // (file, text on the line, why that handle is a redacting sink)
    const HANDLES_OK: &[(&str, &str, &str)] = &[
        ("crates/cake-core/src/seal.rs", "std::io::stdout().lock()", "`seal::emit`, after `redact`"),
        ("crates/cake-core/src/seal.rs", "std::io::stderr().lock()", "`seal::emit`, after `redact`"),
        ("crates/cake/src/cli.rs", "std::io::stdout().lock()", "`cli::out`, after `redact`"),
        ("crates/cake/src/main.rs", "RedactingWriter::new(std::io::stderr())", "the signer's progress, through `RedactingWriter`"),
        ("crates/cake-core/src/seal.rs", ".stdin(Stdio::inherit())", "stdin, not an output"),
    ];
    // (file, fn, None when it redacts, Some(why) when no outside value is written)
    const WRITERS: &[(&str, &str, Option<&str>)] = &[
        ("crates/cake/src/accept.rs", "append_audit", None),
        ("crates/cake/src/land_prs.rs", "append_text", None),
        ("crates/cake/src/main.rs", "append_line", None),
        ("crates/cake/src/wip_push.rs", "append_line", None),
        ("crates/cake/src/signed_delegated.rs", "receipt", None),
        ("crates/cake/src/runs.rs", "write_atomic", Some("writes `Fields::json`, which is redacted (anchored below)")),
        ("crates/cake/src/runs.rs", "claim", Some("creates the file empty")),
        ("crates/cake/src/runs.rs", "claim_pair", Some("creates the files empty")),
        ("crates/cake/src/runs.rs", "lock_repo", Some("a lock file: nothing is written")),
        ("crates/cake/src/land_prs.rs", "take", Some("the state lock: writes this process's pid")),
        ("crates/cake/src/standing.rs", "take", Some("the stand lock: writes this process's pid")),
        ("crates/cake/src/hook.rs", "append", Some("the hook's own log of what an agent ran, on no land or plan path")),
    ];
    let mut bad = Vec::new();
    let mut raw_seen = vec![0usize; RAW_PRINT_OK.len()];
    let mut handle_seen = vec![0usize; HANDLES_OK.len()];
    let mut writer_seen = vec![0usize; WRITERS.len()];
    for (rel, f) in all_src_files() {
        let lines = non_test_lines(&fs::read_to_string(&f).unwrap());
        let text = lines.join("\n");
        for mac in ["println!", "print!", "eprintln!", "eprint!", "dbg!"] {
            for at in word_hits(&text, &mac[..mac.len() - 1]) {
                if text[at + mac.len() - 1..].starts_with('!') {
                    match RAW_PRINT_OK.iter().position(|(file, _, _)| rel == *file) {
                        Some(k) => raw_seen[k] += 1,
                        None => bad.push(format!("{rel}:{}: raw {mac} (use cake_core::redacted_{mac})", line_of(&text, at))),
                    }
                }
            }
        }
        for (i, line) in lines.iter().enumerate() {
            if ["io::stdout", "io::stderr", "Stdio::inherit", "io::Stdout", "io::Stderr"].iter().any(|h| line.contains(h)) {
                match HANDLES_OK.iter().position(|(file, t, _)| rel == *file && line.contains(t)) {
                    Some(k) => handle_seen[k] += 1,
                    None => bad.push(format!("{rel}:{}: stdout or stderr outside the redacting sinks: {}", i + 1, line.trim())),
                }
            }
            if rel.starts_with("crates/cake/src/") && line.contains("OpenOptions::new()") {
                let owner = lines[..=i]
                    .iter()
                    .rev()
                    .find_map(|l| {
                        let (_, after) = l.split_once("fn ")?;
                        let name: String = after.chars().take_while(|c| is_ident(*c)).collect();
                        (!name.is_empty()).then_some(name)
                    })
                    .unwrap_or_default();
                match WRITERS.iter().position(|(file, name, _)| rel == *file && owner == *name) {
                    Some(k) => writer_seen[k] += 1,
                    None => bad.push(format!("{rel}:{}: a file opened in fn {owner}, a writer not named as redacting", i + 1)),
                }
            }
        }
    }
    for (k, (file, n, _)) in RAW_PRINT_OK.iter().enumerate() {
        if raw_seen[k] != *n {
            bad.push(format!("{file}: {} raw print(s), named for {n}", raw_seen[k]));
        }
    }
    for (k, (file, t, _)) in HANDLES_OK.iter().enumerate() {
        if handle_seen[k] != 1 {
            bad.push(format!("{file}: `{t}` is at {} line(s), named for 1", handle_seen[k]));
        }
    }
    let root = root();
    for (k, (file, name, why)) in WRITERS.iter().enumerate() {
        if writer_seen[k] == 0 {
            bad.push(format!("{file}: fn {name} opens no file now; drop it from WRITERS"));
        }
        if why.is_none() {
            let lines = non_test_lines(&fs::read_to_string(root.join(file)).unwrap());
            let body = fn_body(&lines, name);
            if !["seal::redact(", "redact_json(", "redacted_json("].iter().any(|r| body.contains(r)) {
                bad.push(format!("{file}: fn {name} writes a persisted line without seal::redact"));
            }
        }
    }
    // anchors: the typed values and the last printer
    let read = |f: &str| non_test_lines(&fs::read_to_string(root.join(f)).unwrap());
    let land = read("crates/cake/src/land_prs.rs").join("\n");
    if !land.contains("detail: cake_core::seal::Redacted,") {
        bad.push("land_prs.rs: Stop.detail is no longer seal::Redacted".into());
    }
    let runs = read("crates/cake/src/runs.rs");
    if !runs.join("\n").contains("reason: Option<cake_core::seal::Redacted>,") {
        bad.push("runs.rs: Fields.reason is no longer seal::Redacted".into());
    }
    if !fn_body(&runs, "json").contains("redact_json(") {
        bad.push("runs.rs: Fields::json no longer redact_jsons the record".into());
    }
    let main = read("crates/cake/src/main.rs");
    if !fn_body(&main, "main").contains("seal::redact(") {
        bad.push("main.rs: fn main prints the final error without seal::redact".into());
    }
    if !fn_body(&read("crates/cake/src/cli.rs"), "out").contains("seal::redact(") {
        bad.push("cli.rs: out prints without seal::redact".into());
    }
    assert!(bad.is_empty(), "a printed or persisted value can reach its sink unredacted: {bad:#?}");
}

/// F3b: every git a signing module runs in a repository (a signed target's clone in `signed` and
/// `signed_plan`, the repository `verify-signed` reads in `signed_commits`, `stood`'s and
/// `approvers`') is built by `git_guard::checked_git` or `git_guard::checked_transport_git`, and
/// those two check that repository's own configuration before they build any git. This fails on
/// a pinned git constructor, or a bare `git`, named in one of those modules.
#[test]
fn every_signing_module_git_checks_the_repository_configuration_first() {
    const SIGNING: &[&str] = &[
        "crates/cake/src/signed.rs",
        "crates/cake/src/signed_plan.rs",
        "crates/cake/src/signed_commits.rs",
        "crates/cake/src/stood.rs",
        "crates/cake/src/approvers.rs",
    ];
    const BUILDERS: &[&str] =
        &["sealed_git(", "transport_git(", "account_git(", "account_transport_git(", "Command::new(\"git\")"];
    let mut bad = Vec::new();
    let mut seen = 0;
    for (rel, f) in all_src_files() {
        if !SIGNING.iter().any(|s| rel.ends_with(s)) {
            continue;
        }
        seen += 1;
        for (i, line) in non_test_lines(&fs::read_to_string(&f).unwrap()).iter().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if BUILDERS.iter().any(|b| code.contains(b)) && !code.contains("git_guard::checked_") {
                bad.push(format!("{rel}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    assert_eq!(seen, SIGNING.len(), "a signing module moved or was renamed: {SIGNING:?}");
    let guard = non_test_lines(&fs::read_to_string(root().join("crates/cake-core/src/git_guard.rs")).unwrap());
    for f in ["checked_git", "checked_transport_git"] {
        let body = fn_body(&guard, f);
        let check = body.find("check_caller_repo(");
        let build = body.find("pinned_tools::");
        assert!(
            matches!((check, build), (Some(c), Some(b)) if c < b),
            "git_guard::{f} must check the repository's configuration before it builds git: {body}"
        );
    }
    assert!(
        bad.is_empty(),
        "a signing module builds git without git_guard::checked_git or checked_transport_git (the repository's configuration would go unchecked): {bad:#?}"
    );
}

/// F8d: no child cake starts prints to cake's terminal as it was. A child whose output is
/// inherited (`.status()`) runs through `cake_core::seal::status_redacted` instead, which captures
/// its output and relays it through `seal::emit`, redacted; a spawned child pipes or drops its
/// output. Every `.status()` and `.spawn()` left in non-test code is named below, per file, with
/// how many and why nothing raw reaches the terminal; one more, anywhere, fails until a reviewer
/// names it or routes it through `status_redacted`.
#[test]
fn every_child_process_output_reaches_the_terminal_only_redacted() {
    // (file, `.status()` count, `.spawn()` count, why)
    const NAMED: &[(&str, usize, usize, &str)] = &[
        ("crates/cake-core/src/cake_box.rs", 1, 1, "the box worker's own run of the caller's command (stdout and stderr go to the run's log file) and home-checks' bwrap run of home's check script (stdout and stderr go to one pipe the worker copies into the log): never cake's terminal"),
        ("crates/cake-core/src/cargo.rs", 0, 1, "the quick check's cargo: stdout and stderr piped, read by cake"),
        ("crates/cake-core/src/check.rs", 1, 1, "the check's child pipes stdout and stderr; the status is `kill` of its group, stderr to /dev/null, which prints nothing"),
        ("crates/cake-core/src/signed_by.rs", 0, 1, "ssh-keygen -Y verify: stdout and stderr piped"),
        ("crates/cake-core/src/stand.rs", 0, 1, "git with stdout and stderr piped"),
        ("crates/cake-core/src/tree.rs", 0, 1, "git with stdout and stderr piped"),
        ("crates/cake-gh/src/client.rs", 0, 1, "gh with stdout and stderr piped"),
        ("crates/cake-gh/src/hub/budget.rs", 2, 1, "the two statuses are HTTP responses'; the spawn is the hub's --on-reserve program, named by the operator at the hub's start, with stdout and stderr to /dev/null and every token variable removed"),
        ("crates/cake-gh/src/hub/cache.rs", 6, 0, "HTTP responses' statuses, no process"),
        ("crates/cake-gh/src/hub/pace.rs", 2, 0, "HTTP responses' statuses, no process"),
        ("crates/cake-gh/src/hub/pool.rs", 1, 1, "the status is an HTTP response's; the spawn's stderr goes to /dev/null"),
        ("crates/cake-gh/src/hub/spend.rs", 2, 0, "HTTP responses' statuses, no process"),
        ("crates/cake-sign/src/lib.rs", 0, 1, "the Secure Enclave signer: stdout and stderr piped"),
        ("crates/cake/src/bakehouses.rs", 2, 0, "a child cake (`cake_self`): everything it prints goes through its own seal::emit"),
        ("crates/cake/src/main.rs", 1, 0, "a child cake (`cake_self`) of `cake land --queue`, which prints through its own seal::emit; the box plan's git, ssh and caller-named program all go through status_redacted"),
        ("crates/cake/src/runs.rs", 0, 1, "the detached run is this cake again (`cake_self`), its output to the run's log, every line of it through seal::emit"),
        ("crates/cake/src/signed_commits.rs", 0, 1, "git with stdout and stderr piped"),
        ("crates/cake/src/signed_plan.rs", 0, 1, "git with stdout and stderr piped"),
        ("crates/cake/src/watch.rs", 1, 0, "git merge-base --is-ancestor, stderr to /dev/null; it prints nothing to stdout"),
    ];
    let mut bad = Vec::new();
    let mut found: Vec<(String, usize, usize)> = Vec::new();
    for (rel, f) in all_src_files() {
        let (mut st, mut sp) = (0, 0);
        for line in non_test_lines(&fs::read_to_string(&f).unwrap()) {
            st += line.matches(".status()").count();
            sp += line.matches(".spawn()").count();
        }
        if st + sp > 0 {
            found.push((rel, st, sp));
        }
    }
    for (rel, st, sp) in &found {
        match NAMED.iter().find(|(f, ..)| rel.ends_with(f)) {
            Some((_, nst, nsp, _)) if (nst, nsp) == (st, sp) => {}
            Some((_, nst, nsp, _)) => bad.push(format!("{rel}: {st} .status() and {sp} .spawn(), named as {nst} and {nsp}")),
            None => bad.push(format!("{rel}: {st} .status() and {sp} .spawn(), none named")),
        }
    }
    for (f, ..) in NAMED {
        if !found.iter().any(|(rel, ..)| rel.ends_with(f)) {
            bad.push(format!("{f}: named, but holds no .status() or .spawn() any more (drop it)"));
        }
    }
    assert!(
        bad.is_empty(),
        "a child process whose output could reach the terminal unredacted (run it through cake_core::seal::status_redacted, or name it with why nothing raw reaches the terminal): {bad:#?}"
    );
}
