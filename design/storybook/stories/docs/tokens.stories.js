// Hand-written (not generated): the Tokens doc page reads design/tokens.json directly and
// flattens it with design/tokens-lib.ts's own flatten() — the same pure function
// design/gen-tokens.ts uses to render design/tokens.css — so this table can never show a token
// tokens.css does not also carry. tokens-lib.ts (unlike gen-tokens.ts) touches no `node:fs`, so
// it bundles for the browser; tokens.json is imported directly (Vite's built-in JSON loader).
import tokensJson from "../../../tokens.json";
import { flatten } from "../../../tokens-lib.ts";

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
    `<tr><td><code>${t.inCss === false ? "" : "--"}${esc(t.cssVar)}</code></td>` +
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

export default { title: "Docs/Tokens" };

export const All = {
  render: () => {
    const flat = flatten(tokensJson);
    const colors = flat.filter((x) => x.type === "color");
    const other = flat.filter((x) => x.type !== "color");
    return (
      '<div class="cake-story cake-doc">' +
      "<h1>Tokens</h1>" +
      "<p>Every token in <code>design/tokens.json</code>, the one source of truth for cake's colours," +
      " radius, border width, shadow and font family. <code>design/gen-tokens.ts</code> renders it to" +
      " <code>design/tokens.css</code>, which <code>crates/cake/src/ui.rs</code> includes verbatim —" +
      " this table and the running UI read the same file.</p>" +
      table("Colour tokens: dark value differs from light only for ink, icing, page, muted, bad and ok.", colors) +
      table("Dimension, shadow and font-family tokens (the same in both themes).", other) +
      "</div>"
    );
  },
};
