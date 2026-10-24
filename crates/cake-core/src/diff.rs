//! Units: the hunks of `git diff -U0 base wip`, each with a stable id.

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

pub fn hunk_id(changed_lines: &[&str]) -> String {
    let mut h = Sha256::new();
    for l in changed_lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    hex[..12].to_string()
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
            path = rest
                .rsplit_once(" b/")
                .map(|(_, p)| p.to_string())
                .unwrap_or_default();
            in_header = true;
            file_units = Vec::new();
        } else if line.starts_with("@@") {
            flush_hunk(&mut cur, &mut file_units, &header, &path);
            in_header = false;
            cur = Some((line.to_string(), Vec::new()));
        } else if in_header {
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
