//! Units: the hunks of `git diff -U0 base wip`, each with a stable id, and their changed lines
//! ([`lines`]), the atoms a plan owns.

use sha2::{Digest, Sha256};

/// One hunk (or one whole binary/mode-only file change) of the diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub path: String,
    /// 12 hex of sha256 over the hunk's changed lines; `-2`, `-3` ... when a file repeats one.
    pub id: String,
    /// The file's diff header (`diff --git` .. `+++`), needed to re-apply the unit alone.
    pub header: String,
    /// The hunk text (`@@ ... @@` and its lines); empty for a whole-file unit.
    pub body: String,
    /// True for a unit that cannot be split (binary, rename, mode change).
    pub whole_file: bool,
}

/// One changed line of a hunk: the atom a plan owns. A removed line is named by its line number in
/// the base (`path:-N`), an added line by its line number in the wip (`path:+N`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// added in the wip (`+`), or removed from the base (`-`)
    pub added: bool,
    /// its 1-based line number: in the wip when added, in the base when removed
    pub n: usize,
    /// the line without its `+`/`-` and without its newline (a CRLF line keeps its `\r`)
    pub text: String,
    /// whether it ends in a newline (`\ No newline at end of file` follows it when not)
    pub eol: bool,
    /// its run of changes in the hunk: lines with no context line between them share one, so a
    /// removed line and the added line that replaces it do
    pub block: usize,
}

/// `@@ -a[,k] +b[,m] @@...` -> (a, k, b, m).
pub fn hunk_range(line: &str) -> Option<(usize, usize, usize, usize)> {
    let s = line.strip_prefix("@@ -")?;
    let (ranges, _) = s.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(usize, usize)> {
        match r.split_once(',') {
            Some((a, n)) => Some((a.parse().ok()?, n.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (a, k) = range(old)?;
    let (b, m) = range(new)?;
    Some((a, k, b, m))
}

/// Whether a file's diff header is a submodule's (mode 160000): its "lines" are commit ids that
/// `git apply` turns into a gitlink, not file content.
pub fn gitlink(header: &str) -> bool {
    header.lines().any(|l| {
        [
            "new file mode ",
            "deleted file mode ",
            "old mode ",
            "new mode ",
        ]
        .iter()
        .any(|p| l.strip_prefix(p) == Some("160000"))
            || (l.starts_with("index ") && l.ends_with(" 160000"))
    })
}

/// The changed lines of `u`, in the hunk's order (its removed lines, then its added lines). Empty
/// for a unit that is one atom: a whole-file unit (binary, rename-only, mode-only, an empty file
/// created or deleted) or a submodule change.
pub fn lines(u: &Unit) -> Vec<Line> {
    if u.whole_file || gitlink(&u.header) {
        return vec![];
    }
    let mut it = u.body.split('\n');
    let Some((a, _, b, _)) = it.next().and_then(hunk_range) else {
        return vec![];
    };
    let (mut old, mut new) = (a, b);
    let mut out: Vec<Line> = vec![];
    // the change a `\ No newline at end of file` would follow
    let mut last: Option<usize> = None;
    // the run of changes, counted up at the first change after a context line
    let (mut block, mut gap) = (0, false);
    for l in it {
        let (added, n) = match l.as_bytes().first() {
            Some(b'-') => (false, &mut old),
            Some(b'+') => (true, &mut new),
            Some(b' ') => {
                old += 1;
                new += 1;
                last = None;
                gap = !out.is_empty();
                continue;
            }
            Some(b'\\') => {
                if let Some(j) = last {
                    out[j].eol = false;
                }
                continue;
            }
            _ => continue,
        };
        if gap {
            block += 1;
            gap = false;
        }
        out.push(Line {
            added,
            n: *n,
            text: l[1..].to_string(),
            eol: true,
            block,
        });
        *n += 1;
        last = Some(out.len() - 1);
    }
    out
}

pub fn hunk_id(changed_lines: &[&str]) -> String {
    let mut h = Sha256::new();
    for l in changed_lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    hex[..12].to_string()
}

/// The path in a `diff --git a/P b/P` line (after `diff --git `). Git C-quotes a name with a
/// special byte (`"a/caf\303\251"`), and an unquoted name may hold ` b/` itself (`a b/c.txt`),
/// so the line is not split at the last ` b/`: without a rename both names are the same path,
/// and the line is cut where its two halves agree.
fn header_path(rest: &str) -> String {
    if rest.starts_with('"') {
        let Some((_, r)) = unquote(rest) else {
            return String::new();
        };
        let b = r.strip_prefix(' ').unwrap_or(r);
        let b = unquote(b).map(|(b, _)| b).unwrap_or_else(|| b.to_string());
        return b.strip_prefix("b/").map(String::from).unwrap_or(b);
    }
    // a/P b/P: P is (len - 5) / 2 bytes
    if rest.len() >= 5 && (rest.len() - 5).is_multiple_of(2) {
        let n = (rest.len() - 5) / 2;
        if let (Some("a/"), Some(a), Some(" b/"), Some(b)) = (
            rest.get(..2),
            rest.get(2..2 + n),
            rest.get(2 + n..5 + n),
            rest.get(5 + n..),
        ) && a == b
        {
            return a.to_string();
        }
    }
    // a rename (the names differ): a guess here; `rename to` in the header then has the new name
    rest.rsplit_once(" b/")
        .map(|(_, p)| p.to_string())
        .unwrap_or_default()
}

/// A C-quoted name at the start of `s` (`"..."`, with `\\`, `\"`, `\t`, `\n`, ... and octal
/// bytes), decoded, and the rest of `s`; `None` when `s` does not start with a quote.
fn unquote(s: &str) -> Option<(String, &str)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'"') {
        return None;
    }
    let mut out: Vec<u8> = vec![];
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &s[i + 1..])),
            b'\\' if i + 1 < b.len() => {
                let c = b[i + 1];
                i += 2;
                match c {
                    b'0'..=b'7' => {
                        let mut v = u32::from(c - b'0');
                        for _ in 0..2 {
                            if let Some(d @ b'0'..=b'7') = b.get(i) {
                                v = v * 8 + u32::from(d - b'0');
                                i += 1;
                            }
                        }
                        out.push(v as u8);
                    }
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'v' => out.push(11),
                    b'f' => out.push(12),
                    b'r' => out.push(b'\r'),
                    other => out.push(other),
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    None
}

/// A name in a header line (`rename from P`, `rename to P`): C-quoted or as is.
pub(crate) fn name(p: &str) -> String {
    unquote(p).map(|(p, _)| p).unwrap_or_else(|| p.to_string())
}

/// Parse `git diff -U0` output into units, in file order.
pub fn parse(diff: &str) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    let mut header = String::new();
    let mut path = String::new();
    let mut in_header = false;
    let mut cur: Option<(String, Vec<String>)> = None; // (@@ line, body lines)
    let mut file_units: Vec<Unit> = Vec::new();

    let flush_hunk = |cur: &mut Option<(String, Vec<String>)>,
                      file_units: &mut Vec<Unit>,
                      header: &str,
                      path: &str| {
        if let Some((at, lines)) = cur.take() {
            let changed: Vec<&str> = lines
                .iter()
                .filter(|l| l.starts_with('+') || l.starts_with('-'))
                .map(String::as_str)
                .collect();
            let mut id = hunk_id(&changed);
            let n = file_units.iter().filter(|u| u.id.starts_with(&id)).count();
            if n > 0 {
                id = format!("{id}-{}", n + 1);
            }
            let mut body = at;
            for l in &lines {
                body.push('\n');
                body.push_str(l);
            }
            file_units.push(Unit {
                path: path.to_string(),
                id,
                header: header.to_string(),
                body,
                whole_file: false,
            });
        }
    };
    let flush_file =
        |units: &mut Vec<Unit>, file_units: &mut Vec<Unit>, header: &str, path: &str| {
            if file_units.is_empty() && !path.is_empty() {
                // no hunks: binary, rename or mode change
                let mut h = Sha256::new();
                h.update(header.as_bytes());
                let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
                units.push(Unit {
                    path: path.to_string(),
                    id: hex[..12].to_string(),
                    header: header.to_string(),
                    body: String::new(),
                    whole_file: true,
                });
            } else {
                units.append(file_units);
            }
        };

    // Split on \n only: a trailing \r belongs to the line (CRLF files).
    let diff = diff.strip_suffix('\n').unwrap_or(diff);
    for line in diff.split('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut cur, &mut file_units, &header, &path);
            flush_file(&mut units, &mut file_units, &header, &path);
            header = format!("{line}\n");
            path = header_path(rest);
            in_header = true;
            file_units = Vec::new();
        } else if line.starts_with("@@") {
            flush_hunk(&mut cur, &mut file_units, &header, &path);
            in_header = false;
            cur = Some((line.to_string(), Vec::new()));
        } else if in_header {
            // a rename's new name is the path (its `diff --git` line has two different names)
            if let Some(p) = line.strip_prefix("rename to ") {
                path = name(p);
            }
            header.push_str(line);
            header.push('\n');
        } else if let Some((_, lines)) = cur.as_mut() {
            lines.push(line.to_string());
        }
    }
    flush_hunk(&mut cur, &mut file_units, &header, &path);
    flush_file(&mut units, &mut file_units, &header, &path);
    units
}
