//! cake's version-control abstraction.
//!
//! [`Vcs`] is cake's own interface to a repository: commits, trees, refs, ranges, diffs, scratch
//! indexes, worktrees, replays and remotes, all in the types of [`model`]. No method takes an
//! argument list and none returns a tool's text; nothing outside this crate names the library
//! that implements it. [`LibgitVcs`] is the one implementation today: libgit2 for reads and
//! writes (groups a and b of docs/git-library-port.md), and one private spawn point for the rest
//! until their slices land (groups c, d, e). A second backend (jj-lib's native store, an in-memory
//! repository for tests) implements the same trait and no caller changes.

mod legacy;
mod libgit;
mod model;
mod patchid;

pub use libgit::LibgitVcs;
pub use model::*;

use std::path::{Path, PathBuf};

/// Everything cake asks of a repository.
pub trait Vcs {
    // ---- the repository itself

    /// The top of the checkout this repository was opened from.
    fn top_level(&self) -> Result<PathBuf>;
    /// The directory shared by every worktree of the repository (where refs and objects live).
    fn common_dir(&self) -> Result<PathBuf>;

    // ---- (a) reads of objects and refs

    /// The commit `rev` names. `rev` is a ref name, an id, or one of those followed by `^` or `~n`.
    fn resolve_commit(&self, rev: &str) -> Result<CommitId>;
    /// The tree `rev` names (of the commit, when `rev` names a commit).
    fn resolve_tree(&self, rev: &str) -> Result<TreeId>;
    /// The id of what sits at `path` in `rev`'s tree: `None` when nothing does.
    fn id_at(&self, rev: &str, path: &str) -> Result<Option<ObjectId>>;
    /// Whether anything (a file or a directory) sits at `path` in `rev`'s tree.
    fn exists_at(&self, rev: &str, path: &str) -> bool;
    /// The content of the file at `path` in `rev`'s tree.
    fn read_at(&self, rev: &str, path: &str) -> Result<Vec<u8>>;
    /// The file at `path` in `rev`, as text (bytes that are not UTF-8 become U+FFFD).
    fn read_text_at(&self, rev: &str, path: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.read_at(rev, path)?).into_owned())
    }
    /// Whether `a` is `b` or an ancestor of it; false when either does not resolve.
    fn is_ancestor(&self, a: &str, b: &str) -> bool;
    /// The commit `rev` names, in full.
    fn change(&self, rev: &str) -> Result<Change>;
    /// The commits of a walk.
    fn walk(&self, w: &Walk) -> Result<Vec<CommitId>>;
    /// How many commits a walk has.
    fn count(&self, w: &Walk) -> Result<usize> {
        Ok(self.walk(w)?.len())
    }
    /// (commits `x` has that `s` lacks, commits `s` has that `x` lacks).
    fn ahead_behind(&self, x: &str, s: &str) -> Result<(usize, usize)>;
    /// A patch-id for each non-merge commit of the range, in the walk's default order; `None` for a
    /// commit that changes nothing. Two commits with the same id make the same change, wherever
    /// they sit in history.
    fn patch_ids(&self, range: &Range) -> Result<Vec<(CommitId, Option<PatchId>)>>;
    /// The paths a commit changes against its first parent (against nothing for a root commit);
    /// none for a merge. In path order.
    fn changed_paths(&self, commit: &str) -> Result<Vec<String>>;
    /// The paths that differ between two trees, with what happened to each, in path order.
    /// `renames` folds a delete and an add of similar content into one `Renamed` change.
    fn path_changes(&self, from: &str, to: &str, renames: bool) -> Result<Vec<PathChange>>;
    /// Per-file line counts between two trees (no rename detection), in path order.
    fn file_stats(&self, from: &str, to: &str) -> Result<Vec<FileStat>>;
    /// The files and hunks between two trees, in path order. A file that changed type is a delete
    /// and an add. `renames` folds a delete and an add of similar content into one renamed file.
    fn file_diffs(&self, from: &str, to: &str, context: u32, renames: bool) -> Result<Vec<FileDiff>>;
    /// Which of `words` occur as whole words (runs of letters, digits and `_`) in any file of
    /// `rev`'s tree.
    fn words_in(&self, rev: &str, words: &[String]) -> Result<std::collections::BTreeSet<String>>;
    /// A unified patch between two trees.
    fn patch(&self, from: &str, to: &str, opts: &DiffOptions) -> Result<Patch>;
    /// A unified patch between two trees, limited to `paths` (no rename detection, binary carried).
    fn patch_for(&self, from: &str, to: &str, paths: &[String]) -> Result<Patch>;
    /// The files at and under `path` in `rev`'s tree, in tree order; none when `path` is not there.
    fn files_under(&self, rev: &str, path: &str) -> Result<Vec<String>>;
    /// The local branches (short name, tip), in name order.
    fn branches(&self) -> Result<Vec<(String, CommitId)>>;
    /// Where the symbolic ref `name` (such as `refs/remotes/origin/HEAD`) points, as the short
    /// name (`origin/main`); `None` when it is not a symbolic ref or does not exist.
    fn symbolic_target(&self, name: &str) -> Result<Option<String>>;
    /// The content of the file with this id.
    fn read_blob(&self, id: &ObjectId) -> Result<Vec<u8>>;
    /// Whether the file with this id looks binary (a NUL in its first 8000 bytes).
    fn is_binary(&self, id: &ObjectId) -> bool {
        self.read_blob(id)
            .map(|b| b.iter().take(8000).any(|b| *b == 0))
            .unwrap_or(false)
    }
    /// The URL configured for the remote `name`; `None` when there is no such remote.
    fn remote_url(&self, name: &str) -> Result<Option<String>>;
    /// Whether `name` is acceptable as a branch name.
    fn is_branch_name(&self, name: &str) -> bool;
    /// The branch the checkout is on (short name); `None` when HEAD is detached.
    fn current_branch(&self) -> Result<Option<String>>;
    /// The branch (full ref name) the worktree at `path` is in the middle of rebasing; `None` when it is not rebasing.
    fn rebasing_branch(&self, path: &Path) -> Result<Option<String>>;
    /// The file mode (such as `100644`) of what sits at `path` in `rev`'s tree; `None` when nothing does.
    fn mode_at(&self, rev: &str, path: &str) -> Result<Option<String>>;

    // ---- (b) writes of objects and refs

    /// Store file content; its id.
    fn write_blob(&self, content: &[u8]) -> Result<BlobId>;
    /// Make a commit of `tree` on `parents`, exactly as given: the same inputs, the same id.
    fn commit_tree(
        &self,
        tree: &str,
        parents: &[String],
        author: &Signature,
        committer: &Signature,
        message: &[u8],
    ) -> Result<CommitId>;
    /// Point `name` (a full ref name) at `to`, provided the ref is as `expect` says; `RefMoved`
    /// when it is not. `log` is the reflog line.
    fn update_ref(&self, name: &str, to: &str, expect: &Expect, log: Option<&str>) -> Result<()>;
    /// Remove the ref `name`, provided it is as `expect` says (`Missing` removes nothing and is refused).
    fn delete_ref(&self, name: &str, expect: &Expect) -> Result<()>;
    /// `tree` with the files at `files` (path, content) added or replaced (mode 100644); the new tree.
    fn tree_with_files(&self, tree: &str, files: &[(String, Vec<u8>)]) -> Result<TreeId> {
        let mut edits = vec![];
        for (path, content) in files {
            edits.push(TreeEdit::Set {
                path: path.clone(),
                mode: "100644".into(),
                id: ObjectId::new(self.write_blob(content)?.to_string()),
            });
        }
        self.edit_tree(tree, &edits)
    }
    /// `tree` with the given paths set to a mode and content, or removed; the new tree.
    fn edit_tree(&self, tree: &str, edits: &[TreeEdit]) -> Result<TreeId>;
    /// A scratch index holding `tree`.
    fn scratch_index(&self, tree: &str) -> Result<ScratchIndex>;
    /// The tree a scratch index holds now.
    fn scratch_tree(&self, idx: &ScratchIndex) -> Result<TreeId>;
    /// `rev`'s tree written out under `dir` (files, executable bits, symlinks): a snapshot to build in.
    fn export_tree(&self, rev: &str, dir: &Path) -> Result<()>;

    // ---- (c) the index and working trees (still run through the git binary)

    /// Apply a patch to a scratch index (no checkout is touched). Lines of context are not required
    /// to match: the patch's own line numbers decide where it lands.
    fn index_apply(&self, idx: &ScratchIndex, patch: &Patch) -> Result<()>;
    /// Whether the patch, undone, would apply cleanly to a scratch index.
    fn index_unapplies(&self, idx: &ScratchIndex, patch: &Patch) -> bool;
    /// The worktrees of the repository, main one first.
    fn worktrees(&self) -> Result<Vec<Worktree>>;
    /// What is uncommitted in the worktree at `path`: changed tracked paths and untracked ones.
    fn dirty(&self, path: &Path) -> Result<Vec<StatusEntry>>;
    /// A new detached worktree at `path`, at commit `at`, with no hooks run.
    fn worktree_add(&self, path: &Path, at: &str) -> Result<()>;
    /// Remove a worktree, whatever state it is in.
    fn worktree_remove(&self, path: &Path) -> Result<()>;
    /// Put the worktree at `path` (and its branch) on `to`, discarding what differs.
    fn reset_hard(&self, path: &Path, to: &str) -> Result<()>;

    // ---- (d) rewriting history (still run through the git binary)

    /// Replay the commits the worktree at `path` has over `onto`, in order, keeping each commit's
    /// message and author. On a conflict the replay is abandoned and the worktree put back.
    fn replay(&self, path: &Path, onto: &str) -> Result<Replay>;
    /// For each commit `head` has that `upstream` lacks (merges aside), whether `upstream` has a
    /// commit that makes the same change (whitespace differences ignored): `(commit, true)` if so.
    fn cherry(&self, upstream: &str, head: &str) -> Result<Vec<(CommitId, bool)>>;
    /// The three-way merge of two commits' trees, without touching any checkout.
    fn merge(&self, ours: &str, theirs: &str) -> Result<Merge>;
    /// The merge of two commits over a named base; `None` when it conflicts.
    fn merge_over(&self, base: &str, ours: &str, theirs: &str) -> Result<Option<TreeId>>;

    // ---- (e) remotes (still run through the git binary)

    /// Fetch the named refs of `remote` into the given local refs.
    fn fetch(&self, remote: &str, specs: &[RefSpec]) -> Result<()>;
    /// Fetch every branch of `remote` into its remote-tracking refs.
    fn fetch_all(&self, remote: &str) -> Result<()>;
    /// Fetch one branch of `remote`; the commit it is at.
    fn fetch_branch(&self, remote: &str, branch: &str) -> Result<CommitId>;
    /// The commit the ref `name` is at on `remote`; `None` when the remote has no such ref.
    fn remote_ref(&self, remote: &str, name: &str) -> Result<Option<CommitId>>;
    /// Push `src` (a commit or ref) to the ref `dst` on `remote`, forced, but only when the remote
    /// ref is as `lease` says: refused (and nothing sent) when somebody else moved it.
    fn push_leased(&self, remote: &str, src: &str, dst: &str, lease: &Lease) -> Result<()>;
}
