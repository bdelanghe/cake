// Hand-written: the cake mark, shown as an <img> (never inlined) on both the light and dark
// page backgrounds, plus the chocolate alternate palette. Both assets/mark.svg and
// assets/mark-chocolate.svg define the same element ids (#s, #ice, #body, #base) for their own
// internal <use>/gradient references; inlining both SVGs on one page would make those ids
// collide and the chocolate mark could pick up the rainbow gradient, so each is loaded as an
// <img> (its own document, own id scope) served from cake's real assets/ directory (staticDirs
// in .storybook/main.ts), not duplicated into this repo a second time.
// tokens.json imported directly (browser-safe JSON load); see tokens.stories.js's own note on
// why this reads tokens-lib.ts rather than gen-tokens.ts (which touches node:fs).
import tokensJson from "../../../tokens.json";
import { colorIn } from "../../../tokens-lib.ts";

function esc(s) {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

// The surrounding page follows whichever theme the toolbar picked (light or dark `--ink`/
// `--page`/`--muted`), but these two grounds are fixed swatches meant to show the mark on BOTH
// at once — so each one sets its own ink and border colour too, not just its background; relying
// on the page's current `--ink` would put light-mode ink on the dark ground (or the reverse) and
// fail contrast in whichever theme is not currently selected.
function figure(bg, ink, src, alt) {
  return (
    `<figure style="background:${esc(bg)};color:${esc(ink)};border-color:${esc(ink)}">` +
    `<img src="./assets/${esc(src)}" alt="${esc(alt)}" style="width:160px;height:160px">` +
    `<figcaption>alt text: &ldquo;${esc(alt)}&rdquo;</figcaption>` +
    "</figure>"
  );
}

const RAINBOW_ALT = "cake: a slice of rainbow layer cake with white icing and sprinkles";
const CHOCOLATE_ALT = "cake: a slice of chocolate layer cake with dark icing and rainbow sprinkles";

export default { title: "Docs/Mark" };

export const All = {
  render: () => {
    const [page, ink] = [(theme) => colorIn(tokensJson, theme, "page"), (theme) => colorIn(tokensJson, theme, "ink")];
    return (
      '<div class="cake-story cake-doc">' +
      "<h1>Mark</h1>" +
      "<p>One drawing (assets/mark.svg), the rainbow palette used everywhere cake shows itself." +
      " assets/mark-chocolate.svg is the same drawing in an alternate, unused-by-default palette." +
      " The alt text below each image is what a screen reader hears; it is also shown as text" +
      " here, not only in the attribute.</p>" +
      "<h2>On the light page</h2>" +
      figure(page("light"), ink("light"), "mark.svg", RAINBOW_ALT) +
      "<h2>On the dark page</h2>" +
      figure(page("dark"), ink("dark"), "mark.svg", RAINBOW_ALT) +
      "<h2>Chocolate (alternate palette)</h2>" +
      figure(page("light"), ink("light"), "mark-chocolate.svg", CHOCOLATE_ALT) +
      "</div>"
    );
  },
};
