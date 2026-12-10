// The token knobs every story carries: built from design/tokens.json by tokens-lib.ts's
// tokenControls (the same pure module gen-tokens.ts renders tokens.css with), never typed here.
// Turning one sets that token's custom property on <html>, so the story redraws with cake's own
// rules reading the new value. Colour knobs offer only chip colours, and tap targets and text have
// floors, so no setting a knob allows can fail WCAG AA (design/gen-tokens.test.ts holds that).
import type { ArgTypes, Args, Decorator } from "@storybook/html";
import tokensJson from "../../tokens.json";
import { type TokenControl, type Tokens, tokenControls } from "../../tokens-lib.ts";

const controls: TokenControl[] = tokenControls(tokensJson as unknown as Tokens);

const CATEGORY = { motion: "motion tokens", size: "size tokens", colour: "chip colour tokens" };

export const tokenArgTypes: ArgTypes = Object.fromEntries(
  controls.map((c) => [
    c.name,
    {
      name: `--${c.name}`,
      description: c.unit ? `${c.description} (${c.unit})` : c.description,
      table: { category: CATEGORY[c.category] },
      control: c.options
        ? { type: "select" }
        : { type: "range", min: c.range!.min, max: c.range!.max, step: c.range!.step },
      ...(c.options ? { options: c.options } : {}),
    },
  ]),
);

export const tokenArgs: Args = Object.fromEntries(controls.map((c) => [c.name, c.value]));

/** Writes every knob that differs from its token onto <html>, and clears the rest, so switching
 * stories or resetting the controls returns to tokens.css exactly. */
export const withTokenArgs: Decorator = (story, ctx) => {
  const root = document.documentElement;
  for (const c of controls) {
    const v = ctx.args[c.name];
    if (v === undefined || v === c.value) root.style.removeProperty(`--${c.name}`);
    else root.style.setProperty(`--${c.name}`, `${v}${c.unit}`);
  }
  return story();
};
