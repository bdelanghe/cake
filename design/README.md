# cake's design system

Built to be mounted at `/cake/`, for example `https://design.example/cake/` (the server is set up
separately; this directory only produces the static build it serves).

## Source of truth

- **Tokens**: `tokens.json` (W3C Design Tokens Community Group format — `$value`, `$type`,
  `$description`). Colour, radius, border width, size (tap, gap, text), breakpoint, motion
  (durations, easings, a tempo that scales them all), tilt angles, sprinkle parameters, shadow and
  font-family tokens live here, once.
  Colour comes in two tiers: `palette` holds the only literal colours, and `text`, `surface`,
  `state`, `cake`, `shop`, `mark`, `mascot` and `art` each give a palette colour a meaning, for the
  light theme and for the dark. Only the colours with a meaning are written out, so nothing can use
  a paint directly. A paint's name says its hue and how strong it is (pale, soft, plain, deep), or,
  for a shade of one drawing's own, its hue and what it was first mixed for. State colours mark
  states and nothing else; a cake picks the names of cake parts (`color.cake`).
  `gen-tokens.test.ts` checks that every colour names a paint and every paint is used, the
  contrast, the distance between a cake part and a state, that no raw colour is written outside
  `tokens.json`, and that every colour a page or drawing names is a token.
  `gen-tokens.ts` renders it to `tokens.css` (a `:root` block, a `prefers-color-scheme: dark`
  block guarded against an explicit `data-theme="light"`, and a `[data-theme="dark"]` override for
  a manual switch). `crates/cake/src/ui.rs` `include_str!`s `tokens.css` directly — it holds no
  token values of its own, so `cake serve ui` and this Storybook build cannot drift apart.
  `tokens-lib.ts` holds the pure rendering logic with no `node:fs`, so Storybook's browser bundle
  (the Tokens and Mark doc pages) can read it too, not just the Node-side generator.
- **Components**: cake's own renderer, never retyped. `cake ui parts --out design/parts` (see
  `crates/cake/src/parts.rs`) writes one HTML fragment per UI component and state by calling the
  exact Rust functions `cake serve ui`'s pages call, from fixtures. It also writes `ui.css` (cake's
  full stylesheet: the generated tokens plus every component rule) and `parts.json`, an index
  Storybook reads. The parts are the ones `parts.rs` names: the cake in each state of being sliced, the cake of
  the day, a served and a planned slice, a baker, the rotary, the mark. A page that gains a
  component adds its part there.
- **Generator**: the layers, parts, clashes, moods and rules a cake is made by live in
  `crates/cake/src/ui/art.rs`, in the lists the drawings are made with. `cake ui parts` writes them
  to `parts/generator.json`, which `recipe.stories.js` and `rules.stories.js` read, and draws every
  part of every layer as a fragment (Components/Generator). None of it is copied.
- **Guidance**: when to use each component, and what to do and not do with it, is in `parts.rs`
  beside the components, and is written to `parts/guide.json`. Each line names the file, and the
  words or the test there, that it comes from; a `cargo test` fails when those are gone. A line that
  only follows from its source is marked derived.
- **Voice and Rules**: wording transcribed from a hand-made design doc (`gen-ds.ts`, a one-off
  scratchpad script written before this Storybook existed, outside this repo and not part of the
  build). The transcription is the source now: `storybook/stories/docs/voice.stories.js` and
  `rules.stories.js` hold the words directly; nothing here reads `gen-ds.ts` at build time.

## What a slice is

A slice is not a diff. It is a chain of three things, and a page shows them in this order:

1. **The qualifier**: the claim the slice makes, its why. In the plan it is the slice's `intent`
   record (`qualifier record intent <file> "<why>"`) and the claims beside it; its summary is the
   pull request's title.
2. **The selector**: which hunks of the wip belong to the slice. In `plan.toml` these are its `take`
   rules and any named selectors it `selects`; the fridge's `never` rules say what no slice may
   take. The selector is a rule, not a list of hunks.
3. **The diff**: what the selector derives from the wip, the files and their `+`/`−` counts. It is
   the result. Change the qualifier or the selector and the diff follows; nothing edits the diff.

The pull request's title and body are rendered from the qualifier and the selector
(`cake_core::qual::render`), never typed and never stored as text: a slice with no intent record has
nothing to render from, and `cake serve pr` does not send it. A pin stores only the sha256 of the
rendered body, so a later change to the qualifier or the selector shows as drift.

On the slice's own screen the pull request's number, title, stack position and state lead, then the
qualifier set apart as the first object, then the selector in plain words, then the derived diff.
A cake screen lists each slice as a pull request card: `#number`, title, a small slice sticker
whose icing colour is the state, and badges for checks and review.

## A page's reading budget

A cake page has a ceiling on what it costs to read, set the way a web bundle budget is. The cost is
two numbers, the way a screen reader walks the page:

- **Words**: the whitespace-separated pieces of the page body's text that hold a letter or a digit
  (a lone `·` or `,` is not a word). The text is the visible text, the screen-reader-only (`vh`)
  text and the alt text of each image. Not counted: `<style>`, `<script>`, comments and drawings
  (`<svg>`, which are `aria-hidden`).
- **Nodes**: the elements a screen reader announces: headings (`h1` to `h6`), links, list items,
  buttons, images with alt text, and the landmarks (`main`, `nav`, `header`).

`design/page-budget.json` holds a ceiling of each for each page, and `no_page_is_over_its_reading_budget`
(`crates/cake/tests/ui.rs`, its counter is `reading`) renders each page from the test fixtures and
fails when one is over, or has no ceiling. `CAKE_PAGE_BUDGET_PRINT=1` prints what each page measures.
The ceilings started at the measured cost plus about 10%, and rise only in a commit that says why the
page needs the words. When a page grows, trim words first: no repeated labels, each thing said once.

| Page (fixture) | Measured words, nodes | Ceiling words, nodes |
|---|---|---|
| shop-window | 162, 23 | 179, 26 |
| shop-cake | 100, 13 | 111, 15 |
| cake-nine-planned-slices | 98, 22 | 108, 25 |
| cake-planned | 84, 18 | 93, 20 |
| cake-served-pr-card | 103, 19 | 114, 21 |
| slice-planned | 85, 16 | 94, 18 |
| slice-served | 119, 18 | 131, 20 |
| slice-with-claim | 85, 16 | 94, 18 |

## Layout

```
design/
  tokens.json          # source of truth
  tokens.css           # generated, committed (crates/cake/src/ui.rs include_str!s this)
  tokens-lib.ts         # pure token logic (no node:fs); used by gen-tokens.ts and Storybook
  gen-tokens.ts         # CLI: tokens.json -> tokens.css, and --check (the drift gate)
  gen-tokens.test.ts    # bun test: tokens.css must equal what gen-tokens.ts renders right now
  check-literals.sh     # CI merge gate: no colour literal in ui.css or the drawings, no size/time/turn
                        #   literal in ui.css unless literals-allowed.txt lists it, its count and why
  colour-scan.pl        # check-literals.sh's colour scan: CSS values and art.rs strings only
  screen-scan.pl        # check-literals.sh's screen scan: a screen story holds nothing of its own
  check-literals.test.sh # self-test: each literal the gate must catch, and each thing it must not
  literals-allowed.txt  # the literals still fixed, each with its reason
  SUMMARY.md            # generated, committed: the tokens, parts and recipe on one page
  gen-summary.ts        # CLI: tokens.json + parts/*.json -> SUMMARY.md (gen-summary.test.ts: the drift gate)
  a11y.ts               # axe over every part, docs story and screen; a violation fails (a11y.test.ts tests it)
  ../justfile           # `just design`: one command -> design/storybook-static/
  parts/                # generated by `cake ui parts`; gitignored
  storybook/
    package.json, package-lock.json   # pinned: Storybook 11.0.0, Vite 6.4.6, React 19.3.1
                                       # (Storybook's manager UI is React regardless of framework;
                                       # addon-themes' preview bundle imports it even for "html")
    .storybook/main.ts                # html-vite framework, addon-a11y, addon-themes, base: "./"
    .storybook/preview.ts             # loads ../../parts/ui.css, the theme switch, the token knobs
    .storybook/token-controls.ts      # every story's Controls: tempo, tilts, sizes, chip colours, from
                                       #   tokens-lib.ts tokenControls; ranges kept inside WCAG AA
    .storybook/manager.ts             # enableShortcuts: false (screen-reader chrome note below)
    scripts/generate-stories.mjs      # parts.json -> stories/components/*.stories.js (generated)
    stories/docs/                     # hand-written: Tokens, Mark, Voice, Rules, Recipe
    stories/screens/                  # hand-written: screens made of the parts alone (Screens, below)
    stories/components/               # generated, gitignored
  storybook-static/                   # the static build; gitignored
```

## Build

With a built `cake` on PATH (or named: `just design /path/to/cake`):

```sh
just design
```

This runs, in order: **verify** (never regenerate) that the committed `tokens.css` still matches
`tokens.json`, plus the `bun test` drift gate: `cake` and CI compile the committed file, so a
step that regenerated it here could let a stale `tokens.css` reach CI unnoticed; `cake ui parts`
into `design/parts/`; install Storybook's pinned dependencies and generate its stories from
`parts.json`; `storybook build` into `design/storybook-static/`, with every asset URL relative so
the build works mounted at `/cake/` rather than a domain root.

The recipes are in the repository's `justfile` and need `bun`, `npm` and a built `cake`. None of
them builds cake: use the installed one, or build it where builds are meant to run.

The same site is a flake package, for a host to serve: `nix build .#design` builds cake from the
commit, writes the parts with it, generates the stories and runs `storybook build`; its output is
the static site. A host that pins this repository serves exactly what the pinned commit holds, with
no build by hand. CI's `nix` job builds it. When `storybook/package-lock.json` changes, the hash in
`flake.nix` changes with it (the comment there has the command).

To regenerate the tokens after editing `tokens.json`, then check and commit the result:

```sh
just tokens
just tokens-check
```

## Accessibility

`a11y.ts` runs axe-core, with every rule it has on by default, over every part, every docs story and
every screen, light and dark, in a headless Chrome on the same machine. Any violation fails it, and so does no
answer. CI's `design` job runs it; `just a11y` runs it here. axe reads each story alone, so the rules
about a whole document (one `h1`, one `main`) are for the pages' own tests
(`crates/cake/tests/ui.rs`). What axe could not decide is printed and is not a failure.

## Screens

A design for a page is a screen: a story in `storybook/stories/screens/`, titled `Screens/...`, that
places the system's components and holds nothing of its own. Start from what exists (the host's
`sitemap.xml` and this Storybook's `index.json` list every component and state). A piece the screen
needs and the system lacks is added first as a component, in `crates/cake/src/parts.rs`, so it
arrives as a generated story with its guidance; then the screen uses it.

`check-literals.sh` holds every file in `screens/` to that (`screen-scan.pl` lists the rules):

- imports only the generated parts (`design/parts/`), the tokens (`design/tokens.*`), the
  Storybook's chrome (`.storybook/`), the guide helper (`scripts/guide.mjs`) and files beside it;
- no inline style: no `style=""`, `<style>`, `.style`, `cssText`, `setProperty` or constructed
  stylesheet, so layout and looks come from the system's classes;
- no colour, size or font of its own: no colour function, quoted hex colour, or `fill`, `stroke`,
  `color`, `stop-color` or `background` attribute holding anything but `var(--token)`,
  `currentColor`, `none`, `inherit` or `url(#id)`; no number with a CSS unit; no `width=""` or
  `height=""` number; no `font-family`, `font-size`, `font` or `@font-face`;
- the directory holds stories, their helpers (`.js`, `.mjs`) and their data (`.json`) only, so no
  stylesheet sits beside a screen; and no story outside it is titled `Screens/...`.

An empty or missing `screens/` passes. `a11y.ts` reads every screen too, as it reads the docs.

The first screen is `Screens/Cycle` (`cycle.stories.js`): a cycle of work in cake's own parts. A goal
is a cake on the shelf, a step is a slice, what needs you is the cake of the day. Its cycle is a
made-up one (`cycle.data.json`), like the parts' fixtures, and what each drawing shows is said in
the part's own words from `parts.json`, so the words cannot disagree with the drawing.

## What is not done, or only partly

- The token tests (`gen-tokens.test.ts`: no drift between `tokens.json` and `tokens.css`, contrast
  in both themes, and the colour checks above) run under bun, not `cargo test`, in the design
  steps of the `test` job in `.github/workflows/check.yml`, with the literal gate; the `design`
  job runs the summary drift test and axe; `just tokens-check` runs the token tests here. `cargo test` also holds the stylesheet the pages
  serve to the committed `tokens.css`, byte for byte (`crates/cake/tests/parts.rs`).
- `cake ui parts` is left out of `cake`'s own printed usage (`main.rs`'s `USAGE` string) on
  purpose — the codebase has no clap-style "hidden subcommand", so not advertising it in the
  printed help is the nearest honest equivalent to hiding it. It is documented in
  `docs/reference.md` instead, and works exactly as any other verb.
- Storybook's own chrome (search, panel and sidebar shortcuts) is not built with a screen reader
  in mind; `.storybook/manager.ts` turns its keyboard shortcuts off (`enableShortcuts: false`) so
  they cannot collide with VoiceOver's own single-letter navigation, but the manager UI itself
  (React, not cake's HTML) was not otherwise audited here.
