// The drift gate for design/SUMMARY.md. It reads what `cake ui parts --out design/parts` wrote and
// fails, never skips, when that is not there.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { SUMMARY, sources, summary } from "./gen-summary.ts";
import { flatten } from "./tokens-lib.ts";

test("SUMMARY.md on disk is exactly what its sources render", () => {
  expect(readFileSync(SUMMARY, "utf8")).toBe(summary(sources()));
});

test("every token, part and layer is in it", () => {
  const s = sources();
  const text = summary(s);
  // a token that is no custom property (the art colours) is named bare, without the two dashes
  for (const t of flatten(s.tokens)) expect(text.includes(t.inCss === false ? `\`${t.name}\`` : `\`--${t.cssVar}\``), t.name).toBe(true);
  for (const p of s.parts) expect(text.includes(`### ${p.name}\n`), p.name).toBe(true);
  for (const l of s.generator.layers) expect(text.includes(`- ${l.name}: ${l.parts.join(", ")}.`), l.name).toBe(true);
});

test("a changed source changes it", () => {
  const s = sources();
  const was = summary(s);
  s.generator.layers[0].parts.push("new-plate");
  expect(summary(s)).not.toBe(was);
});

test("it holds no address and no path of one machine", () => {
  expect(readFileSync(SUMMARY, "utf8")).not.toMatch(/https?:|\.ts\.net|\/Users\//);
});
