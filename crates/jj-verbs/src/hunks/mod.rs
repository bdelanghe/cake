//! The hunk query: which hunks of a diff, chosen by a small language. Ported from jj-hunk
//! (laulauland/jj-hunk, MIT, see NOTICE); jj-lib only, no jj CLI and no diff-editor shim.

pub mod diff;
pub mod query;

use anyhow::{Result, anyhow};
use jj_lib::fileset::{self, FilesetAliasesMap, FilesetDiagnostics, FilesetParseContext};
use jj_lib::matchers::Matcher;
use jj_lib::ui_path::RepoPathUiConverter;

/// A fileset matcher with no repo and no aliases (paths are relative to the repo root).
pub fn plain_matcher(text: &str) -> Result<Box<dyn Matcher>> {
    let aliases = FilesetAliasesMap::new();
    let ctx = FilesetParseContext {
        aliases_map: &aliases,
        path_converter: &RepoPathUiConverter::Fs {
            cwd: "/".into(),
            base: "/".into(),
        },
    };
    let mut diag = FilesetDiagnostics::new();
    let expr =
        fileset::parse(&mut diag, text, &ctx).map_err(|e| anyhow!("fileset {text:?}: {e}"))?;
    Ok(expr.to_matcher())
}

/// Filesets with no repo: [`plain_matcher`].
pub struct PlainFilesets;

impl query::Filesets for PlainFilesets {
    fn matcher(&self, text: &str) -> Result<Box<dyn Matcher>> {
        plain_matcher(text)
    }
}

pub mod spec;

/// One hunk as listed (`--json`): the hunk, where it is and both of its ids.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HunkInfo {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_path: Option<String>,
    /// jj-hunk's id (change + place) is `hunk.id`; this one survives rebases (path + changed lines).
    pub lines_id: String,
    #[serde(flatten)]
    pub hunk: diff::Hunk,
}
