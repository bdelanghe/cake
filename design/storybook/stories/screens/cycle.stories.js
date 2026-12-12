// Hand-written, and it holds nothing of its own. A cycle of work shown with cake's parts: a goal is
// a cake, a step is a slice, what needs you is the cake of the day. Every drawing is a fragment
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
import sliceServed from "../../../parts/slice.served.html?raw";
import slicePlanned from "../../../parts/slice.planned.html?raw";
import markPinned from "../../../parts/status-mark.pinned.html?raw";
import markIced from "../../../parts/status-mark.iced.html?raw";
import markFridge from "../../../parts/status-mark.fridge.html?raw";
import rotaryFirstScreen from "../../../parts/rotary.first-screen.html?raw";
import parts from "../../../parts/parts.json";
import { htmlEscape } from "../../scripts/guide.mjs";
import cycle from "./cycle.data.json";

const FRAGMENTS = {
  "cake.whole": cakeWhole,
  "cake.scored": cakeScored,
  "cake.open": cakeOpen,
  "cake.nearly-gone": cakeNearlyGone,
  "cake.on-its-stand": cakeOnItsStand,
  "slice.served": sliceServed,
  "slice.planned": slicePlanned,
  "status-mark.pinned": markPinned,
  "status-mark.iced": markIced,
  "status-mark.fridge": markFridge,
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
  const steps = goal.steps.map((s) => {
    const slice = part("slice", s.slice);
    const mark = s.mark ? `${part("status-mark", s.mark).html} ` : "";
    return (
      `<li><a class="slice" href="${htmlEscape(s.href)}">${slice.html}` +
      `<span class="slice-name">${mark}${htmlEscape(s.name)}</span><span class="vh">: ${htmlEscape(slice.says)}</span></a></li>`
    );
  });
  return (
    `<div class="cake-story"><h1>${htmlEscape(goal.name)}</h1>` +
    `<div class="stand">${cake.html}<span class="vh">${htmlEscape(cake.says)}</span>` +
    `<ul class="slices" role="list">${steps.join("")}</ul></div></div>`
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
