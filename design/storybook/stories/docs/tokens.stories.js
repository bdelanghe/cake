// Hand-written (not generated): the Tokens doc page reads design/tokens.json directly and
// flattens it with design/tokens-lib.ts's own flatten() — the same pure function
// design/gen-tokens.ts uses to render design/tokens.css — so this table can never show a token
// tokens.css does not also carry. tokens-lib.ts (unlike gen-tokens.ts) touches no `node:fs`, so
// it bundles for the browser; tokens.json is imported directly (Vite's built-in JSON loader).
import tokensJson from "../../../tokens.json";
import { COLOR_GROUPS, contrast, flatten, partner } from "../../../tokens-lib.ts";

const CAPTION = {
  text: "Words: what is read, and the ink of every drawing.",
  surface: "Surfaces: what words and drawings sit on, and the shop front.",
  state: "States: each marks a state, always beside its word.",
  cake: "Cake parts: what a cake is made of. The same in both themes. A cake picks these names; none of them means a state.",
};

function esc(s) {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

/** A swatch is decorative (aria-hidden): the value beside it is the same text a screen reader
 * gets, never conveyed by colour alone. */
function swatch(css) {
  return `<span class="cake-doc-swatch" aria-hidden="true" style="background:${esc(css)}"></span>`;
}

function row(t) {
  return (
    `<tr><td><code>--${esc(t.cssVar)}</code></td>` +
    `<td>${t.type === "color" ? swatch(t.light) : ""}<code>${esc(t.light)}</code></td>` +
    `<td>${t.type === "color" && t.dark !== t.light ? swatch(t.dark) : ""}<code>${esc(t.dark)}</code></td>` +
    `<td>${esc(t.description)}</td></tr>`
  );
}

function table(caption, tokens) {
  return (
    `<table><caption>${esc(caption)}</caption>` +
    "<thead><tr><th>token</th><th>light value</th><th>dark value</th><th>what it is for</th></tr></thead>" +
    `<tbody>${tokens.map(row).join("")}</tbody></table>`
  );
}

/** A colour's contrast against what it is read with, calculated here from the values beside it. */
function colorRow(t, byName) {
  const p = byName[partner(t)];
  const ratio = (theme) => contrast(t[theme], p[theme]).toFixed(2);
  return (
    `<tr><td><code>--${esc(t.cssVar)}</code></td>` +
    `<td>${swatch(t.light)}<code>${esc(t.light)}</code> ${ratio("light")}</td>` +
    `<td>${swatch(t.dark)}<code>${esc(t.dark)}</code> ${ratio("dark")}</td>` +
    `<td><code>--${esc(p.cssVar)}</code></td>` +
    `<td>${esc(t.description)}</td></tr>`
  );
}

function colorTable(group, colors, byName) {
  return (
    `<table><caption>${esc(CAPTION[group])}</caption>` +
    "<thead><tr><th>token</th><th>light value and contrast</th><th>dark value and contrast</th>" +
    "<th>contrast is against</th><th>what it is for</th></tr></thead>" +
    `<tbody>${colors.filter((t) => t.group === group).map((t) => colorRow(t, byName)).join("")}</tbody></table>`
  );
}

export default { title: "Docs/Tokens" };

export const All = {
  render: () => {
    const flat = flatten(tokensJson);
    const colors = flat.filter((x) => x.type === "color");
    const byName = Object.fromEntries(colors.map((x) => [x.name, x]));
    const other = flat.filter((x) => x.type !== "color");
    return (
      '<div class="cake-story cake-doc">' +
      "<h1>Tokens</h1>" +
      "<p>Every token in <code>design/tokens.json</code>, the one source of truth for cake's colours," +
      " radius, border width, shadow and font family. <code>design/gen-tokens.ts</code> renders it to" +
      " <code>design/tokens.css</code>, which <code>crates/cake/src/ui.rs</code> includes verbatim —" +
      " this table and the running UI read the same file.</p>" +
      COLOR_GROUPS.map((group) => colorTable(group, colors, byName)).join("") +
      table("Dimension, shadow and font-family tokens (the same in both themes).", other) +
      "</div>"
    );
  },
};
