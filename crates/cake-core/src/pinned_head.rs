//! Is a head pinned? A head is pinned when a signature or a review already stands on it, so
//! nothing but the lander may move the branch it is on.
//!
//! Two kinds of record pin a head, and each is read from files, never from the network:
//! - an intent, pending or approved: a file of `<intents>/pending` or `<intents>/approved`
//!   whose text names the head;
//! - a Codex verdict, read from each `<verdicts>` directory in two shapes ([`verdict_of`]):
//!   a run's `*.out.last` file whose last `VERDICT:` line says PASS or REFUSED, and a
//!   `codex-verdict-*` file, whatever it says. Either pins the head its name or text names.
//!
//! A record names a head when it holds a word of seven or more hex digits that the head starts
//! with ([`names`]). A short id is enough on purpose: intents and briefs write heads short, and
//! reading one head too many as pinned costs a wait, where reading one too few moves a signed
//! head.
//!
//! This fails closed. A directory that is not there, or a file that cannot be read, is an
//! error: the caller cannot tell, and must not push. Nothing here writes.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Where the records are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    /// The directory holding `pending/` and `approved/`.
    pub intents: PathBuf,
    /// Every directory holding Codex verdicts: runs' `*.out.last` files, `codex-verdict-*`
    /// files, or both.
    pub verdicts: Vec<PathBuf>,
}

impl Sources {
    /// The fleet's own places under the state directory (`$XDG_STATE_HOME`, else
    /// `$HOME/.local/state`): intents in `chitin`; verdicts in `runs/logs/codex` (the runs'
    /// logs), in `land-queue/verdicts` (the verdict files), and in every folder that
    /// `land-queue/verdicts/LEGACY-FOLDERS.txt` lists, one path a line, `#` lines aside. That
    /// file may be absent; one that is there and cannot be read is an error.
    pub fn under(state: &Path) -> Result<Sources> {
        let stable = state.join("land-queue").join("verdicts");
        let legacy = stable.join("LEGACY-FOLDERS.txt");
        let listed = match std::fs::read_to_string(&legacy) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", legacy.display())),
        };
        let mut verdicts = vec![state.join("runs").join("logs").join("codex"), stable];
        for line in listed.lines().map(str::trim) {
            if !line.is_empty() && !line.starts_with('#') {
                verdicts.push(PathBuf::from(line));
            }
        }
        Ok(Sources {
            intents: state.join("chitin"),
            verdicts,
        })
    }
}

/// What kind of record pins the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    PendingIntent,
    ApprovedIntent,
    CodexPass,
    CodexRefused,
    /// A `codex-verdict-*` file that says neither PASS nor REFUSED in its first line. A review
    /// still stands on the head, so it pins.
    CodexVerdict,
}

impl Kind {
    pub fn text(self) -> &'static str {
        match self {
            Kind::PendingIntent => "a pending intent",
            Kind::ApprovedIntent => "an approved intent",
            Kind::CodexPass => "a Codex PASS",
            Kind::CodexRefused => "a Codex REFUSED",
            Kind::CodexVerdict => "a Codex verdict",
        }
    }
}

/// One record that pins the head: its kind and the file it was read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pin {
    pub kind: Kind,
    pub file: PathBuf,
}

/// Whether `text` names `head`: it holds a word of seven or more hex digits that `head` starts
/// with. A word ends at anything that is not a letter or a digit, so `deadbeef` inside a longer
/// word is not a commit id.
pub fn names(text: &str, head: &str) -> bool {
    let short_id = |w: &str| {
        (7..=head.len()).contains(&w.len())
            && w.bytes().all(|b| b.is_ascii_hexdigit())
            && head.starts_with(&w.to_ascii_lowercase())
    };
    let mut words = text.split(|c: char| !c.is_ascii_alphanumeric());
    words.any(short_id)
}

/// The verdict a Codex run ended on: its last `VERDICT:` line, when that says PASS or REFUSED
/// (written `REFUSE` too). Any other verdict, and no verdict, pins nothing.
pub fn verdict(text: &str) -> Option<Kind> {
    let line = text.lines().rev().find(|l| l.contains("VERDICT:"))?;
    let said = line.split("VERDICT:").nth(1)?;
    let word = said.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if word.starts_with("PASS") {
        Some(Kind::CodexPass)
    } else if word.starts_with("REFUSE") {
        Some(Kind::CodexRefused)
    } else {
        None
    }
}

/// What kind of verdict the file `name` with this `text` is, or `None` when it is no verdict.
/// A run's `*.out.last` is read by [`verdict`]. A `codex-verdict-*` file is always a verdict:
/// PASS or REFUSED by its first line with words (or `REFUSE` in its name), else a plain one.
pub fn verdict_of(name: &str, text: &str) -> Option<Kind> {
    if name.ends_with(".out.last") {
        return verdict(text);
    }
    if !name.starts_with("codex-verdict-") {
        return None;
    }
    // a REFUSE or a HOLD, in the name or the first line, is never read as a PASS
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    Some(if first.contains("REFUSE") || name.contains("REFUSE") {
        Kind::CodexRefused
    } else if first.contains("HOLD") || name.contains("HOLD") {
        Kind::CodexVerdict
    } else if first.contains("PASS") {
        Kind::CodexPass
    } else {
        Kind::CodexVerdict
    })
}

/// The text of an intent that may name a head: every string in the record but its signature
/// and its nonce, which are random letters. A file that is not JSON is read whole.
fn intent_text(raw: &str) -> String {
    fn strings(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => {
                out.push_str(s);
                out.push('\n');
            }
            serde_json::Value::Array(a) => {
                for x in a {
                    strings(x, out);
                }
            }
            serde_json::Value::Object(o) => {
                for (k, x) in o {
                    if k != "sig" && k != "nonce" {
                        strings(x, out);
                    }
                }
            }
            _ => {}
        }
    }
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) => {
            let mut out = String::new();
            strings(&v, &mut out);
            out
        }
        Err(_) => raw.to_string(),
    }
}

/// The files of `dir`, sorted by name. Directories inside it are left out.
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let e = e.with_context(|| format!("read {}", dir.display()))?;
        if e.file_type()?.is_file() {
            out.push(e.path());
        }
    }
    out.sort();
    Ok(out)
}

fn read(file: &Path) -> Result<String> {
    let bytes = std::fs::read(file).with_context(|| format!("read {}", file.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Every record that pins `head`, a full commit id. Empty means the head is not pinned.
pub fn pins(head: &str, src: &Sources) -> Result<Vec<Pin>> {
    if head.len() != 40 || !head.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        bail!("a pinned-head read needs a full commit id (40 lowercase hex), not `{head}`");
    }
    let mut out = Vec::new();
    let intents = [
        ("pending", Kind::PendingIntent),
        ("approved", Kind::ApprovedIntent),
    ];
    for (sub, kind) in intents {
        for file in files(&src.intents.join(sub))? {
            if names(&intent_text(&read(&file)?), head) {
                out.push(Pin { kind, file });
            }
        }
    }
    if src.verdicts.is_empty() {
        bail!("no directory of Codex verdicts is named: a pinned-head read cannot tell");
    }
    for dir in &src.verdicts {
        for file in files(dir)? {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !name.ends_with(".out.last") && !name.starts_with("codex-verdict-") {
                continue;
            }
            let text = read(&file)?;
            let Some(kind) = verdict_of(&name, &text) else {
                continue;
            };
            if names(&name, head) || names(&text, head) {
                out.push(Pin { kind, file });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "7f2ae780c0ffee00112233445566778899aabbcc";

    fn world() -> (tempfile::TempDir, Sources) {
        let d = tempfile::tempdir().unwrap();
        // a legacy folder, listed the way the land queue lists it
        let stable = d.path().join("land-queue").join("verdicts");
        let old = d.path().join("old-verdicts");
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(
            stable.join("LEGACY-FOLDERS.txt"),
            format!("# read-only\n{}\n", old.display()),
        )
        .unwrap();
        let src = Sources::under(d.path()).unwrap();
        assert_eq!(src.verdicts.len(), 3);
        assert_eq!(src.verdicts[2], old);
        std::fs::create_dir_all(src.intents.join("pending").join("declined")).unwrap();
        std::fs::create_dir_all(src.intents.join("approved")).unwrap();
        for dir in &src.verdicts {
            std::fs::create_dir_all(dir).unwrap();
        }
        (d, src)
    }

    #[test]
    fn a_head_is_named_by_its_full_id_or_a_short_one_and_by_nothing_else() {
        assert!(names(&format!("land --prs 12@{HEAD}"), HEAD));
        assert!(names("home-2570-7f2ae780-run", HEAD));
        assert!(names("at 7F2AE78.", HEAD));
        assert!(!names("at 7f2ae7.", HEAD), "six digits is too short");
        assert!(!names("x7f2ae780", HEAD), "inside a longer word");
        assert!(!names("7f2ae781", HEAD));
        assert!(!names(&format!("{HEAD}00"), HEAD), "longer than a commit id");
    }

    #[test]
    fn only_the_last_verdict_line_counts_and_only_pass_or_refused() {
        assert_eq!(verdict("x\nVERDICT: PASS\n"), Some(Kind::CodexPass));
        assert_eq!(verdict("**VERDICT: REFUSE**"), Some(Kind::CodexRefused));
        assert_eq!(verdict("`VERDICT: REFUSED`"), Some(Kind::CodexRefused));
        assert_eq!(verdict("VERDICT: PASS\nVERDICT: rework"), None);
        assert_eq!(verdict("no verdict here"), None);
    }

    #[test]
    fn nothing_naming_the_head_means_not_pinned() {
        let (_d, src) = world();
        std::fs::write(
            src.intents.join("approved").join("a.json"),
            r#"{"frame":{"text":"land 1@1111111"}}"#,
        )
        .unwrap();
        assert_eq!(pins(HEAD, &src).unwrap(), vec![]);
    }

    #[test]
    fn intents_and_verdicts_that_name_the_head_pin_it() {
        let (_d, src) = world();
        let pending = src.intents.join("pending").join("p.json.claimed");
        let approved = src.intents.join("approved").join("a.json");
        let logs = src.verdicts[0].clone();
        let pass = logs.join("run-home-9-7f2ae780.out.last");
        // a verdict file in the legacy folder, named by <repo><pr>-<head7> alone
        let refused = src.verdicts[2].join("codex-verdict-home9-7f2ae78-REFUSE.md");
        std::fs::write(&refused, "home#9: one finding, and the rest would PASS.\n").unwrap();
        std::fs::write(&pending, format!(r#"{{"text":"Land x {}"}}"#, &HEAD[..7])).unwrap();
        std::fs::write(
            &approved,
            format!(r#"{{"frame":{{"text":"land --prs 9@{HEAD}"}},"sig":"s"}}"#),
        )
        .unwrap();
        std::fs::write(&pass, "reviewed\nVERDICT: PASS\n").unwrap();
        // a verdict that is neither, a log that is not a verdict file, and a signature that
        // happens to spell the head pin nothing
        let rework = logs.join("r-7f2ae780.out.last");
        std::fs::write(rework, "VERDICT: rework\n").unwrap();
        std::fs::write(logs.join("r-7f2ae780.out"), "VERDICT: PASS\n").unwrap();
        std::fs::write(
            src.intents.join("approved").join("b.json"),
            format!(r#"{{"frame":{{"text":"other"}},"sig":"{HEAD}"}}"#),
        )
        .unwrap();
        let kinds: Vec<(Kind, PathBuf)> = pins(HEAD, &src)
            .unwrap()
            .into_iter()
            .map(|p| (p.kind, p.file))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (Kind::PendingIntent, pending),
                (Kind::ApprovedIntent, approved),
                (Kind::CodexPass, pass),
                (Kind::CodexRefused, refused),
            ]
        );
    }

    #[test]
    fn a_verdict_file_is_a_verdict_whatever_it_says() {
        let name = "codex-verdict-cake439-4f119bb.md";
        assert_eq!(verdict_of(name, "**PASS** - read-only"), Some(Kind::CodexPass));
        assert_eq!(verdict_of(name, "\n**REFUSE** - x"), Some(Kind::CodexRefused));
        assert_eq!(verdict_of(name, "Changes requested"), Some(Kind::CodexVerdict));
        let refused = "codex-verdict-cake439-8cb8ca1-REFUSE.md";
        assert_eq!(verdict_of(refused, "would PASS"), Some(Kind::CodexRefused));
        assert_eq!(verdict_of(name, "**HOLD** - not a PASS"), Some(Kind::CodexVerdict));
        assert_eq!(verdict_of("brief-cake-439.md", "**PASS**"), None);
        assert_eq!(verdict_of("run.out.last", "VERDICT: PASS"), Some(Kind::CodexPass));
    }

    #[test]
    fn a_missing_directory_or_a_short_id_is_an_error_not_an_answer() {
        let (d, src) = world();
        assert!(pins(&HEAD[..12], &src).is_err());
        std::fs::remove_dir_all(d.path().join("runs")).unwrap();
        assert!(pins(HEAD, &src).is_err());
    }
}
