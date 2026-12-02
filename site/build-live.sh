#!/usr/bin/env bash
# Builds the PUBLIC shop: the real bdelanghe/cake, and nothing else, as static files.
#
#   GH_TOKEN=... site/build-live.sh CAKE_BINARY OUT_DIR
#
# Run it in a full checkout of bdelanghe/cake (fetch-depth 0). GH_TOKEN is read-only: in CI it is the
# workflow's own GITHUB_TOKEN with `contents: read` and `pull-requests: read`, which can see this one
# repo and no other. The shop snapshot is made with `cake shop --repo bdelanghe/cake`, which never
# lists the owner's other repos and never asks `/user`; the snapshot is checked below to hold that
# one public repo. Links on the pages go to github.com (`serve ui --public`). `site/gate.sh --live
# OUT_DIR` then fails the build if any other owner, repo or tailnet host shows up.
set -euo pipefail

cake=${1:?usage: site/build-live.sh CAKE_BINARY OUT_DIR}
out=${2:?usage: site/build-live.sh CAKE_BINARY OUT_DIR}
cake=$(cd "$(dirname "$cake")" && pwd)/$(basename "$cake")
here=$(cd "$(dirname "$0")" && pwd)
repo=bdelanghe/cake
branch=wip/bdelanghe
: "${GH_TOKEN:?GH_TOKEN (read-only) is needed}"
command -v jq > /dev/null || { echo "jq is needed" >&2; exit 1; }

work=$(mktemp -d "${TMPDIR:-/tmp}/cake-live.XXXXXX")
trap 'rm -rf "$work"' EXIT

# the wip branch as a local branch (the shop's target is a clone and a branch), and its live plan
git fetch --quiet origin "+refs/heads/$branch:refs/remotes/origin/$branch" "+refs/heads/main:refs/remotes/origin/main"
git branch -f "$branch" "origin/$branch"
dir=$work/cake-live
mkdir -p "$dir"
git show "origin/$branch:cake/live/pr.toml" > "$dir/plan.toml"

# what GitHub holds now (the open PRs and stacks), for the drift sentence on each page. The stacks
# read may be refused to a read-only token: then the pages say there is no snapshot, and that is fine.
"$cake" fetch --github-repo "$repo" --base origin/main --wip "$branch" --plan "$dir/plan.toml" \
  --out "$dir/github.pulls.json" --stacks "$dir/github.stacks.json" \
  || echo "warning: the GitHub snapshot was not written; pages will say drift is unknown" >&2

# the shop snapshot: this one repo, and it must be public
"$cake" shop --repo "$repo" --as bdelanghe --branch "$branch" --out "$work/shop-bdelanghe.json"
jq -e --arg n "$(basename "$repo")" '(.repos | length) == 1 and .repos[0].repo == $n and .repos[0].private == false' \
  "$work/shop-bdelanghe.json" > /dev/null \
  || { echo "the snapshot is not exactly one public repo, $repo" >&2; exit 1; }

printf '[[wip]]\nrepo = "%s"\nclone = "%s"\nbranch = "%s"\ndir = "%s"\n' \
  "$repo" "$(pwd)" "$branch" "$dir" > "$work/targets.toml"

"$here/crawl.sh" "$cake" "$work/targets.toml" "$out" --public
