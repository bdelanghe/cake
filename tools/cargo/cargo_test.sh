#!/usr/bin/env bash
# One `cargo test --offline --locked <args>` of cake's workspace, run as a Bazel test (tools/cargo/BUILD.bazel).
# $1 is the toolchain's ROOT file and $2 the vendored crates' ROOT file, both runfiles paths; the rest goes
# to cargo. The working directory is the runfiles root, which holds the workspace's sources. They are copied
# so cargo and the tests can write beside them, as in a checkout.
set -euo pipefail
tc="$PWD/$(dirname "$1")/sysroot"
vendor="$PWD/$(dirname "$2")/vendor"
shift 2

src="$TEST_TMPDIR/src"
mkdir -p "$src"
for f in * .[!.]*; do
  [ -e "$f" ] || continue
  case "$f" in external | bazel-* | _repo_mapping | MANIFEST) continue ;; esac
  cp -RL "$f" "$src/"
done

export HOME="$TEST_TMPDIR/home" CARGO_HOME="$TEST_TMPDIR/cargo-home" CARGO_TARGET_DIR="$TEST_TMPDIR/target"
mkdir -p "$HOME" "$CARGO_HOME"
cat >"$CARGO_HOME/config.toml" <<EOF
[source.crates-io]
replace-with = "vendored"
[source.vendored]
directory = "$vendor"
[net]
offline = true
EOF
# The tests make their own commits (CI sets the same identity).
git config --global user.name cake-test
git config --global user.email cake-test@localhost
git config --global init.defaultBranch main

export PATH="$tc/bin:/usr/local/bin:/usr/bin:/bin" TMPDIR="$TEST_TMPDIR"
cd "$src"
exec cargo test --offline --locked "$@"
