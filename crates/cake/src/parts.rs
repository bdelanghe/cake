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
//! - `generator.json`: the recipe's layers, moods and rules, for the Recipe and Rules pages;
//! - `guide.json`: when to use each component, and what to do and not do with it.
//!
//! This verb is left out of `main.rs`'s `USAGE` string on purpose: it is a tool for the design
//! build, not part of the day-to-day verb list. `docs/reference.md` documents it.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::mascots;
use crate::ui;
use crate::ui::art::{self, Look, PrState, SliceState};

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

/// One line of guidance for a component.
struct Line {
    kind: &'static str,
    says: &'static str,
    /// a file, and what it says or the name of the test in it that holds the line; `tests/parts.rs`
    /// fails when the file no longer has those words
    from: (&'static str, &'static str),
    /// the source does not say this in so many words: it follows from what it says
    derived: bool,
}

const WHEN: &str = "when to use";
const DO: &str = "do";
const DONT: &str = "don't";
const ART: &str = "crates/cake/src/ui/art.rs";
const UI: &str = "crates/cake/src/ui.rs";
const UI_TESTS: &str = "crates/cake/tests/ui.rs";
const MASCOTS: &str = "crates/cake/src/mascots.rs";

const fn says(kind: &'static str, says: &'static str, file: &'static str, words: &'static str) -> Line {
    Line { kind, says, from: (file, words), derived: false }
}

const fn derived(kind: &'static str, says: &'static str, file: &'static str, words: &'static str) -> Line {
    Line { kind, says, from: (file, words), derived: true }
}

/// When to use each component, and what to do and not do with it: only what a rule or the code
/// already holds.
const GUIDE: [(&str, &[Line]); 16] = [
    (
        "cake",
        &[
            derived(WHEN, "To show one repository, and where its slices stand.", ART, "A cake is really sliced. Every served slice is a piece gone from the top tier"),
            says(DO, "Put the words beside it. They carry every fact; the drawing is hidden from a screen reader.", ART, "Every drawing is decoration (`aria-hidden`): the words beside it, seen or only heard, carry"),
            says(DONT, "Pick a part by hand, or draw one for one project.", ART, "Nobody picks, and nothing is drawn for one project."),
            says(DONT, "Give a drawing a colour of its own. It names tokens.", ART, "a_cake_holds_no_colour_of_its_own_only_names"),
        ],
    ),
    (
        "cake-of-the-day",
        &[
            says(WHEN, "Once, for the first thing that needs attention.", UI, "The cake of the day: the first thing that needs him"),
            says(DO, "Keep it the repository's own cake. Only the crown, the sparkles and the empty hands are new.", ART, "the_cake_of_the_day_is_the_same_cake_with_a_crown_and_sparkles"),
            says(DONT, "Crown any other cake.", ART, "Only the cake of the day is crowned."),
        ],
    ),
    (
        "slice",
        &[
            derived(WHEN, "For one slice of a plan, in the list on its cake's screen.", UI_TESTS, "a_cake_screen_lists_as_many_slices_as_the_budget_leaves_each_drawn_and_a_link"),
            says(DO, "Show its state as a shape, not only a colour.", ART, "a_slice_is_drawn_by_its_state_in_shape_not_only_colour"),
            says(DONT, "Put a planned slice on a plate. It has not left the cake.", ART, "plate, because it has not left the cake."),
        ],
    ),
    (
        "slice-card",
        &[
            says(WHEN, "For one slice of a plan as a pull request, in the list on its cake's screen.", UI, "One slice of a cake screen as a pull request card"),
            says(DO, "Say the state in a word beside the sticker.", ART, "the badge beside it says the state"),
            says(DONT, "Tell a state by the sticker's colour alone.", ART, "so no state is told by colour alone"),
        ],
    ),
    (
        "baker",
        &[
            says(WHEN, "On a baker's door, beside the name.", UI, "drawn as a face under a chef's hat beside the name"),
            derived(DO, "Give the door words: every link has some.", UI_TESTS, "a link with no words"),
            says(DONT, "Add a door past the limit. One door leads to all the bakers.", UI, "one door to all the bakers when there are more"),
        ],
    ),
    (
        "lettering",
        &[
            derived(WHEN, "For a baker's name on a door.", UI, "a name with a drawn sign shows the sign, and keeps its real text for a screen reader"),
            says(DO, "Keep the name beside it as text.", ART, "a drawing, so the page keeps the name beside it as text for a screen reader."),
            says(DONT, "Pipe a name it has no letter for, or one too long. That name is set in plain type.", ART, "a_name_is_piped_on_a_sign_or_left_to_plain_type"),
        ],
    ),
    (
        "rotary",
        &[
            says(WHEN, "When there is more than one screen. With one, there is no rotary.", UI, "Nothing at all when there is"),
            says(DO, "Name what turns, for a screen reader.", UI, "names what turns"),
            says(DONT, "Say how many more there are.", UI, "Always more, never how many."),
            derived(DONT, "Link past the last screen. It is not found.", UI_TESTS, "a_screen_past_the_end_of_a_rotary_is_not_found"),
        ],
    ),
    (
        "day",
        &[
            derived(WHEN, "First in the window, before the shelf.", UI_TESTS, "the_window_shows_the_cake_of_the_day_first_and_three_drawn_cakes_a_screen"),
            says(DO, "Make the whole of it one link with a short name, and put the full sentence beside it as its description.", UI, "that says everything. That link's name for a screen reader is one short line: the shout, the"),
            says(DONT, "Link it when nothing needs you. It is a cake and three words.", UI, "short and nothing is lost. With nothing that needs him, a cake and three words, and no link."),
        ],
    ),
    (
        "difference",
        &[
            says(WHEN, "On a slice's page, for one difference from GitHub, in full.", UI, "The same difference, in full, for the slice page"),
            says(DO, "State both sides in words.", UI, "anything else states both sides in words."),
            says(DONT, "Cut a body short. Both texts are whole.", UI, "(never truncated)"),
            says(DONT, "Show the raw JSON value.", UI, "One side of a difference, in words: never the raw JSON value."),
        ],
    ),
    (
        "changeling-diff",
        &[
            says(WHEN, "To link to the diff of a branch.", UI, "A link to the diff of `branch` in Changeling"),
            says(DO, "Name the repository in the link's text, so a list of them reads apart.", UI, "The link text names the repository, so a list of them reads apart."),
            derived(DONT, "Make up a base. With none known, it is the default branch.", UI, "the repository's default branch (Changeling's compare with the base left out)."),
        ],
    ),
    (
        "plain-error",
        &[
            says(WHEN, "When a cake command fails for a target.", UI, "What a page says when a cake command fails for a target"),
            says(DO, "Say one plain sentence that names the missing part.", UI, "one plain sentence naming the part that is"),
            says(DONT, "Put the command's own output on the page.", UI_TESTS, "a_target_that_cannot_be_read_says_so_in_a_sentence_not_in_command_output"),
        ],
    ),
    (
        "status-mark",
        &[
            says(WHEN, "Beside the word for pinned, iced or fridge.", UI, "the status marks (lock = pinned, check = iced, snowflake = fridge)"),
            says(DO, "Say what the picture is; the word beside it says what it means.", UI, "A status mark with its own alt text (a screen reader says what the picture is; the word beside"),
            derived(DONT, "Leave its alt text empty.", UI_TESTS, "the_favicon_and_status_marks_are_served_and_every_image_has_alt_text"),
        ],
    ),
    (
        "mark",
        &[
            derived(WHEN, "Where cake shows itself, as an image.", "design/storybook/stories/docs/mark.stories.js", "the rainbow palette used everywhere cake shows itself"),
            says(DO, "Say what the picture is, except beside the shop's name, where it is decoration.", UI_TESTS, "the_favicon_and_status_marks_are_served_and_every_image_has_alt_text"),
            says(DONT, "Inline two marks on one page. Their ids collide.", "design/storybook/stories/docs/mark.stories.js", "inlining both SVGs on one page would make those ids"),
        ],
    ),
    (
        "cake-maker",
        &[
            says(WHEN, "On /how, acting out a step, and in the credits. No cake's page places one yet.", MASCOTS, "each acted out by the next member of the whole cast"),
            says(DO, "Say the drawing in words beside it. The drawing itself is hidden from a screen reader.", MASCOTS, "the member's `alt` is said in words beside it"),
            says(DONT, "Pick a cake's baker by hand. The cake's name picks one, so one cake keeps one baker.", MASCOTS, "The cake's name picks one member, so"),
        ],
    ),
    (
        "how",
        &[
            derived(WHEN, "On /how: the steps in order, then who the cake makers are.", MASCOTS, "First the steps in order, three a"),
            says(DO, "Keep three steps a screen, each drawn big with its sentence.", MASCOTS, "holds: three, each drawn big with its sentence."),
            says(DONT, "Put more than four credits on a screen. A credit carries its licence in full.", MASCOTS, "four small portraits, since a credit"),
        ],
    ),
    (
        "generator",
        &[
            says(WHEN, "To show the parts in the design system. In the shop, nobody picks.", ART, "The shop never calls this: there, nobody picks."),
            says(DO, "Add a part as a word in its list and a shape, or a colour rule, of the same name.", ART, "Adding a part is adding a word here and a"),
            says(DONT, "Change the recipe's name, except to reshuffle every cake on purpose.", ART, "Change it only to reshuffle every cake"),
        ],
    ),
];

/// [`GUIDE`] as data: what `guide.json` holds.
fn guide() -> Value {
    let line = |l: &Line| json!({"kind": l.kind, "says": l.says, "derived": l.derived, "from": {"file": l.from.0, "words": l.from.1}});
    GUIDE.iter().map(|(name, lines)| json!({"name": name, "lines": lines.iter().map(line).collect::<Vec<_>>()})).collect()
}

/// Every part `cake ui parts` writes.
pub fn parts() -> Vec<Part> {
    let mut v = components();
    v.extend(generator());
    v.extend(cake_makers());
    v.extend(how());
    v
}

/// The components the pages are made of.
fn components() -> Vec<Part> {
    let look = Look::of("sugarplum/teacake");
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
        // the drawing at the size its own screen gives it (`.cake-art.big`); its slices are the five `slice-card`
        // states below, four of them with a pull request, so a screen can place the cake above exactly its cards
        part(
            "cake",
            "on-its-stand",
            "A cake on its stand, with four of five slices served: the same cake, drawn big above its slices on its own screen.",
            art::cake_svg(&slices(4, 1), &look, "cake-art big"),
        ),
        // cake of the day: the same cake at its grandest
        part(
            "cake-of-the-day",
            "default",
            "The cake of the day: the same cake, wearing a crown, with sparkles around it.",
            art::cake_svg(&slices(1, 4), &Look::epic("sugarplum/teacake"), "cake-art epic"),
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
        // slice card: one slice as a pull request, by the function the cake's own screen writes its list with. Each
        // fragment is a bare list item, as on the page; the list around it is the page's (`ul.slices`), and a story's.
        part(
            "slice-card",
            "merged",
            "A pull request card, merged: a sticker, number 148, the words merged and checks passing, then the title.",
            ui::pr_card("/t/0/s/weigh", PrState::Merged, Some((148, "checks passing")), "Weigh the flour", false, ""),
        ),
        part(
            "slice-card",
            "open",
            "A pull request card, open and pinned: a sticker, number 149, the words open, checks passing and pinned, then the title.",
            ui::pr_card("/t/0/s/whisk", PrState::Open, Some((149, "checks passing")), "Whisk the eggs", true, ""),
        ),
        part(
            "slice-card",
            "failing",
            "A pull request card whose checks fail: a sticker, number 150, the words failing and checks failing, then the title.",
            ui::pr_card("/t/0/s/fold", PrState::Failing, Some((150, "checks failing")), "Fold in the butter", false, ""),
        ),
        part(
            "slice-card",
            "draft",
            "A pull request card, a draft: a sticker, number 151, the words draft and checks not fetched, then the title.",
            ui::pr_card("/t/0/s/line", PrState::Draft, Some((151, "checks not fetched")), "Line the tin <with paper>", false, ""),
        ),
        part(
            "slice-card",
            "planned",
            "A card for a slice with no pull request yet: a dashed sticker, the word planned, then the title.",
            ui::pr_card("/t/0/s/light", PrState::Planned, None, "Light the oven", false, ""),
        ),
        // baker: a face under a chef's hat, from a hash of the baker's name
        part("baker", "sugarplum", "The baker sugarplum.", art::baker_svg("sugarplum")),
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
            ui::rotary("/?baker=sugarplum", 1, true, "cakes by <sugarplum>"),
        ),
        part(
            "rotary",
            "middle-screen",
            "The rotary between screens: an arrow back and an arrow on.",
            ui::rotary("/?baker=sugarplum", 2, true, "cakes by <sugarplum>"),
        ),
        // day: the cake of the day as the first screen shows it, with something that needs him and
        // with nothing
        part(
            "day",
            "a-need",
            "The cake of the day with something that needs you: the cake, why it needs you, shouted, a few words, one link to what needs you.",
            ui::day_html(Some(&ui::Need {
                rule: 2,
                repo: "sugarplum/teacake".to_string(),
                name: "teacake".to_string(),
                href: "/c/sugarplum/teacake".to_string(),
                slices: slices(1, 4),
                loud: "3 COMMITS BEHIND!".to_string(),
                short: "behind main".to_string(),
                line: "3 behind main, standing pending".to_string(),
                act: "Open the cake".to_string(),
                what: "The wip of sugarplum/teacake is 3 commits behind main, so no slice can be served. Standing it on main is fleet work, not yours, and it is pending.".to_string(),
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
            ui::changeling_diff(Some("https://changeling.example"), "sugarplum/teacake", Some("main"), "wip/sugarplum")
                .unwrap_or_default(),
        ),
        part(
            "changeling-diff",
            "default-branch",
            "The link to a wip's diff in Changeling when no base is known: against the default branch.",
            ui::changeling_diff(Some("https://changeling.example"), "sugarplum/teacake", None, "wip/sugarplum")
                .unwrap_or_default(),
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

/// One part per cake maker in the cast, each drawn by `mascots::figure`: the drawing, then what it
/// says it is doing. No page places a figure yet (only `/how` draws cake makers), and a head baker
/// is drawn here like the rest, though no cake's name picks one. A part's description is the
/// member's own `alt`, the words a screen reader hears for the drawing.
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
            "The first screen of how cake works: three steps, each with its number, its sentence, the cake verb that does it or that none does yet, and a cake maker acting it out.",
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
    fs::write(out.join("guide.json"), format!("{}\n", serde_json::to_string_pretty(&guide())?))
        .with_context(|| format!("writing {out:?}/guide.json"))?;
    Ok(ps)
}
