# Git without the binary: the port, slice 1

Owner's order: cake does not shell out to the `git` binary; it uses a git library, behind cake's own
abstraction. This document is the inventory of every place cake ran git, the choice of library and
why, the abstraction boundary, what slice 1 moved, what still runs the binary and where, and the
order of the slices that finish the job.

Slice 1 (this branch): a new crate `cake-git` owns every git operation behind the `Vcs` trait.
Groups (a) reads and (b) writes are libgit2 calls. Groups (c), (d), (e) still run the binary, but
only inside one file, `crates/cake-git/src/legacy.rs`, through one spawn, `legacy_git`. After this
slice that is the only `Command::new("git")` in non-test code.

## 1. Inventory

Counted on `origin/main` at 22ba2d8 by reading, not by grepping for subcommand names. A grep of the
quoted subcommand names finds about 185 strings, but a third of them are JSON field names, test
names and prose ("status", "commit", "remote", "branch", "add"). The code spawns git at about **145
call sites** in 13 non-test files, through 5 spawn helpers (`tree::git`, `stand::run_env`, a closure
in `main.rs`, a closure in `approvers.rs`, a `Command` in `ui.rs`) plus 2 in `watch.rs`/`signed.rs`
(`run(dir, "git", ...)`) and 1 in `jj-verbs`. The repository is smaller than the brief's estimate
(about 20,700 lines under `crates/*/src` is true only counting the 10,400-line generated
`cake-gh/src/generated.rs`); the real surface is `cake-core/src/stand.rs` (about 80 sites) and
`cake-core/src/tree.rs` (about 22).

Format: `file:line` (on origin/main) of the function's first call, with the number of calls in it,
the git subcommand and flags, what the caller needs back, and what replaces it.

### (a) read-only object and ref reads: all ported

| Where | git | The caller needs | Now |
|---|---|---|---|
| tree.rs:50 `rev` | `rev-parse X^{commit}` | commit id | `resolve_commit` |
| tree.rs:58 `is_ancestor`, sync.rs:139 `rebased`, stand.rs:287 | `merge-base --is-ancestor A B` | bool | `is_ancestor` |
| tree.rs:63 `tree_of`, stand.rs:992, 1973, 2192 (x3), tree.rs:420 | `rev-parse [--verify -q] X^{tree}` | tree id or none | `resolve_tree` |
| tree.rs:82 `reparent_onto` | `rev-list --parents -n1 H` | the parent | `change().parents` |
| tree.rs:113 (x6, one closure) | `log -1 --format=%an/%ae/%aI/%cn/%ce/%cI H` | author, committer, dates | `change().author/committer` (typed `Signature`, no date text) |
| tree.rs:134 | `cat-file commit H` | the message after the header | `change().message` |
| tree.rs:156 `conflict_markers` | `diff -U0 --no-color --no-ext-diff A B -- . :(exclude)*.md` | added lines per path | `file_diffs(.., context 0, renames)`; the caller filters `.md` and reads typed hunks |
| tree.rs:194 `units` | `diff -U0 --no-color --no-ext-diff --binary base wip` | the patch text, parsed into units | `patch(DiffOptions{context 0, renames, binary})` (see 5) |
| tree.rs:236 `slice_with` | `diff-tree -p --binary prev tree` | the step patch, written to disk | `patch(context 3, no renames, binary)` |
| derive.rs:58 `numstat` | `diff --no-renames --numstat A B` | per-file counts, `-` for binary | `file_stats` (`Option<u64>`) |
| derive.rs:80 `added_tests` | `diff --no-renames -U0 A B` | added lines, in order | `file_diffs` (typed hunks and lines) |
| derive.rs:118 `commits` (x3) | `rev-list --reverse B..W`; `log -1 --format=%B`; `diff-tree --no-commit-id --name-only -r --root` | commits oldest first, message, files | `walk(Oldest)`, `change`, `changed_paths` |
| sync.rs:35 `blob`, stand.rs:1356 `rev_opt_any` | `rev-parse --verify -q T:path` | the id at a path | `id_at` |
| sync.rs:46 `changed` | `diff --name-only -z --no-renames A B` | changed paths | `path_changes` |
| sync.rs:123 `reverses` | `diff --binary --no-renames A B -- paths` | a patch to test | `patch_for` |
| bake.rs:70 | `log -1 --format=%an%x00... --date=raw W` | who and when | `change` |
| bake.rs:182 | `rev-parse --verify -q refs/heads/B` | where the branch is | `resolve_commit` |
| cargo.rs:49 `extract` | `archive --format=tar -o f T` then `tar -x` | the tree on disk | `export_tree` (no tar) |
| cargo.rs:103 (x2), :116, :134 | `rev-parse`, `show T:Cargo.toml`, `show W:Cargo.lock` | tree ids, file text | `resolve_tree`, `read_text_at` |
| deps.rs:221 | `grep -q -w -F -e NAME base` per name | does the base mention the word | `words_in` (one scan for all names) |
| deps.rs:277, :292 | `show W:p`, `show B:p` | file text | `read_text_at` |
| stand.rs:278 `rev_opt` | `rev-parse --verify -q X^{commit}` | commit or none | `resolve_commit` |
| stand.rs:310 `count` | `rev-list --count ...` | a number | `count(Walk)` |
| stand.rs:315 `pair` | `rev-list --left-right --count X...S` | (ahead, behind) | `ahead_behind` |
| stand.rs:339 `patch_ids` | `rev-list --no-merges R`; `log -p ... --binary --format=%H R`; `patch-id --verbatim` | patch-id per commit | `patch_ids` (see 5) |
| stand.rs:382 `metas` | `log --no-merges --name-only --no-renames --format=%x01%H%x02%s R` | sha, subject, paths | `walk` + `change().subject()` + `changed_paths` |
| stand.rs:415 `subject_of`, :1086 `commit_with`, :1420, 1466, 2717, 2729 | `log -1 --format=%s / %B / identity C` | subject, message, identity | `change` |
| stand.rs:429 `classify` (x2) | `rev-list --reverse --topo-order R`; `rev-list --merges R` | commits, merges | `walk(TopologicalOldest)`, `walk(Merges::Only)` |
| stand.rs:571 `strays` | `for-each-ref --format=%(refname:short) %(objectname) refs/heads`; `rev-list --count T --not --remotes` | local branches, commits no remote has | `branches`, `count(Range::local_only)` |
| stand.rs:629 `plan_text` | `show REF:plan` | file text | `read_text_at` |
| stand.rs:665 `resolve_stand` | `symbolic-ref -q --short refs/remotes/R/HEAD` | the default branch | `symbolic_target` |
| stand.rs:864, 874 (x9) `rebase_plan`; 1178; 1255 (x2); 1335 `carried_by`; 1400 (x4) | `rev-list [--reverse] [--topo-order] [--first-parent] [--merges] [--parents -n1] [-n N] A --not B`, `log -n 40 --format=%s` | ids, counts, subjects | `walk`, `count`, `change` |
| stand.rs:1362 `has_markers`, :819 `is_binary_blob` | `cat-file blob OID` | file content | `read_blob`, `is_binary` |
| stand.rs:1544 `verify_side`, :1977 `content_missing` | `diff-tree -z -r --name-only --no-renames A B` | changed paths | `path_changes` |
| stand.rs:1629 `report` | `check-ref-format --branch W`; `symbolic-ref -q --short HEAD`; `rev-parse --show-toplevel` | valid, current branch, top | `is_branch_name`, `current_branch`, `top_level` |
| stand.rs:1948 `rebasing_branch` | `rev-parse --git-path rebase-merge/head-name` | the branch being rebased | `rebasing_branch` |
| stand.rs:2586 `overwrite_clashes` (x3) | `diff -z --name-only --no-renames --diff-filter=AT`; `cat-file -e R:p`; `ls-tree -r -z --name-only R -- p` | added paths, exists, files under | `path_changes` (filtered), `exists_at`, `files_under` |
| stand.rs:2662 `mode_at` | `ls-tree -z T -- p` | the file mode | `mode_at` |
| approvers.rs:655 `changes` (x4) | `cat-file -e S^{commit}`; `diff -M --name-status -z B H`; `show S:p` | changes with renames, file text | `resolve_commit`, `path_changes(renames)`, `read_text_at` |
| ui.rs:157 `rev`, signed.rs:107 `check_base` | `rev-parse -q --verify X^{commit}` | commit or none | `resolve_commit` |
| jj-verbs/lib.rs:52 `open` | `rev-parse --git-common-dir` | the shared git dir | `common_dir` |

### (b) ref and object writes: all ported

| Where | git | The caller needs | Now |
|---|---|---|---|
| bake.rs:165 | `commit-tree --no-gpg-sign T -p P -F -` with six `GIT_*` identity variables | the commit, byte-identical for the same inputs | `commit_tree(tree, parents, author, committer, message)` |
| tree.rs:136 `reparent_onto`, stand.rs:1086 `commit_with` | `commit-tree` with identity from `log` | same | `commit_tree` with the source commit's own `Signature`s |
| bake.rs:220 `apply` | `update-ref refs/heads/B C` | branch moved | `update_ref(.., Expect::Any)` |
| stand.rs:2037 `apply` (x15) | `update-ref [-m MSG] REF NEW [OLD]` (OLD = a commit: compare-and-swap; OLD = 40 zeros: create-only; NEW = 40 zeros: delete) | CAS, create-only, rollback | `update_ref(.., Expect::{Any,Missing,At})`, `delete_ref` |
| stand.rs:2685 `restack` (x10) | `update-ref` x3, `read-tree`, `update-index --add --cacheinfo`/`--force-remove`, `write-tree` | a tree with decisions replayed, refs moved with CAS | `edit_tree(TreeEdit::{Set,Remove})`, `update_ref` |
| cargo.rs:116 `derive` | `read-tree T`, `hash-object -w F`, `update-index --add --cacheinfo 100644,..`, `write-tree` | the tree with two files replaced | `tree_with_files` (`write_blob` + `edit_tree`) |
| tree.rs:221, 266, 296, 335 | `read-tree B` and `write-tree` on a scratch `GIT_INDEX_FILE` | the tree after each step | `scratch_index`, `scratch_tree` (the apply between them is (c)) |
| sync.rs:127 | `read-tree T` on a scratch index | a scratch index for the reverse-apply check | `scratch_index` |

### (c) index and working-tree operations: still the binary, behind `Vcs`

| Where | git | Now behind |
|---|---|---|
| tree.rs:219 `apply`, sync.rs:130 `reverses` | `apply --cached --unidiff-zero --binary -`; `apply --cached --check -R` on a scratch index | `index_apply`, `index_unapplies` |
| stand.rs:540 `dirty` | `status --porcelain=v1 -z --untracked-files=normal` | `dirty` (typed `StatusEntry`) |
| stand.rs:510 `worktrees` | `worktree list --porcelain -z` | `worktrees` |
| stand.rs:704, 728 `Scratch` | `-c core.hooksPath=/dev/null worktree add --detach --quiet P AT`; `worktree remove --force P` | `worktree_add`, `worktree_remove` |
| stand.rs:2182 `apply` | `reset --hard --quiet NEW` in the holder | `reset_hard` |

### (d) history rewriting: still the binary, behind `Vcs`

| Where | git | Now behind |
|---|---|---|
| stand.rs:864 `rebase_plan` | `var GIT_COMMITTER_IDENT`; `-c ... rebase --no-autosquash STAND` with `GIT_EDITOR=true`; `rev-parse -q --verify REBASE_HEAD`; `diff -z --name-only --diff-filter=U`; `rebase --abort`; `rev-parse HEAD` | `replay` (one typed outcome: `Done(commit)` or `Conflicted{stopped_at, paths, detail}`) |
| stand.rs:736 `merge_tree_sides` | `merge-tree --write-tree -z --no-messages A B` | `merge` (tree plus typed `MergeConflict`s with each side's mode and id) |
| tree.rs:95 `reparent_onto` | `merge-tree --write-tree --no-messages --merge-base=P ONTO HEAD` | `merge_over` |
| stand.rs:1629 `report` | `cherry L R` | `cherry` |

### (e) network: still the binary, behind `Vcs`

| Where | git | Now behind |
|---|---|---|
| main.rs:302 `restack_after` | `fetch -q REMOTE +refs/heads/B:refs/remotes/REMOTE/B ...`; `push -q --force-with-lease=refs/heads/B:SHA REMOTE NEW:refs/heads/B` | `fetch(specs)`, `push_leased(.., Lease::At)` |
| main.rs:1430 `stand --fetch` | `fetch --quiet -- REMOTE` | `fetch_all` |
| watch.rs:108, 127 | `fetch -q origin B`; `rev-parse FETCH_HEAD` | `fetch_branch` |
| watch.rs:198, signed.rs:241 | `ls-remote origin refs/heads/B`; `push [-q] --force-with-lease=B:LEASE origin refs/heads/B:refs/heads/B` | `remote_ref`, `push_leased(.., Lease::{Absent,At})` |

The two `watch.rs`/`signed.rs` pushes used the short branch name in `--force-with-lease=B:X`; they
now use the full ref (`refs/heads/B`), which is what `main.rs` always used and what the remote
means by it.

### Not git, left alone

`cargo metadata`, `sh -c <gate>`, `tar` (gone: `export_tree` replaced it), `gh`, `chitin`, the `cake`
binary itself (`watch`, `signed`, `ui`, `main` run it).

### Tests that still use the binary (fixtures and oracles)

Not ported in this slice, by instruction: `crates/cake/tests/{cake,stand,sync,watch,signed,ui}.rs`
(about 340 `git(...)` fixture calls), `crates/cake-core/tests/{bake,commute,derive,deps,reparent}.rs`,
`crates/jj-verbs/tests/{hunks_tree,hunks_rewrite}.rs`. `crates/cake-git/tests/vcs.rs` builds every
repository through libgit2 and runs the binary in two ways only: as an oracle (the library's answer
is compared with what `git rev-list`, `git diff`, `git commit-tree`, `git for-each-ref`, `git grep`
... say) and to set up the second repository or the bare remote that the group (c)/(d)/(e) tests
need.

## 2. The library

**`git2` (libgit2), one library.** Pinned `=0.20.4` (libgit2 1.9.7), `default-features = false`
(no https or ssh transport yet; they arrive with slice (e)).

Checked against the crates' own source (the registry copies, not memory):

- **What cake needs and git2 has.** `Repository::rebase`, `merge_trees`, `apply`
  (`ApplyLocation::Index`), `worktree`, `graph_ahead_behind`, `Revwalk` with
  `simplify_first_parent`, `hide`, topological and time sorts, `Diff` with `show_binary`,
  `context_lines`, `find_similar`, `Patch::line_stats`, `Index::open/read_tree/write_tree_to`,
  `reference_matching` (atomic compare-and-swap of a ref), `Reference::delete` (refused if the ref
  moved), and, for the network slice, `push_negotiation`
  (cancels the push before anything is sent when the callback errors; its `PushUpdate` carries the
  remote's advertised old id and the new id, which is exactly what `--force-with-lease` compares).
- **gix is in the lockfile (0.88, from jj-lib) but is not enough, and two libraries are not
  justified.** The gix crates jj-lib pulls in are the object, ref, diff, index and worktree
  crates; there is no merge crate and no status crate in the lockfile, and gix has no rebase, no
  apply and no push at all. Adding more gix features to get partial merge would still leave rebase, apply and
  authenticated push to another library. One library that covers all five groups is simpler to
  review, pin and reason about than gix for (a)/(b) and git2 for the rest.
- **jj-lib does not remove the binary.** `jj-lib-0.46.0/src/git_subprocess.rs:103` runs
  `Command::new(executable_path)` for fetch and push. So jj-lib is no help for group (e), and its
  own git store is a separate (second) backend for the trait, not the implementation.
- **What libgit2 does not do identically to git, found by testing it against the binary** (the
  tests are in `crates/cake-git/tests/vcs.rs`): it writes `---`/`+++` lines for an empty added or
  deleted file that git leaves out; it writes a file-became-symlink as add-then-delete where git
  writes delete-then-add; its binary patch payload is deflated at a different zlib level than
  git's; and its first-parent walk hides only along first parents, where git hides everything the
  excluded commits reach (the stand's `restack` test caught that: a side ref's chain was refused as
  "amended or replaced"), so `walk(first_parent)` computes the hidden set itself. The first two are
  corrected in `print_patch`, so text patches are byte-identical to
  `git diff` on every fixture (text, add, delete, mode change, CRLF, no-newline, empty file, pure
  rename, rename with edit, type change). The third cannot be, so a patch that carries binary
  content is still written by git (see 5, and the legacy `patch` functions).

`nix`: `Cargo.lock` gained `git2`, `libgit2-sys` (which vendors libgit2's C source and builds it
with the C compiler `buildRustPackage` already has), `libz-sys`, `url` and their dependencies, and
the new workspace member `cake-git`. `flake.nix` reads `Cargo.lock` with `cargoLock.lockFile`, so no
vendor hash needed updating; `nix develop` evaluated and fetched the vendored crates for the new
lockfile (every crate is from crates.io, so no `outputHashes`). A full `nix build` was not run
here (it would rebuild the world on this machine); the dev shell and `cargo` with the same lockfile
did build and pass.

## 3. The abstraction boundary

- **`cake-git` owns the trait.** `Vcs` is cake's own interface to a repository, in cake's own
  types: `CommitId`, `TreeId`, `BlobId`, `ObjectId`, `PatchId`, `Change` (a commit with parents,
  tree, `Signature`s and message), `Range` and `Walk` (what to walk, in what order), `PathChange`,
  `FileStat`, `FileDiff`/`Hunk`/`DiffLine`, `Patch` (a unified patch as bytes), `Expect` (the
  compare-and-swap a ref update insists on), `TreeEdit`, `ScratchIndex`, `Worktree`, `StatusEntry`,
  `Merge`/`MergeConflict`, `Replay`, `RefSpec`, `Lease`, and `VcsError`.
- **What crosses it.** Only those types. No method takes an argument list and none returns a
  tool's text. No `git2` type appears in a signature or in any crate but `cake-git`. The one git
  notion that remains in the vocabulary is the revision expression: methods that take `rev: &str`
  accept a ref name, an id, or either followed by `^` or `~n`; any backend that has refs and commits
  can honour that. `Patch` is a unified diff, the interchange `cake-core::diff::parse` has always
  read; it is cake's format, not a tool's.
- **Callers take the trait.** `cake-core` (`tree`, `lock`, `bake`, `derive`, `sync`, `cargo`,
  `deps`, `stand`), `cake` (`main`, `approvers`, `watch`, `signed`, `ui`) and `jj-verbs`
  (`Jj::open`) take `&dyn Vcs` (or open a `LibgitVcs` at the edge). `stand::Opts` carries
  `vcs: &dyn Vcs` next to the path it needs for reading the plan file. `LibgitVcs::at(path)` opens
  lazily, so a verb that never reads the repository never needs one.
- **The implementation.** `LibgitVcs` in `crates/cake-git/src/libgit.rs`, and `legacy.rs` for
  what the library does not yet do. The legacy functions are methods of the same trait with typed
  inputs and outputs, so callers already depend only on the trait.
- **A second backend** (jj-lib's native store, or an in-memory repository for tests) implements
  `Vcs` and nothing else changes: `cake-core` and `cake` never name `LibgitVcs` except at the
  edge (`main.rs` constructs it once; `watch`, `signed`, `ui` construct one per clone directory).
  `jj-verbs` already speaks to jj-lib on its own side and would become the natural home of a
  `JjVcs`. Two things a second backend must supply that are easy to miss: `ScratchIndex` (today a
  temp directory with an index file; a backend is free to make it whatever it likes, because only
  the backend that made it touches it) and the revision expressions above. Not built now.

## 4. What remains behind `legacy_git`, by group

`crates/cake-git/src/legacy.rs` has 24 spawns in 18 functions, behind one `Command::new("git")`
(line 36). By group:

- (a) 1 residual read, 2 functions (`patch`, `patch_for`): a patch that carries binary content.
- (c) 7 functions: `index_apply`, `index_unapplies`, `worktrees`, `dirty`, `worktree_add`,
  `worktree_remove`, `reset_hard`.
- (d) 4 functions: `replay` (6 spawns: `var`, `rebase`, `rev-parse`, `diff`, `rebase --abort`),
  `merge`, `merge_over`, `cherry`.
- (e) 5 functions: `fetch`, `fetch_all`, `fetch_branch`, `remote_ref`, `push_leased`.

Before: about 145 call sites, 8 spawn helpers. After: 0 outside `cake-git`. Every group (a) and (b)
site above (about 120 call sites, from the tables) is a typed `Vcs` call answered by libgit2, bar
the residual binary patch; the 24 spawns that remain are in the one file, each behind a typed
method.

## 5. Behaviour I could not prove identical

All of these are covered by a test or a decision; none is silently different.

1. **Patch text with binary content.** Not ported: git writes it (legacy `patch`, `patch_for`),
   because libgit2's deflate bytes differ and a whole-file unit's id is a hash of that text, so
   regenerating it would rename every binary unit in every plan. Text, add, delete, mode, rename and
   type-change patches are byte-identical to `git diff` (tested). Removing this residual needs the
   unit id to stop hashing the payload, a change to ids that is a decision for the owner.
2. **Commit order for equal commit times.** `walk` is libgit2's revwalk (time sort, or topological
   sort, then reversed for the oldest-first forms). It agrees with `git rev-list`,
   `--topo-order`, `--reverse`, `--first-parent`, `--merges`, `--no-merges`, `-n`, `A..B`,
   `B --not A C` on a history with two merges, a diamond, and two commits with the same timestamp
   (tested). It is not proven for every possible history: git's tie-breaking among equal
   timestamps is an algorithm, not a promise. Callers that depend on order (`classify`, the replay
   list) show it to the user; they do not use it for correctness.
3. **Patch-ids.** Computed by cake (a port of `git patch-id --verbatim`, the stable form, over
   libgit2's patch text, hashed with SHA-256), not by git. The ids differ from git's numbers; they
   are only compared with each other and never shown, and the semantics (whitespace is part of the
   change; merges skipped; per-file hashes summed so file order does not matter) are tested.
   `cherry` stays on git (whitespace-insensitive) because the old code used it that way.
4. **`git diff` read the user's diff configuration; libgit2 does not.** `diff.algorithm`,
   `diff.renames`, `diff.noprefix`, `diff.mnemonicPrefix`, colour and external diff drivers no longer
   change what cake sees. That is deterministic where it was ambient. The residual binary path now
   passes `--src-prefix=a/ --dst-prefix=b/` explicitly for the same reason.
5. **Repository discovery.** `git -C dir` honoured `GIT_DIR` and `GIT_WORK_TREE`; `Repository::discover`
   does not. Nothing in cake sets them, but a caller inside a git hook would have seen the difference.
6. **`export_tree` vs `git archive | tar -x`.** Same files, executable bit and symlinks; libgit2 does
   not apply `export-ignore` or `export-subst` attributes, and file modes are 0644/0755 regardless
   of umask. A repository that marks files `export-ignore` would have had them omitted from a slice's
   build tree before; they are now present.
7. **`commit_tree` stores the message bytes as given.** `git commit-tree` transcodes a message that
   is not valid UTF-8 (and warns). Every caller hands over text (`String`, from lossy decoding as
   before), so no caller can see the difference; the method's contract says so.
8. **Errors.** A missing ref, commit or tree is `VcsError::NotFound`; a compare-and-swap that lost is
   `VcsError::RefMoved`. The messages are no longer git's `fatal:` text; the same conditions fail in
   the same places, and the stand's "changed since the report" refusal is still produced by any
   failed update, as before.
9. **Reflog identity.** `update_ref` writes the reflog with the repository's configured identity
   (libgit2 falls back to `unknown` where git would use the host's); the log line (`cake stand`) is
   the same.
10. **Ref name rules.** `is_branch_name` is libgit2's `Branch::name_is_valid`; `git check-ref-format
    --branch` is the old rule. The test compares the two over a list of names (including `@{-1}`,
    leading `-`, `..`, `.lock`, spaces, control characters, a trailing `/`).
11. **Hooks.** `git update-ref` ran the repository's `reference-transaction` hook on every ref
    update; libgit2 runs no hooks, so cake's own ref writes no longer trigger it. (cake never
    relied on a hook; one test did, to simulate a racing writer, and now says that directly: see
    `a_wip_that_moves_between_report_and_apply_is_a_plain_refusal_and_loses_nothing`, which runs
    the stand in-process over a `Vcs` that delegates to `LibgitVcs` and commits on the wip the
    moment the backup branch appears. That test is the abstraction paying for itself.) The group
    (c)/(d) operations still run git, hooks included, except where the code already disabled them
    (`core.hooksPath=/dev/null`).
12. **Non-UTF-8 paths** come back lossily (U+FFFD), exactly as `String::from_utf8_lossy` over git's
    `-z` output did, and so cannot be used to address the same path again. A path that is not UTF-8
    could never round-trip before either.
13. **`words_in`** replaces one `git grep -q -w -F` per name with one scan of the tree; for a name made
    of letters, digits and `_` (all the callers pass) a whole-word match is a token match (tested
    against the binary, including binary files, which `git grep -q` also counts).

## 6. Group (e), designed now and not built

- **`--force-with-lease`, exactly.** `push_leased(remote, src, dst, lease)` must refuse, sending
  nothing, unless the remote ref `dst` still equals `lease` (`Lease::At(id)`) or does not exist
  (`Lease::Absent`). With libgit2: `RemoteCallbacks::push_negotiation` receives, before any pack is
  sent, the list of updates with the remote's advertised old id (`PushUpdate::src`) and the new id;
  the callback compares the advertised old id of `dst` with the lease and returns an error on any
  mismatch (the push is then cancelled), also on a missing or unparseable advertisement: it fails
  closed. `push_update_reference` then reports the server's own per-ref refusal (the race between
  the advertisement and the update), which is also an error. A test against a local bare remote
  covers: lease matches, lease stale, lease `Absent` on a new ref and on an existing one, a remote
  that moves between advertisement and update, and a non-fast-forward with the right lease (which
  must go through). The slice-1 test `remotes_fetch_lease_and_push` already pins those outcomes for
  the binary; the library must satisfy the same test unchanged.
- **No credentials, at all.** cake holds none ("no auth for cake"; credentials live in the proxy).
  There is no `RemoteCallbacks::credentials` callback that reads a secret, no `GH_TOKEN` or
  `GITHUB_TOKEN`, and nothing put in a URL, a log line or a child's environment. The remote URL is
  whatever is configured (the cake-owned host store reached over the tailnet, or the proxy in front
  of the forge); transport authentication is the network's. If the remote demands credentials the
  operation fails with an error that names the remote and says it asked for credentials cake does
  not have; it never prompts. Which transports `git2` needs follows from that: a tailnet or proxy
  URL in plain `http`/`git`/`file` form needs none of libgit2's TLS, so the `https` feature (and
  its nix cost) is only wanted if the configured URL is `https`. Decide when the slice starts.

## 7. Order of the remaining slices

1. **(d) first, `merge`/`merge_over`, then `cherry`**: `Repository::merge_trees` with the base given
   gives the same tree for a clean merge; conflicts come back as an index with stages, which is the
   `MergeConflict` shape already in the trait. `cherry` becomes `patch_ids` plus the existing
   whitespace-insensitive mode (a flag on the port in `patchid.rs`). These have no side effects, so
   differential tests against the binary are exact.
2. **(c) `index_apply`, `index_unapplies`, then `worktrees`/`dirty`/`worktree_add/remove`/`reset_hard`:**
   The unit patches here are `-U0` with hand-renumbered hunk headers (`patch_at`), applied with
   `--unidiff-zero`; whether `Repository::apply` to an index accepts a zero-context patch and the
   renumbering the way `git apply` does is **not established** (nothing in this slice tried it), so
   the first step is a differential test of that one question. If it does not, apply the hunks
   directly over blob content with a small applier. This is the one place needing real design, and
   `tree.rs`'s whole slicing loop sits on it, so it goes first in (c). Worktree add/list/remove and `reset --hard` are
   `Repository::worktree`, `Worktree::open`, `checkout_tree` with `force`; `status` is
   `Repository::statuses`. `dirty` has to keep `--untracked-files=normal` (untracked directories
   listed as the directory, not their files).
3. **(d) `replay`** (the rebase) on `Repository::rebase`: it runs the stand's whole proof, so it
   goes after (c), when a scratch worktree is already libgit2's, and with the committer fallback
   (`cake stand <cake@localhost>`) as an explicit parameter instead of an environment probe.
4. **(e)** last: it may add a TLS dependency, and its contract (section 6) is the
   strictest. Fetch first (read-only), then `remote_ref`, then `push_leased`.
5. **(a) residual**, whenever the unit id decision is made: drop `patch`/`patch_for`'s binary
   fallback.

## 8. Test results for this slice

`cargo test --workspace` (nix dev shell, `-j2`): origin/main at 22ba2d8, 275 passed, 0 failed;
this branch, 312 passed, 0 failed (275 + the 37 new `cake-git` tests; the hook-based race test was
replaced one for one by the in-process one). `cargo build --workspace --all-targets` is
warning-free. `nix eval .#packages.aarch64-darwin.default.drvPath` evaluates with the new
`Cargo.lock`; a full `nix build` was not run.

## 9. After the rebase onto the forge stack

The sibling's forge-inference `git remote get-url` spawn (in `main.rs`) is the typed
`Vcs::remote_url`, answered by libgit2's remote config (a read, so group (a), not (e)). It differs
from the binary only in that libgit2 returns the URL as configured, without `url.<base>.insteadOf`
rewriting, which is enough to name a forge. The one-spawn property holds.

On the rebased stack (after `forge-trait`): 325 passed, 0 failed across the workspace
(cake-git 38, cake stand 52, cake 50, bake 14, ...). Formatting and `nix build` are left to CI.
