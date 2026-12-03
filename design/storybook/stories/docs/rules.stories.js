// Hand-written: wording transcribed verbatim from the hand-made design doc's "rules" screen
// (gen-ds.ts; see design/README.md), all but Colour, rewritten since. Carries the words only — the components are the generated
// Components/* stories, built from cake's own renderer.
function esc(s) {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

const TILES = [
  ["Colour", "a state colour marks a state, beside its word; a cake colour decorates, and comes only from the cake tokens"],
  ["Budget", "at most six things on a screen"],
  ["Overflow", "the seventh thing gets its own screen and a door to it"],
  ["Doors", "real links: back, next and the menu, on every screen"],
  ["Zoom", "zoomed in, or in a tiny window, a screen scrolls; it never cuts text off"],
];

export default { title: "Docs/Rules" };

export const All = {
  render: () =>
    '<div class="cake-story cake-doc">' +
    "<h1>Rules</h1>" +
    "<p>Every screen fits the window at normal size. More is behind a door, not below.</p>" +
    "<dl>" +
    TILES.map(([b, s]) => `<dt>${esc(b)}</dt><dd>${esc(s)}</dd>`).join("") +
    "</dl>" +
    "</div>",
};
