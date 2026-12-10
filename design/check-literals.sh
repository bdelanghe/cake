#!/usr/bin/env bash
# The design gate: cake's pages take their colours, sizes, times and turns from design/tokens.json.
# Fails when a drawn file holds a value the tokens should own:
#   - any colour literal (#hex, rgb(), hsl(), oklch() and kin, or a named colour in a CSS colour
#     property) in the files below;
#   - any length, angle or time literal (px rem em ch vw svh vmin deg turn s ms and kin) in ui.css
#     that design/literals-allowed.txt does not list, with how many times and why.
# Comments are ignored. Percentages and fr are proportions (keyframe stops, layout shares) and are
# not gated. Static and fast: bash, perl, grep and awk only, so it runs in the `test` merge gate.
set -euo pipefail
cd "$(dirname "$0")/.."

css=crates/cake/src/ui.css
drawn=("$css" crates/cake/src/ui/art.rs)
allow=design/literals-allowed.txt
fail=0

# a file's text with /* */ and // comments blanked, line numbers kept, each line as "file:line:text"
code() {
  perl -0777 -ne '
    s{/\*.*?\*/}{ (my $c = $&) =~ tr/\n//cd; $c }gse;
    s{(^|[ \t])//[^\n]*}{$1}gm;
    my $n = 0; print map { $n++; "$ARGV:$n:$_\n" } split /\n/, $_, -1;
  ' "$1"
}

hex='#([0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b'
funcs='\b(rgba?|hsla?|hwb|lab|lch|oklab|oklch|color-mix|color)\('
named='(color|background|background-color|fill|stroke|border|border-[a-z-]+|outline|outline-color|text-shadow|box-shadow|caret-color|accent-color|text-decoration-color)[ \t]*:[^;}]*\b(white|black|red|green|blue|yellow|orange|pink|purple|gray|grey|silver|gold|navy|teal|maroon)\b'
# a hex colour follows a value boundary (`:`, `=`, `"`, `,`, space), never `(`: url(#fade) is an id
colours=$( { for f in "${drawn[@]}"; do code "$f"; done; } \
  | grep -E "^[^:]+:[0-9]+:.*(([:=\"', ]|^)$hex|$funcs)" || true)
named_hits=$(code "$css" | grep -iE "$named" || true)
colours=$(printf "%s\n%s" "$colours" "$named_hits" | grep . || true)
if [ -n "$colours" ]; then
  printf '%s\n' "$colours"
  echo "::error::colour literals above: use a token (var(--name)) from design/tokens.json"
  fail=1
fi

units='px|rem|em|ex|ch|lh|vw|vh|svw|svh|dvw|dvh|lvw|lvh|vmin|vmax|cqw|cqh|cqi|cqb|deg|grad|rad|turn|ms|s'
found=$(code "$css" | cut -d: -f3- \
  | { grep -oiE "(^|[^a-zA-Z0-9_.-])-?([0-9]+\.?[0-9]*|\.[0-9]+)(e-?[0-9]+)?($units)\b" || true; } \
  | sed -E 's/^[^-.0-9]//' | tr 'A-Z' 'a-z' | sort | uniq -c | awk '{print $2, $1}')

# allowed: "<value> <count> <reason...>", # comments and blank lines skipped
if ! awk -v allowfile="$allow" '
  BEGIN {
    while ((getline line < allowfile) > 0) {
      if (line ~ /^[ \t]*(#|$)/) continue
      split(line, f, /[ \t]+/)
      if (f[1] in want) { printf "::error::%s is listed twice in %s\n", f[1], allowfile; bad = 1 }
      want[f[1]] = f[2]
    }
  }
  NF { seen[$1] = $2
    if (!($1 in want)) { printf "::error::%s appears %d time(s) in ui.css: use a token, or list it with a reason in %s\n", $1, $2, allowfile; bad = 1 }
    else if (want[$1] != $2) { printf "::error::%s appears %d time(s) in ui.css, %s allows %d\n", $1, $2, allowfile, want[$1]; bad = 1 } }
  END {
    for (v in want) if (!(v in seen)) { printf "::error::%s is allowed in %s but ui.css no longer uses it: drop the line\n", v, allowfile; bad = 1 }
    exit bad
  }' <<<"$found"; then
  fail=1
fi

if [ "$fail" = 0 ]; then
  echo "design literals: ok ($(grep -c . <<<"$found" || true) allowed values in ui.css, no colour literals)"
fi
exit "$fail"
