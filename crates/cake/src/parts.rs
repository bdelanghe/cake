//! `cake ui parts`: one HTML fragment per component and state, rendered by the exact Rust
//! functions `cake serve ui`'s pages call (`ui.rs`), from fixtures here, so a Storybook story
//! can never disagree with the real page: both call the same code. cake's own CSS (the generated
//! tokens plus the component rules) ships alongside the fragments as `ui.css`, so Storybook does
//! not re-type a rule by hand.
//!
//! Writes, under `--out DIR`:
//! - `ui.css`: [`ui::CSS`] verbatim;
//! - one `<name>.<state>.html` file per [`Part`] in [`parts`];
//! - `parts.json`: the same list as JSON (`name`, `state`, `file`, `description`), the one file
//!   `design/storybook/`'s story generator reads.
//!
//! This verb is left out of `main.rs`'s `USAGE` string on purpose: it is a tool for the design
//! build, not part of the day-to-day verb list. `docs/reference.md` documents it.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::mascots;
use crate::ui;
use crate::ui::art::{self, Look, SliceState};

/// One rendered fragment: `name` groups states of the same component (`Components/<name>` in
/// Storybook); `state` is the variant; `file` is where it was written, relative to `--out`;
/// `description` is the one-line caption a screen reader gets too (every story's canvas needs a
/// text alternative of what it shows).
pub struct Part {
    pub name: String,
    pub state: String,
    pub file: String,
    pub description: String,
    pub html: String,
}

fn part(name: &str, state: &str, description: &str, html: String) -> Part {
    Part {
        name: name.to_string(),
        state: state.to_string(),
        file: format!("{name}.{state}.html"),
        description: description.to_string(),
        html,
    }
}

/// A cake's slices for a drawing: `served` gone from the cake, `planned` still in it.
fn slices(served: usize, planned: usize) -> Vec<SliceState> {
    let mut v = vec![SliceState::Served; served];
    v.extend(vec![SliceState::Planned; planned]);
    v
}

/// Every part `cake ui parts` writes.
pub fn parts() -> Vec<Part> {
    let look = Look::of("empathic/toolpath");
    let mut v = vec![
        // cake: one drawing function, four states of being sliced
        part(
            "cake",
            "whole",
            "A cake with no plan: whole, nothing scored on its icing.",
            art::cake_svg(&slices(0, 0), &look, "cake-art"),
        ),
        part(
            "cake",
            "scored",
            "A cake with five planned slices and none served: whole, scored with dashed lines.",
            art::cake_svg(&slices(0, 5), &look, "cake-art"),
        ),
        part(
            "cake",
            "open",
            "A cake with two of five slices served: a piece gone, the rainbow layers showing on the cut.",
            art::cake_svg(&slices(2, 3), &look, "cake-art"),
        ),
        part(
            "cake",
            "nearly-gone",
            "A cake with every slice served: most of it gone.",
            art::cake_svg(&slices(5, 0), &look, "cake-art"),
        ),
        part(
            "cake",
            "another-name",
            "The cake of another repository: a cake is built from a hash of its name.",
            art::cake_svg(&slices(1, 2), &Look::of("bdelanghe/cake"), "cake-art"),
        ),
        // cake of the day: the same cake at its grandest
        part(
            "cake-of-the-day",
            "default",
            "The cake of the day: five tiers on a stand, a crown, a heart, odd toppings and sparkles.",
            art::cake_svg(&slices(1, 4), &Look::epic("empathic/toolpath"), "cake-art epic"),
        ),
        // slice: its state is a shape
        part(
            "slice",
            "served",
            "A served slice: on a plate with a fork beside it, a solid outline.",
            art::slice_svg(SliceState::Served, &look),
        ),
        part(
            "slice",
            "planned",
            "A planned slice: no plate, a dashed outline; it has not left the cake.",
            art::slice_svg(SliceState::Planned, &look),
        ),
        // baker: a face under a chef's hat, from a hash of the baker's name
        part("baker", "empathic", "The baker empathic.", art::baker_svg("empathic")),
        part("baker", "bdelanghe", "The baker bdelanghe.", art::baker_svg("bdelanghe")),
        // rotary: always more, never how many
        part(
            "rotary",
            "first-screen",
            "The rotary on a first screen: one round arrow, on to more.",
            ui::rotary("/?baker=empathic", 1, true, "cakes by <empathic>"),
        ),
        part(
            "rotary",
            "middle-screen",
            "The rotary between screens: an arrow back and an arrow on.",
            ui::rotary("/?baker=empathic", 2, true, "cakes by <empathic>"),
        ),
        // mark: the brand image, at the shop window's size and inline beside a word
        part(
            "mark",
            "large",
            "The cake mark: a slice of rainbow layer cake with white icing and sprinkles.",
            ui::mark_img("mark-lg", "mark.svg", ui::MARK_ALT),
        ),
        part(
            "mark",
            "inline",
            "The cake mark at the size of the text beside it.",
            ui::mark_img("mark", "mark.svg", ui::MARK_ALT),
        ),
    ];
    v.extend(cake_makers());
    v.extend(how());
    v
}

/// One part per cake maker in the cast, each drawn by `mascots::figure` the way a cake's page
/// places it: the drawing, then what it says it is doing. Its description is its own `alt`, the
/// words a screen reader hears for the drawing on the real page.
fn cake_makers() -> Vec<Part> {
    let ice = mascots::step("ice").expect("how.toml has an ice step");
    mascots::cast()
        .iter()
        .map(|m| {
            let html = mascots::figure(m, &mascots::callout(m, ice, "lemon-drizzle"));
            part("cake-maker", &m.key, &m.alt, html)
        })
        .collect()
}

/// `/how`'s two kinds of screen: its first screen of steps, and its first screen of credits.
fn how() -> Vec<Part> {
    let steps = mascots::how_html(1).expect("/how has a first screen");
    let credits =
        mascots::how_html(mascots::how_step_screens() + 1).expect("/how has a credits screen");
    vec![
        part(
            "how",
            "steps",
            "The first screen of how cake works: three steps, each with its number, its sentence, the cake verb that does it, and a cake maker acting it out.",
            steps,
        ),
        part(
            "how",
            "credits",
            "The first screen of who the cake makers are: each one drawn, with its name, whose it is, and its licence.",
            credits,
        ),
    ]
}

/// Writes `ui.css`, one fragment file per [`Part`], and `parts.json` under `out`; returns the
/// parts written (so the caller can report a count without re-reading the directory).
pub fn write(out: &Path) -> Result<Vec<Part>> {
    fs::create_dir_all(out).with_context(|| format!("creating {out:?}"))?;
    fs::write(out.join("ui.css"), ui::CSS).with_context(|| format!("writing {out:?}/ui.css"))?;
    let ps = parts();
    for p in &ps {
        fs::write(out.join(&p.file), &p.html).with_context(|| format!("writing {out:?}/{}", p.file))?;
    }
    let index: Vec<Value> = ps
        .iter()
        .map(|p| json!({"name": p.name, "state": p.state, "file": p.file, "description": p.description}))
        .collect();
    fs::write(out.join("parts.json"), format!("{}\n", serde_json::to_string_pretty(&index)?))
        .with_context(|| format!("writing {out:?}/parts.json"))?;
    Ok(ps)
}
