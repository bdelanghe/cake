#!/bin/sh
# gaps.sh <svg>: paints magenta under everything inside the slice's outline, renders, and counts magenta pixels left showing.
# Any count above 0 is a hole between shapes (unpainted area that would show the page behind the cake).
f="$1"
bun -e 'const s=await Bun.file(process.argv[1]).text(); await Bun.write("gapcheck.svg", s.replace(`<g clip-path="url(#body)">`, `<g clip-path="url(#body)"><rect width="520" height="520" fill="#ff00ff"/>`));' "$f"
resvg -w 1040 -h 1040 gapcheck.svg gapcheck.png
magick gapcheck.png -alpha off -fuzz 12% -fill white +opaque "#ff00ff" -fill black -opaque "#ff00ff" -format "%[fx:(1-mean)*w*h] magenta pixels of %[fx:w*h]\n" info:
