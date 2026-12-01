//! `cake-git` against real repositories. Fixtures are built through the library (libgit2), not the
//! binary. Where a test names a `git` command it is an oracle: the binary says what the old code
//! got, and the library must say the same. Groups (c), (d) and (e) still run the binary, so their
//! tests also use it to set up a second repository or a remote.

use std::path::Path;
use std::process::Command;

use cake_git::*;
use git2::{Oid, Repository};

struct Fx {
    dir: tempfile::TempDir,
    repo: Repository,
    vcs: LibgitVcs,
}

const A: i64 = 1_700_000_000;

fn sig(t: i64) -> git2::Signature<'static> {
    git2::Signature::new("Ann", "ann@example.com", &git2::Time::new(t, 60)).unwrap()
}

impl Fx {
    fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let mut c = repo.config().unwrap();
        c.set_str("user.name", "Ann").unwrap();
        c.set_str("user.email", "ann@example.com").unwrap();
        let vcs = LibgitVcs::at(dir.path());
        Fx { dir, repo, vcs }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A commit whose tree is exactly `files` (path, content, mode).
    fn commit_modes(&self, parents: &[Oid], files: &[(&str, &[u8], u32)], msg: &str, t: i64) -> Oid {
        let mut idx = git2::Index::new().unwrap();
        for (p, c, mode) in files {
            let blob = self.repo.blob(c).unwrap();
            idx.add(&git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: *mode,
                uid: 0,
                gid: 0,
                file_size: c.len() as u32,
                id: blob,
                flags: 0,
                flags_extended: 0,
                path: p.as_bytes().to_vec(),
            })
            .unwrap();
        }
        let tree = self.repo.find_tree(idx.write_tree_to(&self.repo).unwrap()).unwrap();
        let ps: Vec<git2::Commit> = parents.iter().map(|p| self.repo.find_commit(*p).unwrap()).collect();
        let refs: Vec<&git2::Commit> = ps.iter().collect();
        let s = sig(t);
        self.repo.commit(None, &s, &s, msg, &tree, &refs).unwrap()
    }

    fn commit(&self, parents: &[Oid], files: &[(&str, &str)], msg: &str, t: i64) -> Oid {
        let f: Vec<(&str, &[u8], u32)> = files.iter().map(|(p, c)| (*p, c.as_bytes(), 0o100644)).collect();
        self.commit_modes(parents, &f, msg, t)
    }

    fn branch(&self, name: &str, o: Oid) {
        self.repo.reference(&format!("refs/heads/{name}"), o, true, "").unwrap();
    }

    /// The binary, as an oracle.
    fn git(&self, args: &[&str]) -> String {
        git_in(self.path(), args)
    }
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn strings(v: Vec<CommitId>) -> Vec<String> {
    v.into_iter().map(String::from).collect()
}

fn lines(s: &str) -> Vec<String> {
    s.lines().map(String::from).collect()
}

// ---------------------------------------------------------------- (a) reads

#[test]
fn rev_resolution_and_its_failures() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1\n")], "one", A);
    let c2 = f.commit(&[c1], &[("a", "2\n"), ("d/b", "x\n")], "two", A + 10);
    f.branch("main", c2);
    let v = &f.vcs;
    assert_eq!(v.resolve_commit("main").unwrap(), c2.to_string());
    assert_eq!(v.resolve_commit("refs/heads/main^").unwrap(), c1.to_string());
    assert_eq!(v.resolve_commit("main~1").unwrap(), c1.to_string());
    assert_eq!(v.resolve_commit(&c2.to_string()).unwrap(), c2.to_string());
    let t = v.resolve_tree("main").unwrap();
    assert_eq!(t, f.repo.find_commit(c2).unwrap().tree_id().to_string());
    assert_eq!(v.resolve_tree(&t).unwrap(), t);
    assert!(matches!(v.resolve_commit("nope"), Err(VcsError::NotFound(_))));
    assert!(matches!(v.resolve_commit("main^^"), Err(VcsError::NotFound(_))));
    assert!(matches!(v.resolve_tree("nope"), Err(VcsError::NotFound(_))));
    assert!(v.resolve_commit(&t).is_err(), "a tree is not a commit");
}

#[test]
fn a_directory_that_is_not_a_repository_fails_on_use_not_on_creation() {
    let d = tempfile::tempdir().unwrap();
    let v = LibgitVcs::at(d.path());
    assert!(matches!(v.resolve_commit("HEAD"), Err(VcsError::NotFound(_))));
    assert!(LibgitVcs::open(d.path()).is_err());
}

#[test]
fn paths_in_a_tree() {
    let f = Fx::new();
    let c = f.commit(&[], &[("a.txt", "hello\n"), ("d/e/f.txt", "deep\n"), ("bin", "x\0y")], "c", A);
    f.branch("main", c);
    let v = &f.vcs;
    assert_eq!(v.read_at("main", "a.txt").unwrap(), b"hello\n");
    assert_eq!(v.read_text_at("main", "d/e/f.txt").unwrap(), "deep\n");
    assert!(v.read_at("main", "missing").is_err());
    assert!(v.read_at("main", "d").is_err(), "a directory is not a file");
    assert!(v.read_at("nope", "a.txt").is_err());
    let id = v.id_at("main", "a.txt").unwrap().unwrap();
    assert_eq!(id, f.repo.blob(b"hello\n").unwrap().to_string());
    assert!(v.id_at("main", "d").unwrap().is_some(), "a directory has an id");
    assert_eq!(v.id_at("main", "zzz").unwrap(), None);
    assert!(v.id_at("nope", "a.txt").is_err());
    assert!(v.exists_at("main", "d/e"));
    assert!(v.exists_at("main", "a.txt"));
    assert!(!v.exists_at("main", "d/x"));
    assert!(!v.exists_at("nope", "a.txt"));
    assert_eq!(v.files_under("main", "d").unwrap(), vec!["d/e/f.txt"]);
    assert_eq!(v.files_under("main", "a.txt").unwrap(), vec!["a.txt"]);
    assert!(v.files_under("main", "nothing").unwrap().is_empty());
    assert!(v.is_binary(&v.id_at("main", "bin").unwrap().unwrap()));
    assert!(!v.is_binary(&id));
    assert!(!v.is_binary(&ObjectId::new("0".repeat(40))), "an unknown object is not binary");
}

#[test]
fn files_under_agrees_with_ls_tree() {
    let f = Fx::new();
    let c = f.commit(
        &[],
        &[("d/a", "1"), ("d/b/c", "2"), ("d/b-x", "3"), ("d.txt", "4"), ("e/f", "5")],
        "c",
        A,
    );
    f.branch("main", c);
    for p in ["d", "d/b", "e", "d.txt", "none"] {
        let want = lines(&f.git(&["ls-tree", "-r", "--name-only", "main", "--", p]));
        assert_eq!(f.vcs.files_under("main", p).unwrap(), want, "under {p}");
    }
}

#[test]
fn non_utf8_paths_come_back_lossily_as_they_always_did() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1\n")], "one", A);
    let mut tb = f.repo.treebuilder(Some(&f.repo.find_commit(c1).unwrap().tree().unwrap())).unwrap();
    let blob = f.repo.blob(b"x\n").unwrap();
    tb.insert(b"caf\xe9.txt".as_slice(), blob, 0o100644).unwrap();
    let tree = f.repo.find_tree(tb.write().unwrap()).unwrap();
    let s = sig(A + 1);
    let c2 = f.repo.commit(None, &s, &s, "odd", &tree, &[&f.repo.find_commit(c1).unwrap()]).unwrap();
    f.branch("main", c2);
    assert_eq!(f.vcs.changed_paths("main").unwrap(), vec!["caf\u{fffd}.txt"]);
    let pc = f.vcs.path_changes("main~1", "main", false).unwrap();
    assert_eq!(pc.len(), 1);
    assert_eq!(pc[0].path, "caf\u{fffd}.txt");
    assert_eq!(pc[0].kind, ChangeKind::Added);
}

#[test]
fn ancestry() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1")], "1", A);
    let c2 = f.commit(&[c1], &[("a", "2")], "2", A + 1);
    let side = f.commit(&[c1], &[("a", "3")], "side", A + 2);
    f.branch("main", c2);
    f.branch("side", side);
    let v = &f.vcs;
    assert!(v.is_ancestor("main~1", "main"));
    assert!(v.is_ancestor("main", "main"));
    assert!(!v.is_ancestor("main", "main~1"));
    assert!(!v.is_ancestor("main", "side"));
    assert!(!v.is_ancestor("nope", "main"), "a name that does not resolve is not an ancestor");
    assert!(!v.is_ancestor("main", "nope"));
}

#[test]
fn a_change_is_the_commit_in_full() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1")], "one\n", A);
    let s = git2::Signature::new("Bo", "bo@example.com", &git2::Time::new(A + 5, -330)).unwrap();
    let tree = f.repo.find_commit(c1).unwrap().tree().unwrap();
    let c2 = f
        .repo
        .commit(None, &sig(A + 9), &s, "subject line\ncontinued\n\nbody here\n", &tree, &[&f.repo.find_commit(c1).unwrap()])
        .unwrap();
    f.branch("main", c2);
    let c = f.vcs.change("main").unwrap();
    assert_eq!(c.id, c2.to_string());
    assert_eq!(c.parents, vec![c1.to_string()]);
    assert_eq!(c.tree, tree.id().to_string());
    assert_eq!(c.author.name, "Ann");
    assert_eq!(c.author.when, Timestamp { secs: A + 9, offset_minutes: 60 });
    assert_eq!(c.committer.email, "bo@example.com");
    assert_eq!(c.committer.when, Timestamp { secs: A + 5, offset_minutes: -330 });
    assert_eq!(c.message_text(), "subject line\ncontinued\n\nbody here\n");
    assert_eq!(c.subject(), "subject line continued");
    // the oracle: %s joins the first paragraph, %an/%ae/%cn/%ce/%at/%ct say who and when
    assert_eq!(f.git(&["log", "-1", "--format=%s", "main"]).trim(), c.subject());
    assert_eq!(
        f.git(&["log", "-1", "--format=%an|%ae|%at|%cn|%ce|%ct", "main"]).trim(),
        format!("Ann|ann@example.com|{}|Bo|bo@example.com|{}", A + 9, A + 5)
    );
    assert!(f.vcs.change("nope").is_err());
}

/// A history with merges and equal commit times, to compare orders against the binary.
fn knotted(f: &Fx) -> Oid {
    let r = f.commit(&[], &[("f", "0")], "root", A);
    let a1 = f.commit(&[r], &[("f", "a1")], "a1", A + 10);
    let a2 = f.commit(&[a1], &[("f", "a2")], "a2", A + 20);
    let b1 = f.commit(&[r], &[("f", "b1")], "b1", A + 15);
    let b2 = f.commit(&[b1], &[("f", "b2")], "b2", A + 25);
    let m1 = f.commit(&[a2, b2], &[("f", "m1")], "m1", A + 30);
    let c1 = f.commit(&[m1], &[("f", "c1")], "c1", A + 40);
    let d1 = f.commit(&[m1], &[("f", "d1")], "d1", A + 40);
    let m2 = f.commit(&[c1, d1], &[("f", "m2")], "m2", A + 50);
    f.branch("main", m2);
    f.branch("a", a2);
    f.branch("b", b2);
    m2
}

fn walk_matches_binary(f: &Fx, w: Walk, args: &[&str]) {
    let want = lines(&f.git(args));
    assert_eq!(strings(f.vcs.walk(&w).unwrap()), want, "git {args:?}");
}

#[test]
fn walks_agree_with_rev_list() {
    let f = Fx::new();
    knotted(&f);
    let main = || Range::up_to("main");
    walk_matches_binary(&f, Walk::new(main()), &["rev-list", "main"]);
    walk_matches_binary(&f, Walk::new(main()).order(Order::Topological), &["rev-list", "--topo-order", "main"]);
    walk_matches_binary(&f, Walk::new(main()).order(Order::Oldest), &["rev-list", "--reverse", "main"]);
    walk_matches_binary(
        &f,
        Walk::new(main()).order(Order::TopologicalOldest),
        &["rev-list", "--reverse", "--topo-order", "main"],
    );
    walk_matches_binary(&f, Walk::new(main()).merges(Merges::Exclude), &["rev-list", "--no-merges", "main"]);
    walk_matches_binary(&f, Walk::new(main()).merges(Merges::Only), &["rev-list", "--merges", "main"]);
    walk_matches_binary(&f, Walk::new(main()).first_parent(), &["rev-list", "--first-parent", "main"]);
    walk_matches_binary(
        &f,
        Walk::new(main()).first_parent().order(Order::Oldest),
        &["rev-list", "--first-parent", "--reverse", "main"],
    );
    // a first-parent walk is cut by everything the excluded commits reach, by any path
    for not in ["a", "b", "main~2", "main^2"] {
        walk_matches_binary(
            &f,
            Walk::new(Range::between(not, "main")).first_parent(),
            &["rev-list", "--first-parent", &format!("{not}..main")],
        );
        walk_matches_binary(
            &f,
            Walk::new(Range::between(not, "main")).first_parent().order(Order::Oldest),
            &["rev-list", "--first-parent", "--reverse", &format!("{not}..main")],
        );
    }
    walk_matches_binary(&f, Walk::new(main()).limit(3), &["rev-list", "-n", "3", "main"]);
    walk_matches_binary(&f, Walk::new(Range::between("a", "main")), &["rev-list", "a..main"]);
    walk_matches_binary(&f, Walk::new(Range::between("main", "a")), &["rev-list", "main..a"]);
    walk_matches_binary(
        &f,
        Walk::new(Range::between("b", "a")).order(Order::TopologicalOldest),
        &["rev-list", "--reverse", "--topo-order", "b..a"],
    );
    walk_matches_binary(
        &f,
        Walk::new(Range {
            include: vec!["main".into()],
            exclude: vec!["a".into(), "b".into()],
            exclude_remote_refs: false,
        }),
        &["rev-list", "main", "--not", "a", "b"],
    );
    walk_matches_binary(&f, Walk::new(Range::between("main~3", "main")).merges(Merges::Only), &["rev-list", "--merges", "main~3..main"]);
}

#[test]
fn walk_failures_and_remote_exclusion() {
    let f = Fx::new();
    let m = knotted(&f);
    assert!(matches!(f.vcs.walk(&Walk::new(Range::up_to("nope"))), Err(VcsError::NotFound(_))));
    assert!(f.vcs.walk(&Walk::new(Range::between("nope", "main"))).is_err());
    // a root commit has no `^`
    assert!(f.vcs.walk(&Walk::new(Range::between("a~2^", "a"))).is_err());
    // what no remote-tracking ref has
    f.repo.reference("refs/remotes/origin/a", f.repo.revparse_single("a").unwrap().id(), true, "").unwrap();
    f.repo.reference_symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/a", true, "").unwrap();
    let want = lines(&f.git(&["rev-list", "main", "--not", "--remotes"]));
    let got = strings(f.vcs.walk(&Walk::new(Range::local_only("main"))).unwrap());
    assert_eq!(got.len(), want.len());
    assert_eq!(got.iter().collect::<std::collections::BTreeSet<_>>(), want.iter().collect::<std::collections::BTreeSet<_>>());
    assert_eq!(f.vcs.count(&Walk::new(Range::local_only("main"))).unwrap(), want.len());
    let _ = m;
}

#[test]
fn counts_and_ahead_behind_agree_with_rev_list() {
    let f = Fx::new();
    knotted(&f);
    for (x, s) in [("main", "a"), ("a", "main"), ("a", "b"), ("main", "main"), ("b", "a")] {
        let out = f.git(&["rev-list", "--left-right", "--count", &format!("{x}...{s}")]);
        let mut it = out.split_whitespace().map(|n| n.parse::<usize>().unwrap());
        let want = (it.next().unwrap(), it.next().unwrap());
        assert_eq!(f.vcs.ahead_behind(x, s).unwrap(), want, "{x}...{s}");
    }
    let n: usize = f.git(&["rev-list", "--count", "main", "--not", "a"]).trim().parse().unwrap();
    assert_eq!(f.vcs.count(&Walk::new(Range::between("a", "main"))).unwrap(), n);
    assert!(f.vcs.ahead_behind("main", "nope").is_err());
}

#[test]
fn patch_ids_follow_the_change_not_the_commit() {
    let f = Fx::new();
    let base = f.commit(&[], &[("f", "1\n2\n3\n4\n5\n6\n7\n8\n9\n"), ("g", "g\n")], "base", A);
    // the same change on two bases: a different parent, a different line number
    let edit = |c: &str| c.replace("5\n", "five\n");
    let on_base = f.commit(&[base], &[("f", &edit("1\n2\n3\n4\n5\n6\n7\n8\n9\n")), ("g", "g\n")], "edit", A + 1);
    let other = f.commit(&[base], &[("f", "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n"), ("g", "g\n")], "other", A + 2);
    let moved = f.commit(&[other], &[("f", &edit("0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n")), ("g", "g\n")], "edit again", A + 3);
    // a different change, a whitespace-only variant, and an empty commit
    let diff = f.commit(&[base], &[("f", "1\n2\n3\n4\n5\n6\n7\n8\nnine\n"), ("g", "g\n")], "other edit", A + 4);
    let ws = f.commit(&[base], &[("f", "1\n2\n3\n4\nfive \n6\n7\n8\n9\n"), ("g", "g\n")], "edit ws", A + 5);
    let empty = f.commit(&[diff], &[("f", "1\n2\n3\n4\n5\n6\n7\n8\nnine\n"), ("g", "g\n")], "empty", A + 6);
    let merge = f.commit(&[on_base, other], &[("f", "m"), ("g", "g\n")], "merge", A + 7);
    for (n, c) in [("base", base), ("other", other), ("on_base", on_base), ("moved", moved), ("diff", diff), ("ws", ws), ("empty", empty), ("merge", merge)] {
        f.branch(n, c);
    }
    let all = f.vcs.patch_ids(&Range::between("base", "on_base")).unwrap();
    let again = f.vcs.patch_ids(&Range::between("other", "moved")).unwrap();
    assert_eq!(all[0].1, again[0].1, "the same edit is the same patch");
    assert!(all[0].1.is_some());
    let d = f.vcs.patch_ids(&Range::between("base", "diff")).unwrap();
    assert_ne!(all[0].1, d[0].1);
    let w = f.vcs.patch_ids(&Range::between("base", "ws")).unwrap();
    assert_ne!(all[0].1, w[0].1, "verbatim: whitespace is part of the change");
    // an empty commit has no patch; a merge is not listed
    let e = f.vcs.patch_ids(&Range::between("diff", "empty")).unwrap();
    assert_eq!(e, vec![(CommitId::new(empty.to_string()), None)]);
    let m = f.vcs.patch_ids(&Range::between("on_base", "merge")).unwrap();
    let listed: Vec<String> = m.iter().map(|(c, _)| c.to_string()).collect();
    assert!(!listed.contains(&merge.to_string()));
    assert_eq!(listed, strings(f.vcs.walk(&Walk::new(Range::between("on_base", "merge")).merges(Merges::Exclude)).unwrap()));
    assert!(f.vcs.patch_ids(&Range::up_to("nope")).is_err());
}

#[test]
fn patch_ids_see_binary_changes_and_renames() {
    let f = Fx::new();
    let base = f.commit(&[], &[("img", "\0\x01\x02"), ("old.txt", "a\nb\nc\nd\ne\n")], "base", A);
    let c1 = f.commit(&[base], &[("img", "\0\x01\x03"), ("old.txt", "a\nb\nc\nd\ne\n")], "bin", A + 1);
    let c2 = f.commit(&[base], &[("img", "\0\x01\x04"), ("old.txt", "a\nb\nc\nd\ne\n")], "bin2", A + 2);
    let c3 = f.commit(&[base], &[("img", "\0\x01\x02"), ("new.txt", "a\nb\nc\nd\ne\n")], "rename", A + 3);
    f.branch("base", base);
    f.branch("c1", c1);
    f.branch("c2", c2);
    f.branch("c3", c3);
    let p = |t: &str| f.vcs.patch_ids(&Range::between("base", t)).unwrap().remove(0).1;
    assert!(p("c1").is_some() && p("c2").is_some() && p("c3").is_some());
    assert_ne!(p("c1"), p("c2"), "different binary content is a different change");
    assert_ne!(p("c1"), p("c3"));
}

#[test]
fn changed_paths_agree_with_diff_tree() {
    let f = Fx::new();
    let r = f.commit(&[], &[("a", "1"), ("d/b", "2"), ("d/c", "3")], "root", A);
    let c = f.commit(&[r], &[("a", "1"), ("d/b", "22"), ("e", "4")], "c", A + 1);
    let side = f.commit(&[r], &[("a", "x"), ("d/b", "2"), ("d/c", "3")], "side", A + 2);
    let m = f.commit(&[c, side], &[("a", "x"), ("d/b", "22"), ("e", "4")], "m", A + 3);
    for (n, o) in [("r", r), ("c", c), ("m", m)] {
        f.branch(n, o);
    }
    for n in ["r", "c", "m"] {
        let want = lines(&f.git(&["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", n]));
        assert_eq!(f.vcs.changed_paths(n).unwrap(), want, "{n}");
    }
    assert!(f.vcs.changed_paths("m").unwrap().is_empty(), "a merge changes nothing against no one parent");
    assert!(f.vcs.changed_paths("nope").is_err());
}

#[test]
fn path_changes_agree_with_name_status() {
    let f = Fx::new();
    let body = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n";
    let a = f.commit(
        &[],
        &[("keep", "k\n"), ("gone", "g\n"), ("mv.txt", body), ("mod", "1\n"), ("link", "x\n")],
        "a",
        A,
    );
    let b = f.commit_modes(
        &[a],
        &[
            ("keep", b"k\n", 0o100644),
            ("added", b"new\n", 0o100644),
            ("moved.txt", body.as_bytes(), 0o100644),
            ("mod", b"2\n", 0o100644),
            ("link", b"x", 0o120000),
        ],
        "b",
        A + 1,
    );
    f.branch("a", a);
    f.branch("b", b);
    for renames in [false, true] {
        let flag = if renames { "-M" } else { "--no-renames" };
        let out = f.git(&["diff", flag, "--name-status", "-z", "a", "b"]);
        let mut it = out.split('\0').filter(|s| !s.is_empty());
        let mut want = vec![];
        while let Some(st) = it.next() {
            let k = st.chars().next().unwrap();
            if k == 'R' || k == 'C' {
                let old = it.next().unwrap().to_string();
                want.push((k, it.next().unwrap().to_string(), Some(old)));
            } else {
                want.push((k, it.next().unwrap().to_string(), None));
            }
        }
        let got: Vec<(char, String, Option<String>)> = f
            .vcs
            .path_changes("a", "b", renames)
            .unwrap()
            .into_iter()
            .map(|c| (c.kind.letter(), c.path, c.old_path))
            .collect();
        let mut want = want;
        want.sort();
        let mut got = got;
        got.sort();
        assert_eq!(got, want, "renames={renames}");
    }
    assert!(f.vcs.path_changes("a", "nope", false).is_err());
}

#[test]
fn file_stats_agree_with_numstat() {
    let f = Fx::new();
    let a = f.commit_modes(
        &[],
        &[
            ("t", b"1\n2\n3\n", 0o100644),
            ("bin", b"\0a", 0o100644),
            ("mode", b"m\n", 0o100644),
            ("gone", b"x\ny\n", 0o100644),
        ],
        "a",
        A,
    );
    let b = f.commit_modes(
        &[a],
        &[
            ("t", b"1\ntwo\n3\n4\n", 0o100644),
            ("bin", b"\0b", 0o100644),
            ("mode", b"m\n", 0o100755),
            ("new", b"n\n", 0o100644),
        ],
        "b",
        A + 1,
    );
    f.branch("a", a);
    f.branch("b", b);
    let want: Vec<(String, Option<u64>, Option<u64>)> = f
        .git(&["diff", "--no-renames", "--numstat", "a", "b"])
        .lines()
        .map(|l| {
            let mut it = l.splitn(3, '\t');
            let (x, y, p) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
            (p.to_string(), x.parse().ok(), y.parse().ok())
        })
        .collect();
    let got: Vec<(String, Option<u64>, Option<u64>)> = f
        .vcs
        .file_stats("a", "b")
        .unwrap()
        .into_iter()
        .map(|s| (s.path, s.added, s.deleted))
        .collect();
    assert_eq!(got, want);
    assert!(f.vcs.file_stats("a", "nope").is_err());
}

#[test]
fn file_diffs_carry_hunks_and_lines() {
    let f = Fx::new();
    let a = f.commit(&[], &[("t", "1\n2\n3\n"), ("nonl", "x")], "a", A);
    let b = f.commit(&[a], &[("t", "1\ntwo\n3\n4\n"), ("nonl", "y")], "b", A + 1);
    f.branch("a", a);
    f.branch("b", b);
    let d = f.vcs.file_diffs("a", "b", 0, false).unwrap();
    let t = d.iter().find(|x| x.path == "t").unwrap();
    assert_eq!(t.kind, ChangeKind::Modified);
    assert!(!t.binary);
    assert_eq!(t.hunks.len(), 2);
    let h = &t.hunks[0];
    assert_eq!((h.old_start, h.old_lines, h.new_start, h.new_lines), (2, 1, 2, 1));
    assert_eq!(
        h.lines,
        vec![
            DiffLine { kind: LineKind::Removed, text: b"2".to_vec() },
            DiffLine { kind: LineKind::Added, text: b"two".to_vec() },
        ]
    );
    let n = d.iter().find(|x| x.path == "nonl").unwrap();
    assert!(n.hunks[0].lines.iter().any(|l| l.kind == LineKind::NoNewline));
    let with_context = f.vcs.file_diffs("a", "b", 3, false).unwrap();
    assert!(with_context[1].hunks[0].lines.iter().any(|l| l.kind == LineKind::Context));
}

#[test]
fn a_rename_shows_only_what_changed_when_renames_are_on() {
    let f = Fx::new();
    let body = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n";
    let a = f.commit(&[], &[("old.txt", body)], "a", A);
    let b = f.commit(&[a], &[("new.txt", &body.replace("l5", "L5"))], "b", A + 1);
    f.branch("a", a);
    f.branch("b", b);
    let added = |d: &[FileDiff]| -> usize {
        d.iter().flat_map(|x| &x.hunks).flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Added).count()
    };
    let with = f.vcs.file_diffs("a", "b", 0, true).unwrap();
    assert_eq!(with.len(), 1);
    assert_eq!(with[0].kind, ChangeKind::Renamed);
    assert_eq!(with[0].path, "new.txt");
    assert_eq!(added(&with), 1);
    let without = f.vcs.file_diffs("a", "b", 0, false).unwrap();
    assert_eq!(added(&without), 8, "no renames: the whole file is new");
}

#[test]
fn words_are_found_whole_across_every_file() {
    let f = Fx::new();
    let c = f.commit(
        &[],
        &[("a.rs", "fn alpha() {}\nlet beta_2 = 1;\n"), ("d/b.txt", "gamma-delta\nepsilonX\n"), ("bin", "\0zeta\0")],
        "c",
        A,
    );
    f.branch("main", c);
    let w = |ws: &[&str]| -> Vec<String> {
        f.vcs.words_in("main", &ws.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap().into_iter().collect()
    };
    // the binary says the same: `git grep -q -w -F -e <word> main`
    for word in ["alpha", "beta_2", "beta", "gamma", "delta", "epsilon", "epsilonX", "zeta", "nothing"] {
        let hit = Command::new("git")
            .arg("-C")
            .arg(f.path())
            .args(["grep", "-q", "-w", "-F", "-e", word, "main"])
            .status()
            .unwrap()
            .success();
        assert_eq!(w(&[word]).len() == 1, hit, "{word}");
    }
    assert_eq!(w(&["alpha", "nothing", "gamma"]), vec!["alpha", "gamma"]);
    assert!(f.vcs.words_in("nope", &["x".to_string()]).is_err());
}

/// The patch the old code asked for: `git diff -U0 --no-color --no-ext-diff --binary base wip`.
fn units_opts() -> DiffOptions {
    DiffOptions { context: 0, renames: true, binary: true }
}

fn assert_patch_matches(f: &Fx, from: &str, to: &str) {
    let want = f.git(&["diff", "-U0", "--no-color", "--no-ext-diff", "--binary", from, to]);
    let got = f.vcs.patch(from, to, &units_opts()).unwrap().text();
    assert_eq!(got, want, "git diff {from} {to}");
}

#[test]
fn patches_match_git_diff_for_text_adds_deletes_and_modes() {
    let f = Fx::new();
    let a = f.commit_modes(
        &[],
        &[
            ("t", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n", 0o100644),
            ("gone", b"x\ny\n", 0o100644),
            ("mode", b"m\n", 0o100644),
            ("crlf", b"a\r\nb\r\n", 0o100644),
            ("nonl", b"no newline", 0o100644),
        ],
        "a",
        A,
    );
    let b = f.commit_modes(
        &[a],
        &[
            ("t", b"1\ntwo\n3\n4\n5\nsix\nsix and\n7\n8\n9\n10\n", 0o100644),
            ("mode", b"m\n", 0o100755),
            ("crlf", b"a\r\nB\r\n", 0o100644),
            ("nonl", b"no newline!", 0o100644),
            ("new/dir/file", b"fresh\n", 0o100644),
            ("empty", b"", 0o100644),
        ],
        "b",
        A + 1,
    );
    f.branch("a", a);
    f.branch("b", b);
    assert_patch_matches(&f, "a", "b");
    assert_patch_matches(&f, "b", "a");
    assert_patch_matches(&f, "a", "a");
    // also with context, the way a slice's patch is read
    let want = f.git(&["diff-tree", "-p", "--binary", "a", "b"]);
    let got = f.vcs.patch("a", "b", &DiffOptions { context: 3, renames: false, binary: true }).unwrap().text();
    assert_eq!(got, want, "git diff-tree -p --binary");
}

#[test]
fn patches_match_git_diff_for_binary_files() {
    let f = Fx::new();
    let big: Vec<u8> = (0..4000u32).map(|i| (i * 7 % 251) as u8).collect();
    let mut big2 = big.clone();
    big2[1234] ^= 0xff;
    let a = f.commit_modes(&[], &[("img", &big, 0o100644), ("small", b"\0\x01", 0o100644)], "a", A);
    let b = f.commit_modes(
        &[a],
        &[("img", &big2, 0o100644), ("small", b"\0\x01\x02", 0o100644), ("fresh", &big, 0o100644)],
        "b",
        A + 1,
    );
    f.branch("a", a);
    f.branch("b", b);
    assert_patch_matches(&f, "a", "b");
    assert_patch_matches(&f, "b", "a");
}

#[test]
fn patches_match_git_diff_for_renames_and_type_changes() {
    let f = Fx::new();
    let body = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
    let a = f.commit(&[], &[("mv.txt", body), ("pure.txt", "p1\np2\np3\np4\np5\n"), ("cp", "keep\n"), ("lnk", "was a file\n")], "a", A);
    let b = f.commit_modes(
        &[a],
        &[
            ("moved.txt", body.replace("l5", "L5").as_bytes(), 0o100644),
            ("pure2.txt", b"p1\np2\np3\np4\np5\n", 0o100644),
            ("cp", b"keep\n", 0o100644),
            ("lnk", b"cp", 0o120000),
        ],
        "b",
        A + 1,
    );
    f.branch("a", a);
    f.branch("b", b);
    assert_patch_matches(&f, "a", "b");
}

#[test]
fn patch_for_limits_to_paths() {
    let f = Fx::new();
    let a = f.commit(&[], &[("x", "1\n"), ("y", "1\n"), ("z[1]", "1\n")], "a", A);
    let b = f.commit(&[a], &[("x", "2\n"), ("y", "2\n"), ("z[1]", "2\n")], "b", A + 1);
    f.branch("a", a);
    f.branch("b", b);
    for paths in [vec!["x"], vec!["x", "y"], vec!["z[1]"]] {
        let mut args = vec!["diff", "--binary", "--no-renames", "a", "b", "--"];
        let owned: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        // the binary reads a pathspec with glob magic; a literal path is what the callers pass
        let lit: Vec<String> = owned.iter().map(|p| format!(":(literal){p}")).collect();
        args.extend(lit.iter().map(String::as_str));
        let want = f.git(&args);
        assert_eq!(f.vcs.patch_for("a", "b", &owned).unwrap().text(), want, "{paths:?}");
    }
}

#[test]
fn refs_listing() {
    let f = Fx::new();
    let a = f.commit(&[], &[("a", "1")], "a", A);
    let b = f.commit(&[a], &[("a", "2")], "b", A + 1);
    f.branch("zeta", a);
    f.branch("alpha", b);
    f.branch("feat/x", b);
    f.repo.reference("refs/tags/t", a, true, "").unwrap();
    f.repo.reference("refs/remotes/origin/main", b, true, "").unwrap();
    let got: Vec<(String, String)> = f.vcs.branches().unwrap().into_iter().map(|(n, c)| (n, c.to_string())).collect();
    let want: Vec<(String, String)> = f
        .git(&["for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads"])
        .lines()
        .map(|l| {
            let (n, c) = l.split_once(' ').unwrap();
            (n.to_string(), c.to_string())
        })
        .collect();
    assert_eq!(got, want);
    f.repo.reference_symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/main", true, "").unwrap();
    assert_eq!(f.vcs.symbolic_target("refs/remotes/origin/HEAD").unwrap().as_deref(), Some("origin/main"));
    assert_eq!(
        f.git(&["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"]).trim(),
        "origin/main"
    );
    assert_eq!(f.vcs.symbolic_target("refs/remotes/nowhere/HEAD").unwrap(), None);
    assert_eq!(f.vcs.symbolic_target("refs/heads/alpha").unwrap(), None, "not a symbolic ref");
    assert!(f.vcs.top_level().unwrap().canonicalize().unwrap() == f.path().canonicalize().unwrap());
    assert!(f.vcs.common_dir().unwrap().ends_with(".git") || f.vcs.common_dir().unwrap().ends_with(".git/"));
}

#[test]
fn branch_names_are_judged_as_check_ref_format_judges_them() {
    let f = Fx::new();
    let c = f.commit(&[], &[("a", "1")], "a", A);
    f.branch("main", c);
    f.repo.set_head("refs/heads/main").unwrap();
    for name in [
        "main", "wip/bob", "a-b", "a.b", "feat/x/y", "wip/bob.lock", "a..b", "a b", "a~b", "a^b", "a:b", "a?b", "a*b",
        "a[b", "a\\b", "-x", "@{-1}", "@", "a@{b", "/a", "a/", "a//b", ".a", "a.", "a/.b", "a\tb", "a\u{7f}b", "HEAD", "é",
    ] {
        let git = Command::new("git")
            .arg("-C")
            .arg(f.path())
            .args(["check-ref-format", "--branch", name])
            .output()
            .unwrap();
        let git_says = git.status.success() && String::from_utf8_lossy(&git.stdout).trim() == name;
        // cake's own rule on top of the check: not `-x`, not HEAD
        let ours = f.vcs.is_branch_name(name) && !name.starts_with('-') && name != "HEAD";
        let theirs = git_says && !name.starts_with('-') && name != "HEAD";
        assert_eq!(ours, theirs, "{name:?}");
    }
    assert_eq!(f.vcs.current_branch().unwrap().as_deref(), Some("main"));
    f.repo.set_head_detached(c).unwrap();
    assert_eq!(f.vcs.current_branch().unwrap(), None);
}

#[test]
fn a_rebase_in_progress_names_its_branch() {
    let f = Fx::new();
    let c = f.commit(&[], &[("a", "1")], "a", A);
    f.branch("main", c);
    assert_eq!(f.vcs.rebasing_branch(f.path()).unwrap(), None);
    let gitdir = f.repo.path().to_path_buf();
    std::fs::create_dir_all(gitdir.join("rebase-merge")).unwrap();
    std::fs::write(gitdir.join("rebase-merge/head-name"), "refs/heads/wip/x\n").unwrap();
    assert_eq!(f.vcs.rebasing_branch(f.path()).unwrap().as_deref(), Some("refs/heads/wip/x"));
    // the modes of what sits at a path
    let c2 = f.commit_modes(
        &[c],
        &[("a", b"1", 0o100644), ("run", b"x", 0o100755), ("l", b"a", 0o120000), ("d/f", b"f", 0o100644)],
        "m",
        A + 1,
    );
    f.branch("m", c2);
    for (p, want) in [("a", "100644"), ("run", "100755"), ("l", "120000"), ("d", "040000")] {
        let ls = f.git(&["ls-tree", "m", "--", p]);
        assert_eq!(ls.split(' ').next().unwrap(), want);
        assert_eq!(f.vcs.mode_at("m", p).unwrap().as_deref(), Some(want), "{p}");
    }
    assert_eq!(f.vcs.mode_at("m", "none").unwrap(), None);
}

#[test]
fn refs_are_deleted_only_as_expected() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1")], "1", A);
    let c2 = f.commit(&[c1], &[("a", "2")], "2", A + 1);
    f.branch("x", c1);
    let v = &f.vcs;
    assert!(matches!(v.delete_ref("refs/heads/x", &Expect::At(CommitId::new(c2.to_string()))), Err(VcsError::RefMoved(_))));
    assert!(matches!(v.delete_ref("refs/heads/x", &Expect::Missing), Err(VcsError::RefMoved(_))));
    assert!(matches!(v.delete_ref("refs/heads/none", &Expect::Any), Err(VcsError::RefMoved(_))));
    assert!(f.repo.find_reference("refs/heads/x").is_ok());
    v.delete_ref("refs/heads/x", &Expect::At(CommitId::new(c1.to_string()))).unwrap();
    assert!(f.repo.find_reference("refs/heads/x").is_err());
    f.branch("y", c1);
    v.delete_ref("refs/heads/y", &Expect::Any).unwrap();
    assert!(f.repo.find_reference("refs/heads/y").is_err());
}

#[test]
fn a_tree_is_edited_by_mode_and_by_removal() {
    let f = Fx::new();
    let a = f.commit(&[], &[("keep", "k\n"), ("gone", "g\n"), ("d/x", "x\n")], "a", A);
    f.branch("a", a);
    let blob = f.vcs.write_blob(b"#!/bin/sh\n").unwrap();
    let t = f
        .vcs
        .edit_tree(
            "a",
            &[
                TreeEdit::Set { path: "run.sh".into(), mode: "100755".into(), id: ObjectId::new(blob.to_string()) },
                TreeEdit::Set { path: "link".into(), mode: "120000".into(), id: ObjectId::new(f.vcs.write_blob(b"keep").unwrap().to_string()) },
                TreeEdit::Remove("gone".into()),
                TreeEdit::Remove("never-there".into()),
                TreeEdit::Remove("d/x".into()),
            ],
        )
        .unwrap();
    let listing = f.git(&["ls-tree", "-r", &t]);
    assert!(listing.contains("100755 blob") && listing.contains("run.sh"));
    assert!(listing.contains("120000 blob") && listing.contains("link"));
    assert!(!listing.contains("gone") && !listing.contains("d/x"));
    assert!(listing.contains("keep"));
    f.git(&["fsck", "--strict", "--no-dangling"]);
    assert!(f.vcs.edit_tree("nope", &[]).is_err());
    assert!(matches!(
        f.vcs.edit_tree("a", &[TreeEdit::Set { path: "p".into(), mode: "zz".into(), id: ObjectId::new(blob.to_string()) }]),
        Err(VcsError::Invalid(_))
    ));
}

#[test]
fn cherry_marks_what_upstream_already_has() {
    let d = tempfile::tempdir().unwrap();
    init_with_binary(d.path());
    write_commit(d.path(), "f", "1\n2\n3\n", "base");
    git_in(d.path(), &["branch", "up"]);
    write_commit(d.path(), "g", "g\n", "in head only");
    git_in(d.path(), &["checkout", "-q", "up"]);
    write_commit(d.path(), "h", "h\n", "up only");
    git_in(d.path(), &["checkout", "-q", "main"]);
    let v = LibgitVcs::open(d.path()).unwrap();
    let got = v.cherry("up", "main").unwrap();
    assert_eq!(got.len(), 1);
    assert!(!got[0].1, "'in head only' is nowhere upstream");
    // the same change made on the other side is recognised
    git_in(d.path(), &["checkout", "-q", "up"]);
    write_commit(d.path(), "g", "g\n", "in head only, again");
    let got = v.cherry("up", "main").unwrap();
    assert_eq!(got.len(), 1);
    assert!(got[0].1, "up has the same change");
}

// ---------------------------------------------------------------- (b) writes

fn who(n: &str, e: &str, secs: i64, off: i32) -> Signature {
    Signature { name: n.into(), email: e.into(), when: Timestamp { secs, offset_minutes: off } }
}

#[test]
fn commits_are_what_commit_tree_makes() {
    let f = Fx::new();
    let a = f.commit(&[], &[("a", "1")], "a", A);
    f.branch("main", a);
    let tree = f.vcs.resolve_tree("main").unwrap();
    let (au, co) = (who("Ann A", "ann@x.org", A + 5, 120), who("Bo B", "bo@x.org", A + 9, -330));
    let msg = "subject\n\nbody with ü and a trailing line\n".as_bytes();
    let got = f.vcs.commit_tree(&tree, &["main".to_string()], &au, &co, msg).unwrap();
    // the oracle: the binary, given the same inputs, writes the same object
    let out = Command::new("git")
        .arg("-C")
        .arg(f.path())
        .args(["commit-tree", &tree, "-p", &a.to_string(), "-F", "-"])
        .env("GIT_AUTHOR_NAME", "Ann A")
        .env("GIT_AUTHOR_EMAIL", "ann@x.org")
        .env("GIT_AUTHOR_DATE", format!("{} +0200", A + 5))
        .env("GIT_COMMITTER_NAME", "Bo B")
        .env("GIT_COMMITTER_EMAIL", "bo@x.org")
        .env("GIT_COMMITTER_DATE", format!("{} -0530", A + 9))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(msg)?;
            c.wait_with_output()
        })
        .unwrap();
    assert_eq!(got, String::from_utf8_lossy(&out.stdout).trim());
    let back = f.vcs.change(&got).unwrap();
    assert_eq!(back.author, au);
    assert_eq!(back.committer, co);
    assert_eq!(back.message, msg);
    assert_eq!(back.parents, vec![CommitId::new(a.to_string())]);
    // a root commit, and the same inputs give the same commit
    let r1 = f.vcs.commit_tree(&tree, &[], &au, &co, b"m").unwrap();
    let r2 = f.vcs.commit_tree(&tree, &[], &au, &co, b"m").unwrap();
    assert_eq!(r1, r2);
    assert!(f.vcs.change(&r1).unwrap().parents.is_empty());
    f.git(&["fsck", "--strict", "--no-dangling"]);
    // bytes that are not UTF-8 are stored as given (the binary would transcode them: no caller
    // passes any, they all hand over text)
    let odd = f.vcs.commit_tree(&tree, &[], &au, &co, b"caf\xe9\n").unwrap();
    assert_eq!(f.vcs.change(&odd).unwrap().message, b"caf\xe9\n");
}

#[test]
fn commit_tree_refuses_what_commit_tree_refuses() {
    let f = Fx::new();
    let a = f.commit(&[], &[("a", "1")], "a", A);
    f.branch("main", a);
    let tree = f.vcs.resolve_tree("main").unwrap();
    let ok = who("Ann", "ann@x.org", A, 0);
    assert!(matches!(f.vcs.commit_tree("nope", &[], &ok, &ok, b"m"), Err(VcsError::NotFound(_))));
    assert!(matches!(f.vcs.commit_tree(&tree, &["nope".into()], &ok, &ok, b"m"), Err(VcsError::NotFound(_))));
    assert!(f.vcs.commit_tree(&tree, &[tree.to_string()], &ok, &ok, b"m").is_err(), "a parent must be a commit");
    for bad in [who("", "e@x.org", A, 0), who("N", "", A, 0), who("N<", "e@x.org", A, 0), who("N", "e@x>.org", A, 0), who("N\nM", "e@x.org", A, 0)] {
        assert!(matches!(f.vcs.commit_tree(&tree, &[], &bad, &ok, b"m"), Err(VcsError::Invalid(_))), "{bad:?}");
        assert!(matches!(f.vcs.commit_tree(&tree, &[], &ok, &bad, b"m"), Err(VcsError::Invalid(_))), "{bad:?}");
    }
}

#[test]
fn blobs_and_trees() {
    let f = Fx::new();
    let a = f.commit(&[], &[("a", "1\n"), ("d/x", "x\n")], "a", A);
    f.branch("main", a);
    let b = f.vcs.write_blob(b"hello\n").unwrap();
    // `printf 'hello\n' | git hash-object --stdin`
    assert_eq!(b, "ce013625030ba8dba906f756967f9e9ca394464a");
    assert_eq!(f.vcs.read_at(&b, "").is_err(), true, "a blob is not a tree");
    assert!(f.git(&["cat-file", "-t", &b]).trim() == "blob");

    // files added to a tree: new, replaced, and in a directory that exists
    let t = f
        .vcs
        .tree_with_files("main", &[("a".into(), b"changed\n".to_vec()), ("new.txt".into(), b"n\n".to_vec()), ("d/y".into(), b"y\n".to_vec())])
        .unwrap();
    assert_eq!(f.vcs.read_at(&t, "a").unwrap(), b"changed\n");
    assert_eq!(f.vcs.read_at(&t, "new.txt").unwrap(), b"n\n");
    assert_eq!(f.vcs.read_at(&t, "d/x").unwrap(), b"x\n", "what was there stays");
    assert_eq!(f.vcs.read_at(&t, "d/y").unwrap(), b"y\n");
    let listing = f.git(&["ls-tree", "-r", &t]);
    assert!(listing.contains("100644 blob") && !listing.contains("100755"));
    f.git(&["fsck", "--strict", "--no-dangling"]);
    assert!(f.vcs.tree_with_files("nope", &[]).is_err());
    // no change, no new tree
    assert_eq!(f.vcs.tree_with_files("main", &[]).unwrap(), f.vcs.resolve_tree("main").unwrap());
}

#[test]
fn refs_move_only_as_expected() {
    let f = Fx::new();
    let c1 = f.commit(&[], &[("a", "1")], "1", A);
    let c2 = f.commit(&[c1], &[("a", "2")], "2", A + 1);
    let c3 = f.commit(&[c2], &[("a", "3")], "3", A + 2);
    let (i1, i2, i3) = (c1.to_string(), c2.to_string(), c3.to_string());
    let v = &f.vcs;
    let name = "refs/heads/topic";
    // create-only
    v.update_ref(name, &i1, &Expect::Missing, Some("create")).unwrap();
    assert_eq!(f.git(&["rev-parse", name]).trim(), i1);
    assert!(matches!(v.update_ref(name, &i2, &Expect::Missing, None), Err(VcsError::RefMoved(_))), "it exists now");
    // compare-and-swap
    v.update_ref(name, &i2, &Expect::At(CommitId::new(&i1)), Some("cake stand")).unwrap();
    assert_eq!(f.git(&["rev-parse", name]).trim(), i2);
    assert!(matches!(v.update_ref(name, &i3, &Expect::At(CommitId::new(&i1)), None), Err(VcsError::RefMoved(_))));
    assert_eq!(f.git(&["rev-parse", name]).trim(), i2, "a refused update changes nothing");
    assert!(matches!(
        v.update_ref("refs/heads/absent", &i3, &Expect::At(CommitId::new(&i1)), None),
        Err(VcsError::RefMoved(_))
    ));
    assert!(f.repo.find_reference("refs/heads/absent").is_err());
    // unconditional, and the all-zero id means "must not exist" (git update-ref's own spelling)
    v.update_ref(name, &i3, &Expect::Any, None).unwrap();
    assert_eq!(f.git(&["rev-parse", name]).trim(), i3);
    v.update_ref("refs/cake/flat/x", &i3, &Expect::Any, None).unwrap();
    assert_eq!(f.git(&["rev-parse", "refs/cake/flat/x"]).trim(), i3);
    // a checked-out branch can be moved (the old command did)
    f.repo.set_head(name).unwrap();
    v.update_ref(name, &i1, &Expect::At(CommitId::new(&i3)), None).unwrap();
    // refusals
    assert!(matches!(v.update_ref("not a ref", &i1, &Expect::Any, None), Err(VcsError::Invalid(_))));
    assert!(matches!(v.update_ref(name, &"1".repeat(40), &Expect::Any, None), Err(VcsError::NotFound(_))));
    assert!(v.update_ref("refs/heads/topic/sub", &i1, &Expect::Any, None).is_err(), "a ref cannot sit under another");
    // the reflog line is kept
    assert!(f.git(&["reflog", "show", "--format=%gs", "refs/heads/topic"]).contains("cake stand"));
}

#[test]
fn a_scratch_index_holds_a_tree_apart_from_every_checkout() {
    let f = Fx::new();
    let a = f.commit(&[], &[("a", "1\n2\n3\n"), ("b", "b\n")], "a", A);
    let b = f.commit(&[a], &[("a", "1\ntwo\n3\n"), ("b", "b\n"), ("c", "c\n")], "b", A + 1);
    f.branch("a", a);
    f.branch("b", b);
    let idx = f.vcs.scratch_index("a").unwrap();
    assert_eq!(f.vcs.scratch_tree(&idx).unwrap(), f.vcs.resolve_tree("a").unwrap());
    // the patch a slice makes, applied to the scratch index, builds the next tree
    let patch = f.vcs.patch("a", "b", &DiffOptions { context: 0, renames: true, binary: true }).unwrap();
    let with_context = f.vcs.patch_for("a", "b", &["a".to_string(), "c".to_string()]).unwrap();
    assert!(!f.vcs.index_unapplies(&idx, &with_context), "not applied yet: undoing it fails");
    f.vcs.index_apply(&idx, &patch).unwrap();
    assert_eq!(f.vcs.scratch_tree(&idx).unwrap(), f.vcs.resolve_tree("b").unwrap());
    assert!(f.vcs.index_unapplies(&idx, &with_context), "applied: it undoes cleanly");
    // applying twice fails and says why
    let err = f.vcs.index_apply(&idx, &patch).unwrap_err().to_string();
    assert!(err.contains("git apply"), "{err}");
    assert!(f.vcs.scratch_index("nope").is_err());
}

#[test]
fn a_tree_is_exported_with_modes_and_links() {
    let f = Fx::new();
    let c = f.commit_modes(
        &[],
        &[
            ("plain", b"p\n", 0o100644),
            ("run.sh", b"#!/bin/sh\n", 0o100755),
            ("sub/dir/f", b"f\n", 0o100644),
            ("link", b"plain", 0o120000),
        ],
        "c",
        A,
    );
    f.branch("main", c);
    let out = tempfile::tempdir().unwrap();
    f.vcs.export_tree("main", out.path()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::read(out.path().join("plain")).unwrap(), b"p\n");
    assert_eq!(std::fs::metadata(out.path().join("run.sh")).unwrap().permissions().mode() & 0o111, 0o111);
    assert_eq!(std::fs::metadata(out.path().join("plain")).unwrap().permissions().mode() & 0o111, 0);
    assert_eq!(std::fs::read(out.path().join("sub/dir/f")).unwrap(), b"f\n");
    assert_eq!(std::fs::read_link(out.path().join("link")).unwrap(), Path::new("plain"));
    assert!(f.vcs.export_tree("nope", out.path()).is_err());
}

// ---------------------------------------------------------------- (c) (d) (e): still the binary

fn init_with_binary(dir: &Path) {
    git_in(dir, &["init", "-q", "-b", "main"]);
    git_in(dir, &["config", "user.name", "Ann"]);
    git_in(dir, &["config", "user.email", "ann@example.com"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
}

fn write_commit(dir: &Path, file: &str, text: &str, msg: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git_in(dir, &["add", file]);
    git_in(dir, &["commit", "-q", "-m", msg]);
}

#[test]
fn worktrees_status_and_reset() {
    let d = tempfile::tempdir().unwrap();
    init_with_binary(d.path());
    write_commit(d.path(), "a", "1\n", "one");
    write_commit(d.path(), "a", "2\n", "two");
    let v = LibgitVcs::open(d.path()).unwrap();
    let wts = v.worktrees().unwrap();
    assert_eq!(wts.len(), 1);
    assert_eq!(wts[0].branch.as_deref(), Some("main"));
    assert!(!wts[0].prunable);
    assert!(v.dirty(d.path()).unwrap().is_empty());
    std::fs::write(d.path().join("a"), "edited\n").unwrap();
    std::fs::write(d.path().join("new"), "n\n").unwrap();
    let st = v.dirty(d.path()).unwrap();
    assert_eq!(st.len(), 2);
    assert!(st.iter().any(|e| e.path == "a" && !e.untracked() && e.worktree == 'M'));
    assert!(st.iter().any(|e| e.path == "new" && e.untracked()));
    // a scratch worktree at the first commit, then gone
    let at = tempfile::tempdir().unwrap();
    let wt = at.path().join("wt");
    v.worktree_add(&wt, "main~1").unwrap();
    assert_eq!(std::fs::read_to_string(wt.join("a")).unwrap(), "1\n");
    assert_eq!(v.worktrees().unwrap().len(), 2);
    assert!(v.worktrees().unwrap().iter().any(|w| w.branch.is_none() && !w.head.is_empty()));
    v.reset_hard(&wt, "main").unwrap();
    assert_eq!(std::fs::read_to_string(wt.join("a")).unwrap(), "2\n");
    v.worktree_remove(&wt).unwrap();
    assert_eq!(v.worktrees().unwrap().len(), 1);
    assert!(v.reset_hard(d.path(), "nope").is_err());
    assert!(v.worktree_add(&at.path().join("x"), "nope").is_err());
}

#[test]
fn merges_and_replays() {
    let d = tempfile::tempdir().unwrap();
    init_with_binary(d.path());
    write_commit(d.path(), "f", "1\n2\n3\n", "base");
    git_in(d.path(), &["branch", "side"]);
    write_commit(d.path(), "f", "1\n2\n3\nmain\n", "main edit");
    write_commit(d.path(), "m", "main only\n", "main file");
    git_in(d.path(), &["checkout", "-q", "side"]);
    write_commit(d.path(), "f", "side\n2\n3\n", "side edit");
    write_commit(d.path(), "s", "side only\n", "side file");
    let v = LibgitVcs::open(d.path()).unwrap();
    // a clean merge, with its tree
    let m = v.merge("side", "main").unwrap();
    assert!(m.conflicts.is_empty());
    assert_eq!(m.tree, git_in(d.path(), &["merge-tree", "--write-tree", "side", "main"]).trim());
    // the same merge over the shared base
    assert_eq!(v.merge_over("main~2", "side", "main").unwrap(), Some(m.tree.clone()));
    // a conflicting merge names the path and the three versions
    write_commit(d.path(), "f", "side\n2\n3\nclash\n", "side clash");
    let c = v.merge("side", "main").unwrap();
    assert_eq!(c.conflicts.len(), 1);
    assert_eq!(c.conflicts[0].path, "f");
    let (b, o, t) = (c.conflicts[0].base.clone().unwrap(), c.conflicts[0].ours.clone().unwrap(), c.conflicts[0].theirs.clone().unwrap());
    assert_eq!(v.read_text_at(&b.id, "").is_err(), true);
    assert_eq!((b.mode.as_str(), o.mode.as_str(), t.mode.as_str()), ("100644", "100644", "100644"));
    assert_eq!(v.merge_over("main~2", "side", "main").unwrap(), None);
    assert!(v.merge("side", "nope").is_err());
    // replaying side's commits over main in a scratch worktree: conflicts, abandoned and put back
    let at = tempfile::tempdir().unwrap();
    let wt = at.path().join("wt");
    v.worktree_add(&wt, "side").unwrap();
    match v.replay(&wt, "main").unwrap() {
        Replay::Conflicted { paths, stopped_at, .. } => {
            assert_eq!(paths, vec!["f"]);
            assert!(stopped_at.is_some());
        }
        r => panic!("expected a conflict, got {r:?}"),
    }
    assert!(!wt.join(".git/rebase-merge").exists());
    v.worktree_remove(&wt).unwrap();
    // without the clash the replay completes, onto main
    git_in(d.path(), &["reset", "-q", "--hard", "side~1"]);
    v.worktree_add(&wt, "side").unwrap();
    match v.replay(&wt, "main").unwrap() {
        Replay::Done(tip) => {
            assert_eq!(v.resolve_commit("HEAD").unwrap().to_string().len(), 40);
            assert!(v.is_ancestor("main", &tip));
            assert_eq!(v.change(&tip).unwrap().subject(), "side file");
        }
        r => panic!("expected a clean replay, got {r:?}"),
    }
    v.worktree_remove(&wt).unwrap();
}

#[test]
fn remotes_fetch_lease_and_push() {
    let root = tempfile::tempdir().unwrap();
    let bare = root.path().join("remote.git");
    git_in(root.path(), &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
    let one = root.path().join("one");
    let two = root.path().join("two");
    for p in [&one, &two] {
        std::fs::create_dir(p).unwrap();
        init_with_binary(p);
        git_in(p, &["remote", "add", "origin", bare.to_str().unwrap()]);
    }
    write_commit(&one, "a", "1\n", "one");
    git_in(&one, &["push", "-q", "origin", "main"]);
    let v1 = LibgitVcs::open(&one).unwrap();
    let v2 = LibgitVcs::open(&two).unwrap();
    let c1 = v1.resolve_commit("main").unwrap();
    // ls-remote
    assert_eq!(v1.remote_ref("origin", "refs/heads/main").unwrap(), Some(c1.clone()));
    assert_eq!(v1.remote_ref("origin", "refs/heads/none").unwrap(), None);
    // fetch one branch: the commit it is at
    assert_eq!(v2.fetch_branch("origin", "main").unwrap(), c1);
    // fetch into remote-tracking refs, forced
    v2.fetch("origin", &[RefSpec { src: "refs/heads/main".into(), dst: "refs/remotes/origin/main".into(), force: true }]).unwrap();
    assert_eq!(v2.resolve_commit("origin/main").unwrap(), c1);
    v2.fetch_all("origin").unwrap();
    assert!(v2.fetch("origin", &[RefSpec { src: "refs/heads/none".into(), dst: "refs/remotes/origin/none".into(), force: true }]).is_err());
    // push to a new ref: only when absent
    v1.push_leased("origin", "main", "refs/heads/topic", &Lease::Absent).unwrap();
    assert_eq!(v1.remote_ref("origin", "refs/heads/topic").unwrap(), Some(c1.clone()));
    write_commit(&one, "a", "2\n", "two");
    let c2 = v1.resolve_commit("main").unwrap();
    // the lease is wrong: refused, and the remote is as it was
    let wrong = Lease::At(CommitId::new("1".repeat(40)));
    assert!(v1.push_leased("origin", "main", "refs/heads/topic", &wrong).is_err());
    assert!(v1.push_leased("origin", "main", "refs/heads/topic", &Lease::Absent).is_err());
    assert_eq!(v1.remote_ref("origin", "refs/heads/topic").unwrap(), Some(c1.clone()));
    // somebody else moved it: the lease on the old id is refused
    write_commit(&two, "b", "other\n", "other");
    git_in(&two, &["push", "-q", "origin", "main:refs/heads/topic", "--force"]);
    assert!(v1.push_leased("origin", "main", "refs/heads/topic", &Lease::At(c1.clone())).is_err());
    // the right lease wins, even for a non-fast-forward
    let theirs = v1.remote_ref("origin", "refs/heads/topic").unwrap().unwrap();
    v1.push_leased("origin", &c2, "refs/heads/topic", &Lease::At(theirs)).unwrap();
    assert_eq!(v1.remote_ref("origin", "refs/heads/topic").unwrap(), Some(c2));
}

#[test]
fn a_remotes_configured_url() {
    let f = Fx::new();
    f.repo.remote("origin", "https://gitlab.example/g/p.git").unwrap();
    assert_eq!(f.vcs.remote_url("origin").unwrap().as_deref(), Some("https://gitlab.example/g/p.git"));
    assert_eq!(f.git(&["remote", "get-url", "origin"]).trim(), "https://gitlab.example/g/p.git");
    assert_eq!(f.vcs.remote_url("nope").unwrap(), None);
}
