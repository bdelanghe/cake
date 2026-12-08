//! No tracked file names a host of anyone's tailnet: this repository is public.

use std::path::{Path, PathBuf};
use std::process::Command;

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let (p, name) = (e.path(), e.file_name());
        if e.file_type().unwrap().is_dir() {
            if ![".git", "target", "node_modules"].iter().any(|s| name == *s) {
                walk(&p, out);
            }
        } else if e.file_type().unwrap().is_file() {
            out.push(p);
        }
    }
}

/// What git tracks; in a build with no repository (the nix sandbox), every file of the source.
fn files(root: &Path) -> Vec<PathBuf> {
    let o = Command::new("git").arg("-C").arg(root).args(["ls-files", "-z"]).output();
    if let Ok(o) = o
        && o.status.success()
    {
        let names = String::from_utf8(o.stdout).unwrap();
        return names.split('\0').filter(|n| !n.is_empty()).map(|n| root.join(n)).collect();
    }
    let mut out = vec![];
    walk(root, &mut out);
    out
}

/// The lines of `text` with a name under the tailnet domain: a label, then the domain.
fn hits(text: &str) -> Vec<usize> {
    let domain = [".ts", ".net"].concat();
    let named = |l: &str| {
        l.match_indices(&domain).any(|(i, _)| {
            let ends = l[i + domain.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-');
            ends && l[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
        })
    };
    text.to_ascii_lowercase()
        .lines()
        .enumerate()
        .filter(|(_, l)| named(l))
        .map(|(n, _)| n + 1)
        .collect()
}

#[test]
fn no_tracked_file_names_a_tailnet_host() {
    let host = ["https://a.tail0.ts", ".net/x"].concat();
    assert_eq!(hits(&format!("one\nsee {host}\n{}", host.to_uppercase())), [2, 3]);
    assert!(hits(&["*.ts", ".net is a domain, not a host\nx.ts", ".networks"].concat()).is_empty());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let all = files(&root);
    assert!(all.iter().any(|p| p.ends_with("crates/cake/src/ui.rs")), "{} files read", all.len());
    let mut found = vec![];
    for p in all {
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let at = p.strip_prefix(&root).unwrap_or(&p).display().to_string();
        // the line is named, the host is not repeated into a log
        found.extend(hits(&String::from_utf8_lossy(&bytes)).iter().map(|n| format!("{at}:{n}")));
    }
    assert!(found.is_empty(), "a tailnet host is named in {}", found.join(", "));
}
