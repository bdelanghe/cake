//! `words_at` answers which words a commit's tree holds as whole words in its text files, the
//! same set `git grep -I -h -o -w -F` gives, read in process.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn grep(d: &Path, commit: &str, words: &BTreeSet<String>) -> BTreeSet<String> {
    use std::io::Write;
    let mut c = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["grep", "-I", "-h", "-o", "-w", "-F", "-f", "-", commit])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pats: String = words.iter().map(|w| format!("{w}\n")).collect();
    c.stdin.take().unwrap().write_all(pats.as_bytes()).unwrap();
    let o = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|w| words.contains(*w))
        .map(str::to_string)
        .collect()
}

#[test]
fn words_at_matches_git_grep_on_whole_words_in_text_files() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src/deep")).unwrap();
    std::fs::write(
        p.join("src/lib.rs"),
        "pub fn retry_budget(n: u32) -> u32 { n }\n",
    )
    .unwrap();
    std::fs::write(
        p.join("src/deep/app.ts"),
        "export const payGrant = 1; // sub_total\n",
    )
    .unwrap();
    // a binary file: a NUL early, so its words do not count
    std::fs::write(p.join("blob.bin"), b"\0hidden_word\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    let base = git(p, &["rev-parse", "HEAD"]).trim().to_string();
    // a later commit's words are not the base's
    std::fs::write(p.join("src/lib.rs"), "pub fn later_only() {}\n").unwrap();
    git(p, &["commit", "-qam", "wip"]);

    let words: BTreeSet<String> = [
        "retry_budget",
        "payGrant",
        "retry",
        "budget",
        "Grant",
        "hidden_word",
        "later_only",
        "total",
        "absent",
    ]
    .iter()
    .map(|w| w.to_string())
    .collect();
    let got = cake_core::tree::words_at(p, &base, &words).unwrap();
    let want: BTreeSet<String> = ["retry_budget", "payGrant"]
        .iter()
        .map(|w| w.to_string())
        .collect();
    assert_eq!(got, want);
    assert_eq!(got, grep(p, &base, &words));
    assert!(
        cake_core::tree::words_at(p, &base, &BTreeSet::new())
            .unwrap()
            .is_empty()
    );
}
