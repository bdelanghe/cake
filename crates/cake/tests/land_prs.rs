//! `cake land --queue` / `--prs` lands ordinary pull requests, end to end and offline: a bare
//! origin on disk, a stand-in gh that answers from it and from a few files and squash-merges in
//! it, and a stand-in signing program that git runs for `commit-tree -S`. No test reaches GitHub
//! or a real key: git's global configuration is replaced for every command here.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

/// The stand-in gh. cake calls `gh api -X METHOD path -i [--input -]`, or `gh api graphql -i
/// --input -`. Every call is a line of the log; "verified" is whether the commit origin holds
/// carries a signature; a merge is a squash made in origin, refused unless it names the head.
const GH: &str = r#"#!/bin/sh
D='@D@'
O='@O@'
echo "$*" >> "$D/gh.log"
body=$(cat)
reply() { printf 'HTTP/2.0 %s\n\n' "$1"; }
if [ "$2" = graphql ]; then
  n=$(printf '%s' "$body" | sed -n 's/.*"id":"PR_\([0-9]*\)".*/\1/p')
  echo false > "$D/pr/$n/draft"
  reply '200 OK'
  printf '{"data":{"markPullRequestReadyForReview":{"pullRequest":{"isDraft":false}}}}'
  exit 0
fi
method=$3
path=${4%%\?*}
case "$method $path" in
  'GET repos/o/r')
    reply '200 OK'; printf '{"default_branch":"main","full_name":"o/r"}' ;;
  'GET repos/o/r/rules/branches/main')
    reply '200 OK'; cat "$D/rules.json" ;;
  'GET repos/o/r/commits/'*'/check-runs')
    reply '200 OK'; cat "$D/checks.json" ;;
  'GET repos/o/r/commits/'*)
    sha=${path##*/}
    if git -C "$O" cat-file commit "$sha" 2>/dev/null | sed '/^$/q' | grep -q '^gpgsig '; then v=true; why=valid; else v=false; why=unsigned; fi
    reply '200 OK'; printf '{"sha":"%s","commit":{"verification":{"verified":%s,"reason":"%s"}}}' "$sha" "$v" "$why" ;;
  'PUT repos/o/r/pulls/'*'/merge')
    n=${path%/merge}; n=${n##*/}; d="$D/pr/$n"
    printf '%s' "$body" > "$D/merge-$n.json"
    sha=$(printf '%s' "$body" | sed -n 's/.*"sha":"\([0-9a-f]*\)".*/\1/p')
    branch=$(cat "$d/branch")
    if [ "$sha" != "$(git -C "$O" rev-parse -q --verify "refs/heads/$branch")" ]; then
      reply '409 Conflict'; printf '{"message":"Head branch was modified. Review and try the merge again."}'; exit 0
    fi
    tip=$(git -C "$O" rev-parse refs/heads/main)
    tree=$(git -C "$O" merge-tree --write-tree --merge-base="$(git -C "$O" merge-base "$tip" "$sha")" "$tip" "$sha" | head -n 1)
    new=$(git -C "$O" -c user.name=GitHub -c user.email=noreply@github.com commit-tree -p "$tip" -m "squash of #$n" "$tree")
    git -C "$O" update-ref refs/heads/main "$new"
    echo merged > "$d/state"; echo "$sha" > "$d/head"
    reply '200 OK'; printf '{"merged":true,"sha":"%s"}' "$new" ;;
  'PATCH repos/o/r/pulls/'*)
    n=${path##*/}
    printf '%s' "$body" | sed -n 's/.*"base":"\([^"]*\)".*/\1/p' > "$D/pr/$n/base"
    reply '200 OK'; printf '{"number":%s}' "$n" ;;
  'GET repos/o/r/pulls/'*)
    n=${path##*/}; d="$D/pr/$n"
    if [ ! -d "$d" ]; then reply '404 Not Found'; printf '{"message":"Not Found"}'; exit 0; fi
    branch=$(cat "$d/branch")
    if [ -f "$d/head" ]; then head=$(cat "$d/head"); else head=$(git -C "$O" rev-parse -q --verify "refs/heads/$branch"); fi
    state=open; merged=false
    case "$(cat "$d/state")" in merged) state=closed; merged=true ;; closed) state=closed ;; esac
    reply '200 OK'
    printf '{"number":%s,"state":"%s","merged":%s,"title":"%s","draft":%s,"node_id":"PR_%s","mergeable_state":"%s","head":{"ref":"%s","sha":"%s","repo":{"full_name":"o/r"}},"base":{"ref":"%s"}}' \
      "$n" "$state" "$merged" "$(cat "$d/title")" "$(cat "$d/draft")" "$n" "$(cat "$d/mergeable")" "$branch" "$head" "$(cat "$d/base")" ;;
  *)
    reply '404 Not Found'; printf '{"message":"Not Found"}' ;;
esac
"#;

/// The stand-in for the user's signing program (git's `gpg.program`): git gets the status line
/// it looks for and a signature, and the log gets a `SIGN` line, in order with gh's calls.
const SIGNER: &str = r#"#!/bin/sh
cat > /dev/null
echo SIGN >> '@D@/gh.log'
printf '[GNUPG:] BEGIN_SIGNING H8\n[GNUPG:] SIG_CREATED D 1 8 00 1 STANDIN\n' >&2
printf -- '-----BEGIN PGP SIGNATURE-----\n\nc3RhbmQtaW4=\n-----END PGP SIGNATURE-----\n'
"#;

struct World {
    _d: tempfile::TempDir,
    dir: PathBuf,
    /// what the stand-in gh answers from
    data: PathBuf,
    /// the bare repository that stands for GitHub's
    origin: PathBuf,
    /// a checkout the test writes pull request branches in
    seed: PathBuf,
    gh: PathBuf,
    config: PathBuf,
}

/// An executable script, safe to run at once: running a script this thread just wrote fails with
/// ETXTBSY while another test's fork still holds a copy of the write descriptor, so wait that out.
fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(path).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
}

/// A check-runs reply of these runs (id, name, status, conclusion), shaped like a recorded one.
fn checks(runs: &[(i64, &str, &str, Option<&str>)]) -> String {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cake-gh/tests/golden/github/cake/check-runs-74690c0.json");
    let recorded: Value = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    let list: Vec<Value> = runs
        .iter()
        .map(|(id, name, status, conclusion)| {
            let mut r = recorded["check_runs"][0].clone();
            r["id"] = json!(id);
            r["name"] = json!(name);
            r["status"] = json!(status);
            r["conclusion"] = json!(conclusion);
            r
        })
        .collect();
    json!({ "total_count": list.len(), "check_runs": list }).to_string()
}

/// GitHub's repository `o/r`: a `main` with one commit, rules that require the check `test`, and
/// a green `test` on every commit. No pull request yet.
fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().to_path_buf();
    let (data, origin, seed) = (dir.join("github"), dir.join("origin.git"), dir.join("seed"));
    std::fs::create_dir_all(data.join("pr")).unwrap();
    let (gh, signer, config) = (dir.join("gh"), dir.join("signer"), dir.join("gitconfig"));
    let place = |text: &str| {
        text.replace("@D@", &data.to_string_lossy())
            .replace("@O@", &origin.to_string_lossy())
    };
    script(&gh, &place(GH));
    script(&signer, &place(SIGNER));
    let _ = std::fs::remove_file(data.join("gh.log"));
    std::fs::write(
        &config,
        format!(
            "[user]\n\tname = Test Signer\n\temail = signer@example.com\n[gpg]\n\tprogram = \"{}\"\n[init]\n\tdefaultBranch = main\n",
            signer.display()
        ),
    )
    .unwrap();
    std::fs::write(
        data.join("rules.json"),
        json!([{
            "type": "required_status_checks",
            "parameters": {
                "strict_required_status_checks_policy": false,
                "required_status_checks": [{ "context": "test" }],
            },
        }])
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("success"))]),
    )
    .unwrap();
    let w = World {
        _d: d,
        dir,
        data,
        origin,
        seed,
        gh,
        config,
    };
    w.git(&w.dir, &["init", "-q", "--bare", "origin.git"]);
    w.git(&w.dir, &["init", "-q", "seed"]);
    std::fs::write(w.seed.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    w.git(&w.seed, &["add", "-A"]);
    w.git(&w.seed, &["commit", "-q", "-m", "base"]);
    w.git(
        &w.seed,
        &["push", "-q", &w.origin.to_string_lossy(), "HEAD:refs/heads/main"],
    );
    w
}

impl World {
    /// git, under the test's own global configuration and nothing of the machine's.
    fn git(&self, at: &Path, a: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(at)
            .args(a)
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {a:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A branch on origin: `from` (a branch of the seed checkout) plus one unsigned commit that
    /// writes `files`. The commit.
    fn branch(&self, name: &str, from: &str, files: &[(&str, &str)], subject: &str) -> String {
        self.git(&self.seed, &["checkout", "-q", "-B", name, from]);
        for (file, text) in files {
            std::fs::write(self.seed.join(file), text).unwrap();
        }
        self.git(&self.seed, &["add", "-A"]);
        self.git(&self.seed, &["commit", "-q", "-m", subject]);
        self.git(
            &self.seed,
            &[
                "push",
                "-q",
                "-f",
                &self.origin.to_string_lossy(),
                &format!("HEAD:refs/heads/{name}"),
            ],
        );
        self.git(&self.seed, &["rev-parse", "HEAD"])
    }

    /// An open pull request of `branch`.
    fn pr(&self, n: u64, title: &str, branch: &str, base: &str, draft: bool) {
        std::fs::create_dir_all(self.data.join("pr").join(n.to_string())).unwrap();
        self.set(n, "state", "open");
        self.set(n, "title", title);
        self.set(n, "branch", branch);
        self.set(n, "base", base);
        self.set(n, "draft", if draft { "true" } else { "false" });
        self.set(n, "mergeable", "clean");
    }

    /// One thing GitHub says of a pull request (`mergeable`, or `head`: the head it still shows).
    fn set(&self, n: u64, key: &str, value: &str) {
        std::fs::write(self.data.join("pr").join(n.to_string()).join(key), value).unwrap();
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// `cake land --github gh --state <state> <args>`, with every sleep cut to nothing.
    fn land(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(&self.dir)
            .env("CAKE_GH", &self.gh)
            .env("CAKE_LAND_REMOTE", &self.origin)
            .env("CAKE_LAND_POLL_MS", "0")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["land", "--github", "gh"])
            .arg("--state")
            .arg(self.state())
            .args(args)
            .output()
            .unwrap()
    }

    /// The log: gh's calls and the signer's `SIGN` lines, in order.
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.data.join("gh.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn signatures(&self) -> usize {
        self.log().iter().filter(|l| *l == "SIGN").count()
    }

    /// The calls that change something on GitHub: every PUT, PATCH and GraphQL mutation.
    fn writes(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|l| l.contains("-X PUT") || l.contains("-X PATCH") || l.contains("graphql"))
            .collect()
    }

    fn at(&self, r: &str) -> String {
        self.git(&self.origin, &["rev-parse", r])
    }

    /// The heads record: (pull request, original head, signed head) per signature.
    fn heads(&self) -> Vec<(u64, String, String)> {
        std::fs::read_to_string(self.state().join("heads"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                (w[0].parse().unwrap(), w[1].to_string(), w[2].to_string())
            })
            .collect()
    }

    fn merge_body(&self, n: u64) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.data.join(format!("merge-{n}.json"))).unwrap(),
        )
        .unwrap()
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn all(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Two pull requests that touch different files: 7 changes a line of a.txt, 8 adds b.txt.
fn two_independent(w: &World) -> (String, String) {
    let one = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    let two = w.branch("fix/two", "main", &[("b.txt", "new\n")], "add b");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    w.pr(8, "Add b", "fix/two", "main", false);
    (one, two)
}

#[test]
fn a_dry_run_names_each_pull_request_result_first_and_signs_nothing() {
    let w = world();
    let (one, two) = two_independent(&w);
    let queue = w.dir.join("queue.toml");
    std::fs::write(
        &queue,
        "repo = \"o/r\"\nwhy = \"two small fixes\"\n\n[[pr]]\nnumber = 7\nwhy = \"the second line was too quiet\"\n\n[[pr]]\nnumber = 8\n",
    )
    .unwrap();
    let queue = queue.to_string_lossy().to_string();
    let o = w.land(&["--queue", &queue]);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        [
            "would sign: 7 the second line was too quiet (1 file, +1 -1; signed at the start)",
            "would sign: 8 Add b (1 file, +1 -0; signed at the start)",
            "dry run: nothing was signed, pushed or merged; --apply does it",
        ]
    );
    // the same as one JSON object, for a page to read
    let o = w.land(&["--queue", &queue, "--json"]);
    assert!(o.status.success(), "{}", all(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["repo"], "o/r");
    assert_eq!(v["trunk"], "main");
    assert_eq!(v["why"], "two small fixes");
    assert_eq!(v["apply"], false);
    assert_eq!(
        v["prs"][0],
        json!({
            "number": 7,
            "why": "the second line was too quiet",
            "title": "Shout the second line",
            "branch": "fix/one",
            "head": one,
            "state": "would-sign",
            "detail": "1 file, +1 -1; signed at the start",
            "signed_head": null,
            "stacked_on": null,
        })
    );
    assert_eq!(v["prs"][1]["number"], 8);
    assert!(v["prs"][1]["why"].is_null());
    // nothing was signed, sent or recorded
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!((w.at("fix/one"), w.at("fix/two")), (one, two));
    assert!(!w.state().join("heads").exists());
    assert!(!w.state().join("land.jsonl").exists());
}

#[test]
fn a_queue_file_with_an_unknown_key_or_a_repeated_number_is_refused() {
    let w = world();
    two_independent(&w);
    for (text, says) in [
        ("repo = \"o/r\"\nbypass_rules = true\n\n[[pr]]\nnumber = 7\n", "unknown field"),
        ("repo = \"o/r\"\n\n[[pr]]\nnumber = 7\n\n[[pr]]\nnumber = 7\n", "in the queue twice"),
    ] {
        let queue = w.dir.join("queue.toml");
        std::fs::write(&queue, text).unwrap();
        let o = w.land(&["--queue", &queue.to_string_lossy(), "--apply"]);
        assert!(!o.status.success(), "{text}");
        assert!(String::from_utf8_lossy(&o.stderr).contains(says), "{}", all(&o));
    }
    // refused before anything was read, signed or made
    assert_eq!(w.log(), Vec::<String>::new());
    assert!(!w.state().exists());
}

#[test]
fn apply_signs_one_commit_pushes_it_with_a_lease_and_merges_exactly_that_head() {
    let w = world();
    let head = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", true);
    let base = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        ["landed: 7 Shout the second line (1 file, +1 -1; signed at the start)"]
    );
    // one signature, recorded with the head it replaced
    assert_eq!(w.signatures(), 1);
    let heads = w.heads();
    assert_eq!(heads.len(), 1);
    let (n, original, signed) = heads[0].clone();
    assert_eq!((n, original), (7, head.clone()));
    // the signed commit: one commit on the trunk's tip, with the pull request's title and commits
    assert_eq!(w.at(&format!("{signed}^")), base);
    assert!(w.git(&w.origin, &["cat-file", "commit", &signed]).contains("\ngpgsig "));
    assert_eq!(
        w.git(&w.origin, &["log", "-1", "--format=%B", &signed]),
        "Shout the second line (#7)\n\n- shout two"
    );
    assert_eq!(w.git(&w.origin, &["diff", "--name-only", &base, &signed]), "a.txt");
    // it is what the branch holds and exactly what the merge named
    assert_eq!(w.at("fix/one"), signed);
    assert_eq!(w.merge_body(7), json!({ "merge_method": "squash", "sha": signed }));
    // the draft was marked ready, and the trunk moved only by GitHub's own squash
    assert!(w.log().iter().any(|l| l.starts_with("api graphql")), "{:?}", w.log());
    assert_eq!(w.at("main^"), base);
    assert_eq!(w.git(&w.origin, &["show", "main:a.txt"]), "one\nTWO\nthree");
    // the audit: one line per event
    let audit: Vec<Value> = std::fs::read_to_string(w.state().join("land.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let events: Vec<&str> = audit.iter().map(|a| a["event"].as_str().unwrap()).collect();
    assert_eq!(events, ["signed", "pushed", "merged"]);
    for a in &audit {
        assert_eq!(a["repo"], "o/r");
        assert_eq!(a["pr"], 7);
        assert_eq!(a["head"], head.as_str());
        assert_eq!(a["signed_head"], signed.as_str());
        assert!(a["time"].as_str().unwrap().ends_with('Z'), "{a}");
    }
}

/// GitHub's pull request still shows the head it had; meanwhile someone pushed to the branch.
/// The lease is on the head that was read, so git refuses, and the branch keeps their commit.
/// (The signature for the commit that was not sent is spent.)
#[test]
fn a_branch_that_moved_since_it_was_read_is_not_overwritten() {
    let w = world();
    let read = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    w.set(7, "head", &read);
    let theirs = w.branch("fix/one", "fix/one", &[("c.txt", "theirs\n")], "someone else's commit");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        ["stopped: 7 the branch moved since it was read; nothing was overwritten"]
    );
    assert_eq!(w.at("fix/one"), theirs);
    assert_eq!(w.writes(), Vec::<String>::new());
}

#[test]
fn a_check_that_fails_stops_the_run_and_later_pull_requests_are_not_reached() {
    let w = world();
    let (_, two) = two_independent(&w);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("success")),
            (2, "unit", "completed", Some("failure")),
        ]),
    )
    .unwrap();
    let base = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply", "--one-at-a-time"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].starts_with("stopped: 7 a check failed: unit=failure"), "{text}");
    assert_eq!(lines[1], "not reached: 8 Add b");
    // one at a time: the second was never signed or touched, and nothing merged
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
    assert_eq!(w.at("main"), base);
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// `test` has two runs: an older green one and a newer one still going (marking a pull request
/// ready can start a second run). The newer one is the check's state, so the wait never ends
/// green; with every sleep cut to nothing it runs out its 30 minutes of readings and stops.
#[test]
fn a_newer_run_still_going_is_not_hidden_by_an_older_green_one() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("success")),
            (2, "test", "in_progress", None),
        ]),
    )
    .unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 its checks did not finish in 30 minutes"), "{text}");
    assert!(text.contains("still running: test"), "{text}");
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// The first run lands 7 and stops at 8, which GitHub will not merge yet; both were signed at
/// the start. The second run skips 7 and lands 8 on the signature it already has, although the
/// trunk has moved under it since.
#[test]
fn a_run_again_skips_what_landed_and_does_not_sign_a_current_head_twice() {
    let w = world();
    two_independent(&w);
    w.set(8, "mergeable", "blocked");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert!(lines[1].starts_with("stopped: 8 GitHub still says blocked after 10 minutes"), "{text}");
    assert_eq!(w.signatures(), 2);
    let signed = w.at("fix/two");

    w.set(8, "mergeable", "clean");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "already landed: 7 Shout the second line");
    assert!(lines[1].starts_with("landed: 8 Add b"), "{text}");
    // no new signature, and the merge named the commit signed in the first run
    assert_eq!(w.signatures(), 2);
    assert_eq!(w.merge_body(8)["sha"], signed.as_str());
    assert_eq!(w.git(&w.origin, &["show", "main:b.txt"]), "new");
    assert_eq!(w.git(&w.origin, &["show", "main:a.txt"]), "one\nTWO\nthree");
}

/// 8 is stacked on 7: its branch contains 7's commit, and its base is 7's branch. It is not
/// signed until 7 has landed; then its one commit is merged against 7's original head, so it
/// carries two.txt alone, and the pull request is pointed at the trunk.
#[test]
fn a_pull_request_stacked_on_one_that_landed_carries_only_its_own_change() {
    let w = world();
    w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.pr(8, "Add two", "stack/two", "stack/one", false);
    // the dry run already says so
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--json"]);
    assert!(o.status.success(), "{}", all(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["prs"][1]["state"], "would-sign");
    assert_eq!(v["prs"][1]["stacked_on"], 7);
    assert_eq!(
        v["prs"][1]["detail"],
        "1 file, +1 -0; signed when reached: it stands on 7, which lands first"
    );
    assert_eq!(w.signatures(), 0);

    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    let heads = w.heads();
    assert_eq!(heads.iter().map(|h| h.0).collect::<Vec<_>>(), [7, 8]);
    let signed = heads[1].2.clone();
    // signed only once 7 was on the trunk: its parent is the trunk as 7's landing left it
    assert_eq!(w.at(&format!("{signed}^")), w.at("main^"));
    assert_eq!(
        w.git(&w.origin, &["diff", "--name-only", &format!("{signed}^"), &signed]),
        "two.txt"
    );
    assert_eq!(
        w.git(&w.origin, &["log", "-1", "--format=%B", &signed]),
        "Add two (#8)\n\n- add two"
    );
    // pointed at the trunk before its checks were waited for
    let log = w.log();
    let patch = log.iter().position(|l| l.contains("-X PATCH repos/o/r/pulls/8"));
    let merge = log.iter().position(|l| l.contains("-X PUT repos/o/r/pulls/8/merge"));
    assert!(patch.is_some() && patch < merge, "{log:?}");
    assert_eq!(std::fs::read_to_string(w.data.join("pr/8/base")).unwrap().trim(), "main");
    assert_eq!(w.git(&w.origin, &["ls-tree", "--name-only", "main"]), "a.txt\none.txt\ntwo.txt");
}

#[test]
fn independent_pull_requests_are_all_signed_before_the_first_wait() {
    let w = world();
    two_independent(&w);
    let base = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    let log = w.log();
    let signs: Vec<usize> = (0..log.len()).filter(|i| log[*i] == "SIGN").collect();
    let first_wait = log.iter().position(|l| l.contains("/check-runs")).unwrap();
    assert_eq!(signs.len(), 2, "{log:?}");
    assert!(signs[1] < first_wait, "{log:?}");
    // both were signed on the trunk as it was at the start, and both landed
    for (_, _, signed) in w.heads() {
        assert_eq!(w.at(&format!("{signed}^")), base);
    }
    assert_eq!(w.git(&w.origin, &["ls-tree", "--name-only", "main"]), "a.txt\nb.txt");
    assert_eq!(w.git(&w.origin, &["show", "main:a.txt"]), "one\nTWO\nthree");
}

/// 7 and 8 change the same line. 8 cannot be signed ahead: once 7 has landed it no longer goes
/// onto the trunk. So only 7 is signed; 7 lands; 8 is a conflict when the loop reaches it, and no
/// signature was spent on it.
#[test]
fn a_pull_request_that_conflicts_after_an_earlier_one_is_not_signed_ahead() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    let two = w.branch("fix/two", "main", &[("a.txt", "one\ntwo!\nthree\n")], "exclaim two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    w.pr(8, "Exclaim the second line", "fix/two", "main", false);
    // the dry run sees it coming
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        [
            "would sign: 7 Shout the second line (1 file, +1 -1; signed at the start)",
            "conflict: 8 it does not go onto main cleanly: a.txt",
            "dry run: nothing was signed, pushed or merged; --apply does it",
        ]
    );
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert_eq!(lines[1], "conflict: 8 it does not go onto main cleanly: a.txt");
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
}

#[test]
fn the_merge_call_never_carries_bypass_rules() {
    let w = world();
    two_independent(&w);
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    // the only calls that change anything on GitHub: one plain merge per pull request
    assert_eq!(
        w.writes(),
        [
            "api -X PUT repos/o/r/pulls/7/merge -i --input -",
            "api -X PUT repos/o/r/pulls/8/merge -i --input -",
        ]
    );
    for n in [7, 8] {
        let body = w.merge_body(n);
        let mut keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["merge_method", "sha"], "{body}");
        assert_eq!(body["merge_method"], "squash");
    }
    assert!(!w.log().iter().any(|l| l.contains("bypass") || l.contains("admin")));
}
