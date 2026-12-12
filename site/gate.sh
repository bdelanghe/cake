#!/usr/bin/env bash
# The privacy gate for the public site: fails if any text file under DIR holds a string that must
# never be published. A scan of what ships, not a review of what was meant to ship.
#
#   site/gate.sh DIR             the demo (made-up data): no tailnet address, no private owner or
#                                tool, no machine path, no name, no email address at all
#   site/gate.sh --live DIR      the real bdelanghe/cake: no tailnet address, no owner but bdelanghe,
#                                no repo but bdelanghe/cake, no email, no machine path, and no link
#                                to a host but github.com (and cake.place and the SVG namespace)
#   site/gate.sh --self-test     prove both modes fail on a planted string and pass on clean text
#
# A match is a build failure, never a warning. Extend the lists when something new must never ship;
# add a host to ALLOWED_HOSTS only when a page should really link to it.
set -euo pipefail

# --- the demo: made-up data, so even the names of the real owners and tools are out -------------
PRIVATE='ts\.net|tail556f5b|tailscale|empathic|bounded-systems|planar|chitin|changeling|/Users/|/home/|/var/folders|/tmp/|delanghe|bobby|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'

scan_demo() {
  # -r recurse, -I skip binary files (the PNG assets), -i any case, -E regex, -o only the match
  # (the pages are one long line each, so a whole line would bury the match)
  if grep -rIioE -- "$PRIVATE" "$1"; then
    echo "gate: the matches above (file:match) must not be published" >&2
    return 1
  fi
}

# --- the live shop: the repo's own words (its name, its code's words) are public, other things are not
LIVE_PRIVATE='ts\.net|tail[0-9a-f]{6}\b|tailscale|empathic|bounded-systems|planar|/Users/|/home/|/var/folders|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'
ALLOWED_HOSTS='github.com cake.place www.cake.place www.w3.org'

scan_live() {
  local bad=0 m h ok
  if grep -rIioE -- "$LIVE_PRIVATE" "$1"; then bad=1; fi
  # another repo of bdelanghe, or of any owner the shop could name: only bdelanghe/cake may appear
  while read -r m; do
    m=${m#*:}; m=${m%[.-]}
    if [ "$m" != "bdelanghe/cake" ]; then echo "other repo: $m"; bad=1; fi
  done < <(grep -rIioE -- '(bdelanghe|empathic|bounded-systems)/[A-Za-z0-9._-]+' "$1" | sort -u || true)
  # a link to any host that is not allowed
  while read -r m; do
    h=${m#*://}; h=${h%%[/:?#\"]*}; ok=0
    for a in $ALLOWED_HOSTS; do if [ "$h" = "$a" ]; then ok=1; fi; done
    if [ "$ok" = 0 ]; then echo "link to a host that is not allowed: $h"; bad=1; fi
  done < <(grep -rIohE -- 'https?://[A-Za-z0-9._-]+' "$1" | sort -u || true)
  if [ "$bad" != 0 ]; then
    echo "gate (live): the matches above must not be published" >&2
    return 1
  fi
}

if [ "${1:-}" = "--self-test" ]; then
  t=$(mktemp -d "${TMPDIR:-/tmp}/cake-gate.XXXXXX")
  trap 'rm -rf "$t"' EXIT
  printf '<p>a clean cake page</p>\n' > "$t/clean.html"
  scan_demo "$t" > /dev/null || { echo "self-test: the demo gate failed on clean text" >&2; exit 1; }
  # the live gate accepts the repo's own words and its github.com link
  scan_live "$t" > /dev/null || { echo "self-test: the live gate failed on clean text" >&2; exit 1; }
  # the tailnet domain is spelled in two parts, so this file does not name a tailnet host itself
  # (crates/cake/tests/no_private_hosts.rs)
  tailnet="ts.""net"
  for bad in "https://host.example.${tailnet}/x" 'empathic/repo' '/Users/someone/work' 'a@b.example' 'Chitin'; do
    printf '<p>%s</p>\n' "$bad" > "$t/bad.html"
    case $bad in Chitin) ;; *) if scan_live "$t" > /dev/null 2>&1; then echo "self-test: the live gate passed '$bad'" >&2; exit 1; fi ;; esac
    if scan_demo "$t" > /dev/null 2>&1; then echo "self-test: the demo gate passed '$bad'" >&2; exit 1; fi
  done
  for bad in 'bdelanghe/home' 'bounded-systems/desk' 'https://example.org/x' "https://tail1a2b3c.${tailnet}"; do
    printf '<p>%s</p>\n' "$bad" > "$t/bad.html"
    if scan_live "$t" > /dev/null 2>&1; then echo "self-test: the live gate passed '$bad'" >&2; exit 1; fi
  done
  # the live gate accepts the repo's own name and its github.com link (the demo gate would not)
  rm -f "$t/bad.html"
  printf '<p>bdelanghe/cake. <a href="https://github.com/bdelanghe/cake/compare/main...wip/x">diff</a></p>\n' > "$t/ok.html"
  scan_live "$t" > /dev/null || { echo "self-test: the live gate failed on the repo's own name and link" >&2; exit 1; }
  echo "gate self-test passed"
  exit 0
fi

mode=demo
if [ "${1:-}" = "--live" ]; then mode=live; shift; fi
dir=${1:?usage: site/gate.sh [--live] DIR | --self-test}
[ -d "$dir" ] || { echo "gate: $dir is not a directory" >&2; exit 1; }
if [ "$mode" = live ]; then scan_live "$dir"; else scan_demo "$dir"; fi
echo "gate ($mode): nothing private in $dir"
