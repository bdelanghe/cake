//! [`LibgitVcs`]: the git implementation of [`Vcs`]. Groups (a) and (b) of docs/git-library-port.md
//! run in libgit2 here; groups (c), (d) and (e) go through [`crate::legacy`] until their slices land.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use git2::{
    BranchType, Delta, DiffFindOptions, DiffFormat, ErrorCode, ObjectType, Oid, Repository, Sort,
};

use crate::legacy;
use crate::model::*;
use crate::patchid::patch_id;
use crate::Vcs;

/// A repository opened through libgit2. Opening is lazy and happens on first use, so a verb that
/// never touches the repository never needs one.
pub struct LibgitVcs {
    path: PathBuf,
    repo: Mutex<Option<Repository>>,
}

fn fail(e: git2::Error) -> VcsError {
    match e.code() {
        ErrorCode::NotFound | ErrorCode::UnbornBranch => VcsError::NotFound(e.message().to_string()),
        ErrorCode::InvalidSpec => VcsError::Invalid(e.message().to_string()),
        _ => VcsError::Failed(e.message().to_string()),
    }
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn path_of(p: Option<&Path>) -> String {
    p.map(|p| lossy(p.as_os_str().as_bytes())).unwrap_or_default()
}

fn id(o: Oid) -> String {
    o.to_string()
}

fn oid(hex: &str) -> Result<Oid> {
    Oid::from_str(hex).map_err(|_| VcsError::Invalid(format!("{hex} is not an object id")))
}

fn signature(s: &git2::Signature<'_>) -> Signature {
    Signature {
        name: lossy(s.name_bytes()),
        email: lossy(s.email_bytes()),
        when: Timestamp {
            secs: s.when().seconds(),
            offset_minutes: s.when().offset_minutes(),
        },
    }
}

fn kind_of(d: Delta) -> Option<ChangeKind> {
    Some(match d {
        Delta::Added => ChangeKind::Added,
        Delta::Deleted => ChangeKind::Deleted,
        Delta::Modified => ChangeKind::Modified,
        Delta::Renamed => ChangeKind::Renamed,
        Delta::Copied => ChangeKind::Copied,
        Delta::Typechange => ChangeKind::TypeChanged,
        _ => return None,
    })
}

impl LibgitVcs {
    /// The repository at (or above) `path`, opened on first use.
    pub fn at(path: impl Into<PathBuf>) -> LibgitVcs {
        LibgitVcs {
            path: path.into(),
            repo: Mutex::new(None),
        }
    }

    /// The repository at (or above) `path`, opened now: an error when there is none.
    pub fn open(path: impl Into<PathBuf>) -> Result<LibgitVcs> {
        let v = LibgitVcs::at(path);
        v.with(|_| Ok(()))?;
        Ok(v)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.path
    }

    fn with<T>(&self, f: impl FnOnce(&Repository) -> Result<T>) -> Result<T> {
        let mut g = self.repo.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let r = Repository::discover(&self.path).map_err(|e| {
                VcsError::NotFound(format!("{} is not in a repository ({})", self.path.display(), e.message()))
            })?;
            *g = Some(r);
        }
        f(g.as_ref().unwrap())
    }
}

fn commit_of<'r>(r: &'r Repository, rev: &str) -> Result<git2::Commit<'r>> {
    r.revparse_single(rev)
        .and_then(|o| o.peel_to_commit())
        .map_err(|e| VcsError::NotFound(format!("{rev} is not a commit ({})", e.message())))
}

fn tree_of<'r>(r: &'r Repository, rev: &str) -> Result<git2::Tree<'r>> {
    r.revparse_single(rev)
        .and_then(|o| o.peel_to_tree())
        .map_err(|e| VcsError::NotFound(format!("{rev} is not a tree ({})", e.message())))
}

/// A diff between two trees (by rev) with the options every comparison here shares.
fn diff_of<'r>(
    r: &'r Repository,
    from: &str,
    to: &str,
    configure: impl FnOnce(&mut git2::DiffOptions),
) -> Result<git2::Diff<'r>> {
    let (a, b) = (tree_of(r, from)?, tree_of(r, to)?);
    let mut o = git2::DiffOptions::new();
    configure(&mut o);
    r.diff_tree_to_tree(Some(&a), Some(&b), Some(&mut o)).map_err(fail)
}

/// One file's part of a patch.
struct Chunk {
    status: Delta,
    path: String,
    head: Vec<u8>,
    body: Vec<u8>,
    binary: bool,
}

/// The patch as git writes it, and whether any file in it is binary (whose payload libgit2 does
/// not write byte-for-byte as git does: see [`Vcs::patch`]). libgit2 differs from git in two
/// details, both put right here: a file with no hunks (an empty file added or deleted) gets
/// `---`/`+++` lines that git leaves out, and a file that changed type is written add-then-delete
/// where git writes delete-then-add.
fn print_patch(d: &git2::Diff<'_>) -> Result<(Patch, bool)> {
    let mut chunks: Vec<Chunk> = vec![];
    d.print(DiffFormat::Patch, |delta, _, l| {
        if l.origin() == 'F' {
            chunks.push(Chunk {
                status: delta.status(),
                path: path_of(delta.new_file().path().or(delta.old_file().path())),
                head: l.content().to_vec(),
                body: vec![],
                binary: false,
            });
            return true;
        }
        let Some(c) = chunks.last_mut() else { return true };
        if l.origin() == 'B' {
            c.binary = true;
        }
        if matches!(l.origin(), '+' | '-' | ' ') {
            c.body.push(l.origin() as u8);
        }
        c.body.extend_from_slice(l.content());
        true
    })
    .map_err(fail)?;
    for c in chunks.iter_mut().filter(|c| c.body.is_empty()) {
        let text = std::mem::take(&mut c.head);
        let mut ls: Vec<&[u8]> = text.split_inclusive(|b| *b == b'\n').collect();
        if ls.len() >= 2 && ls[ls.len() - 2].starts_with(b"--- ") && ls[ls.len() - 1].starts_with(b"+++ ") {
            ls.truncate(ls.len() - 2);
        }
        c.head = ls.concat();
    }
    for i in 1..chunks.len() {
        if chunks[i - 1].status == Delta::Added && chunks[i].status == Delta::Deleted && chunks[i - 1].path == chunks[i].path {
            chunks.swap(i - 1, i);
        }
    }
    let binary = chunks.iter().any(|c| c.binary);
    let mut out = Vec::new();
    for c in chunks {
        out.extend(c.head);
        out.extend(c.body);
    }
    Ok((Patch(out), binary))
}

fn find_renames(d: &mut git2::Diff<'_>) -> Result<()> {
    d.find_similar(Some(DiffFindOptions::new().renames(true)))
        .map_err(fail)
}

/// The commits of `w` (not yet ordered into their final order).
fn walk_ids(r: &Repository, w: &Walk) -> Result<Vec<Oid>> {
    let mut excluded: Vec<Oid> = vec![];
    for rev in &w.range.exclude {
        excluded.push(commit_of(r, rev)?.id());
    }
    if w.range.exclude_remote_refs {
        for rf in r.references_glob("refs/remotes/*").map_err(fail)?.flatten() {
            if let Ok(c) = rf.resolve().and_then(|x| x.peel_to_commit()) {
                excluded.push(c.id());
            }
        }
    }
    let mut tips: Vec<Oid> = vec![];
    for rev in &w.range.include {
        tips.push(commit_of(r, rev)?.id());
    }
    let all: Vec<Oid> = if w.first_parent {
        // the first-parent chain of each tip, up to what the excluded commits reach by any path
        // (libgit2's own first-parent walk hides only along first parents, which git does not)
        let mut hidden: std::collections::HashSet<Oid> = Default::default();
        if !excluded.is_empty() {
            let mut hw = r.revwalk().map_err(fail)?;
            for e in &excluded {
                hw.push(*e).map_err(fail)?;
            }
            for o in hw {
                hidden.insert(o.map_err(fail)?);
            }
        }
        let mut seen: std::collections::HashSet<Oid> = Default::default();
        let mut chain: Vec<(i64, Oid)> = vec![];
        for tip in tips {
            let mut at = Some(tip);
            while let Some(o) = at {
                if hidden.contains(&o) || !seen.insert(o) {
                    break;
                }
                let c = r.find_commit(o).map_err(fail)?;
                chain.push((c.time().seconds(), o));
                at = c.parent_ids().next();
            }
        }
        if w.range.include.len() > 1 {
            chain.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        }
        chain.into_iter().map(|(_, o)| o).collect()
    } else {
        let mut rw = r.revwalk().map_err(fail)?;
        let topo = matches!(w.order, Order::Topological | Order::TopologicalOldest);
        rw.set_sorting(if topo { Sort::TOPOLOGICAL } else { Sort::TIME })
            .map_err(fail)?;
        for t in tips {
            rw.push(t).map_err(fail)?;
        }
        for e in excluded {
            rw.hide(e).map_err(fail)?;
        }
        let mut all = vec![];
        for o in rw {
            all.push(o.map_err(fail)?);
        }
        all
    };
    let mut out = vec![];
    for o in all {
        let parents = r.find_commit(o).map_err(fail)?.parent_count();
        let keep = match w.merges {
            Merges::Include => true,
            Merges::Only => parents >= 2,
            Merges::Exclude => parents < 2,
        };
        if keep {
            out.push(o);
        }
    }
    if let Some(n) = w.limit {
        out.truncate(n);
    }
    if matches!(w.order, Order::Oldest | Order::TopologicalOldest) {
        out.reverse();
    }
    Ok(out)
}


/// Write `tree` under `dir`.
fn export(r: &Repository, tree: &git2::Tree<'_>, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| VcsError::Failed(format!("{}: {e}", dir.display())))?;
    for e in tree.iter() {
        let at = dir.join(OsStr::from_bytes(e.name_bytes()));
        let io = |x: std::io::Error| VcsError::Failed(format!("{}: {x}", at.display()));
        match e.kind() {
            Some(ObjectType::Tree) => {
                let t = r.find_tree(e.id()).map_err(fail)?;
                export(r, &t, &at)?;
            }
            Some(ObjectType::Blob) => {
                let blob = r.find_blob(e.id()).map_err(fail)?;
                match e.filemode() {
                    0o120000 => std::os::unix::fs::symlink(OsStr::from_bytes(blob.content()), &at).map_err(io)?,
                    mode => {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::write(&at, blob.content()).map_err(io)?;
                        let bits = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(bits)).map_err(io)?;
                    }
                }
            }
            // a submodule: an empty directory, as an archive has it
            _ => std::fs::create_dir_all(&at).map_err(io)?,
        }
    }
    Ok(())
}

fn ident_line(who: &str, s: &Signature) -> Result<Vec<u8>> {
    for (what, v) in [("name", &s.name), ("email", &s.email)] {
        if v.is_empty() {
            return Err(VcsError::Invalid(format!("empty ident {what} not allowed")));
        }
        if v.contains(['\n', '<', '>']) {
            return Err(VcsError::Invalid(format!("ident {what} {v:?} has a character a commit cannot hold")));
        }
    }
    let off = s.when.offset_minutes;
    let (sign, off) = if off < 0 { ('-', -off) } else { ('+', off) };
    Ok(format!(
        "{who} {} <{}> {} {sign}{:02}{:02}\n",
        s.name,
        s.email,
        s.when.secs,
        off / 60,
        off % 60
    )
    .into_bytes())
}

impl Vcs for LibgitVcs {
    fn top_level(&self) -> Result<PathBuf> {
        self.with(|r| {
            r.workdir()
                .map(|p| {
                    // without the trailing separator libgit2 adds
                    let s = p.to_string_lossy();
                    PathBuf::from(if s.len() > 1 { s.trim_end_matches('/') } else { &s })
                })
                .ok_or_else(|| VcsError::NotFound("this repository has no working tree".into()))
        })
    }

    fn common_dir(&self) -> Result<PathBuf> {
        self.with(|r| Ok(r.commondir().to_path_buf()))
    }

    fn resolve_commit(&self, rev: &str) -> Result<CommitId> {
        self.with(|r| Ok(CommitId::new(id(commit_of(r, rev)?.id()))))
    }

    fn resolve_tree(&self, rev: &str) -> Result<TreeId> {
        self.with(|r| Ok(TreeId::new(id(tree_of(r, rev)?.id()))))
    }

    fn id_at(&self, rev: &str, path: &str) -> Result<Option<ObjectId>> {
        self.with(|r| {
            let t = tree_of(r, rev)?;
            match t.get_path(Path::new(path)) {
                Ok(e) => Ok(Some(ObjectId::new(id(e.id())))),
                Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
                Err(e) => Err(fail(e)),
            }
        })
    }

    fn exists_at(&self, rev: &str, path: &str) -> bool {
        matches!(self.id_at(rev, path), Ok(Some(_)))
    }

    fn read_at(&self, rev: &str, path: &str) -> Result<Vec<u8>> {
        self.with(|r| {
            let t = tree_of(r, rev)?;
            let e = t
                .get_path(Path::new(path))
                .map_err(|_| VcsError::NotFound(format!("{path} does not exist in {rev}")))?;
            let b = r
                .find_blob(e.id())
                .map_err(|_| VcsError::NotFound(format!("{path} in {rev} is not a file")))?;
            Ok(b.content().to_vec())
        })
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.with(|r| {
            let (a, b) = (commit_of(r, a)?.id(), commit_of(r, b)?.id());
            Ok(a == b || r.graph_descendant_of(b, a).map_err(fail)?)
        })
        .unwrap_or(false)
    }

    fn change(&self, rev: &str) -> Result<Change> {
        self.with(|r| {
            let c = commit_of(r, rev)?;
            Ok(Change {
                id: CommitId::new(id(c.id())),
                parents: c.parent_ids().map(|p| CommitId::new(id(p))).collect(),
                tree: TreeId::new(id(c.tree_id())),
                author: signature(&c.author()),
                committer: signature(&c.committer()),
                message: c.message_bytes().to_vec(),
            })
        })
    }

    fn walk(&self, w: &Walk) -> Result<Vec<CommitId>> {
        self.with(|r| Ok(walk_ids(r, w)?.into_iter().map(|o| CommitId::new(id(o))).collect()))
    }

    fn ahead_behind(&self, x: &str, s: &str) -> Result<(usize, usize)> {
        self.with(|r| {
            r.graph_ahead_behind(commit_of(r, x)?.id(), commit_of(r, s)?.id())
                .map_err(fail)
        })
    }

    fn patch_ids(&self, range: &Range) -> Result<Vec<(CommitId, Option<PatchId>)>> {
        self.with(|r| {
            let w = Walk::new(range.clone()).merges(Merges::Exclude);
            let mut out = vec![];
            for c in walk_ids(r, &w)? {
                let c = r.find_commit(c).map_err(fail)?;
                let parent = c.parents().next().map(|p| p.tree()).transpose().map_err(fail)?;
                let mut o = git2::DiffOptions::new();
                o.show_binary(true);
                let mut d = r
                    .diff_tree_to_tree(parent.as_ref(), Some(&c.tree().map_err(fail)?), Some(&mut o))
                    .map_err(fail)?;
                find_renames(&mut d)?;
                out.push((CommitId::new(id(c.id())), patch_id(&print_patch(&d)?.0 .0)));
            }
            Ok(out)
        })
    }

    fn changed_paths(&self, commit: &str) -> Result<Vec<String>> {
        self.with(|r| {
            let c = commit_of(r, commit)?;
            if c.parent_count() > 1 {
                return Ok(vec![]);
            }
            let parent = c.parents().next().map(|p| p.tree()).transpose().map_err(fail)?;
            let mut o = git2::DiffOptions::new();
            o.include_typechange(true);
            let d = r
                .diff_tree_to_tree(parent.as_ref(), Some(&c.tree().map_err(fail)?), Some(&mut o))
                .map_err(fail)?;
            Ok(d.deltas()
                .filter(|x| kind_of(x.status()).is_some())
                .map(|x| path_of(x.new_file().path().or(x.old_file().path())))
                .collect())
        })
    }

    fn path_changes(&self, from: &str, to: &str, renames: bool) -> Result<Vec<PathChange>> {
        self.with(|r| {
            let mut d = diff_of(r, from, to, |o| {
                o.include_typechange(true);
            })?;
            if renames {
                find_renames(&mut d)?;
            }
            Ok(d.deltas()
                .filter_map(|x| {
                    let kind = kind_of(x.status())?;
                    let moved = matches!(kind, ChangeKind::Renamed | ChangeKind::Copied);
                    Some(PathChange {
                        kind,
                        path: path_of(x.new_file().path().or(x.old_file().path())),
                        old_path: moved.then(|| path_of(x.old_file().path())),
                    })
                })
                .collect())
        })
    }

    fn file_stats(&self, from: &str, to: &str) -> Result<Vec<FileStat>> {
        self.with(|r| {
            let d = diff_of(r, from, to, |o| {
                o.include_typechange(true);
            })?;
            let mut out = vec![];
            for i in 0..d.deltas().len() {
                let Some(delta) = d.get_delta(i) else { continue };
                if kind_of(delta.status()).is_none() {
                    continue;
                }
                let path = path_of(delta.new_file().path().or(delta.old_file().path()));
                let patch = git2::Patch::from_diff(&d, i).map_err(fail)?;
                let (added, deleted) = match patch {
                    Some(p) if !delta.flags().is_binary() => {
                        let (_, a, x) = p.line_stats().map_err(fail)?;
                        (Some(a as u64), Some(x as u64))
                    }
                    _ => (None, None),
                };
                out.push(FileStat { path, added, deleted });
            }
            Ok(out)
        })
    }

    fn file_diffs(&self, from: &str, to: &str, context: u32, renames: bool) -> Result<Vec<FileDiff>> {
        self.with(|r| {
            // a file that changed type is a delete and an add, as in a patch
            let mut d = diff_of(r, from, to, |o| {
                o.context_lines(context);
            })?;
            if renames {
                find_renames(&mut d)?;
            }
            let mut out = vec![];
            for i in 0..d.deltas().len() {
                let Some(delta) = d.get_delta(i) else { continue };
                let Some(kind) = kind_of(delta.status()) else { continue };
                let path = path_of(delta.new_file().path().or(delta.old_file().path()));
                let binary = delta.flags().is_binary();
                let mut hunks = vec![];
                if let Some(p) = git2::Patch::from_diff(&d, i).map_err(fail)?
                    && !binary
                {
                    for h in 0..p.num_hunks() {
                        let (hd, n) = p.hunk(h).map_err(fail)?;
                        let mut lines = vec![];
                        for l in 0..n {
                            let line = p.line_in_hunk(h, l).map_err(fail)?;
                            let kind = match line.origin() {
                                '+' => LineKind::Added,
                                '-' => LineKind::Removed,
                                ' ' => LineKind::Context,
                                '>' | '<' | '=' => LineKind::NoNewline,
                                _ => continue,
                            };
                            let mut text = line.content().to_vec();
                            if kind != LineKind::NoNewline && text.last() == Some(&b'\n') {
                                text.pop();
                            }
                            lines.push(DiffLine { kind, text });
                        }
                        hunks.push(Hunk {
                            old_start: hd.old_start(),
                            old_lines: hd.old_lines(),
                            new_start: hd.new_start(),
                            new_lines: hd.new_lines(),
                            lines,
                        });
                    }
                }
                out.push(FileDiff { path, kind, binary, hunks });
            }
            Ok(out)
        })
    }

    fn patch(&self, from: &str, to: &str, opts: &DiffOptions) -> Result<Patch> {
        let (p, binary) = self.with(|r| {
            let mut d = diff_of(r, from, to, |o| {
                o.context_lines(opts.context).show_binary(opts.binary);
            })?;
            if opts.renames {
                find_renames(&mut d)?;
            }
            print_patch(&d)
        })?;
        // a binary payload is deflated; libgit2's bytes are not git's (a different zlib level),
        // and a unit's id hashes them, so a patch with one is still written by git
        if opts.binary && binary {
            return legacy::patch(self.dir(), from, to, opts);
        }
        Ok(p)
    }

    fn patch_for(&self, from: &str, to: &str, paths: &[String]) -> Result<Patch> {
        let (p, binary) = self.with(|r| {
            let d = diff_of(r, from, to, |o| {
                o.show_binary(true).disable_pathspec_match(true);
                for p in paths {
                    o.pathspec(p);
                }
            })?;
            print_patch(&d)
        })?;
        if binary {
            return legacy::patch_for(self.dir(), from, to, paths);
        }
        Ok(p)
    }

    fn files_under(&self, rev: &str, path: &str) -> Result<Vec<String>> {
        self.with(|r| {
            let t = tree_of(r, rev)?;
            let Ok(e) = t.get_path(Path::new(path)) else {
                return Ok(vec![]);
            };
            if e.kind() != Some(ObjectType::Tree) {
                return Ok(vec![path.to_string()]);
            }
            let sub = r.find_tree(e.id()).map_err(fail)?;
            let mut out = vec![];
            sub.walk(git2::TreeWalkMode::PreOrder, |root, ent| {
                if ent.kind() != Some(ObjectType::Tree) {
                    out.push(format!("{path}/{root}{}", lossy(ent.name_bytes())));
                }
                0
            })
            .map_err(fail)?;
            Ok(out)
        })
    }

    fn words_in(&self, rev: &str, words: &[String]) -> Result<std::collections::BTreeSet<String>> {
        use std::collections::{BTreeSet, HashSet};
        self.with(|r| {
            let t = tree_of(r, rev)?;
            let want: HashSet<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
            let mut found: BTreeSet<String> = BTreeSet::new();
            let mut blobs = vec![];
            t.walk(git2::TreeWalkMode::PreOrder, |_, e| {
                if e.kind() == Some(ObjectType::Blob) {
                    blobs.push(e.id());
                }
                0
            })
            .map_err(fail)?;
            let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
            for b in blobs {
                if found.len() == want.len() {
                    break;
                }
                let blob = r.find_blob(b).map_err(fail)?;
                for tok in blob.content().split(|b| !word(b)).filter(|t| !t.is_empty()) {
                    if want.contains(tok) {
                        found.insert(lossy(tok));
                    }
                }
            }
            Ok(found)
        })
    }

    fn branches(&self) -> Result<Vec<(String, CommitId)>> {
        self.with(|r| {
            let mut out = vec![];
            for b in r.branches(Some(BranchType::Local)).map_err(fail)? {
                let (b, _) = b.map_err(fail)?;
                let (Some(name), Some(tip)) = (b.name().map_err(fail)?, b.get().target()) else {
                    continue;
                };
                out.push((name.to_string(), CommitId::new(id(tip))));
            }
            out.sort();
            Ok(out)
        })
    }

    fn symbolic_target(&self, name: &str) -> Result<Option<String>> {
        self.with(|r| match r.find_reference(name) {
            Ok(rf) => Ok(rf.symbolic_target().map(|t| {
                t.strip_prefix("refs/remotes/")
                    .or_else(|| t.strip_prefix("refs/heads/"))
                    .unwrap_or(t)
                    .to_string()
            })),
            Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(fail(e)),
        })
    }

    fn read_blob(&self, id: &ObjectId) -> Result<Vec<u8>> {
        self.with(|r| {
            let b = r
                .find_blob(oid(id)?)
                .map_err(|_| VcsError::NotFound(format!("{id} is not a file")))?;
            Ok(b.content().to_vec())
        })
    }

    fn remote_url(&self, name: &str) -> Result<Option<String>> {
        self.with(|r| match r.find_remote(name) {
            Ok(rm) => Ok(rm.url().map(String::from)),
            Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(fail(e)),
        })
    }

    fn is_branch_name(&self, name: &str) -> bool {
        git2::Branch::name_is_valid(name).unwrap_or(false)
    }

    fn current_branch(&self) -> Result<Option<String>> {
        self.with(|r| match r.find_reference("HEAD") {
            Ok(h) => Ok(h
                .symbolic_target()
                .and_then(|t| t.strip_prefix("refs/heads/"))
                .map(String::from)),
            Err(e) => Err(fail(e)),
        })
    }

    fn rebasing_branch(&self, path: &Path) -> Result<Option<String>> {
        // the worktree's own git directory (a linked worktree keeps its rebase state apart)
        let r = Repository::discover(path).map_err(fail)?;
        for d in ["rebase-merge", "rebase-apply"] {
            if let Ok(t) = std::fs::read_to_string(r.path().join(d).join("head-name")) {
                return Ok(Some(t.trim().to_string()));
            }
        }
        Ok(None)
    }

    fn mode_at(&self, rev: &str, path: &str) -> Result<Option<String>> {
        self.with(|r| {
            let t = tree_of(r, rev)?;
            match t.get_path(Path::new(path)) {
                Ok(e) => Ok(Some(format!("{:06o}", e.filemode()))),
                Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
                Err(e) => Err(fail(e)),
            }
        })
    }

    fn write_blob(&self, content: &[u8]) -> Result<BlobId> {
        self.with(|r| Ok(BlobId::new(id(r.blob(content).map_err(fail)?))))
    }

    fn commit_tree(
        &self,
        tree: &str,
        parents: &[String],
        author: &Signature,
        committer: &Signature,
        message: &[u8],
    ) -> Result<CommitId> {
        self.with(|r| {
            let mut buf = format!("tree {}\n", tree_of(r, tree)?.id()).into_bytes();
            for p in parents {
                buf.extend(format!("parent {}\n", commit_of(r, p)?.id()).into_bytes());
            }
            buf.extend(ident_line("author", author)?);
            buf.extend(ident_line("committer", committer)?);
            buf.push(b'\n');
            buf.extend_from_slice(message);
            let o = r.odb().map_err(fail)?.write(ObjectType::Commit, &buf).map_err(fail)?;
            Ok(CommitId::new(id(o)))
        })
    }

    fn update_ref(&self, name: &str, to: &str, expect: &Expect, log: Option<&str>) -> Result<()> {
        self.with(|r| {
            if !git2::Reference::is_valid_name(name) {
                return Err(VcsError::Invalid(format!("{name} is not a valid ref name")));
            }
            let to = commit_of(r, to)?.id();
            let log = log.unwrap_or("");
            let moved = |e: git2::Error| match e.code() {
                ErrorCode::Modified | ErrorCode::Exists | ErrorCode::NotFound | ErrorCode::Locked => {
                    VcsError::RefMoved(format!("{name}: {}", e.message()))
                }
                _ => fail(e),
            };
            match expect {
                Expect::Any => r.reference(name, to, true, log).map(|_| ()).map_err(fail),
                Expect::Missing => r.reference(name, to, false, log).map(|_| ()).map_err(moved),
                Expect::At(old) => r
                    .reference_matching(name, to, true, oid(old)?, log)
                    .map(|_| ())
                    .map_err(moved),
            }
        })
    }

    fn delete_ref(&self, name: &str, expect: &Expect) -> Result<()> {
        self.with(|r| {
            let rf = r
                .find_reference(name)
                .map_err(|e| VcsError::RefMoved(format!("{name}: {}", e.message())))?;
            match expect {
                Expect::Any => {}
                Expect::Missing => return Err(VcsError::RefMoved(format!("{name} exists"))),
                Expect::At(old) => {
                    if rf.target().map(id).as_deref() != Some(old.as_str()) {
                        return Err(VcsError::RefMoved(format!("{name} is not at {old}")));
                    }
                }
            }
            // libgit2 refuses when the ref moved after it was read, so the check above is atomic
            let mut rf = rf;
            rf.delete().map_err(|e| VcsError::RefMoved(format!("{name}: {}", e.message())))
        })
    }

    fn edit_tree(&self, tree: &str, edits: &[TreeEdit]) -> Result<TreeId> {
        self.with(|r| {
            let mut idx = git2::Index::new().map_err(fail)?;
            idx.read_tree(&tree_of(r, tree)?).map_err(fail)?;
            for e in edits {
                match e {
                    TreeEdit::Set { path, mode, id: obj } => {
                        let mode = u32::from_str_radix(mode, 8)
                            .map_err(|_| VcsError::Invalid(format!("{mode} is not a file mode")))?;
                        idx.add(&git2::IndexEntry {
                            ctime: git2::IndexTime::new(0, 0),
                            mtime: git2::IndexTime::new(0, 0),
                            dev: 0,
                            ino: 0,
                            mode,
                            uid: 0,
                            gid: 0,
                            file_size: 0,
                            id: oid(obj)?,
                            flags: 0,
                            flags_extended: 0,
                            path: path.clone().into_bytes(),
                        })
                        .map_err(fail)?;
                    }
                    // removing what is not there is not an error
                    TreeEdit::Remove(path) => {
                        let _ = idx.remove_path(Path::new(path));
                    }
                }
            }
            Ok(TreeId::new(id(idx.write_tree_to(r).map_err(fail)?)))
        })
    }

    fn scratch_index(&self, tree: &str) -> Result<ScratchIndex> {
        self.with(|r| {
            let t = tree_of(r, tree)?;
            let dir = tempfile::tempdir().map_err(|e| VcsError::Failed(e.to_string()))?;
            let s = ScratchIndex { dir };
            let mut idx = git2::Index::open(&s.file()).map_err(fail)?;
            idx.read_tree(&t).map_err(fail)?;
            idx.write().map_err(fail)?;
            Ok(s)
        })
    }

    fn scratch_tree(&self, idx: &ScratchIndex) -> Result<TreeId> {
        self.with(|r| {
            let mut i = git2::Index::open(&idx.file()).map_err(fail)?;
            Ok(TreeId::new(id(i.write_tree_to(r).map_err(fail)?)))
        })
    }

    fn export_tree(&self, rev: &str, dir: &Path) -> Result<()> {
        self.with(|r| export(r, &tree_of(r, rev)?, dir))
    }

    fn index_apply(&self, idx: &ScratchIndex, patch: &Patch) -> Result<()> {
        legacy::index_apply(self.dir(), idx, patch)
    }
    fn index_unapplies(&self, idx: &ScratchIndex, patch: &Patch) -> bool {
        legacy::index_unapplies(self.dir(), idx, patch)
    }
    fn worktrees(&self) -> Result<Vec<Worktree>> {
        legacy::worktrees(self.dir())
    }
    fn dirty(&self, path: &Path) -> Result<Vec<StatusEntry>> {
        legacy::dirty(path)
    }
    fn worktree_add(&self, path: &Path, at: &str) -> Result<()> {
        legacy::worktree_add(self.dir(), path, at)
    }
    fn worktree_remove(&self, path: &Path) -> Result<()> {
        legacy::worktree_remove(self.dir(), path)
    }
    fn reset_hard(&self, path: &Path, to: &str) -> Result<()> {
        legacy::reset_hard(path, to)
    }
    fn replay(&self, path: &Path, onto: &str) -> Result<Replay> {
        legacy::replay(self.dir(), path, onto)
    }
    fn cherry(&self, upstream: &str, head: &str) -> Result<Vec<(CommitId, bool)>> {
        legacy::cherry(self.dir(), upstream, head)
    }
    fn merge(&self, ours: &str, theirs: &str) -> Result<Merge> {
        legacy::merge(self.dir(), ours, theirs)
    }
    fn merge_over(&self, base: &str, ours: &str, theirs: &str) -> Result<Option<TreeId>> {
        legacy::merge_over(self.dir(), base, ours, theirs)
    }
    fn fetch(&self, remote: &str, specs: &[RefSpec]) -> Result<()> {
        legacy::fetch(self.dir(), remote, specs)
    }
    fn fetch_all(&self, remote: &str) -> Result<()> {
        legacy::fetch_all(self.dir(), remote)
    }
    fn fetch_branch(&self, remote: &str, branch: &str) -> Result<CommitId> {
        legacy::fetch_branch(self.dir(), remote, branch)
    }
    fn remote_ref(&self, remote: &str, name: &str) -> Result<Option<CommitId>> {
        legacy::remote_ref(self.dir(), remote, name)
    }
    fn push_leased(&self, remote: &str, src: &str, dst: &str, lease: &Lease) -> Result<()> {
        legacy::push_leased(self.dir(), remote, src, dst, lease)
    }
}
