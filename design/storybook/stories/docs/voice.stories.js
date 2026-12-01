// Hand-written: wording transcribed verbatim from a hand-made design doc's "voice" screen
// (gen-ds.ts, a one-off scratchpad script used before this Storybook existed; see
// design/README.md). This page carries the words only; the components it describes are the
// generated Components/* stories, built from cake's own renderer, not retyped here.
function esc(s) {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

const TILES = [
  ["Plan covers everything", "Iced. Every change has a home."],
  ["Leftovers", "6 crumbs on the counter: files no slice claims."],
  ["A slice fails to build", "Raw in the middle: cargo test failed in slice 3."],
  ["Served", "4 pull requests are on the table in Changeling."],
];

export default { title: "Docs/Voice" };

export const All = {
  render: () =>
    '<div class="cake-story cake-doc">' +
    "<h1>Voice</h1>" +
    "<p>Cake may open with a joke. The fact is always there, and it has the last word.</p>" +
    "<dl>" +
    TILES.map(([b, s]) => `<dt>${esc(b)}</dt><dd>${esc(s)}</dd>`).join("") +
    "</dl>" +
    "</div>",
};
