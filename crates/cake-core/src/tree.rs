//! Git side: the diff, and the tree property (slices then the fridge rebuild wip's tree exactly).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use crate::cut::Cut;
use crate::diff::{Line, Unit, gitlink, hunk_range, parse};
use crate::resolve::resolve;

pub use crate::resolve::Owned;

pub(crate) fn git(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&str>,
) -> Result<String> {
    git_by(Git::Caller, repo, args, envs, stdin)
}

/// Which git a call runs.
/// - `Caller`: git from the caller's PATH, under the caller's environment and configuration.
///   Every verb but `cake land` still runs this way; the #440 stack seals them.
/// - `Sealed`: the pinned git, sealed (`pinned_tools::sealed_git`, HOME `/`). The caller's
///   environment, system and global configuration, and replace refs play no part. `cake land`'s
///   restack (`reparent_onto`, `sealed_rev`) runs this way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Git {
    Caller,
    Sealed,
}

/// Set once by `cake land` (main.rs, before anything else runs): from then on every git call
/// this module makes in the process, and every [`git_command`], is the pinned git, sealed. It is
/// never unset. Other verbs leave it alone, and their git stays the caller's (the #440 stack).
static SEAL_EVERY_CALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make every git call of this process sealed (see `SEAL_EVERY_CALL`). `cake land` calls it.
pub fn seal_every_call() {
    SEAL_EVERY_CALL.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A git command for a caller outside this module: the pinned git, sealed, once
/// [`seal_every_call`] ran, else the caller's git.
pub fn git_command() -> Result<Command> {
    command(Git::Caller)
}

fn command(g: Git) -> Result<Command> {
    let sealed = g == Git::Sealed || SEAL_EVERY_CALL.load(std::sync::atomic::Ordering::SeqCst);
    Ok(if sealed {
        let mut c = crate::pinned_tools::sealed_git(Path::new("/"))?;
        // over the repository's own configuration: no hooks, fsmonitor, attributes file or
        // signing key command, and only https or the pinned ssh (crate::git_guard)
        c.args(crate::git_guard::args(crate::git_guard::Reach::Remote)?)
            .stdin(std::process::Stdio::null());
        c
    } else {
        // the pinned git, sealed too, but under the account's own home. It reads no system or
        // global configuration; the commits made through here carry their identity in envs.
        crate::pinned_tools::account_git()?
    })
}

fn git_by(
    g: Git,
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&str>,
) -> Result<String> {
    let out = git_bytes_by(g, repo, args, envs, stdin.map(str::as_bytes))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Which of `words` occur as a whole word in some text file of `commit`'s tree, as
/// `git grep -I -w -F` sees them: a file with a NUL in its first 8000 bytes is binary and skipped,
/// and a word is a run of ASCII letters, digits and `_`. Read in process, one pass over each blob:
/// every identifier of a file is looked up in `words`, so the cost is the tree's size, not the
/// tree's size times the number of words (`git grep -F -f` tries each word in turn). Stops once
/// every word is found.
pub fn words_at(
    repo: &Path,
    commit: &str,
    words: &std::collections::BTreeSet<String>,
) -> Result<std::collections::BTreeSet<String>> {
    let mut found = std::collections::BTreeSet::new();
    if words.is_empty() {
        return Ok(found);
    }
    let git = gix::open_opts(
        repo,
        gix::open::Options::default().permissions(gix::open::Permissions::isolated()),
    )
    .with_context(|| format!("open {}", repo.display()))?;
    let id = rev(repo, commit)?
        .parse::<gix::ObjectId>()
        .map_err(|e| e.into_error())?;
    let tree = git.find_commit(id)?.tree_id().map_err(|e| e.into_error())?;
    let mut todo = vec![tree.detach()];
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = todo.pop() {
        for entry in git.find_tree(id)?.iter() {
            let entry = entry.map_err(|e| e.into_error())?;
            let id = entry.id().detach();
            if !seen.insert(id) {
                continue;
            }
            if entry.mode().is_tree() {
                todo.push(id);
                continue;
            }
            if !entry.mode().is_blob_or_symlink() {
                continue;
            }
            let blob = git.find_blob(id)?;
            let data = blob.data.as_slice();
            if data[..data.len().min(8000)].contains(&0) {
                continue;
            }
            for w in data.split(|b| !(b.is_ascii_alphanumeric() || *b == b'_')) {
                if w.len() < 3 {
                    continue;
                }
                let Ok(w) = std::str::from_utf8(w) else {
                    continue;
                };
                if !words.contains(w) || !found.insert(w.to_string()) {
                    continue;
                }
                if found.len() == words.len() {
                    return Ok(found);
                }
            }
        }
    }
    Ok(found)
}

/// [`git`] with bytes in and out (a blob is not always text).
pub(crate) fn git_bytes(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    git_bytes_by(Git::Caller, repo, args, envs, stdin)
}

fn git_bytes_by(
    g: Git,
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = command(g)?;
    c.arg("-C")
        .arg(repo)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    if stdin.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.spawn().context("run git")?;
    let input = child.stdin.take();
    // stdin is fed from its own thread: git may write a full pipe before it has read all of it
    let (o, fed) = std::thread::scope(|s| {
        let feed = match (stdin, input) {
            (Some(b), Some(mut i)) => Some(s.spawn(move || i.write_all(b))),
            _ => None,
        };
        let o = child.wait_with_output();
        let fed = feed.map(|f| {
            f.join()
                .map_err(|_| anyhow!("git stdin: the writer panicked"))
        });
        (o, fed)
    });
    let o = o?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            crate::seal::redact(&args.join(" ")),
            crate::seal::redact(&String::from_utf8_lossy(&o.stderr))
        );
    }
    if let Some(fed) = fed {
        fed??;
    }
    Ok(o.stdout)
}

/// `repo`'s own `.git` (or, in a worktree, the main one): where cake-managed state that is not
/// part of the working tree belongs (a check cache, a shared build target), so it is never
/// mistaken for a stray hunk by `git add -A` and is never a path inside someone else's checkout.
/// Resolves a relative answer (git prints one relative to `-C`, not to the caller's cwd) against
/// `repo`.
pub fn git_common_dir(repo: &Path) -> Result<std::path::PathBuf> {
    let out = git(repo, &["rev-parse", "--git-common-dir"], &[], None)?;
    let p = Path::new(crate::git_guard::one_path(&out)?);
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        repo.join(p)
    })
}

/// The commit id a ref resolves to.
pub fn rev(repo: &Path, r: &str) -> Result<String> {
    rev_by(Git::Caller, repo, r)
}

/// [`rev`] by the pinned git, sealed (`cake land`'s restack).
pub fn sealed_rev(repo: &Path, r: &str) -> Result<String> {
    rev_by(Git::Sealed, repo, r)
}

fn rev_by(g: Git, repo: &Path, r: &str) -> Result<String> {
    Ok(
        git_by(g, repo, &["rev-parse", &format!("{r}^{{commit}}")], &[], None)?
            .trim()
            .to_string(),
    )
}

/// Whether `a` is an ancestor of (or is) `b`.
pub fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", a, b], &[], None).is_ok()
}

/// The tree `r` names, or `None` when `r` does not resolve (a branch that is not there).
pub fn tree_of(repo: &Path, r: &str) -> Option<String> {
    tree_of_by(Git::Caller, repo, r)
}

fn tree_of_by(g: Git, repo: &Path, r: &str) -> Option<String> {
    git_by(
        g,
        repo,
        &["rev-parse", "--verify", "-q", &format!("{r}^{{tree}}")],
        &[],
        None,
    )
    .ok()
    .map(|t| t.trim().to_string())
    .filter(|t| !t.is_empty())
}

/// After the slice below `head` landed as a squash on `onto`: `head`'s commit again, on `onto`
/// (same message, author, committer and dates). GitHub merges a retargeted PR against the
/// pre-squash merge base, so a slice that edits the lines the one below it edited conflicts though
/// nothing differs; re-parented, it merges as itself. Its tree: `head`'s own when `onto`'s tree is
/// exactly its parent's, else `head`'s change since its parent replayed onto `onto` (a merge with
/// the parent as base: other plans landed in between). `None` when `head` is a merge, already on
/// `onto`, or that replay conflicts (the author's rebase).
pub fn reparent_onto(repo: &Path, onto: &str, head: &str) -> Result<Option<String>> {
    // the pinned git, sealed, for every call: `cake land`'s restack pushes what this makes
    let g = Git::Sealed;
    let parents = git_by(g, repo, &["rev-list", "--parents", "-n1", head], &[], None)?;
    let ids: Vec<&str> = parents.split_whitespace().collect();
    let [_, parent] = ids[..] else {
        return Ok(None);
    };
    let onto_id = rev_by(g, repo, onto)?;
    if parent == onto_id {
        return Ok(None);
    }
    let tree = if tree_of_by(g, repo, parent) == tree_of_by(g, repo, &onto_id) {
        tree_of_by(g, repo, head).context("head has no tree")?
    } else {
        let base = format!("--merge-base={parent}");
        match git_by(
            g,
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &base,
                &onto_id,
                head,
            ],
            &[],
            None,
        ) {
            Ok(o) => o.lines().next().unwrap_or("").trim().to_string(),
            Err(_) => return Ok(None),
        }
    };
    let field = |f: &str| -> Result<String> {
        Ok(git_by(
            g,
            repo,
            &["log", "-1", &format!("--format={f}"), head],
            &[],
            None,
        )?
        .trim_end_matches('\n')
        .to_string())
    };
    let (an, ae, ad, cn, ce, cd) = (
        field("%an")?,
        field("%ae")?,
        field("%aI")?,
        field("%cn")?,
        field("%ce")?,
        field("%cI")?,
    );
    if !conflict_markers_by(g, repo, &onto_id, &tree)?.is_empty() {
        return Ok(None);
    }
    // the message exactly as stored (after the header's blank line)
    let raw = git_by(g, repo, &["cat-file", "commit", head], &[], None)?;
    let msg = raw.split_once("\n\n").map_or("", |(_, m)| m).to_string();
    let new = git_by(
        g,
        repo,
        &["commit-tree", &tree, "-p", &onto_id, "-F", "-"],
        &[
            ("GIT_AUTHOR_NAME", &an),
            ("GIT_AUTHOR_EMAIL", &ae),
            ("GIT_AUTHOR_DATE", &ad),
            ("GIT_COMMITTER_NAME", &cn),
            ("GIT_COMMITTER_EMAIL", &ce),
            ("GIT_COMMITTER_DATE", &cd),
        ],
        Some(&msg),
    )?;
    Ok(Some(new.trim().to_string()))
}

/// The conflict-marker lines `to` adds over `from` (both tree-ish), outside Markdown: each as
/// `path: line`. A replay or rebase that kept `<<<<<<<`/`=======`/`>>>>>>>` must never be baked
/// or pushed (home main carried three in tests/tier0-exceptions.txt, 2026-10-29).
pub fn conflict_markers(repo: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    conflict_markers_by(Git::Caller, repo, from, to)
}

fn conflict_markers_by(g: Git, repo: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let d = git_by(
        g,
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            from,
            to,
            "--",
            ".",
            ":(exclude)*.md",
        ],
        &[],
        None,
    )?;
    let mut path = String::new();
    let mut hits = vec![];
    for l in d.lines() {
        if let Some(p) = l.strip_prefix("+++ b/") {
            path = p.to_string();
        } else if let Some(t) = l.strip_prefix('+')
            && !l.starts_with("+++")
        {
            let m = ["<<<<<<<", "=======", ">>>>>>>"].iter().any(|k| {
                t.strip_prefix(k)
                    .is_some_and(|r| r.is_empty() || r.starts_with(' '))
            });
            if m {
                hits.push(format!("{path}: {t}"));
            }
        }
    }
    Ok(hits)
}

/// The units of `base..wip`. Every diff setting that shapes them is pinned to git's default, so
/// the user's config (diff.noprefix, diff.mnemonicPrefix, diff.algorithm, diff.renames,
/// diff.orderFile, diff.indentHeuristic, diff.interHunkContext, diff.relative) cannot change their
/// paths, ids, hunks or order: a laptop and CI cut the same cake.
pub fn units(repo: &Path, base: &str, wip: &str) -> Result<Vec<Unit>> {
    let d = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--binary",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--diff-algorithm=myers",
            "--find-renames",
            "--indent-heuristic",
            "--inter-hunk-context=0",
            "--no-relative",
            "-O/dev/null",
            base,
            wip,
        ],
        &[],
        None,
    )?;
    Ok(parse(&d))
}

/// What a tree is built from: [`Owned`] as `resolve` found it, or a plain map owner -> units,
/// every unit whole.
pub trait Ownership {
    /// The units `owner` holds lines of, in diff order.
    fn units_of(&self, owner: &str) -> Option<&[usize]>;
    /// The owner of each changed line of unit `i`, when they are not all one owner's.
    fn split_of(&self, i: usize) -> Option<&[String]>;
}

impl Ownership for Owned {
    fn units_of(&self, owner: &str) -> Option<&[usize]> {
        self.get(owner).map(Vec::as_slice)
    }
    fn split_of(&self, i: usize) -> Option<&[String]> {
        self.split(i)
    }
}

impl Ownership for BTreeMap<String, Vec<usize>> {
    fn units_of(&self, owner: &str) -> Option<&[usize]> {
        self.get(owner).map(Vec::as_slice)
    }
    fn split_of(&self, _: usize) -> Option<&[String]> {
        None
    }
}

/// A file the diff changes line by line: rebuilt from its base content and the changed lines
/// applied so far ([`Build::content`]).
pub(crate) struct TextFile {
    /// its path in the base (a rename's source) and in the wip
    pub(crate) old: String,
    pub(crate) new: String,
    /// the base has no such file; the wip has none
    pub(crate) created: bool,
    pub(crate) deleted: bool,
    /// its mode in the base and in the wip
    old_mode: String,
    new_mode: String,
    /// its hunks (unit indices), in order
    units: Vec<usize>,
}

impl TextFile {
    /// The file a hunk's header describes.
    pub(crate) fn of(u: &Unit) -> TextFile {
        let mut f = TextFile {
            old: u.path.clone(),
            new: u.path.clone(),
            created: false,
            deleted: false,
            old_mode: String::new(),
            new_mode: String::new(),
            units: vec![],
        };
        for l in u.header.lines() {
            if let Some(m) = l.strip_prefix("new file mode ") {
                f.created = true;
                f.new_mode = m.into();
            } else if let Some(m) = l.strip_prefix("deleted file mode ") {
                f.deleted = true;
                f.old_mode = m.into();
            } else if let Some(m) = l.strip_prefix("old mode ") {
                f.old_mode = m.into();
            } else if let Some(m) = l.strip_prefix("new mode ") {
                f.new_mode = m.into();
            } else if let Some(p) = l.strip_prefix("rename from ") {
                f.old = crate::diff::name(p);
            } else if let Some((_, m)) = l.strip_prefix("index ").and_then(|r| r.split_once(' ')) {
                // `index a..b 100644`: the mode, when it did not change
                for x in [&mut f.old_mode, &mut f.new_mode] {
                    if x.is_empty() {
                        *x = m.into();
                    }
                }
            }
        }
        f
    }
}

/// A scratch index on `base` that owners' changed lines are applied to, one owner at a time
/// ([`Build::step`]). A whole-file unit (and a submodule change) goes through `git apply`; a file
/// changed line by line is written whole from its base content and the lines applied so far
/// ([`Build::content`]), so any subset of its lines builds, and all of them give the wip's file.
struct Build<'a> {
    repo: &'a Path,
    /// the base's tree
    base: String,
    us: &'a [Unit],
    owned: &'a dyn Ownership,
    // a scratch index in its own directory: a temp file removed and re-used as an index could be
    // handed to another process meanwhile, and two gits on one index collide on its .lock
    dir: tempfile::TempDir,
    index: String,
    /// each unit's changed lines, and which of them are applied
    lines: Vec<Vec<Line>>,
    applied: Vec<Vec<bool>>,
    /// the file each unit is a hunk of; `None`: the unit is applied whole, by `git apply`
    file_of: Vec<Option<usize>>,
    files: Vec<TextFile>,
    /// an object id of zeros, which removes an index entry
    zero: String,
}

impl<'a> Build<'a> {
    fn new(repo: &'a Path, base: &str, us: &'a [Unit], owned: &'a dyn Ownership) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let index = dir
            .path()
            .join("index")
            .to_str()
            .context("temp dir is not UTF-8")?
            .to_string();
        let tree = git(
            repo,
            &["rev-parse", "--verify", &format!("{base}^{{tree}}")],
            &[],
            None,
        )?
        .trim()
        .to_string();
        git(
            repo,
            &["read-tree", &tree],
            &[("GIT_INDEX_FILE", &index)],
            None,
        )?;
        let lines: Vec<Vec<Line>> = us.iter().map(crate::diff::lines).collect();
        let mut files: Vec<TextFile> = vec![];
        let mut file_of = vec![None; us.len()];
        for (i, u) in us.iter().enumerate() {
            if u.whole_file || gitlink(&u.header) {
                continue;
            }
            // a file's hunks are next to each other in the diff, under its one header
            if !(i > 0 && file_of[i - 1].is_some() && us[i - 1].header == u.header) {
                files.push(TextFile::of(u));
            }
            let f = files.len() - 1;
            files[f].units.push(i);
            file_of[i] = Some(f);
        }
        Ok(Build {
            repo,
            zero: "0".repeat(tree.len()),
            base: tree,
            us,
            owned,
            dir,
            index,
            applied: lines.iter().map(|l| vec![false; l.len()]).collect(),
            lines,
            file_of,
            files,
        })
    }

    fn env(&self) -> [(&str, &str); 1] {
        [("GIT_INDEX_FILE", self.index.as_str())]
    }

    fn tree(&self) -> Result<String> {
        Ok(git(self.repo, &["write-tree"], &self.env(), None)?
            .trim()
            .to_string())
    }

    /// Apply what `owner` holds: its whole units with `git apply`, its lines by rewriting their
    /// files, in diff order (a path deleted and created again stays in that order).
    fn step(&mut self, owner: &str) -> Result<()> {
        let (us, owned) = (self.us, self.owned);
        let Some(ix) = owned.units_of(owner) else {
            return Ok(());
        };
        let mut patch = String::new();
        let mut header = "";
        let mut touched: Vec<usize> = vec![];
        for &i in ix {
            let u = &us[i];
            match self.file_of[i] {
                None => {
                    self.write(&std::mem::take(&mut touched))?;
                    if u.header != header {
                        patch.push_str(&u.header);
                        header = u.header.as_str();
                    }
                    if !u.body.is_empty() {
                        patch.push_str(&u.body);
                        patch.push('\n');
                    }
                }
                Some(f) => {
                    self.apply(&std::mem::take(&mut patch))?;
                    header = "";
                    let split = owned.split_of(i);
                    for (j, a) in self.applied[i].iter_mut().enumerate() {
                        if split.is_none_or(|os| os[j] == owner) {
                            *a = true;
                        }
                    }
                    if touched.last() != Some(&f) {
                        touched.push(f);
                    }
                }
            }
        }
        self.apply(&patch)?;
        self.write(&touched)
    }

    /// `git apply` whole units to the scratch index.
    fn apply(&self, patch: &str) -> Result<()> {
        if !patch.is_empty() {
            git(
                self.repo,
                &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
                &self.env(),
                Some(patch),
            )?;
        }
        Ok(())
    }

    /// Write files `fs` to the scratch index as their applied lines make them. Until one of its
    /// lines is applied a file is the base's; from then on it has the wip's path and mode (a
    /// partly deleted file keeps the base's), and a deleted file goes when all its lines are.
    fn write(&self, fs: &[usize]) -> Result<()> {
        let mut gone: Vec<&str> = vec![];
        // (mode, path, temp file with the content)
        let mut put: Vec<(&str, &str, String)> = vec![];
        for &f in fs {
            let file = &self.files[f];
            let applied = file.units.iter().flat_map(|&i| self.applied[i].iter());
            if !applied.clone().any(|&a| a) {
                continue;
            }
            if file.old != file.new && !file.created {
                gone.push(&file.old);
            }
            if file.deleted && applied.clone().all(|&a| a) {
                gone.push(&file.old);
                continue;
            }
            let at = self.dir.path().join(format!("blob{}", put.len()));
            std::fs::write(&at, self.content(f)?)?;
            let at = at.to_str().context("temp dir is not UTF-8")?.to_string();
            match file.deleted {
                true => put.push((&file.old_mode, &file.old, at)),
                false => put.push((&file.new_mode, &file.new, at)),
            }
        }
        if gone.is_empty() && put.is_empty() {
            return Ok(());
        }
        let paths: String = put.iter().map(|(_, _, at)| format!("{at}\n")).collect();
        let ids = match put.is_empty() {
            true => String::new(),
            false => git(
                self.repo,
                &["hash-object", "-w", "--no-filters", "--stdin-paths"],
                &[],
                Some(&paths),
            )?,
        };
        if ids.lines().count() != put.len() {
            bail!(
                "git hash-object gave {} ids for {} files",
                ids.lines().count(),
                put.len()
            );
        }
        let mut info = String::new();
        for p in gone {
            info.push_str(&format!("0 {}\t{p}\0", self.zero));
        }
        for ((mode, p, _), id) in put.iter().zip(ids.lines()) {
            let mode = if mode.is_empty() { "100644" } else { mode };
            info.push_str(&format!("{mode} {id}\t{p}\0"));
        }
        git(
            self.repo,
            &["update-index", "-z", "--index-info"],
            &self.env(),
            Some(&info),
        )?;
        Ok(())
    }

    /// File `f` as its applied lines make it. Outside its hunks: the base's lines. In each hunk's
    /// place: the base lines it removes that are not removed yet, in base order, then the lines
    /// it adds that are applied, in wip order. A line with no newline that is not the file's last
    /// gets one (the base's last line, kept while lines are added after it). With every line
    /// applied this is the wip's file.
    fn content(&self, f: usize) -> Result<Vec<u8>> {
        let file = &self.files[f];
        let base = match file.created {
            true => vec![],
            false => git_bytes(
                self.repo,
                &["cat-file", "blob", &format!("{}:{}", self.base, file.old)],
                &[],
                None,
            )?,
        };
        let old: Vec<&[u8]> = base.split_inclusive(|&c| c == b'\n').collect();
        let mut out: Vec<u8> = Vec::with_capacity(base.len());
        let push = |out: &mut Vec<u8>, l: &[u8]| {
            if out.last().is_some_and(|&c| c != b'\n') {
                out.push(b'\n');
            }
            out.extend_from_slice(l);
        };
        let mut pos = 0;
        for &i in &file.units {
            let u = &self.us[i];
            let (a, k, _, _) = u
                .body
                .split('\n')
                .next()
                .and_then(hunk_range)
                .with_context(|| format!("{}#{}: no hunk header", u.path, u.id))?;
            // where its removed lines start (an insert: after line `a`), 0-based
            let start = match (k, a) {
                (0, a) => a,
                (_, 0) => bail!("{}#{}: removes lines from line 0", u.path, u.id),
                (_, a) => a - 1,
            };
            if start < pos || start + k > old.len() {
                bail!("{}#{}: does not fit the base's {}", u.path, u.id, file.old);
            }
            for l in &old[pos..start] {
                push(&mut out, l);
            }
            for (l, &a) in self.lines[i].iter().zip(&self.applied[i]) {
                if l.added || a {
                    continue;
                }
                let b = old[l.n - 1];
                if String::from_utf8_lossy(b.strip_suffix(b"\n").unwrap_or(b)) != l.text {
                    bail!(
                        "{}: base line {} is not the line the diff removes",
                        file.old,
                        l.n
                    );
                }
                push(&mut out, b);
            }
            for (l, &a) in self.lines[i].iter().zip(&self.applied[i]) {
                if l.added && a {
                    push(&mut out, l.text.as_bytes());
                    if l.eol {
                        out.push(b'\n');
                    }
                }
            }
            pos = start + k;
        }
        for l in &old[pos..] {
            push(&mut out, l);
        }
        Ok(out)
    }
}

/// The owners in the order they are applied: each slice in plan order, then the fridge.
fn order(cut: &Cut) -> Vec<String> {
    cut.slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect()
}

/// `cake slice`: apply each slice then the fridge in order onto `base`; for each write
/// `<out>/<id with / as _>/patch` (that step's diff) and return (owner, tree id after it).
pub fn slice(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    out: &Path,
) -> Result<Vec<(String, String)>> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    slice_with(repo, base, cut, out, &us, &owned)
}

/// The units of `base..wip` and who owns each; every other function here has a `_with` form that
/// takes this, so a verb resolves once. The slices' named selectors are resolved here too.
pub fn resolved(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<(Vec<Unit>, Owned)> {
    let us = units(repo, base, wip)?;
    let cut = crate::selector::attached(cut, repo, base, wip, Some(&us), None)?;
    let owned = resolve(&us, &cut).map_err(|p| {
        anyhow::anyhow!(
            p.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        )
    })?;
    Ok((us, owned))
}

pub fn slice_with(
    repo: &Path,
    base: &str,
    cut: &Cut,
    out: &Path,
    us: &[Unit],
    owned: &Owned,
) -> Result<Vec<(String, String)>> {
    let mut b = Build::new(repo, base, us, owned)?;
    let mut prev = b.tree()?;
    let mut made = Vec::new();
    for o in order(cut) {
        b.step(&o).with_context(|| format!("apply {o}"))?;
        let tree = b.tree()?;
        let patch = git(
            repo,
            &["diff-tree", "-p", "--binary", &prev, &tree],
            &[],
            None,
        )?;
        let dir = out.join(o.replace('/', "_"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("patch"), patch)?;
        std::fs::write(dir.join("tree"), &tree)?;
        prev = tree.clone();
        made.push((o, tree));
    }
    Ok(made)
}

/// The tree of `owners`' lines alone on `base` (applied in the order given): a slice's own tree is
/// its chain's owners, bottom first. For a plan that is one chain it equals the cumulative step tree.
pub fn tree_of_owners(
    repo: &Path,
    base: &str,
    us: &[Unit],
    owned: &impl Ownership,
    owners: &[&str],
) -> Result<String> {
    let mut b = Build::new(repo, base, us, owned)?;
    for o in owners {
        b.step(o).with_context(|| format!("apply {o}"))?;
    }
    b.tree()
}

/// Apply each slice in order, then the fridge, on a scratch index starting at `base`; the result must be
/// wip's tree. Returns the tree id after each owner, in order.
pub fn tree_check(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<()> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    tree_check_with(repo, base, wip, cut, &us, &owned)
}

pub fn tree_check_with(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
) -> Result<()> {
    let mut b = Build::new(repo, base, us, owned)?;
    for o in order(cut) {
        b.step(&o).with_context(|| format!("apply {o}"))?;
    }
    let got = b.tree()?;
    let want = git(repo, &["rev-parse", &format!("{wip}^{{tree}}")], &[], None)?;
    if got.trim() != want.trim() {
        bail!(
            "slices + fridge build tree {} but wip's tree is {}",
            got.trim(),
            want.trim()
        );
    }
    Ok(())
}

/// The tree `base` becomes when every owner EXCEPT `skip` is applied: wip without that owner's
/// lines. Writes nothing but a scratch index; returns the tree id.
pub fn tree_without(
    repo: &Path,
    base: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
    skip: &str,
) -> Result<String> {
    let mut b = Build::new(repo, base, us, owned)?;
    for o in order(cut).iter().filter(|o| *o != skip) {
        b.step(o).with_context(|| format!("apply {o}"))?;
    }
    b.tree()
}
