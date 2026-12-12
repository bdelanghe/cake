#!/usr/bin/env bash
# Runs `cake serve ui` on loopback over a targets file and saves every page and asset it links to,
# where a static host serves them. Used by site/build.sh (made-up bakery) and site/build-live.sh
# (the real bdelanghe/cake).
#
#   site/crawl.sh CAKE_BINARY TARGETS_TOML OUT_DIR FLAG       FLAG is --demo or --public
#
# A static host ignores a query string, so a link with one is saved under a path of its own and the
# links in the saved pages are rewritten to match: `/t/0?page=2` becomes `/t/0/page-2` and
# `/?baker=x` becomes `/`. Only `baker` and `page` are known; any other query is a failure.
set -euo pipefail

cake=${1:?usage: site/crawl.sh CAKE_BINARY TARGETS_TOML OUT_DIR FLAG}
targets=${2:?}
out=${3:?}
flag=${4:?--demo or --public}
cake=$(cd "$(dirname "$cake")" && pwd)/$(basename "$cake")

work=$(mktemp -d "${TMPDIR:-/tmp}/cake-crawl.XXXXXX")
pid=
cleanup() {
  if [ -n "$pid" ]; then kill "$pid" 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

"$cake" serve ui --targets "$targets" --listen 127.0.0.1:0 "$flag" > "$work/server.log" 2> "$work/server.err" &
pid=$!
addr=
for _ in $(seq 1 100); do
  addr=$(grep -o 'http://127\.0\.0\.1:[0-9]*' "$work/server.log" 2>/dev/null | head -n 1 || true)
  if [ -n "$addr" ]; then break; fi
  sleep 0.1
done
[ -n "$addr" ] || { echo "the server did not start:" >&2; cat "$work/server.err" >&2; exit 1; }

# an HTML-escaped link as a URL (&amp; -> &). The quotes keep bash 5.2 from reading the & in the
# replacement as "the matched text".
unamp() { local s=$1; printf '%s' "${s//&amp;/"&"}"; }

# the static path of a link: query dropped, `page=N` (N > 1) becomes a path segment
norm() {
  local l p q page= kv
  l=$(unamp "$1")
  l=${l%%#*}
  p=${l%%\?*}
  q=
  if [ "$l" != "$p" ]; then q=${l#*\?}; fi
  [ -n "$p" ] || p=/
  for kv in ${q//&/ }; do
    case $kv in
      page=*) page=${kv#page=} ;;
      baker=*) : ;;
      *) echo "a link with a query this crawl does not know ($1)" >&2; return 1 ;;
    esac
  done
  if [ -n "$page" ] && [ "$page" != 1 ]; then p=${p%/}/page-$page; fi
  printf '%s' "$p"
}

rm -rf "$out"
mkdir -p "$out"
: > "$work/done"      # static paths already saved
: > "$work/maps"      # html-form link TAB static path, where they differ
printf '/\n' > "$work/todo"
while [ -s "$work/todo" ]; do
  raw=$(head -n 1 "$work/todo")
  tail -n +2 "$work/todo" > "$work/todo.next" && mv "$work/todo.next" "$work/todo"
  path=$(norm "$raw")
  if grep -Fxq -- "$path" "$work/done"; then continue; fi
  printf '%s\n' "$path" >> "$work/done"

  case $path in
    */*.*) dest=$out$path ;;            # an asset: it has an extension
    /) dest=$out/index.html ;;
    *) dest=$out$path/index.html ;;     # a page: /t/0 is /t/0/index.html
  esac
  mkdir -p "$(dirname "$dest")"
  # a page is built in seconds; one that takes minutes is stuck, and the build says which and why
  # instead of waiting for the job's own time limit with nothing in the log
  echo "crawl: $raw" >&2
  curl -fsS --max-time "${CAKE_CRAWL_PAGE_SECONDS:-120}" "$addr$raw" -o "$dest" || {
    echo "not served: $raw" >&2
    # only what the server itself started: this log is public, and other processes are not ours to print
    echo "what the server is waiting on:" >&2
    ps -A -o pid,ppid,etime,args | awk -v p="$pid" '$2 == p' | cut -c1-600 >&2 || true
    echo "the server's stderr:" >&2
    tail -n 40 "$work/server.err" >&2 || true
    exit 1
  }

  case $dest in
    *.html)
      # a file, not a pipe, so `exit` ends this script and not a subshell
      { grep -oE '(href|src)="/[^"]*"' "$dest" || true; } | cut -d'"' -f2 > "$work/links"
      while read -r link; do
        case $link in //*) continue ;; esac
        n=$(norm "$link") || exit 1
        unamp "$link" >> "$work/todo"; echo >> "$work/todo"
        if [ "$n" != "$link" ]; then printf '%s\t%s\n' "$link" "$n" >> "$work/maps"; fi
      done < "$work/links"
      ;;
  esac
done

# rewrite the saved pages' links to the static paths (a literal replace; no regex in a link)
if [ -s "$work/maps" ]; then
  sort -u "$work/maps" > "$work/maps.u"
  find "$out" -name '*.html' | while read -r f; do
    cp "$f" "$work/page"
    while IFS=$'\t' read -r from to; do
      awk -v from="=\"$from\"" -v to="=\"$to\"" '{
        s = $0; o = ""
        while ((i = index(s, from)) > 0) { o = o substr(s, 1, i - 1) to; s = substr(s, i + length(from)) }
        print o s
      }' "$work/page" > "$work/page.new" && mv "$work/page.new" "$work/page"
    done < "$work/maps.u"
    cp "$work/page" "$f"
  done
fi

n=$(wc -l < "$work/done" | tr -d ' ')
echo "saved $n files into $out"
