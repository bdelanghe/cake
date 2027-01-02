// make-wordmark-shop.ts: writes wordmark-shop.svg and wordmark-shop-dark.svg, the shop sign's "cake shop", from wordmark.svg.
// Nothing is redrawn: the slice, the rays, "cake" and the rainbow underline are wordmark.svg's own elements, copied as they are.
// "shop" is set the way wordmark.svg says its "cake" was (Nunito Black, SIL OFL, on an arc, converted to outlines with usvg),
// one line lower and a little smaller. (Bobby 2026-12-01: "this should use the same svg text thing that we use for the readme".)
// Check: the same recipe re-derives wordmark.svg's own "cake" glyph for glyph.
// Run (usvg and the Nunito variable font from nixpkgs):
//   nix shell nixpkgs#resvg -c env NUNITO="$(nix build --no-link --print-out-paths nixpkgs#nunito)/share/fonts/truetype/Nunito/Nunito[wght].ttf" bun assets/make-wordmark-shop.ts
import { colorIn } from "../design/tokens-lib.ts";

const dir = import.meta.dir;
const font = process.env.NUNITO;
if (!font) throw new Error("set NUNITO to the Nunito[wght].ttf path (see the Run line)");

// "shop": Nunito Black, size 128, letter-spacing -7, on an arc under the underline that follows the word above it
const SHOP_ARC = "M236 318 Q330 296 520 302";
const text = `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 540 340">
<path id="arc" d="${SHOP_ARC}" fill="none"/>
<text font-family="Nunito" font-weight="900" font-size="128" letter-spacing="-7"><textPath xlink:href="#arc">shop</textPath></text>
</svg>`;
const tmp = `${process.env.TMPDIR ?? "/tmp"}/wordmark-shop-text.svg`;
await Bun.write(tmp, text);
const out = Bun.spawnSync(["usvg", "--skip-system-fonts", "--use-font-file", font, tmp, "-c"]);
if (out.exitCode !== 0) throw new Error(`usvg: ${out.stderr.toString()}`);
const outlined = out.stdout.toString();
// the glyph outlines are the paths with a fill (the arc itself has none)
const glyphs = [...outlined.matchAll(/<path[^>]*\sd="([^"]+)"[^>]*>/g)]
  .filter((m) => !/fill="none"/.test(m[0]))
  .map((m) => m[1]);
if (glyphs.length === 0) throw new Error("usvg set no glyphs: is NUNITO the Nunito variable font?");

// the word's ink in each theme comes from design/tokens.json (ink, light and dark); after a run, copy
// the "shop" group into design/assets-src/wordmark-shop.svg and run `bun design/gen-assets.ts`
const tokens = await Bun.file(`${dir}/../design/tokens.json`).json();
for (const [name, ink] of [["wordmark.svg", colorIn(tokens, "light", "ink")], ["wordmark-dark.svg", colorIn(tokens, "dark", "ink")]] as const) {
  let src = await Bun.file(`${dir}/${name}`).text();
  const word = `<g fill="${ink}">`;
  if (!src.includes(word)) throw new Error(`${name}: no "${word}" (the word's group) to match`);
  src = src
    .replace('viewBox="0 0 540 260"', 'viewBox="0 0 540 340"')
    .replace(/<title id="t">[^<]*<\/title>/, '<title id="t">cake shop</title>')
    .replace(
      /\n<\/svg>\s*$/,
      `\n  <!-- the word "shop": made by make-wordmark-shop.ts (Nunito Black, size 128, letter-spacing -7, on ${SHOP_ARC}) -->\n  <g fill="${ink}">\n${glyphs.map((d) => `    <path d="${d}"/>`).join("\n")}\n  </g>\n</svg>\n`,
    );
  if (!src.includes('viewBox="0 0 540 340"')) throw new Error(`${name}: viewBox not widened`);
  await Bun.write(`${dir}/${name.replace("wordmark", "wordmark-shop")}`, src);
}
console.log("wordmark-shop.svg and wordmark-shop-dark.svg written");
