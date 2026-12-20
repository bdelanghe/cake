//! Is a head pinned? A head is pinned when a signature or a review already stands on it, so
//! nothing but the lander may move the branch it is on.
//!
//! Two kinds of record pin a head, and each is read from files, never from the network:
//! - an intent, pending or approved: a file of `<intents>/pending`, of
//!   `<intents>/pending/unconfirmed` when that is there, or of `<intents>/approved`, whose
//!   text names the head (`pending/declined` is not read: a declined intent stands on nothing);
//! - a Codex verdict, read from each `<verdicts>` directory in two shapes ([`verdict_of`]):
//!   a run's `*.out.last` file and a `codex-verdict-*` file. Either pins the head its name or
//!   text names, whatever it says: PASS, REFUSED, HOLD, or a word this read does not know.
//!   What it says only names the kind of pin, and a PASS is read only from the whole word
//!   `PASS` with no REFUSE or HOLD beside it.
//!
//! A record names a head when it holds a word of seven or more hex digits that the head starts
//! with ([`names`]). A short id is enough on purpose: intents and briefs write heads short, and
//! reading one head too many as pinned costs a wait, where reading one too few moves a signed
//! head.
//!
//! This fails closed. A directory that is not there, a file that cannot be read, a link that
//! leads nowhere, text that is not UTF-8, and a path that is not absolute are each an error:
//! the caller cannot tell, and must not push. Nothing is skipped or replaced in silence.
//! Nothing here writes.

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
    /// `land-queue/verdicts/LEGACY-FOLDERS.txt` lists, one absolute path a line, `#` lines
    /// aside. That file may be absent. One that is there and cannot be read (a link that leads
    /// nowhere too), a listed path that is not absolute, and a `state` that is not, are errors.
    pub fn under(state: &Path) -> Result<Sources> {
        if !state.is_absolute() {
            bail!(
                "the state directory `{}` is not an absolute path: a pinned-head read cannot tell where it is",
                state.display()
            );
        }
        let stable = state.join("land-queue").join("verdicts");
        let legacy = stable.join("LEGACY-FOLDERS.txt");
        // nothing by that name means no legacy folders. Anything by that name is read, so a
        // link that leads nowhere is an error, not an empty list
        let listed = match std::fs::symlink_metadata(&legacy) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            _ => read(&legacy)?,
        };
        let mut verdicts = vec![state.join("runs").join("logs").join("codex"), stable];
        for line in listed.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let dir = PathBuf::from(line);
            if !dir.is_absolute() {
                bail!(
                    "{} lists `{line}`, which is not an absolute path: a pinned-head read cannot tell where it is",
                    legacy.display()
                );
            }
            verdicts.push(dir);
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
    /// A verdict that is neither a PASS nor a REFUSED by [`said`]: a HOLD, a word this read does
    /// not know, or no verdict at all. A review still stands on the head, so it pins, and it is
    /// never a PASS.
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

/// What a Codex run's text says, by its `VERDICT:` lines alone ([`said`]): PASS only when there
/// is such a line and every one says the whole word `PASS`.
pub fn verdict(text: &str) -> Kind {
    said(&[], None, text)
}

/// The words of `text`, in capitals: a word ends at anything that is not a letter or a digit.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect()
}

/// What a verdict says, read to fail closed. `beside` is the words that may refuse or hold
/// beside the `VERDICT:` lines (a verdict file's name and its first line with words); `lead` is
/// the one word that may pass beside them (the first word of a verdict file's first line);
/// `text` is the whole record, read in any case of letters. In order:
///
/// 1. REFUSED, when any word of `beside`, or the word after any `VERDICT:`, starts with `REFUSE`.
/// 2. A plain verdict, when any word of `beside` starts with `HOLD`, or any `VERDICT:` is
///    followed by anything but the whole word `PASS` (`HOLD`, `rework`, `PASSIVE`, nothing).
/// 3. PASS, only when the whole word `PASS` is said: after every `VERDICT:` there is, or as
///    `lead` when there is no `VERDICT:` line.
/// 4. A plain verdict otherwise: a record that says no verdict this read knows.
///
/// A PASS is the one answer that must be earned; every other reading is at least a plain verdict.
fn said(beside: &[String], lead: Option<&str>, text: &str) -> Kind {
    let upper = text.to_ascii_uppercase();
    let first = beside;
    let after: Vec<String> = upper
        .lines()
        .flat_map(|l| l.split("VERDICT:").skip(1))
        .map(|rest| words(rest).into_iter().next().unwrap_or_default())
        .collect();
    let starts = |w: &String, p: &str| w.starts_with(p);
    if first.iter().chain(&after).any(|w| starts(w, "REFUSE")) {
        return Kind::CodexRefused;
    }
    if first.iter().any(|w| starts(w, "HOLD")) || after.iter().any(|w| w != "PASS") {
        return Kind::CodexVerdict;
    }
    if !after.is_empty() || lead == Some("PASS") {
        return Kind::CodexPass;
    }
    Kind::CodexVerdict
}

/// What kind of verdict the file `name` with this `text` is, or `None` when the file is no
/// verdict by its name: neither a run's `*.out.last` nor a `codex-verdict-*` file, in any case
/// of letters. Every such file is a verdict, and [`said`] reads which: its name speaks for both
/// kinds of file, to refuse or to hold and never to pass, and its first line with words speaks
/// for a `codex-verdict-*` file: any word of it refuses or holds, and only its first word passes.
pub fn verdict_of(name: &str, text: &str) -> Option<Kind> {
    let lower = name.to_ascii_lowercase();
    let run = lower.ends_with(".out.last");
    if !run && !lower.starts_with("codex-verdict-") {
        return None;
    }
    let mut beside = words(name);
    if run {
        return Some(said(&beside, None, text));
    }
    let line = words(text.lines().find(|l| !words(l).is_empty()).unwrap_or(""));
    let lead = line.first().cloned();
    beside.extend(line);
    Some(said(&beside, lead.as_deref(), text))
}

/// The text of an intent that may name a head: every key and every string in the record, the
/// signature and the nonce included (a head named anywhere in a record pins). A file that is
/// not JSON is read whole.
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
                    out.push_str(k);
                    out.push('\n');
                    strings(x, out);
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

/// The files of `dir`, sorted by name. A link is followed: one to a file is a file, and one
/// that leads nowhere, or whose target cannot be read, is an error. Directories inside `dir`
/// are left out; anything else that is not a file (a socket, a pipe) is an error.
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = e.with_context(|| format!("read {}", dir.display()))?.path();
        // metadata follows links, so a dangling or unreadable one fails here
        let kind = std::fs::metadata(&path)
            .with_context(|| format!("read {}", path.display()))?
            .file_type();
        if kind.is_file() {
            out.push(path);
        } else if !kind.is_dir() {
            bail!("{} is neither a file nor a directory: a pinned-head read cannot tell", path.display());
        }
    }
    out.sort();
    Ok(out)
}

/// The file's text. Bytes that are not UTF-8 are an error: nothing is replaced or skipped.
fn read(file: &Path) -> Result<String> {
    let bytes = std::fs::read(file).with_context(|| format!("read {}", file.display()))?;
    String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("{} is not UTF-8: a pinned-head read cannot tell", file.display()))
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
    // an intent sent and not yet confirmed is still pending. The directory is there only when
    // one is, so nothing by that name is not an error; anything by that name is read, and a
    // name that cannot be looked at is an error
    let unconfirmed = src.intents.join("pending").join("unconfirmed");
    let there = match std::fs::symlink_metadata(&unconfirmed) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        other => other.map(|_| true).with_context(|| format!("read {}", unconfirmed.display()))?,
    };
    if there {
        for file in files(&unconfirmed)? {
            if names(&intent_text(&read(&file)?), head) {
                out.push(Pin { kind: Kind::PendingIntent, file });
            }
        }
    }
    if src.verdicts.is_empty() {
        bail!("no directory of Codex verdicts is named: a pinned-head read cannot tell");
    }
    for dir in &src.verdicts {
        for file in files(dir)? {
            // a name that is not UTF-8 is an error: nothing is replaced or skipped
            let Some(name) = file.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
                bail!("{} has a name that is not UTF-8: a pinned-head read cannot tell", file.display());
            };
            // a file that is no verdict by its name is not opened ([`verdict_of`] decides, on
            // the name alone); every verdict is read whole
            if verdict_of(&name, "").is_none() {
                continue;
            }
            let text = read(&file)?;
            let kind = verdict_of(&name, &text).unwrap_or(Kind::CodexVerdict);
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
        assert!(names(&format!("land 9@{HEAD}."), HEAD));
        assert!(names("at 7F2AE78, ok", HEAD));
        // six digits, a longer word, another commit, and more than a full id
        assert!(!names("7f2ae7", HEAD));
        assert!(!names("x7f2ae780", HEAD));
        assert!(!names("7f2ae781", HEAD));
        assert!(!names(&format!("{HEAD}0"), HEAD));
    }

    #[test]
    fn a_pass_is_only_the_whole_word_after_every_verdict_line() {
        assert_eq!(verdict("x\nVERDICT: PASS\n"), Kind::CodexPass);
        assert_eq!(verdict("**VERDICT: REFUSE**"), Kind::CodexRefused);
        assert_eq!(verdict("`VERDICT: REFUSED`"), Kind::CodexRefused);
        // the words are read in any case of letters
        assert_eq!(verdict("verdict: pass"), Kind::CodexPass);
        assert_eq!(verdict("Verdict: refused"), Kind::CodexRefused);
        // a refusal anywhere wins over a later PASS
        assert_eq!(verdict("VERDICT: REFUSE\nVERDICT: PASS"), Kind::CodexRefused);
        // a HOLD, a word this read does not know, a longer word, and no verdict: never a PASS,
        // and never nothing
        for text in [
            "VERDICT: PASS\nVERDICT: rework",
            "VERDICT: HOLD",
            "VERDICT: PASSIVE",
            "VERDICT: PASSED",
            "VERDICT:",
            "no verdict here",
        ] {
            assert_eq!(verdict(text), Kind::CodexVerdict, "{text}");
        }
    }

    #[test]
    fn a_verdict_file_is_a_verdict_whatever_it_says_and_a_refuse_or_hold_is_never_a_pass() {
        let name = "codex-verdict-cake439-4f119bb.md";
        let refused = "codex-verdict-cake439-8cb8ca1-REFUSE.md";
        for (name, text, kind) in [
            (name, "**PASS** - read-only", Some(Kind::CodexPass)),
            (name, "\n**REFUSE** - x", Some(Kind::CodexRefused)),
            (name, "Changes requested", Some(Kind::CodexVerdict)),
            (name, "**HOLD** - not a PASS", Some(Kind::CodexVerdict)),
            (name, "PASSIVE voice only", Some(Kind::CodexVerdict)),
            // only the first word of the first line passes, and a name never does
            (name, "it would PASS", Some(Kind::CodexVerdict)),
            ("codex-verdict-cake1-abc1234-PASS.md", "Changes requested", Some(Kind::CodexVerdict)),
            (name, "it would be REFUSED", Some(Kind::CodexRefused)),
            (name, "**PASS**\n\nVERDICT: HOLD", Some(Kind::CodexVerdict)),
            (name, "**PASS**\nlater\nVERDICT: REFUSE", Some(Kind::CodexRefused)),
            (name, "", Some(Kind::CodexVerdict)),
            (refused, "would PASS", Some(Kind::CodexRefused)),
            ("codex-verdict-cake439-8cb8ca1-HOLD.md", "**PASS**", Some(Kind::CodexVerdict)),
            ("CODEX-VERDICT-cake1-abc1234.md", "VERDICT: PASS", Some(Kind::CodexPass)),
            // a run's log: the same checks, its name included
            ("run.out.last", "VERDICT: PASS", Some(Kind::CodexPass)),
            ("run-REFUSE.out.last", "VERDICT: PASS", Some(Kind::CodexRefused)),
            ("run-hold.out.last", "VERDICT: PASS", Some(Kind::CodexVerdict)),
            ("run.out.last", "no verdict line", Some(Kind::CodexVerdict)),
            // not a verdict by its name
            ("brief-cake-439.md", "**PASS**", None),
            ("run.out", "VERDICT: PASS", None),
        ] {
            assert_eq!(verdict_of(name, text), kind, "{name}: {text}");
        }
    }

    #[test]
    fn nothing_naming_the_head_means_not_pinned() {
        let (_d, src) = world();
        let other = "0000000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        std::fs::write(
            src.intents.join("approved").join("a.json"),
            format!(r#"{{"frame":{{"text":"land --prs 9@{other}"}}}}"#),
        )
        .unwrap();
        std::fs::write(src.verdicts[0].join("x.out.last"), format!("{other}\nVERDICT: PASS\n")).unwrap();
        assert_eq!(pins(HEAD, &src).unwrap(), vec![]);
    }

    #[test]
    fn intents_and_verdicts_that_name_the_head_pin_it() {
        let (_d, src) = world();
        let pending = src.intents.join("pending").join("p.json.claimed");
        let unconfirmed = src.intents.join("pending").join("unconfirmed").join("u.json");
        let approved = src.intents.join("approved").join("a.json");
        // a record that names the head only in its signature still pins: nothing is left out
        let signed = src.intents.join("approved").join("b.json");
        let logs = src.verdicts[0].clone();
        let pass = logs.join("run-home-9-7f2ae780.out.last");
        // a run that ended on a word this read does not know still pins, as a plain verdict
        let rework = logs.join("r-7f2ae780.out.last");
        // a verdict file in the legacy folder, named by <repo><pr>-<head7> alone
        let refused = src.verdicts[2].join("codex-verdict-home9-7f2ae78-REFUSE.md");
        std::fs::create_dir_all(unconfirmed.parent().unwrap()).unwrap();
        std::fs::write(&pending, format!(r#"{{"text":"Land x {}"}}"#, &HEAD[..7])).unwrap();
        std::fs::write(&unconfirmed, format!(r#"{{"text":"Land y {HEAD}"}}"#)).unwrap();
        std::fs::write(
            &approved,
            format!(r#"{{"frame":{{"text":"land --prs 9@{HEAD}"}},"sig":"s"}}"#),
        )
        .unwrap();
        std::fs::write(&signed, format!(r#"{{"frame":{{"text":"other"}},"sig":"{HEAD}"}}"#)).unwrap();
        std::fs::write(&pass, "reviewed\nVERDICT: PASS\n").unwrap();
        std::fs::write(&rework, "VERDICT: rework\n").unwrap();
        std::fs::write(&refused, "home#9: one finding, and the rest would PASS.\n").unwrap();
        // a declined intent, and a log that is not a verdict file, pin nothing
        std::fs::write(
            src.intents.join("pending").join("declined").join("d.json"),
            format!(r#"{{"text":"Land z {HEAD}"}}"#),
        )
        .unwrap();
        std::fs::write(logs.join("r-7f2ae780.out"), "VERDICT: PASS\n").unwrap();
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
                (Kind::ApprovedIntent, signed),
                (Kind::PendingIntent, unconfirmed),
                (Kind::CodexVerdict, rework),
                (Kind::CodexPass, pass),
                (Kind::CodexRefused, refused),
            ]
        );
    }

    #[test]
    fn a_missing_directory_or_a_short_id_is_an_error_not_an_answer() {
        let (d, src) = world();
        assert!(pins(&HEAD[..12], &src).is_err());
        std::fs::remove_dir_all(d.path().join("runs")).unwrap();
        assert!(pins(HEAD, &src).is_err());
    }

    #[test]
    fn text_that_is_not_utf8_is_an_error_not_a_guess() {
        let (_d, src) = world();
        std::fs::write(src.verdicts[0].join("x.out.last"), [0xff, 0xfe, b'P']).unwrap();
        let e = pins(HEAD, &src).unwrap_err();
        assert!(format!("{e:#}").contains("not UTF-8"), "{e:#}");
        let (_d, src) = world();
        std::fs::write(src.intents.join("approved").join("a.json"), [0xff, 0xfe]).unwrap();
        assert!(pins(HEAD, &src).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_and_one_that_leads_nowhere_is_an_error() {
        use std::os::unix::fs::symlink;
        // a link to a record is that record
        let (d, src) = world();
        let real = d.path().join("elsewhere.md");
        std::fs::write(&real, format!("**PASS** for {HEAD}\n")).unwrap();
        let link = src.verdicts[1].join("codex-verdict-home9-0000000.md");
        symlink(&real, &link).unwrap();
        let got = pins(HEAD, &src).unwrap();
        assert_eq!(got, vec![Pin { kind: Kind::CodexPass, file: link }]);
        // a link that leads nowhere, among the verdicts or the intents
        let (d, src) = world();
        symlink(d.path().join("gone"), src.verdicts[1].join("codex-verdict-x.md")).unwrap();
        assert!(pins(HEAD, &src).is_err());
        let (d, src) = world();
        symlink(d.path().join("gone"), src.intents.join("approved").join("l.json")).unwrap();
        assert!(pins(HEAD, &src).is_err());
    }

    #[test]
    fn the_legacy_list_fails_closed() {
        // a folder that is not an absolute path
        let d = tempfile::tempdir().unwrap();
        let stable = d.path().join("land-queue").join("verdicts");
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(stable.join("LEGACY-FOLDERS.txt"), "old-verdicts\n").unwrap();
        let e = Sources::under(d.path()).unwrap_err();
        assert!(format!("{e:#}").contains("not an absolute path"), "{e:#}");
        // a state directory that is not one either
        assert!(Sources::under(Path::new("state")).is_err());
        // no list at all is no legacy folders
        std::fs::remove_file(stable.join("LEGACY-FOLDERS.txt")).unwrap();
        assert_eq!(Sources::under(d.path()).unwrap().verdicts.len(), 2);
        // a list that is not UTF-8
        std::fs::write(stable.join("LEGACY-FOLDERS.txt"), [0xff, 0xfe]).unwrap();
        assert!(Sources::under(d.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_legacy_list_that_is_a_link_to_nowhere_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let stable = d.path().join("land-queue").join("verdicts");
        std::fs::create_dir_all(&stable).unwrap();
        std::os::unix::fs::symlink(d.path().join("gone"), stable.join("LEGACY-FOLDERS.txt")).unwrap();
        assert!(Sources::under(d.path()).is_err());
    }
}
