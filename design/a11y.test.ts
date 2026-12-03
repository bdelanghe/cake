// What design/a11y.ts makes of a browser's answer: no answer, half an answer or an error is never a
// pass. `bun test design/a11y.test.ts`; it needs no browser.
import { expect, test } from "bun:test";
import { page, readResult } from "./a11y.ts";

const dom = (r: unknown) => `<html><pre id="result">${JSON.stringify(r).replace(/</g, "&lt;")}</pre></html>`;
const whole = { checked: 4, stories: 2, passes: 9, incomplete: [], violations: [] };

test("a whole result is read back", () => {
  expect(readResult(dom(whole))).toEqual(whole);
  const v = { ...whole, violations: [{ story: "a", theme: "dark", rule: "r", impact: "serious", help: "a <b>", target: "p" }] };
  expect(readResult(dom(v)).violations[0].help).toBe("a <b>");
});

test("no result, half a result, nothing checked or an error fails", () => {
  expect(() => readResult("")).toThrow("no result");
  expect(() => readResult('<pre id="result"></pre>')).toThrow("no result");
  expect(() => readResult(dom({ ...whole, checked: 3 }))).toThrow("3 of 4");
  expect(() => readResult(dom({ ...whole, checked: 0, stories: 0 }))).toThrow();
  expect(() => readResult(dom({ ...whole, error: "boom" }))).toThrow("boom");
});

test("the page turns no axe rule off", () => {
  const source = page.toString() + require("node:fs").readFileSync(new URL("./a11y.ts", import.meta.url), "utf8");
  for (const word of ["runOnly", "enabled: false", "configure(", "disableRules"]) expect(source.includes(word), word).toBe(false);
});
