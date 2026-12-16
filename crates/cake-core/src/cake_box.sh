# The cake-box side of `cake box run|status|stop`. Cake sends this file, unchanged, to `bash -s` on the box over
# stdin, so no quoting reaches the remote shell and nothing needs to be installed there. The only words after it
# are the Operation, a checked job name and, for prepare, a full commit SHA (crates/cake-core/src/cake_box.rs).
# Planar's `session` is not a program on the box: cake starts and ends the job's session in ssh steps of their own.
set -u
op=$1
name=$2
bare=$HOME/clax.git
out=$HOME/out
log=$out/$name.log
rc=$out/$name.rc
pid=$out/$name.pid
tree=$out/$name.tree

running() {
  [ -e "$pid" ] && kill -0 "$(cat "$pid")" 2>/dev/null
}

finish() {
  [ -e "$rc" ] || { echo "$1" >"$rc.new" && mv "$rc.new" "$rc"; }
}

case $op in
prepare)
  sha=$3
  mkdir -p "$out" || exit 1
  if ! git --git-dir="$bare" cat-file -e "$sha^{commit}" </dev/null 2>/dev/null; then
    echo "commit $sha is not in $bare: cake box push it first" >&2
    exit 1
  fi
  # noclobber claims the log, so a second run under the same name is refused even while the first one is running
  if ! (set -C && : >"$log") 2>/dev/null; then
    echo "cake-box job $name already exists: use a fresh name" >&2
    exit 1
  fi
  # the job the session runs as `bash <name>.job <name> <sha>`
  cat >"$out/$name.job" <<'JOB'
set -u
name=$1 sha=$2
bare=$HOME/clax.git out=$HOME/out
tree=$out/$name.tree
echo $$ >"$out/$name.pid"
exec >>"$out/$name.log" 2>&1 </dev/null
step() {
  echo "\$ $*"
  "$@"
}
echo "clax-check on $sha"
code=0
mkdir -p "$tree" && git --git-dir="$bare" archive "$sha" | tar -x -C "$tree" || code=1
if [ "$code" = 0 ]; then
  cd "$tree" || exit 1
  # one target folder for every job, so a new job builds incrementally instead of filling the disk again
  export CARGO_TARGET_DIR=$out/clax-target
  step node --test crates/clax-worker/deploy-lib.test.mjs crates/clax-worker/test-deploy-config.mjs &&
    step cargo check --locked &&
    step cargo test --locked -p clax-server --test api_clax_admin_payments
  code=$?
  cd "$out" || exit 1
fi
rm -rf "$tree"
[ -e "$out/$name.rc" ] || { echo "$code" >"$out/$name.rc.new" && mv "$out/$name.rc.new" "$out/$name.rc"; }
JOB
  ;;
status)
  if [ ! -e "$log" ]; then
    echo "no cake-box job $name" >&2
    exit 1
  fi
  if [ -e "$rc" ]; then
    echo "$name: exit $(cat "$rc")"
  elif running; then
    echo "$name: running"
  else
    echo "$name: not running and no exit code recorded"
  fi
  tail -n 40 "$log"
  ;;
stop)
  if [ ! -e "$log" ]; then
    echo "no cake-box job $name" >&2
    exit 1
  fi
  if [ -e "$rc" ]; then
    echo "$name: already finished with exit $(cat "$rc")"
    exit 0
  fi
  # the job first, then its children: a job whose child died first would record that exit itself. Cake ends the
  # session in the step after this one, which takes whatever is left in it.
  if running; then
    job=$(cat "$pid")
    kids=$(pgrep -P "$job")
    kill -TERM "$job" 2>/dev/null
    [ -z "$kids" ] || kill -TERM $kids 2>/dev/null
  fi
  echo "stopped by cake box stop" >>"$log"
  rm -rf "$tree"
  finish 143
  echo "$name: stopped"
  ;;
*)
  echo "unknown cake-box Operation $op" >&2
  exit 2
  ;;
esac
