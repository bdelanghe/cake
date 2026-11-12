# cake brand assets

Cut from the sticker sheet `cake-stickers-2026-11-12.png` (1536x1024, the calm set), one crop per file, made with `sips -c H W --cropOffset Y X`; nothing is redrawn. The alt text below is what the README, docs/reference.md and `cake serve ui` use, kept here so it reads the same everywhere. Every image used anywhere in the repo needs alt text that says what it shows.

| file | alt text | used in |
|---|---|---|
| `wordmark.png` | cake: a slice of rainbow layer cake with sprinkles beside the word cake | README header |
| `tagline.png` | one commit. many PRs. nothing lost. | docs/reference.md |
| `mascot.png` | the cake mascot, a smiling slice of rainbow layer cake with its arms up | not used yet |
| `verb-show.png` | cake show: the cake mascot reading a map of a branching diagram | docs/reference.md |
| `verb-move.png` | cake move: the cake mascot pushing a purple block marked with a right arrow | docs/reference.md |
| `verb-ice.png` | cake ice: the cake mascot in sunglasses among ice crystals, with a green check mark | docs/reference.md |
| `verb-bake.png` | cake bake: the cake mascot in a chef's hat holding a spatula beside an oven baking three slices | docs/reference.md |
| `verb-serve-pr.png` | cake serve pr: the cake mascot in headphones at a laptop beside three pull requests, two with green checks and one with a heart | docs/reference.md |
| `verb-fridge.png` | cake fridge: the cake mascot resting beside an open fridge holding two slices | docs/reference.md |
| `favicon-32.png`, `apple-touch-icon.png` | (a page icon: no alt text) the cake slice icon at 32 and 180 pixels | `cake serve ui` `<link rel="icon">` |
| `mark-iced.png` | check mark icon (beside the word "iced") | `cake serve ui` |
| `mark-pinned.png` | lock icon (beside the word "pinned") | `cake serve ui` |
| `mark-fridge.png` | snowflake icon (beside the link "fridge") | `cake serve ui` |
| `icon-slice.png`, `icon-branch.png`, `icon-check.png`, `icon-lock.png`, `icon-snowflake.png`, `icon-oven.png` | the full-size icons from the sheet's bottom row: a cake slice, a git branch, a green check, a yellow padlock, a snowflake tile, an oven | source for the marks |

`cake serve ui` carries the favicon and the three marks inside the binary (`include_bytes!` in crates/cake/src/ui.rs), so rebuild after changing them. Resizes: `sips -Z 48` for the marks, `sips -z 32 32` and `sips -z 180 180` for the page icons.
