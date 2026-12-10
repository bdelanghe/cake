// design/gen-tokens.test.ts: the drift gate for design/tokens.css: a test fails when tokens.css is
// not what the generator produces from tokens.json. Run with `bun test design/gen-tokens.test.ts`.
//
// This lives OUTSIDE `cargo test --workspace`: the self-hosted CI runner for that command
// installs only rustup (see .github/workflows/check.yml), no bun or node, so a Rust test that
// shells out to either would either fail every CI run or have to silently skip — and a test that
// can skip can never fail, which defeats the point. `just tokens-check` runs it, and `just design`
// runs that before it builds Storybook, so whoever runs the design build still gets the gate.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { TOKENS_CSS, flatten, loadTokens, render } from "./gen-tokens.ts";

test("tokens.css on disk is exactly what tokens.json renders", () => {
  const disk = readFileSync(TOKENS_CSS, "utf8");
  const fresh = render(loadTokens());
  expect(disk).toBe(fresh);
});

test("every light color token has a dark override", () => {
  const t = loadTokens();
  for (const name of Object.keys(t.color.light)) {
    if (name.startsWith("$")) continue;
    expect(t.color.dark).toHaveProperty(name);
  }
});

test("the shadow's color is an alias, not a literal hex, so it tracks ink in dark mode", () => {
  const t = loadTokens();
  expect(t.shadow.drop.$value.color).toMatch(/^\{.*\}$/);
});

test("no two tokens render to the same CSS custom property", () => {
  const names = flatten(loadTokens()).map((x) => x.cssVar);
  expect(names.length).toBe(new Set(names).size);
});

test("motion tokens are well formed: durations in seconds, easings four numbers, angles in degrees", () => {
  const t = loadTokens();
  for (const [k, v] of Object.entries(t.duration)) if (!k.startsWith("$")) expect(v.$value).toMatch(/^\d*\.?\d+s$/);
  for (const [k, v] of Object.entries(t.cubicBezier)) if (!k.startsWith("$")) {
    expect(v.$value).toHaveLength(4);
    // x1 and x2 must lie in [0, 1] for a cubic-bezier() to be valid CSS
    expect(v.$value[0]).toBeGreaterThanOrEqual(0);
    expect(v.$value[0]).toBeLessThanOrEqual(1);
    expect(v.$value[2]).toBeGreaterThanOrEqual(0);
    expect(v.$value[2]).toBeLessThanOrEqual(1);
  }
  for (const [k, v] of Object.entries(t.angle)) if (!k.startsWith("$")) expect(v.$value).toMatch(/^\d*\.?\d+deg$/);
});

test("the mascot palette is only colours, every one a six-digit hex", () => {
  const t = loadTokens();
  for (const [k, v] of Object.entries(t.color.mascot)) if (!k.startsWith("$")) {
    expect(k.startsWith("m-")).toBe(true);
    expect(v.$value).toMatch(/^#[0-9a-f]{6}$/);
  }
});
