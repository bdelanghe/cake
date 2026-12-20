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
# after-<step> in the data dir: once that step is done, its text is appended to the file
# after-<step>-to names (a pin on the scratch branch, or a line of the void list), once
after() { if [ -f "$D/after-$1" ]; then cat "$D/after-$1" >> "$(cat "$D/after-$1-to")"; rm -f "$D/after-$1"; fi; }
# when-<step> in the data dir: a script run once, when that step is done (a test makes a sign
# stale there: a void line, a pins record replaced, a competing pin, a wait past the expiry)
when() { if [ -f "$D/when-$1" ]; then sh "$D/when-$1"; rm -f "$D/when-$1"; fi; }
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
  after commit
  when commit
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
    after ref
    when ref
    reply '201 Created'; printf '{"ref":"%s"}' "$ref" ;;
  'DELETE repos/o/r/git/refs/'*)
    ref=${path#repos/o/r/git/}
    after delete
    if ! git -C "$O" rev-parse -q --verify "$ref" > /dev/null; then reply '422 Unprocessable Entity'; printf '{"message":"Reference does not exist"}'; exit 0; fi
    git -C "$O" update-ref -d "$ref"
    reply '204 No Content' ;;
  'GET repos/o/r/git/ref/'*)
    ref=refs/${path#repos/o/r/git/ref/}
    sha=$(git -C "$O" rev-parse -q --verify "$ref")
    when scratch-read
    if [ -z "$sha" ]; then reply '404 Not Found'; printf '{"message":"Not Found"}'; exit 0; fi
    reply '200 OK'; printf '{"ref":"%s","object":{"sha":"%s","type":"commit"}}' "$ref" "$sha" ;;
  'GET repos/o/r')
    if [ -f "$D/no-push" ]; then may=false; else may=true; fi
    reply '200 OK'; printf '{"default_branch":"main","full_name":"o/r","permissions":{"push":%s}}' "$may" ;;
  'GET repos/o/r/rules/branches/main')
    reply '200 OK'; cat "$D/rules.json" ;;
  'GET repos/o/r/commits/'*'/check-runs')
    if [ -f "$D/checks-403" ]; then reply '403 Forbidden'; printf '{"message":"API rate limit exceeded"}'; exit 0; fi
    # void-on-checks: the sign is voided once the checks of a commit other than the one named in
    # void-on-checks-not (the pushed one, not the queued head) are read
    c=${path#repos/o/r/commits/}; c=${c%/check-runs}
    if [ -f "$D/void-on-checks" ] && [ "$c" != "$(cat "$D/void-on-checks-not")" ]; then
      cat "$D/void-on-checks" >> "$D/../void"; rm -f "$D/void-on-checks"
    fi
    # when-checks: run once the checks of a commit other than when-checks-not are read
    if [ -f "$D/when-checks" ] && [ "$c" != "$(cat "$D/when-checks-not")" ]; then when checks; fi
    reply '200 OK'; cat "$D/checks.json" ;;
  'GET repos/o/r/commits/'*)
    sha=${path##*/}
    # void-at-verify-of `<branch> <queued head>`: the sign is voided once the commit read is that
    # branch's new tip (the commit just pushed to it)
    if [ -f "$D/void-at-verify-of" ]; then
      read -r vb vo < "$D/void-at-verify-of"
      if [ "$sha" != "$vo" ] && [ "$sha" = "$(git -C "$O" rev-parse -q --verify "refs/heads/$vb")" ]; then
        cat "$D/void-line" >> "$D/../void"; rm -f "$D/void-at-verify-of"
      fi
    fi
    # when-verify, once the commit read is the new tip of the branch in when-verify-of
    # (`<branch> <queued head>`)
    if [ -f "$D/when-verify-of" ]; then
      read -r wb wo < "$D/when-verify-of"
      if [ "$sha" != "$wo" ] && [ "$sha" = "$(git -C "$O" rev-parse -q --verify "refs/heads/$wb")" ]; then
        when verify; rm -f "$D/when-verify-of"
      fi
    fi
    if [ ! -f "$D/unverified" ] && { git -C "$O" cat-file commit "$sha" 2>/dev/null | sed '/^$/q' | grep -q '^gpgsig ' || grep -qx "$sha" "$D/github-made" 2>/dev/null; }; then v=true; why=valid; else v=false; why=unsigned; fi
    reply '200 OK'; printf '{"sha":"%s","commit":{"verification":{"verified":%s,"reason":"%s"}}}' "$sha" "$v" "$why" ;;
  'PUT repos/o/r/pulls/'*'/merge')
    n=${path%/merge}; n=${n##*/}; d="$D/pr/$n"
    printf '%s' "$body" > "$D/merge-$n.json"
    # a sign voided mid-run: the void list gains this line once the first merge is asked for
    if [ -f "$D/void-on-merge" ]; then cat "$D/void-on-merge" >> "$D/../void"; rm -f "$D/void-on-merge"; fi
    # a land that dies after its first merge: every later signature fails
    if [ -f "$D/sign-fails-after-merge" ]; then : > "$D/sign-fails"; fi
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
    # moved-after K: from the K+1th read of this pull request on, GitHub shows moved-head
    if [ -f "$d/moved-after" ]; then
      reads=$(( $(cat "$d/reads" 2> /dev/null || echo 0) + 1 )); echo "$reads" > "$d/reads"
      if [ "$reads" -gt "$(cat "$d/moved-after")" ]; then head=$(cat "$d/moved-head"); fi
    fi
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
/// it looks for and a signature, and the log gets a `SIGN` line, in order with gh's calls.
/// `sign-fails` in the data dir: no signature (git's commit fails, nothing is pushed). `hold` in
/// the data dir: after the signature is logged, wait until `release` is there (a test kills cake
/// meanwhile). While it signs, `void-while-signing` is appended to the void list and
/// `pins-while-signing` replaces sign abcdef012345's pins record (a withdrawal or a lapse that
/// comes while the signer waits), and the script `when-signing` is run once.
const SIGNER: &str = r#"#!/bin/sh
cat > /dev/null
[ -f '@D@/sign-fails' ] && exit 1
if [ -f '@D@/void-while-signing' ]; then cat '@D@/void-while-signing' >> '@D@/../void'; rm -f '@D@/void-while-signing'; fi
if [ -f '@D@/pins-while-signing' ]; then mv '@D@/pins-while-signing' '@D@/../pins/abcdef012345.json'; fi
if [ -f '@D@/when-signing' ]; then sh '@D@/when-signing'; rm -f '@D@/when-signing'; fi
echo SIGN >> '@D@/gh.log'
if [ -f '@D@/hold' ]; then
  : > '@D@/holding'
  while [ ! -f '@D@/release' ]; do sleep 1; done
fi
printf '[GNUPG:] BEGIN_SIGNING H8\n[GNUPG:] SIG_CREATED D 1 8 00 1 STANDIN\n' >&2
printf -- '-----BEGIN PGP SIGNATURE-----\n\nc3RhbmQtaW4=\n-----END PGP SIGNATURE-----\n'
"#;

const APPROVAL: &str = "abcdef012345";
const OTHER_APPROVAL: &str = "abcdef012346";

/// The stand-in chitin, as far as cake relies on it, as agreed for chitin's "approval bound to
/// one land" (PROPOSAL-cake-land-v1-block-format). The state dir is `CHITIN_STATE_DIR`, so a test
/// can model a second or a restored one.
/// - `intent verify` without `--consume` answers the test's verdict. Like chitin's read-only
///   verify, it may write: a pins record whose `expires_at` has passed is marked `expired`.
/// - With `--consume` it spends the sign as chitin#271 does: one ledger entry per signed
///   content, `approved/instances/<sha256("chitin-approval-instance\0" from "\0" nonce)>` from
///   the approval record's frame, made exclusively (mkdir is atomic). A second consume of the
///   same content, by anyone and under any id (a record re-filed under a new id), is refused;
///   only then does it answer `consumed: {executor}` (an `old-chitin` file leaves it out).
/// - `withdraw <id>` appends `<id>  # withdrawn ...` to CAKE_VOID_APPROVALS, then writes the
///   withdrawal: the ledger entry (if no spend made it first) and the pins record `withdrawn`.
/// - `pins mark` moves the record in CAKE_SIGN_PINS forward only, as chitin's markPinsHeld does: a
///   final record never moves, and pending→running and running→running are accepted as at chitin.
/// - Like chitin#273, a read-only verify answers `authorizes: false` and a spend `true`, and a
///   verdict carries the block as chitin read it (`block`); a malformed block, or one for another
///   approval id, is refused by chitin itself ([`chitin_reads`]).
/// Files in the state dir inject failures: `fail-consume`, `fail-mark-<state>`,
/// `no-authorizes` (a spend that leaves `authorizes` out), `no-ledger-verify` and
/// `no-ledger-consume` (that answer names no ledger), `ledger` (its text is the ledger both
/// answers name, `instances/v1` without it), `consume-verdict` (the spend answers
/// this verdict instead),
/// `ignore-mark-<state>` (answers ok and writes nothing), `mutate-pins` (copied over the pins
/// record when the consume succeeds: changed between cake's verify and its spend) and
/// `void-at-consume` (the sign is voided as the consume succeeds).
const CHITIN: &str = r#"#!/bin/sh
S=$CHITIN_STATE_DIR
L=$(cat "$S/ledger" 2> /dev/null || echo instances/v1)
sha() { if command -v sha256sum > /dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
field() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$2"; }
instance() {
    rec="$S/approved/$1.json"
    [ -f "$rec" ] || return 1
    printf 'chitin-approval-instance\000%s\000%s' "$(field from "$rec")" "$(field nonce "$rec")" | sha
}
case "$1 $2" in
    'intent verify')
        id=$3
        shift 3
        consume=; prev=
        for a in "$@"; do [ "$prev" = --consume ] && consume=$a; prev=$a; done
        if [ -z "$consume" ]; then
            printf '%s\n' "$@" > "$S/verify-args"
            f="$CAKE_SIGN_PINS/$id.json"
            if [ -f "$f" ]; then
                cur=$(field state "$f"); exp=$(field expires_at "$f"); now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
                case "$cur" in
                    pending|approved|running)
                        if expr "$exp" \< "$now" > /dev/null; then
                            sed "s/\"state\":\"$cur\"/\"state\":\"expired\"/" "$f" > "$f.tmp" && mv "$f.tmp" "$f"
                        fi ;;
                esac
            fi
            if [ -e "$S/no-ledger-verify" ]; then
                sed 's/^{/{"authorizes":false,/' "$S/$id-verdict.json"
            else
                sed "s|^{|{\"authorizes\":false,\"ledger\":\"$L\",|" "$S/$id-verdict.json"
            fi
            exit "$(cat "$S/$id-exit")"
        fi
        printf '%s\n' "$@" > "$S/consume-args"
        if [ -e "$S/fail-consume" ]; then
            printf '{"id":"%s","ok":false,"outcome":"refused:pins","reason":"the pins could not be read fresh"}\n' "$id"
            exit 1
        fi
        key=$(instance "$id") || { printf '{"id":"%s","ok":false,"outcome":"refused:record","reason":"no approval record"}\n' "$id"; exit 1; }
        mkdir -p "$S/approved/instances"
        if ! mkdir "$S/approved/instances/$key" 2> /dev/null; then
            printf '{"id":"%s","ok":false,"outcome":"refused:consume","reason":"already consumed by %s"}\n' "$id" "$(cat "$S/approved/instances/$key/by")"
            exit 1
        fi
        echo "$consume" > "$S/approved/instances/$key/by"
        if [ -e "$S/mutate-pins" ]; then cp "$S/mutate-pins" "$CAKE_SIGN_PINS/$id.json"; fi
        if [ -e "$S/void-at-consume" ]; then echo "$id  # voided as it was spent" >> "$CAKE_VOID_APPROVALS"; fi
        v="$S/$id-verdict.json"
        [ -e "$S/consume-verdict" ] && v="$S/consume-verdict"
        C="\"consumed\":{\"executor\":\"$consume\"},"
        if [ -e "$S/old-chitin" ]; then
            sed "s|^{|{\"authorizes\":true,\"ledger\":\"$L\",|" "$v"
        elif [ -e "$S/no-authorizes" ]; then
            sed "s|^{|{$C\"ledger\":\"$L\",|" "$v"
        elif [ -e "$S/no-ledger-consume" ]; then
            sed "s|^{|{$C\"authorizes\":true,|" "$v"
        else
            sed "s|^{|{$C\"authorizes\":true,\"ledger\":\"$L\",|" "$v"
        fi
        ;;
    'withdraw '*)
        id=$2
        failed=
        echo "$id  # withdrawn by bobby at $(date -u +%Y-%m-%dT%H:%M:%SZ): withdrawn" >> "$CAKE_VOID_APPROVALS" || failed=1
        if key=$(instance "$id"); then
            mkdir -p "$S/approved/instances"
            mkdir "$S/approved/instances/$key" 2> /dev/null && echo withdrawn > "$S/approved/instances/$key/by"
        fi
        f="$CAKE_SIGN_PINS/$id.json"
        if [ -f "$f" ]; then
            cur=$(field state "$f")
            case "$cur" in
                pending|approved|running) sed "s/\"state\":\"$cur\"/\"state\":\"withdrawn\"/" "$f" > "$f.tmp" && mv "$f.tmp" "$f" ;;
            esac
        fi
        if [ -n "$failed" ]; then
            echo "void list not written: a second or restored chitin state dir could still run this sign" >&2
            exit 1
        fi
        echo "$id withdrawn"
        ;;
    'pins mark')
        echo "$1 $2 $3 $4" >> "$S/marks"
        if [ -e "$S/fail-mark-$4" ]; then
            echo "cannot update the pins record" >&2
            exit 1
        fi
        if [ -e "$S/ignore-mark-$4" ]; then echo "$3 $4"; exit 0; fi
        f="$CAKE_SIGN_PINS/$3.json"
        [ -f "$f" ] || { echo "no pins record for $3" >&2; exit 1; }
        cur=$(field state "$f")
        case "$cur" in
            pending|approved|running) ;;
            *) echo "$3 is already $cur: final, never moved again" >&2; exit 1 ;;
        esac
        sed "s/\"state\":\"$cur\"/\"state\":\"$4\"/" "$f" > "$f.tmp" && mv "$f.tmp" "$f"
        echo "$3 $4"
        ;;
    *) exit 2 ;;
esac
"#;

/// The lander hash a block carries: well formed, and never compared by cake.
const LANDER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A sign's text: a line of prose, then its `cake-land/v1` block (crates/cake/src/land_block.rs).
fn block(id: &str, mode: &str, expires: &str, pins: &[(u64, String)]) -> String {
    let mut t = format!(
        "Land these.\n\ncake-land/v1\napproval: {id}\noperation: land\nmode: {mode}\nlander-sha256: {LANDER}\nexpires: {expires}\n"
    );
    for (n, h) in pins {
        t.push_str(&format!("pin: o/r#{n}@{h}\n"));
    }
    t.push_str("end cake-land/v1");
    t
}

/// What chitin#273's parser (src/land-block.ts) makes of a sign's text, as far as these tests
/// need: the block in its verdict shape, or chitin's refusal.
fn chitin_reads(id: &str, text: &str) -> Result<Value, String> {
    let malformed = |why: &str| Err(format!("malformed cake-land/v1 block: {why}"));
    if !text.ends_with("end cake-land/v1") {
        return malformed("the text does not end exactly at `end cake-land/v1`");
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let headers: Vec<usize> = (0..lines.len()).filter(|i| lines[*i] == "cake-land/v1").collect();
    let [start] = headers[..] else {
        return malformed("not exactly one header");
    };
    let mut at = start + 1;
    let mut values = vec![];
    for key in ["approval", "operation", "mode", "lander-sha256", "expires"] {
        match lines.get(at).and_then(|l| l.strip_prefix(&format!("{key}: "))) {
            Some(v) => values.push(v),
            None => return malformed(&format!("no `{key}:` line where it belongs")),
        }
        at += 1;
    }
    let mut pins = vec![];
    while let Some(p) = lines.get(at).and_then(|l| l.strip_prefix("pin: ")) {
        let Some((repo, rest)) = p.split_once('#') else {
            return malformed("a pin without #");
        };
        let Some((n, sha)) = rest.split_once('@') else {
            return malformed("a pin without @");
        };
        let Ok(n) = n.parse::<u64>() else {
            return malformed("a pin without a number");
        };
        pins.push(json!({"repo": repo, "pr": n, "sha": sha}));
        at += 1;
    }
    if at != lines.len() - 1 || pins.is_empty() {
        return malformed("lines out of place");
    }
    if values[0] != id {
        return Err(format!(
            "the signed block is for approval {}, not {id}",
            values[0]
        ));
    }
    Ok(json!({
        "approval": values[0], "mode": values[2], "lander_sha256": values[3],
        "expires": values[4], "pins": pins,
    }))
}

/// The pins record's list for these pins.
fn pins_json(pins: &[(u64, String)]) -> Value {
    Value::Array(
        pins.iter()
            .map(|(n, h)| json!({"repo": "o/r", "pr": n, "branch": null, "head": h}))
            .collect(),
    )
}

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
    /// the sign `approve_prs` gives and `apply_prs` lands under; [`World::sign_again`] is Bobby
    /// signing again, a new id (chitin never gives the same id twice)
    sign: std::cell::RefCell<String>,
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
        sign: std::cell::RefCell::new(APPROVAL.to_string()),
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
            // and the sign pins are the world's: none, unless a test writes one
            .env("CAKE_SIGN_PINS", self.dir.join("pins"))
            .env("CHITIN_STATE_DIR", self.dir.join("chitin-state"))
            .env("CAKE_VOID_APPROVALS", self.dir.join("void"))
            // and cake's ledger of spent signed texts is the world's
            .env("CAKE_SPENT_SIGNS", self.dir.join("spent-signs"))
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
            json!({"id": id, "frame": {"from": signer, "nonce": format!("nonce-{id}"), "text": text}})
                .to_string(),
        )
        .unwrap();
        let mut verdict = json!({
            "id": id, "ok": ok, "signer": signer, "reason": reason,
            "text_sha256": cake_core::pins::sha256(text),
        });
        let mut exit = exit;
        // chitin reads the block too: it refuses a malformed one, or one for another id
        match chitin_reads(id, text) {
            Ok(block) => verdict["block"] = block,
            Err(why) if ok => {
                verdict["ok"] = json!(false);
                verdict["reason"] = json!(why);
                exit = 1;
            }
            Err(_) => {}
        }
        std::fs::write(state.join(format!("{id}-verdict.json")), verdict.to_string()).unwrap();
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

    fn sign(&self) -> String {
        self.sign.borrow().clone()
    }

    /// A new sign: a land spends its sign when it begins, so a rerun needs one.
    fn sign_again(&self) {
        let n = u32::from_str_radix(&self.sign()[8..], 16).unwrap();
        *self.sign.borrow_mut() = format!("abcdef01{:04x}", n.max(0x23ff) + 1);
    }

    /// The head `approve_prs` pins for pull request `n`: the head GitHub shows for it now (a
    /// sign pins what is there; after a push that is the signed commit).
    fn heads_of(&self, n: u64) -> String {
        let f = self.data.join("pr").join(n.to_string());
        std::fs::read_to_string(f.join("head"))
            .map(|h| h.trim().to_string())
            .unwrap_or_else(|_| self.at(std::fs::read_to_string(f.join("branch")).unwrap().trim()))
    }

    /// The `chitin pins mark` calls so far, one `pins mark <id> <state>` per line.
    fn marks(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("chitin-state/marks"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// Bobby's sign for these pull requests, each at the head given or at the head GitHub shows
    /// now: an approval record whose text ends in a `cake-land/v1` block (stacked, expiring in
    /// 2099), and its pins record, `approved`. The `--prs` words that land exactly it.
    fn approve_prs(&self, prs: &str) -> String {
        self.approve_prs_as(prs, "stacked")
    }

    fn approve_prs_as(&self, prs: &str, mode: &str) -> String {
        let pins = self.pins_of(prs);
        let id = self.sign();
        self.approval_record(&id, &block(&id, mode, "2099-01-01T00:00:00Z", &pins), "bobby", true, "", 0);
        self.pins_record(&id, "approved", pins_json(&pins), "2099-01-01T00:00:00Z");
        pins.iter()
            .map(|(n, h)| format!("{n}@{h}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// `7,8@<head>`: each pull request at the head given, else at the head GitHub shows now.
    fn pins_of(&self, prs: &str) -> Vec<(u64, String)> {
        prs.split(',')
            .map(|pr| match pr.split_once('@') {
                Some((n, h)) => (n.parse::<u64>().unwrap(), h.to_string()),
                None => {
                    let n: u64 = pr.parse().unwrap();
                    (n, self.heads_of(n))
                }
            })
            .collect()
    }

    /// The ledger entry chitin's consume makes for sign `id`: keyed by its signed content (the
    /// frame's from and nonce), not by the id.
    fn instance(&self, id: &str) -> PathBuf {
        let rec: Value = serde_json::from_str(
            &std::fs::read_to_string(self.dir.join(format!("chitin-state/approved/{id}.json")))
                .unwrap(),
        )
        .unwrap();
        let key = cake_core::pins::sha256(&format!(
            "chitin-approval-instance\0{}\0{}",
            rec["frame"]["from"].as_str().unwrap(),
            rec["frame"]["nonce"].as_str().unwrap()
        ));
        self.dir.join("chitin-state/approved/instances").join(key)
    }

    fn apply_prs(&self, prs: &str, extra: &[&str]) -> Output {
        let mode = if extra.contains(&"--one-at-a-time") { "one-at-a-time" } else { "stacked" };
        let pinned = self.approve_prs_as(prs, mode);
        let mut c = self.cake();
        self.with_approval(&mut c, &self.sign());
        c.arg("--state")
            .arg(self.state())
            .args(["--github-repo", "o/r", "--prs", &pinned, "--apply"])
            .args(extra)
            .output()
            .unwrap()
    }

    fn apply_two_queue(&self, queue: &str) -> Command {
        let mut c = self.cake();
        self.with_approval(&mut c, &self.sign());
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
    let text = block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &[(7, one.clone())]);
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
    let at = |pins: &[(u64, &String)]| {
        block(
            APPROVAL,
            "stacked",
            "2099-01-01T00:00:00Z",
            &pins.iter().map(|(n, h)| (*n, (*h).clone())).collect::<Vec<_>>(),
        )
    };
    for (text, prs, said) in [
        // 8 is named only in prose
        (
            format!("{}\n{two}", at(&[(7, &one)]).trim_end()),
            format!("{pr7},{pr8}"),
            "refused by chitin: malformed cake-land/v1 block",
        ),
        (at(&[(7, &one)]), format!("{pr7},{pr8}"), "a sign lands exactly what it pins"),
        // 8 pinned at another head
        (at(&[(7, &one), (8, &one)]), format!("{pr7},{pr8}"), "a sign lands exactly what it pins"),
        // pins in prose only, the way signs were written before the block
        (format!("pin: o/r#{pr7}\npin: o/r#{pr8}\n"), format!("{pr7},{pr8}"), "refused by chitin: malformed cake-land/v1 block"),
        // A6: prose naming an 8-hex prefix of each head, and no block
        (format!("land o/r#7 at {} and o/r#8 at {}", &one[..8], &two[..8]), format!("{pr7},{pr8}"), "malformed cake-land/v1 block"),
        (at(&[(7, &one), (8, &two)]), format!("{pr7},8"), "o/r#8: --approval needs a pinned"),
    ] {
        w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
        let o = apply(&prs);
        assert!(!o.status.success() && all(&o).contains(said), "{}", all(&o));
    }
    std::fs::write(
        w.dir.join(format!("chitin-state/approved/{APPROVAL}.json")),
        json!({"id": APPROVAL, "frame": {"text": at(&[(7, &one), (8, &two), (9, &one)])}})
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
        ("running", "2099-01-01T00:00:00Z", "a land already began under this sign"),
        ("refused", "2099-01-01T00:00:00Z", "spent or withdrawn"),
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
        "approved",
        json!([{"repo": "o/r", "pr": 8, "branch": null, "head": one}]),
        "2099-01-01T00:00:00Z",
    );
    let o = apply();
    assert!(
        !o.status.success() && all(&o).contains("the pins record pins o/r#8"),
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
        "approved",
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

/// A1 (superset): a sign whose block pins 7, 8 and 9 does not land 7 and 8, nor does a pins
/// record that pins one more than the queue. The dry run makes every check but the spend.
#[test]
fn dry_run_checks_and_reports_the_approval_without_signing_or_spending() {
    let w = world();
    let (one, two) = two_independent(&w);
    let exact = [(7, one.clone()), (8, two.clone())];
    let superset = [(7, one.clone()), (8, two.clone()), (9, one.clone())];
    let queue = w.dir.join("pinned.toml");
    std::fs::write(
        &queue,
        format!(
            "repo = 'O/R'\n[[pr]]\nnumber = 7\nhead = '{one}'\n[[pr]]\nnumber = 8\nhead = '{two}'\n"
        ),
    )
    .unwrap();
    let dry = || {
        let mut c = w.cake();
        w.with_approval(&mut c, APPROVAL);
        c.arg("--state")
            .arg(w.state())
            .arg("--queue")
            .arg(&queue)
            .arg("--json")
            .output()
            .unwrap()
    };
    // the signed block pins one more pull request than the queue: refused
    w.approval_record(APPROVAL, &block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &superset), "bobby", true, "", 0);
    w.pins_record(APPROVAL, "approved", pins_json(&exact), "2099-01-01T00:00:00Z");
    let o = dry();
    assert!(
        !o.status.success() && all(&o).contains("a sign lands exactly what it pins"),
        "{}",
        all(&o)
    );
    // the block is exact, and the pins record pins one more: refused
    w.approval_record(APPROVAL, &block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &exact), "bobby", true, "", 0);
    w.pins_record(APPROVAL, "approved", pins_json(&superset), "2099-01-01T00:00:00Z");
    let o = dry();
    assert!(
        !o.status.success() && all(&o).contains("the record must pin exactly the queue"),
        "{}",
        all(&o)
    );
    // both exact; the pins record keeps repos lowercased and the queue names O/R: it matches
    w.pins_record(APPROVAL, "approved", pins_json(&exact), "2099-01-01T00:00:00Z");
    let o = dry();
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
    assert!(!state.join("consume-args").exists());
    assert!(!w.instance(APPROVAL).exists());
    assert!(w.writes().is_empty());
    assert_eq!(w.signatures(), 0);
}

#[test]
fn failure_to_mark_ran_is_recorded_after_the_merge() {
    let w = world();
    two_independent(&w);
    std::fs::write(w.dir.join("chitin-state/fail-mark-ran"), "").unwrap();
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

/// The whole class of ways one sign could start two lands (the class list in cake#432's body):
/// a land spends its sign at chitin before its first signature, so every way a land can end, or
/// fail to end, leaves the sign spent, and a rerun under it refuses with nothing signed.

/// `--apply --prs <prs>` under sign `id`, without writing any record first.
fn apply_under(w: &World, id: &str, prs: &str) -> Output {
    let mut c = w.cake();
    w.with_approval(&mut c, id);
    c.arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", prs, "--apply"])
        .output()
        .unwrap()
}

/// A crash after the spend (before or after signing): chitin holds the consume marker and the
/// record still says running, since nothing marked how the land ended. Neither is cake's to undo.
/// Put back to approved (by hand, or a second land racing between the spend and the mark), the
/// record is no way round: chitin's marker refuses the spend.
#[test]
fn a_crash_after_the_spend_leaves_the_sign_spent_and_a_rerun_refuses() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    let id = w.sign();
    let head = prs.split_once('@').unwrap().1.to_string();
    let consumed = w.instance(&id);
    std::fs::create_dir_all(&consumed).unwrap();
    std::fs::write(consumed.join("by"), "cake-land\n").unwrap();
    let pins = json!([{"repo": "o/r", "pr": 7, "branch": null, "head": head}]);
    w.pins_record(&id, "running", pins.clone(), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, &id, &prs);
    assert!(
        !o.status.success() && all(&o).contains("a land already began under this sign"),
        "{}",
        all(&o)
    );
    w.pins_record(&id, "approved", pins, "2099-01-01T00:00:00Z");
    let o = apply_under(&w, &id, &prs);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
    );
    assert!(all(&o).contains("this needs a new sign"), "{}", all(&o));
    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert_eq!(w.signatures(), 0);
    assert!(w.marks().is_empty());
}

/// Every way the spend itself can fail refuses the land before anything is signed or sent.
#[test]
fn a_spend_chitin_does_not_make_refuses_before_any_signature() {
    let w = world();
    two_independent(&w);
    let state = w.dir.join("chitin-state");
    let consumed = |id: &str| w.instance(id).exists();

    // chitin refuses the consume (here: the pins cannot be read fresh): nothing spent
    std::fs::write(state.join("fail-consume"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    let said = all(&o);
    assert!(
        !o.status.success() && said.contains("chitin did not spend it: the pins could not be read fresh"),
        "{said}"
    );
    assert!(!consumed(&w.sign()));
    std::fs::remove_file(state.join("fail-consume")).unwrap();
    assert_eq!(
        std::fs::read_to_string(state.join("consume-args")).unwrap(),
        format!("--subject\ngit:{}\n--consume\ncake-land\n--json\n", w.heads_of(7))
    );

    // a spend that does not name cake's executor spends it but is not believed: the sign is
    // lost with nothing landed, and the refusal says so
    std::fs::write(state.join("old-chitin"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success()
            && all(&o).contains("sign spent, nothing landed, needs a fresh sign")
            && all(&o).contains("names the executor missing, not cake-land"),
        "{}",
        all(&o)
    );
    assert!(consumed(&w.sign()));
    std::fs::remove_file(state.join("old-chitin")).unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(all(&o).contains("already consumed by cake-land"), "{}", all(&o));

    // spent, but the record cannot be marked running: refused, and the sign stays spent
    w.sign_again();
    std::fs::write(state.join("fail-mark-running"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("spent at chitin, but not marked running"),
        "{}",
        all(&o)
    );
    std::fs::remove_file(state.join("fail-mark-running")).unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(all(&o).contains("already consumed by cake-land"), "{}", all(&o));

    // chitin says marked, and the record does not say running: cake reads it back and refuses
    w.sign_again();
    std::fs::write(state.join("ignore-mark-running"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("its pins record reads approved"),
        "{}",
        all(&o)
    );

    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert_eq!(w.signatures(), 0);
}

/// A land that stops with nothing landed (a failed check, a parked pull request) is marked
/// refused; one that landed is marked ran. Either way the sign is spent and a rerun refuses.
#[test]
fn a_land_is_marked_how_it_ended_and_its_sign_never_lands_again() {
    let w = world();
    two_independent(&w);
    let original = w.heads_of(7);
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(1, "test", "completed", Some("failure"))]),
    )
    .unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let first = w.sign();
    assert_eq!(
        w.marks(),
        [
            format!("pins mark {first} running"),
            format!("pins mark {first} refused")
        ]
    );
    let signed = w.signatures();
    std::fs::write(
        w.data.join("checks.json"),
        checks(&[(2, "test", "completed", Some("success"))]),
    )
    .unwrap();
    // as chitin left it: refused, final
    let o = apply_under(&w, &first, &format!("7@{original}"));
    assert!(
        !o.status.success() && all(&o).contains("spent or withdrawn (refused)"),
        "{}",
        all(&o)
    );
    // put back to approved (and re-pinned to the head the run pushed): the consume marker
    // still refuses
    let o = w.apply_prs("7", &[]);
    assert!(all(&o).contains("already consumed by cake-land"), "{}", all(&o));
    assert_eq!(w.signatures(), signed);
    // as chitin leaves it after that refused spend: final again, so it no longer pins the branch
    w.pins_record(&first, "refused", pins_json(&w.pins_of("7")), "2099-01-01T00:00:00Z");

    w.sign_again();
    let o = w.apply_prs("7", &[]);
    assert!(o.status.success(), "{}", all(&o));
    let second = w.sign();
    assert_eq!(
        w.marks()[2..],
        [
            format!("pins mark {second} running"),
            format!("pins mark {second} ran")
        ]
    );
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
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
        &block(OTHER_APPROVAL, "stacked", "2099-01-01T00:00:00Z", &w.pins_of(&prs)),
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
        // the proof taken before the first write refuses it: nothing is signed or sent
        said.starts_with(&format!(
            "stopped: 7 cake land (before the signature): o/r fix/one is pinned by sign {APPROVAL} (approved)"
        )),
        "{said}"
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.at("fix/one"), head);
    // the other sign got past the gate, so its land began and spent it; nothing landed: refused
    assert_eq!(
        w.marks(),
        [
            format!("pins mark {OTHER_APPROVAL} running"),
            format!("pins mark {OTHER_APPROVAL} refused")
        ]
    );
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
        w.marks()[2..],
        [
            format!("pins mark {APPROVAL} running"),
            format!("pins mark {APPROVAL} ran")
        ]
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
        checks(&[
            (1, "test", "completed", Some("success")),
            (2, "unit", "completed", Some("failure")),
        ]),
    )
    .unwrap();
    let base = w.at("main");
    let o = w.apply_prs("7,8", &["--one-at-a-time"]);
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
    let o = w.apply_prs("7", &[]);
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
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("landed: 7 "), "{text}");
    assert!(lines[1].starts_with("stopped: 8 GitHub still says blocked after 10 minutes"), "{text}");
    assert_eq!(w.signatures(), 2);
    let signed = w.at("fix/two");

    // part of the queue landed: the sign is spent and marked ran
    assert_eq!(
        w.marks(),
        [
            format!("pins mark {APPROVAL} running"),
            format!("pins mark {APPROVAL} ran")
        ]
    );
    w.set(8, "mergeable", "clean");
    // the same sign again, even with its pins record put back to approved: chitin's consume refuses
    let o = w.apply_prs("7,8", &[]);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 2);
    // as chitin left it: ran, final, so it no longer pins the branches
    w.pins_record(APPROVAL, "ran", pins_json(&w.pins_of("7,8")), "2099-01-01T00:00:00Z");
    w.sign_again();
    let o = w.apply_prs("7,8", &[]);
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
        // the first land spent its sign when it began, stop or not: the next needs a new one
        if prs == "8,7" {
            w.sign_again();
        }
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
        all(&o).contains("o/r#7 pin moved: its head is "),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 0);
    assert_eq!(w.at("fix/one"), now);
    // refused before the spend: the sign is not spent
    assert!(w.marks().is_empty());
    assert!(!w.instance(&w.sign()).exists());
    // without a sign, the dry run still says it per pull request
    let o = w.land(&["--github-repo", "o/r", "--prs", &format!("7@{queued}")]);
    assert!(
        out(&o).starts_with("stopped: 7 the head moved since it was queued: it is "),
        "{}",
        all(&o)
    );

    // a sign for the new head
    w.sign_again();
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
/// row the run stops with what GitHub said, instead of waiting out its 30 minutes.
#[test]
fn a_checks_read_that_fails_stops_with_what_github_said() {
    let w = world();
    w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", false);
    std::fs::write(w.data.join("checks-403"), "").unwrap();
    let o = w.apply_prs("7", &[]);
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
    w.sign_again();

    std::fs::create_dir_all(w.seed.join(".github")).unwrap();
    w.branch("ci/change", "main", &[(".github/ci.yml", "on: push\n")], "change the checks");
    w.pr(8, "Change the checks", "ci/change", "main", false);
    let o = w.apply_prs("8", &["--signer", "github"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(out(&o).contains("under .github/, which keeps your own key"), "{}", all(&o));

    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert!(!w.data.join("refs-made").exists());
    assert_eq!(w.signatures(), 0);
    // the same pull request lands with the user's own key, under a new sign
    w.sign_again();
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

// ---- cake#432's class list: each member of "approval not bound exactly" (A) and "replayable
// ---- spend" (B), adversarially. A test names its member.

/// `--apply --prs <prs> <extra>` under sign `id`, as given, with this chitin.
fn apply_with(w: &World, id: &str, chitin: &Path, prs: &str, extra: &[&str]) -> Output {
    let mut c = w.cake();
    c.args(["--approval", id, "--chitin"])
        .arg(chitin)
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", prs, "--apply"])
        .args(extra)
        .output()
        .unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// chitin's state and the pins records as they are now, kept in `<dir>/<name>`.
fn snapshot(w: &World, name: &str) -> PathBuf {
    let at = w.dir.join(name);
    copy_dir(&w.dir.join("chitin-state"), &at.join("chitin-state"));
    copy_dir(&w.dir.join("pins"), &at.join("pins"));
    at
}

/// Put chitin's state and the pins records back as `snapshot` kept them.
fn restore(w: &World, from: &Path) {
    for d in ["chitin-state", "pins"] {
        std::fs::remove_dir_all(w.dir.join(d)).unwrap();
        copy_dir(&from.join(d), &w.dir.join(d));
    }
}

/// A land under sign `id` on a second machine's chitin: its own copy of the state `snap` kept,
/// its own pins records, runs directory and cake state, and the same void list.
fn replay_elsewhere(w: &World, snap: &Path, id: &str, prs: &str, extra: &[&str]) -> Output {
    let second = w.dir.join(format!("second-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&second);
    copy_dir(&snap.join("chitin-state"), &second.join("chitin-state"));
    copy_dir(&snap.join("pins"), &second.join("pins"));
    let mut c = w.cake();
    c.env("CHITIN_STATE_DIR", second.join("chitin-state"))
        .env("CAKE_SIGN_PINS", second.join("pins"))
        .env("RUNS_DIR", second.join("runs"));
    w.with_approval(&mut c, id);
    c.arg("--state")
        .arg(second.join("state"))
        .args(["--github-repo", "o/r", "--prs", prs, "--apply"])
        .args(extra)
        .output()
        .unwrap()
}

/// `chitin withdraw <id>`, as Bobby withdrawing his sign.
fn withdraw(w: &World, id: &str) -> Output {
    Command::new(w.dir.join("chitin"))
        .args(["withdraw", id])
        .env("CHITIN_STATE_DIR", w.dir.join("chitin-state"))
        .env("CAKE_SIGN_PINS", w.dir.join("pins"))
        .env("CAKE_VOID_APPROVALS", w.dir.join("void"))
        .output()
        .unwrap()
}

/// A verifier that answers yes to everything for sign `id` (`--chitin` is the caller's to
/// choose): its verdict names Bobby, the text's digest, the block as read from `text`, and on a
/// spend `consumed` by cake-land and `authorizes`. Its `pins mark` changes nothing.
fn yes_chitin(w: &World, id: &str, block_id: &str, text: &str) -> PathBuf {
    let v = w.dir.join("yes");
    std::fs::create_dir_all(&v).unwrap();
    std::fs::write(
        v.join(format!("{id}.json")),
        json!({
            "id": id, "ok": true, "signer": "bobby",
            "text_sha256": cake_core::pins::sha256(text),
            "block": chitin_reads(block_id, text).unwrap(),
        })
        .to_string(),
    )
    .unwrap();
    let path = w.dir.join("yes-chitin");
    script(
        &path,
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
    'intent verify')
        case "$*" in
            *--consume*) sed 's/^{{/{{"consumed":{{"executor":"cake-land"}},"authorizes":true,"ledger":"instances\/v1",/' "{v}/$3.json" ;;
            *) sed 's/^{{/{{"authorizes":false,"ledger":"instances\/v1",/' "{v}/$3.json" ;;
        esac ;;
    'pins mark') echo "$3 $4" ;;
    *) exit 2 ;;
esac
"#,
            v = v.display()
        ),
    );
    path
}

fn nothing_done(w: &World) {
    assert_eq!(w.signatures(), 0);
    assert!(w.writes().is_empty(), "{:?}", w.writes());
}

/// A2: a sign lands its pins in its order; the same pull requests in another order refuse.
#[test]
fn a_sign_lands_its_pins_in_its_order_only() {
    let w = world();
    let (one, two) = two_independent(&w);
    w.approve_prs(&format!("7@{one},8@{two}"));
    let o = apply_under(&w, APPROVAL, &format!("8@{two},7@{one}"));
    assert!(
        !o.status.success() && all(&o).contains("a sign lands exactly what it pins, in its order"),
        "{}",
        all(&o)
    );
    assert!(!w.instance(APPROVAL).exists());
    assert!(w.marks().is_empty());
    nothing_done(&w);
}

/// A3: a sign for another operation, or for the other mode, does not land.
#[test]
fn a_sign_for_another_operation_or_mode_does_not_land() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    let o = apply_with(&w, APPROVAL, &w.dir.join("chitin"), &prs, &["--one-at-a-time"]);
    assert!(
        all(&o).contains("the sign is for a stacked land, and this run is one-at-a-time"),
        "{}",
        all(&o)
    );
    w.approve_prs_as("7", "one-at-a-time");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        all(&o).contains("the sign is for a one-at-a-time land, and this run is stacked"),
        "{}",
        all(&o)
    );
    let text = block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &w.pins_of(&prs))
        .replace("operation: land", "operation: merge");
    w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("operation is merge, not land"),
        "{}",
        all(&o)
    );
    assert!(w.marks().is_empty());
    nothing_done(&w);
}

/// A5: the signed text filed under another id is refused by chitin (the block names the id it
/// was signed for) and, under a verifier that does not check, by cake's own equality.
#[test]
fn a_record_filed_under_another_id_is_refused_at_chitin_and_by_cake() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    let text = block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &w.pins_of(&prs));
    w.approval_record(OTHER_APPROVAL, &text, "bobby", true, "", 0);
    w.pins_record(OTHER_APPROVAL, "approved", pins_json(&w.pins_of(&prs)), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, OTHER_APPROVAL, &prs);
    assert!(
        all(&o).contains(&format!("the signed block is for approval {APPROVAL}, not {OTHER_APPROVAL}")),
        "{}",
        all(&o)
    );
    let yes = yes_chitin(&w, OTHER_APPROVAL, APPROVAL, &text);
    let o = apply_with(&w, OTHER_APPROVAL, &yes, &prs, &[]);
    assert!(
        !o.status.success() && all(&o).contains("a record filed under another id is not this sign"),
        "{}",
        all(&o)
    );
    nothing_done(&w);
}

/// B1: chitin's ledger is keyed by the signed content (from, nonce), not by the id: a spent sign
/// re-filed under a new id, even with its text naming the new id, is spent already.
#[test]
fn a_spent_sign_refiled_under_a_new_id_is_spent_already() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    std::fs::write(w.data.join("sign-fails"), "").unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(w.instance(APPROVAL).exists());
    std::fs::remove_file(w.data.join("sign-fails")).unwrap();

    let text = block(OTHER_APPROVAL, "stacked", "2099-01-01T00:00:00Z", &w.pins_of(&prs));
    w.approval_record(OTHER_APPROVAL, &text, "bobby", true, "", 0);
    std::fs::write(
        w.dir.join(format!("chitin-state/approved/{OTHER_APPROVAL}.json")),
        json!({"id": OTHER_APPROVAL, "frame": {"from": "bobby", "nonce": format!("nonce-{APPROVAL}"), "text": text}})
            .to_string(),
    )
    .unwrap();
    w.pins_record(OTHER_APPROVAL, "approved", pins_json(&w.pins_of(&prs)), "2099-01-01T00:00:00Z");
    assert_eq!(w.instance(OTHER_APPROVAL), w.instance(APPROVAL));
    let o = apply_under(&w, OTHER_APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
    );
    nothing_done(&w);
    assert_eq!(w.at("fix/one"), one);
}

/// A7: the pins record changed between cake's verify and its spend (one more pin, another head,
/// the same pins reordered, or lapsed) is refused on the read-back after `pins mark running`.
#[test]
fn a_pins_record_changed_between_the_verify_and_the_spend_is_refused_on_the_read_back() {
    let w = world();
    let (one, two) = two_independent(&w);
    let other = w.branch("fix/three", "main", &[("c.txt", "c\n")], "add c");
    let state = w.dir.join("chitin-state");
    let exact = format!("7@{one},8@{two}");
    for (pins, expires, said) in [
        (vec![(7, one.clone()), (8, two.clone()), (9, one.clone())], "2099-01-01T00:00:00Z", "the record must pin exactly the queue"),
        (vec![(7, one.clone()), (8, other.clone())], "2099-01-01T00:00:00Z", "the record must pin exactly the queue"),
        (vec![(8, two.clone()), (7, one.clone())], "2099-01-01T00:00:00Z", "the record must pin exactly the queue"),
        (vec![(7, one.clone()), (8, two.clone())], "2020-01-01T00:00:00Z", "its pins record reads running (expired)"),
    ] {
        let prs = w.approve_prs(&exact);
        let id = w.sign();
        std::fs::write(
            state.join("mutate-pins"),
            json!({"v": 1, "sign": id, "state": "approved", "pins": pins_json(&pins), "expires_at": expires})
                .to_string(),
        )
        .unwrap();
        let o = apply_under(&w, &id, &prs);
        assert!(
            !o.status.success() && all(&o).contains("spent at chitin, but") && all(&o).contains(said),
            "{}",
            all(&o)
        );
        assert_eq!(
            w.marks()[w.marks().len() - 2..],
            [format!("pins mark {id} running"), format!("pins mark {id} refused")]
        );
        w.sign_again();
    }
    nothing_done(&w);
}

/// A8: a sign voided after cake's verify, as chitin spends it, is refused before anything is
/// signed.
#[test]
fn a_sign_voided_after_the_verify_is_not_landed() {
    let w = world();
    two_independent(&w);
    std::fs::write(w.dir.join("chitin-state/void-at-consume"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("spent at chitin, but") && all(&o).contains("is void"),
        "{}",
        all(&o)
    );
    assert_eq!(w.marks(), [format!("pins mark {APPROVAL} refused")]);
    nothing_done(&w);
}

/// A8: a sign voided mid-run stops the run before its next merge (stacked: 8 was signed ahead,
/// and is not merged) or its next signature (one at a time: 8 is not signed).
#[test]
fn a_sign_voided_mid_run_stops_before_the_next_merge() {
    for one_at_a_time in [false, true] {
        let w = world();
        let (_, two) = two_independent(&w);
        std::fs::write(w.data.join("void-on-merge"), format!("{APPROVAL}  # withdrawn mid-run\n")).unwrap();
        let extra: &[&str] = if one_at_a_time { &["--one-at-a-time"] } else { &[] };
        let o = w.apply_prs("7,8", extra);
        assert!(
            !o.status.success() && all(&o).contains("voided during the run"),
            "{}",
            all(&o)
        );
        assert!(w.data.join("merge-7.json").exists());
        assert!(!w.data.join("merge-8.json").exists());
        assert!(w.git(&w.origin, &["ls-tree", "--name-only", "main"]).lines().all(|f| f != "b.txt"));
        if one_at_a_time {
            assert_eq!(w.signatures(), 1);
            assert_eq!(w.at("fix/two"), two);
        } else {
            assert_eq!(w.signatures(), 2);
        }
        assert_eq!(
            w.marks(),
            [format!("pins mark {APPROVAL} running"), format!("pins mark {APPROVAL} ran")]
        );
    }
}

/// A8w: a withdrawn sign never runs. The first attempt dies before any push; Bobby withdraws;
/// a replay from a second chitin state dir, and from chitin's own state restored to before the
/// first attempt, refuses on the void list with nothing signed, pushed or merged.
#[test]
fn a_withdrawn_sign_never_runs_from_a_second_or_restored_chitin_state() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    let snap = snapshot(&w, "before");
    std::fs::write(w.data.join("sign-fails"), "").unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success(), "{}", all(&o));
    std::fs::remove_file(w.data.join("sign-fails")).unwrap();
    let o = withdraw(&w, APPROVAL);
    assert!(o.status.success(), "{}", all(&o));
    assert!(std::fs::read_to_string(w.dir.join("void")).unwrap().contains(&format!("{APPROVAL}  # withdrawn")));

    let o = replay_elsewhere(&w, &snap, APPROVAL, &prs, &[]);
    assert!(!o.status.success() && all(&o).contains("is void"), "{}", all(&o));
    restore(&w, &snap);
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success() && all(&o).contains("is void"), "{}", all(&o));
    nothing_done(&w);
    assert_eq!(w.at("fix/one"), one);
    assert!(!w.data.join("merge-7.json").exists());
}

/// A8w, one at a time: 7 merged, the land died before 8, Bobby withdraws; a replay from a
/// restored or second chitin state leaves 8 untouched.
#[test]
fn a_withdrawn_one_at_a_time_sign_leaves_the_rest_untouched() {
    let w = world();
    let (_, two) = two_independent(&w);
    let prs = w.approve_prs_as("7,8", "one-at-a-time");
    let snap = snapshot(&w, "before");
    std::fs::write(w.data.join("sign-fails-after-merge"), "").unwrap();
    let o = apply_with(&w, APPROVAL, &w.dir.join("chitin"), &prs, &["--one-at-a-time"]);
    assert!(!o.status.success(), "{}", all(&o));
    assert!(w.data.join("merge-7.json").exists());
    assert_eq!(w.signatures(), 1);
    std::fs::remove_file(w.data.join("sign-fails-after-merge")).unwrap();
    std::fs::remove_file(w.data.join("sign-fails")).unwrap();
    let o = withdraw(&w, APPROVAL);
    assert!(o.status.success(), "{}", all(&o));

    let o = replay_elsewhere(&w, &snap, APPROVAL, &prs, &["--one-at-a-time"]);
    assert!(!o.status.success() && all(&o).contains("is void"), "{}", all(&o));
    restore(&w, &snap);
    let o = apply_with(&w, APPROVAL, &w.dir.join("chitin"), &prs, &["--one-at-a-time"]);
    assert!(!o.status.success() && all(&o).contains("is void"), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/two"), two);
    assert!(!w.data.join("merge-8.json").exists());
    assert_eq!(std::fs::read_to_string(w.data.join("pr/8/state")).unwrap(), "open");
}

/// A9: a sign whose block's `expires` has passed is refused, with nothing written at chitin.
#[test]
fn a_sign_past_its_expiry_is_refused_with_nothing_written() {
    let w = world();
    two_independent(&w);
    let pins = w.pins_of("7");
    w.approval_record(APPROVAL, &block(APPROVAL, "stacked", "2020-01-01T00:00:00Z", &pins), "bobby", true, "", 0);
    w.pins_record(APPROVAL, "approved", pins_json(&pins), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, APPROVAL, &format!("7@{}", pins[0].1));
    assert!(
        !o.status.success() && all(&o).contains("expired at 2020-01-01T00:00:00Z"),
        "{}",
        all(&o)
    );
    assert!(w.marks().is_empty());
    assert!(!w.instance(APPROVAL).exists());
    nothing_done(&w);
}

/// A10: the dry run spends nothing, and chitin's read-only verify may still write: a pins record
/// whose expiry has passed is marked expired.
#[test]
fn a_dry_run_may_let_chitin_mark_a_lapsed_pins_record_expired() {
    let w = world();
    two_independent(&w);
    let pins = w.pins_of("7");
    w.approve_prs("7");
    w.pins_record(APPROVAL, "approved", pins_json(&pins), "2020-01-01T00:00:00Z");
    let mut c = w.cake();
    w.with_approval(&mut c, APPROVAL);
    let o = c
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", &format!("7@{}", pins[0].1)])
        .output()
        .unwrap();
    assert!(
        !o.status.success() && all(&o).contains("spent or withdrawn (expired)"),
        "{}",
        all(&o)
    );
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(w.dir.join(format!("pins/{APPROVAL}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(record["state"], "expired");
    assert!(!w.dir.join("chitin-state/consume-args").exists());
    assert!(w.marks().is_empty());
    nothing_done(&w);
}

/// B2 and B3: after a push, a replay of the sign from a second chitin state (as it was before
/// the land), or with chitin's ledger entry deleted and the record put back, is refused: the pin
/// moved.
#[test]
fn a_replay_after_a_push_is_refused_on_the_moved_pin_whatever_chitin_kept() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    let snap = snapshot(&w, "before");
    std::fs::write(w.data.join("checks.json"), checks(&[(1, "test", "completed", Some("failure"))])).unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_ne!(w.at("fix/one"), one);
    std::fs::write(w.data.join("checks.json"), checks(&[(2, "test", "completed", Some("success"))])).unwrap();

    let o = replay_elsewhere(&w, &snap, APPROVAL, &prs, &[]);
    assert!(!o.status.success() && all(&o).contains("pin moved"), "{}", all(&o));
    std::fs::remove_dir_all(w.instance(APPROVAL)).unwrap();
    w.pins_record(APPROVAL, "approved", pins_json(&[(7, one.clone())]), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success() && all(&o).contains("pin moved"), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert!(!w.data.join("merge-7.json").exists());
}

/// B2/B3 (b): merged at its pin, a pull request is skipped with nothing signed and the sign
/// settles `ran`; a replay of the sign that pinned the head before the land is refused, since
/// the pull request was merged at another head.
#[test]
fn a_pull_request_merged_at_its_pin_is_skipped_and_merged_elsewhere_is_refused() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    let snap = snapshot(&w, "before");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 1);

    let o = replay_elsewhere(&w, &snap, APPROVAL, &prs, &[]);
    assert!(
        !o.status.success() && all(&o).contains("was merged at a different head"),
        "{}",
        all(&o)
    );

    w.sign_again();
    let o = w.apply_prs("7", &[]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(out(&o).starts_with("already landed: 7"), "{}", all(&o));
    let id = w.sign();
    assert_eq!(
        w.marks()[w.marks().len() - 2..],
        [format!("pins mark {id} running"), format!("pins mark {id} ran")]
    );
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.log().iter().filter(|l| l.contains("-X PUT")).count(), 1);
}

/// B2/B3 (c): a closed pull request is refused before the spend and before any signature.
#[test]
fn a_closed_pull_request_is_refused_before_any_signature() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    w.set(7, "state", "closed");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success() && all(&o).contains("is closed, not open"), "{}", all(&o));
    assert!(!w.instance(APPROVAL).exists());
    assert!(w.marks().is_empty());
    nothing_done(&w);
}

/// B4: a verifier that says yes to everything (spent, by you, authorizing) still has to meet
/// cake's own checks: the block must pin exactly the land, and every pin must hold on GitHub.
#[test]
fn a_verifier_that_says_yes_to_everything_still_meets_cakes_own_checks() {
    let w = world();
    let (one, two) = two_independent(&w);
    let text = block(APPROVAL, "stacked", "2099-01-01T00:00:00Z", &[(7, one.clone())]);
    w.approval_record(APPROVAL, &text, "bobby", true, "", 0);
    w.pins_record(APPROVAL, "approved", pins_json(&[(7, one.clone())]), "2099-01-01T00:00:00Z");
    let yes = yes_chitin(&w, APPROVAL, APPROVAL, &text);
    let o = apply_with(&w, APPROVAL, &yes, &format!("7@{one},8@{two}"), &[]);
    assert!(
        !o.status.success() && all(&o).contains("a sign lands exactly what it pins"),
        "{}",
        all(&o)
    );
    w.branch("fix/one", "main", &[("a.txt", "moved\n")], "moved");
    let o = apply_with(&w, APPROVAL, &yes, &format!("7@{one}"), &[]);
    assert!(!o.status.success() && all(&o).contains("pin moved"), "{}", all(&o));
    nothing_done(&w);
}

/// chitin#273's one ledger: a read-only verify or a spend that names no ledger, or another one,
/// lands nothing. cake never falls back to an older chitin's ledger.
#[test]
fn a_verdict_from_another_ledger_lands_nothing() {
    let w = world();
    two_independent(&w);
    let state = w.dir.join("chitin-state");

    // the read-only verify names no ledger: refused before anything is spent
    std::fs::write(state.join("no-ledger-verify"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("read-only verify names no ledger"),
        "{}",
        all(&o)
    );
    std::fs::remove_file(state.join("no-ledger-verify")).unwrap();

    // both answers name another ledger: refused at the read-only verify, nothing spent
    w.sign_again();
    w.approve_prs("7");
    let id = w.sign();
    std::fs::write(state.join("ledger"), "instances/v0").unwrap();
    let o = apply_under(&w, &id, &format!("7@{}", w.heads_of(7)));
    assert!(
        !o.status.success()
            && all(&o).contains(r#"read-only verify names the ledger "instances/v0""#),
        "{}",
        all(&o)
    );
    assert!(!w.instance(&id).exists());
    std::fs::remove_file(state.join("ledger")).unwrap();

    // the verify names it, the spend does not: spent at chitin, and nothing is signed
    w.sign_again();
    w.approve_prs("7");
    let id = w.sign();
    std::fs::write(state.join("no-ledger-consume"), "").unwrap();
    let o = apply_under(&w, &id, &format!("7@{}", w.heads_of(7)));
    assert!(
        !o.status.success() && all(&o).contains("spend names no ledger"),
        "{}",
        all(&o)
    );
    assert!(w.instance(&id).exists());
    std::fs::remove_file(state.join("no-ledger-consume")).unwrap();
    assert_eq!(w.signatures(), 0);
}

/// chitin#273: a spend must say it authorizes, and chitin's reading of the block must equal
/// cake's, at the verify and at the spend; otherwise nothing is signed.
#[test]
fn a_verdict_without_authorizes_or_with_another_block_lands_nothing() {
    let w = world();
    two_independent(&w);
    let state = w.dir.join("chitin-state");

    std::fs::write(state.join("no-authorizes"), "").unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("does not say it authorizes"),
        "{}",
        all(&o)
    );
    std::fs::remove_file(state.join("no-authorizes")).unwrap();

    // the read-only verify reads another block than the text's
    w.sign_again();
    w.approve_prs("7");
    let id = w.sign();
    let verdict = state.join(format!("{id}-verdict.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&verdict).unwrap()).unwrap();
    v["block"]["pins"][0]["sha"] = json!("1111111111111111111111111111111111111111");
    std::fs::write(&verdict, v.to_string()).unwrap();
    let o = apply_under(&w, &id, &format!("7@{}", w.heads_of(7)));
    assert!(
        !o.status.success() && all(&o).contains("chitin reads the block's pins as"),
        "{}",
        all(&o)
    );
    assert!(!w.instance(&id).exists());

    // the read-only verify agrees, and the spend's verdict carries no block
    w.sign_again();
    w.approve_prs("7");
    let id = w.sign();
    let mut v: Value = serde_json::from_str(
        &std::fs::read_to_string(state.join(format!("{id}-verdict.json"))).unwrap(),
    )
    .unwrap();
    v.as_object_mut().unwrap().remove("block");
    std::fs::write(state.join("consume-verdict"), v.to_string()).unwrap();
    let o = apply_under(&w, &id, &format!("7@{}", w.heads_of(7)));
    assert!(
        !o.status.success() && all(&o).contains("carries no cake-land/v1 block"),
        "{}",
        all(&o)
    );
    // and one whose block names another mode
    w.sign_again();
    w.approve_prs("7");
    let id = w.sign();
    let mut v: Value = serde_json::from_str(
        &std::fs::read_to_string(state.join(format!("{id}-verdict.json"))).unwrap(),
    )
    .unwrap();
    v["block"]["mode"] = json!("one-at-a-time");
    std::fs::write(state.join("consume-verdict"), v.to_string()).unwrap();
    let o = apply_under(&w, &id, &format!("7@{}", w.heads_of(7)));
    assert!(
        !o.status.success() && all(&o).contains("chitin reads the block's mode as one-at-a-time"),
        "{}",
        all(&o)
    );
    nothing_done(&w);
}

/// B7: cake killed after its first signature (the signer holds until the kill), then a rerun
/// under the same sign: refused, nothing pushed.
#[test]
fn a_land_killed_after_its_first_signature_cannot_run_again_under_its_sign() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    std::fs::write(w.data.join("hold"), "").unwrap();
    let mut c = w.cake();
    w.with_approval(&mut c, APPROVAL);
    let mut child = c
        .arg("--state")
        .arg(w.state())
        .args(["--github-repo", "o/r", "--prs", &prs, "--apply"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut waited = 0;
    while !w.data.join("holding").exists() {
        assert!(waited < 1200, "the signer was never reached");
        std::thread::sleep(std::time::Duration::from_millis(100));
        waited += 1;
    }
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_file(w.data.join("hold")).unwrap();
    std::fs::write(w.data.join("release"), "").unwrap();
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/one"), one);

    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("a land already began under this sign"),
        "{}",
        all(&o)
    );
    w.pins_record(APPROVAL, "approved", pins_json(&[(7, one.clone())]), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/one"), one);
    assert!(!w.log().iter().any(|l| l.contains("-X PUT")));
}

/// B8: a land whose `ran` mark failed cannot be retried under its sign.
#[test]
fn a_retry_after_a_failed_ran_mark_is_refused() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    std::fs::write(w.dir.join("chitin-state/fail-mark-ran"), "").unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(o.status.success(), "{}", all(&o));
    std::fs::remove_file(w.dir.join("chitin-state/fail-mark-ran")).unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("a land already began under this sign"),
        "{}",
        all(&o)
    );
    // put back to approved at the merged head: chitin's ledger refuses
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success() && all(&o).contains("already consumed by cake-land"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 1);
}

/// B9: two lands started together under one sign, with their own state and runs directories:
/// exactly one spends it, signs and merges.
#[test]
fn two_lands_started_together_under_one_sign_spend_it_once() {
    let w = world();
    two_independent(&w);
    let prs = w.approve_prs("7");
    let start = |n: &str| {
        let mut c = w.cake();
        c.env("RUNS_DIR", w.dir.join(format!("runs-{n}")));
        w.with_approval(&mut c, APPROVAL);
        c.arg("--state")
            .arg(w.dir.join(format!("state-{n}")))
            .args(["--github-repo", "o/r", "--prs", &prs, "--apply"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (start("a"), start("b"));
    let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
    assert_eq!(
        [a.status.success(), b.status.success()].iter().filter(|s| **s).count(),
        1,
        "{}\n----\n{}",
        all(&a),
        all(&b)
    );
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.log().iter().filter(|l| l.contains("-X PUT")).count(), 1);
    assert_eq!(
        w.marks(),
        [format!("pins mark {APPROVAL} running"), format!("pins mark {APPROVAL} ran")]
    );
}

/// B10: after a parked run, a new sign pinning the head from before it is refused (the pin
/// moved to the signed commit); one pinning the current head lands without signing again
/// (`a_run_again_skips_what_landed_and_does_not_sign_a_current_head_twice`).
#[test]
fn a_new_sign_after_a_parked_run_pinning_the_old_head_is_refused() {
    let w = world();
    let (_, two) = two_independent(&w);
    w.set(8, "mergeable", "blocked");
    let o = w.apply_prs("7,8", &[]);
    assert!(!o.status.success(), "{}", all(&o));
    w.set(8, "mergeable", "clean");
    let signed = w.signatures();
    w.sign_again();
    let prs = w.approve_prs(&format!("8@{two}"));
    let o = apply_under(&w, &w.sign(), &prs);
    assert!(!o.status.success() && all(&o).contains("pin moved"), "{}", all(&o));
    assert_eq!(w.signatures(), signed);
}

/// The class "a push or a merge after the approval went stale", Codex's member: the signature
/// may wait on a person or a key, so the void list and the sign's pins record are read again
/// after it. A sign withdrawn, voided or lapsed while the signer waits pushes nothing.
#[test]
fn a_withdrawal_while_the_signer_waits_pushes_nothing() {
    for case in ["void list", "withdrawn record", "lapsed record"] {
        let w = world();
        let (one, _) = two_independent(&w);
        let record = |state: &str, expires: &str| {
            json!({"v": 1, "sign": APPROVAL, "state": state, "pins": pins_json(&[(7, one.clone())]), "expires_at": expires})
                .to_string()
        };
        let said = match case {
            "void list" => {
                std::fs::write(
                    w.data.join("void-while-signing"),
                    format!("{APPROVAL}  # withdrawn while the signer waited\n"),
                )
                .unwrap();
                "voided during the run".to_string()
            }
            "withdrawn record" => {
                std::fs::write(w.data.join("pins-while-signing"), record("withdrawn", "2099-01-01T00:00:00Z")).unwrap();
                "its pins record reads withdrawn before the push".to_string()
            }
            _ => {
                std::fs::write(w.data.join("pins-while-signing"), record("running", "2020-01-01T00:00:00Z")).unwrap();
                "its pins record reads running (expired) before the push".to_string()
            }
        };
        let o = w.apply_prs("7", &[]);
        assert!(!o.status.success() && all(&o).contains(&said), "{case}: {}", all(&o));
        assert!(all(&o).contains("was not pushed"), "{case}: {}", all(&o));
        assert_eq!(w.signatures(), 1, "{case}");
        assert_eq!(w.at("fix/one"), one, "{case}: nothing pushed");
        assert!(!w.data.join("merge-7.json").exists(), "{case}");
        assert!(w.writes().is_empty(), "{case}: {:?}", w.writes());
        assert_eq!(w.marks()[0], format!("pins mark {APPROVAL} running"), "{case}");
    }
}

/// The same class, at the PATCH that points a pull request at the trunk: a sign voided after a
/// push (here, while GitHub's verification of the pushed commit is read) repoints nothing.
#[test]
fn a_sign_voided_after_a_push_points_nothing_at_the_trunk() {
    let w = world();
    w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
    let two = w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
    w.pr(7, "Add one", "stack/one", "main", false);
    w.pr(8, "Add two", "stack/two", "stack/one", false);
    std::fs::write(w.data.join("void-line"), format!("{APPROVAL}  # withdrawn after the push\n")).unwrap();
    std::fs::write(w.data.join("void-at-verify-of"), format!("stack/two {two}\n")).unwrap();
    let o = w.apply_prs("7,8", &[]);
    assert!(
        !o.status.success()
            && all(&o).contains("voided during the run")
            && all(&o).contains("before pointing it at the trunk"),
        "{}",
        all(&o)
    );
    assert!(w.data.join("merge-7.json").exists());
    assert!(!w.data.join("merge-8.json").exists());
    assert_ne!(w.at("stack/two"), two, "8 was pushed before the void");
    assert!(!w.log().iter().any(|l| l.contains("-X PATCH repos/o/r/pulls/8")), "{:?}", w.log());
    assert_eq!(std::fs::read_to_string(w.data.join("pr/8/base")).unwrap().trim(), "stack/one");
}

/// The same class, at `markPullRequestReadyForReview`: a sign voided during the check wait marks
/// nothing ready and merges nothing.
#[test]
fn a_sign_voided_during_the_check_wait_marks_nothing_ready() {
    let w = world();
    let one = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
    w.pr(7, "Shout the second line", "fix/one", "main", true);
    std::fs::write(w.data.join("void-on-checks"), format!("{APPROVAL}  # withdrawn during the check wait\n")).unwrap();
    std::fs::write(w.data.join("void-on-checks-not"), &one).unwrap();
    let o = w.apply_prs("7", &[]);
    assert!(
        !o.status.success()
            && all(&o).contains("voided during the run")
            && all(&o).contains("before marking it ready"),
        "{}",
        all(&o)
    );
    assert_ne!(w.at("fix/one"), one, "7 was pushed before the void");
    assert_eq!(std::fs::read_to_string(w.data.join("pr/7/draft")).unwrap().trim(), "true");
    assert!(w.writes().is_empty(), "{:?}", w.writes());
    assert!(!w.data.join("merge-7.json").exists());
}

/// F1: the record read back after the spend is compared whole, branch included, and the land
/// goes by it: a pins record whose branch changed between the verify and the spend is refused.
#[test]
fn a_pins_record_whose_branch_changed_at_the_spend_is_refused_on_the_read_back() {
    let w = world();
    let (one, _) = two_independent(&w);
    let state = w.dir.join("chitin-state");
    for branch in ["other", "fix/one"] {
        let prs = w.approve_prs(&format!("7@{one}"));
        let id = w.sign();
        std::fs::write(
            state.join("mutate-pins"),
            json!({"v": 1, "sign": id, "state": "approved",
                   "pins": [{"repo": "o/r", "pr": 7, "branch": branch, "head": one}],
                   "expires_at": "2099-01-01T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        let o = apply_under(&w, &id, &prs);
        assert!(
            !o.status.success()
                && all(&o).contains("spent at chitin, but")
                && all(&o).contains("head and branch must all be the same"),
            "{branch}: {}",
            all(&o)
        );
        assert_eq!(
            w.marks()[w.marks().len() - 2..],
            [format!("pins mark {id} running"), format!("pins mark {id} refused")]
        );
        w.sign_again();
    }
    nothing_done(&w);
}

/// F3: under `--approval` a head is the pin, or a commit this run signed. A heads record left in
/// the state directory by an earlier run is not this sign's: a pull request that moved to the
/// commit that record names, after the pins were read, is refused, with nothing signed or merged.
#[test]
fn a_heads_record_from_an_earlier_run_is_not_this_signs() {
    let w = world();
    let (one, _) = two_independent(&w);
    let other = w.branch("fix/three", "main", &[("c.txt", "c\n")], "add c");
    std::fs::create_dir_all(w.state()).unwrap();
    std::fs::write(w.state().join("heads"), format!("7 {one} {other}\n")).unwrap();
    // the two pin reads (before and after the spend) see the pin; every later read, the other
    w.set(7, "moved-after", "2");
    w.set(7, "moved-head", &other);
    let prs = w.approve_prs(&format!("7@{one}"));
    let o = apply_under(&w, &w.sign(), &prs);
    assert!(
        !o.status.success() && all(&o).contains("the head moved since it was queued"),
        "{}",
        all(&o)
    );
    nothing_done(&w);
    assert!(!w.data.join("merge-7.json").exists());
    assert!(w.git(&w.origin, &["ls-tree", "--name-only", "main"]).lines().all(|f| f != "c.txt"));
}

/// F4: `--signer github` writes a scratch branch. Before each write to it (the stale DELETE, the
/// POST of the ref, `createCommitOnBranch`, the cleanup DELETE) a live pin on that branch, by
/// name, at any head, refuses, read fresh each time; so does a sign voided meanwhile. A cleanup
/// refused leaves the branch as it is, and nothing is pushed. The stale DELETE is made only when
/// GitHub shows a scratch branch left behind (here, in the "delete" case), at the head it shows;
/// with none there, nothing is deleted before the POST, and a cleanup whose proof is refused
/// deletes nothing (so the "ref" and "commit" cases count no DELETE).
#[test]
fn signer_github_checks_the_scratch_branch_before_each_write() {
    if !has_jq() {
        return;
    }
    for step in ["start", "delete", "ref", "commit", "void-after-ref"] {
        let w = world();
        let base = w.at("main");
        let one = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
        w.pr(7, "Shout the second line", "fix/one", "main", false);
        let scratch = format!("cake-land/github-sign/7-{}", &base[..12]);
        let pin = json!({"v": 1, "sign": "abcdef01aaaa", "state": "approved",
                         "pins": [{"repo": "o/r", "pr": null, "branch": scratch, "head": "1".repeat(40)}],
                         "expires_at": "2099-01-01T00:00:00Z"})
        .to_string();
        std::fs::create_dir_all(w.dir.join("pins")).unwrap();
        let pin_at = w.dir.join("pins/abcdef01aaaa.json");
        let then = |s: &str, text: &str, to: &Path| {
            std::fs::write(w.data.join(format!("after-{s}")), text).unwrap();
            std::fs::write(w.data.join(format!("after-{s}-to")), to.to_string_lossy().as_bytes()).unwrap();
        };
        if step == "delete" {
            // a scratch branch a killed run left behind, at the trunk's tip
            w.git(&w.origin, &["update-ref", &format!("refs/heads/{scratch}"), &base]);
        }
        match step {
            "start" => std::fs::write(&pin_at, &pin).unwrap(),
            "void-after-ref" => then("ref", &format!("{APPROVAL}  # withdrawn mid-commit\n"), &w.dir.join("void")),
            s => then(s, &pin, &pin_at),
        }
        let o = w.apply_prs("7", &["--signer", "github"]);
        let log = w.log();
        let deletes = log
            .iter()
            .filter(|l| l.contains("DELETE repos/o/r/git/refs/heads/cake-land"))
            .count();
        let posts = log.iter().filter(|l| l.contains("POST repos/o/r/git/refs")).count();
        let made = w.data.join("github-made").exists();
        let left = !w.git(&w.origin, &["for-each-ref", "refs/heads/cake-land"]).is_empty();
        let said = if step == "void-after-ref" {
            "voided during the run"
        } else {
            "is pinned by sign abcdef01aaaa"
        };
        assert!(!o.status.success() && all(&o).contains(said), "{step}: {}", all(&o));
        let want = match step {
            "start" => (0, 0, false, false),
            "delete" => (1, 0, false, false),
            "ref" | "void-after-ref" => (0, 1, false, true),
            _ => (0, 1, true, true),
        };
        assert_eq!((deletes, posts, made, left), want, "{step}: {log:?}");
        assert_eq!(w.at("fix/one"), one, "{step}: nothing pushed");
        assert!(!w.data.join("merge-7.json").exists(), "{step}");
    }
}

/// Seconds since the epoch as `YYYY-MM-DDTHH:MM:SSZ` (civil from days, proleptic Gregorian).
fn utc_at(secs: u64) -> String {
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn utc_at_writes_the_calendar_date() {
    assert_eq!(utc_at(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_at(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(utc_at(4_070_908_800), "2099-01-01T00:00:00Z");
    assert_eq!(utc_at(1_798_761_599), "2026-12-31T23:59:59Z");
}

/// The competing sign the stale-sign table pins with.
const COMPETITOR: &str = "abcdef01bbbb";

/// The six ways a sign goes stale between one write's proof and the next, each made by a hook
/// script at one step of the land: what the script does, and what cake then says.
/// `ref_` is the ref whose commit is the next write's head (read when the hook runs), `branch`
/// the branch the next write is to.
fn stale_hook(w: &World, cond: &str, id: &str, pins: &[(u64, String)], ref_: &str, branch: &str, expires_at: u64) -> (String, &'static str) {
    let record = |state: &str, expires: &str| {
        let f = w.dir.join(format!("stale-record-{cond}.json"));
        std::fs::write(
            &f,
            json!({"v": 1, "sign": id, "state": state, "pins": pins_json(pins), "expires_at": expires})
                .to_string(),
        )
        .unwrap();
        format!("cp '{}' '{}'\n", f.display(), w.dir.join(format!("pins/{id}.json")).display())
    };
    let competitor = |pin_branch: Option<&str>| {
        let branch = match pin_branch {
            Some(b) => format!("\"{b}\""),
            None => "null".to_string(),
        };
        format!(
            "h=$(git -C '{o}' rev-parse '{ref_}')\nprintf '{{\"v\":1,\"sign\":\"{COMPETITOR}\",\"state\":\"approved\",\"pins\":[{{\"repo\":\"o/r\",\"pr\":99,\"branch\":{branch},\"head\":\"%s\"}}],\"expires_at\":\"2099-01-01T00:00:00Z\"}}' \"$h\" > '{pins}/{COMPETITOR}.json'\n",
            o = w.origin.display(),
            pins = w.dir.join("pins").display(),
        )
    };
    match cond {
        "void" => (
            format!("printf '%s  # voided mid-land\\n' '{id}' >> '{}'\n", w.dir.join("void").display()),
            "voided during the run",
        ),
        "withdrawn" => (record("withdrawn", "2099-01-01T00:00:00Z"), "its pins record reads withdrawn"),
        "lapsed" => (record("running", "2020-01-01T00:00:00Z"), "its pins record reads running (expired)"),
        "block-expired" => (
            format!("while [ \"$(date +%s)\" -le {expires_at} ]; do sleep 1; done\n"),
            "its signed block expired at",
        ),
        "branch-pin" => (competitor(Some(branch)), "is pinned by sign abcdef01bbbb"),
        "head-pin" => (competitor(None), "is pinned by sign abcdef01bbbb"),
        _ => unreachable!("{cond}"),
    }
}

/// How long a sign whose block is to expire mid-land is good for: long enough for any land here
/// to reach its hook, which then waits it out.
const SHORT_SIGN: u64 = 45;

/// One land under a sign that goes stale (`cond`) just before one side-effecting call (`site`),
/// with the proof that call takes made after it: refused at that call, with nothing written there.
fn stale_at(site: &str, cond: &str) {
    let w = world();
    let base = w.at("main");
    let scratch = format!("cake-land/github-sign/7-{}", &base[..12]);
    let github = matches!(site, "stale-delete" | "scratch-ref" | "github-commit" | "cleanup");
    // (pull requests, hook, the next write's head ref, its branch, the step cake names)
    let (prs, hook, ref_, branch, step) = match site {
        "push" => ("7", "when-signing", "refs/heads/fix/one".to_string(), "fix/one".to_string(), "before the push"),
        "stale-delete" => ("7", "when-scratch-read", format!("refs/heads/{scratch}"), scratch.clone(), "before deleting a stale scratch branch"),
        "scratch-ref" => ("7", "when-scratch-read", "refs/heads/main".to_string(), scratch.clone(), "before making the scratch branch"),
        "github-commit" => ("7", "when-ref", "refs/heads/main".to_string(), scratch.clone(), "before GitHub makes the commit"),
        "cleanup" => ("7", "when-commit", format!("refs/heads/{scratch}"), scratch.clone(), "before deleting the scratch branch"),
        "repoint" => ("7,8", "when-verify", "refs/heads/stack/two".to_string(), "stack/two".to_string(), "before pointing it at the trunk"),
        "mark-ready" | "merge" => ("7", "when-checks", "refs/heads/fix/one".to_string(), "fix/one".to_string(), if site == "merge" { "before the merge" } else { "before marking it ready" }),
        _ => unreachable!("{site}"),
    };
    let (one, two) = if site == "repoint" {
        w.branch("stack/one", "main", &[("one.txt", "1\n")], "add one");
        let two = w.branch("stack/two", "stack/one", &[("two.txt", "2\n")], "add two");
        w.pr(7, "Add one", "stack/one", "main", false);
        w.pr(8, "Add two", "stack/two", "stack/one", false);
        std::fs::write(w.data.join("when-verify-of"), format!("stack/two {two}\n")).unwrap();
        (String::new(), two)
    } else {
        let one = w.branch("fix/one", "main", &[("a.txt", "one\nTWO\nthree\n")], "shout two");
        w.pr(7, "Shout the second line", "fix/one", "main", site == "mark-ready");
        if hook == "when-checks" {
            std::fs::write(w.data.join("when-checks-not"), &one).unwrap();
        }
        (one, String::new())
    };
    if site == "stale-delete" {
        w.git(&w.origin, &["update-ref", &format!("refs/heads/{scratch}"), &base]);
    }
    // the sign: its block expires 2099, or SHORT_SIGN seconds from now; its record in 2099
    let pins = w.pins_of(prs);
    let id = w.sign();
    let expires_at = if cond == "block-expired" { epoch_now() + SHORT_SIGN } else { 4_070_908_800 };
    w.approval_record(&id, &block(&id, "stacked", &utc_at(expires_at), &pins), "bobby", true, "", 0);
    w.pins_record(&id, "approved", pins_json(&pins), "2099-01-01T00:00:00Z");
    let (script_text, said) = stale_hook(&w, cond, &id, &pins, &ref_, &branch, expires_at);
    std::fs::write(w.data.join(hook), script_text).unwrap();
    let words = pins.iter().map(|(n, h)| format!("{n}@{h}")).collect::<Vec<_>>().join(",");
    let mut c = w.cake();
    w.with_approval(&mut c, &id);
    c.arg("--state").arg(w.state()).args(["--github-repo", "o/r", "--prs", &words, "--apply"]);
    if github {
        c.args(["--signer", "github"]);
    }
    let o = c.output().unwrap();
    let at = format!("{site}, {cond}");
    assert!(!w.data.join(hook).exists(), "{at}: the hook never ran: {}", all(&o));
    assert!(
        !o.status.success() && all(&o).contains(said) && all(&o).contains(step),
        "{at}: {}",
        all(&o)
    );
    let log = w.log();
    let count = |s: &str| log.iter().filter(|l| l.contains(s)).count();
    let deletes = count("DELETE repos/o/r/git/refs/heads/cake-land");
    let posts = count("POST repos/o/r/git/refs");
    let made = w.data.join("github-made").exists();
    let left = !w.git(&w.origin, &["for-each-ref", "refs/heads/cake-land"]).is_empty();
    match site {
        "push" => {
            assert_eq!(w.signatures(), 1, "{at}");
            assert!(all(&o).contains("was not pushed"), "{at}: {}", all(&o));
        }
        "stale-delete" => assert_eq!((deletes, posts, made, left), (0, 0, false, true), "{at}: {log:?}"),
        "scratch-ref" => assert_eq!((deletes, posts, made, left), (0, 0, false, false), "{at}: {log:?}"),
        "github-commit" => assert_eq!((deletes, posts, made, left), (0, 1, false, true), "{at}: {log:?}"),
        "cleanup" => assert_eq!((deletes, posts, made, left), (0, 1, true, true), "{at}: {log:?}"),
        "repoint" => {
            assert!(w.data.join("merge-7.json").exists(), "{at}");
            assert_ne!(w.at("stack/two"), two, "{at}: 8 was pushed before the hook");
            assert_eq!(count("-X PATCH repos/o/r/pulls/8"), 0, "{at}: {log:?}");
            assert_eq!(std::fs::read_to_string(w.data.join("pr/8/base")).unwrap().trim(), "stack/one", "{at}");
            assert!(!w.data.join("merge-8.json").exists(), "{at}");
        }
        "mark-ready" => {
            assert_ne!(w.at("fix/one"), one, "{at}: 7 was pushed before the hook");
            assert_eq!(std::fs::read_to_string(w.data.join("pr/7/draft")).unwrap().trim(), "true", "{at}");
            assert!(w.writes().is_empty(), "{at}: {:?}", w.writes());
        }
        _ => {
            assert_ne!(w.at("fix/one"), one, "{at}: 7 was pushed before the hook");
            assert_eq!(count("-X PUT"), 0, "{at}: {log:?}");
        }
    }
    if site != "repoint" {
        assert!(!w.data.join("merge-7.json").exists(), "{at}");
    }
    if site == "push" || github {
        assert_eq!(w.at("fix/one"), one, "{at}: nothing pushed");
        assert!(w.writes().iter().all(|l| l.contains("graphql")), "{at}: {:?}", w.writes());
    }
}

/// Codex's class "a write after the approval went stale", whole: every side-effecting call of a
/// land under `--approval` takes a proof made just before it (crates/cake/src/land_prs.rs, `mod
/// proof`), so each of the six ways a sign goes stale, coming just before each call, refuses that
/// call and writes nothing there: the void list names the sign; its pins record is withdrawn;
/// its pins record has lapsed; its SIGNED block's `expires` has passed while the record has not;
/// another live sign pins the branch; another live sign pins the head alone (no branch). The
/// calls: the push of the signed commit; with `--signer github`, the stale scratch DELETE, the
/// scratch ref's POST, `createCommitOnBranch` and the cleanup DELETE; the PATCH that points a
/// pull request at the trunk; `markPullRequestReadyForReview`; the PUT merge.
#[test]
fn every_write_refuses_a_sign_gone_stale_just_before_it() {
    let jq = has_jq();
    let sites: Vec<&str> = ["push", "stale-delete", "scratch-ref", "github-commit", "cleanup", "repoint", "mark-ready", "merge"]
        .into_iter()
        .filter(|s| jq || !matches!(*s, "stale-delete" | "scratch-ref" | "github-commit" | "cleanup"))
        .collect();
    // the expiring sign waits SHORT_SIGN seconds, so the sites run side by side, that one first
    let failed: Vec<String> = sites
        .into_iter()
        .map(|site| {
            std::thread::spawn(move || {
                for cond in ["block-expired", "void", "withdrawn", "lapsed", "branch-pin", "head-pin"] {
                    stale_at(site, cond);
                }
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|t| t.join().err())
        .map(|e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default()
        })
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n----\n"));
}

/// F2 (Codex: the second lock check, right before the push, could be removed with no test
/// failing): a lock another sign takes on the branch, or on the head alone, while the signer
/// waits refuses the push. With the check removed the push would go: the first check, before the
/// signature, saw no pin.
#[test]
fn a_lock_taken_while_the_signer_waits_refuses_the_push() {
    for cond in ["branch-pin", "head-pin"] {
        stale_at("push", cond);
    }
}

/// (d): under `--approval` no head read from a file chooses a merge base. A heads record and a
/// `--heads-from` file that name a commit inside the pull request (`c1`) as another pull
/// request's original head would make it the base, and leave c1's change out of the commit
/// signed; here both are passed over, so the commit carries the whole change.
#[test]
fn file_heads_choose_no_base_under_a_sign() {
    let w = world();
    let c1 = w.branch("fix/two", "main", &[("one.txt", "1\n")], "add one");
    w.branch("fix/two", "fix/two", &[("two.txt", "2\n")], "add two");
    w.pr(8, "Add one and two", "fix/two", "main", false);
    std::fs::create_dir_all(w.state()).unwrap();
    std::fs::write(w.state().join("heads"), format!("7 {c1} {c1}\n")).unwrap();
    let from = w.dir.join("landed-heads");
    std::fs::write(&from, format!("7 {c1}\n")).unwrap();
    let o = w.apply_prs("8", &["--heads-from", &from.to_string_lossy()]);
    assert!(o.status.success(), "{}", all(&o));
    assert!(all(&o).contains("--heads-from is ignored under --approval"), "{}", all(&o));
    let files = w.git(&w.origin, &["ls-tree", "--name-only", "main"]);
    assert!(files.lines().any(|f| f == "one.txt"), "{files}");
    assert!(files.lines().any(|f| f == "two.txt"), "{files}");
    assert_eq!(w.signatures(), 1);
}

/// (e) ABA: a land pushes and stops; the branch is put back at the pin, chitin's consume marker
/// deleted and the pins record put back `approved`. Every chitin-side check passes again, and
/// the pin holds again on GitHub; cake's own ledger of spent signed texts refuses, with nothing
/// signed.
#[test]
fn a_signed_text_cake_spent_is_never_spent_again() {
    let w = world();
    let (one, _) = two_independent(&w);
    let prs = w.approve_prs("7");
    std::fs::write(w.data.join("checks.json"), checks(&[(1, "test", "completed", Some("failure"))])).unwrap();
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(!o.status.success(), "{}", all(&o));
    assert_eq!(w.signatures(), 1);
    assert_ne!(w.at("fix/one"), one);

    w.git(&w.origin, &["update-ref", "refs/heads/fix/one", &one]);
    std::fs::remove_dir_all(w.instance(APPROVAL)).unwrap();
    w.pins_record(APPROVAL, "approved", pins_json(&[(7, one.clone())]), "2099-01-01T00:00:00Z");
    let o = apply_under(&w, APPROVAL, &prs);
    assert!(
        !o.status.success() && all(&o).contains("cake's spent ledger") && all(&o).contains("a signed text is spent once"),
        "{}",
        all(&o)
    );
    assert_eq!(w.signatures(), 1);
    assert_eq!(w.at("fix/one"), one);
    assert!(!w.data.join("merge-7.json").exists());
    assert_eq!(w.marks().last().unwrap(), &format!("pins mark {APPROVAL} refused"));
}
