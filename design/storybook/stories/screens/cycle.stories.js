// Hand-written, and it holds nothing of its own. A cycle of work shown with cake's parts: a goal is
// a cake, a step is a slice (on its goal's own screen, a pull request card), what needs you is the cake of the day. Every drawing is a fragment
// `cake ui parts` wrote, what a drawing shows is said in the part's own words (parts.json), the
// layout is ui.css's (.window, .shelf, .stand, .slices, as crates/cake/src/ui.rs writes them), and
// the cycle is a made-up one in cycle.data.json. design/check-literals.sh holds this file to that.
import dayANeed from "../../../parts/day.a-need.html?raw";
import dayNothingNeedsYou from "../../../parts/day.nothing-needs-you.html?raw";
import cakeWhole from "../../../parts/cake.whole.html?raw";
import cakeScored from "../../../parts/cake.scored.html?raw";
import cakeOpen from "../../../parts/cake.open.html?raw";
import cakeNearlyGone from "../../../parts/cake.nearly-gone.html?raw";
import cakeOnItsStand from "../../../parts/cake.on-its-stand.html?raw";
import cardMerged from "../../../parts/slice-card.merged.html?raw";
import cardOpen from "../../../parts/slice-card.open.html?raw";
import cardFailing from "../../../parts/slice-card.failing.html?raw";
import cardDraft from "../../../parts/slice-card.draft.html?raw";
import cardPlanned from "../../../parts/slice-card.planned.html?raw";
import rotaryFirstScreen from "../../../parts/rotary.first-screen.html?raw";
import parts from "../../../parts/parts.json";
import { htmlEscape, LISTS } from "../../scripts/guide.mjs";
import cycle from "./cycle.data.json";

const FRAGMENTS = {
  "cake.whole": cakeWhole,
  "cake.scored": cakeScored,
  "cake.open": cakeOpen,
  "cake.nearly-gone": cakeNearlyGone,
  "cake.on-its-stand": cakeOnItsStand,
  "slice-card.merged": cardMerged,
  "slice-card.open": cardOpen,
  "slice-card.failing": cardFailing,
  "slice-card.draft": cardDraft,
  "slice-card.planned": cardPlanned,
};

/** A part by name and state: its fragment, and what parts.json says it shows. A name the fixture
    gets wrong stops the story (and the accessibility check), never draws a gap. */
function part(name, state) {
  const id = `${name}.${state}`;
  const told = parts.find((p) => p.name === name && p.state === state);
  if (!FRAGMENTS[id] || !told) throw new Error(`${id}: the screen has no such part`);
  // served under a sub-path, as the generated component stories are (scripts/generate-stories.mjs)
  return { html: FRAGMENTS[id].replaceAll('"/assets/', '"./assets/'), says: told.description };
}

function shelf(goals) {
  const cakes = goals.map((g) => {
    const cake = part("cake", g.cake);
    return (
      `<li><a class="cake" href="${htmlEscape(g.href)}">${cake.html}` +
      `<span class="cake-name">${htmlEscape(g.name)}</span><span class="vh">: ${htmlEscape(cake.says)}</span></a></li>`
    );
  });
  return `<h2 class="vh">On the shelf</h2><ul class="shelf" role="list">${cakes.join("")}</ul>`;
}

function windowWith(day) {
  return (
    `<div class="cake-story"><h1>${htmlEscape(cycle.name)}</h1>` +
    `<div class="window">${day}${shelf(cycle.shelf)}<div class="foot">${rotaryFirstScreen}</div></div></div>`
  );
}

function stand(goal) {
  const cake = part("cake", goal.cake);
  // each step is a pull request card, whole: its sticker, number, badges and title are the part's own
  const cards = goal.steps.map((state) => part("slice-card", state).html);
  const list = LISTS["slice-card"];
  return (
    `<div class="cake-story"><h1>${htmlEscape(goal.name)}</h1>` +
    `<div class="stand">${cake.html}<span class="vh">${htmlEscape(cake.says)}</span>` +
    `${list.open}${cards.join("")}${list.close}</div></div>`
  );
}

export default { title: "Screens/Cycle" };

export const Now = {
  render: () => windowWith(dayANeed),
};

export const NothingNeedsYou = {
  render: () => windowWith(dayNothingNeedsYou),
};

export const AGoal = {
  render: () => stand(cycle.goal),
};
