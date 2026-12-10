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
  cp "$here/design/check-literals.sh" "$here/design/colour-scan.pl" "$here/design/strip-comments.pl" "$here/design/literals-allowed.txt" "$t/tree/design/"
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

[ "$bad" = 0 ] && echo "all ok" || echo "FAILED"
exit "$bad"
