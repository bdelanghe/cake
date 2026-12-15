//! The quick-check gate, scoped to a slice. A gate is one check per line, run in each slice's
//! derived tree by `cake bake`. A line is a shell command, run as it is in the whole tree (scope
//! `tree`, the old form), or a JSON object (a line that starts `{"`) that scopes the check to what the slice itself changes
//! from the slice below it (or from the base):
//!
//! - `{"run": "rustfmt --check --edition 2024 {files}", "glob": "*.rs", "scope": "files"}`: the
//!   command gets only the slice's changed files (added or modified, never deleted) that match
//!   `glob`, shell-quoted, in place of `{files}`.
//! - `{"run": "cargo clippy --message-format=json {files}", "scope": "lines", "format":
//!   "cargo-json"}`: the command runs once; of the diagnostics it prints, only those whose span
//!   falls on a line the slice adds fail it. A warning elsewhere in the file does not.
//!
//! A slice with no file in a check's scope skips that check and says so. A check verifies and never
//! writes: one that changes a file of the slice's tree fails, naming the file. Each check has the
//! gate's deadline (`CAKE_GATE_TIMEOUT`, default 120s); one past it fails as too slow for a quick
//! check.
//!
//! A `glob` with no `/` matches a file's name in any directory (`*.rs`); one with a `/` matches
//! the path from the root (`*` within a segment, `**` across them).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::tree::git;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// the whole tree; the command as written
    #[default]
    Tree,
    /// the slice's changed files, in place of `{files}`
    Files,
    /// one run; only diagnostics on lines the slice adds count
    Lines,
}

/// The machine-readable output a `lines` check prints on stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    /// cargo's `--message-format=json`: one JSON object per line, `compiler-message`s
    CargoJson,
    /// eslint's `-f json`: one array of files, each with its `messages`
    EslintJson,
}

/// One check of a gate.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
}

/// A check as a targets file declares it (`[[wip]] checks`): a command, or a scoped check.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Declared {
    Command(String),
    Scoped(Check),
}

impl Declared {
    /// Its line in a gate (`cake bake --gate-cmd`).
    pub fn line(&self) -> String {
        match self {
            Declared::Command(c) => c.clone(),
            Declared::Scoped(c) => serde_json::to_string(c).expect("a check serializes"),
        }
    }
}

/// A gate's lines, joined: what `cake bake --gate-cmd` takes.
pub fn lines(checks: &[Declared]) -> String {
    checks
        .iter()
        .map(Declared::line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The checks of a gate's text, one per non-blank line; refused when a scoped one is malformed.
pub fn parse(g: &str) -> Result<Vec<Check>> {
    let mut out = vec![];
    for line in g.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // a scoped check is a JSON object; a shell group (`{ a; b; }`) is a command
        let c = if line.starts_with("{\"") {
            serde_json::from_str::<Check>(line).with_context(|| format!("gate check {line}"))?
        } else {
            Check {
                run: line.to_string(),
                glob: None,
                scope: Scope::Tree,
                format: None,
            }
        };
        match c.scope {
            Scope::Files if !c.run.contains("{files}") => {
                bail!("gate check {line}: scope \"files\" needs {{files}} in `run`")
            }
            Scope::Lines if c.format.is_none() => {
                bail!(
                    "gate check {line}: scope \"lines\" needs a `format` (cargo-json or eslint-json)"
                )
            }
            _ => {}
        }
        out.push(c);
    }
    Ok(out)
}

/// What a slice changes from the tree below it: its added or modified files, and for each the
/// lines it adds (1-based, inclusive ranges, in the slice's own file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    pub files: Vec<String>,
    pub added: BTreeMap<String, Vec<(usize, usize)>>,
}

impl Changes {
    /// `since..tree` in `repo`, both trees (or commits).
    pub fn between(repo: &Path, since: &str, tree: &str) -> Result<Changes> {
        let names = git(
            repo,
            &[
                "diff",
                "--no-renames",
                "--no-ext-diff",
                "--name-only",
                "-z",
                "--diff-filter=d",
                since,
                tree,
            ],
            &[],
            None,
        )?;
        let files: Vec<String> = names
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let diff = git(
            repo,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-renames",
                "--no-ext-diff",
                "--no-color",
                "-U0",
                "--diff-filter=d",
                since,
                tree,
            ],
            &[],
            None,
        )?;
        let mut added: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        let mut file: Option<String> = None;
        for l in diff.lines() {
            if let Some(p) = l.strip_prefix("+++ ") {
                file = p.strip_prefix("b/").map(str::to_string);
            } else if let Some(h) = l.strip_prefix("@@ ")
                && let Some(f) = &file
            {
                // `@@ -a[,b] +c[,d] @@`: d lines added from c; d = 0 adds none
                let plus = h.split(' ').find(|w| w.starts_with('+')).unwrap_or("+0,0");
                let (c, d) = plus[1..].split_once(',').unwrap_or((&plus[1..], "1"));
                let (c, d): (usize, usize) = (c.parse().unwrap_or(0), d.parse().unwrap_or(0));
                if d > 0 {
                    added.entry(f.clone()).or_default().push((c, c + d - 1));
                }
            }
        }
        Ok(Changes { files, added })
    }

    fn in_scope(&self, glob: Option<&str>) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| glob.is_none_or(|g| matches(g, f)))
            .cloned()
            .collect()
    }

    fn adds(&self, file: &str, from: usize, to: usize) -> bool {
        self.added
            .get(file)
            .is_some_and(|rs| rs.iter().any(|&(a, b)| from <= b && a <= to.max(from)))
    }
}

fn matches(glob: &str, path: &str) -> bool {
    if glob.contains('/') {
        crate::resolve::glob(glob, path)
    } else {
        crate::resolve::glob(glob, path.rsplit('/').next().unwrap_or(path))
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// One diagnostic of a `lines` check: where, and what it says.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub file: String,
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// The diagnostics in a `lines` check's stdout; paths are made relative to `root`.
pub fn diagnostics(format: Format, stdout: &str, root: &Path) -> Vec<Diagnostic> {
    let rel = |p: &str| -> String {
        let p = Path::new(p);
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string()
    };
    let mut out = vec![];
    match format {
        Format::CargoJson => {
            for l in stdout.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else {
                    continue;
                };
                if v["reason"] != "compiler-message" {
                    continue;
                }
                let m = &v["message"];
                if !matches!(m["level"].as_str(), Some("warning" | "error")) {
                    continue;
                }
                for s in m["spans"].as_array().into_iter().flatten() {
                    if s["is_primary"] != true {
                        continue;
                    }
                    out.push(Diagnostic {
                        file: rel(s["file_name"].as_str().unwrap_or("")),
                        from: s["line_start"].as_u64().unwrap_or(0) as usize,
                        to: s["line_end"].as_u64().unwrap_or(0) as usize,
                        text: m["message"].as_str().unwrap_or("").to_string(),
                    });
                }
            }
        }
        Format::EslintJson => {
            let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_default();
            for f in v.as_array().into_iter().flatten() {
                let file = rel(f["filePath"].as_str().unwrap_or(""));
                for m in f["messages"].as_array().into_iter().flatten() {
                    if m["severity"].as_u64().unwrap_or(0) == 0 {
                        continue;
                    }
                    let from = m["line"].as_u64().unwrap_or(0) as usize;
                    out.push(Diagnostic {
                        file: file.clone(),
                        from,
                        to: m["endLine"].as_u64().map(|x| x as usize).unwrap_or(from),
                        text: m["message"].as_str().unwrap_or("").to_string(),
                    });
                }
            }
        }
    }
    out
}

/// The command a check runs in a slice, or `None` when nothing of the slice is in its scope.
/// `changes` is `None` where the slice's own changes are not known: only a `tree` check runs there.
pub fn command(c: &Check, changes: Option<&Changes>) -> Result<Option<String>> {
    if c.scope == Scope::Tree {
        return Ok(Some(c.run.clone()));
    }
    let Some(ch) = changes else {
        bail!(
            "gate check `{}`: scope {:?} needs the slice's changes, and none are known here",
            c.run,
            c.scope
        );
    };
    let files = ch.in_scope(c.glob.as_deref());
    if files.is_empty() {
        return Ok(None);
    }
    let list = files.iter().map(|f| quote(f)).collect::<Vec<_>>().join(" ");
    Ok(Some(c.run.replace("{files}", &list)))
}

/// A `lines` check's verdict on what it printed: the diagnostics on lines the slice adds, or the
/// whole output when it failed and printed no diagnostic at all (the tool itself broke).
pub fn lines_verdict(
    c: &Check,
    ch: &Changes,
    ok: bool,
    stdout: &str,
    root: &Path,
) -> std::result::Result<(), String> {
    let all = diagnostics(c.format.expect("parse requires a format"), stdout, root);
    if all.is_empty() {
        return if ok {
            Ok(())
        } else {
            Err("it failed and printed no diagnostic".into())
        };
    }
    let inside: Vec<String> = all
        .iter()
        .filter(|d| ch.adds(&d.file, d.from, d.to))
        .map(|d| format!("{}:{}: {}", d.file, d.from, d.text))
        .collect();
    if inside.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} diagnostic(s) on lines the slice adds ({} elsewhere not counted):\n{}",
            inside.len(),
            all.len() - inside.len(),
            inside.join("\n")
        ))
    }
}

/// A fingerprint of the files `tracked` under `root` (their bytes, or that one is gone): a check
/// that changes it wrote to the slice's tree.
pub fn fingerprint(root: &Path, tracked: &[String]) -> Vec<(String, Option<u64>)> {
    use std::hash::{Hash, Hasher};
    tracked
        .iter()
        .map(|f| {
            let p = root.join(f);
            let h = std::fs::symlink_metadata(&p).ok().map(|m| {
                let mut s = std::collections::hash_map::DefaultHasher::new();
                if m.file_type().is_symlink() {
                    std::fs::read_link(&p).ok().hash(&mut s);
                } else {
                    std::fs::read(&p).ok().hash(&mut s);
                }
                s.finish()
            });
            (f.clone(), h)
        })
        .collect()
}

/// The files whose fingerprint moved between `before` and `after`.
pub fn written(before: &[(String, Option<u64>)], after: &[(String, Option<u64>)]) -> Vec<String> {
    before
        .iter()
        .zip(after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_a_command_or_a_scoped_check_and_a_malformed_one_is_refused() {
        let cs = parse("cargo fmt --all --check\n\n{\"run\":\"rustfmt --check {files}\",\"glob\":\"*.rs\",\"scope\":\"files\"}\n").unwrap();
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].scope, Scope::Tree);
        assert_eq!(cs[1].glob.as_deref(), Some("*.rs"));
        assert!(parse("{\"run\":\"rustfmt --check\",\"scope\":\"files\"}").is_err());
        assert!(parse("{\"run\":\"clippy\",\"scope\":\"lines\"}").is_err());
        assert!(parse("{\"run\":\"x\",\"scop\":\"files\"}").is_err());
    }

    #[test]
    fn a_declared_check_round_trips_through_its_gate_line() {
        let d: Vec<Declared> = toml::from_str::<toml::Value>(
            "checks = ['cargo fmt --all --check', { run = 'rustfmt --check {files}', glob = '*.rs', scope = 'files' }]",
        )
        .unwrap()["checks"]
            .clone()
            .try_into()
            .unwrap();
        let back = parse(&lines(&d)).unwrap();
        assert_eq!(back[0].run, "cargo fmt --all --check");
        assert_eq!(back[1].scope, Scope::Files);
    }

    #[test]
    fn a_files_check_gets_only_the_files_its_glob_matches_quoted() {
        let ch = Changes {
            files: vec!["src/a b.rs".into(), "docs/x.md".into(), "c.rs".into()],
            added: BTreeMap::new(),
        };
        let c = &parse("{\"run\":\"rustfmt {files}\",\"glob\":\"*.rs\",\"scope\":\"files\"}")
            .unwrap()[0];
        assert_eq!(
            command(c, Some(&ch)).unwrap().unwrap(),
            "rustfmt 'src/a b.rs' 'c.rs'"
        );
        let docs = Changes {
            files: vec!["docs/x.md".into()],
            ..Default::default()
        };
        assert_eq!(
            command(c, Some(&docs)).unwrap(),
            None,
            "nothing in scope: skipped"
        );
        assert!(command(c, None).is_err());
    }

    #[test]
    fn a_lines_check_counts_only_diagnostics_on_lines_the_slice_adds() {
        let mut added = BTreeMap::new();
        added.insert("src/a.rs".to_string(), vec![(10, 12)]);
        let ch = Changes {
            files: vec!["src/a.rs".into()],
            added,
        };
        let c = &parse("{\"run\":\"x\",\"scope\":\"lines\",\"format\":\"cargo-json\"}").unwrap()[0];
        let msg = |line: usize| {
            format!(
                "{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"warning\",\"message\":\"unused\",\"spans\":[{{\"file_name\":\"src/a.rs\",\"line_start\":{line},\"line_end\":{line},\"is_primary\":true}}]}}}}\n"
            )
        };
        let root = Path::new("/w");
        assert!(
            lines_verdict(c, &ch, false, &msg(3), root).is_ok(),
            "outside the slice's lines"
        );
        let e = lines_verdict(c, &ch, false, &(msg(3) + &msg(11)), root).unwrap_err();
        assert!(
            e.contains("src/a.rs:11: unused") && e.contains("1 elsewhere"),
            "{e}"
        );
        assert!(
            lines_verdict(c, &ch, false, "boom", root).is_err(),
            "a broken tool fails"
        );
        assert!(lines_verdict(c, &ch, true, "", root).is_ok());
    }

    #[test]
    fn eslint_paths_are_read_relative_to_the_tree() {
        let out = r#"[{"filePath":"/w/src/x.ts","messages":[{"severity":2,"line":4,"endLine":5,"message":"no"},{"severity":0,"line":1,"message":"off"}]}]"#;
        let d = diagnostics(Format::EslintJson, out, Path::new("/w"));
        assert_eq!(
            d,
            vec![Diagnostic {
                file: "src/x.ts".into(),
                from: 4,
                to: 5,
                text: "no".into()
            }]
        );
    }
}
