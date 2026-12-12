#!/usr/bin/env bash
# Self-test for design/check-literals.sh: each case copies the gate and today's drawn files into a temp tree,
# adds one line, and checks the gate fails (a literal the tokens should own) or passes (not a colour or size).
# Run: bash design/check-literals.test.sh
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
t=$(mktemp -d "${TMPDIR:-/tmp}/check-literals.XXXXXX") || exit 1
trap 'rm -rf "$t"' EXIT
bad=0
css=crates/cake/src/ui.css
rs=crates/cake/src/ui/art.rs

fresh() {
  rm -rf "$t/tree"; mkdir -p "$t/tree/design" "$t/tree/crates/cake/src/ui"
  cp "$here/design/check-literals.sh" "$here/design/colour-scan.pl" "$here/design/strip-comments.pl" "$here/design/screen-scan.pl" "$here/design/literals-allowed.txt" "$t/tree/design/"
  cp "$here/$css" "$t/tree/$css"; cp "$here/$rs" "$t/tree/$rs"
}
case_() { # <fail|pass> <file> <line to add>
  fresh
  printf '%s\n' "$3" >>"$t/tree/$2"
  # a fail must be the gate's finding (an ::error:: line), not a crash
  if out=$(bash "$t/tree/design/check-literals.sh" 2>&1); then got=pass
  elif grep -q '::error::' <<<"$out"; then got=fail
  else got="crash ($(tail -n1 <<<"$out"))"; fi
  if [ "$got" = "$1" ]; then echo "ok   $1: $3"; else echo "FAIL wanted $1, got $got: $3"; bad=1; fi
}

fresh
if bash "$t/tree/design/check-literals.sh" >/dev/null 2>&1; then echo "ok   today's files pass"; else echo "FAIL today's files"; bad=1; fi

case_ fail "$css" '.x{font-size:12pt}'
case_ fail "$css" '.x{margin:2cm}'
case_ fail "$css" '.x{width:5cqmin}'
case_ fail "$css" '.x{animation-delay:0.5S}'
case_ fail "$css" '.x{background:linear-gradient(#ffffff 0 50%,var(--page))}'
case_ fail "$css" '.x{background-image:linear-gradient(white,black)}'
case_ fail "$css" '.x{color:oklch(60% .1 20)}'
case_ fail "$rs" 'const Z: &str = "<rect fill=\"white\"/>";'
case_ fail "$rs" "const Z: &str = \"<rect fill='#fff'/>\";"
case_ fail "$rs" 'const Z: &str = "<rect style=\"fill:oklch(50% .1 20)\"/>";'
case_ fail "$css" '.x{color:transparent}'
case_ fail "$css" '.x{color:lightcoral}'
case_ fail "$css" ".x{background:url(\"data:image/svg+xml,<svg><rect fill='%23ff0000'/></svg>\")}"
case_ fail "$css" ".x{background:url('data:image/svg+xml,<svg fill=\"white\"/>')}"
case_ fail "$rs" 'const Z: &str = r##"<rect fill="#ff0000"/>"##;'
case_ fail "$rs" 'const Z: &str = r#"<rect fill="red"/>"#;'
case_ fail "$rs" 'const INK: &str = "white";'
case_ fail "$rs" 'fn z(c: u32) -> String { format!("<rect fill=\"#{c:06x}\"/>") }'
case_ fail "$rs" 'const Z: &str = "http://x/"; const W: &str = "<rect fill=\"#abc\"/>";'
case_ pass "$css" '/* #fff 12px */'
case_ pass "$css" '.x{content:"#fff"}'
case_ pass "$rs" "fn q(c: char) -> bool { c == '\"' } // fill=\"#fff\""
case_ pass "$css" '.x{fill:var(--m-teal)}'
case_ pass "$css" '.a,#bad{fill:var(--page)}'
case_ pass "$css" '.x{mask:url(#fade)}'
case_ pass "$rs" 'fn color(x: u8) -> u8 { x }'
case_ pass "$rs" 'const Z: &str = "A red cake";'

fresh; rm "$t/tree/$rs"
if bash "$t/tree/design/check-literals.sh" >/dev/null 2>&1; then echo "FAIL a missing drawn file passed"; bad=1; else echo "ok   a missing drawn file fails"; fi
fresh; printf '1px 2 listed twice\n' >>"$t/tree/design/literals-allowed.txt"
if bash "$t/tree/design/check-literals.sh" >/dev/null 2>&1; then echo "FAIL a twice-listed value passed"; bad=1; else echo "ok   a twice-listed value fails"; fi

# Screens: a story in design/storybook/stories/screens/ places components and holds nothing of its own.
# Each case writes one file under design/storybook/stories/ (a good screen with one line added, or a file
# of another kind) and checks the gate's verdict.
st=design/storybook/stories
good='import cake from "../../../parts/cake-whole.html?raw";
import "../../../parts/ui.css";
import "../../../tokens.css";
import { guideHtml } from "../../scripts/guide.mjs";
import rows from "./cycle.data.json";
export default { title: "Screens/Cycle" };
export const Now = { render: () => `<main class="cake-story">${cake}${guideHtml(rows)}</main>` };'
screen_() { # <fail|pass> <path under stories/> <file text> <what the case is>
  fresh; mkdir -p "$t/tree/$st/$(dirname "$2")"
  printf '%s\n' "$3" >"$t/tree/$st/$2"
  if out=$(cd "$t/tree" && bash design/check-literals.sh 2>&1); then got=pass
  elif grep -q '::error' <<<"$out"; then got=fail
  else got="crash ($(tail -n1 <<<"$out"))"; fi
  if [ "$got" = "$1" ]; then echo "ok   $1: screen: $4"; else echo "FAIL wanted $1, got $got: screen: $4"; bad=1; fi
}
plus() { printf '%s\n%s' "$good" "$1"; }   # the good screen with one more line

screen_ pass screens/cycle.stories.js "$good" 'parts, tokens, the guide helper and its own data'
screen_ pass screens/cycle.stories.js "$(plus '// style="color:#fff" width="300" 12px, in a comment')" 'a comment is not the screen'
screen_ pass screens/cycle.stories.js "$(plus 'const note = "cake #291 merged; see http://x/y // not a comment";')" 'a pull request number is not a colour'
screen_ pass screens/cycle.stories.js "$(plus 'const q = (s) => s.replace(/"/g, "&quot;").replace(/[/]{2}/g, "/");')" 'a regular expression with a quote and slashes'
screen_ pass screens/cycle.stories.js "$(plus 'const dot = `<svg class="dot"><circle fill="var(--ink)" stroke="currentColor"/><path fill="none" mask="url(#m)"/></svg>`;')" 'token, currentColor and none in attributes'
screen_ pass screens/cycle.data.json '{ "rows": [{ "name": "Pay with Stripe", "pr": "#225" }] }' 'data beside a screen'
screen_ fail screens/cycle.stories.js "$(plus 'import x from "../docs/voice.stories.js";')" 'an import from another story'
screen_ fail screens/cycle.stories.js "$(plus 'import _ from "lodash";')" 'an import of a package'
screen_ fail screens/cycle.stories.js "$(plus 'import css from "../../../../crates/cake/src/ui.css?raw";')" 'an import from the crate'
screen_ fail screens/cycle.stories.js "$(plus 'import up from "./../docs/x.js";')" 'an import that climbs out of screens/'
screen_ fail screens/cycle.stories.js "$(plus 'const m = await import("https://x.example/y.js");')" 'a dynamic import of a URL'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<div style="display:grid">${cake}</div>`;')" 'a style attribute'
screen_ fail screens/cycle.stories.js "$(plus 'const a = "<style>.x{margin:0}</style>";')" 'a style block'
screen_ fail screens/cycle.stories.js "$(plus 'el.style.gap = gap;')" 'a style set from script'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<rect fill="#ff0000"/>`;')" 'a hex colour in an attribute'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<rect fill="white"/>`;')" 'a named colour in an attribute'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<rect stroke="${ink}"/>`;')" 'a colour built at run time'
screen_ fail screens/cycle.stories.js "$(plus "const ink = '#2a2520';")" 'a quoted hex colour'
screen_ fail screens/cycle.stories.js "$(plus 'const ink = "oklch(60% .1 20)";')" 'a colour function'
screen_ fail screens/cycle.stories.js "$(plus 'const gap = "12px";')" 'a size with a unit'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<img src="./assets/mark.png" width="300">`;')" 'a width on an element'
screen_ fail screens/cycle.stories.js "$(plus 'const a = `<text font-family="Courier">x</text>`;')" 'a font named in an attribute'
screen_ fail screens/cycle.stories.js "$(plus 'const f = { fontFamily: "Nunito" };')" 'a font named in script'
screen_ fail screens/cycle.data.json '{ "html": "<b style=\"color:red\">x</b>" }' 'a style inside the data'
screen_ fail screens/cycle.css '.x{display:grid}' 'a stylesheet beside a screen'
screen_ fail screens/cycle.stories.js "${good/Screens\/Cycle/Components\/Cycle}" 'a story in screens/ not titled Screens/'
screen_ fail docs/cycle.stories.js 'export default { title: "Screens/Cycle" }; export const Now = { render: () => "<p style=\"color:red\">x</p>" };' 'a screen written outside screens/'

[ "$bad" = 0 ] && echo "all ok" || echo "FAILED"
exit "$bad"
