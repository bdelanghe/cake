# cake brand assets

Cut from the sticker sheet `cake-stickers-2026-11-12.png` (1536x1024, the calm set), one crop per file, made with `sips -c H W --cropOffset Y X`; nothing is redrawn. The alt text below is what the README, docs/reference.md and `cake serve ui` use, kept here so it reads the same everywhere. Every image used anywhere in the repo needs alt text that says what it shows.

| file | alt text | used in |
|---|---|---|
| `wordmark.svg`, `wordmark-dark.svg` | cake: a slice of rainbow layer cake with sprinkles beside the word cake | README header (light and dark; the dark file differs only in the word's colour). Drawn, not cropped: the slice is `mark.svg` unchanged, placed by one transform; added are the word (Nunito Black, SIL OFL, set on an arc and converted to outlines, so no font is needed to show it), the rainbow underline and three rays. Fitted to the sticker's wordmark with a pixel diff (RMSE 0.186). |
| `tagline.png` | one commit. many PRs. nothing lost. | README header, docs/reference.md |
| `mascot.png` | the cake mascot, a smiling slice of rainbow layer cake with its arms up | README |
| `verb-show.png` | cake show: the cake mascot reading a map of a branching diagram | README, docs/reference.md |
| `verb-move.png` | cake move: the cake mascot pushing a purple block marked with a right arrow | README, docs/reference.md |
| `verb-ice.png` | cake ice: the cake mascot in sunglasses among ice crystals, with a green check mark | README, docs/reference.md |
| `verb-bake.png` | cake bake: the cake mascot in a chef's hat holding a spatula beside an oven baking three slices | README, docs/reference.md |
| `verb-serve-pr.png` | cake serve pr: the cake mascot in headphones at a laptop beside three pull requests, two with green checks and one with a heart | README, docs/reference.md |
| `verb-fridge.png` | cake fridge: the cake mascot resting beside an open fridge holding two slices | README, docs/reference.md |
| `favicon-32.png`, `apple-touch-icon.png` | (a page icon: no alt text) the cake slice icon at 32 and 180 pixels | `cake serve ui` `<link rel="icon">` |
| `mark-iced.png` | check mark icon (beside the word "iced") | `cake serve ui` |
| `mark-pinned.png` | lock icon (beside the word "pinned") | `cake serve ui` |
| `mark-fridge.png` | snowflake icon (beside the link "fridge") | `cake serve ui` |
| `fonts/nunito-latin-wght.woff2`, `fonts/OFL.txt` | (a font: no alt text) Nunito, the wordmark's face, Latin subset, every weight from 200 to 1000 in one variable file, with its SIL Open Font License | `cake serve ui`: the `--round` token's face (headings, chips, doors), loaded by ui.css's `@font-face`. From @fontsource-variable/nunito 5.3.1 (npm, sha512 u19JtI1Q…OXjPQ), unchanged. |
| `icon-slice.png`, `icon-branch.png`, `icon-check.png`, `icon-lock.png`, `icon-snowflake.png`, `icon-oven.png` | the full-size icons from the sheet's bottom row: a cake slice, a git branch, a green check, a yellow padlock, a snowflake tile, an oven | source for the marks |
| `mark.svg` | cake: a slice of rainbow layer cake with white icing and sprinkles | README footer, the cake shop page (`/`), `<link rel="icon" type="image/svg+xml">` |
| `mark-sticker.svg` | (source only, not served) the fitted drawing with its sticker backing, one shared icing fill plus its ink line | input to `make-marks.ts` |
| `mark-chocolate.svg` | cake: a slice of chocolate layer cake with dark icing and rainbow sprinkles | not used in the UI yet; the same paths as `mark.svg`, a chocolate palette |
| `make-marks.ts` | (a script, not an image) | writes `mark.svg` from `mark-sticker.svg` (backing removed) and `mark-chocolate.svg` (same paths, chocolate palette); run with `bun make-marks.ts` |
| `gaps.sh` | (a script, not an image) | a hole check for a mark svg: paints magenta under the slice, renders it, and counts magenta pixels still showing (0 is a pass, any more is a gap between shapes) |
| `tagline.svg`, `mascot.svg`, `verb-show.svg`, `verb-move.svg`, `verb-ice.svg`, `verb-bake.svg`, `verb-serve-pr.svg`, `verb-fridge.svg`, `mark-iced.svg`, `mark-pinned.svg`, `mark-fridge.svg` | the same words as the PNG of the same name; each file carries them as its `title` | not used yet. Drawn, not cropped |
| `icon-slice.svg`, `icon-branch.svg`, `icon-check.svg`, `icon-lock.svg`, `icon-snowflake.svg`, `icon-oven.svg` | cake slice icon; git branch icon; green check mark icon; yellow padlock icon; snowflake icon; oven icon | not used yet. Drawn, not cropped; the oven is whole, where the PNG is cut off on the right |

`cake serve ui` carries the favicon, `mark.svg` and the three PNG marks inside the binary (`include_bytes!` in crates/cake/src/ui.rs), so rebuild after changing any of them. Resizes: `sips -Z 48` for the PNG marks, `sips -z 32 32` and `sips -z 180 180` for the page icons. `mark.svg` is one drawing for both themes (2026-12-01: a cream outline on dark was rejected — "no border" — so the navy outline stays navy and simply sits on the dark ground with no halo).
