use cake_core::cut::Cut;
use cake_core::diff::Unit;
use cake_core::records::{fileset_to_take, parse_record, paths_block, plan};
use cake_core::resolve::resolve;

fn unit(path: &str) -> Unit {
    Unit {
        path: path.into(),
        id: "000000000000".into(),
        header: String::new(),
        body: String::new(),
        whole_file: true,
    }
}

const REC: &str = "# fix(convo): keep breakdowns\n\nStatus: opened #359 (draft) · Base: main · Independent\n\nPaths (jj fileset, one pattern per line):\n```\ncrates/a/src/lib.rs\nglob:\"docs/**\"\n\"crates/b\"\n```\n";

#[test]
fn a_record_gives_title_base_body_and_paths() {
    let r = parse_record("01-convo", REC);
    assert_eq!(r.id, "pr/01-convo");
    assert_eq!(r.title, "fix(convo): keep breakdowns");
    assert_eq!(r.base.as_deref(), Some("main"));
    // the body is the whole record, as pr/open.sh sends it
    assert_eq!(r.body, REC);
    assert_eq!(
        r.paths,
        ["crates/a/src/lib.rs", "glob:\"docs/**\"", "\"crates/b\""]
    );
    assert!(paths_block("# no paths\n").is_empty());
}

#[test]
fn jj_fileset_patterns_become_cake_selectors() {
    let paths = ["crates/a/src/lib.rs", "crates/b/x.rs", "docs/y.md"];
    assert_eq!(
        fileset_to_take("crates/a/src/lib.rs", &paths).unwrap(),
        ["crates/a/src/lib.rs"]
    );
    // a bare path is a directory prefix in jj
    assert_eq!(
        fileset_to_take("\"crates/b\"", &paths).unwrap(),
        ["crates/b/**"]
    );
    assert_eq!(
        fileset_to_take("glob:\"docs/**\"", &paths).unwrap(),
        ["docs/**"]
    );
    assert_eq!(fileset_to_take("a | b", &paths), None);
}

#[test]
fn a_shared_file_stays_with_the_earliest_record_and_leftovers_go_to_the_fridge() {
    let units = [
        unit("crates/a/src/lib.rs"),
        unit("crates/b/x.rs"),
        unit("docs/y.md"),
        unit("z.txt"),
    ];
    let r1 = parse_record("01-a", REC);
    // 02 names lib.rs exactly and crates/** by glob: by strength cake would give lib.rs to 02
    let r2 = parse_record(
        "02-b",
        "# b\n\nStatus: x · Base: pr/01-a\n\nPaths (x):\n```\ncrates/a/src/lib.rs\nglob:\"crates/**\"\n```\n",
    );
    let r3 = parse_record("03-c", "# not cut\n\nStatus: planned · Base: main\n");
    let (text, rep) = plan(
        &[r1, r2, r3],
        &["glob:\"docs/**\"".into()],
        &units,
        "origin/main",
        false,
    );
    assert_eq!(rep.slices, ["pr/01-a", "pr/02-b"]);
    assert_eq!(rep.not_cut, ["pr/03-c"]);
    assert_eq!(rep.leftovers, ["z.txt"]);
    let cut = Cut::parse(&text).unwrap();
    assert_eq!(cut.slices[1].base.as_deref(), Some("pr/01-a"));
    let owned = resolve(&units, &cut).expect("iced as drafted");
    assert_eq!(owned["pr/01-a"], [0, 1, 2]);
    assert_eq!(owned["fridge"], [3]);
    assert!(!owned.contains_key("pr/02-b"));
}

#[test]
fn linear_stacks_every_record_on_the_one_before_as_cut_sh_does() {
    let units = [unit("a.rs"), unit("b.rs"), unit("c.rs")];
    let rec = |stem: &str, base: &str, path: &str| {
        parse_record(
            stem,
            &format!("# {stem}\n\nStatus: draft · Base: {base}\n\nPaths (x):\n```\n{path}\n```\n"),
        )
    };
    // the Base: lines say 01 and 02 are both on main and 03 on 01: pr/cut.sh still splits them in
    // order, each on the one before
    let recs = [
        rec("01-a", "main", "a.rs"),
        rec("02-b", "main", "b.rs"),
        rec("03-c", "pr/01-a", "c.rs"),
    ];
    let (text, rep) = plan(&recs, &[], &units, "77dc16a", true);
    let cut = Cut::parse(&text).unwrap();
    assert!(cut.slices.iter().all(|s| s.base.is_none()), "{text}");
    assert!(rep.base_unresolved.is_empty());
    // nothing of the record is copied as the body (cake serve pr derives it); drafts, as pr/open.sh
    assert!(cut.slices.iter().all(|s| s.body.is_none()), "{text}");
    assert!(cut.slices.iter().all(|s| s.draft == Some(true)));
    // the ids are the branch names; PRs on the base go into main
    assert_eq!(cut.meta.head_prefix.as_deref(), Some(""));
    assert_eq!(cut.meta.trunk.as_deref(), Some("main"));
    // without linear the Base: lines decide
    let (text, _) = plan(&recs, &[], &units, "77dc16a", false);
    let cut = Cut::parse(&text).unwrap();
    assert_eq!(cut.slices[1].base.as_deref(), Some("main"));
    assert_eq!(cut.slices[2].base.as_deref(), Some("pr/01-a"));
}

#[test]
fn a_records_proves_list_moves_into_the_plan() {
    let units = [unit("a.rs")];
    let r = parse_record(
        "01-a",
        "# a\n\nStatus: draft · Base: main\n\n## Proves\n- totals keep breakdowns → test_total_usage_breakdowns_round_trip\n* a second claim\n\n## Why\n- not a claim\n\nPaths (x):\n```\na.rs\n```\n",
    );
    assert_eq!(
        r.proves,
        [
            "totals keep breakdowns → test_total_usage_breakdowns_round_trip",
            "a second claim"
        ]
    );
    let (text, _) = plan(&[r], &[], &units, "main", true);
    assert_eq!(
        Cut::parse(&text).unwrap().slices[0].proves.len(),
        2,
        "{text}"
    );
}
