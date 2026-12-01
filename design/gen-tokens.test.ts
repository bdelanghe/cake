// design/gen-tokens.test.ts: the drift gate for design/tokens.css (requirement 1 of the cake
// design-system task: "a test fails when tokens.css is not what the generator produces from
// tokens.json"). Run with `bun test design/gen-tokens.test.ts`.
//
// This lives OUTSIDE `cargo test -p cake -p cake-gh`: the self-hosted CI runner for that command
// installs only rustup (see .github/workflows/check.yml), no bun or node, so a Rust test that
// shells out to either would either fail every CI run or have to silently skip — and a test that
// can skip can never fail, which defeats the point. design/build.sh runs this test before it
// builds Storybook, so a human or an agent running the design build still gets the gate.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { TOKENS_CSS, loadTokens, render } from "./gen-tokens.ts";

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
