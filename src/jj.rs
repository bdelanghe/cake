//! ALL jj-lib access lives here. Everything else in cake speaks plain Rust types.
//!
//! Nothing is checked out and the user's repo is not touched: a jj workspace is created in a
//! temp dir whose store points at the existing git repo (`init_external_git`), the git refs are
//! imported, and trees are compared by TreeId. Slices are fileset-selected (jj's own syntax).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use futures::StreamExt;
use jj_lib::backend::CommitId;
use jj_lib::config::{ConfigLayer, ConfigSource, StackedConfig};
use jj_lib::fileset::{self, FilesetAliasesMap, FilesetDiagnostics, FilesetParseContext};
use jj_lib::matchers::{FilesMatcher, Matcher};
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId;
use jj_lib::repo::{ReadonlyRepo, Repo};
use jj_lib::repo_path::RepoPathBuf;
use jj_lib::rewrite::restore_tree;
use jj_lib::settings::UserSettings;
use jj_lib::ui_path::RepoPathUiConverter;
use jj_lib::workspace::Workspace;

pub struct Jj {
    _dir: tempfile::TempDir,
    repo: Arc<ReadonlyRepo>,
    root: PathBuf,
    aliases: FilesetAliasesMap,
}

fn settings() -> Result<UserSettings> {
    let mut config = StackedConfig::with_defaults();
    config.add_layer(ConfigLayer::parse(
        ConfigSource::User,
        "user.name = \"cake\"\nuser.email = \"cake@localhost\"\n",
    )?);
    Ok(UserSettings::from_config_and_home_dir(config, None)?)
}

impl Jj {
    /// Open the git repo at `repo` (a worktree root or a .git dir) as a jj repo, read-only in effect.
    pub fn open(repo: &Path) -> Result<Jj> {
        let git_dir = if repo.join(".git").is_dir() {
            repo.join(".git")
        } else {
            // a linked worktree has a .git file; ask the common dir
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["rev-parse", "--git-common-dir"])
                .output()
                .context("locate the git dir")?;
            let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            if p.is_absolute() { p } else { repo.join(p) }
        };
        let dir = tempfile::tempdir()?;
        let settings = settings()?;
        let (_ws, repo_arc) = pollster::block_on(Workspace::init_external_git(
            &settings,
            dir.path(),
            &git_dir,
        ))
        .map_err(|e| anyhow!("init jj over {}: {e}", git_dir.display()))?;
        Ok(Jj {
            root: dir.path().to_path_buf(),
            _dir: dir,
            repo: repo_arc,
            aliases: FilesetAliasesMap::new(),
        })
    }

    /// `[fileset-aliases]` of a plan: name -> fileset text.
    pub fn alias(&mut self, name: &str, text: &str) -> Result<()> {
        self.aliases
            .insert(name, text, None)
            .map_err(|e| anyhow!("alias {name}: {e}"))
    }

    /// A commit's tree by 40-hex id or by a git ref name (resolved in the git repo).
    pub fn tree_of(&self, rev: &str) -> Result<MergedTree> {
        let hex = self.resolve_git(rev)?;
        let id = CommitId::try_from_hex(&hex).ok_or_else(|| anyhow!("bad commit id {hex}"))?;
        let commit = self.repo.store().get_commit(&id)?;
        Ok(commit.tree())
    }

    fn resolve_git(&self, rev: &str) -> Result<String> {
        if rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(rev.to_string());
        }
        use jj_lib::git_backend::GitBackend;
        let backend = self
            .repo
            .store()
            .backend_impl::<GitBackend>()
            .ok_or_else(|| anyhow!("not a git backend"))?;
        let g = backend.git_repo();
        for name in [
            rev.to_string(),
            format!("refs/heads/{rev}"),
            format!("refs/remotes/{rev}"),
            format!("refs/tags/{rev}"),
        ] {
            if let Ok(mut r) = g.find_reference(name.as_str()) {
                let id = r.peel_to_id().map_err(|e| anyhow!("{rev}: {e}"))?;
                return Ok(id.to_string());
            }
        }
        Err(anyhow!(
            "cannot resolve {rev}: give a 40-hex commit id or a ref name"
        ))
    }

    pub fn tree_id_hex(&self, t: &MergedTree) -> String {
        t.tree_ids()
            .as_resolved()
            .map(|i| i.hex())
            .unwrap_or_else(|| "conflicted".into())
    }

    /// The paths a fileset matches, as a matcher.
    pub fn matcher(&self, text: &str) -> Result<Box<dyn Matcher>> {
        let ctx = FilesetParseContext {
            aliases_map: &self.aliases,
            path_converter: &RepoPathUiConverter::Fs {
                cwd: self.root.clone(),
                base: self.root.clone(),
            },
        };
        let mut diag = FilesetDiagnostics::new();
        let expr =
            fileset::parse(&mut diag, text, &ctx).map_err(|e| anyhow!("fileset {text:?}: {e}"))?;
        Ok(expr.to_matcher())
    }

    /// Paths that differ between two trees.
    pub fn changed(&self, a: &MergedTree, b: &MergedTree) -> Result<Vec<RepoPathBuf>> {
        pollster::block_on(async {
            let all = jj_lib::matchers::EverythingMatcher;
            let mut s = a.diff_stream(b, &all);
            let mut out = Vec::new();
            while let Some(e) = s.next().await {
                e.values?;
                out.push(e.path);
            }
            Ok(out)
        })
    }

    /// `into` with the paths `matcher` selects restored from `from`.
    pub fn restore(
        &self,
        from: &MergedTree,
        into: &MergedTree,
        matcher: &dyn Matcher,
    ) -> Result<MergedTree> {
        Ok(pollster::block_on(restore_tree(
            from,
            into,
            "wip".into(),
            "base".into(),
            matcher,
        ))?)
    }

    pub fn files_matcher(paths: Vec<RepoPathBuf>) -> FilesMatcher {
        FilesMatcher::new(paths)
    }
}

/// What a file-level ice check found (why the cake is not iced).
#[derive(Debug, PartialEq, Eq)]
pub enum FileProblem {
    Crumb(String),
    Contested(String, Vec<String>),
}

/// (owner, tree id after it) per step, or why the cake is not iced.
pub type Iced = std::result::Result<Vec<(String, String)>, Vec<FileProblem>>;

impl Jj {
    /// File-level ice on TreeIds: every changed file is claimed by exactly one owner fileset, and
    /// restoring each owner's files from `wip` onto `base`, in order, ends at wip's tree.
    /// Returns (owner, tree id after it) or the problems. Hunk-level selection is not here yet.
    pub fn ice_files(
        &self,
        base: &str,
        wip: &str,
        owners: &[(String, String)],
    ) -> Result<Iced> {
        let (b, w) = (self.tree_of(base)?, self.tree_of(wip)?);
        let ms: Vec<(String, Box<dyn Matcher>)> = owners
            .iter()
            .map(|(id, fs)| Ok((id.clone(), self.matcher(fs)?)))
            .collect::<Result<_>>()?;
        let mut problems = Vec::new();
        for p in self.changed(&b, &w)? {
            let who: Vec<String> = ms
                .iter()
                .filter(|(_, m)| m.matches(&p))
                .map(|(id, _)| id.clone())
                .collect();
            let name = p.as_internal_file_string().to_string();
            match who.len() {
                0 => problems.push(FileProblem::Crumb(name)),
                1 => {}
                _ => problems.push(FileProblem::Contested(name, who)),
            }
        }
        if !problems.is_empty() {
            return Ok(Err(problems));
        }
        let mut cur = b;
        let mut out = Vec::new();
        for (id, m) in &ms {
            cur = self.restore(&w, &cur, m.as_ref())?;
            out.push((id.clone(), self.tree_id_hex(&cur)));
        }
        if cur.tree_ids() != w.tree_ids() {
            return Err(anyhow!(
                "owners rebuild tree {} but wip's tree is {}",
                self.tree_id_hex(&cur),
                self.tree_id_hex(&w)
            ));
        }
        Ok(Ok(out))
    }
}
