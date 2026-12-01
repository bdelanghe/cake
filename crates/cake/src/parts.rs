//! `cake ui parts`: one HTML fragment per component and state, rendered by the exact Rust
//! functions `cake serve ui`'s pages call (`ui.rs`), from fixtures here — so a Storybook story
//! can never disagree with the real page, because both call the same code. cake's own CSS
//! (tokens plus component rules) ships alongside the fragments as `ui.css`, so Storybook does
//! not have to re-type `.card`/`.chip`/... by hand.
//!
//! Writes, under `--out DIR`:
//! - `ui.css`: [`ui::CSS`] verbatim;
//! - one `<name>.<state>.html` file per [`Part`] in [`parts`];
//! - `parts.json`: the same list as JSON (`name`, `state`, `file`, `description`) — the one file
//!   `design/storybook/`'s story generator reads.
//!
//! This verb is deliberately left out of `main.rs`'s `USAGE` string: cake has no notion of a
//! "hidden" subcommand (no clap, just a hand-rolled `match` on `argv`), so leaving it off the
//! printed help is the nearest honest equivalent — `cake ui parts --out DIR` still works, it is
//! just not advertised as part of the day-to-day verb list.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::ui;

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

/// Every part `cake ui parts` writes. Fixture text leans on `<`, `&` and `"` on purpose (a
/// screen name of `bdelanghe <ci>`, a title with `&`) so the parts test can prove escaping
/// survives the round trip: a fragment must never carry that markup unescaped.
pub fn parts() -> Vec<Part> {
    let mut v = Vec::new();

    // target-card / repo-card: one renderer (`Ui::shop_card`), varying whether the repo already
    // has a cake plan here and whether it is public or private.
    let with_plan = json!({
        "repo": "cake-design", "private": false, "status": "ahead", "ahead_by": 3, "behind_by": 0,
        "default_branch": "main", "last_commit": "2026-11-30", "pushed_at": "2026-11-30",
        "prs_ready": 2, "prs_draft": 1, "language": "Rust",
        "description": "cuts a <wip> commit & ships one PR per slice"
    });
    v.push(part(
        "target-card",
        "with-plan",
        "A repo already set up as a cake target, linking to its own target page.",
        ui::Ui::shop_card(Some(3), &with_plan),
    ));
    v.push(part(
        "target-card",
        "without-plan",
        "A repo cake could track but has no plan here yet.",
        ui::Ui::shop_card(None, &with_plan),
    ));
    let public = json!({
        "repo": "facto", "private": false, "status": "behind", "ahead_by": 0, "behind_by": 5,
        "default_branch": "main", "last_commit": "2026-11-20", "pushed_at": "2026-11-20",
        "prs_ready": 0, "prs_draft": 0
    });
    let private = json!({
        "repo": "home", "private": true, "status": "ahead", "ahead_by": 1, "behind_by": 0,
        "default_branch": "main", "last_commit": "2026-11-29", "pushed_at": "2026-11-29",
        "prs_ready": 1, "prs_draft": 0
    });
    v.push(part("repo-card", "public", "A public repo in the shop window.", ui::Ui::shop_card(None, &public)));
    v.push(part("repo-card", "private", "A private repo in the shop window.", ui::Ui::shop_card(None, &private)));

    // slice-row: plain (still planning), pinned, served (an open PR).
    v.push(part(
        "slice-row",
        "plain",
        "A slice still planning: no pin, no pull request open yet.",
        ui::slice_row(3, "pr/core", 1, 3, "Adds <ids> & keeps them stable", false, None),
    ));
    v.push(part(
        "slice-row",
        "pinned",
        "A slice pinned: its tree and PR body are locked in until unpinned.",
        ui::slice_row(3, "pr/core", 1, 3, "Adds ids & keeps them stable", true, None),
    ));
    v.push(part(
        "slice-row",
        "served",
        "A slice with an open pull request on GitHub.",
        ui::slice_row(
            3,
            "pr/cli",
            2,
            3,
            "Adds a list verb",
            false,
            Some((42, "https://github.com/bdelanghe/cake/pull/42")),
        ),
    ));

    // chip: one per state the CSS actually defines (ui.rs's `.chip.*` rules).
    for (state, text) in [
        ("wip", "wip"),
        ("bake", "baking"),
        ("pinned", "pinned"),
        ("iced", "iced"),
        ("fridge", "fridge"),
        ("served", "served"),
        ("bad", "not iced"),
    ] {
        v.push(part(
            "chip",
            state,
            &format!("The chip for the \"{text}\" state, on its layer colour."),
            ui::chip(state, text),
        ));
    }

    // how-it-works: the shop window's own explanation, one state.
    v.push(part(
        "how-it-works",
        "default",
        "The five steps cake's shop window names, plus the handoff to Changeling.",
        ui::how_it_works(),
    ));

    // difference-line: a plain field (both sides shown) and a body difference (named by length,
    // never dumped inline — diff_sentence special-cases the body field).
    let field_diff = json!({"slice": "pr/core", "field": "title", "cake": "feat: <ids>", "github": "feat: ids & more"});
    let body_diff = json!({"pr": 42, "field": "body", "cake": "a short body", "github": "a longer body on GitHub, with <notes> & edits"});
    // diff_sentence returns plain text (`esc`'d by its caller, same as every page does: `<li>{}
    // </li>, esc(&diff_sentence(x))`), never HTML of its own — so the fragment wraps it the same
    // way the real target and slice pages do.
    v.push(part(
        "difference-line",
        "field",
        "One line naming a plain field's difference from GitHub.",
        format!("<li>{}</li>", ui::esc(&ui::diff_sentence(&field_diff))),
    ));
    v.push(part(
        "difference-line",
        "body",
        "A body difference: named by length, never dumped inline.",
        format!("<li>{}</li>", ui::esc(&ui::diff_sentence(&body_diff))),
    ));

    // notices: the empty / "no snapshot" states shown in place of a card list.
    v.push(part(
        "notice",
        "no-snapshot",
        "Shown on a target or slice page before `cake fetch` has written a GitHub snapshot.",
        ui::notice("muted", ui::NO_SNAPSHOT),
    ));
    v.push(part(
        "notice",
        "nothing-pinned",
        "Shown on a target's pins page when nothing is pinned.",
        ui::notice("muted", "nothing is pinned"),
    ));
    v.push(part(
        "notice",
        "empty-shop",
        "Shown when an owner has no repo with the wip branch yet.",
        ui::notice("muted", "no repo of <owner> has your wip branch yet"),
    ));

    // mark: the brand image, at the shop window's size.
    v.push(part(
        "mark",
        "default",
        "The cake mark: a slice of rainbow layer cake with white icing and sprinkles.",
        ui::mark_img("mark-lg", "mark.svg", ui::MARK_ALT),
    ));

    v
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
