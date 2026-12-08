// make-marks.ts: writes mark.svg from mark-sticker.svg (the fitted drawing with its sticker backing) by removing the backing.
// ONE mark for light and dark: the navy outline stays navy. On a dark ground it melts into the ground, so the cake has no border there
// (Bobby 2026-12-01, on a cream-outlined dark variant: "no no boder"). No halo, no second ink. Run: bun make-marks.ts
const dir = import.meta.dir;
const src = (await Bun.file(`${dir}/mark-sticker.svg`).text()).replace(/\s*<!-- sticker backing -->\s*<use[^>]*stroke-width="118"[^>]*\/>/, "");
if (src.includes('stroke-width="118"')) throw new Error("backing not removed");
await Bun.write(`${dir}/mark.svg`, src);
console.log("mark written");

// The chocolate cake: the SAME paths, a different palette (Bobby 2026-12-01: "now make a chocolate cake same svg with different pallet").
// Each rainbow colour maps to one chocolate colour; the sprinkles keep their colours, which is what stays recognisable on dark frosting.
const CHOCOLATE: Record<string, string> = {
  "#2a1a4a": "#2a1509", // ink -> espresso
  "#fffdf8": "#6e3b1f", // icing -> ganache
  "#ff6f9f": "#d2456b", // top band -> cherry
  "#ffe98a": "#8c5632", // sponge -> chocolate sponge
  "#ffc73a": "#e3a550", // first filling -> caramel
  "#4fd9a0": "#f6e6c8", // second filling -> cream
  "#63c8f2": "#3f2010", // base, front -> dark chocolate
  "#b59af5": "#57301a", // base -> chocolate
};
let choc = src;
for (const [from, to] of Object.entries(CHOCOLATE)) {
  if (!choc.includes(from)) throw new Error(`palette colour ${from} is not in the drawing`);
  // fills and gradient stops only: a sprinkle's stroke keeps its colour (the ink is the one stroke colour that changes)
  choc = choc.replaceAll(`fill="${from}"`, `fill="${to}"`).replaceAll(`stop-color="${from}"`, `stop-color="${to}"`);
  if (from === "#2a1a4a") choc = choc.replaceAll(`stroke="${from}"`, `stroke="${to}"`);
}
choc = choc.replace(/stroke="#ffc73a" stroke-width="41"/, `stroke="#e3a550" stroke-width="41"`).replace(/stroke="#4fd9a0" stroke-width="34"/, `stroke="#f6e6c8" stroke-width="34"`)
  .replace("cake: a slice of rainbow layer cake with white icing and sprinkles", "cake: a slice of chocolate layer cake with dark icing and rainbow sprinkles");
await Bun.write(`${dir}/mark-chocolate.svg`, choc);
console.log("chocolate written");
