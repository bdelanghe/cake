#!/usr/bin/env bash
# The design gate: cake's pages take their colours, sizes, times and turns from design/tokens.json.
# Fails when a drawn file holds a value the tokens should own:
#   - any colour literal (#hex, rgb(), hsl()) in the files below;
#   - any length, angle or time literal (px rem em vw vh svh dvh deg turn rad s ms) in ui.css
#     that design/literals-allowed.txt does not list, with how many times and why.
# Percentages are proportions (keyframe stops, layout shares) and are not gated.
# Static and fast: grep and awk only, so it runs in the `test` merge gate.
set -euo pipefail
cd "$(dirname "$0")/.."

css=crates/cake/src/ui.css
drawn=("$css" crates/cake/src/ui/art.rs)
allow=design/literals-allowed.txt
fail=0

if grep -nE '#[0-9a-fA-F]{3,8}\b|\b(rgba?|hsla?)\(' "${drawn[@]}"; then
  echo "::error::colour literals above: use a token (var(--name)) from design/tokens.json"
  fail=1
fi

found=$(grep -v '^ *$' "$css" \
  | grep -oE '(^|[^a-zA-Z0-9_.-])-?([0-9]+\.?[0-9]*|\.[0-9]+)(px|rem|em|vw|vh|svh|dvh|lvh|deg|turn|rad|ms|s)\b' \
  | sed -E 's/^[^-.0-9]//' | sort | uniq -c | awk '{print $2, $1}')

# allowed: "<value> <count> <reason...>", # comments and blank lines skipped
if ! awk -v allowfile="$allow" '
  BEGIN {
    while ((getline line < allowfile) > 0) {
      if (line ~ /^[ \t]*(#|$)/) continue
      split(line, f, /[ \t]+/); want[f[1]] = f[2]
    }
  }
  { seen[$1] = $2
    if (!($1 in want)) { printf "::error::%s appears %d time(s) in ui.css: use a token, or list it with a reason in %s\n", $1, $2, allowfile; bad = 1 }
    else if (want[$1] != $2) { printf "::error::%s appears %d time(s) in ui.css, %s allows %d\n", $1, $2, allowfile, want[$1]; bad = 1 } }
  END {
    for (v in want) if (!(v in seen)) { printf "::error::%s is allowed in %s but ui.css no longer uses it: drop the line\n", v, allowfile; bad = 1 }
    exit bad
  }' <<<"$found"; then
  fail=1
fi

[ "$fail" = 0 ] && echo "design literals: ok ($(wc -l <<<"$found" | tr -d ' ') allowed values in ui.css, no colour literals)"
exit "$fail"
