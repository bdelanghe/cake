//! cake's own vocabulary for version control: ids, changes, ranges, diffs. Nothing here names a
//! library or a command line; a backend implements [`crate::Vcs`] in these terms.

use std::fmt;
use std::ops::Deref;

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub struct $name(String);

        impl $name {
            /// Wrap a full hex id. The backend is what checks that it names something.
            pub fn new(hex: impl Into<String>) -> Self {
                $name(hex.into())
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
            /// The all-zero id: "no object" (a ref that does not exist).
            pub fn zero() -> Self {
                $name("0".repeat(40))
            }
        }
        impl Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }
        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<$name> for String {
            fn from(v: $name) -> String {
                v.0
            }
        }
        impl PartialEq<str> for $name {
            fn eq(&self, o: &str) -> bool {
                self.0 == o
            }
        }
        impl PartialEq<&str> for $name {
            fn eq(&self, o: &&str) -> bool {
                self.0 == *o
            }
        }
        impl PartialEq<String> for $name {
            fn eq(&self, o: &String) -> bool {
                &self.0 == o
            }
        }
    };
}

id_type!(
    /// The id of a commit.
    CommitId
);
id_type!(
    /// The id of a tree (a directory snapshot).
    TreeId
);
id_type!(
    /// The id of a file's content.
    BlobId
);
id_type!(
    /// The id of whatever object sits at a path: a file's content, a directory's tree.
    ObjectId
);
id_type!(
    /// A content fingerprint of a change that ignores where it sits in history.
    PatchId
);

/// Seconds since the epoch and the zone the writer was in, in minutes east of UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timestamp {
    pub secs: i64,
    pub offset_minutes: i32,
}

/// Who, and when.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Signature {
    pub name: String,
    pub email: String,
    pub when: Timestamp,
}

/// A commit: its parents, its tree, who wrote and who committed it, and the message exactly as stored.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Change {
    pub id: CommitId,
    pub parents: Vec<CommitId>,
    pub tree: TreeId,
    pub author: Signature,
    pub committer: Signature,
    pub message: Vec<u8>,
}

impl Change {
    /// The message as text (bytes that are not UTF-8 become U+FFFD).
    pub fn message_text(&self) -> String {
        String::from_utf8_lossy(&self.message).into_owned()
    }

    /// The subject: the first paragraph of the message with its lines joined by spaces.
    pub fn subject(&self) -> String {
        let text = self.message_text();
        let mut out: Vec<&str> = vec![];
        for l in text.lines() {
            if l.trim().is_empty() {
                if out.is_empty() {
                    continue;
                }
                break;
            }
            out.push(l.trim());
        }
        out.join(" ")
    }
}

/// The commits reachable from `include` and not from `exclude` (and, when `exclude_remote_refs`,
/// not from any remote-tracking ref). Each entry is a ref name, an id, or one of those followed by
/// `^` or `~n`.
#[derive(Clone, Default, Debug)]
pub struct Range {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub exclude_remote_refs: bool,
}

impl Range {
    /// `from..to`: what `to` has that `from` lacks.
    pub fn between(from: &str, to: &str) -> Range {
        Range {
            include: vec![to.into()],
            exclude: vec![from.into()],
            exclude_remote_refs: false,
        }
    }
    /// Everything reachable from `tip`.
    pub fn up_to(tip: &str) -> Range {
        Range {
            include: vec![tip.into()],
            ..Default::default()
        }
    }
    /// What `tip` has that no remote-tracking ref has.
    pub fn local_only(tip: &str) -> Range {
        Range {
            include: vec![tip.into()],
            exclude: vec![],
            exclude_remote_refs: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Order {
    /// Newest commit first (by committer date).
    #[default]
    Newest,
    /// Newest first, but no parent before every child it has in the range.
    Topological,
    /// The reverse of `Newest`: oldest first.
    Oldest,
    /// The reverse of `Topological`: parents first.
    TopologicalOldest,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Merges {
    #[default]
    Include,
    /// Only commits with two or more parents.
    Only,
    /// Only commits with at most one parent.
    Exclude,
}

/// A walk over history: which commits, in which order.
#[derive(Clone, Debug, Default)]
pub struct Walk {
    pub range: Range,
    pub order: Order,
    pub merges: Merges,
    /// Follow only the first parent of each commit.
    pub first_parent: bool,
    pub limit: Option<usize>,
}

impl Walk {
    pub fn new(range: Range) -> Walk {
        Walk {
            range,
            ..Default::default()
        }
    }
    pub fn order(mut self, o: Order) -> Walk {
        self.order = o;
        self
    }
    pub fn merges(mut self, m: Merges) -> Walk {
        self.merges = m;
        self
    }
    pub fn first_parent(mut self) -> Walk {
        self.first_parent = true;
        self
    }
    pub fn limit(mut self, n: usize) -> Walk {
        self.limit = Some(n);
        self
    }
}

/// What happened to a path between two trees.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    /// A file became a symlink, or the reverse.
    TypeChanged,
}

impl ChangeKind {
    /// The one-letter code reports have always used: A M D R C T.
    pub fn letter(self) -> char {
        match self {
            ChangeKind::Added => 'A',
            ChangeKind::Modified => 'M',
            ChangeKind::Deleted => 'D',
            ChangeKind::Renamed => 'R',
            ChangeKind::Copied => 'C',
            ChangeKind::TypeChanged => 'T',
        }
    }
}

/// One path of a tree-to-tree comparison.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PathChange {
    pub kind: ChangeKind,
    pub path: String,
    /// The path before, for a rename or a copy.
    pub old_path: Option<String>,
}

/// How many lines a file gained and lost; `None` for both when the file is binary.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileStat {
    pub path: String,
    pub added: Option<u64>,
    pub deleted: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    /// The "no newline at end of file" marker that follows a line.
    NoNewline,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiffLine {
    pub kind: LineKind,
    /// The line without its line break.
    pub text: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

/// One file of a comparison, with its hunks (none for a binary file or a mode-only change).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileDiff {
    pub path: String,
    pub kind: ChangeKind,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
}

/// A change as a unified patch: what a reader can re-apply. The bytes are as the backend wrote
/// them; paths and lines in them may be any bytes.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Patch(pub Vec<u8>);

impl Patch {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What a comparison looks at.
#[derive(Clone, Copy, Debug)]
pub struct DiffOptions {
    /// Lines of context around each hunk.
    pub context: u32,
    /// Detect renames (a renamed file is one change, not a delete and an add).
    pub renames: bool,
    /// Carry binary files' content, so the patch can be applied.
    pub binary: bool,
}

/// The compare-and-swap a ref update insists on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expect {
    /// Whatever the ref is now.
    Any,
    /// The ref must not exist.
    Missing,
    /// The ref must be at this commit.
    At(CommitId),
}

/// One change to a tree.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TreeEdit {
    /// Put the content `id` at `path` with the file mode `mode` (such as `100644`).
    Set { path: String, mode: String, id: ObjectId },
    /// Take `path` out.
    Remove(String),
}

/// A worktree of a repository.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Worktree {
    pub path: String,
    pub head: String,
    /// The branch it has checked out (short name), `None` when detached.
    pub branch: Option<String>,
    pub prunable: bool,
}

/// One path `git status` would list for a worktree.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StatusEntry {
    /// Index state and worktree state, one character each (`?` `?` for an untracked path).
    pub index: char,
    pub worktree: char,
    pub path: String,
}

impl StatusEntry {
    pub fn untracked(&self) -> bool {
        self.index == '?' && self.worktree == '?'
    }
}

/// One side of a conflicted path: the file mode and the content.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub mode: String,
    pub id: ObjectId,
}

/// A path two trees changed in ways that do not combine, with each side as it was.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct MergeConflict {
    pub path: String,
    pub base: Option<Entry>,
    pub ours: Option<Entry>,
    pub theirs: Option<Entry>,
}

/// A three-way merge of two commits: the tree it makes (with conflict markers where it conflicts)
/// and each conflicted path.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Merge {
    pub tree: TreeId,
    pub conflicts: Vec<MergeConflict>,
}

/// How replaying commits onto another base ended.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Replay {
    /// All replayed; the worktree is at this commit.
    Done(CommitId),
    /// Stopped at a conflict; the replay was abandoned and the worktree put back.
    Conflicted {
        /// The commit that did not apply.
        stopped_at: Option<CommitId>,
        /// The conflicted paths.
        paths: Vec<String>,
        /// The last line of what the backend said.
        detail: String,
    },
}

/// What a remote-tracking update should do.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RefSpec {
    /// The ref on the remote.
    pub src: String,
    /// The ref to write here.
    pub dst: String,
    /// Replace `dst` even when that is not a fast-forward.
    pub force: bool,
}

/// What a push insists on before it moves the remote ref.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Lease {
    /// The remote ref must not exist.
    Absent,
    /// The remote ref must be at this commit.
    At(CommitId),
}

/// A scratch index: a staging area apart from every checkout, holding a tree while patches are
/// applied to it. Removed when dropped. Created by [`crate::Vcs::scratch_index`].
#[derive(Debug)]
pub struct ScratchIndex {
    pub(crate) dir: tempfile::TempDir,
}

impl ScratchIndex {
    pub(crate) fn file(&self) -> std::path::PathBuf {
        self.dir.path().join("index")
    }
}

/// Why an operation did not happen.
#[derive(Debug)]
pub enum VcsError {
    /// A name, id or path that does not exist (or is not of the kind asked for).
    NotFound(String),
    /// A ref was not where the update expected it, or exists when it must not.
    RefMoved(String),
    /// A request the backend refuses (a malformed name, an empty identity).
    Invalid(String),
    /// Anything else the backend reported.
    Failed(String),
}

impl fmt::Display for VcsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VcsError::NotFound(m) => write!(f, "not found: {m}"),
            VcsError::RefMoved(m) => write!(f, "ref moved: {m}"),
            VcsError::Invalid(m) => write!(f, "invalid: {m}"),
            VcsError::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for VcsError {}

pub type Result<T> = std::result::Result<T, VcsError>;
