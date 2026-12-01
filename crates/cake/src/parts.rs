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

/// Every part `cake ui parts` writes.
pub fn parts() -> Vec<Part> {
    vec![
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
