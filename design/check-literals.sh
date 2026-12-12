#!/usr/bin/env bash
# The design gate: cake's pages take their colours, sizes, times and turns from design/tokens.json.
# Fails when a drawn file holds a value the tokens should own:
#   - any colour literal (#hex, rgb(), hsl(), oklch() and kin, or a named colour) in ui.css's
#     declaration values or in art.rs's string literals (selectors, token names and Rust code are not colours);
#   - any length, angle or time literal (px rem em ch vw svh vmin deg turn s ms and kin) in ui.css
#     that design/literals-allowed.txt does not list, with how many times and why.
#   - anything of its own in a screen story (design/storybook/stories/screens/): an import from outside
#     the system, an inline style, or a colour, size or font literal. A screen only places components.
# Comments are ignored. Percentages and fr are proportions (keyframe stops, layout shares) and are
# not gated. Static and fast: bash, perl, grep and awk only, so it runs in the `test` merge gate.
set -euo pipefail
cd "$(dirname "$0")/.."

css=crates/cake/src/ui.css
drawn=("$css" crates/cake/src/ui/art.rs)
allow=design/literals-allowed.txt
fail=0
for f in "${drawn[@]}" "$allow" design/colour-scan.pl design/strip-comments.pl; do
  # a moved or renamed file must fail the gate, never pass it by scanning nothing
  [ -f "$f" ] || { echo "::error::$f is missing: update design/check-literals.sh"; exit 1; }
done

# a file's text with its comments blanked and its strings kept (a "/*" or "//" inside a string is text),
# line numbers kept, each line as "file:line:text"; see design/strip-comments.pl
code() { perl design/strip-comments.pl "$1"; }

# Colours: only where a colour can be. In ui.css, the declaration values (selectors such as #id or
# .a:hover are blanked, and so are quoted strings); in art.rs, the string literals (the SVG it draws;
# Rust names such as fn color() are not scanned). Then var(--token) names and url(#id) references are
# blanked, so neither --m-teal nor url(#fade) reads as a colour. Line numbers are kept throughout.
colour_scan() { code "$1" | perl design/colour-scan.pl "$2"; }  # <file> <css|rs>; see design/colour-scan.pl
# one assignment each: inside one $( ) only the last command's status counts, so a crash could pass
css_colours=$(colour_scan "$css" css)
rs_colours=$(colour_scan crates/cake/src/ui/art.rs rs)
colours=$(printf '%s\n%s\n' "$css_colours" "$rs_colours" | { grep . || true; })
if [ -n "$colours" ]; then
  printf '%s\n' "$colours"
  echo "::error::colour literals above: use a token (var(--name)) from design/tokens.json"
  fail=1
fi

units='px|rem|em|ex|ch|lh|rlh|ic|cap|pt|pc|in|cm|mm|q|vw|vh|vi|vb|svw|svh|svi|svb|dvw|dvh|dvi|dvb|lvw|lvh|lvi|lvb|vmin|vmax|svmin|svmax|dvmin|dvmax|lvmin|lvmax|cqw|cqh|cqi|cqb|cqmin|cqmax|deg|grad|rad|turn|ms|s'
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

# Screens: a screen is a story in design/storybook/stories/screens/ that places the system's components and
# holds nothing of its own. Each file there is read by design/screen-scan.pl (its rules are listed at its
# top): no import from outside the system, no inline style, and no colour, size or font literal. The
# directory holds stories (.stories.js, .stories.mjs), their helpers (.js, .mjs) and their data (.json)
# and nothing else, so a stylesheet cannot sit beside a screen. A story there is titled "Screens/...", and
# no story anywhere else is, so a screen cannot be written outside the gate. No screens yet is a pass.
stories=design/storybook/stories
screens=$stories/screens
nscreens=0
if [ -d "$screens" ]; then
  [ -f design/screen-scan.pl ] || { echo "::error::design/screen-scan.pl is missing: update design/check-literals.sh"; exit 1; }
  while IFS= read -r -d '' f; do
    case "$f" in
      *.stories.js|*.stories.mjs)
        nscreens=$((nscreens + 1))
        grep -qE "title:[[:space:]]*[\"'\`]Screens/" "$f" || { echo "::error file=$f::a story in $screens is titled \"Screens/...\""; fail=1; } ;;
      *.js|*.mjs|*.json) ;;
      *) echo "::error file=$f::$screens holds stories (.stories.js, .stories.mjs), helpers (.js, .mjs) and data (.json) only"; fail=1; continue ;;
    esac
    hits=$(perl design/screen-scan.pl "$f")
    if [ -n "$hits" ]; then
      printf '%s\n' "$hits"
      echo "::error file=$f::a screen places the system's components and holds no import from outside it, no inline style, and no colour, size or font of its own (see design/screen-scan.pl)"
      fail=1
    fi
  done < <(find "$screens" -type f -print0 | sort -z)
fi
if [ -d "$stories" ]; then
  stray=$({ grep -rlE --include='*.stories.js' --include='*.stories.mjs' "title:[[:space:]]*[\"'\`]Screens/" "$stories" || true; } | { grep -v "^$screens/" || true; })
  if [ -n "$stray" ]; then
    printf '%s\n' "$stray"
    echo "::error::the stories above are titled \"Screens/...\" outside $screens: a screen lives there, under the gate"
    fail=1
  fi
fi

if [ "$fail" = 0 ]; then
  echo "design literals: ok ($(grep -c . <<<"$found" || true) allowed values in ui.css, no colour literals, $nscreens screen(s) hold nothing of their own)"
fi
exit "$fail"
