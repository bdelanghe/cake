//! The seal on `cake land --prs`: what is pushed is the one signed commit cake made, whatever the
//! state clone holds. Each test runs the real binary against a bare origin on disk, a stand-in gh
//! and a throwaway signing key (the same world as `land_prs.rs`), and puts a git wrapper first on
//! PATH that does one nasty thing at the one moment it matters.
#![cfg(feature = "test-signers")]
#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

/// The stand-in gh. cake calls `gh api -X METHOD path -i [--input -]`, or `gh api graphql -i
/// --input -`. Every call is a line of the log; "verified" is what GitHub would say: git verifies
/// the commit's signature against the keys GitHub knows (`github-signers`: the test's signing key
/// and GitHub's own web-flow key), so a commit GitHub makes is verified by GitHub's key and no
/// other, and an unsigned one never is; a merge is a squash made in origin, refused unless it
/// names the head.
const GH: &str = r#"#!/bin/sh
D='@D@'
O='@O@'
echo "$*" >> "$D/gh.log"
# the repository read is asked of github.com (`api --hostname github.com ...`): drop the host
if [ "$2" = --hostname ]; then a=$1; shift 3; set -- "$a" "$@"; fi
body=$(cat)
reply() { printf 'HTTP/2.0 %s\n\n' "$1"; }
# GitHub makes a commit itself (`--signer github`): on the branch named, whose head must be the one
# named, signed with GitHub's own web-flow key (a throwaway here, never the pinned one); a
# modified file keeps its mode and a new one is 100644. Needs jq.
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
  new=$(git -C "$O" -c user.name=GitHub -c user.email=noreply@github.com -c gpg.format=ssh -c user.signingkey="$D/web-flow-key" -c gpg.ssh.program='@K@' commit-tree -S -p "$head" -m "$msg" "$tree")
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
  'GET repos/o/r/commits/'*'/check-runs')
    if [ -f "$D/checks-403" ]; then reply '403 Forbidden'; printf '{"message":"API rate limit exceeded"}'; exit 0; fi
    reply '200 OK'; cat "$D/checks.json" ;;
  'GET repos/o/r/commits/'*)
    sha=${path##*/}
    if [ ! -f "$D/unverified" ] && git -C "$O" -c gpg.format=ssh -c gpg.ssh.allowedSignersFile="$D/github-signers" -c gpg.ssh.program='@K@' verify-commit "$sha" > /dev/null 2>&1; then v=true; why=valid; else v=false; why=unsigned; fi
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

/// The user's ssh signing program (git's `gpg.ssh.program`): the real ssh-keygen, and a `SIGN`
/// line in the log for each signature, in order with gh's calls.
const SIGNER: &str = r#"#!/bin/sh
case " $* " in *" -Y sign "*) echo SIGN >> '@D@/gh.log' ;; esac
exec '@K@' "$@"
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
    /// the absolute ssh-keygen (never by PATH)
    ssh_keygen: PathBuf,
    /// `CAKE_TEST_GIT_SIGNER`: the throwaway key git signs with, pinned for cake
    pinned: String,
}

/// A throwaway ed25519 key at `file`: `<principal> <type> <base64> <fingerprint>`.
fn ssh_key(ssh_keygen: &Path, file: &Path, principal: &str) -> String {
    let ok = Command::new(ssh_keygen)
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "throwaway", "-f"])
        .arg(file)
        .status()
        .unwrap();
    assert!(ok.success());
    let line = std::fs::read_to_string(file.with_extension("pub")).unwrap();
    let w: Vec<&str> = line.split_whitespace().collect();
    let o = Command::new(ssh_keygen)
        .args(["-l", "-E", "sha256", "-f"])
        .arg(file.with_extension("pub"))
        .output()
        .unwrap();
    let fp = String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1).unwrap().to_string();
    format!("{principal} {} {} {fp}", w[0], w[1])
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
    let ssh_keygen = std::path::PathBuf::from(cake_core::signed_by::ssh_keygen());
    let key = dir.join("signing-key");
    let pinned = ssh_key(&ssh_keygen, &key, "signer@example.com");
    // GitHub's own web-flow key, and the keys GitHub would verify a signature by
    let web_flow = ssh_key(&ssh_keygen, &data.join("web-flow-key"), "noreply@github.com");
    let known = |line: &str| line.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
    std::fs::write(
        data.join("github-signers"),
        format!("{}\n{}\n", known(&pinned), known(&web_flow)),
    )
    .unwrap();
    let place = |text: &str| {
        text.replace("@D@", &data.to_string_lossy())
            .replace("@O@", &origin.to_string_lossy())
            .replace("@K@", &ssh_keygen.to_string_lossy())
    };
    script(&gh, &place(GH));
    script(&signer, &place(SIGNER));
    let _ = std::fs::remove_file(data.join("gh.log"));
    std::fs::write(
        &config,
        format!(
            "[user]\n\tname = Test Signer\n\temail = signer@example.com\n\tsigningkey = {}\n[gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = \"{}\"\n[init]\n\tdefaultBranch = main\n",
            key.display(),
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
        ssh_keygen,
        pinned,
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
            // the run record goes in the world, not in the user's own runs directory
            .env("RUNS_DIR", self.dir.join("runs"))
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("CAKE_TEST_GIT_SIGNER", &self.pinned)
            // the program cake has git sign with: the logging wrapper of the same ssh-keygen
            .env("CAKE_TEST_GIT_SIGNING_PROGRAM", self.dir.join("signer"))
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

/// A git that is the real git except in four ways, chosen by `@D@/mode`:
/// `plant`: after `commit-tree -S` prints the signed commit C, a branch named for C's full id is
/// made in the state clone, pointing at the unsigned head in `@D@/unsigned`;
/// `config`: before it, the state clone is given a push URL, a pushInsteadOf, a hooks directory and
/// a signing key command, each aimed at a decoy or a marker;
/// `rewrite`: before it, the message file git is told to read is overwritten;
/// `lie`: once a push has gone through, `ls-remote` answers the id in `@D@/lie`.
const WRAPPED_GIT: &str = r#"#!/bin/sh
real='@G@'
D='@D@'
clone='@CLONE@'
mode=$(cat "$D/mode" 2>/dev/null)
case " $* " in
*" push "*)
  "$real" "$@"; rc=$?
  [ "$rc" = 0 ] && : > "$D/pushed"
  exit $rc ;;
*" ls-remote "*)
  if [ "$mode" = lie ] && [ -f "$D/pushed" ]; then
    printf '%s\trefs/heads/%s\n' "$(cat "$D/lie")" "$(cat "$D/lie-branch")"
    exit 0
  fi
  exec "$real" "$@" ;;
*" commit-tree -S "*) ;;
*) exec "$real" "$@" ;;
esac
case "$mode" in
config)
  "$real" -C "$clone" config remote.origin.pushurl '@DECOY@'
  "$real" -C "$clone" config 'url.@DECOY@.pushInsteadOf' '@ORIGIN@'
  "$real" -C "$clone" config core.hooksPath '@HOOKS@'
  "$real" -C "$clone" config gpg.ssh.defaultKeyCommand '@KEYCMD@' ;;
rewrite)
  prev=''
  for a do
    if [ "$prev" = -F ]; then printf 'a message nobody composed\n' > "$a"; fi
    prev=$a
  done ;;
esac
c=$("$real" "$@") || exit $?
if [ "$mode" = plant ]; then
  "$real" -C "$clone" update-ref "refs/heads/$c" "$(cat "$D/unsigned")"
fi
printf '%s\n' "$c"
"#;

/// A world with pull request 7 open on `fix/one`, and the wrapper git first on PATH in `mode`.
/// Returns the world, the PR's unsigned head and the PATH to run cake with.
fn wrapped(mode: &str) -> (World, String, String) {
    let w = world();
    let head = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let real = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
    assert!(real.starts_with('/'), "git on PATH: {real:?}");
    let decoy = w.dir.join("decoy.git");
    w.git(&w.dir, &["init", "-q", "--bare", &decoy.to_string_lossy()]);
    let hooks = w.dir.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    script(
        &hooks.join("pre-push"),
        // the marker says where the hook ran and for what, so a failure names the push
        &format!(
            "#!/bin/sh\necho \"hook in $PWD git-dir=$GIT_DIR args=$*\" >> '{}'\nexit 0\n",
            w.dir.join("marker-hook").display()
        ),
    );
    let keycmd = w.dir.join("keycmd");
    script(
        &keycmd,
        &format!("#!/bin/sh\necho key >> '{}'\nexit 1\n", w.dir.join("marker-key").display()),
    );
    // `script` runs each file once to wait out ETXTBSY, and that run writes the marker: clear
    // both, so a marker afterwards can only come from cake's run
    let _ = std::fs::remove_file(w.dir.join("marker-hook"));
    let _ = std::fs::remove_file(w.dir.join("marker-key"));
    let fake = w.dir.join("fake-bin");
    std::fs::create_dir_all(&fake).unwrap();
    let text = WRAPPED_GIT
        .replace("@G@", &real)
        .replace("@D@", &w.data.to_string_lossy())
        .replace("@CLONE@", &w.state().join("clone").to_string_lossy())
        .replace("@DECOY@", &decoy.to_string_lossy())
        .replace("@ORIGIN@", &w.origin.to_string_lossy())
        .replace("@HOOKS@", &hooks.to_string_lossy())
        .replace("@KEYCMD@", &keycmd.to_string_lossy());
    script(&fake.join("git"), &text);
    std::fs::write(w.data.join("mode"), mode).unwrap();
    std::fs::write(w.data.join("unsigned"), &head).unwrap();
    std::fs::write(w.data.join("lie-branch"), "fix/one").unwrap();
    let path = format!("{}:{}", fake.display(), std::env::var("PATH").unwrap_or_default());
    (w, head, path)
}

fn land_wrapped(w: &World, path: &str) -> Output {
    w.cake()
        .env("PATH", path)
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", "7", "--apply"])
        .output()
        .unwrap()
}

fn audit_events(w: &World) -> Vec<String> {
    std::fs::read_to_string(w.state().join("land.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|a| a["event"].as_str().map(String::from))
        .collect()
}

/// Codex's case: the state clone holds a branch named for the signed commit's full id, pointing at
/// the unsigned head. git resolves `<id>:refs/heads/b` by a local ref of that name first, so a push
/// from the state clone would send the unsigned head. The push is from a fresh repository that
/// holds the signed commit under one ref of cake's own, so the remote gets the signed commit.
#[test]
fn a_branch_named_for_the_signed_commit_in_the_state_clone_does_not_change_what_is_pushed() {
    let (w, unsigned, path) = wrapped("plant");
    let o = land_wrapped(&w, &path);
    let heads = w.heads();
    assert_eq!(heads.len(), 1, "{}", all(&o));
    let signed = heads[0].2.clone();
    assert_ne!(signed, unsigned);
    // the plant happened: the state clone does hold a ref named for the signed id, at the unsigned head
    assert_eq!(
        w.git(&w.state().join("clone"), &["rev-parse", &format!("refs/heads/{signed}")]),
        unsigned
    );
    assert_eq!(w.at("fix/one"), signed, "{}", all(&o));
    assert_ne!(w.at("fix/one"), unsigned);
}

/// The state clone is not trusted for how to push: its `remote.origin.pushurl`, a
/// `url.*.pushInsteadOf`, `core.hooksPath` and `gpg.ssh.defaultKeyCommand`, written into it while
/// the commit is signed, are all aimed at a decoy or a marker. The clone's configuration is read
/// before git runs there again (`cake_core::git_guard`), so the landing stops, nothing is pushed,
/// and none of them is used.
#[test]
fn state_clone_push_config_hooks_and_signing_helper_are_never_used() {
    let (w, unsigned, path) = wrapped("config");
    let o = land_wrapped(&w, &path);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        all(&o).contains("that cake does not run git under; nothing was run"),
        "{}",
        all(&o)
    );
    assert!(w.heads().is_empty(), "{}", all(&o));
    assert_eq!(w.at("fix/one"), unsigned, "{}", all(&o));
    // the decoy never received anything
    let decoy = w.dir.join("decoy.git");
    assert_eq!(w.git(&decoy, &["for-each-ref"]), "");
    // the config was really set in the state clone (the test is not vacuous)
    assert_eq!(
        w.git(&w.state().join("clone"), &["config", "remote.origin.pushurl"]),
        decoy.to_string_lossy()
    );
    // neither the pre-push hook nor the key command ran
    assert!(
        !w.dir.join("marker-hook").exists(),
        "the pre-push hook ran: {}\n{}",
        std::fs::read_to_string(w.dir.join("marker-hook")).unwrap_or_default(),
        all(&o)
    );
    assert!(!w.dir.join("marker-key").exists());
}

/// The message file is rewritten between cake's writing it and git's reading it: the commit that
/// comes back is validly signed but carries another message, so `held_to` refuses before any push.
#[test]
fn a_message_swapped_before_signing_is_refused() {
    let (w, unsigned, path) = wrapped("rewrite");
    let o = land_wrapped(&w, &path);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).lines().any(|l| l.starts_with("stopped: 7 the commit was not signed (")),
        "{}",
        all(&o)
    );
    assert_eq!(w.at("fix/one"), unsigned);
    assert!(w.heads().is_empty());
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// After the push, the remote is asked what the branch is. A remote that answers another id (the
/// push went through, the answer is a lie or a race) stops the land before any merge, and
/// "pushed" is not recorded.
#[test]
fn a_remote_that_answers_another_id_stops_before_the_merge_and_pushed_is_not_recorded() {
    let (w, _unsigned, path) = wrapped("lie");
    let base = w.at("main");
    std::fs::write(w.data.join("lie"), &base).unwrap();
    let o = land_wrapped(&w, &path);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(w.data.join("pushed").exists(), "the push itself ran");
    assert!(!audit_events(&w).iter().any(|e| e == "pushed"), "{:?}", audit_events(&w));
    assert!(
        !w.writes().iter().any(|l| l.contains("-X PUT")),
        "a merge was asked for: {:?}",
        w.writes()
    );
    assert!(!w.data.join("merge-7.json").exists());
}

/// A scratch repository is fed objects by full id and every one is rehashed: bytes of another
/// object under a commit's name are refused by `signed_by::raw`, so no different object can be
/// fed under C's name.
#[test]
fn a_different_object_under_a_commits_name_is_refused_by_the_rehash() {
    let w = world();
    let src = w.dir.join("feeder.git");
    w.git(&w.dir, &["init", "-q", "--bare", &src.to_string_lossy()]);
    let tree = {
        let o = Command::new("git")
            .arg("-C")
            .arg(&src)
            .args(["hash-object", "-t", "tree", "-w", "--stdin"])
            .stdin(std::process::Stdio::null())
            .env("GIT_CONFIG_GLOBAL", &w.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let a = w.git(&src, &["commit-tree", "-m", "a", &tree]);
    let b = w.git(&src, &["commit-tree", "-m", "b", &tree]);
    assert_ne!(a, b);
    let home = w.dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let s = cake_core::seal::Scratch::new(&home).unwrap();
    s.bring(&src, &[&a, &b]).unwrap();
    // honest: both read back as themselves
    assert!(cake_core::signed_by::raw(s.repo(), &a).is_ok());
    let loose = |id: &str| s.repo().join("objects").join(&id[..2]).join(&id[2..]);
    if loose(&a).exists() && loose(&b).exists() {
        let bytes = std::fs::read(loose(&b)).unwrap();
        std::fs::set_permissions(loose(&a), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(loose(&a), bytes).unwrap();
        assert!(cake_core::signed_by::raw(s.repo(), &a).is_err());
    }
    // a name is not an id
    for name in ["main", "HEAD", "refs/heads/main", "abc123"] {
        assert!(
            cake_core::seal::Scratch::new(&home).unwrap().adopt(&src, name).is_err(),
            "{name}"
        );
    }
}
