//! A flag is never read from another flag's value, for every verb (`cli::no_flag_as_value`).
//!
//! Each verb finds a bare flag by looking for the word anywhere in its arguments, so a value
//! that is `--apply` would authorize the verb. One gate, before any verb reads its arguments,
//! refuses a flag in a value's place. It works from `cli::VALUED`, the list of every flag read
//! with a value. This file holds that list to the source, and runs the gate through the binary.

use std::path::Path;
use std::process::Command;

/// The `"--flag"` literals between `start` and the next `];` of `text`.
fn list(text: &str, start: &str) -> Vec<String> {
    let from = text.find(start).unwrap_or_else(|| panic!("no `{start}` in cli.rs")) + start.len();
    let block = &text[from..from + text[from..].find("];").expect("the list ends")];
    block
        .split('"')
        .filter(|w| w.starts_with("--"))
        .map(str::to_string)
        .collect()
}

/// The flag of each valued read in `text`: `arg(args, "--flag", ..)`, on one line or several,
/// and `position(|a| a == "--flag")`.
fn valued_reads(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut pieces = text.split("arg(");
    let mut before = pieces.next().unwrap_or("");
    for piece in pieces {
        let own_word = !before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        let call = &piece[..piece.find(')').unwrap_or(piece.len())];
        if own_word
            && call.contains("args")
            && let Some(flag) = call.split('"').find(|w| w.starts_with("--"))
        {
            found.push(flag.to_string());
        }
        before = piece;
    }
    for piece in text.split("position(|a| a == \"").skip(1) {
        let flag = &piece[..piece.find('"').unwrap_or(0)];
        if flag.starts_with("--") {
            found.push(flag.to_string());
        }
    }
    found
}

#[test]
fn every_flag_read_with_a_value_is_in_the_gates_list() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let cli = std::fs::read_to_string(src.join("cli.rs")).unwrap();
    let valued = list(&cli, "const VALUED: &[&str] = &[");
    assert!(valued.len() > 50, "the list was not read: {valued:?}");
    for dual in list(&cli, "const DUAL: &[&str] = &[") {
        assert!(valued.contains(&dual), "{dual} is in DUAL and not in VALUED");
    }
    let mut missing = Vec::new();
    let mut files = 0;
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        files += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        // the code, not its tests
        let code = text.split("#[cfg(test)]").next().unwrap_or("");
        for flag in valued_reads(code) {
            if !valued.contains(&flag) {
                missing.push(format!("{flag} ({})", path.display()));
            }
        }
    }
    assert!(files > 10, "the source was not read: {files} files");
    assert!(
        missing.is_empty(),
        "read with a value, and not in cli::VALUED, so the gate does not guard it: {missing:?}"
    );
}

fn cake(args: &[&str]) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(dir.path())
        .args(args)
        .output()
        .unwrap();
    (
        o.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
    )
}

#[test]
fn an_apply_in_a_flags_value_is_refused_for_every_verb_before_anything_runs() {
    for args in [
        // the two verbs of the refusal
        &["pr", "open", "--github-repo", "o/r", "--head", "b", "--body-file", "f", "--title", "--apply"][..],
        &["pr", "open", "--github-repo", "o/r", "--head", "b", "--title", "t", "--body-file", "--apply"],
        &["pr", "open", "--head", "b", "--title", "t", "--body-file", "f", "--github-repo", "--apply"],
        &["pr", "open", "--github-repo", "o/r", "--title", "t", "--body-file", "f", "--head", "--apply"],
        &["pr", "push", "b", "--github-repo", "o/r", "--base", "--apply"],
        &["pr", "push", "b", "--github-repo", "o/r", "--repo", "--apply"],
        &["pr", "push", "b", "--github-repo", "o/r", "--remote", "--apply"],
        &["pr", "push", "b", "--github-repo", "o/r", "--github", "--apply"],
        // and the others: the gate stands before every verb
        &["land", "--github-repo", "--apply"],
        &["stand", "--wip", "--apply"],
        &["serve", "pr", "--only", "--apply"],
        &["tidy", "branches", "--github-repo", "--apply"],
        &["signed-orders", "--queue", "--apply"],
        &["land", "--queue", "--apply-delegated"],
        &["no-such-verb", "--title", "--apply"],
        // any flag in a value's place, not only --apply
        &["stand", "--wip", "--push"],
    ] {
        let (ok, text) = cake(args);
        assert!(!ok, "{args:?}: {text}");
        assert!(
            text.contains("a flag is never read from another flag's value; nothing was done"),
            "{args:?}: {text}"
        );
    }
}

#[test]
fn a_flag_that_is_also_bare_may_stand_before_another_flag() {
    // `--queue` and `--resolve` are taken bare by some verbs: the gate lets a flag follow them,
    // and only refuses a word that authorizes
    for args in [
        &["no-such-verb", "--queue", "--ask"][..],
        &["no-such-verb", "--resolve", "--restack"],
        &["no-such-verb", "--apply", "--title", "t"],
    ] {
        let (_, text) = cake(args);
        assert!(
            !text.contains("a flag is never read from another flag's value"),
            "{args:?}: {text}"
        );
    }
}
