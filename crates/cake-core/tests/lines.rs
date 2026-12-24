//! Lines, not hunks: a plan owns changed lines (docs/reference.md, "What a plan owns: changed
//! lines"). A hunk's lines split between slices: `ice` proves the cut, each step's tree follows the
//! ordering rule (in each hunk's place, the old lines not yet removed in base order, then the added
//! lines applied so far in wip order), and the slices then the fridge rebuild the wip.

use std::path::Path;
use std::process::Command;

use cake_core::bake::bake;
use cake_core::cut::Cut;
use cake_core::diff::{Unit, hunk_range, lines};
use cake_core::lock::{Lock, ice, ice_counted};
use cake_core::resolve::resolve;
use cake_core::tree::units;

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["-c", "commit.gpgsign=false"])
        .args(a)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// The bytes of `path` in `tree`; `None` when the tree has no such file.
fn blob(d: &Path, tree: &str, path: &str) -> Option<Vec<u8>> {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["cat-file", "blob", &format!("{tree}:{path}")])
        .output()
        .unwrap();
    o.status.success().then_some(o.stdout)
}

/// The mode of `path` in `tree`; empty when the tree has no such file.
fn mode(d: &Path, tree: &str, path: &str) -> String {
    git(d, &["ls-tree", tree, "--", path])
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A file: its path, its content in the base and in the wip (`None`: no such file there).
type File<'a> = (&'a str, Option<&'a [u8]>, Option<&'a [u8]>);

/// A repo whose `main` has each file's base content and whose `wip`, one commit on `main`, has its
/// wip content.
fn repo(files: &[File]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.email", "me@x"),
        ("user.name", "me"),
        ("core.autocrlf", "false"),
    ] {
        git(p, &["config", k, v]);
    }
    for (side, msg) in [(0, "base"), (1, "wip")] {
        for (path, base, wip) in files {
            match if side == 0 { base } else { wip } {
                Some(t) => std::fs::write(p.join(path), t).unwrap(),
                None => {
                    let _ = std::fs::remove_file(p.join(path));
                }
            }
        }
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", msg]);
        if side == 0 {
            git(p, &["checkout", "-q", "-b", "wip"]);
        }
    }
    d
}

/// A plan of slices `s1`, `s2`, ... (each standing on the one before) taking `slices[i]`, and a
/// fridge taking `fridge`.
fn plan(slices: &[&[&str]], fridge: &[&str]) -> String {
    let list = |t: &[&str]| {
        t.iter()
            .map(|s| format!("{s:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = String::new();
    for (i, t) in slices.iter().enumerate() {
        out += &format!(
            "[[slice]]\nid = \"s{n}\"\ntitle = \"s{n}\"\ntake = [{}]\n\n",
            list(t),
            n = i + 1
        );
    }
    out + &format!("[fridge]\ntake = [{}]\n", list(fridge))
}

fn wip_tree(p: &Path) -> String {
    git(p, &["rev-parse", "wip^{tree}"])
}

fn iced(p: &Path, plan: &str) -> Lock {
    let cut = Cut::parse(plan).unwrap();
    ice(p, "main", "wip", plan, &cut).unwrap_or_else(|why| panic!("not iced: {why:?}\n{plan}"))
}

/// `f.txt` from `base` to `wip` with its lines split: `s1` then `s2`. Returns `f.txt` after s1,
/// having checked that s2 completes the wip.
fn after_s1(base: Option<&[u8]>, wip: Option<&[u8]>, s1: &[&str], s2: &[&str]) -> Option<Vec<u8>> {
    let d = repo(&[("f.txt", base, wip)]);
    let p = d.path();
    let lock = iced(p, &plan(&[s1, s2], &[]));
    assert_eq!(lock.steps[1].tree, wip_tree(p), "s1 then s2 is the wip");
    assert_eq!(lock.final_tree, wip_tree(p));
    blob(p, &lock.steps[0].tree, "f.txt")
}

#[test]
fn no_newline_at_the_end_of_the_base() {
    // -2 `b` (no newline), +2 `b`, +3 `c`: the base's last line, kept while lines follow it,
    // gets a newline
    let got = after_s1(
        Some(b"a\nb"),
        Some(b"a\nb\nc\n"),
        &["f.txt:+2-3"],
        &["f.txt:-2"],
    );
    assert_eq!(got.as_deref(), Some(&b"a\nb\nb\nc\n"[..]));
    let got = after_s1(
        Some(b"a\nb"),
        Some(b"a\nb\nc\n"),
        &["f.txt:-2"],
        &["f.txt:+2-3"],
    );
    assert_eq!(got.as_deref(), Some(&b"a\n"[..]));
}

#[test]
fn no_newline_at_the_end_of_the_wip() {
    // -2 `b`, +2 `B`, +3 `c` (no newline)
    let got = after_s1(
        Some(b"a\nb\n"),
        Some(b"a\nB\nc"),
        &["f.txt:+3"],
        &["f.txt:-2", "f.txt:+2"],
    );
    assert_eq!(got.as_deref(), Some(&b"a\nb\nc"[..]));
    let got = after_s1(
        Some(b"a\nb\n"),
        Some(b"a\nB\nc"),
        &["f.txt:-2", "f.txt:+2"],
        &["f.txt:+3"],
    );
    assert_eq!(got.as_deref(), Some(&b"a\nB\n"[..]));
}

#[test]
fn crlf_lines_keep_their_carriage_returns() {
    // `a\r\n` becomes `a\n` (one hunk), `b\r\n` becomes `B\r\n` and `c\r\n` (another)
    let got = after_s1(
        Some(b"a\r\nkeep\r\nb\r\n"),
        Some(b"a\nkeep\r\nB\r\nc\r\n"),
        &["f.txt:+1", "f.txt:+4"],
        &["f.txt:-1", "f.txt:-3", "f.txt:+3"],
    );
    assert_eq!(got.as_deref(), Some(&b"a\r\na\nkeep\r\nb\r\nc\r\n"[..]));
}

#[test]
fn a_created_file_appears_with_its_first_applied_line() {
    let got = after_s1(
        None,
        Some(b"x\ny\nz\n"),
        &["f.txt:+2"],
        &["f.txt:+1", "f.txt:+3"],
    );
    assert_eq!(got.as_deref(), Some(&b"y\n"[..]));
    let got = after_s1(None, Some(b"x\ny\nz\n"), &[], &["f.txt"]);
    assert_eq!(got, None, "none of its lines yet: no file");
}

#[test]
fn a_deleted_file_stays_until_its_last_line_goes() {
    let got = after_s1(Some(b"x\ny\nz\n"), None, &["f.txt:-1"], &["f.txt:-2-3"]);
    assert_eq!(got.as_deref(), Some(&b"y\nz\n"[..]));
    let got = after_s1(Some(b"x\ny\nz\n"), None, &["f.txt:-1-3"], &[]);
    assert_eq!(got, None);
}

#[test]
fn an_empty_file_is_one_atom_and_a_file_emptied_is_its_lines() {
    let d = repo(&[
        ("e.txt", None, Some(b"")),
        ("f.txt", Some(b"x\ny\n"), Some(b"")),
    ]);
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let e = us.iter().find(|u| u.path == "e.txt").unwrap();
    assert!(e.whole_file && lines(e).is_empty(), "{e:?}");
    let f = us.iter().find(|u| u.path == "f.txt").unwrap();
    assert_eq!(lines(f).len(), 2, "{f:?}");
    let lock = iced(p, &plan(&[&["e.txt", "f.txt:-2"], &["f.txt:-1"]], &[]));
    assert_eq!(
        blob(p, &lock.steps[0].tree, "e.txt").as_deref(),
        Some(&b""[..])
    );
    assert_eq!(
        blob(p, &lock.steps[0].tree, "f.txt").as_deref(),
        Some(&b"x\n"[..])
    );
    assert_eq!(lock.final_tree, wip_tree(p));
}

#[test]
fn a_change_of_the_final_newline_alone() {
    // -2 `b` (no newline), +2 `b`
    let got = after_s1(Some(b"a\nb"), Some(b"a\nb\n"), &["f.txt:+2"], &["f.txt:-2"]);
    assert_eq!(got.as_deref(), Some(&b"a\nb\nb\n"[..]));
    // -2 `b`, +2 `b` (no newline)
    let got = after_s1(Some(b"a\nb\n"), Some(b"a\nb"), &["f.txt:+2"], &["f.txt:-2"]);
    assert_eq!(got.as_deref(), Some(&b"a\nb\nb"[..]));
    let got = after_s1(Some(b"a\nb\n"), Some(b"a\nb"), &["f.txt:-2"], &["f.txt:+2"]);
    assert_eq!(got.as_deref(), Some(&b"a\n"[..]));
}

#[test]
fn a_file_takes_the_wips_path_and_mode_with_its_first_applied_line() {
    // old.txt becomes new.txt with lines 2 and 9 changed: one rename, two hunks
    let text = |two: &str, nine: &str| -> Vec<u8> {
        let line = |n: usize| match n {
            2 => format!("line {two}\n"),
            9 => format!("line {nine}\n"),
            n => format!("line {n}\n"),
        };
        (1..=10).map(line).collect::<String>().into_bytes()
    };
    let base = text("2", "9");
    let d = repo(&[
        ("old.txt", Some(&base), None),
        ("new.txt", None, Some(&text("TWO", "NINE"))),
        ("g.txt", Some(b"g\n"), Some(b"G\n")),
    ]);
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let hunks: Vec<String> = us
        .iter()
        .filter(|u| u.path == "new.txt" && !u.whole_file)
        .map(|u| format!("new.txt#{}", u.id))
        .collect();
    assert_eq!(hunks.len(), 2, "a rename with two hunks: {us:?}");
    // none of its lines in s1: the base's file at the base's path
    let lock = iced(p, &plan(&[&["g.txt"], &["new.txt"]], &[]));
    assert_eq!(blob(p, &lock.steps[0].tree, "old.txt"), Some(base));
    assert_eq!(blob(p, &lock.steps[0].tree, "new.txt"), None);
    assert_eq!(lock.final_tree, wip_tree(p));
    // its first hunk in s1, by hunk or by lines: s1 has it at the new path, the old one gone
    let ways: [&[&str]; 2] = [&[hunks[0].as_str()], &["new.txt:-2", "new.txt:+2"]];
    for s1 in ways {
        let lock = iced(p, &plan(&[s1, &["g.txt", "new.txt"]], &[]));
        assert_eq!(blob(p, &lock.steps[0].tree, "old.txt"), None, "{s1:?}");
        assert_eq!(
            blob(p, &lock.steps[0].tree, "new.txt"),
            Some(text("TWO", "9")),
            "{s1:?}"
        );
        assert_eq!(lock.final_tree, wip_tree(p), "{s1:?}");
    }

    // f.txt becomes executable, with one hunk: -2 `b`, +2 `B`, +3 `c`
    let d = repo(&[
        ("f.txt", Some(b"a\nb\n"), Some(b"a\nB\nc\n")),
        ("g.txt", Some(b"g\n"), Some(b"G\n")),
    ]);
    let p = d.path();
    git(p, &["update-index", "--chmod=+x", "f.txt"]);
    git(p, &["commit", "-q", "--amend", "--no-edit"]);
    let lock = iced(p, &plan(&[&["g.txt"], &["f.txt:+3"], &["f.txt"]], &[]));
    assert_eq!(mode(p, &lock.steps[0].tree, "f.txt"), "100644");
    assert_eq!(mode(p, &lock.steps[1].tree, "f.txt"), "100755");
    assert_eq!(
        blob(p, &lock.steps[1].tree, "f.txt").as_deref(),
        Some(&b"a\nb\nc\n"[..])
    );
    assert_eq!(lock.final_tree, wip_tree(p));
}

#[test]
fn problems_name_the_lines() {
    let d = repo(&[("f.txt", Some(b"a\n"), Some(b"a\nb\nc\n"))]);
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    assert_eq!(us.len(), 1, "{us:?}");
    let id = us[0].id.clone();
    let why = |plan: String| -> Vec<String> {
        resolve(&us, &Cut::parse(&plan).unwrap())
            .unwrap_err()
            .iter()
            .map(|x| x.to_string())
            .collect()
    };
    assert_eq!(
        why(plan(&[&["f.txt:+2"]], &[])),
        [format!("unassigned: f.txt:+3 in f.txt#{id}")]
    );
    // the whole hunk is named as a hunk, as before lines
    assert_eq!(why(plan(&[&[]], &[])), [format!("unassigned: f.txt#{id}")]);
    let contested = format!("contested: f.txt:+3 in f.txt#{id} claimed by s1, s2");
    assert_eq!(
        why(plan(&[&["f.txt:+2-3"], &["f.txt:+3"]], &[])),
        [contested.clone()]
    );
    // a hunk selector claims each of its lines as strongly as a line selector: still contested,
    // plan order does not settle it
    let hunk = format!("f.txt#{id}");
    assert_eq!(
        why(plan(&[&[hunk.as_str()], &["f.txt:+3"]], &[])),
        [contested]
    );
    assert_eq!(
        why(plan(&[&["f.txt:+2-3", "f.txt:+9"]], &[])),
        ["s1: line selector f.txt:+9 matches nothing in the diff"]
    );
    // a line selector beats a path, which beats a glob
    let cut = Cut::parse(&plan(&[&["*.txt"], &["f.txt"], &["f.txt:+3"]], &[])).unwrap();
    let owned = resolve(&us, &cut).unwrap();
    assert_eq!(
        owned.split(0),
        Some(&["s2".to_string(), "s3".to_string()][..])
    );
}

#[test]
fn two_slices_split_one_hunk_by_lines_ice_proves_it_and_bake_makes_two_commits() {
    // one hunk adds b and c: s1 takes b's line, s2 c's
    let d = repo(&[(
        "f.txt",
        Some(b"fn a() {}\n"),
        Some(b"fn a() {}\nfn b() {}\nfn c() {}\n"),
    )]);
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    assert_eq!(us.len(), 1, "one hunk: {us:?}");
    let text = plan(&[&["f.txt:+2"], &["f.txt:+3"]], &[]);
    let cut = Cut::parse(&text).unwrap();
    let lock = iced(p, &text);
    assert_eq!(
        blob(p, &lock.steps[0].tree, "f.txt").as_deref(),
        Some(&b"fn a() {}\nfn b() {}\n"[..])
    );
    assert_eq!(lock.steps[1].tree, wip_tree(p));
    // `show` names the lines each slice holds of the hunk
    let shown = cake_core::plan::show(&us, &cut).unwrap();
    assert_eq!(shown[0].hunks[0].lines, ["f.txt:+2"]);
    assert_eq!(shown[1].hunks[0].lines, ["f.txt:+3"]);
    let b = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| format!("pr/{id}"),
        None,
        None,
    )
    .unwrap();
    assert_eq!(b.len(), 2);
    assert_eq!(b[0].parent, git(p, &["rev-parse", "main"]));
    assert_eq!(b[1].parent, b[0].commit);
    for (k, x) in b.iter().enumerate() {
        assert_eq!(
            git(p, &["rev-parse", &format!("{}^{{tree}}", x.commit)]),
            lock.steps[k].tree,
            "{}",
            x.slice
        );
    }
    assert_eq!(
        git(p, &["show", &format!("{}:f.txt", b[0].commit)]),
        "fn a() {}\nfn b() {}"
    );
    assert_eq!(
        git(p, &["show", &format!("{}:f.txt", b[1].commit)]),
        "fn a() {}\nfn b() {}\nfn c() {}"
    );
}

#[test]
fn ice_counts_every_changed_line_in_exactly_one_owner() {
    // one hunk adds b, c and d: s1 takes b, s2 c (and all of the new g.txt), the fridge d
    let d = repo(&[
        ("f.txt", Some(b"a\n"), Some(b"a\nb\nc\nd\n")),
        ("g.txt", None, Some(b"x\ny\n")),
    ]);
    let p = d.path();
    let text = plan(&[&["f.txt:+2"], &["f.txt:+3", "g.txt"]], &["f.txt:+4"]);
    let cut = Cut::parse(&text).unwrap();
    let (lock, c) = ice_counted(p, "main", "wip", &text, &cut).unwrap();
    let c = c.expect("a plan of takes is counted");
    assert_eq!(c.lines, 5);
    assert_eq!(
        c.held,
        [("s1".to_string(), 1), ("s2".to_string(), 3), ("fridge".to_string(), 1)]
    );
    assert_eq!(c.left_over(), 0);
    assert!(c.exact());
    assert_eq!(lock, iced(p, &text), "the lock is ice's own");
}

/// splitmix64: seeded, so a failing case runs again by its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn odds(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// Few distinct words, so the diff has ambiguous alignments to choose from.
const WORDS: [&str; 8] = ["alpha", "beta", "gamma", "", "{", "}", "x", "alpha beta"];

/// A line with its newline (`\r\n` one time in five).
fn line(r: &mut Rng) -> Vec<u8> {
    let mut l = WORDS[r.below(WORDS.len())].as_bytes().to_vec();
    l.extend_from_slice(if r.odds(20) { b"\r\n" } else { b"\n" });
    l
}

fn lines_of(r: &mut Rng, most: usize) -> Vec<Vec<u8>> {
    let n = r.below(most + 1);
    (0..n).map(|_| line(r)).collect()
}

/// The base's lines kept, deleted, replaced (by one or two lines) or with a line inserted before
/// them, and up to two lines added at the end.
fn edit(base: &[Vec<u8>], r: &mut Rng) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for l in base {
        match r.below(100) {
            0..55 => out.push(l.clone()),
            55..70 => {}
            70..85 => {
                for _ in 0..1 + r.below(2) {
                    out.push(line(r));
                }
            }
            _ => {
                out.push(line(r));
                out.push(l.clone());
            }
        }
    }
    for _ in 0..r.below(3) {
        out.push(line(r));
    }
    out
}

/// Lines into a file whose last line, one time in four, has no newline (a `\r\n` line keeps its
/// `\r`).
fn join(ls: Vec<Vec<u8>>, r: &mut Rng) -> Vec<u8> {
    let mut f = ls.concat();
    if !f.is_empty() && r.odds(25) {
        f.pop();
    }
    f
}

/// What the ordering rule says a file is after a step, from its units (in diff order), each with
/// which of its lines are applied (one flag for a unit that is one atom).
fn by_rule(base: Option<&[u8]>, wip: Option<&[u8]>, us: &[(&Unit, Vec<bool>)]) -> Option<Vec<u8>> {
    if !us.iter().any(|(_, a)| a.iter().any(|&x| x)) {
        return base.map(<[u8]>::to_vec);
    }
    if us.iter().all(|(u, _)| lines(u).is_empty()) {
        return wip.map(<[u8]>::to_vec);
    }
    if wip.is_none() && us.iter().all(|(_, a)| a.iter().all(|&x| x)) {
        return None;
    }
    let base = base.unwrap_or_default();
    let old: Vec<&[u8]> = base.split_inclusive(|&c| c == b'\n').collect();
    let mut file: Vec<Vec<u8>> = vec![];
    let mut pos = 0;
    for (u, applied) in us {
        let (a, k, _, _) = hunk_range(u.body.lines().next().unwrap()).unwrap();
        let start = if k == 0 { a } else { a - 1 };
        file.extend(old[pos..start].iter().map(|l| l.to_vec()));
        let ls = lines(u);
        // the old lines not yet removed, in base order
        for (l, _) in ls.iter().zip(applied).filter(|(l, x)| !l.added && !**x) {
            file.push(old[l.n - 1].to_vec());
        }
        // then the added lines applied so far, in wip order
        for (l, _) in ls.iter().zip(applied).filter(|(l, x)| l.added && **x) {
            let mut v = l.text.as_bytes().to_vec();
            if l.eol {
                v.push(b'\n');
            }
            file.push(v);
        }
        pos = start + k;
    }
    file.extend(old[pos..].iter().map(|l| l.to_vec()));
    // a line with no newline gets one when another line follows it
    let n = file.len();
    Some(
        file.into_iter()
            .enumerate()
            .flat_map(|(i, mut l)| {
                if i + 1 < n && l.last() != Some(&b'\n') {
                    l.push(b'\n');
                }
                l
            })
            .collect(),
    )
}

fn txt(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// One random cake: two files edited, and one created or one deleted (never both, so no rename),
/// with every changed line given to one of 1 to 4 slices or the fridge. It must ice, rebuild the
/// wip, and every step's files must be what the ordering rule says.
fn random_case(seed: u64) -> Result<(), String> {
    let mut r = Rng(seed);
    let mut files: Vec<(&str, Option<Vec<u8>>, Option<Vec<u8>>)> = vec![];
    for name in ["a.txt", "b.txt"] {
        let base = lines_of(&mut r, 7);
        let wip = edit(&base, &mut r);
        files.push((name, Some(join(base, &mut r)), Some(join(wip, &mut r))));
    }
    match r.below(4) {
        0 => {
            let w = lines_of(&mut r, 5);
            files.push(("c.txt", None, Some(join(w, &mut r))));
        }
        1 => {
            let b = lines_of(&mut r, 5);
            files.push(("d.txt", Some(join(b, &mut r)), None));
        }
        _ => {}
    }
    let refs: Vec<File> = files
        .iter()
        .map(|(p, b, w)| (*p, b.as_deref(), w.as_deref()))
        .collect();
    let d = repo(&refs);
    let p = d.path();
    let us = units(p, "main", "wip").map_err(|e| e.to_string())?;
    // slices 0..k, then the fridge (k)
    let k = 1 + r.below(4);
    let mut takes: Vec<Vec<String>> = vec![vec![]; k + 1];
    // each unit's owner per changed line, or its one owner when it is one atom
    let mut own: Vec<Vec<usize>> = vec![];
    for u in &us {
        let ls = lines(u);
        if ls.is_empty() {
            let o = r.below(k + 1);
            takes[o].push(format!("{}#{}", u.path, u.id));
            own.push(vec![o]);
            continue;
        }
        let mut os = vec![];
        for l in &ls {
            let o = r.below(k + 1);
            let side = if l.added { '+' } else { '-' };
            takes[o].push(format!("{}:{side}{}", u.path, l.n));
            os.push(o);
        }
        own.push(os);
    }
    let strs: Vec<Vec<&str>> = takes
        .iter()
        .map(|t| t.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = strs[..k].iter().map(Vec::as_slice).collect();
    let text = plan(&slices, &strs[k]);
    let cut = Cut::parse(&text).map_err(|e| e.to_string())?;
    let lock =
        ice(p, "main", "wip", &text, &cut).map_err(|why| format!("not iced: {why:?}\n{text}"))?;
    let want = wip_tree(p);
    if lock.final_tree != want {
        return Err(format!(
            "the final tree {} is not the wip's {want}\n{text}",
            lock.final_tree
        ));
    }
    for (step, s) in lock.steps.iter().enumerate() {
        for (path, base, wip) in &files {
            let mine: Vec<(&Unit, Vec<bool>)> = us
                .iter()
                .zip(&own)
                .filter(|(u, _)| u.path == *path)
                .map(|(u, os)| (u, os.iter().map(|&o| o <= step).collect()))
                .collect();
            let rule = by_rule(base.as_deref(), wip.as_deref(), &mine);
            let got = blob(p, &s.tree, path);
            if got != rule {
                return Err(format!(
                    "after {} (step {step}) {path} is {:?}; the rule says {:?}\nbase {:?}\nwip {:?}\n{text}",
                    s.owner,
                    got.as_deref().map(txt),
                    rule.as_deref().map(txt),
                    base.as_deref().map(txt),
                    wip.as_deref().map(txt),
                ));
            }
        }
    }
    Ok(())
}

/// The seed and the number of random cakes: case `i` runs with seed `SEED + i`.
const SEED: u64 = 20_261_203;
const CASES: u64 = 100;

#[test]
fn random_cuts_of_random_diffs_follow_the_ordering_rule_and_rebuild_the_wip() {
    for i in 0..CASES {
        if let Err(e) = random_case(SEED + i) {
            panic!("seed {} (case {i}): {e}", SEED + i);
        }
    }
}
