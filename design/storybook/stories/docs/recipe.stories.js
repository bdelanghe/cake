// How a cake is made from its name. Every layer, part, clash and mood here is read from
// generator.json, which `cake ui parts` writes from the lists in crates/cake/src/ui/art.rs that the
// drawings are made with: nothing is copied. Each part is drawn under Components/Generator.
import generator from "../../../parts/generator.json";

function esc(s) {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

const layer = (l) =>
  `<dt>${esc(l.name)}</dt><dd>${esc(l.says)}. One of ${l.parts.length}: ${esc(l.parts.join(", "))}.` +
  `${l.clash ? ` Clash: ${esc(l.clash)}.` : ""}</dd>`;

export default { title: "Docs/Recipe" };

export const All = {
  render: () =>
    '<div class="cake-story cake-doc">' +
    "<h1>Recipe</h1>" +
    `<p>The recipe is ${esc(generator.recipe)}. Two things make a drawing: the hash and the live state.</p>` +
    "<h2>The hash: who a cake is</h2>" +
    `<p>Each layer is picked by a hash of the recipe, the layer and the cake's name, written ` +
    `<code>${esc(generator.recipe)}/layer/owner/name</code>. Nobody picks, and the same name gives the same cake. ` +
    "A layer with a clash steps on to the next part that does not clash; no other layer moves.</p>" +
    `<dl>${generator.layers.map(layer).join("")}</dl>` +
    "<h2>Live state: how a cake is</h2>" +
    "<p>A cake's slices give its mood, its cut and its scores. They never change a layer.</p>" +
    `<dl>${generator.moods.map((m) => `<dt>${esc(m.name)}</dt><dd>${esc(m.when)}: ${esc(m.does)}</dd>`).join("")}</dl>` +
    "<p>Each served slice is a piece gone from the top tier. The planned ones are scored on the icing.</p>" +
    "</div>",
};
