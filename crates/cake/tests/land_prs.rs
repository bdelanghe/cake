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
# the repository read is asked of github.com (`api --hostname github.com ...`): drop the host
if [ "$2" = --hostname ]; then a=$1; shift 3; set -- "$a" "$@"; fi
body=$(cat)
reply() { printf 'HTTP/2.0 %s\n\n' "$1"; }
# GitHub makes a commit itself (`--signer github`): on the branch named, whose head must be the one
# named; a modified file keeps its mode and a new one is 100644. Needs jq.
if [ "$2" = graphql ] && printf '%s' "$body" | grep -q createCommitOnBranch; then
  v=$(printf '%s' "$body" | jq -c .variables)
  b=$(printf '%s' "$v" | jq -r .branch); head=$(printf '%s' "$v" | jq -r .head)
  if [ "$(git -C "$O" rev-parse -q --verify "refs/heads/$b")" != "$head" ]; then
    reply '200 OK'; printf '{"data":null,"errors":[{"message":"Expected branch to point to %s"}]}' "$head"; exit 0
  fi
  idx="$D/index.$$"
  GIT_INDEX_FILE=$idx git -C "$O" read-tree "$head"
  printf '%s' "$v" | jq -r '.add[] | .path + "\t" + .contents' | while IFS="$(printf '\t')" read -r p c; do
    blob=$(printf '%s' "$c" | base64 -d | git -C "$O" hash-object -w --stdin)
    mode=$(git -C "$O" ls-tree "$head" -- "$p" | cut -d' ' -f1)
    GIT_INDEX_FILE=$idx git -C "$O" update-index --add --cacheinfo "${mode:-100644},$blob,$p"
  done
  printf '%s' "$v" | jq -r '.del[] | .path' | while read -r p; do
    GIT_INDEX_FILE=$idx git -C "$O" update-index --force-remove -- "$p"
  done
  tree=$(GIT_INDEX_FILE=$idx git -C "$O" write-tree); rm -f "$idx"
  msg=$(printf '%s\n\n%s' "$(printf '%s' "$v" | jq -r .headline)" "$(printf '%s' "$v" | jq -r .body)")
  new=$(git -C "$O" -c user.name=GitHub -c user.email=noreply@github.com commit-tree -p "$head" -m "$msg" "$tree")
  git -C "$O" update-ref "refs/heads/$b" "$new"
  echo "$new" >> "$D/github-made"
  reply '200 OK'; printf '{"data":{"createCommitOnBranch":{"commit":{"oid":"%s"}}}}' "$new"; exit 0
fi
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
  'GET user')
    reply '200 OK'; printf '{"login":"me"}' ;;
  'POST repos/o/r/git/refs')
    ref=$(printf '%s' "$body" | jq -r .ref); sha=$(printf '%s' "$body" | jq -r .sha)
    if git -C "$O" rev-parse -q --verify "$ref" > /dev/null; then reply '422 Unprocessable Entity'; printf '{"message":"Reference already exists"}'; exit 0; fi
    git -C "$O" update-ref "$ref" "$sha"; echo "$ref" >> "$D/refs-made"
    reply '201 Created'; printf '{"ref":"%s"}' "$ref" ;;
  'DELETE repos/o/r/git/refs/'*)
    ref=${path#repos/o/r/git/}
    if ! git -C "$O" rev-parse -q --verify "$ref" > /dev/null; then reply '422 Unprocessable Entity'; printf '{"message":"Reference does not exist"}'; exit 0; fi
    git -C "$O" update-ref -d "$ref"
    reply '204 No Content' ;;
  'GET repos/o/r')
    if [ -f "$D/no-push" ]; then may=false; else may=true; fi
    reply '200 OK'; printf '{"default_branch":"main","full_name":"o/r","permissions":{"push":%s}}' "$may" ;;
  'GET repos/o/r/rules/branches/main')
    reply '200 OK'; cat "$D/rules.json" ;;
  'GET repos/o/r/check-runs/'*'/annotations')
    id=${path#repos/o/r/check-runs/}; id=${id%/annotations}
    # annotations-<id>.fail holds how many reads of them fail first
    if [ -f "$D/annotations-$id.fail" ]; then
      left=$(cat "$D/annotations-$id.fail")
      if [ "$left" -gt 0 ]; then
        echo $((left - 1)) > "$D/annotations-$id.fail"
        reply '403 Forbidden'; printf '{"message":"API rate limit exceeded"}'; exit 0
      fi
    fi
    reply '200 OK'; if [ -f "$D/annotations-$id.json" ]; then cat "$D/annotations-$id.json"; else printf '[]'; fi ;;
  'GET repos/o/r/commits/'*'/check-runs')
    # the state's record made read-only while the checks are read (a disk that fills mid-run)
    if [ -f "$D/seal" ]; then chmod 0444 "$(cat "$D/seal")"; fi
    if [ -f "$D/checks-403" ]; then reply '403 Forbidden'; printf '{"message":"API rate limit exceeded"}'; exit 0; fi
    reply '200 OK'; cat "$D/checks.json" ;;
  'GET repos/o/r/commits/'*)
    sha=${path##*/}
    if [ ! -f "$D/unverified" ] && { git -C "$O" cat-file commit "$sha" 2>/dev/null | sed '/^$/q' | grep -q '^gpgsig ' || grep -qx "$sha" "$D/github-made" 2>/dev/null; }; then v=true; why=valid; else v=false; why=unsigned; fi
    reply '200 OK'; printf '{"sha":"%s","commit":{"verification":{"verified":%s,"reason":"%s"}}}' "$sha" "$v" "$why" ;;
  'PUT repos/o/r/pulls/'*'/merge')
    n=${path%/merge}; n=${n##*/}; d="$D/pr/$n"
    printf '%s' "$body" > "$D/merge-$n.json"
    sha=$(printf '%s' "$body" | sed -n 's/.*"sha":"\([0-9a-f]*\)".*/\1/p')
    branch=$(cat "$d/branch")
    if [ -f "$d/move-before-merge" ]; then git -C "$O" update-ref "refs/heads/$branch" "$(cat "$d/move-before-merge")"; fi
    if [ "$sha" != "$(git -C "$O" rev-parse -q --verify "refs/heads/$branch")" ]; then
      reply '409 Conflict'; printf '{"message":"Head branch was modified. Review and try the merge again."}'; exit 0
    fi
    tip=$(git -C "$O" rev-parse refs/heads/main)
    tree=$(git -C "$O" merge-tree --write-tree --merge-base="$(git -C "$O" merge-base "$tip" "$sha")" "$tip" "$sha" | head -n 1)
    new=$(git -C "$O" -c user.name=GitHub -c user.email=noreply@github.com commit-tree -p "$tip" -m "squash of #$n" "$tree")
    git -C "$O" update-ref refs/heads/main "$new"
    echo merged > "$d/state"; echo "$sha" > "$d/head"; echo "$new" > "$d/merge_commit"
    reply '200 OK'; printf '{"merged":true,"sha":"%s"}' "$new" ;;
  'PATCH repos/o/r/pulls/'*)
    n=${path##*/}
    if [ ! -f "$D/patch-ignored" ]; then
      printf '%s' "$body" | sed -n 's/.*"base":"\([^"]*\)".*/\1/p' > "$D/pr/$n/base"
    fi
    reply '200 OK'; printf '{"number":%s}' "$n" ;;
  'GET repos/o/r/pulls/'*)
    n=${path##*/}; d="$D/pr/$n"
    if [ ! -d "$d" ]; then reply '404 Not Found'; printf '{"message":"Not Found"}'; exit 0; fi
    branch=$(cat "$d/branch")
    if [ -f "$d/head" ]; then head=$(cat "$d/head"); else head=$(git -C "$O" rev-parse -q --verify "refs/heads/$branch"); fi
    state=open; merged=false
    case "$(cat "$d/state")" in merged) state=closed; merged=true ;; closed) state=closed ;; esac
    reply '200 OK'
    printf '{"number":%s,"state":"%s","merged":%s,"merge_commit_sha":"%s","title":"%s","draft":%s,"node_id":"PR_%s","mergeable_state":"%s","head":{"ref":"%s","sha":"%s","repo":{"full_name":"o/r"}},"base":{"ref":"%s"},"user":{"login":"%s"}}' \
      "$n" "$state" "$merged" "$(cat "$d/merge_commit" 2>/dev/null)" "$(cat "$d/title")" "$(cat "$d/draft")" "$n" "$(cat "$d/mergeable")" "$branch" "$head" "$(cat "$d/base")" "$(cat "$d/author" 2>/dev/null || echo me)" ;;
  *)
    reply '404 Not Found'; printf '{"message":"Not Found"}' ;;
esac
"#;

/// The stand-in for the user's signing program (git's `gpg.program`): git gets the status line
/// it looks for and a signature, and the log gets a `SIGN` line, in order with gh's calls. The
/// record of attempts as it stood when the key was asked is kept in `audit-at-sign` (the state
/// directory is `state`, beside the stand-in's data).
const SIGNER: &str = r#"#!/bin/sh
cat > /dev/null
echo SIGN >> '@D@/gh.log'
cat '@D@/../state/land.jsonl' > '@D@/audit-at-sign' 2>/dev/null || :
printf '[GNUPG:] BEGIN_SIGNING H8\n[GNUPG:] SIG_CREATED D 1 8 00 1 STANDIN\n' >&2
printf -- '-----BEGIN PGP SIGNATURE-----\n\nc3RhbmQtaW4=\n-----END PGP SIGNATURE-----\n'
"#;

const APPROVAL: &str = "abcdef012345";
const LANDER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_APPROVAL: &str = "abcdef012346";

const CHITIN: &str = r#"#!/bin/sh
case "$1 $2" in
    'intent verify')
        id=$3
        shift 3
        printf '%s\n' "$@" > "$CHITIN_STATE_DIR/verify-args"
        cat "$CHITIN_STATE_DIR/$id-verdict.json"
        exit "$(cat "$CHITIN_STATE_DIR/$id-exit")"
        ;;
    'pins mark')
        printf '%s\n' "$*" >> "$CHITIN_STATE_DIR/marks"
        if [ -e "$CHITIN_STATE_DIR/fail-mark" ]; then
            echo "cannot update the pins record" >&2
            exit 1
        fi
        ;;
    *) exit 2 ;;
esac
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
    std::fs::create_dir_all(dir.join("chitin-state/approved")).unwrap();
    std::fs::write(dir.join("void"), "").unwrap();
    script(&dir.join("chitin"), CHITIN);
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

    /// `cake land --github gh`, run in the world's directory with every sleep cut to nothing;
    /// the caller adds `--state` and the rest.
    fn cake(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
        c.current_dir(&self.dir)
            .env("CAKE_GH", &self.gh)
            .env("CAKE_LAND_REMOTE", &self.origin)
            .env("CAKE_LAND_POLL_MS", "0")
            .env("CAKE_LAND_CHECK_CEILING", "40s")
            .env_remove("CAKE_CI_DOORBELL")
            // the run record goes in the world, not in the user's own runs directory
            .env("RUNS_DIR", self.dir.join("runs"))
            // and the sign pins are the world's: none, unless a test writes one
            .env("CAKE_SIGN_PINS", self.dir.join("pins"))
            .env("CHITIN_STATE_DIR", self.dir.join("chitin-state"))
            .env("CAKE_VOID_APPROVALS", self.dir.join("void"))
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GH_HOST")
            .args(["land", "--github", "gh"]);
        c
    }

    /// `cake land --github gh --state <state> <args>`.
    fn land(&self, args: &[&str]) -> Output {
        self.cake()
            .arg("--state")
            .arg(self.state())
            .args(args)
            .output()
            .unwrap()
    }

    fn approval_record(
        &self,
        id: &str,
        text: &str,
        signer: &str,
        ok: bool,
        reason: &str,
        exit: i32,
    ) {
        let state = self.dir.join("chitin-state");
        std::fs::write(
            state.join("approved").join(format!("{id}.json")),
            json!({"id": id, "frame": {"from": signer, "text": text}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            state.join(format!("{id}-verdict.json")),
            json!({
                "id": id, "ok": ok, "signer": signer, "reason": reason,
                "text_sha256": cake_core::pins::sha256(text),
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(state.join(format!("{id}-exit")), exit.to_string()).unwrap();
    }

    fn pins_record(&self, id: &str, state: &str, pins: Value, expires: &str) {
        std::fs::create_dir_all(self.dir.join("pins")).unwrap();
        std::fs::write(
            self.dir.join("pins").join(format!("{id}.json")),
            json!({"v": 1, "sign": id, "state": state, "pins": pins, "expires_at": expires})
                .to_string(),
        )
        .unwrap();
    }

    fn with_approval(&self, command: &mut Command, id: &str) {
        command
            .args(["--approval", id, "--chitin"])
            .arg(self.dir.join("chitin"));
    }

    /// Give older apply scenarios a sign for the fixture's original heads. A retry keeps the
    /// original head even after the first run signs and pushes a replacement.
    fn approve_prs(&self, prs: &str) -> String {
        let heads = self.heads();
        let mut text = String::new();
        let mut pinned = Vec::new();
        let mut pins = Vec::new();
        for pr in prs.split(',') {
            let (number, head) = match pr.split_once('@') {
                Some((n, h)) => (n.parse::<u64>().unwrap(), h.to_string()),
                None => {
                    let n: u64 = pr.parse().unwrap();
                    let head = heads
                        .iter()
                        .find(|(pr, _, _)| *pr == n)
                        .map(|(_, original, _)| original.clone())
                        .unwrap_or_else(|| {
                            let f = self.data.join("pr").join(pr);
                            std::fs::read_to_string(f.join("head")).unwrap_or_else(|_| {
                                self.at(&std::fs::read_to_string(f.join("branch")).unwrap())
                            })
                        });
                    (n, head)
                }
            };
            text.push_str(&format!("pin: o/r#{number}@{head}\n"));
            pins.push(json!({"repo": "o/r", "pr": number, "branch": null, "head": head}));
            pinned.push(format!("{number}@{head}"));
        }
        self.approval_record(APPROVAL, &text, "bobby", true, "", 0);
        self.pins_record(APPROVAL, "approved", Value::Array(pins), "2099-01-01T00:00:00Z");
        pinned.join(",")
    }

    fn apply_prs(&self, prs: &str, extra: &[&str]) -> Output {
        let pinned = self.approve_prs(prs);
        self.approved_command(&pinned, APPROVAL)
            .arg("--apply")
            .args(extra)
            .output()
            .unwrap()
    }

    fn land_as(&self, prs: &str, approval: &str, extra: &[&str]) -> Output {
        self.approved_command(prs, approval)
            .args(extra)
            .output()
            .unwrap()
    }

    fn approved_command(&self, prs: &str, approval: &str) -> Command {
        let mut c = self.cake();
        self.with_approval(&mut c, approval);
        c.arg("--state")
            .arg(self.state())
            .args(["--github-repo", "o/r", "--prs", prs]);
        c
    }

    fn apply_two_queue(&self, queue: &str) -> Command {
        let mut c = self.cake();
        self.with_approval(&mut c, APPROVAL);
        c.arg("--state").arg(self.state()).args([
            "--queue",
            queue,
            "--at",
            &self.approve_prs("7,8"),
            "--apply",
        ]);
        c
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
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..2],
        [
            "would sign: 7 the second line was too quiet (1 file, +1 -1; signed at the start)",
            "would sign: 8 Add b (1 file, +1 -0; signed at the start)",
        ]
    );
    // the last line names the exact command that acts: the same words, then --apply
    assert_eq!(lines.len(), 3, "{text}");
    assert!(
        lines[2].starts_with(
            "dry run: nothing was signed, pushed or merged; to act: cake land --github gh --state "
        ),
        "{text}"
    );
    assert!(lines[2].contains(" --queue ") && lines[2].ends_with(" --apply"), "{text}");
    // pinned to the heads this dry run read, so the run that acts signs only what was shown
    assert!(lines[2].contains(" --at 7@") && lines[2].contains(",8@"), "{text}");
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
            "queued_head": null,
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

/// The queue file of the two independent pull requests, written in the world.
fn two_queue(w: &World) -> String {
    let queue = w.dir.join("queue.toml");
    std::fs::write(&queue, "repo = \"o/r\"\n\n[[pr]]\nnumber = 7\n\n[[pr]]\nnumber = 8\n").unwrap();
    queue.to_string_lossy().to_string()
}

#[test]
fn a_dry_run_writes_a_run_record_that_ends_done() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let o = w.land(&["--queue", &queue]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("run record: "), "{}", all(&o));
    // one record, whole: no half-written file is left beside it
    let names: Vec<String> = std::fs::read_dir(w.dir.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let name = &names[0];
    assert!(name.ends_with("Z-cake-land.json") && name.len() == "20261210T120000Z-cake-land.json".len(), "{name}");
    let path = w.dir.join("runs").join(name);
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["id"], name.trim_end_matches(".json"));
    assert_eq!(v["kind"], "cake-land");
    assert_eq!(v["mode"], "dry");
    assert_eq!(v["state"], "done");
    assert_eq!(v["total"], 2);
    assert_eq!((v["landed"].clone(), v["skipped"].clone()), (json!(0), json!(0)));
    assert_eq!(v["phase"], "checked (dry)");
    assert_eq!(v["current"], "o/r#8");
    assert_eq!(v["exit_code"], 0);
    assert!(v["reason"].is_null() && v["log"].is_null());
    assert_eq!(v["tty"], "none");
    assert!(v["pid"].as_u64().is_some_and(|p| p > 0));
    assert!(v["command"].as_str().unwrap().contains("--queue"));
    assert!(v["started"].as_str().unwrap().ends_with('Z') && v["last_update"].as_str().unwrap().ends_with('Z'));
    // readable by others, written by the run alone
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
}

#[test]
fn a_run_record_that_cannot_be_written_does_not_stop_the_run() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    // RUNS_DIR is under a plain file, so the directory cannot be made
    let blocker = w.dir.join("blocker");
    std::fs::write(&blocker, "not a directory").unwrap();
    let o = w
        .cake()
        .env("RUNS_DIR", blocker.join("runs"))
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("would sign: 7 "), "{}", all(&o));
    // said once, however many steps would have written it
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert_eq!(err.matches("the run record is not written").count(), 1, "{err}");
    assert!(err.contains(&blocker.join("runs").display().to_string()), "{err}");
}

/// An --apply run whose runs directory cannot be made lands all the same: neither the record nor
/// the repo lock stops it, and each is said once.
#[test]
fn an_apply_run_whose_runs_directory_cannot_be_made_still_lands() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let blocker = w.dir.join("blocker");
    std::fs::write(&blocker, "not a directory").unwrap();
    let o = w
        .apply_two_queue(&queue)
        .env("RUNS_DIR", blocker.join("runs"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert_eq!(w.signatures(), 2, "{}", all(&o));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert_eq!(err.matches("the run record is not written").count(), 1, "{err}");
    assert_eq!(err.matches("the repo lock ").count(), 1, "{err}");
    assert!(err.contains("o+r.lock is not taken"), "{err}");
}

/// A record as `cake land` writes it, with the fields a test varies.
fn record(id: &str, state: &str, pid: u32) -> Value {
    json!({
        "version": 1, "id": id, "kind": "cake-land", "command": "cake land --queue q.toml",
        "pid": pid, "tty": "none", "owner": "test", "mode": "apply", "log": null,
        "started": "2026-12-10T10:00:00Z", "last_update": "2026-12-10T10:05:00Z",
        "total": 3, "current": "o/r#8", "phase": "waiting checks", "landed": 1, "skipped": 0,
        "state": state, "reason": null, "exit_code": null,
    })
}

#[test]
fn cake_runs_marks_a_running_record_whose_pid_is_gone_as_stale() {
    let d = tempfile::tempdir().unwrap();
    // a pid that is certainly not running: a child that has been waited for
    let mut child = Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let put = |name: &str, v: &Value| {
        std::fs::write(d.path().join(name), v.to_string()).unwrap();
    };
    put(
        "20261210T100000Z-cake-land.json",
        &record("20261210T100000Z-cake-land", "running", dead),
    );
    put(
        "20261209T100000Z-cake-land.json",
        &record("20261209T100000Z-cake-land", "done", dead),
    );
    std::fs::write(d.path().join("20261208T100000Z-cake-land.json"), "{ not json").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .arg("runs")
        .env("RUNS_DIR", d.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    // newest first; a running record with no process behind it is stale, a done one is as it said
    assert!(
        lines[0].starts_with("20261210T100000Z-cake-land: stale (pid ") && lines[0].contains("apply, at o/r#8, 1 landed, 0 skipped of 3, updated 2026-12-10T10:05:00Z"),
        "{text}"
    );
    assert!(lines[1].starts_with("20261209T100000Z-cake-land: done, apply"), "{text}");
    assert!(lines[2].starts_with("20261208T100000Z-cake-land.json: unreadable"), "{text}");
    // nothing was written or removed
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 3);
}

#[test]
fn cake_runs_with_no_records_says_so() {
    let d = tempfile::tempdir().unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .arg("runs")
        .env("RUNS_DIR", d.path().join("none"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("no runs recorded in "), "{}", all(&o));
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
        let o = w.land(&[
            "--queue",
            &queue.to_string_lossy(),
            "--apply",
            "--approval",
            APPROVAL,
        ]);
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
    // a relative --state: git runs inside the clone, so the state directory is made absolute
    let mut c = w.cake();
    w.with_approval(&mut c, APPROVAL);
    let o = c
        .args([
            "--state",
            "state",
            "--github-repo",
            "o/r",
            "--prs",
            &w.approve_prs("7"),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        [
            "landed: 7 Shout the second line (1 file, +1 -1; signed at the start) (check waits: reads every 20 s)"
        ]
    );
    // the lock is let go when the run is over: a lock taken now is granted
    let lock = std::fs::File::open(w.state().join("lock")).unwrap();
    lock.try_lock().unwrap();
    drop(lock);
    // one signature, recorded with the head it replaced
    assert_eq!(w.signatures(), 1);
    let heads = w.heads();
    assert_eq!(heads.len(), 1);
    let (n, original, signed) = heads[0].clone();
    assert_eq!((n, original), (7, head.clone()));
    // the signed commit: one commit on the trunk's tip, with the pull request's title and commits
    assert_eq!(w.at(&format!("{signed}^")), base);
    assert!(w.git(&w.origin, &["cat-file", "commit", &signed]).contains("\ngpgsig "));
    // (no `(#7)` in the subject: GitHub's squash adds the number itself)
    assert_eq!(
        w.git(&w.origin, &["log", "-1", "--format=%B", &signed]),
        "Shout the second line\n\n- shout two"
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

#[test]
fn apply_needs_an_exact_approval_before_github_is_read() {
    let w = world();
    let queue = two_queue(&w);
    let cases: &[(&[&str], &str)] = &[
        (
            &["--github-repo", "o/r", "--prs", "7"],
            "cake land --apply needs --approval <the sign it carries out>; nothing was done",
        ),
        (
            &["--queue", &queue, "--detach"],
            "cake land --apply needs --approval",
        ),
        (
            &["--queue", &queue, "--approval", "abcdef01"],
            "full 12-hex",
        ),
        (
            &["--queue", &queue, "--under-sign", APPROVAL],
            "--under-sign was replaced",
        ),
    ];
    for (args, reason) in cases {
        let mut c = w.cake();
        let o = c.args(*args).arg("--apply").output().unwrap();
        assert!(!o.status.success(), "{}", all(&o));
        assert!(all(&o).contains(*reason), "{}", all(&o));
    }
    assert!(w.log().is_empty());
    assert!(!w.state().exists());
}

#[test]
fn only_a_verified_non_void_bobby_intent_can_land() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = format!("7@{one}");
    let text = format!("pin: o/r#{prs}");
    let apply = || {
        let mut c = w.cake();
        w.with_approval(&mut c, APPROVAL);
        c.args(["--github-repo", "o/r", "--prs", &prs, "--apply"])
            .output()
            .unwrap()
    };
    for (signer, ok, reason, exit, said) in [
        ("someone", true, "", 0, "is from someone"),
        (
            "bobby",
            false,
            "signature does not verify",
            1,
            "signature does not verify",
        ),
        (
            "bobby",
            false,
            "withdrawn by requester",
            0,
            "withdrawn by requester",
        ),
        (
            "bobby",
            true,
            "verifier exited unsuccessfully",
            1,
            "verifier exited unsuccessfully",
        ),
    ] {
        w.approval_record(APPROVAL, &text, signer, ok, reason, exit);
        let o = apply();
        assert!(!o.status.success() && all(&o).contains(said), "{}", all(&o));
    }
    // a verdict that names no signer is not Bobby's
    w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
    std::fs::write(
        w.dir.join(format!("chitin-state/{APPROVAL}-verdict.json")),
        json!({"id": APPROVAL, "ok": true, "text_sha256": cake_core::pins::sha256(&text)})
            .to_string(),
    )
    .unwrap();
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("names no signer"),
        "{}",
        all(&o)
    );
    w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
    std::fs::write(w.dir.join("void"), format!("{APPROVAL} # superseded\n")).unwrap();
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("is void"),
        "{}",
        all(&o)
    );
    assert!(w.log().is_empty());
    assert_eq!(w.at("fix/one"), one);
}

#[test]
fn approval_binds_every_queued_pr_to_its_full_head() {
    let w = world();
    let (one, two) = two_independent(&w);
    let apply = |prs: &str| {
        let mut c = w.cake();
        w.with_approval(&mut c, APPROVAL);
        c.args(["--github-repo", "o/r", "--prs", prs, "--apply"])
            .output()
            .unwrap()
    };
    let pr7 = format!("7@{one}");
    let pr8 = format!("8@{two}");
    w.pins_record(
        APPROVAL,
        "approved",
        json!([
            {"repo": "o/r", "pr": 7, "branch": null, "head": one},
            {"repo": "o/r", "pr": 8, "branch": null, "head": two},
        ]),
        "2099-01-01T00:00:00Z",
    );
    for (text, prs, said) in [
        (
            format!("pin: o/r#{pr7}\n{two}"),
            format!("{pr7},{pr8}"),
            "does not pin o/r#8",
        ),
        (
            format!("pin: o/r#{pr7}\npin: o/r#8@{one}"),
            format!("{pr7},{pr8}"),
            "does not pin o/r#8",
        ),
        (
            format!("pin: o/r#{pr7}\npin: o/r#{pr8}"),
            format!("{pr7},8"),
            "o/r#8: --approval needs a pinned",
        ),
    ] {
        w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
        let o = apply(&prs);
        assert!(!o.status.success() && all(&o).contains(said), "{}", all(&o));
    }
    std::fs::write(
        w.dir.join(format!("chitin-state/approved/{APPROVAL}.json")),
        json!({"id": APPROVAL, "frame": {"text": format!("pin: O/R#{pr7}\npin: o/r#{pr8}")}})
            .to_string(),
    )
    .unwrap();
    let o = apply(&format!("{pr7},{pr8}"));
    assert!(
        !o.status.success() && all(&o).contains("does not match the text verified"),
        "{}",
        all(&o)
    );
    assert!(w.log().is_empty());
}

#[test]
fn only_live_pins_records_cover_the_queued_pr() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    let pins = json!([{"repo": "O/R", "pr": 7, "branch": null, "head": one}]);
    let apply = || {
        let mut c = w.cake();
        w.with_approval(&mut c, APPROVAL);
        c.arg("--state")
            .arg(w.state())
            .args(["--github-repo", "o/r", "--prs", &prs, "--apply"])
            .output()
            .unwrap()
    };
    // no record at all: cake cannot see that the sign is live
    std::fs::remove_file(w.dir.join(format!("pins/{APPROVAL}.json"))).unwrap();
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("no pins record for this sign"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 0);
    for (state, expires, said) in [
        ("pending", "2099-01-01T00:00:00Z", "not approved yet"),
        ("ran", "2099-01-01T00:00:00Z", "spent or withdrawn"),
        ("withdrawn", "2099-01-01T00:00:00Z", "spent or withdrawn"),
        ("unrecognized", "2099-01-01T00:00:00Z", "spent or withdrawn"),
        ("approved", "2000-01-01T00:00:00Z", "expired"),
    ] {
        w.pins_record(APPROVAL, state, pins.clone(), expires);
        let o = apply();
        assert!(!o.status.success() && all(&o).contains(said), "{}", all(&o));
    }
    w.pins_record(
        APPROVAL,
        "running",
        json!([{"repo": "o/r", "pr": 8, "branch": null, "head": one}]),
        "2099-01-01T00:00:00Z",
    );
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("pins record does not pin o/r#7"),
        "{}",
        all(&o)
    );
    let path = w.dir.join(format!("pins/{APPROVAL}.json"));
    std::fs::write(&path, "not JSON").unwrap();
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("cannot be read"),
        "{}",
        all(&o)
    );
    assert!(w.log().is_empty());

    w.pins_record(
        APPROVAL,
        "running",
        json!([{"repo": "o/r", "pr": 7, "branch": "other", "head": one}]),
        "2099-01-01T00:00:00Z",
    );
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("does not cover o/r#7 on branch fix/one"),
        "{}",
        all(&o)
    );
    assert!(w.writes().is_empty());
    assert_eq!(w.signatures(), 0);
}

#[test]
fn dry_run_checks_and_reports_the_approval_without_signing_or_spending() {
    let w = world();
    let (one, two) = two_independent(&w);
    let text = format!("pin: O/R#7@{one}\npin: o/r#8@{two}\npin: o/r#9@{one}\n");
    w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
    // The pins record keeps repos lowercased; a queue naming the repo in another case still matches.
    w.pins_record(
        APPROVAL,
        "approved",
        json!([
            {"repo": "o/r", "pr": 7, "branch": null, "head": one},
            {"repo": "o/r", "pr": 8, "branch": null, "head": two},
        ]),
        "2099-01-01T00:00:00Z",
    );
    let queue = w.dir.join("pinned.toml");
    std::fs::write(
        &queue,
        format!(
            "repo = 'O/R'\n[[pr]]\nnumber = 7\nhead = '{one}'\n[[pr]]\nnumber = 8\nhead = '{two}'\n"
        ),
    )
    .unwrap();
    let mut c = w.cake();
    w.with_approval(&mut c, APPROVAL);
    let o = c
        .arg("--state")
        .arg(w.state())
        .arg("--queue")
        .arg(queue)
        .arg("--json")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    let report: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(
        report["approval"],
        json!({"id": APPROVAL, "signer": "bobby"})
    );
    assert_eq!(report["apply"], false);
    let state = w.dir.join("chitin-state");
    assert_eq!(
        std::fs::read_to_string(state.join("verify-args")).unwrap(),
        format!("--subject\ngit:{one}\n--subject\ngit:{two}\n--json\n")
    );
    assert!(!state.join("marks").exists());
    assert!(w.writes().is_empty());
    assert_eq!(w.signatures(), 0);
}

#[test]
fn failure_to_mark_ran_is_recorded_after_the_merge() {
    let w = world();
    two_independent(&w);
    std::fs::write(w.dir.join("chitin-state/fail-mark"), "").unwrap();
    let o = w.apply_prs("7,8", &[]);
    assert!(
        o.status.success() && all(&o).contains("cannot update the pins record"),
        "{}",
        all(&o)
    );
    let run = std::fs::read_dir(w.dir.join("runs"))
        .unwrap()
        .map(|r| r.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let record: Value = serde_json::from_slice(&std::fs::read(run).unwrap()).unwrap();
    assert_eq!(
        record["approval"],
        json!({"id": APPROVAL, "signer": "bobby"})
    );
    assert_eq!(record["state"], "done");
    assert_eq!(record["landed"], 2);
    assert!(
        record["approval_mark_error"]
            .as_str()
            .unwrap()
            .contains("cannot update the pins record")
    );
}

/// Only the verified sign that pins this branch can move it, from the exact approved head.
#[test]
fn a_branch_a_live_sign_pins_moves_only_under_that_sign() {
    let w = world();
    let head = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", true);
    let prs = w.approve_prs("7");
    let pins = json!([{"repo": "o/r", "pr": 7, "branch": "fix/one", "head": head}]);
    w.pins_record(APPROVAL, "approved", pins, "2099-01-01T00:00:00Z");
    w.approval_record(
        OTHER_APPROVAL,
        &format!("pin: o/r#{prs}"),
        "bobby",
        true,
        "",
        0,
    );
    // another live sign over the same head: it passes the gate, and the lock still refuses it
    w.pins_record(
        OTHER_APPROVAL,
        "approved",
        json!([{"repo": "o/r", "pr": 7, "branch": null, "head": head}]),
        "2099-01-01T00:00:00Z",
    );
    let mut c = w.cake();
    w.with_approval(&mut c, OTHER_APPROVAL);
    let o = c
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", &prs, "--apply"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    let said = out(&o);
    assert!(
        said.starts_with(&format!(
            "stopped: 7 cake land: o/r fix/one is pinned by sign {APPROVAL} (approved)"
        )),
        "{said}"
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.at("fix/one"), head);
    assert!(!w.dir.join("chitin-state/marks").exists());
    // the refused run's own audit lines name the sign it was given; only the next run's are checked
    let before = std::fs::read_to_string(w.state().join("land.jsonl"))
        .map(|a| a.lines().count())
        .unwrap_or(0);

    // the other sign is withdrawn; while it was live it locked the head against every lander
    w.pins_record(
        OTHER_APPROVAL,
        "withdrawn",
        json!([{"repo": "o/r", "pr": 7, "branch": null, "head": head}]),
        "2099-01-01T00:00:00Z",
    );

    let hooks = w.dir.join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    script(
        &hooks.join("pre-push"),
        &format!("#!/bin/sh\ntest \"$CAKE_UNDER_SIGN\" = '{APPROVAL}'\n"),
    );
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&w.config)
            .unwrap(),
        "[core]\n\thooksPath = \"{}\"",
        hooks.display()
    )
    .unwrap();

    let o = w.apply_prs(&prs, &[]);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_ne!(w.at("fix/one"), head);
    assert_eq!(
        std::fs::read_to_string(w.dir.join("chitin-state/marks")).unwrap(),
        format!("pins mark {APPROVAL} ran\n")
    );
    let audit = std::fs::read_to_string(w.state().join("land.jsonl")).unwrap();
    let lines: Vec<Value> = audit
        .lines()
        .skip(before)
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(!lines.is_empty());
    assert!(
        lines
            .iter()
            .all(|l| l["approval"] == json!({"id": APPROVAL, "signer": "bobby"})),
        "{audit}"
    );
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
    let theirs = w.branch(
        "fix/one",
        "fix/one",
        &[("c.txt", "theirs\n")],
        "someone else's commit",
    );
    let o = w.apply_prs("7", &[]);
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
        checks(&[(1, "test", "completed", Some("failure"))]),
    )
    .unwrap();
    let base = w.at("main");
    let o = w.apply_prs("7,8", &["--one-at-a-time"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("stopped: 7 a check failed: test=failure"),
        "{text}"
    );
    assert_eq!(lines[1], "not reached: 8 Add b");
    // one at a time: the second was never signed or touched, and nothing merged
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
    assert_eq!(w.at("main"), base);
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// `test` has two runs: an older green one and a newer one still going (marking a pull request
/// ready can start a second run). The newer one is the check's state, so the wait never ends
/// green; with every sleep cut to nothing it runs out the configured ceiling of readings and parks.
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
    let o = w.apply_prs("7", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.starts_with("parked: 7 its checks did not finish in 40 seconds"),
        "{text}"
    );
    assert!(text.contains("still running: test"), "{text}");
    assert_eq!(w.writes(), Vec::<String>::new());
}

#[test]
fn a_check_ceiling_flag_overrides_the_environment_and_records_the_wait() {
    let w = world();
    w.branch("fix/one", "main", &[("b.txt", "new")], "add b");
    w.pr(7, "Add b", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "in_progress", None)]),
    )
    .unwrap();
    let o = w.apply_prs("7", &["--check-ceiling", "7s", "--json"]);
    assert!(!o.status.success(), "{}", all(&o));
    let report: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(report["prs"][0]["state"], "parked");
    assert!(
        report["prs"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("7 seconds")
    );
    assert_eq!(report["prs"][0]["check_waits"], json!(["reads every 20 s"]));
    let path = std::fs::read_dir(w.dir.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let record: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(record["check_waits"]["7"], json!(["reads every 20 s"]));
}

/// The audit's attempt lines for one order, as (attempt, outcome, final).
/// `v` with the fields of every object in key order: how cake writes a `land.jsonl` record.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let keys: std::collections::BTreeMap<&String, &Value> = m.iter().collect();
            Value::Object(
                keys.into_iter()
                    .map(|(k, v)| (k.clone(), sorted(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// A `land.jsonl` line as cake writes it.
fn as_written(v: &Value) -> String {
    sorted(v).to_string()
}

/// The order of pull request 7 of o/r pinned at `root`, under `approved`.
fn order_at(root: &str, approved: Option<&str>) -> String {
    match approved {
        Some(a) => format!("idem.is/land/o/r/7@{root}/{a}"),
        None => format!("idem.is/land/o/r/7@{root}"),
    }
}

/// The words a land of pull request 7 pinned at `root` under `approved` records.
fn terms_at(root: &str, approved: Option<&str>) -> Value {
    json!({
        "repo": "o/r", "prs": [format!("7@{root}")], "trunk": "main", "signer": "git",
        "approved": approved, "lander_sha256": LANDER, "required": [],
    })
}

/// The verified sign a record under `approved` names.
fn sign_of(approved: Option<&str>) -> Value {
    approved.map_or(Value::Null, |a| json!({"id": a, "signer": null}))
}

/// `v` with `fields` in place of its own.
fn overridden(mut v: Value, fields: Value) -> Value {
    for (k, f) in fields.as_object().unwrap() {
        v[k] = f.clone();
    }
    v
}

/// An `attempt-begun` record of attempt `n` at the order of pull request 7 at `root`, with every
/// field its order is derived from.
fn begun_record(root: &str, approved: Option<&str>, n: u64) -> Value {
    json!({
        "time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt-begun",
        "order": order_at(root, approved), "root": root, "approved": approved,
        "approval": sign_of(approved), "attempt": n, "resumes": null, "head": root,
        "signed_head": null, "onto": null, "terms": terms_at(root, approved),
    })
}

/// The `attempt-signed` record of attempt `n` at the order of pull request 7 at `root`.
fn signed_record(root: &str, approved: Option<&str>, n: u64, signed: &str) -> Value {
    json!({
        "time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt-signed",
        "order": order_at(root, approved), "root": root, "approved": approved,
        "approval": sign_of(approved), "attempt": n, "signed_head": signed,
    })
}

/// The verdict of attempt `n` at the order of pull request 7 at `root`: `final` read from the
/// outcome, as cake writes it.
fn verdict_record(root: &str, approved: Option<&str>, n: u64, outcome: &str) -> Value {
    json!({
        "time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt",
        "order": order_at(root, approved), "root": root, "approved": approved,
        "approval": sign_of(approved), "attempt": n, "outcome": outcome, "resumes": null,
        "check_waits": [], "final": outcome == "landed" || outcome == "spent", "head": root,
        "signed_head": null, "onto": null, "detail": "", "terms": terms_at(root, approved),
    })
}

/// A refusal's own `stopped` record, which names no order.
fn stopped_record(head: &str) -> Value {
    json!({
        "time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "stopped",
        "head": head, "signed_head": "", "detail": "", "approval": null,
    })
}

fn attempts(w: &World, order: &str) -> Vec<(u64, String, bool)> {
    std::fs::read_to_string(w.state().join("land.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|a| a["event"] == "attempt" && a["order"] == order)
        .map(|a| {
            (
                a["attempt"].as_u64().unwrap(),
                a["outcome"].as_str().unwrap().to_string(),
                a["final"].as_bool().unwrap(),
            )
        })
        .collect()
}

/// home#2467's night: the order is 7 at its head H. The first run signs and pushes the restack,
/// then its only required check is cancelled and never run again: no verdict on the change, so
/// it parks, and the order stands. The check is re-run and passes; the same command resumes at the
/// wait for checks, signs nothing and pushes nothing, and merges exactly the commit it signed.
/// Each run is one attempt under the same order id.
#[test]
fn a_parked_land_resumes_under_its_order_without_signing_or_pushing_again() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("cancelled"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("parked: 7 its checks did not finish in 40 seconds; a check was cancelled and not run again: test"), "{text}");
    assert!(text.contains("the order stands"), "{text}");
    assert_eq!(w.signatures(), 1);
    let signed = w.at("fix/one");
    assert_ne!(signed, h);
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    assert_eq!(attempts(&w, &order), [(1, "parked".to_string(), false)]);

    // A pre-push hook catches even a redundant push of the same head.
    let attempted = w.data.join("resume-push");
    script(
        &w.state().join("clone/hooks/pre-push"),
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", attempted.display()),
    );

    // re-run on the same commit, green
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("cancelled")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert!(all(&o).contains("already one signed commit on main; not signing again"), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    // nothing pushed: the branch is still the commit the first run signed
    assert_eq!(w.at("fix/one"), signed);
    assert_eq!(w.heads().len(), 1);
    assert!(!attempted.exists());
    assert_eq!(w.merge_body(7)["sha"], signed.as_str());
    assert_eq!(
        attempts(&w, &order),
        [(1, "parked".to_string(), false), (2, "landed".to_string(), true)]
    );
}

/// A check-runs reply where these run ids carry one annotation each.
fn annotated(runs: &[(i64, &str, &str, Option<&str>)], ids: &[i64]) -> String {
    let mut v: Value = serde_json::from_str(&checks(runs)).unwrap();
    for r in v["check_runs"].as_array_mut().unwrap() {
        let id = r["id"].as_i64().unwrap();
        r["output"]["annotations_count"] = json!(if ids.contains(&id) { 1 } else { 0 });
    }
    v.to_string()
}

/// bd-ci-eval's night: `test` fails because the runner's out-of-memory killer ended it (exit 137).
/// That is no verdict on the change: the land parks and the order stands. Re-run and killed
/// again, it parks again. The third run the infrastructure ends on the same head is past
/// INFRA_RERUNS: a failure, final, and the order is spent.
#[test]
fn a_check_the_runner_killed_parks_twice_then_is_final() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let oom = r#"[{"message":"Process completed with exit code 137."}]"#;
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let mut runs: Vec<(i64, &str, &str, Option<&str>)> = vec![];
    for id in 1..=3i64 {
        runs.push((id, "test", "completed", Some("failure")));
        let ids: Vec<i64> = runs.iter().map(|r| r.0).collect();
        std::fs::write(w.data.join("checks.json"), annotated(&runs, &ids)).unwrap();
        std::fs::write(w.data.join(format!("annotations-{id}.json")), oom).unwrap();
        let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
        assert!(!o.status.success(), "{}", all(&o));
        let text = out(&o);
        if id < 3 {
            assert!(
                text.starts_with("parked: 7 its checks did not finish in 40 seconds"),
                "{text}"
            );
            assert!(
                text.contains("killed by the runner and not re-run: test"),
                "{text}"
            );
        } else {
            assert!(
                text.starts_with("stopped: 7 a check failed: test=ended-by-infrastructure-too-often"),
                "{text}"
            );
        }
    }
    assert_eq!(w.signatures(), 1);
    assert_eq!(
        attempts(&w, &order),
        [
            (1, "parked".to_string(), false),
            (2, "parked".to_string(), false),
            (3, "spent".to_string(), true)
        ]
    );
    // the spent order is refused before anything is read further
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).contains("was spent by attempt 3"), "{}", all(&o));
}

/// A run the runner killed (exit 137) whose annotations cannot be read at first is not judged on
/// its own conclusion (`failure`, final): the failed read goes through the count of failed
/// readings, the next reading reads them, and the land parks. Annotations that are never read
/// park it too, after three readings in a row. Neither spends the order.
#[test]
fn an_annotation_read_that_fails_is_read_again_before_the_run_is_judged() {
    for (fails, says) in [
        (1, "killed by the runner and not re-run: test"),
        (99, "its checks could not be read, three times in a row"),
    ] {
        let w = world();
        let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
        w.pr(7, "Shout the second line", "fix/one", "main", false);
        let runs = [(1, "test", "completed", Some("failure"))];
        std::fs::write(w.data.join("checks.json"), annotated(&runs, &[1])).unwrap();
        std::fs::write(
            w.data.join("annotations-1.json"),
            r#"[{"message":"Process completed with exit code 137."}]"#,
        )
        .unwrap();
        std::fs::write(w.data.join("annotations-1.fail"), fails.to_string()).unwrap();
        let o = w.apply_prs(&format!("7@{h}"), &["--lander-sha256", LANDER]);
        assert!(!o.status.success(), "{}", all(&o));
        let text = out(&o);
        assert!(text.starts_with("parked: 7 "), "{fails}: {text}");
        assert!(text.contains(says), "{fails}: {text}");
        assert!(all(&o).contains("the annotations of run 1 (test) could not be read"), "{}", all(&o));
        assert_eq!(
            attempts(&w, &format!("idem.is/land/o/r/7@{h}/{APPROVAL}")),
            [(1, "parked".to_string(), false)]
        );
    }
}

/// The merge names the signed commit as the head GitHub must merge, so a push to the branch
/// between the last reading and the merge is refused by GitHub itself (409), and nothing lands.
/// The next run of the same order finds the head moved: the order is spent.
#[test]
fn a_head_that_moves_just_before_the_merge_is_refused_by_github_and_spends_the_order() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let theirs = w.branch("theirs", "main", &[("c.txt", "pushed late\n")], "a late push");
    w.set(7, "move-before-merge", &theirs);
    let base = w.at("main");
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 GitHub refused to merge it at "), "{text}");
    assert!(text.contains("HTTP 409"), "{text}");
    let signed = w.heads()[0].2.clone();
    assert_eq!(w.merge_body(7)["sha"], signed.as_str());
    assert_eq!(w.at("main"), base);
    assert_eq!(w.at("fix/one"), theirs);
    std::fs::remove_file(w.data.join("pr/7/move-before-merge")).unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("stopped: 7 the head moved since it was queued"), "{}", all(&o));
    assert_eq!(
        attempts(&w, &format!("idem.is/land/o/r/7@{h}/{APPROVAL}")),
        [
            (1, "stopped".to_string(), false),
            (2, "spent".to_string(), true)
        ]
    );
    assert_eq!(w.at("main"), base);
}

/// A heads record that names, as signed for the pinned head, a commit that is not what this
/// landing makes of it (here: another change on the trunk's tip) is refused: the replay of the
/// recorded link does not give its tree. Nothing is signed or merged, and the attempt is final.
#[test]
fn a_recorded_head_that_is_not_derived_from_the_pinned_head_is_not_resumed() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let other = w.branch("other", "main", &[("a.txt", "something else\n")], "not the change");
    w.git(&w.origin, &["update-ref", "refs/heads/fix/one", &other]);
    std::fs::create_dir_all(w.state()).unwrap();
    std::fs::write(w.state().join("heads"), format!("7 {h} {other}\n")).unwrap();
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 "), "{text}");
    assert!(text.contains("its tree is not what this landing makes of"), "{text}");
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!(
        attempts(&w, &format!("idem.is/land/o/r/7@{h}/{APPROVAL}")),
        [(1, "spent".to_string(), true)]
    );
}

/// An order is bound to the approval it carries out (`--approval ID`) as well as to the pull
/// request and its pinned head: a check that fails on the change spends `sign-1`'s order, and the
/// same approval is refused after; a new approval of the same, unchanged head is a new order,
/// whose first attempt resumes on the commit already signed and lands it.
#[test]
fn a_new_approval_of_an_unchanged_head_is_a_new_order_and_the_spent_one_stays_spent() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("failure"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let first = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let second = format!("idem.is/land/o/r/7@{h}/{OTHER_APPROVAL}");
    w.approve_prs(&pin);
    w.approval_record(
        OTHER_APPROVAL,
        &format!("pin: o/r#7@{h}"),
        "bobby",
        true,
        "",
        0,
    );
    w.pins_record(
        OTHER_APPROVAL,
        "approved",
        json!([{"repo": "o/r", "pr": 7, "branch": null, "head": h}]),
        "2099-01-01T00:00:00Z",
    );
    let o = w.land_as(&pin, APPROVAL, &["--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("stopped: 7 a check failed: test=failure"),
        "{}",
        all(&o)
    );
    assert_eq!(attempts(&w, &first), [(1, "spent".to_string(), true)]);
    let signed = w.at("fix/one");
    let writes = w.writes();
    // green now; the same approval is spent all the same
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("failure")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let o = w.land_as(&pin, APPROVAL, &["--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains(&format!("its order {first} was spent by attempt 1")), "{}", all(&o));
    assert_eq!(w.writes(), writes);
    // a new approval of the same head: a new order, attempt 1, landed on the commit signed before
    let o = w.land_as(&pin, OTHER_APPROVAL, &["--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.merge_body(7)["sha"], signed.as_str());
    assert_eq!(attempts(&w, &second), [(1, "landed".to_string(), true)]);
    // an approval id is one plain path segment
    let o = w.land(&["--github-repo", "o/r", "--prs", &pin, "--approval", "a/b"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        all(&o).contains("--approval takes the full 12-hex chitin intent id"),
        "{}",
        all(&o)
    );
}

/// A `land.jsonl` that cannot be read (here: a directory where the file should be) is not an
/// empty record: the order's attempts are not known, so the landing is refused, naming the file,
/// before any signature.
#[test]
fn an_unreadable_record_of_attempts_refuses_the_land_and_names_it() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::create_dir_all(w.state().join("land.jsonl")).unwrap();
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 "), "{text}");
    assert!(text.contains("land.jsonl could not be read"), "{text}");
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!(w.at("fix/one"), h);
}

/// Whether this process may write a file it made read-only (root may): then a read-only record
/// cannot stand for one that cannot be written.
fn writes_read_only_files(w: &World) -> bool {
    let f = w.dir.join("read-only-probe");
    std::fs::write(&f, "").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::OpenOptions::new().append(true).open(&f).is_ok()
}

/// The verdict of a final attempt (a check failed on the change) cannot be written: the run
/// fails, and the next run does not go on without it. Its begun line, written before anything was
/// done, has no verdict, so the next run spends the order (it takes a new approval) and merges
/// nothing, though the checks are green by then.
#[test]
fn a_verdict_that_cannot_be_written_fails_the_run_and_the_next_run_refuses_the_order() {
    let w = world();
    if writes_read_only_files(&w) {
        eprintln!("skipped: this process writes read-only files (root?)");
        return;
    }
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("failure"))]),
    )
    .unwrap();
    let audit = w.state().join("land.jsonl");
    std::fs::write(w.data.join("seal"), audit.to_string_lossy().as_bytes()).unwrap();
    let base = w.at("main");
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("stopped: 7 a check failed: test=failure"), "{}", all(&o));
    assert!(all(&o).contains("was not written to"), "{}", all(&o));
    // begun, and no verdict
    assert_eq!(attempts(&w, &order), Vec::<(u64, String, bool)>::new());
    // the record is writable again and the checks are green: the order is refused all the same
    std::fs::remove_file(w.data.join("seal")).unwrap();
    std::fs::set_permissions(&audit, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("failure")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.contains("a verdict was not recorded in land.jsonl"),
        "{text}"
    );
    assert!(attempts(&w, &order).is_empty());
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("main"), base);
}

/// A parked land, first run under `--prs 7@H`. A pin is compared as it was written: pinning the
/// restack S the first run signed (its chain starts at H, so the order is the same), or H in
/// capitals, is another pin, and the run is refused, dry or not, before anything is signed or
/// sent. Under the pin as it was written, it resumes and lands under the first run's order.
#[test]
fn a_parked_land_is_not_resumed_under_a_changed_pin() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("cancelled"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    let s = w.at("fix/one");
    assert_ne!(s, h);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("cancelled")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let writes = w.writes();
    let restack = format!("7@{s}");
    let capitals = format!("7@{}", h.to_ascii_uppercase());
    assert_ne!(capitals, pin, "a head of digits alone has no capitals");
    for apply in [false, true] {
        let mut args = vec!["--lander-sha256", LANDER];
        if apply {
            args.push("--apply");
        }
        let o = w.land_as(&restack, APPROVAL, &args);
        assert!(!o.status.success(), "{}", all(&o));
        assert!(all(&o).contains("signed text does not pin"), "{}", all(&o));

        let o = w.land_as(&capitals, APPROVAL, &args);
        assert!(!o.status.success(), "{}", all(&o));
        let text = out(&o);
        assert!(
            text.starts_with("stopped: 7 attempt 1 at its order"),
            "{text}"
        );
        assert!(
            text.contains("does not resume it as it parked: prs was"),
            "{text}"
        );
        assert!(text.contains(&capitals), "{text}");
    }
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.writes(), writes);
    assert_eq!(w.at("fix/one"), s);
    // the pin as it was written: it lands on the commit it signed, under the first run's order
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.merge_body(7)["sha"], s.as_str());
    let outcomes: Vec<(String, bool)> = attempts(&w, &format!("idem.is/land/o/r/7@{h}/{APPROVAL}"))
        .into_iter()
        .map(|(_, o, f)| (o, f))
        .collect();
    assert_eq!(outcomes.first(), Some(&("parked".to_string(), false)));
    assert_eq!(outcomes.last(), Some(&("landed".to_string(), true)));
}

/// The trunk moved after the land parked (another change landed on main). Resuming would have
/// the run sign and push a commit that replaces the parked one, and that needs a new sign: it is
/// refused, and nothing is signed, sent or merged.
#[test]
fn a_parked_land_is_not_resumed_after_the_trunk_moved() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("cancelled"))]),
    )
    .unwrap();
    std::fs::write(
        w.data.join("rules.json"),
        json!([{
            "type": "required_status_checks",
            "parameters": {
                "strict_required_status_checks_policy": true,
                "required_status_checks": [{"context": "test"}]
            }
        }])
        .to_string(),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    let signed = w.at("fix/one");
    assert_eq!(w.signatures(), 1);
    // another change lands on main
    let moved = w.branch("fix/other", "main", &[("c.txt", "c\n")], "add c");
    w.git(&w.origin, &["update-ref", "refs/heads/main", &moved]);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("cancelled")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let writes = w.writes();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 attempt 1 at its order"), "{text}");
    assert!(text.contains("trunk moved since the land parked"), "{text}");
    assert!(text.contains("this needs a new sign"), "{text}");
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.writes(), writes);
    assert_eq!(w.at("fix/one"), signed);
    assert_eq!(w.at("main"), moved);
    assert!(!w.data.join("merge-7.json").exists());
}

/// The Codex finding on cake#424: a parked land, resumed, stops again short of the merge on a
/// stop that is not final (GitHub does not say it can merge in time). That stop is the order's
/// last verdict, and it does not loosen what the order is held to: the trunk moves, and the next
/// run is refused (it needs a new sign), with no signature and no push. Each verdict carries the
/// words and the trunk commit of the first signed attempt forward. With the trunk where it was,
/// the same order still resumes and lands on the commit signed first, with no second signature.
#[test]
fn a_resume_that_stops_short_of_the_merge_is_still_held_to_the_trunk_it_parked_on() {
    let w = world();
    let h = w.branch(
        "fix/one",
        "main",
        &[("a.txt", "one\nTWO\nthree\n")],
        "shout two",
    );
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("cancelled"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    let signed = w.at("fix/one");
    let base = w.at("main");
    assert_eq!(w.signatures(), 1);
    // green now, and GitHub never says it can merge: the resume stops, not final
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("cancelled")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    w.set(7, "mergeable", "blocked");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("parked: 7 GitHub still says blocked after 40 seconds"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 1);
    assert_eq!(
        attempts(&w, &order),
        [
            (1, "parked".to_string(), false),
            (2, "parked".to_string(), false)
        ]
    );
    // another change lands on main
    let moved = w.branch("fix/other", "main", &[("c.txt", "c\n")], "add c");
    w.git(&w.origin, &["update-ref", "refs/heads/main", &moved]);
    w.set(7, "mergeable", "clean");
    let writes = w.writes();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.starts_with("stopped: 7 attempt 1 at its order"),
        "{text}"
    );
    assert!(text.contains("trunk moved since the land parked"), "{text}");
    assert!(text.contains("this needs a new sign"), "{text}");
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.writes(), writes);
    assert_eq!(w.at("fix/one"), signed);
    assert_eq!(w.at("main"), moved);
    assert!(!w.data.join("merge-7.json").exists());
    // the refusal began no attempt; every verdict carries the first signed attempt's words and
    // trunk commit forward
    let verdicts: Vec<Value> = std::fs::read_to_string(w.state().join("land.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["event"] == "attempt" && v["order"] == order.as_str())
        .collect();
    assert_eq!(verdicts.len(), 2);
    for v in &verdicts {
        assert_eq!(v["onto"], base.as_str(), "{v}");
        assert_eq!(v["terms"], verdicts[0]["terms"], "{v}");
    }
    // the trunk back where it parked: the order resumes on the commit it signed, and lands
    w.git(&w.origin, &["update-ref", "refs/heads/main", &base]);
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.merge_body(7)["sha"], signed.as_str());
}

/// A record of attempts at an order that contradicts itself is refused, naming the file and the
/// line, before anything is signed or sent: each line is whole, but read together they cannot all
/// be so. The record keeps every line it had, and gains only the run's `stopped` line. A final
/// verdict followed by a refusal's own `stopped` line (which names no order) is no contradiction:
/// the order is spent.
#[test]
fn a_record_of_attempts_that_contradicts_itself_refuses_the_land_and_names_the_line() {
    let w = world();
    let h = w.branch(
        "fix/one",
        "main",
        &[("a.txt", "one\nTWO\nthree\n")],
        "shout two",
    );
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("success"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let audit = w.state().join("land.jsonl");
    std::fs::create_dir_all(w.state()).unwrap();
    let main = w.at("main");
    let (s1, s2) = ("1".repeat(40), "2".repeat(40));
    let terms = terms_at(&h, Some(APPROVAL));
    let mut other = terms.clone();
    other["signer"] = json!("github");
    let begun = |n: u64| begun_record(&h, Some(APPROVAL), n);
    // a final verdict is a spent one, and no commit is null: what cake itself writes
    let commit = |c: &str| Some(c.to_string()).filter(|c| !c.is_empty());
    let verdict = |n: u64, fin: bool, head: &str, onto: &str, terms: &Value| {
        let outcome = if fin { "spent" } else { "parked" };
        overridden(
            verdict_record(&h, Some(APPROVAL), n, outcome),
            json!({"signed_head": commit(head), "onto": commit(onto), "terms": terms}),
        )
    };
    assert_eq!(order_at(&h, Some(APPROVAL)), order);
    let cases = [
        (
            vec![verdict(1, false, "", "", &terms)],
            "line 1: a verdict of attempt 1 at its order, and no `attempt-begun`",
        ),
        (
            vec![begun(1), begun(1)],
            "line 2: attempt 1 at its order is begun a second time",
        ),
        (
            vec![begun(1), verdict(1, false, "", "", &terms), begun(3)],
            "line 3: attempt 3 at its order is begun after attempt 1",
        ),
        (
            vec![begun(1), verdict(1, true, "", "", &terms), begun(2)],
            "line 3: a record of its order after its final verdict (attempt 1)",
        ),
        (
            vec![
                begun(1),
                verdict(1, false, &s1, &main, &terms),
                begun(2),
                verdict(2, false, &s2, &main, &terms),
            ],
            "line 4: attempt 2 records the signed commit 222222222222",
        ),
        (
            vec![
                begun(1),
                verdict(1, false, &s1, &main, &terms),
                begun(2),
                verdict(2, false, &s1, &s2, &terms),
            ],
            "line 4: attempt 2 records `onto` 222222222222",
        ),
        (
            vec![
                begun(1),
                verdict(1, false, "", "", &terms),
                begun(2),
                verdict(2, false, "", "", &other),
            ],
            "line 4: the words recorded with attempt 2 are not those recorded with attempt 1",
        ),
        (
            vec![
                begun(1),
                verdict(1, false, &s1, &main, &terms),
                begun(2),
                signed_record(&h, Some(APPROVAL), 2, &s2),
            ],
            "line 4: attempt 2 records the signed commit 222222222222",
        ),
    ];
    for (lines, says) in cases {
        let text: String = lines.iter().map(|v| format!("{}\n", as_written(v))).collect();
        std::fs::write(&audit, &text).unwrap();
        let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
        assert!(!o.status.success(), "{says}: {}", all(&o));
        let said = out(&o);
        assert!(said.starts_with("stopped: 7 "), "{says}: {said}");
        assert!(
            said.contains(&format!("land.jsonl: {says}")),
            "{says}: {said}"
        );
        assert!(said.contains("contradicts itself"), "{says}: {said}");
        assert_eq!(w.signatures(), 0, "{says}");
        assert_eq!(w.writes(), Vec::<String>::new(), "{says}");
        assert_eq!(w.at("fix/one"), h, "{says}");
        let after = std::fs::read_to_string(&audit).unwrap();
        let added = after
            .strip_prefix(text.as_str())
            .unwrap_or_else(|| panic!("{after}"));
        let added: Vec<Value> = added
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(added.len(), 1, "{says}: {after}");
        assert_eq!(added[0]["event"], "stopped", "{says}: {after}");
        assert!(added[0].get("order").is_none(), "{says}: {after}");
    }
    // a final verdict, then a refusal's own `stopped` line: whole, and the order is spent
    let stop = as_written(&stopped_record(&h));
    let text = format!(
        "{}\n{}\n{stop}\n",
        as_written(&begun(1)),
        as_written(&verdict(1, true, "", "", &terms))
    );
    std::fs::write(&audit, &text).unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let said = out(&o);
    assert!(said.contains("was spent by attempt 1"), "{said}");
    assert!(!said.contains("contradicts itself"), "{said}");
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    let after = std::fs::read_to_string(&audit).unwrap();
    assert!(after.starts_with(text.as_str()), "{after}");
    assert!(
        after[text.len()..]
            .lines()
            .all(|l| serde_json::from_str::<Value>(l)
                .unwrap()
                .get("order")
                .is_none()),
        "{after}"
    );
}

/// An order that never signed, whose last verdict stopped without spending it, holds the next run
/// to every word it was begun with, as a resume is held: run again under another
/// `--lander-sha256`, it is refused (it needs a new sign), naming the verdict's outcome and the
/// difference, and nothing is signed or sent.
#[test]
fn an_unsigned_stopped_order_is_not_run_again_under_another_lander() {
    let w = world();
    let h = w.branch(
        "fix/one",
        "main",
        &[("a.txt", "one\nTWO\nthree\n")],
        "shout two",
    );
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("success"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let other = "b".repeat(64);
    let terms = json!({
        "repo": "o/r", "prs": [pin], "trunk": "main", "signer": "git", "approved": APPROVAL,
        "lander_sha256": other, "required": [],
    });
    std::fs::create_dir_all(w.state()).unwrap();
    let begun = as_written(&overridden(
        begun_record(&h, Some(APPROVAL), 1),
        json!({"terms": terms}),
    ));
    let stopped = as_written(&overridden(
        verdict_record(&h, Some(APPROVAL), 1, "stopped"),
        json!({"terms": terms}),
    ));
    assert!(begun.contains(&format!("\"order\":\"{order}\"")), "{begun}");
    std::fs::write(
        w.state().join("land.jsonl"),
        format!("{begun}\n{stopped}\n"),
    )
    .unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.starts_with("stopped: 7 attempt 1 at its order"),
        "{text}"
    );
    assert!(text.contains("stopped with no signed commit"), "{text}");
    assert!(
        text.contains(&format!("lander_sha256 was \"{other}\"")),
        "{text}"
    );
    assert!(text.contains("this needs a new sign"), "{text}");
    assert!(!text.contains("as it parked"), "{text}");
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!(w.at("fix/one"), h);
    assert_eq!(attempts(&w, &order), [(1, "stopped".to_string(), false)]);
}

/// A record of attempts with a line that cannot be read whole (half a line, as a disk that filled
/// mid-write leaves; or a verdict without the field that says whether it was final) is not read
/// around: skipping it could let a spent order be signed again. The land is refused, naming the
/// file and the line, and nothing is signed or sent. An empty line is no such line.
#[test]
fn a_record_of_attempts_with_a_line_that_cannot_be_read_refuses_the_land() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("success"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let audit = w.state().join("land.jsonl");
    std::fs::create_dir_all(w.state()).unwrap();
    assert_eq!(order_at(&h, Some(APPROVAL)), order);
    let begun = as_written(&begun_record(&h, Some(APPROVAL), 1));
    let spent = as_written(&verdict_record(&h, Some(APPROVAL), 1, "spent"));
    let edit = |outcome: &str, field: &str, to: Value| {
        let mut v = verdict_record(&h, Some(APPROVAL), 1, outcome);
        if to.is_null() && field == "final" {
            v.as_object_mut().unwrap().remove(field);
        } else {
            v[field] = to;
        }
        as_written(&v)
    };
    let no_final = edit("stopped", "final", Value::Null);
    let empty_head = edit("parked", "signed_head", json!(""));
    let bad_onto = edit("parked", "onto", json!("2".repeat(39)));
    let merged_not_final = edit("landed", "final", json!(false));
    for (text, says) in [
        (
            format!("{begun}\n{}\n", &spent[..spent.len() / 2]),
            "land.jsonl: line 2 is not a JSON line",
        ),
        (
            format!("{begun}\n{no_final}\n"),
            "land.jsonl: line 2 (`attempt`) has no `final`",
        ),
        // a hand-edited verdict: an empty signed commit is not "none"
        (
            format!("{begun}\n{empty_head}\n"),
            "land.jsonl: line 2 (`attempt`) has a `signed_head` that is not a commit id",
        ),
        (
            format!("{begun}\n{bad_onto}\n"),
            "land.jsonl: line 2 (`attempt`) has a `onto` that is not a commit id",
        ),
        // a landed verdict edited to say it was not final: the outcome says it was
        (
            format!("{begun}\n{merged_not_final}\n"),
            "land.jsonl: line 2 (`attempt`) records `final` false with the outcome `landed`, which is final",
        ),
    ] {
        std::fs::write(&audit, &text).unwrap();
        let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
        assert!(!o.status.success(), "{}", all(&o));
        let said = out(&o);
        assert!(said.starts_with("stopped: 7 "), "{said}");
        assert!(said.contains(says), "{said}");
        // each would otherwise read as an attempt to resume (an unsigned parked one, or a
        // landed one not final): an edited record is not resumed, and needs a new sign
        assert!(said.contains("this needs a new sign"), "{said}");
        assert_eq!(w.signatures(), 0);
        assert_eq!(w.writes(), Vec::<String>::new());
        assert_eq!(w.at("fix/one"), h);
        // the record keeps every line it had; the run only adds its `stopped` line, which
        // begins and ends no attempt
        let after = std::fs::read_to_string(&audit).unwrap();
        let added = after.strip_prefix(text.as_str()).unwrap_or_else(|| panic!("{after}"));
        let added: Vec<Value> = added
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(added.len(), 1, "{after}");
        assert_eq!(added[0]["event"], "stopped", "{after}");
        assert!(added[0].get("order").is_none(), "{after}");
    }
    // whole lines of another order, and empty lines: read, and the land goes on
    let begun = as_written(&begun_record(&h, Some("a0"), 1));
    let spent = as_written(&verdict_record(&h, Some("a0"), 1, "spent"));
    std::fs::write(&audit, format!("{begun}\n{spent}\n\n\n")).unwrap();
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
}

/// Codex's refusal at 90c98c3e, and its whole class: any record of `land.jsonl` that is not
/// exactly as cake writes it refuses the land and names its line, and nothing is signed or sent.
/// The lines edited here are the ones a real run wrote: the attempt begun when the key was asked
/// (an interrupted attempt), and the parked verdict the run then wrote. An order is derived from
/// its line's own repo, pr, root and approval, so no edit of `order` alone takes a line out of
/// its order, which would leave the order looking unused. What a file alone cannot show (whole
/// lines removed, or the file) is the sign gate's (#432), and is not tested here.
#[test]
fn a_record_cake_did_not_write_as_it_writes_refuses_the_land_and_names_its_line() {
    let w = world();
    let h = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("cancelled"))]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = order_at(&h, Some(APPROVAL));
    let run = || w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    let o = run();
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    // the restack the parked attempt signed and pushed: a resume would merge it
    let at = w.at("fix/one");
    let audit = w.state().join("land.jsonl");
    // the lines cake wrote: the attempt begun when the key was asked, and the parked verdict
    let then = std::fs::read_to_string(w.data.join("audit-at-sign")).unwrap();
    let begun = then.trim_end().to_string();
    assert!(!begun.contains('\n'), "{then}");
    let full = std::fs::read_to_string(&audit).unwrap();
    let verdict = full
        .lines()
        .find(|l| l.contains("\"event\":\"attempt\""))
        .unwrap_or_else(|| panic!("{full}"))
        .to_string();
    for line in [&begun, &verdict] {
        assert_eq!(&as_written(&serde_json::from_str(line).unwrap()), line);
    }
    let v: Value = serde_json::from_str(&verdict).unwrap();
    let (head, signed, onto) = (
        v["head"].as_str().unwrap().to_string(),
        v["signed_head"].as_str().unwrap().to_string(),
        v["onto"].as_str().unwrap().to_string(),
    );
    assert_ne!(h, h.to_uppercase(), "the head has letters to raise");
    // the check is re-run and passes: only an edited record keeps the parked attempt from resuming
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[
            (1, "test", "completed", Some("cancelled")),
            (2, "test", "completed", Some("success")),
        ]),
    )
    .unwrap();
    let (signatures, writes) = (w.signatures(), w.writes());
    let edit = |line: &str, from: &str, to: &str| {
        assert!(line.contains(from), "{from} in {line}");
        line.replacen(from, to, 1)
    };
    let at_order = format!("\"order\":\"{order}\"");
    let time = "\"time\":\"";
    let moved = {
        // the record's last field, `time`, put first: another key order
        let i = begun.find(&format!(",{time}")).unwrap();
        format!("{{{},{}", &begun[i + 1..begun.len() - 1], &begun[1..i]) + "}"
    };
    let infra = as_written(&json!({
        "time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "infra-ended",
        "head": h, "check": "test", "run": 1, "why": "killed-by-runner", "over": false,
    }));
    let names_order = "names the order";
    let not_canonical = "is not written as cake writes it";
    // (what, the edited record, its line, what the refusal says of it)
    let mut cases: Vec<(&str, String, usize, String)> = vec![];
    let mut case = |what: &'static str, text: String, line: usize, says: &str| {
        cases.push((what, text, line, says.to_string()));
    };
    for (what, to) in [
        ("whitespace order", "\" \"".to_string()),
        ("padded order", format!("\" {order}\"")),
        (
            "order in another case",
            format!("\"{}\"", order.to_uppercase()),
        ),
        (
            "a look-alike letter in order",
            format!("\"{}\"", order.replace("o/r", "\u{43e}/r")),
        ),
        (
            "order of another pull request",
            format!("\"{}\"", order.replace("/7@", "/8@")),
        ),
        (
            "order under another approval",
            format!("\"{}\"", order.replace(APPROVAL, "sign-2")),
        ),
        ("order with a trailing slash", format!("\"{order}/\"")),
    ] {
        case(
            what,
            edit(&begun, &at_order, &format!("\"order\":{to}")),
            1,
            names_order,
        );
        case(
            what,
            format!(
                "{begun}\n{}",
                edit(&verdict, &at_order, &format!("\"order\":{to}"))
            ),
            2,
            names_order,
        );
    }
    case(
        "pr that is not its order's",
        edit(&begun, "\"pr\":7", "\"pr\":8"),
        1,
        names_order,
    );
    case(
        "pr as text",
        edit(&begun, "\"pr\":7", "\"pr\":\"7\""),
        1,
        "has a `pr` that is not of its form (number)",
    );
    case(
        "a line of no order",
        edit(&begun, &format!("{at_order},"), ""),
        1,
        "has no `order`",
    );
    case(
        "a repeated field",
        edit(&begun, "{", "{\"attempt\":1,"),
        1,
        not_canonical,
    );
    case("another key order", moved, 1, not_canonical);
    case(
        "spacing",
        edit(&begun, ",\"pr\"", ", \"pr\""),
        1,
        not_canonical,
    );
    case(
        "an escape cake does not write",
        edit(&begun, "attempt-begun", "attempt\\u002dbegun"),
        1,
        not_canonical,
    );
    case(
        "an unknown field",
        edit(&begun, "{", "{\"a\":1,"),
        1,
        "has a field cake does not write, `a`",
    );
    case(
        "attempt 0",
        edit(&begun, "\"attempt\":1", "\"attempt\":0"),
        1,
        "has a `attempt` that is not of its form (number)",
    );
    case(
        "a padded approval",
        edit(
            &begun,
            &format!("\"approved\":\"{APPROVAL}\""),
            &format!("\"approved\":\"{APPROVAL} \""),
        ),
        1,
        "has a `approved` that is not of its form (approval or null)",
    );
    case(
        "a time cake does not write",
        edit(&begun, time, &format!("{time} ")),
        1,
        "has a `time` that is not of its form (time)",
    );
    for (field, was) in [
        ("root", h.as_str()),
        ("head", head.as_str()),
        ("signed_head", signed.as_str()),
        ("onto", onto.as_str()),
    ] {
        let from = format!("\"{field}\":\"{was}\"");
        let says = format!("has a `{field}` that is not a commit id");
        for to in [was.to_uppercase(), was[..39].to_string(), format!(" {was}")] {
            let to = format!("\"{field}\":\"{to}\"");
            if field == "root" {
                cases.push((
                    "a root that is not a commit id",
                    edit(&begun, &from, &to),
                    1,
                    says.clone(),
                ));
            }
            cases.push((
                "a commit field that is not a commit id",
                format!("{begun}\n{}", edit(&verdict, &from, &to)),
                2,
                says.clone(),
            ));
        }
    }
    let mut case = |what: &'static str, text: String, line: usize, says: &str| {
        cases.push((what, text, line, says.to_string()));
    };
    case(
        "an outcome outside the set",
        format!(
            "{begun}\n{}",
            edit(&verdict, "\"outcome\":\"parked\"", "\"outcome\":\"merged\"")
        ),
        2,
        "has a `outcome` that is not of its form (outcome)",
    );
    case(
        "final that the outcome does not say",
        format!(
            "{begun}\n{}",
            edit(&verdict, "\"final\":false", "\"final\":true")
        ),
        2,
        "records `final` true with the outcome `parked`, which is not final",
    );
    case(
        "a landed verdict not final",
        format!(
            "{begun}\n{}",
            edit(&verdict, "\"outcome\":\"parked\"", "\"outcome\":\"landed\"")
        ),
        2,
        "records `final` false with the outcome `landed`, which is final",
    );
    let infra_head = format!("\"head\":\"{h}\"");
    case(
        "infra-ended head padded",
        format!(
            "{begun}\n{}",
            edit(&infra, &infra_head, &format!("\"head\":\" {h}\""))
        ),
        2,
        "has a `head` that is not a commit id",
    );
    case(
        "infra-ended head in another case",
        format!(
            "{begun}\n{}",
            edit(
                &infra,
                &infra_head,
                &format!("\"head\":\"{}\"", h.to_uppercase())
            )
        ),
        2,
        "has a `head` that is not a commit id",
    );
    case(
        "infra-ended over as text",
        format!(
            "{begun}\n{}",
            edit(&infra, "\"over\":false", "\"over\":\"no\"")
        ),
        2,
        "has a `over` that is not of its form (yes/no)",
    );
    case(
        "infra-ended why outside the set",
        format!("{begun}\n{}", edit(&infra, "killed-by-runner", "flaky")),
        2,
        "has a `why` that is not of its form (infrastructure end)",
    );
    case(
        "infra-ended run 0",
        format!("{begun}\n{}", edit(&infra, "\"run\":1", "\"run\":0")),
        2,
        "has a `run` that is not of its form (number)",
    );
    case(
        "infra-ended unknown field",
        format!("{begun}\n{}", edit(&infra, "{", "{\"a\":1,")),
        2,
        "has a field cake does not write, `a`",
    );
    for (what, text, line, says) in cases {
        let text = format!("{text}\n");
        std::fs::write(&audit, &text).unwrap();
        let o = run();
        assert!(!o.status.success(), "{what}: {}", all(&o));
        let said = out(&o);
        assert!(said.starts_with("stopped: 7 "), "{what}: {said}");
        assert!(
            said.contains(&format!("land.jsonl: line {line} (`")),
            "{what}: {said}"
        );
        assert!(said.contains(&says), "{what}: {said}");
        assert_eq!(w.signatures(), signatures, "{what}");
        assert_eq!(w.writes(), writes, "{what}");
        assert_eq!(w.at("fix/one"), at, "{what}");
        // the record keeps every line it had, and the run begins no attempt
        let after = std::fs::read_to_string(&audit).unwrap();
        let added = after
            .strip_prefix(text.as_str())
            .unwrap_or_else(|| panic!("{what}: {after}"));
        assert!(!added.contains("\"event\":\"attempt"), "{what}: {after}");
    }
    assert!(!w.data.join("merge-7.json").exists());
    // the record as cake wrote it is read whole: the parked attempt resumes and lands
    std::fs::write(&audit, &full).unwrap();
    let o = run();
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert!(!out(&o).contains("land.jsonl: line"), "{}", all(&o));
    assert_eq!(w.merge_body(7)["sha"], at.as_str());
}

/// A land that signed and pushed its restack, then died before its verdict. The run parks on a
/// check still going; its `attempt` line is then cut from land.jsonl, so the journal holds what
/// was written through the push and nothing after, as a crash there leaves it. Returns the pin,
/// the order and the restack the dead attempt signed and pushed.
fn interrupted_after_push(w: &World) -> (String, String, String) {
    let h = w.branch("fix/one", "main", &[("b.txt", "new")], "add b");
    w.pr(7, "Add b", "fix/one", "main", false);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "in_progress", None)]),
    )
    .unwrap();
    let pin = format!("7@{h}");
    let order = format!("idem.is/land/o/r/7@{h}/{APPROVAL}");
    let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    let at_sign = w.data.join("audit-at-sign");
    let before: Value = serde_json::from_str(&std::fs::read_to_string(at_sign).unwrap()).unwrap();
    assert_eq!(before["event"], "attempt-begun");
    assert_eq!(before["order"], order);
    assert_eq!(before["attempt"], 1);
    assert_eq!(w.signatures(), 1);
    let signed = w.at("fix/one");
    assert_ne!(signed, h);
    let audit = w.state().join("land.jsonl");
    let history = std::fs::read_to_string(&audit).unwrap();
    let through_push = history
        .lines()
        .take_while(|line| serde_json::from_str::<Value>(line).unwrap()["event"] != "attempt")
        .collect::<Vec<_>>()
        .join("\n");
    assert!(through_push.contains("\"attempt-signed\""), "{through_push}");
    std::fs::write(&audit, format!("{through_push}\n")).unwrap();
    assert!(attempts(w, &order).is_empty());
    (pin, order, signed)
}

/// The crash after the push leaves an attempt begun with no verdict. The same command, under the
/// same sign, resumes it on the restack the dead attempt recorded: no second signature, no push,
/// and the merge names exactly that commit.
#[test]
fn an_interrupted_land_resumes_the_exact_recorded_restack() {
    let w = world();
    let (pin, order, signed) = interrupted_after_push(&w);
    // A pre-push hook catches any push, even a redundant one of the same head.
    let attempted = w.data.join("resume-push");
    script(
        &w.state().join("clone/hooks/pre-push"),
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", attempted.display()),
    );
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(2, "test", "completed", Some("success"))]),
    )
    .unwrap();
    let o = w.land_as(&pin, APPROVAL, &["--apply", "--lander-sha256", LANDER]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert!(
        all(&o).contains("already one signed commit on main; not signing again"),
        "{}",
        all(&o)
    );
    // no second signature: the one the dead attempt made is the only one
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.heads().len(), 1);
    // no push: the branch is still the restack the dead attempt recorded
    assert_eq!(w.at("fix/one"), signed);
    assert!(!attempted.exists());
    assert_eq!(w.merge_body(7)["sha"], signed.as_str());
    assert_eq!(attempts(&w, &order), [(2, "landed".to_string(), true)]);
    let audit = std::fs::read_to_string(w.state().join("land.jsonl")).unwrap();
    assert!(audit.contains("\"resumes\":1"), "{audit}");
}

/// An interrupted land resumes only as it began. Under another sign, with another lander or none
/// named, or after the trunk moved, the resume is refused: nothing is signed, pushed or written
/// to GitHub, no attempt is begun or ended, and the branch keeps the restack the dead attempt
/// pushed.
#[test]
fn an_interrupted_land_refuses_changed_terms_and_a_moved_trunk() {
    let w = world();
    let (pin, order, signed) = interrupted_after_push(&w);
    let h = pin.strip_prefix("7@").unwrap();
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(2, "test", "completed", Some("success"))]),
    )
    .unwrap();
    w.approval_record(OTHER_APPROVAL, &format!("pin: o/r#{pin}"), "bobby", true, "", 0);
    w.pins_record(
        OTHER_APPROVAL,
        "approved",
        json!([{"repo": "o/r", "pr": 7, "branch": null, "head": h}]),
        "2099-01-01T00:00:00Z",
    );
    let audit = w.state().join("land.jsonl");
    let journal = std::fs::read_to_string(&audit).unwrap();
    let writes = w.writes();
    let unchanged = |w: &World| {
        assert_eq!(w.signatures(), 1);
        assert_eq!(w.heads().len(), 1);
        assert_eq!(w.writes(), writes);
        assert_eq!(w.at("fix/one"), signed);
        // the journal keeps every line it had; a refusal adds at most its `stopped` line,
        // which begins and ends no attempt
        let after = std::fs::read_to_string(&audit).unwrap();
        let added = after.strip_prefix(journal.as_str()).unwrap_or_else(|| panic!("{after}"));
        for line in added.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["event"], "stopped", "{after}");
            assert!(v.get("order").is_none(), "{after}");
        }
        assert!(attempts(w, &order).is_empty());
    };
    let other_hash = "b".repeat(64);
    for (approval, args, expected) in [
        (
            OTHER_APPROVAL,
            vec!["--apply", "--lander-sha256", LANDER],
            "a resume requires the same --approval",
        ),
        (
            APPROVAL,
            vec!["--apply", "--lander-sha256", other_hash.as_str()],
            "the resume needs the same --lander-sha256",
        ),
        (
            APPROVAL,
            vec!["--apply"],
            "the resume needs the same --lander-sha256",
        ),
    ] {
        let o = w.land_as(&pin, approval, &args);
        assert!(!o.status.success(), "{}", all(&o));
        let text = out(&o);
        assert!(text.starts_with("stopped: 7 "), "{text}");
        assert!(text.contains(expected), "{text}");
        unchanged(&w);
    }
    // another change lands on main: a resume would restack and sign again, and needs a new sign
    let moved = w.branch("fix/other", "main", &[("c.txt", "c\n")], "add c");
    w.git(&w.origin, &["update-ref", "refs/heads/main", &moved]);
    let o = w.land_as(&pin, APPROVAL, &["--apply", "--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 attempt 1 at its order"), "{text}");
    assert!(text.contains("wrote no verdict"), "{text}");
    assert!(text.contains("trunk moved since the land parked"), "{text}");
    unchanged(&w);
    assert_eq!(w.at("main"), moved);
}

/// The proof that a recorded head is derived from the pinned one needs the pinned head itself:
/// here it cannot be fetched (origin does not have it). That is evidence unavailable, not a
/// mismatch: the land parks, nothing is signed or sent, and the order stands for the next run.
#[test]
fn evidence_the_replay_cannot_read_parks_and_does_not_spend_the_order() {
    let w = world();
    w.git(&w.seed, &["checkout", "-q", "-B", "local-only", "main"]);
    std::fs::write(w.seed.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    w.git(&w.seed, &["commit", "-q", "-am", "shout two"]);
    let pinned = w.git(&w.seed, &["rev-parse", "HEAD"]);
    let main = w.at("main");
    let restack = w.git(
        &w.seed,
        &["commit-tree", &format!("{pinned}^{{tree}}"), "-p", &main, "-m", "Shout the second line"],
    );
    w.git(
        &w.seed,
        &["push", "-q", &w.origin.to_string_lossy(), &format!("{restack}:refs/heads/fix/one")],
    );
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::create_dir_all(w.state()).unwrap();
    std::fs::write(w.state().join("heads"), format!("7 {pinned} {restack}\n")).unwrap();
    let pin = format!("7@{pinned}");
    let order = format!("idem.is/land/o/r/7@{pinned}/{APPROVAL}");
    for _ in 0..2 {
        let o = w.apply_prs(&pin, &["--lander-sha256", LANDER]);
        assert!(!o.status.success(), "{}", all(&o));
        let text = out(&o);
        assert!(text.starts_with("parked: 7 the proof that "), "{text}");
        assert!(text.contains("the order stands"), "{text}");
    }
    assert_eq!(
        attempts(&w, &order),
        [(1, "parked".to_string(), false), (2, "parked".to_string(), false)]
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!(w.at("fix/one"), restack);
}

#[test]
fn a_parked_land_refuses_changed_terms_and_a_withdrawn_approval() {
    let w = world();
    let (h, second) = two_independent(&w);
    let pin = format!("7@{h}");
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "in_progress", None)]),
    )
    .unwrap();
    let pins = format!("pin: o/r#{pin}\npin: o/r#8@{second}");
    let pinned = json!([
        {"repo": "o/r", "pr": 7, "branch": null, "head": h},
        {"repo": "o/r", "pr": 8, "branch": null, "head": second},
    ]);
    w.approval_record(APPROVAL, &pins, "bobby", true, "", 0);
    w.pins_record(APPROVAL, "approved", pinned.clone(), "2099-01-01T00:00:00Z");
    let o = w.land_as(&pin, APPROVAL, &["--apply", "--lander-sha256", LANDER]);
    assert!(out(&o).starts_with("parked: 7 "), "{}", all(&o));
    let signed = w.at("fix/one");
    w.approval_record(OTHER_APPROVAL, &pins, "bobby", true, "", 0);
    w.pins_record(OTHER_APPROVAL, "approved", pinned, "2099-01-01T00:00:00Z");
    let more = format!("{pin},8@{second}");
    let other_hash = "b".repeat(64);
    for (prs, approval, args, expected) in [
        (
            pin.as_str(),
            OTHER_APPROVAL,
            vec!["--apply", "--lander-sha256", LANDER],
            "same --approval",
        ),
        (
            pin.as_str(),
            APPROVAL,
            vec!["--apply", "--lander-sha256", other_hash.as_str()],
            "same --lander-sha256",
        ),
        (
            pin.as_str(),
            APPROVAL,
            vec!["--apply"],
            "same --lander-sha256",
        ),
        (
            more.as_str(),
            APPROVAL,
            vec!["--apply", "--lander-sha256", LANDER],
            "prs was",
        ),
    ] {
        let o = w.land_as(prs, approval, &args);
        assert!(
            !o.status.success() && all(&o).contains(expected),
            "{}",
            all(&o)
        );
    }
    w.git(&w.origin, &["update-ref", "refs/heads/fix/one", &h]);
    let o = w.land_as(&pin, APPROVAL, &["--apply", "--lander-sha256", LANDER]);
    assert!(out(&o).contains("not the commit it parked on"), "{}", all(&o));
    w.git(&w.origin, &["update-ref", "refs/heads/fix/one", &signed]);
    w.approval_record(APPROVAL, &pins, "bobby", false, "withdrawn", 1);
    let o = w.land_as(&pin, APPROVAL, &["--apply", "--lander-sha256", LANDER]);
    assert!(
        !o.status.success() && all(&o).contains("withdrawn"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 1);
    assert!(w.writes().is_empty());
}

/// The first run lands 7 and stops at 8, which GitHub will not merge yet; both were signed at
/// the start. The second run skips 7 and refuses to restack 8 onto the moved trunk.
#[test]
fn a_run_again_skips_what_landed_and_refuses_to_restack_on_moved_trunk() {
    let w = world();
    two_independent(&w);
    w.set(8, "mergeable", "blocked");
    let o = w.apply_prs("7,8", &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert!(
        lines[1].starts_with("parked: 8 GitHub still says blocked after 40 seconds"),
        "{text}"
    );
    assert_eq!(w.signatures(), 2);
    let signed = w.at("fix/two");

    assert!(!w.dir.join("chitin-state/marks").exists());
    w.set(8, "mergeable", "clean");
    let o = w.apply_prs("7,8", &["--lander-sha256", LANDER]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "already landed: 7 Shout the second line");
    assert!(
        lines[1].contains("trunk moved since the land parked"),
        "{text}"
    );
    assert_eq!(w.signatures(), 2);
    assert_eq!(w.at("fix/two"), signed);
    assert!(!w.data.join("merge-8.json").exists());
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

    let o = w.apply_prs("7,8", &[]);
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
        "Add two\n\n- add two"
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
    let o = w.apply_prs("7,8", &[]);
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
        out(&o).lines().collect::<Vec<_>>()[..2],
        [
            "would sign: 7 Shout the second line (1 file, +1 -1; signed at the start)",
            "conflict: 8 it does not go onto main cleanly: a.txt",
        ]
    );
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert_eq!(lines[1], "conflict: 8 it does not go onto main cleanly: a.txt");
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
}

/// 8's base is 7's branch, and 7 has not landed and is not before it in the queue. Its tree on
/// the trunk would carry 7's change too, under 8's title: it stops instead, in the dry run and
/// in the real one, alone or queued before its parent. Nothing is signed or re-pointed.
#[test]
fn a_pull_request_whose_base_has_not_landed_is_stopped_not_landed_with_its_parents_change() {
    let w = world();
    w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    let two = w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.pr(8, "Add two", "stack/two", "stack/one", false);
    let stop = "stopped: 8 its base is stack/one, which this run does not know as landed and is not earlier in this queue: land that first or put it before this one; if it was landed by the old landing script, add --heads-from with that script's record, or let GitHub re-point this pull request to the trunk and run again";
    let o = w.land(&["--github-repo", "o/r", "--prs", "8"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(out(&o).lines().next(), Some(stop));
    for prs in ["8", "8,7"] {
        let o = w.apply_prs(prs, &[]);
        assert!(!o.status.success(), "{prs}: {}", all(&o));
        let text = out(&o);
        let lines: Vec<&str> = text.lines().collect();
        // with 7 queued after it, the run knows 8's parent and names it
        let want = if prs == "8,7" {
            "stopped: 8 it stands on pull request 7, which has not landed on main: land 7 first (put it earlier in the queue)"
        } else {
            stop
        };
        assert_eq!(lines[0], want, "{prs}");
        if prs == "8,7" {
            assert_eq!(lines[1], "not reached: 7", "{text}");
        }
    }
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
    assert_eq!(w.at("stack/two"), two);
}

/// 8 was cut from 7's branch, and GitHub already points it at the trunk. Queued before 7, its
/// tree on the trunk would carry 7's change under 8's title. Every queued head is read before
/// any is built, so 8 is seen as standing on 7, and stops before any signature.
#[test]
fn a_child_queued_before_its_parent_stops_even_when_its_base_is_the_trunk() {
    let w = world();
    w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.pr(8, "Add two", "stack/two", "main", false);
    let o = w.apply_prs("8,7", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert_eq!(
        text.lines().next(),
        Some("stopped: 8 it stands on pull request 7, which has not landed on main: land 7 first (put it earlier in the queue)"),
        "{text}"
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// `--prs 7@<head>` (the queue file's `head`): the head it was queued at. A session pushed
/// since: nothing is signed. Queued at the head it has, it lands, and the signed commit that
/// replaces that head on the way is still the queued one.
#[test]
fn a_head_that_moved_since_it_was_queued_stops_before_any_signature() {
    let w = world();
    let queued = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let now = w.branch(
        "fix/one",
        "fix/one",
        &[("c.txt", "later\n")],
        "pushed after the dry run",
    );
    let o = w.apply_prs(&format!("7@{queued}"), &[]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("stopped: 7 the head moved since it was queued: it is "),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.at("fix/one"), now);

    let o = w.apply_prs(&format!("7@{now}"), &[]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 "), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
}

/// Before any signature: the account gh acts as must be able to push. And the first commit
/// signed ahead must show as verified before the others are signed: here it does not, so one
/// signature is spent, one branch is rewritten, and the second pull request is untouched.
#[test]
fn no_push_right_stops_before_a_signature_and_an_unverified_first_commit_stops_the_rest() {
    let w = world();
    let (_, two) = two_independent(&w);
    std::fs::write(w.data.join("no-push"), "").unwrap();
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("may not push to o/r"), "{}", all(&o));
    assert_eq!(w.signatures(), 0);
    // a dry run signs nothing, and needs no push right
    assert!(w.land(&["--github-repo", "o/r", "--prs", "7,8"]).status.success());

    std::fs::remove_file(w.data.join("no-push")).unwrap();
    std::fs::write(w.data.join("unverified"), "").unwrap();
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("stopped: 7 GitHub does not show the first signed commit "),
        "{text}"
    );
    assert!(lines[0].contains("Only this one branch was rewritten"), "{text}");
    assert_eq!(lines[1], "not reached: 8");
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// A check-runs read that GitHub refuses is not "nothing has reported yet": after three in a
/// row the run parks with what GitHub said, instead of waiting out the configured ceiling.
#[test]
fn a_checks_read_that_fails_stops_with_what_github_said() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("checks-403"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("parked: 7 its checks could not be read"), "{text}");
    assert!(text.contains("API rate limit exceeded"), "{text}");
    let reads = w.log().iter().filter(|l| l.contains("/check-runs")).count();
    assert_eq!(reads, 3);
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// gh sent to another host by GH_HOST would read and merge there while git pushes to
/// github.com: refused before anything is read or made.
#[test]
fn a_gh_host_that_is_not_github_com_is_refused() {
    let w = world();
    two_independent(&w);
    let mut c = w.cake();
    w.with_approval(&mut c, APPROVAL);
    let o = c
        .env("GH_HOST", "ghe.example.com")
        .arg("--state")
        .arg(w.state())
        .args([
            "--github-repo",
            "o/r",
            "--prs",
            &w.approve_prs("7,8"),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("GH_HOST is ghe.example.com"), "{}", all(&o));
    assert_eq!(w.log(), Vec::<String>::new());
    assert!(!w.state().exists());
}

/// 7 was landed by the old script: it is merged on GitHub, its change is on main, and this
/// state directory has no record of it. 8 was stacked on it. With the script's heads file
/// (`<pr> <original head>`) 8 is seen as stacked on 7 and merged against 7's original head.
#[test]
fn a_heads_file_from_the_script_makes_a_child_of_a_script_landed_parent_stacked() {
    let w = world();
    let one = w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    // the script's landing of 7: its change on main as one commit, and the pull request merged
    let landed = w.branch("main", "main", &[("one.txt", "1\n")], "Add one (#7)");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.set(7, "state", "merged");
    w.set(7, "head", &one);
    w.set(7, "merge_commit", &landed);
    w.pr(8, "Add two", "stack/two", "main", false);
    let heads = w.dir.join("landed-heads");
    std::fs::write(&heads, format!("7 {one}\n")).unwrap();

    let o = w.land(&["--github-repo", "o/r", "--prs", "8", "--json"]);
    assert!(o.status.success(), "{}", all(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert!(v["prs"][0]["stacked_on"].is_null(), "{v}");

    let o = w.land(&[
        "--github-repo",
        "o/r",
        "--prs",
        "8",
        "--json",
        "--heads-from",
        &heads.to_string_lossy(),
    ]);
    assert!(o.status.success(), "{}", all(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["prs"][0]["stacked_on"], 7, "{v}");
    assert_eq!(v["prs"][0]["state"], "would-sign");
    assert_eq!(v["prs"][0]["detail"], "1 file, +1 -0; signed at the start");
}

/// GitHub answers the re-point with a 200 and does not do it (the stand-in ignores the PATCH).
/// The base is read once more just before the merge, and a base that is not the trunk stops:
/// the merge would have gone into 7's branch.
#[test]
fn a_base_that_is_not_the_trunk_just_before_the_merge_stops_it() {
    let w = world();
    w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.pr(8, "Add two", "stack/two", "stack/one", false);
    std::fs::write(w.data.join("patch-ignored"), "").unwrap();
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert!(
        lines[1].starts_with("stopped: 8 its base is stack/one just before the merge, not main"),
        "{text}"
    );
    assert_eq!(
        w.writes(),
        [
            "api -X PUT repos/o/r/pulls/7/merge -i --input -",
            "api -X PATCH repos/o/r/pulls/8 -i --input -",
        ]
    );
}

/// One run per state directory: while another process holds the lock, a second run stops
/// before it reads anything and names the holder's pid; once the holder lets go (as the
/// operating system does when a run ends, killed or not), a run goes ahead.
#[test]
fn a_held_lock_stops_the_run_and_one_let_go_does_not() {
    let w = world();
    two_independent(&w);
    std::fs::create_dir_all(w.state()).unwrap();
    let path = w.state().join("lock");
    // held by this test's own process
    std::fs::write(&path, format!("{}\n", std::process::id())).unwrap();
    let held = std::fs::File::open(&path).unwrap();
    held.lock().unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains(&format!("another cake land is running here (pid {}", std::process::id())),
        "{}",
        all(&o)
    );
    assert_eq!(w.log(), Vec::<String>::new());
    // let go, as a killed run's lock is: the file is left behind, and that is no obstacle
    drop(held);
    assert!(path.exists());
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8"]);
    assert!(o.status.success(), "{}", all(&o));
}

/// The stand-in makes GitHub's own commits with jq; without it these tests say so and pass.
fn has_jq() -> bool {
    let there = Command::new("jq").arg("--version").output().is_ok_and(|o| o.status.success());
    if !there {
        eprintln!("jq is not on PATH: the --signer github tests need it for the stand-in gh");
    }
    there
}

/// `--signer github`: GitHub makes the one commit on a scratch branch at the trunk's tip, as the
/// account gh acts as. No key signs, the scratch branch is gone after, and what is pushed and
/// merged is exactly that commit, holding the built tree, an executable keeping its mode.
#[test]
fn signer_github_has_github_make_the_commit_and_no_key_signs() {
    if !has_jq() {
        return;
    }
    let w = world();
    w.git(&w.seed, &["checkout", "-q", "main"]);
    std::fs::write(w.seed.join("run.sh"), "#!/bin/sh\necho one\n").unwrap();
    std::fs::set_permissions(w.seed.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    w.git(&w.seed, &["add", "-A"]);
    w.git(&w.seed, &["commit", "-q", "-m", "a script"]);
    w.git(&w.seed, &["push", "-q", &w.origin.to_string_lossy(), "HEAD:refs/heads/main"]);
    let base = w.at("main");
    let head = w.branch(
        "fix/one",
        "main",
        &[("a.txt", "one\nTWO\nthree\n"), ("run.sh", "#!/bin/sh\necho TWO\n"), ("new.txt", "new\n")],
        "shout two",
    );
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--signer", "github"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(
        out(&o).contains("--signer github"),
        "the line that acts keeps the signer: {}",
        out(&o)
    );
    let o = w.apply_prs("7", &["--signer", "github"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 Shout the second line"), "{}", all(&o));
    assert_eq!(w.signatures(), 0, "no key signed");
    let heads = w.heads();
    assert_eq!(heads.len(), 1);
    let (n, original, made) = heads[0].clone();
    assert_eq!((n, original), (7, head.clone()));
    // GitHub's commit: on the trunk's tip, the branch's whole change, the executable still one
    assert_eq!(w.at(&format!("{made}^")), base);
    assert_eq!(w.git(&w.origin, &["log", "-1", "--format=%cn", &made]), "GitHub");
    assert_eq!(
        w.git(&w.origin, &["diff", "--name-only", &format!("{made}^"), &made]),
        "a.txt\nnew.txt\nrun.sh"
    );
    assert!(w.git(&w.origin, &["ls-tree", &made, "run.sh"]).starts_with("100755 "));
    assert_eq!(
        w.git(&w.origin, &["log", "-1", "--format=%B", &made]),
        "Shout the second line\n\n- shout two"
    );
    assert_eq!(w.merge_body(7), json!({ "merge_method": "squash", "sha": made }));
    // the scratch branch was made at the trunk's tip and is gone
    let made_refs = std::fs::read_to_string(w.data.join("refs-made")).unwrap();
    assert_eq!(made_refs.trim(), format!("refs/heads/cake-land/github-sign/7-{}", &base[..12]));
    assert!(w.git(&w.origin, &["for-each-ref", "refs/heads/cake-land"]).is_empty());
}

/// `--signer github` signs only the account's own pull requests, and never a change under
/// `.github/` or one GitHub cannot make exactly: those stop before anything is written.
#[test]
fn signer_github_refuses_another_accounts_pr_and_what_it_cannot_make() {
    if !has_jq() {
        return;
    }
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    w.set(7, "author", "someone");
    let o = w.apply_prs("7", &["--signer", "github"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("stopped: 7 it was opened by someone, and --signer github has GitHub sign as me"),
        "{}",
        all(&o)
    );

    std::fs::create_dir_all(w.seed.join(".github")).unwrap();
    w.branch("ci/change", "main", &[(".github/ci.yml", "on: push\n")], "change the checks");
    w.pr(8, "Change the checks", "ci/change", "main", false);
    let o = w.apply_prs("8", &["--signer", "github"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains("under .github/, which keeps your own key"), "{}", all(&o));

    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert!(!w.data.join("refs-made").exists());
    assert_eq!(w.signatures(), 0);
    // the same pull request lands with the user's own key
    let o = w.apply_prs("8", &[]);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 1);

    let o = w.land(&["--github-repo", "o/r", "--prs", "8", "--signer", "gpg"]);
    assert!(!o.status.success());
    assert!(all(&o).contains("--signer is git or github"), "{}", all(&o));
}

#[test]
fn the_merge_call_never_carries_bypass_rules() {
    let w = world();
    two_independent(&w);
    let o = w.apply_prs("7,8", &[]);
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

#[test]
fn detach_without_apply_is_refused() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let o = w
        .cake()
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue, "--detach"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--detach needs --apply"), "{}", all(&o));
    // nothing started: no record, no log
    assert!(!w.dir.join("runs").exists());
}

/// A running record for the repo o/r whose pid is this test's own, and whose command is this
/// test program's command line (its words joined, as `ps -o command=` shows them and as cake
/// records its own): so it is alive, as far as `cake` can tell.
fn live_record(w: &World) -> String {
    let id = "20261210T100000Z-cake-land";
    let mut v = record(id, "running", std::process::id());
    v["repo"] = json!("o/r");
    v["command"] = json!(std::env::args().collect::<Vec<_>>().join(" "));
    std::fs::create_dir_all(w.dir.join("runs")).unwrap();
    std::fs::write(w.dir.join("runs").join(format!("{id}.json")), v.to_string()).unwrap();
    id.to_string()
}

#[test]
fn a_second_live_run_on_the_same_repo_is_refused() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let id = live_record(&w);
    let pid = std::process::id().to_string();
    for extra in [&[][..], &["--detach"][..]] {
        let o = w.apply_two_queue(&queue).args(extra).output().unwrap();
        assert!(!o.status.success(), "{}", all(&o));
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains(&id) && err.contains(&format!("pid {pid}")), "{err}");
        assert!(err.contains("nothing was done"), "{err}");
    }
    // refused before any signature or call to GitHub, and no second record
    assert!(w.log().is_empty(), "{:?}", w.log());
    assert_eq!(std::fs::read_dir(w.dir.join("runs")).unwrap().count(), 1);
    // a dry run is not a second run
    let o = w.land(&["--queue", &queue]);
    assert!(o.status.success(), "{}", all(&o));
}

/// A pid is given again to other processes (in a fresh container, the same pid with the same
/// command line is common): a running record whose pid exists, runs its command, but started at
/// another time is an older run's, stale, and refuses nothing.
#[test]
fn a_running_record_whose_pid_was_given_again_is_stale_and_refuses_nothing() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let id = live_record(&w);
    let path = w.dir.join("runs").join(format!("{id}.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["pid_start"] = json!("1");
    std::fs::write(&path, v.to_string()).unwrap();
    // (a pid that runs another command than the record's is held stale by the unit tests in
    // runs.rs, over a process table of their own: a live pid's command line cannot be read in
    // every build sandbox)
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .arg("runs")
        .env("RUNS_DIR", w.dir.join("runs"))
        .output()
        .unwrap();
    let text = out(&o);
    assert!(text.contains(&format!("{id}: stale (pid ")), "{text}");
    let o = w.apply_two_queue(&queue).output().unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 2, "{}", all(&o));
}

/// The repo's lock refuses a second --apply run even before the first has written its record.
#[test]
fn a_held_repo_lock_refuses_an_apply_run_before_anything_is_done() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let runs = w.dir.join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    // held by this test's own process, as a run that has not written its record yet holds it
    let held = std::fs::File::create(runs.join("o+r.lock")).unwrap();
    held.lock().unwrap();
    let o = w.apply_two_queue(&queue).output().unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(err.contains("another cake land run holds") && err.contains("o+r.lock"), "{err}");
    assert!(err.contains("nothing was done"), "{err}");
    assert!(w.log().is_empty(), "{:?}", w.log());
    // no record: the lock is taken before the run has one
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 1);
    // let go: the run goes ahead
    drop(held);
    let o = w.apply_two_queue(&queue).output().unwrap();
    assert!(o.status.success(), "{}", all(&o));
}

/// `--apply --detach` prints one line and returns; the id and the log it names are the ones the
/// detached run's record has, and that run lands the queue by itself.
#[test]
fn a_detached_run_names_the_id_and_log_its_record_has() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let o = w.apply_two_queue(&queue).arg("--detach").output().unwrap();
    assert!(o.status.success(), "{}", all(&o));
    let text = out(&o);
    let id = text
        .strip_prefix("started ")
        .and_then(|t| t.split(" (pid ").next())
        .unwrap_or_else(|| panic!("{text}"))
        .to_string();
    let log = text
        .split("Log: ")
        .nth(1)
        .and_then(|t| t.split(". Check: ").next())
        .unwrap_or_else(|| panic!("{text}"))
        .to_string();
    // the run goes on by itself: wait (at most 60 seconds) for its record to say it ended
    let record = w.dir.join("runs").join(format!("{id}.json"));
    let mut v = Value::Null;
    for _ in 0..1200 {
        if let Some(r) = std::fs::read_to_string(&record)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            v = r;
            if v["state"] != "running" {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    // the record and the log were claimed under one id: the one printed
    assert!(log.ends_with(&format!("/logs/{id}.out")), "{text}");
    assert_eq!(v["id"], id.as_str(), "{text}\n{v}\n{said}");
    assert_eq!(v["log"], log.as_str(), "{text}\n{v}\n{said}");
    assert_eq!(v["mode"], "apply", "{v}");
    assert_eq!(v["state"], "done", "{v}\n{said}");
    assert!(Path::new(&log).is_file(), "{log}");
    assert_eq!(w.signatures(), 2, "{said}");
}

/// A detached run that stops at once (here: another run holds its state directory) is not said
/// to have started: its record, claimed for it, says why, and the command exits 1.
#[test]
fn a_detached_run_that_stops_at_once_says_why_and_exits_1() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    std::fs::create_dir_all(w.state()).unwrap();
    let path = w.state().join("lock");
    std::fs::write(&path, format!("{}\n", std::process::id())).unwrap();
    let held = std::fs::File::open(&path).unwrap();
    held.lock().unwrap();
    let o = w.apply_two_queue(&queue).arg("--detach").output().unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        err.contains(" stopped at once: ") && err.contains("another cake land is running here"),
        "{err}"
    );
    assert!(!out(&o).contains("started "), "{}", all(&o));
    // its record says so, under the id of its log
    let records: Vec<Value> = std::fs::read_dir(w.dir.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["state"], "stopped", "{}", records[0]);
    let id = records[0]["id"].as_str().unwrap();
    assert!(w.dir.join("runs").join("logs").join(format!("{id}.out")).is_file());
    assert_eq!(w.signatures(), 0);
    drop(held);
}

#[test]
fn cake_runs_tail_prints_the_line_and_the_last_40_lines_of_the_log() {
    let d = tempfile::tempdir().unwrap();
    let id = "20261210T100000Z-cake-land";
    let log = d.path().join("logs").join(format!("{id}.out"));
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let text: String = (1..=50).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&log, text).unwrap();
    let mut v = record(id, "done", 1);
    v["log"] = json!(log.to_string_lossy());
    std::fs::write(d.path().join(format!("{id}.json")), v.to_string()).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .args(["runs", "tail", id])
        .env("RUNS_DIR", d.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with(&format!("{id}: done, apply")), "{text}");
    assert!(text.contains("line 50\n") && text.contains("line 11\n"), "{text}");
    assert!(!text.contains("line 10\n"), "{text}");
    // read-only: the record and the log are all there is
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
    // an id nobody has is said
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .args(["runs", "tail", "nope"])
        .env("RUNS_DIR", d.path())
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("no run nope"), "{}", all(&o));
}

/// Who `cake runs stop` takes the user to be: whoever `id -un` names, else $USER, which the tests
/// set to `tester` so a bare environment still has one.
fn me() -> String {
    Command::new("id")
        .arg("-un")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "tester".to_string())
}

/// `cake runs stop` signals a live run: the whole group of a run that leads its own (as a
/// detached run does), the pid alone of one that shares a group. Asked for by pid, it takes the
/// running record over a newer finished one with the same pid. A record naming pid 1 is refused.
#[test]
fn cake_runs_stop_signals_a_live_run_and_refuses_pid_one() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let d = tempfile::tempdir().unwrap();
    let me = me();
    let put = |id: &str, pid: u32, state: &str| {
        let mut v = record(id, state, pid);
        v["owner"] = json!(me);
        // what the pid runs, word for word (no start time: held to the command)
        v["command"] = json!("sleep 30");
        std::fs::write(d.path().join(format!("{id}.json")), v.to_string()).unwrap();
    };
    let stop = |want: &str| {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .args(["runs", "stop", want])
            .env("RUNS_DIR", d.path())
            .env("USER", "tester")
            .output()
            .unwrap()
    };
    let mut lead = Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
    let pid = lead.id();
    put("20261210T100000Z-cake-land", pid, "running");
    put("20261211T100000Z-cake-land", pid, "done");
    let o = stop(&pid.to_string());
    assert!(o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with(&format!(
            "sent TERM to process group {pid} of run 20261210T100000Z-cake-land"
        )),
        "{}",
        all(&o)
    );
    assert_eq!(lead.wait().unwrap().signal(), Some(15));
    // in this test's own group: the signal goes to the pid alone
    let mut alone = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = alone.id();
    put("20261210T110000Z-cake-land", pid, "running");
    let o = stop("20261210T110000Z-cake-land");
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with(&format!("sent TERM to pid {pid} (it shares")), "{}", all(&o));
    assert_eq!(alone.wait().unwrap().signal(), Some(15));
    // pid 1 would be init: refused, nothing sent
    put("20261210T120000Z-cake-land", 1, "running");
    let o = stop("20261210T120000Z-cake-land");
    assert!(!o.status.success(), "{}", all(&o));
    assert!(all(&o).contains("names pid 1,"), "{}", all(&o));
}

#[test]
fn cake_runs_stop_refuses_a_dead_pid_and_another_owner() {
    let d = tempfile::tempdir().unwrap();
    let mut child = Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let me = me();
    let me = me.as_str();
    let put = |id: &str, owner: &str| {
        let mut v = record(id, "running", dead);
        v["owner"] = json!(owner);
        std::fs::write(d.path().join(format!("{id}.json")), v.to_string()).unwrap();
    };
    put("20261210T100000Z-cake-land", me);
    put("20261209T100000Z-cake-land", "someone-else");
    let stop = |id: &str| {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .args(["runs", "stop", id])
            .env("RUNS_DIR", d.path())
            .env("USER", "tester")
            .output()
            .unwrap()
    };
    // the pid is gone: nothing is sent
    let o = stop("20261210T100000Z-cake-land");
    let text = all(&o);
    assert!(text.contains("is stale") && text.contains("nothing to stop"), "{text}");
    assert!(!text.contains("sent TERM"), "{text}");
    // not the owner: refused
    let o = stop("20261209T100000Z-cake-land");
    assert!(!o.status.success(), "{}", all(&o));
    assert!(all(&o).contains("belongs to someone-else"), "{}", all(&o));
    // the records are as they were
    let v: Value = serde_json::from_str(
        &std::fs::read_to_string(d.path().join("20261210T100000Z-cake-land.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(v["state"], "running");
}
