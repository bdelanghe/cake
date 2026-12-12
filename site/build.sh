#!/usr/bin/env bash
# Builds a DEMO shop, made-up data only, as static files (tests, Storybook, a look at the shape).
# The public site is built by site/build-live.sh from the real bdelanghe/cake.
#
#   site/build.sh CAKE_BINARY OUT_DIR
#
# It makes a made-up bakery in a temp directory (one git repo with a one-commit wip, a plan cut by
# `cake plan`, and a shop snapshot written by hand), runs `cake serve ui --demo` on loopback over it
# (site/crawl.sh) and saves every page and asset the server links to under OUT_DIR. It reads nothing
# of the machine's real targets or snapshots, and calls no GitHub. `site/gate.sh OUT_DIR` checks it.
set -euo pipefail

cake=${1:?usage: site/build.sh CAKE_BINARY OUT_DIR}
out=${2:?usage: site/build.sh CAKE_BINARY OUT_DIR}
cake=$(cd "$(dirname "$cake")" && pwd)/$(basename "$cake")

work=$(mktemp -d "${TMPDIR:-/tmp}/cake-site.XXXXXX")
trap 'rm -rf "$work"' EXIT

# --- the made-up bakery: one repo, one base commit, one wip commit ------------------------------
export GIT_AUTHOR_NAME="Demo Baker" GIT_AUTHOR_EMAIL="baker@bakery.invalid"
export GIT_COMMITTER_NAME="Demo Baker" GIT_COMMITTER_EMAIL="baker@bakery.invalid"
export GIT_AUTHOR_DATE="2026-01-05T09:00:00Z" GIT_COMMITTER_DATE="2026-01-05T09:00:00Z"
repo=$work/sprinkles
git init -q -b main "$repo"
git -C "$repo" config commit.gpgsign false
mkdir -p "$repo/crates/core" "$repo/docs"
printf 'a sprinkle counter\n' > "$repo/README.md"
printf 'pub fn count() -> u32 { 0 }\n' > "$repo/crates/core/lib.rs"
git -C "$repo" add -A
git -C "$repo" commit -q -m "base"
git -C "$repo" checkout -q -b wip/baker
printf 'pub fn count() -> u32 { 100 }\npub fn rainbow() -> bool { true }\n' > "$repo/crates/core/lib.rs"
mkdir -p "$repo/crates/shop" "$repo/assets"
printf 'pub fn open() {}\n' > "$repo/crates/shop/lib.rs"
printf 'Rainbow sprinkles, two flavours.\n' > "$repo/docs/menu.md"
printf 'a sprinkle counter, now with rainbows\n' > "$repo/README.md"
printf 'sprinkle\n' > "$repo/assets/sprinkle.txt"
git -C "$repo" add -A
GIT_AUTHOR_DATE="2026-01-06T09:00:00Z" GIT_COMMITTER_DATE="2026-01-06T09:00:00Z" \
  git -C "$repo" commit -q -m "wip: rainbow sprinkles"

dir=$work/cake-sprinkles
mkdir -p "$dir"
(cd "$repo" && "$cake" plan --base main --wip HEAD > "$dir/plan.toml")
(cd "$repo" && "$cake" ice --base main --wip HEAD --plan "$dir/plan.toml" --lock "$dir/cake.lock" > /dev/null)

printf '[[wip]]\nrepo = "bakery/sprinkles"\nclone = "%s"\nbranch = "wip/baker"\ndir = "%s"\n' \
  "$repo" "$dir" > "$work/targets.toml"

# the shop snapshot `cake shop --out` would write: three repos (a screen's worth), made up, and one
# thing that needs attention (frosting is behind), so /attention is one screen with no rotary
cat > "$work/shop-bakery.json" <<'JSON'
{
  "owner": "bakery",
  "branch": "wip/baker",
  "observed": "2026-01-07",
  "observed_at": "2026-01-07T08:00:00Z",
  "repos": [
    {"repo": "sprinkles", "default_branch": "main", "ahead_by": 1, "behind_by": 0, "status": "ahead",
     "last_commit": "2026-01-06T09:00:00Z", "prs_ready": 0, "prs_draft": 0, "private": false,
     "description": "a sprinkle counter", "language": "Rust", "pushed_at": "2026-01-06T09:00:00Z",
     "plan_slices": 3, "other_wips": [], "other_wips_more": false},
    {"repo": "frosting", "default_branch": "main", "ahead_by": 2, "behind_by": 3, "status": "diverged",
     "last_commit": "2026-01-04T09:00:00Z", "prs_ready": 0, "prs_draft": 0, "private": false,
     "description": "a frosting calculator", "language": "Rust", "pushed_at": "2026-01-04T09:00:00Z",
     "plan_slices": 2, "other_wips": [], "other_wips_more": false},
    {"repo": "whisk", "default_branch": "main", "ahead_by": 1, "behind_by": 0, "status": "ahead",
     "last_commit": "2026-01-03T09:00:00Z", "prs_ready": 0, "prs_draft": 0, "private": false,
     "description": "a whisk speed dial", "language": "Rust", "pushed_at": "2026-01-03T09:00:00Z",
     "plan_slices": 1, "other_wips": [], "other_wips_more": false}
  ]
}
JSON

# --- the crawl: serve ui --demo on loopback over it, every page saved ---------------------------
"$(dirname "$0")/crawl.sh" "$cake" "$work/targets.toml" "$out" --demo
