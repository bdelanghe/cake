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
//!   `design/storybook/`'s story generator reads;
//! - `generator.json`: the recipe's layers, moods and rules, for the Recipe and Rules pages.
//!
//! This verb is left out of `main.rs`'s `USAGE` string on purpose: it is a tool for the design
//! build, not part of the day-to-day verb list. `docs/reference.md` documents it.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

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

/// A list of drawings, each with the word it shows.
fn shown(items: impl Iterator<Item = (String, String)>) -> String {
    let items: String = items.map(|(svg, word)| format!("<li>{svg}<span>{word}</span></li>")).collect();
    format!("<ul class=\"cake-parts\" role=\"list\">{items}</ul>")
}

/// The parts the generator picks from: one fragment a layer, every part of its list drawn on one
/// made-up cake, and one of the moods.
fn generator() -> Vec<Part> {
    const NAME: &str = "bakery/sample";
    let mut v: Vec<Part> = art::LAYERS
        .iter()
        .map(|l| {
            let clash = if l.clash.is_empty() { String::new() } else { format!(" Clash: {}.", l.clash) };
            part(
                "generator",
                l.name,
                &format!("The layer {}: {}. Its parts: {}.{clash}", l.name, l.says, l.parts.join(", ")),
                shown(l.parts.iter().filter_map(|p| {
                    let look = Look::of(NAME).showing(l.name, p)?;
                    Some((art::cake_svg(&slices(0, 3), &look, "cake-art"), (*p).to_string()))
                })),
            )
        })
        .collect();
    let moods = [slices(0, 0), slices(0, 3), slices(1, 2), slices(3, 0)];
    let told: Vec<String> = art::MOODS.iter().map(|(m, when, does)| format!("{m}: {when}, {does}")).collect();
    v.push(part(
        "generator",
        "mood",
        &format!("The same cake in each mood. A mood comes from its slices, never from the hash. {}.", told.join("; ")),
        shown(art::MOODS.iter().zip(&moods).map(|((m, ..), s)| {
            (art::cake_svg(s, &Look::of(NAME), "cake-art"), (*m).to_string())
        })),
    ));
    v
}

/// The recipe as data, from the lists the drawings are made with: what `generator.json` holds.
fn recipe() -> Value {
    json!({
        "recipe": art::RECIPE,
        "layers": art::LAYERS.iter().map(|l| json!({"name": l.name, "says": l.says, "clash": l.clash, "parts": l.parts})).collect::<Vec<_>>(),
        "moods": art::MOODS.iter().map(|(name, when, does)| json!({"name": name, "when": when, "does": does})).collect::<Vec<_>>(),
        "rules": art::RULES.iter().map(|r| json!({"name": r.name, "says": r.says, "kept_by": {"file": r.kept_by.0, "test": r.kept_by.1}})).collect::<Vec<_>>(),
    })
}

/// Every part `cake ui parts` writes.
pub fn parts() -> Vec<Part> {
    let mut v = components();
    v.extend(generator());
    v
}

/// The components the pages are made of.
fn components() -> Vec<Part> {
    let look = Look::of("empathic/toolpath");
    vec![
        // cake: one drawing function, four states of being sliced
        part(
            "cake",
            "whole",
            "A cake with no plan: whole, nothing scored on its icing, its face fast asleep.",
            art::cake_svg(&slices(0, 0), &look, "cake-art"),
        ),
        part(
            "cake",
            "scored",
            "A cake with five planned slices and none served: whole, scored with dashed lines, wide awake with both arms up.",
            art::cake_svg(&slices(0, 5), &look, "cake-art"),
        ),
        part(
            "cake",
            "open",
            "A cake with two of five slices served: a piece gone, the rainbow layers showing on the cut, its face winking.",
            art::cake_svg(&slices(2, 3), &look, "cake-art"),
        ),
        part(
            "cake",
            "nearly-gone",
            "A cake with every slice served: most of it gone, its face beaming.",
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
            "The cake of the day: the same cake, wearing a crown, with sparkles around it.",
            art::cake_svg(&slices(1, 4), &Look::epic("empathic/toolpath"), "cake-art epic"),
        ),
        // slice: its state is a shape
        part(
            "slice",
            "served",
            "A served slice: happy on a plate, holding a fork, a solid outline.",
            art::slice_svg(SliceState::Served, &look),
        ),
        part(
            "slice",
            "planned",
            "A planned slice: peeking out and waiting, no plate, a dashed outline; it has not left the cake.",
            art::slice_svg(SliceState::Planned, &look),
        ),
        // baker: a face under a chef's hat, from a hash of the baker's name
        part("baker", "empathic", "The baker empathic.", art::baker_svg("empathic")),
        part("baker", "bdelanghe", "The baker bdelanghe.", art::baker_svg("bdelanghe")),
        // lettering: a baker's name, drawn as a bakehouse sign
        part(
            "lettering",
            "oven",
            "A baker's name piped in icing on a bakehouse sign.",
            art::lettering_svg("oven").unwrap_or_default(),
        ),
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
        // day: the cake of the day as the first screen shows it, with something that needs him and
        // with nothing
        part(
            "day",
            "a-need",
            "The cake of the day with something that needs you: the cake, its loud name, a few words, one link to what needs you.",
            ui::day_html(Some(&ui::Need {
                rule: 2,
                repo: "empathic/toolpath".to_string(),
                name: "toolpath".to_string(),
                href: "/c/empathic/toolpath".to_string(),
                slices: slices(1, 4),
                short: "behind main".to_string(),
                what: "The wip of empathic/toolpath is 3 commits behind main, so no slice can be served. Next: run cake stand, which moves the wip onto main.".to_string(),
            })),
        ),
        part(
            "day",
            "nothing-needs-you",
            "The cake of the day when nothing needs you: a cake and three words, no link.",
            ui::day_html(None),
        ),
        // difference: one difference from GitHub, in full, as the slice page shows it
        part(
            "difference",
            "field",
            "A difference in a plain field: both sides stated in words.",
            ui::diff_detail(&json!({"slice": "pr/core", "field": "title", "cake": "feat: <ids>", "github": "feat: ids & more"})),
        ),
        part(
            "difference",
            "body",
            "A body difference: both whole texts, cake's then GitHub's, never truncated.",
            ui::diff_detail(&json!({"slice": "pr/core", "field": "body", "cake": "a short body", "github": "a longer body on GitHub, with <notes> & edits"})),
        ),
        // changeling-diff: the one link out to a wip's diff
        part(
            "changeling-diff",
            "with-base",
            "The link to a wip's diff in Changeling, against a known base.",
            ui::changeling_diff("empathic/toolpath", Some("main"), "wip/empathic"),
        ),
        part(
            "changeling-diff",
            "default-branch",
            "The link to a wip's diff in Changeling when no base is known: against the default branch.",
            ui::changeling_diff("empathic/toolpath", None, "wip/empathic"),
        ),
        // plain-error: a verb that fails is one plain sentence, never its output
        part(
            "plain-error",
            "missing-file",
            "A part of a page that cannot be shown, said in one plain sentence.",
            ui::plain_error("The plan", &"No such file or directory (os error 2)"),
        ),
        // status-mark: the small marks beside a state's word
        part(
            "status-mark",
            "pinned",
            "The pinned mark: a lock.",
            ui::mark("mark-pinned.png", "lock icon"),
        ),
        part(
            "status-mark",
            "iced",
            "The iced mark: a check mark.",
            ui::mark("mark-iced.png", "check mark icon"),
        ),
        part(
            "status-mark",
            "fridge",
            "The fridge mark: a snowflake.",
            ui::mark("mark-fridge.png", "snowflake icon"),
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
    ]
}

/// Writes `ui.css`, one fragment file per [`Part`], `parts.json` and `generator.json` under `out`; returns the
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
    fs::write(out.join("generator.json"), format!("{}\n", serde_json::to_string_pretty(&recipe())?))
        .with_context(|| format!("writing {out:?}/generator.json"))?;
    Ok(ps)
}
