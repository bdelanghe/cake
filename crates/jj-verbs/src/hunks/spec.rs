//! jj-hunk's selection spec, read as is: JSON or YAML,
//! `{"files": {path: {"hunks": [index|id], "ids": [id]} | {"action": "keep"|"reset"}}, "default": ..}`.
//!
//! Ported from jj-hunk's `spec.rs` (laulauland/jj-hunk, MIT; see the crate's NOTICE). Addition: an
//! id in `ids`/`hunks` matches a hunk by its `id` OR its rebase-stable `lines` id, so `cake.lock` can
//! pin by `lines`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use super::diff::normalize_hunk_id;
use super::query::{FileChange, Picked};

#[derive(Debug, Deserialize, Serialize, Default, PartialEq)]
pub struct Spec {
    #[serde(default)]
    pub files: BTreeMap<String, FileSpec>,
    #[serde(default)]
    pub default: Action,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum FileSpec {
    Selection(HunkSpec),
    Action { action: Action },
}

#[derive(Debug, Deserialize, Serialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HunkSpec {
    #[serde(default, deserialize_with = "selectors")]
    pub hunks: Vec<Selector>,
    #[serde(default, deserialize_with = "ids")]
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Selector {
    Index(usize),
    Id(String),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SelectorInput {
    Index(usize),
    Text(String),
}

fn selectors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Selector>, D::Error> {
    Vec::<SelectorInput>::deserialize(d)?
        .into_iter()
        .map(|s| match s {
            SelectorInput::Index(i) => Ok(Selector::Index(i)),
            SelectorInput::Text(t) => {
                let t = t.trim();
                if t.is_empty() {
                    return Err(de::Error::custom("Invalid hunk selector: empty value"));
                }
                if let Ok(i) = t.parse::<usize>() {
                    return Ok(Selector::Index(i));
                }
                normalize_hunk_id(t)
                    .map(Selector::Id)
                    .ok_or_else(|| de::Error::custom(format!("Invalid hunk selector: {t}")))
            }
        })
        .collect()
}

fn ids<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Vec::<String>::deserialize(d)?
        .into_iter()
        .map(|s| {
            normalize_hunk_id(&s)
                .ok_or_else(|| de::Error::custom(format!("Invalid hunk id selector: {s}")))
        })
        .collect()
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Keep,
    #[default]
    Reset,
}

impl Spec {
    /// JSON first, then YAML (as jj-hunk does).
    pub fn parse(input: &str) -> Result<Spec> {
        match serde_json::from_str(input) {
            Ok(s) => Ok(s),
            Err(json_err) => serde_yaml::from_str::<Spec>(input).map_err(|yaml_err| {
                anyhow!("Failed to parse spec as JSON ({json_err}) or YAML ({yaml_err})")
            }),
        }
    }

    /// What this spec picks in `f`: a file named `keep` picks everything, `reset` nothing, a hunk
    /// list the hunks whose index, `id` or `lines` id it names; files it does not name follow `default`.
    pub fn pick(&self, f: &FileChange) -> Picked {
        let all = || Picked {
            file: true,
            hunks: (0..f.hunks.len()).collect(),
        };
        let name = [f.after_path.as_deref(), f.before_path.as_deref()]
            .into_iter()
            .flatten()
            .find(|p| self.files.contains_key(*p));
        let action = |a: Action| {
            if a == Action::Keep {
                all()
            } else {
                Picked::default()
            }
        };
        match name.map(|n| &self.files[n]) {
            None => action(self.default),
            Some(FileSpec::Action { action: a }) => action(*a),
            Some(FileSpec::Selection(h)) => {
                let mut hunks = BTreeSet::new();
                for hunk in &f.hunks {
                    let lines = hunk.lines_id(f.path());
                    let named = h.ids.iter().any(|i| *i == hunk.id || *i == lines)
                        || h.hunks.iter().any(|s| match s {
                            Selector::Index(i) => *i == hunk.index,
                            Selector::Id(i) => *i == hunk.id || *i == lines,
                        });
                    if named {
                        hunks.insert(hunk.index);
                    }
                }
                Picked { file: false, hunks }
            }
        }
    }

    /// A spec that picks exactly `picked` (per path) by `lines` ids: the shape `cake.lock` writes.
    pub fn from_picked(picks: &[(&FileChange, &Picked)]) -> Result<Spec> {
        let mut files = BTreeMap::new();
        for (f, p) in picks {
            if p.is_empty() {
                continue;
            }
            if p.file && p.hunks.is_empty() {
                files.insert(
                    f.path().to_string(),
                    FileSpec::Action {
                        action: Action::Keep,
                    },
                );
                continue;
            }
            let mut ids = Vec::new();
            for i in &p.hunks {
                let Some(h) = f.hunks.get(*i) else {
                    bail!("{}: no hunk {i}", f.path())
                };
                ids.push(h.lines_id(f.path()));
            }
            files.insert(
                f.path().to_string(),
                FileSpec::Selection(HunkSpec { hunks: vec![], ids }),
            );
        }
        Ok(Spec {
            files,
            default: Action::Reset,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hunks::diff::hunks_of;

    fn file(path: &str, before: &str, after: &str) -> FileChange {
        FileChange {
            before_path: Some(path.into()),
            after_path: Some(path.into()),
            mode_changed: false,
            binary_changed: false,
            hunks: hunks_of(before, after),
        }
    }

    const B: &str = "a\nb\nc\nd\ne\nf\ng\nh\n";
    const A: &str = "a\nB\nc\nd\ne\nf\nNEW\ng\n";

    #[test]
    fn jj_hunks_json_and_yaml_spec_shapes_read_as_is() {
        let h = "ab".repeat(32);
        let json = format!(
            r#"{{"files": {{"src/foo.rs": {{"hunks": [0, "hunk-{h}", "2"], "ids": ["sha256:{h}"]}},
                 "src/fix.rs": {{"action": "keep"}}, "src/skip.rs": {{"action": "reset"}}}}, "default": "keep"}}"#
        );
        let s = Spec::parse(&json).unwrap();
        assert_eq!(s.default, Action::Keep);
        assert_eq!(s.files.len(), 3);
        let yaml = "files:\n  src/foo.rs:\n    hunks: [0, 1]\n  src/fix.rs:\n    action: keep\ndefault: reset\n";
        let y = Spec::parse(yaml).unwrap();
        assert_eq!(y.default, Action::Reset);
        match &y.files["src/foo.rs"] {
            FileSpec::Selection(h) => assert_eq!(h.hunks, [Selector::Index(0), Selector::Index(1)]),
            other => panic!("{other:?}"),
        }
        assert!(Spec::parse("files: [").is_err());
        // (serde's untagged enum hides the inner message, as in jj-hunk; it is still an error)
        assert!(Spec::parse(r#"{"files":{"x":{"hunks":["zz"]}}}"#).is_err());
        assert!(
            Spec::parse(r#"{"files":{"x":{"nope":1}}}"#).is_err(),
            "unknown fields are refused"
        );
    }

    #[test]
    fn pick_follows_keep_reset_default_indices_ids_and_lines_ids() {
        let f = file("src/foo.rs", B, A);
        let other = file("src/other.rs", B, A);
        assert_eq!(f.hunks.len(), 3);
        let s = Spec::parse(r#"{"files":{"src/foo.rs":{"hunks":[1]}},"default":"reset"}"#).unwrap();
        assert_eq!(s.pick(&f).hunks.iter().copied().collect::<Vec<_>>(), [1]);
        assert!(s.pick(&other).is_empty(), "default reset");
        let keep = Spec::parse(r#"{"files":{},"default":"keep"}"#).unwrap();
        assert_eq!(keep.pick(&other).hunks.len(), 3);
        let by_id = Spec::parse(&format!(
            r#"{{"files":{{"src/foo.rs":{{"ids":["{}"]}}}}}}"#,
            f.hunks[2].id
        ))
        .unwrap();
        assert_eq!(
            by_id.pick(&f).hunks.iter().copied().collect::<Vec<_>>(),
            [2]
        );
        let by_lines = Spec::parse(&format!(
            r#"{{"files":{{"src/foo.rs":{{"ids":["{}"]}}}}}}"#,
            f.hunks[0].lines_id("src/foo.rs")
        ))
        .unwrap();
        assert_eq!(
            by_lines.pick(&f).hunks.iter().copied().collect::<Vec<_>>(),
            [0]
        );
    }

    #[test]
    fn a_spec_written_from_a_pick_round_trips_by_lines_ids() {
        let f = file("src/foo.rs", B, A);
        let picked = Picked {
            file: false,
            hunks: [0usize, 2].into_iter().collect(),
        };
        let spec = Spec::from_picked(&[(&f, &picked)]).unwrap();
        let text = serde_json::to_string(&spec).unwrap();
        let back = Spec::parse(&text).unwrap();
        assert_eq!(back.pick(&f), picked);
        // and it still picks the same edits after the lines moved
        let moved = file("src/foo.rs", &format!("top\n{B}"), &format!("top\n{A}"));
        assert_eq!(
            back.pick(&moved).hunks.len(),
            2,
            "lines ids survive the move"
        );
    }
}
