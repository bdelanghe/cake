//! ALL jj-lib access lives here. Everything else in cake speaks plain Rust types.
//!
//! Nothing is checked out and the user's repo is not touched: a jj workspace is created in a
//! temp dir whose store points at the existing git repo (`init_external_git`), the git refs are
//! imported, and trees are compared by TreeId. Slices are fileset-selected (jj's own syntax).

pub mod hunks;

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
    /// the repo as of the last rewrite (commits made by `split`/`squash_into` are in its index)
    repo: std::sync::Mutex<Arc<ReadonlyRepo>>,
    store: Arc<jj_lib::store::Store>,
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
        // jj is initialised in a temp dir, so a relative git dir (`--repo .`) would point at it
        let git_dir = std::fs::canonicalize(&git_dir)
            .with_context(|| format!("open {}", git_dir.display()))?;
        let dir = tempfile::tempdir()?;
        let settings = settings()?;
        let (_ws, repo_arc) = pollster::block_on(Workspace::init_external_git(
            &settings,
            dir.path(),
            &git_dir,
        ))
        .map_err(|e| anyhow!("init jj over {}: {e}", git_dir.display()))?;
        // import the git refs, so the commits they point at are in jj's index and can be rewritten
        // (this is the temp jj repo's view; the git repo's refs are not touched)
        let repo_arc = pollster::block_on(async {
            let mut tx = repo_arc.start_transaction();
            let options = jj_lib::git::GitImportOptions {
                abandon_unreachable_commits: false,
                record_synthetic_predecessors: false,
                remote_auto_track_bookmarks: Default::default(),
            };
            jj_lib::git::import_refs(tx.repo_mut(), &options)
                .await
                .map_err(|e| anyhow!("import git refs: {e}"))?;
            tx.repo_mut().rebase_descendants().await?;
            Ok::<_, anyhow::Error>(tx.commit("import git refs").await?)
        })?;
        Ok(Jj {
            root: dir.path().to_path_buf(),
            _dir: dir,
            store: repo_arc.store().clone(),
            repo: std::sync::Mutex::new(repo_arc),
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
        let commit = self.store.get_commit(&id)?;
        Ok(commit.tree())
    }

    fn repo(&self) -> Arc<ReadonlyRepo> {
        self.repo.lock().expect("repo lock").clone()
    }

    fn set_repo(&self, repo: Arc<ReadonlyRepo>) {
        *self.repo.lock().expect("repo lock") = repo;
    }

    fn resolve_git(&self, rev: &str) -> Result<String> {
        if rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(rev.to_string());
        }
        use jj_lib::git_backend::GitBackend;
        let backend = self
            .store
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
    pub fn ice_files(&self, base: &str, wip: &str, owners: &[(String, String)]) -> Result<Iced> {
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

// ---------------------------------------------------------------------------------------------
// the hunk query over trees

use futures::AsyncReadExt as _;
use hunks::diff::hunks_of;
use hunks::query::{FileChange, Filesets, Picked, Query};
use jj_lib::backend::TreeValue;
use jj_lib::merge::Diff;

impl Filesets for Jj {
    fn matcher(&self, text: &str) -> Result<Box<dyn Matcher>> {
        Jj::matcher(self, text)
    }
}

/// A file's bytes and executable bit in one side of a diff; `None` when the path is absent there.
type Side = Option<(Vec<u8>, bool)>;

fn is_binary(bytes: &[u8]) -> bool {
    // the heuristic git and jj use: a NUL in the first 8000 bytes; also anything that is not UTF-8
    bytes[..bytes.len().min(8000)].contains(&0) || std::str::from_utf8(bytes).is_err()
}

impl Jj {
    async fn read_side(
        &self,
        tree: &MergedTree,
        path: &jj_lib::repo_path::RepoPath,
        v: &jj_lib::backend::MergedTreeValue,
    ) -> Result<Side> {
        let Some(one) = v.as_resolved() else {
            return Err(anyhow!(
                "{}: conflicted; resolve it before slicing",
                path.as_internal_file_string()
            ));
        };
        match one {
            None => Ok(None),
            Some(TreeValue::File { id, executable, .. }) => {
                let mut r = tree.store().read_file(path, id).await?;
                let mut buf = Vec::new();
                r.read_to_end(&mut buf).await?;
                Ok(Some((buf, *executable)))
            }
            // symlinks and submodules carry no text to select hunks from
            Some(_) => Ok(Some((Vec::new(), false))),
        }
    }

    /// Everything that differs between two commits, as [`FileChange`]s with their hunks. A path
    /// that disappears and one that appears with byte-identical content are one rename (exact
    /// content only; jj-lib's copy tracking is not used).
    pub fn file_changes(&self, base: &str, wip: &str) -> Result<Vec<FileChange>> {
        let (a, b) = (self.tree_of(base)?, self.tree_of(wip)?);
        pollster::block_on(self.changes_between(&a, &b))
    }

    async fn changes_between(&self, a: &MergedTree, b: &MergedTree) -> Result<Vec<FileChange>> {
        {
            let all = jj_lib::matchers::EverythingMatcher;
            let mut stream = a.diff_stream(b, &all);
            let mut sides: Vec<(String, Side, Side)> = Vec::new();
            while let Some(e) = stream.next().await {
                let Diff { before, after } = e.values?;
                let before = self.read_side(a, &e.path, &before).await?;
                let after = self.read_side(b, &e.path, &after).await?;
                sides.push((e.path.as_internal_file_string().to_string(), before, after));
            }
            // fold exact-content (delete, add) pairs into renames
            let mut out: Vec<FileChange> = Vec::new();
            let mut gone: Vec<(String, Vec<u8>, bool)> = Vec::new();
            let mut added: Vec<(String, Vec<u8>, bool)> = Vec::new();
            for (path, before, after) in sides {
                match (before, after) {
                    (Some((x, ex)), None) => gone.push((path, x, ex)),
                    (None, Some((y, ey))) => added.push((path, y, ey)),
                    (Some((x, ex)), Some((y, ey))) => {
                        out.push(change(Some(path.clone()), Some(path), &x, &y, ex != ey))
                    }
                    (None, None) => {}
                }
            }
            for (path, y, ey) in added {
                if let Some(i) = gone.iter().position(|(_, x, _)| *x == y && !y.is_empty()) {
                    let (old, x, ex) = gone.remove(i);
                    out.push(change(Some(old), Some(path), &x, &y, ex != ey));
                } else {
                    out.push(change(None, Some(path), &[], &y, false));
                }
            }
            for (path, x, _) in gone {
                out.push(change(Some(path), None, &x, &[], false));
            }
            out.sort_by(|p, q| p.path().cmp(q.path()));
            Ok(out)
        }
    }

    /// What `query` picks in every changed file (files with nothing picked are listed with an
    /// empty [`Picked`]).
    pub fn select(
        &self,
        base: &str,
        wip: &str,
        query: &Query,
    ) -> Result<Vec<(FileChange, Picked)>> {
        self.file_changes(base, wip)?
            .into_iter()
            .map(|f| {
                let p = query.eval(&f, self)?;
                Ok((f, p))
            })
            .collect()
    }
}

fn change(
    before_path: Option<String>,
    after_path: Option<String>,
    before: &[u8],
    after: &[u8],
    mode_changed: bool,
) -> FileChange {
    let binary = is_binary(before) || is_binary(after);
    FileChange {
        before_path,
        after_path,
        mode_changed,
        binary_changed: binary && before != after,
        hunks: if binary {
            Vec::new()
        } else {
            hunks_of(
                std::str::from_utf8(before).unwrap_or_default(),
                std::str::from_utf8(after).unwrap_or_default(),
            )
        },
    }
}

// ---------------------------------------------------------------------------------------------
// building trees from picks

use hunks::HunkInfo;
use hunks::diff::Diffed;
use jj_lib::backend::CopyId;
use jj_lib::merge::Merge;
use jj_lib::merged_tree_builder::MergedTreeBuilder;

impl Jj {
    async fn bytes_at(&self, tree: &MergedTree, path: &str) -> Result<Side> {
        let p = RepoPathBuf::from_relative_path(path)?;
        let v = tree.path_value(&p).await?;
        self.read_side(tree, &p, &v).await
    }

    /// The text of a file in a tree: `None` when the path is absent or the file is not text.
    pub fn file_text(&self, tree: &MergedTree, path: &str) -> Result<Option<String>> {
        let side = pollster::block_on(self.bytes_at(tree, path))?;
        Ok(side.and_then(|(b, _)| {
            if is_binary(&b) {
                None
            } else {
                String::from_utf8(b).ok()
            }
        }))
    }

    pub fn file_exists(&self, tree: &MergedTree, path: &str) -> Result<bool> {
        Ok(pollster::block_on(self.bytes_at(tree, path))?.is_some())
    }

    pub fn file_executable(&self, tree: &MergedTree, path: &str) -> Result<bool> {
        Ok(pollster::block_on(self.bytes_at(tree, path))?.is_some_and(|(_, x)| x))
    }

    /// `base`'s tree with the `picks` of the `base..wip` diff applied and nothing else: picked
    /// hunks edit the text, picked file-level changes (rename, mode, binary) move the file. Pass
    /// the CUMULATIVE picks to build the tree after several steps; the last step's tree is wip's
    /// when every hunk and file-level change has been picked once.
    pub fn tree_with(
        &self,
        base: &str,
        wip: &str,
        picks: &[(FileChange, Picked)],
    ) -> Result<MergedTree> {
        let (a, b) = (self.tree_of(base)?, self.tree_of(wip)?);
        pollster::block_on(self.tree_with_trees(&a, &b, picks))
    }

    async fn tree_with_trees(
        &self,
        a: &MergedTree,
        b: &MergedTree,
        picks: &[(FileChange, Picked)],
    ) -> Result<MergedTree> {
        {
            let store = a.store().clone();
            let mut builder = MergedTreeBuilder::new(a.clone());
            for (f, p) in picks {
                if p.is_empty() {
                    continue;
                }
                let before = match &f.before_path {
                    Some(bp) => self.bytes_at(a, bp).await?,
                    None => None,
                };
                let after = match &f.after_path {
                    Some(ap) => self.bytes_at(b, ap).await?,
                    None => None,
                };
                let renamed = p.file
                    && matches!((&f.before_path, &f.after_path), (Some(x), Some(y)) if x != y);
                // where the file lives in the result
                let target = if renamed || f.before_path.is_none() {
                    f.after_path.clone()
                } else {
                    f.before_path.clone()
                };
                let Some(target) = target else { continue };
                // content
                let before_bytes = before.as_ref().map(|(x, _)| x.as_slice()).unwrap_or(&[]);
                let after_bytes = after.as_ref().map(|(x, _)| x.as_slice()).unwrap_or(&[]);
                let content: Vec<u8> = if f.binary_changed {
                    if p.file {
                        after_bytes.to_vec()
                    } else {
                        before_bytes.to_vec()
                    }
                } else if p.hunks.is_empty() {
                    before_bytes.to_vec()
                } else {
                    let (bt, at) = (
                        std::str::from_utf8(before_bytes).unwrap_or_default(),
                        std::str::from_utf8(after_bytes).unwrap_or_default(),
                    );
                    Diffed::new(bt, at)
                        .apply(|h| p.hunks.contains(&h.index))
                        .into_bytes()
                };
                let exec = if p.file && f.mode_changed {
                    after.as_ref().is_some_and(|(_, x)| *x)
                } else {
                    before
                        .as_ref()
                        .map(|(_, x)| *x)
                        .or(after.as_ref().map(|(_, x)| *x))
                        .unwrap_or(false)
                };
                let created =
                    before.is_some() || !p.hunks.is_empty() || (p.file && f.binary_changed);
                let deleted = f.after_path.is_none() && content.is_empty() && !p.hunks.is_empty();
                let tpath = RepoPathBuf::from_relative_path(&target)?;
                if renamed && let Some(old) = &f.before_path {
                    builder.set_or_remove(RepoPathBuf::from_relative_path(old)?, Merge::absent());
                }
                if deleted || !created {
                    builder.set_or_remove(tpath, Merge::absent());
                } else {
                    let mut cur = futures::io::Cursor::new(content);
                    let id = store.write_file(&tpath, &mut cur).await?;
                    builder.set_or_remove(
                        tpath,
                        Merge::normal(TreeValue::File {
                            id,
                            executable: exec,
                            copy_id: CopyId::placeholder(),
                        }),
                    );
                }
            }
            Ok(builder.write_tree().await?)
        }
    }

    /// The hunks `query` picks, as serializable records (`--json`), in path order.
    pub fn list(&self, base: &str, wip: &str, query: &Query) -> Result<Vec<HunkInfo>> {
        let mut out = Vec::new();
        for (f, p) in self.select(base, wip, query)? {
            for h in f.hunks.iter().filter(|h| p.hunks.contains(&h.index)) {
                out.push(HunkInfo {
                    path: f.path().to_string(),
                    before_path: f
                        .before_path
                        .clone()
                        .filter(|b| Some(b) != f.after_path.as_ref()),
                    lines_id: h.lines_id(f.path()),
                    hunk: h.clone(),
                });
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// rewriting commits by hunk

/// What [`Jj::split`] made: commit ids (40 hex). No ref was moved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SplitReport {
    /// the picked hunks, on the original's parents
    pub first: String,
    /// the rest: the original's tree, now on top of `first`
    pub second: String,
}

/// What [`Jj::squash_into`] made.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SquashReport {
    /// the parent with the picked hunks added
    pub into: String,
    /// the child, same tree as before, on the rewritten parent
    pub from: String,
}

impl Jj {
    fn commit_of(&self, rev: &str) -> Result<jj_lib::commit::Commit> {
        let hex = self.resolve_git(rev)?;
        let id = CommitId::try_from_hex(&hex).ok_or_else(|| anyhow!("bad commit id {hex}"))?;
        Ok(self.store.get_commit(&id)?)
    }

    /// The parents of a commit, as 40-hex ids.
    pub fn parents_of(&self, rev: &str) -> Result<Vec<String>> {
        Ok(self
            .commit_of(rev)?
            .parent_ids()
            .iter()
            .map(|i| i.hex())
            .collect())
    }

    /// Commit `files` over `parent` and point the branch `branch` (git `refs/heads/<branch>`) at it:
    /// each path is set to the given bytes and executable bit, or removed (`None`). Author,
    /// committer, time and change id are fixed (the change id from the tree), so the same inputs
    /// make the same commit id. The commit is unsigned. Besides the branch, jj-lib writes its own
    /// refs/jj/keep/<id> for the commit; `cake apply` removes the ones it made.
    pub fn commit_files(
        &self,
        parent: &str,
        files: &[(String, Option<(Vec<u8>, bool)>)],
        description: &str,
        when_secs: i64,
        branch: &str,
    ) -> Result<String> {
        use jj_lib::backend::{ChangeId, MillisSinceEpoch, Signature, Timestamp};
        use jj_lib::op_store::RefTarget;
        use jj_lib::ref_name::RefName;
        let parent_c = self.commit_of(parent)?;
        pollster::block_on(async {
            let mut builder = MergedTreeBuilder::new(parent_c.tree());
            for (path, f) in files {
                let tpath = RepoPathBuf::from_relative_path(path)?;
                match f {
                    None => builder.set_or_remove(tpath, Merge::absent()),
                    Some((bytes, exec)) => {
                        let mut cur = futures::io::Cursor::new(bytes.clone());
                        let id = self.store.write_file(&tpath, &mut cur).await?;
                        builder.set_or_remove(
                            tpath,
                            Merge::normal(TreeValue::File {
                                id,
                                executable: *exec,
                                copy_id: CopyId::placeholder(),
                            }),
                        );
                    }
                }
            }
            let tree = builder.write_tree().await?;
            let tree_hex = self.tree_id_hex(&tree);
            let cid = (0..16)
                .map(|i| u8::from_str_radix(&tree_hex[2 * i..2 * i + 2], 16))
                .collect::<Result<Vec<u8>, _>>()
                .map_err(|e| anyhow!("tree id {tree_hex}: {e}"))?;
            let sig = Signature {
                name: "cake".into(),
                email: "cut@cake.invalid".into(),
                timestamp: Timestamp {
                    timestamp: MillisSinceEpoch(when_secs * 1000),
                    tz_offset: 0,
                },
            };
            let mut tx = self.repo().start_transaction();
            let written = tx
                .repo_mut()
                .new_commit(vec![parent_c.id().clone()], tree.clone())
                .set_description(description)
                .set_change_id(ChangeId::new(cid))
                .set_author(sig.clone())
                .set_committer(sig)
                .write()
                .await;
            // the same inputs make the same commit: one already in the repo (a second apply, or a
            // clone that fetched cut/<q>) is reused when it is that commit, same parent and tree
            let id = match written {
                Ok(c) => c.id().clone(),
                Err(e) => {
                    let msg = e.to_string();
                    let hex = msg
                        .strip_prefix("Newly-created commit ")
                        .and_then(|m| m.strip_suffix(" already exists"))
                        .ok_or_else(|| anyhow!("{msg}"))?;
                    let id = CommitId::try_from_hex(hex).ok_or_else(|| anyhow!("{msg}"))?;
                    let c = self.store.get_commit(&id)?;
                    if c.parent_ids() != [parent_c.id().clone()]
                        || c.tree().tree_ids() != tree.tree_ids()
                        || c.description() != description
                    {
                        return Err(anyhow!("{msg}, and it is not this slice's commit"));
                    }
                    tx = self.repo().start_transaction();
                    id
                }
            };
            let commit = self.store.get_commit(&id)?;
            tx.repo_mut()
                .set_local_bookmark_target(RefName::new(branch), RefTarget::normal(commit.id().clone()));
            let stats = jj_lib::git::export_refs(tx.repo_mut()).map_err(|e| anyhow!("export {branch}: {e}"))?;
            if !stats.failed_bookmarks.is_empty() {
                return Err(anyhow!("export {branch}: git refused {:?}", stats.failed_bookmarks));
            }
            self.set_repo(tx.commit("cake apply").await?);
            Ok(commit.id().hex())
        })
    }

    /// Rewrite `rev` with `files` set over its own tree (bytes and executable bit, or `None` to
    /// remove), keeping its parents, author, committer and message, and point the branch `branch`
    /// at the result. Unsigned. When `files` change nothing, `rev` itself is returned and moved to.
    pub fn retree(
        &self,
        rev: &str,
        files: &[(String, Option<(Vec<u8>, bool)>)],
        branch: &str,
    ) -> Result<String> {
        use jj_lib::op_store::RefTarget;
        use jj_lib::ref_name::RefName;
        let c = self.commit_of(rev)?;
        pollster::block_on(async {
            let mut builder = MergedTreeBuilder::new(c.tree());
            for (path, f) in files {
                let tpath = RepoPathBuf::from_relative_path(path)?;
                match f {
                    None => builder.set_or_remove(tpath, Merge::absent()),
                    Some((bytes, exec)) => {
                        let mut cur = futures::io::Cursor::new(bytes.clone());
                        let id = self.store.write_file(&tpath, &mut cur).await?;
                        builder.set_or_remove(
                            tpath,
                            Merge::normal(TreeValue::File { id, executable: *exec, copy_id: CopyId::placeholder() }),
                        );
                    }
                }
            }
            let tree = builder.write_tree().await?;
            let mut tx = self.repo().start_transaction();
            let id = if tree.tree_ids() == c.tree().tree_ids() {
                c.id().clone()
            } else {
                tx.repo_mut()
                    .rewrite_commit(&c)
                    .set_tree(tree)
                    .set_committer(c.committer().clone())
                    .write()
                    .await?
                    .id()
                    .clone()
            };
            tx.repo_mut().set_local_bookmark_target(RefName::new(branch), RefTarget::normal(id.clone()));
            let stats = jj_lib::git::export_refs(tx.repo_mut()).map_err(|e| anyhow!("export {branch}: {e}"))?;
            if !stats.failed_bookmarks.is_empty() {
                return Err(anyhow!("export {branch}: git refused {:?}", stats.failed_bookmarks));
            }
            self.set_repo(tx.commit("cake tidy").await?);
            Ok(id.hex())
        })
    }

    pub fn description_of(&self, rev: &str) -> Result<String> {
        Ok(self.commit_of(rev)?.description().to_string())
    }

    /// Split `commit` in two by hunk: a first commit with only what `query` picks (on the original's
    /// parents) and a second with the rest, whose tree is the original's. Descendants are rebased.
    /// Refuses a query that picks nothing or everything. Like all of Jj it moves no git ref; the new
    /// commits are returned by id.
    pub fn split(&self, rev: &str, query: &Query, description: &str) -> Result<SplitReport> {
        let commit = self.commit_of(rev)?;
        pollster::block_on(async {
            let repo = self.repo();
            let parent_tree = commit.parent_tree(repo.as_ref()).await?;
            let tree = commit.tree();
            let changes = self.changes_between(&parent_tree, &tree).await?;
            let picks: Vec<(FileChange, Picked)> = changes
                .into_iter()
                .map(|f| {
                    let p = query.eval(&f, self)?;
                    Ok((f, p))
                })
                .collect::<Result<_>>()?;
            let first_tree = self.tree_with_trees(&parent_tree, &tree, &picks).await?;
            if first_tree.tree_ids() == parent_tree.tree_ids() {
                return Err(anyhow!(
                    "the query picks nothing: there is nothing to split off"
                ));
            }
            if first_tree.tree_ids() == tree.tree_ids() {
                return Err(anyhow!(
                    "the query picks everything: nothing would be left for the second commit"
                ));
            }
            let mut tx = repo.start_transaction();
            let first = tx
                .repo_mut()
                .new_commit(commit.parent_ids().to_vec(), first_tree)
                .set_description(description)
                .write()
                .await?;
            let second = tx
                .repo_mut()
                .rewrite_commit(&commit)
                .set_parents(vec![first.id().clone()])
                .set_tree(tree)
                .write()
                .await?;
            tx.repo_mut().rebase_descendants().await?;
            self.set_repo(tx.commit("cake split").await?);
            Ok(SplitReport {
                first: first.id().hex(),
                second: second.id().hex(),
            })
        })
    }

    /// Move what `query` picks out of `from` and into its parent `into`. `from` keeps its tree (its
    /// diff just shrinks); descendants are rebased. Only `into` = a parent of `from` is supported.
    pub fn squash_into(&self, from: &str, into: &str, query: &Query) -> Result<SquashReport> {
        let from_c = self.commit_of(from)?;
        let into_c = self.commit_of(into)?;
        if !from_c.parent_ids().contains(into_c.id()) {
            return Err(anyhow!(
                "{into} is not a parent of {from}: only squashing into a parent is supported"
            ));
        }
        pollster::block_on(async {
            let (into_tree, from_tree) = (into_c.tree(), from_c.tree());
            let changes = self.changes_between(&into_tree, &from_tree).await?;
            let picks: Vec<(FileChange, Picked)> = changes
                .into_iter()
                .map(|f| {
                    let p = query.eval(&f, self)?;
                    Ok((f, p))
                })
                .collect::<Result<_>>()?;
            let new_into_tree = self.tree_with_trees(&into_tree, &from_tree, &picks).await?;
            let mut tx = self.repo().start_transaction();
            let new_into = tx
                .repo_mut()
                .rewrite_commit(&into_c)
                .set_tree(new_into_tree)
                .write()
                .await?;
            // the child keeps its tree and moves onto the rewritten parent
            let new_from = tx
                .repo_mut()
                .rewrite_commit(&from_c)
                .set_parents(vec![new_into.id().clone()])
                .set_tree(from_tree)
                .write()
                .await?;
            tx.repo_mut().rebase_descendants().await?;
            self.set_repo(tx.commit("cake squash").await?);
            Ok(SquashReport {
                into: new_into.id().hex(),
                from: new_from.id().hex(),
            })
        })
    }

    /// The three-way merge of `wip` onto `onto` (from `base`), as jj makes it: the paths it leaves
    /// conflicted, sorted, and, given a description, the merge written as one commit on `onto`
    /// whose tree keeps the conflicts (git sees `onto`'s files plus `.jjconflict-*` trees). Like
    /// all of Jj it moves no git branch; the written commit gets only jj's own `refs/jj/keep/*`.
    pub fn stand_flat(&self, base: &str, wip: &str, onto: &str, write: Option<&str>) -> Result<StandFlat> {
        let (b, w, o) = (self.commit_of(base)?, self.commit_of(wip)?, self.commit_of(onto)?);
        pollster::block_on(async {
            let merged = MergedTree::merge(Merge::from_vec(vec![
                (o.tree(), "stand".to_string()),
                (b.tree(), "base".to_string()),
                (w.tree(), "wip".to_string()),
            ]))
            .await?;
            let mut conflicts: Vec<String> = merged
                .conflicts()
                .map(|(p, _)| p.as_internal_file_string().to_string())
                .collect();
            conflicts.sort();
            let commit = match write {
                None => None,
                Some(d) => {
                    let mut tx = self.repo().start_transaction();
                    let c = tx
                        .repo_mut()
                        .new_commit(vec![o.id().clone()], merged)
                        .set_description(d)
                        .write()
                        .await?;
                    self.set_repo(tx.commit("cake stand").await?);
                    Some(c.id().hex())
                }
            };
            Ok(StandFlat { commit, conflicts })
        })
    }
}

/// What [`Jj::stand_flat`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandFlat {
    /// the merge as one commit on the stand, when asked to write it
    pub commit: Option<String>,
    /// the paths the merge leaves conflicted, sorted
    pub conflicts: Vec<String>,
}
