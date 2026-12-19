//! `cake land --queue` / `--prs` lands ordinary pull requests, end to end and offline: a bare
//! origin on disk, a stand-in gh that answers from it and from a few files and squash-merges in
//! it, and git signing with a throwaway SSH key made here, through a stand-in ssh program that
//! logs each signature. No test reaches GitHub or a real key: git's global configuration is
//! replaced for every command here, and cake is told the throwaway key is the pinned one
//! (`CAKE_TEST_GIT_SIGNER`, read only by a `test-signers` build: hence the feature).
//!
//! cake runs git and gh by one exact path each, the store paths the nix build compiled in, in an
//! environment it builds itself. Here the test root is the world's home (`CAKE_TEST_HOME`, again
//! read only by a `test-signers` build), and the tools are `<root>/bin/{git,gh}`: its git is a wrapper that refuses, and logs as a leak, any
//! variable of the caller's that reaches it, then runs the real git; its gh is the stand-in,
//! which does the same.
#![cfg(feature = "test-signers")]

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
if [ -z "${CAKE_TEST_WRAPPED+x}" ]; then
  leak() { echo "LEAK gh $1" >> "$D/leaks"; echo "cake passed $1 to gh" >&2; exit 99; }
  [ "$HOME" = '@H@' ] || leak HOME
  [ "$PATH" = '/usr/bin:/bin' ] || leak PATH
  [ "$GH_HOST" = github.com ] || leak GH_HOST
  [ "$2" = --hostname ] && [ "$3" = github.com ] || leak "a call without --hostname github.com"
  for v in @HOSTILE@; do eval "[ -z \"\${$v+x}\" ]" || leak "$v"; done
fi
PATH='@P@'; export PATH
# every call is asked of github.com (`api --hostname github.com ...`): drop the host
if [ "$2" = --hostname ]; then a=$1; shift 3; set -- "$a" "$@"; fi
echo "$*" >> "$D/gh.log"
body=$(cat)
reply() { printf 'HTTP/2.0 %s\n\n' "$1"; }
# one unrelated commit on main, by another writer
move_main() {
  t=$(git -C "$O" rev-parse refs/heads/main)
  i="$D/index.move.$$"
  GIT_INDEX_FILE=$i git -C "$O" read-tree "$t"
  b=$(printf 'elsewhere\n' | git -C "$O" hash-object -w --stdin)
  GIT_INDEX_FILE=$i git -C "$O" update-index --add --cacheinfo "100644,$b,elsewhere.txt"
  m=$(GIT_INDEX_FILE=$i git -C "$O" write-tree); rm -f "$i"
  c=$(git -C "$O" -c user.name=Other -c user.email=other@example.com commit-tree -p "$t" -m "another writer" "$m")
  git -C "$O" update-ref refs/heads/main "$c"
}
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
    # another writer lands on main while the checks run (once)
    if [ -f "$D/move-main-on-checks" ]; then rm -f "$D/move-main-on-checks"; move_main; fi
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
    # GitHub lands it on a main that moved under the merge (another writer got there first)
    if [ -f "$D/merge-moves-main" ]; then move_main; fi
    tip=$(git -C "$O" rev-parse refs/heads/main)
    tree=$(git -C "$O" merge-tree --write-tree --merge-base="$(git -C "$O" merge-base "$tip" "$sha")" "$tip" "$sha" | head -n 1)
    # GitHub's squash holds one more file than the head's change
    if [ -f "$D/squash-adds" ]; then
      i="$D/index.sq.$$"
      GIT_INDEX_FILE=$i git -C "$O" read-tree "$tree"
      b=$(printf 'extra\n' | git -C "$O" hash-object -w --stdin)
      GIT_INDEX_FILE=$i git -C "$O" update-index --add --cacheinfo "100644,$b,extra.txt"
      tree=$(GIT_INDEX_FILE=$i git -C "$O" write-tree); rm -f "$i"
    fi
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

/// The test root's git (`<root>/bin/git`, standing in for the pinned one): refuses, and logs as a leak, any variable
/// of the caller's that reached it (git's own children, which carry `CAKE_TEST_WRAPPED`, are not
/// checked), then runs the real git.
const GIT: &str = r#"#!/bin/sh
if [ -z "${CAKE_TEST_WRAPPED+x}" ]; then
  leak() { echo "LEAK git $1" >> '@D@/leaks'; echo "cake passed $1 to git" >&2; exit 99; }
  [ "$HOME" = '@H@' ] || leak HOME
  [ "$PATH" = '/usr/bin:/bin' ] || leak PATH
  case "${GIT_CONFIG_GLOBAL-unset}" in /dev/null|unset) ;; *) leak GIT_CONFIG_GLOBAL ;; esac
  [ "${GIT_CONFIG_NOSYSTEM-}" = 1 ] || leak GIT_CONFIG_NOSYSTEM
  for v in @HOSTILE@ GH_HOST; do eval "[ -z \"\${$v+x}\" ]" || leak "$v"; done
fi
CAKE_TEST_WRAPPED=1; export CAKE_TEST_WRAPPED
exec '@G@' "$@"
"#;

/// Variables of the caller's that must reach neither git nor gh: each one a row of
/// `no_variable_of_the_caller_s_reaches_git_or_gh`, and checked by both stand-ins on every call.
const HOSTILE: &[&str] = &[
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
    "GIT_CONFIG_PARAMETERS",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_TRACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "XDG_CONFIG_HOME",
    "BASH_ENV",
    "ENV",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GH_CONFIG_DIR",
    "GH_ACCOUNT",
    "CAKE_GH",
    "CAKE_GITHUB",
    "CAKE_TEST_GIT_SIGNER",
    "RUNS_DIR",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
];

/// The user's ssh signing program (git's `gpg.ssh.program`): the real ssh-keygen, and a `SIGN`
/// line in the log for each signature, in order with gh's calls.
const SIGNER: &str = r#"#!/bin/sh
case " $* " in *" -Y sign "*) echo SIGN >> '@D@/gh.log' ;; esac
exec '@K@' "$@"
"#;

/// A git that makes a different commit than the one asked for when `@D@/swap` says so (`tree`:
/// the empty tree instead of the one named; `parent`: no parent instead of the one named), and is
/// the real git otherwise. It signs with the same key, so only cake's own reading of what was
/// made can catch it.
const SWAPPING_GIT: &str = r#"#!/bin/sh
real='@G@'
case " $* " in *" commit-tree -S "*) ;; *) exec "$real" "$@" ;; esac
[ -f '@D@/swap' ] || exec "$real" "$@"
mode=$(cat '@D@/swap')
n=$#; i=0; drop=0
for a do
  shift; i=$((i+1))
  if [ "$drop" = 1 ]; then drop=0; continue; fi
  if [ "$mode" = parent ] && [ "$a" = -p ]; then drop=1; continue; fi
  if [ "$mode" = tree ] && [ "$i" = "$n" ]; then a=4b825dc642cb6eb9a060e54bf8d69288fbee4904; fi
  set -- "$@" "$a"
done
exec "$real" "$@"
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
    /// the account's home cake is given (`CAKE_TEST_HOME`): its `.gitconfig` and its nix
    /// profile's git and gh
    home: PathBuf,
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

/// The program `name` on this process's PATH, by its absolute path.
fn which(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(name))
                .find(|f| f.is_file())
        })
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// An executable script, safe to run at once: running a script this thread just wrote fails with
/// ETXTBSY while another test's fork still holds a copy of the write descriptor, so wait that out.
/// (Run here as one of git's own children would be, so the stand-ins check nothing.)
fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(path).env("CAKE_TEST_WRAPPED", "1").output() {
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
    let home = dir.join("home");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (gh, signer, config) = (bin.join("gh"), dir.join("signer"), home.join(".gitconfig"));
    let ssh_keygen = std::path::PathBuf::from(cake_core::signed_by::SSH_KEYGEN);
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
            .replace("@H@", &home.to_string_lossy())
            .replace("@G@", &which("git").to_string_lossy())
            .replace("@P@", &std::env::var("PATH").unwrap())
            .replace("@HOSTILE@", &HOSTILE.join(" "))
    };
    script(&gh, &place(GH));
    script(&bin.join("git"), &place(GIT));
    script(&signer, &place(SIGNER));
    let _ = std::fs::remove_file(data.join("gh.log"));
    let _ = std::fs::remove_file(data.join("leaks"));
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
        home,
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
            .env("CAKE_TEST_HOME", &self.home)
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
        let o = self
            .cake()
            .arg("--state")
            .arg(self.state())
            .args(args)
            .output()
            .unwrap();
        self.no_leaks(&o);
        o
    }

    /// No variable of the caller's reached git or gh (the stand-ins log each one that did).
    fn no_leaks(&self, o: &Output) {
        let leaks = std::fs::read_to_string(self.data.join("leaks")).unwrap_or_default();
        assert!(leaks.is_empty(), "{leaks}\n{}", all(o));
    }

    /// The landing records: (pull request, signed head, landing commit).
    fn landed(&self) -> Vec<(u64, String, String)> {
        std::fs::read_to_string(self.state().join("landed"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                assert_eq!(w[0], "o/r", "{l}");
                (w[1].parse().unwrap(), w[2].to_string(), w[3].to_string())
            })
            .collect()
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
                assert_eq!(w[0], "o/r", "{l}");
                (w[1].parse().unwrap(), w[2].to_string(), w[3].to_string())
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
    // `<stamp>-cake-land-<pid>-<8 hex>.json`: two runs started in the same second never share one
    let id = name.trim_end_matches(".json");
    let (stamp, rest) = id.split_once("Z-cake-land-").unwrap_or_else(|| panic!("{name}"));
    let (pid, unique) = rest.split_once('-').unwrap_or_else(|| panic!("{name}"));
    assert_eq!(stamp.len(), "20261210T120000".len(), "{name}");
    assert!(pid.parse::<u32>().is_ok(), "{name}");
    assert!(unique.len() == 8 && unique.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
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
        .cake()
        .env("RUNS_DIR", blocker.join("runs"))
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue, "--apply"])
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
    // a relative --state: git runs inside the clone, so the state directory is made absolute
    let o = w
        .cake()
        .args(["--state", "state", "--github-repo", "o/r", "--prs", "7", "--apply"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(
        out(&o).lines().collect::<Vec<_>>(),
        ["landed: 7 Shout the second line (1 file, +1 -1; signed at the start)"]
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
        out(&o).lines().collect::<Vec<_>>()[..2],
        [
            "would sign: 7 Shout the second line (1 file, +1 -1; signed at the start)",
            "conflict: 8 it does not go onto main cleanly: a.txt",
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
        let o = w.land(&["--github-repo", "o/r", "--prs", prs, "--apply"]);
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
    let o = w.land(&["--github-repo", "o/r", "--prs", "8,7", "--apply"]);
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
    let now = w.branch("fix/one", "fix/one", &[("c.txt", "later\n")], "pushed after the dry run");
    let o = w.land(&["--github-repo", "o/r", "--prs", &format!("7@{queued}"), "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("stopped: 7 the head moved since it was queued: it is "),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.at("fix/one"), now);

    let o = w.land(&["--github-repo", "o/r", "--prs", &format!("7@{now}"), "--apply"]);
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
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("may not push to o/r"), "{}", all(&o));
    assert_eq!(w.signatures(), 0);
    // a dry run signs nothing, and needs no push right
    assert!(w.land(&["--github-repo", "o/r", "--prs", "7,8"]).status.success());

    std::fs::remove_file(w.data.join("no-push")).unwrap();
    std::fs::write(w.data.join("unverified"), "").unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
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
/// row the run stops with what GitHub said, instead of waiting out its 30 minutes.
#[test]
fn a_checks_read_that_fails_stops_with_what_github_said() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("checks-403"), "").unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(text.starts_with("stopped: 7 its checks could not be read"), "{text}");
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
    let o = w
        .cake()
        .env("GH_HOST", "ghe.example.com")
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", "7,8", "--apply"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("GH_HOST is ghe.example.com"), "{}", all(&o));
    assert_eq!(w.log(), Vec::<String>::new());
    assert!(!w.state().exists());
}

/// 7 was landed by the old script: it is merged on GitHub, its change is on main, and this
/// state directory has no record of it. 8 was stacked on it. With the script's heads file
/// (`<owner>/<name> <pr> <original head>`) 8 is seen as stacked on 7; but only a landing record
/// of this state directory makes 7 landed (never GitHub's `merged`), so 8 stops instead of being
/// built on a base nobody proved. A heads file whose lines name no repository is refused.
#[test]
fn a_heads_file_from_the_script_says_what_a_child_stands_on_never_that_its_parent_landed() {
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
    let o = w.land(&[
        "--github-repo",
        "o/r",
        "--prs",
        "8",
        "--heads-from",
        &heads.to_string_lossy(),
    ]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(all(&o).contains("is not `<owner>/<name> <pr> <original head>`"), "{}", all(&o));
    std::fs::write(&heads, format!("x/y 7 {one}\no/r 7 {one}\n")).unwrap();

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
    assert!(!o.status.success(), "{}", all(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["prs"][0]["state"], "stopped", "{v}");
    assert_eq!(
        v["prs"][0]["detail"],
        "it stands on pull request 7, which has not landed on main: land 7 first (put it earlier in the queue)",
        "{v}"
    );
    assert!(!w.state().join("landed").exists());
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
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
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
    assert!(out(&o).contains("--signer github"), "the line that acts keeps the signer: {}", out(&o));
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--signer", "github", "--apply"]);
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
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--signer", "github", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).starts_with("stopped: 7 it was opened by someone, and --signer github has GitHub sign as me"),
        "{}",
        all(&o)
    );

    std::fs::create_dir_all(w.seed.join(".github")).unwrap();
    w.branch("ci/change", "main", &[(".github/ci.yml", "on: push\n")], "change the checks");
    w.pr(8, "Change the checks", "ci/change", "main", false);
    let o = w.land(&["--github-repo", "o/r", "--prs", "8", "--signer", "github", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains("under .github/, which keeps your own key"), "{}", all(&o));

    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert!(!w.data.join("refs-made").exists());
    assert_eq!(w.signatures(), 0);
    // the same pull request lands with the user's own key
    let o = w.land(&["--github-repo", "o/r", "--prs", "8", "--apply"]);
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
    for extra in [&["--apply"][..], &["--apply", "--detach"][..]] {
        let o = w
            .cake()
            .arg("--state")
            .arg(w.state())
            .args(["--queue", &queue])
            .args(extra)
            .output()
            .unwrap();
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
    let o = w.land(&["--queue", &queue, "--apply"]);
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
    let o = w.land(&["--queue", &queue, "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(err.contains("another cake land run holds") && err.contains("o+r.lock"), "{err}");
    assert!(err.contains("nothing was done"), "{err}");
    assert!(w.log().is_empty(), "{:?}", w.log());
    // no record: the lock is taken before the run has one
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 1);
    // let go: the run goes ahead
    drop(held);
    let o = w.land(&["--queue", &queue, "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
}

/// `--apply --detach` prints one line and returns; the id and the log it names are the ones the
/// detached run's record has, and that run lands the queue by itself.
#[test]
fn a_detached_run_names_the_id_and_log_its_record_has() {
    let w = world();
    two_independent(&w);
    let queue = two_queue(&w);
    let o = w
        .cake()
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue, "--apply", "--detach"])
        .output()
        .unwrap();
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
    let o = w
        .cake()
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue, "--apply", "--detach"])
        .output()
        .unwrap();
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

/// GitHub calls 8's head verified, and the heads record names it as this landing's own signed
/// commit, current on the trunk; but another key signed it. cake's own check finds no pinned key
/// on the commit object, so it is signed again rather than skipped: the new commit is one cake
/// verifies before the push, and nothing GitHub says or the record says stands in for that.
/// (Signing again, not stopping: the pull request is otherwise fine, and a stop would leave it
/// with no way forward but a hand edit of the record.)
#[test]
fn a_recorded_head_github_calls_verified_but_another_key_signed_is_signed_again() {
    let w = world();
    let (_, two) = two_independent(&w);
    w.set(8, "mergeable", "blocked");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 2);
    let ours = w.at("fix/two");
    // the same tree on the same parent, signed by another key (not through the logging signer),
    // put on the branch and recorded as this landing's own
    let other = w.dir.join("other-key");
    let other_line = ssh_key(&w.ssh_keygen, &other, "signer@example.com");
    // GitHub knows that key too (registered on the account), so GitHub calls the commit verified
    let mut known = std::fs::read_to_string(w.data.join("github-signers")).unwrap();
    known.push_str(&other_line.split_whitespace().take(3).collect::<Vec<_>>().join(" "));
    known.push('\n');
    std::fs::write(w.data.join("github-signers"), known).unwrap();
    let tree = w.git(&w.origin, &["rev-parse", &format!("{ours}^{{tree}}")]);
    let parent = w.at(&format!("{ours}^"));
    let forged = w.git(
        &w.origin,
        &[
            "-c",
            &format!("user.signingkey={}", other.display()),
            "-c",
            &format!("gpg.ssh.program={}", w.ssh_keygen.display()),
            "commit-tree",
            "-S",
            "-p",
            &parent,
            "-m",
            "Add b",
            &tree,
        ],
    );
    assert!(w.git(&w.origin, &["cat-file", "commit", &forged]).contains("\ngpgsig "));
    w.git(&w.origin, &["update-ref", "refs/heads/fix/two", &forged]);
    let mut heads = std::fs::read_to_string(w.state().join("heads")).unwrap();
    if !heads.ends_with('\n') {
        heads.push('\n');
    }
    heads.push_str(&format!("o/r 8 {two} {forged}\n"));
    std::fs::write(w.state().join("heads"), heads).unwrap();

    w.set(8, "mergeable", "clean");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7,8", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).lines().any(|l| l.starts_with("landed: 8 Add b")), "{}", all(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("is recorded as signed here, but"),
        "{}",
        all(&o)
    );
    // one new signature, and the merge named it, not the commit another key signed
    assert_eq!(w.signatures(), 3);
    let merged = w.merge_body(8)["sha"].as_str().unwrap().to_string();
    assert_ne!(merged, forged);
    assert_ne!(merged, ours);
    assert_eq!(w.heads().last().unwrap().2, merged);
}

/// git signs with the key its configuration names, and that is not the pinned key: the commit is
/// made, but cake's check after signing refuses it, so nothing is recorded, pushed or merged.
#[test]
fn a_commit_signed_by_another_key_than_the_pinned_one_is_never_pushed() {
    let w = world();
    let head = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let other = w.dir.join("other-key");
    let other_pinned = ssh_key(&w.ssh_keygen, &other, "signer@example.com");
    let o = w
        .cake()
        .env("CAKE_TEST_GIT_SIGNER", &other_pinned)
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", "7", "--apply"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.lines()
            .any(|l| l.starts_with("stopped: 7 the commit was not signed (")
                && l.contains("not signed by the pinned key")),
        "{}",
        all(&o)
    );
    // git signed once; nothing of it went anywhere
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/one"), head);
    assert!(w.heads().is_empty());
    assert_eq!(w.writes(), Vec::<String>::new());
}

/// git makes a commit with another tree, or on another parent, than the one cake asked for, and
/// signs it with the pinned key all the same: cake's reading of the made commit's own bytes
/// refuses it, so nothing is recorded, pushed or merged.
#[test]
fn a_signed_commit_with_another_tree_or_parent_than_asked_is_never_pushed() {
    for (mode, says) in [("tree", "not the tree asked for"), ("parent", "stands on no parent, not on")] {
        let w = world();
        let head = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
        w.pr(7, "Shout the second line", "fix/one", "main", false);
        // cake runs git only by its one pinned path, under an environment it builds itself, so the
        // swap goes behind that path: the world's git wrapper now runs the swapping git, which
        // runs the real one
        let real = which("git");
        let fake = w.dir.join("swapping-git");
        script(
            &fake,
            &SWAPPING_GIT
                .replace("@G@", &real.to_string_lossy())
                .replace("@D@", &w.data.to_string_lossy()),
        );
        let wrapper = w.gh.with_file_name("git");
        let text = std::fs::read_to_string(&wrapper).unwrap();
        let from = format!("exec '{}' \"$@\"", real.display());
        assert!(text.contains(&from), "the world's git wrapper runs {}", real.display());
        script(&wrapper, &text.replace(&from, &format!("exec '{}' \"$@\"", fake.display())));
        std::fs::write(w.data.join("swap"), mode).unwrap();
        let o = w
            .cake()
            .arg("--state")
            .arg(w.state())
            .args(["--github-repo", "o/r", "--prs", "7", "--apply"])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{mode}: {}", all(&o));
        assert!(
            out(&o).lines().any(|l| l.starts_with("stopped: 7 the commit was not signed (")
                && l.contains(says)),
            "{mode}: {}",
            all(&o)
        );
        // the key did sign it; nothing of it went anywhere
        assert_eq!(w.signatures(), 1, "{mode}");
        assert_eq!(w.at("fix/one"), head, "{mode}");
        assert!(w.heads().is_empty(), "{mode}");
        assert_eq!(w.writes(), Vec::<String>::new(), "{mode}");
    }
}

/// `--signer github`: a head an earlier run had GitHub make is recorded, but it carries GitHub's
/// signature, not Bobby's, so a later run never takes it as this landing's own commit: GitHub
/// makes the commit again, and the merge names the new one.
#[test]
fn a_github_made_head_recorded_by_an_earlier_run_is_made_again() {
    if !has_jq() {
        return;
    }
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    w.set(7, "mergeable", "blocked");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--signer", "github", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let made = |w: &World| {
        std::fs::read_to_string(w.data.join("github-made"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(made(&w).len(), 1, "{}", all(&o));
    let first = made(&w)[0].clone();
    assert_eq!(w.heads().last().unwrap().2, first);
    assert_eq!(w.at("fix/one"), first);

    w.set(7, "mergeable", "clean");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--signer", "github", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("landed: 7 Shout the second line"), "{}", all(&o));
    let again = made(&w);
    assert_eq!(again.len(), 2, "made again, not taken from the record: {}", all(&o));
    assert_eq!(w.merge_body(7)["sha"].as_str().unwrap(), again[1]);
    assert_eq!(w.signatures(), 0, "no key of the user's signed");
}

// ---------------------------------------------------------------- the base and the head, pinned together

/// Another writer lands on main while 7's checks run: the trunk is read again just before the
/// merge, it is no longer the tip 7 was built and checked on, and nothing is merged.
#[test]
fn a_trunk_that_moves_while_the_checks_run_stops_before_the_merge() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("move-main-on-checks"), "").unwrap();
    let base = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(!w.data.join("move-main-on-checks").exists(), "main never moved");
    let text = out(&o);
    assert!(
        text.lines().any(|l| l.starts_with("stopped: 7 main moved from ") && l.contains("it is not merged")),
        "{}",
        all(&o)
    );
    assert_ne!(w.at("main"), base);
    assert!(!w.log().iter().any(|l| l.contains("-X PUT")), "{:?}", w.log());
    assert!(w.landed().is_empty());
}

/// GitHub takes the merge but lands it on a main that moved under it: the commit it became does
/// not stand on the tip 7 was checked on, so 7 is not recorded or reported as landed.
#[test]
fn a_merge_that_lands_on_another_base_is_not_recorded_as_landed() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("merge-moves-main"), "").unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.lines().any(|l| l.starts_with("stopped: 7 GitHub merged it, but ")
            && l.contains("does not stand on")
            && l.contains("not recorded as landed")),
        "{}",
        all(&o)
    );
    assert!(!text.contains("landed: 7"), "{text}");
    assert!(w.landed().is_empty());
    let events: Vec<String> = std::fs::read_to_string(w.state().join("land.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["event"].as_str().unwrap().to_string())
        .collect();
    assert!(events.contains(&"merged-differs".to_string()), "{events:?}");
    assert!(!events.contains(&"merged".to_string()), "{events:?}");
}

/// GitHub's squash holds a file the approved head does not: the tree is not the one built, so it
/// is not recorded or reported as landed.
#[test]
fn a_merge_whose_tree_is_not_the_built_tree_is_not_recorded_as_landed() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("squash-adds"), "").unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).lines().any(|l| l.starts_with("stopped: 7 GitHub merged it, but ")
            && l.contains("not the tree")),
        "{}",
        all(&o)
    );
    assert!(w.landed().is_empty());
}

/// A landing that goes as it should is recorded: the signed head, and the commit it became,
/// whose one parent is the tip it was checked on.
#[test]
fn a_landing_is_recorded_with_its_signed_head_and_the_commit_it_became() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let base = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(o.status.success(), "{}", all(&o));
    let signed = w.heads()[0].2.clone();
    assert_eq!(w.landed(), [(7, signed, w.at("main"))]);
    assert_eq!(w.at("main^"), base);
}

// ---------------------------------------------------------------- landed means the approved head landed

/// 7 signed (its checks failed, so it was not merged): (its original head, its signed head).
fn signed_not_landed(w: &World) -> (String, String) {
    let original = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    let green = std::fs::read_to_string(w.data.join("checks.json")).unwrap();
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("failure"))]),
    )
    .unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7", "--apply"]);
    assert!(!o.status.success(), "{}", all(&o));
    std::fs::write(w.data.join("checks.json"), green).unwrap();
    let signed = w.at("fix/one");
    assert_eq!(w.heads(), [(7, original.clone(), signed.clone())]);
    (original, signed)
}

/// GitHub says 7 was merged at `head`, as a commit of `tree` on main (made here, as another
/// writer would): that commit.
fn github_says_merged(w: &World, head: &str, tree: &str) -> String {
    let main = w.at("main");
    let commit = w.git(&w.origin, &["commit-tree", "-p", &main, "-m", "squash of #7", tree]);
    w.git(&w.origin, &["update-ref", "refs/heads/main", &commit]);
    w.set(7, "state", "merged");
    w.set(7, "head", head);
    w.set(7, "merge_commit", &commit);
    commit
}

fn tree(w: &World, commit: &str) -> String {
    w.git(&w.origin, &["rev-parse", &format!("{commit}^{{tree}}")])
}

/// Merged by another writer, at a head this landing never signed: not landed.
#[test]
fn a_pull_request_merged_by_another_writer_is_not_landed() {
    let w = world();
    let original = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    github_says_merged(&w, &original, &tree(&w, &original));
    let o = w.land(&["--github-repo", "o/r", "--prs", "7"]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    assert!(
        text.lines().any(|l| l.starts_with("stopped: 7 GitHub says it was merged at ")
            && l.contains("not a commit this landing signed")),
        "{}",
        all(&o)
    );
    assert!(!text.contains("already landed"), "{text}");
    assert!(w.landed().is_empty());
}

/// cake signed 7, and GitHub says it was merged at another head (the original, or the signed
/// one when the queue named another): not landed.
#[test]
fn a_pull_request_merged_at_another_head_than_the_signed_one_is_not_landed() {
    let w = world();
    let (original, signed) = signed_not_landed(&w);
    github_says_merged(&w, &original, &tree(&w, &signed));
    let o = w.land(&["--github-repo", "o/r", "--prs", "7"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains("not a commit this landing signed"), "{}", all(&o));
    assert!(w.landed().is_empty());

    // merged at the signed head, but the queue approved another head
    w.set(7, "head", &signed);
    let other = w.at("main");
    let o = w.land(&["--github-repo", "o/r", "--prs", &format!("7@{other}")]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains("was not signed in place of the queued"), "{}", all(&o));
    assert!(w.landed().is_empty());
}

/// Merged at the signed head, as a commit whose tree is not that head's change: not landed. The
/// same merge with the right tree is landed, and recorded.
#[test]
fn a_pull_request_merged_as_a_commit_with_another_tree_is_not_landed() {
    let w = world();
    let (_, signed) = signed_not_landed(&w);
    // the signed tree plus one file
    w.git(&w.seed, &["fetch", "-q", &w.origin.to_string_lossy(), "refs/heads/fix/one"]);
    let more = w.branch("more", "FETCH_HEAD", &[("extra.txt", "extra\n")], "extra");
    let main = w.at("main");
    github_says_merged(&w, &signed, &tree(&w, &more));
    let o = w.land(&["--github-repo", "o/r", "--prs", "7"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(
        out(&o).contains("that commit's tree is not the signed head's change on its parent"),
        "{}",
        all(&o)
    );
    assert!(w.landed().is_empty());

    // the control: the same merge, holding exactly the signed tree, is landed
    w.git(&w.origin, &["update-ref", "refs/heads/main", &main]);
    let commit = github_says_merged(&w, &signed, &tree(&w, &signed));
    let o = w.land(&["--github-repo", "o/r", "--prs", "7"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).lines().any(|l| l.starts_with("already landed: 7")), "{}", all(&o));
    assert_eq!(w.landed(), [(7, signed, commit)]);
}

// ---------------------------------------------------------------- records keyed by repository

/// A heads line of another repository, or an older one that names none, is not read as this
/// repository's: it is said, and the head is signed as if it were not there.
#[test]
fn a_heads_line_of_another_repository_or_none_is_not_trusted() {
    let w = world();
    let original = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::create_dir_all(w.state()).unwrap();
    std::fs::write(
        w.state().join("heads"),
        format!("x/r 7 {original} {original}\n7 {original} {original}\n"),
    )
    .unwrap();
    let o = w.land(&["--github-repo", "o/r", "--prs", "7"]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("2 line(s) name another repository or none"),
        "{}",
        all(&o)
    );
    assert!(out(&o).lines().any(|l| l.starts_with("would sign: 7")), "{}", all(&o));
}

// ---------------------------------------------------------------- git and gh, sealed

/// One row per variable of the caller's that must not reach git or gh: each is set, a dry run
/// reads every pull request through gh and builds each with git, and both stand-ins refuse (and
/// log) any variable that reached them. Then all of them at once, on a run that signs, pushes
/// and merges.
#[test]
fn no_variable_of_the_caller_s_reaches_git_or_gh() {
    let w = world();
    two_independent(&w);
    let evil = w.dir.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    // (written, not run: a run of one would log a leak)
    for name in ["git", "gh"] {
        let f = evil.join(name);
        std::fs::write(
            &f,
            format!("#!/bin/sh\necho 'LEAK PATH {name}' >> '{}'\nexit 99\n", w.data.join("leaks").display()),
        )
        .unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(evil.join(".gitconfig"), "[core]\n\tfsmonitor = /nonexistent\n").unwrap();
    let mut rows: Vec<(String, String)> = HOSTILE
        .iter()
        .filter(|v| !matches!(**v, "RUNS_DIR" | "CAKE_TEST_GIT_SIGNER" | "LD_PRELOAD" | "DYLD_INSERT_LIBRARIES"))
        .map(|v| (v.to_string(), "/nonexistent-hostile".to_string()))
        .collect();
    for (k, v) in [
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_0", "/nonexistent-hostile"),
        ("GIT_CONFIG_PARAMETERS", "'core.fsmonitor'='/nonexistent-hostile'"),
    ] {
        rows.retain(|(r, _)| r != k);
        rows.push((k.to_string(), v.to_string()));
    }
    rows.push(("GIT_CONFIG_GLOBAL".to_string(), evil.join(".gitconfig").to_string_lossy().to_string()));
    rows.push(("HOME".to_string(), evil.to_string_lossy().to_string()));
    rows.push((
        "PATH".to_string(),
        format!("{}:{}", evil.display(), std::env::var("PATH").unwrap()),
    ));
    rows.push(("LD_PRELOAD".to_string(), String::new()));
    if cfg!(target_os = "linux") {
        rows.push(("DYLD_INSERT_LIBRARIES".to_string(), String::new()));
    }
    let queue = two_queue(&w);
    for (k, v) in &rows {
        let o = w
            .cake()
            .env(k, v)
            .arg("--state")
            .arg(w.state())
            .args(["--queue", &queue])
            .output()
            .unwrap();
        w.no_leaks(&o);
        assert!(o.status.success(), "{k}={v}: {}", all(&o));
        assert!(out(&o).lines().any(|l| l.starts_with("would sign: 8")), "{k}={v}: {}", all(&o));
    }
    let mut c = w.cake();
    for (k, v) in &rows {
        c.env(k, v);
    }
    let o = c
        .arg("--state")
        .arg(w.state())
        .args(["--queue", &queue, "--apply"])
        .output()
        .unwrap();
    w.no_leaks(&o);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(w.landed().len(), 2);
}

/// cake land talks to GitHub through gh only: another `--github` is refused, and `CAKE_GITHUB`
/// and `CAKE_GH` redirect nothing (the stand-in gh still answers).
#[test]
fn another_github_base_is_refused_and_no_variable_redirects_gh() {
    let w = world();
    two_independent(&w);
    let o = w
        .cake()
        .args(["--github", "http://127.0.0.1:9", "--state"])
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", "7"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{}", all(&o));
    assert!(all(&o).contains("only through gh"), "{}", all(&o));
    let o = w
        .cake()
        .env("CAKE_GITHUB", "http://127.0.0.1:9")
        .env("CAKE_GH", "/nonexistent-gh")
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", "7"])
        .output()
        .unwrap();
    w.no_leaks(&o);
    assert!(o.status.success(), "{}", all(&o));
}

/// No caller-set variable steers a landing or a signing: the land and signing paths' sources
/// (land_prs, runs, doorbell, approvers, signed_commits) read the environment only through
/// `crate::test_env` (compiled to nothing without `test-signers`), except `GH_HOST`
/// (read only to refuse another host), `SSH_AUTH_SOCK` (passed to the signing step alone; the
/// signature is held to the pinned key), the detached run's own id and log (taken only when
/// they name a record this run's parent claimed) and `USER` (`cake runs`' owner name, when `id`
/// says none).
#[test]
fn the_land_path_reads_no_variable_but_the_named_ones() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let allowed = [
        "std::env::var(\"GH_HOST\")",
        "std::env::var_os(\"SSH_AUTH_SOCK\")",
        "std::env::var(ENV_ID)",
        "std::env::var(ENV_LOG)",
        "std::env::var(\"USER\")",
    ];
    for file in ["land_prs.rs", "runs.rs", "doorbell.rs", "approvers.rs", "signed_commits.rs"] {
        let text = std::fs::read_to_string(src.join(file)).unwrap();
        for (i, line) in text.lines().enumerate() {
            for at in ["env::var(", "env::var_os(", "env::vars("] {
                if let Some(p) = line.find(at) {
                    let rest = &line[p.saturating_sub(5)..];
                    assert!(
                        allowed.iter().any(|a| rest.contains(a)),
                        "{file}:{}: {}",
                        i + 1,
                        line.trim()
                    );
                }
            }
        }
    }
}
