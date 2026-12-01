//! What every slice wants of its change request, derived from the plan.

use anyhow::{Result, bail};
use cake_core::cut::Cut;

/// The branch a slice's PR is opened from: the plan's `head_prefix` (default `cake/`), then its id.
pub fn head_of(cut: &Cut, slice_id: &str) -> String {
    let Some((i, s)) = cut
        .slices
        .iter()
        .enumerate()
        .find(|(_, s)| s.id == slice_id)
    else {
        return format!(
            "{}{slice_id}",
            cut.meta.head_prefix.as_deref().unwrap_or("cake/")
        );
    };
    if let Some(h) = &s.head {
        return h.clone();
    }
    match &cut.meta.branch {
        Some(t) => t
            .replace("{n}", &(i + 1).to_string())
            .replace("{id}", slice_id)
            .replace("{slug}", &slug(s.outcome.as_deref().unwrap_or(slice_id))),
        None => format!(
            "{}{slice_id}",
            cut.meta.head_prefix.as_deref().unwrap_or("cake/")
        ),
    }
}

/// The first three words of `text`, lowercased, letters and digits only, joined by `-`.
pub fn slug(text: &str) -> String {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join("-")
}

/// The title people read: `<n>/<m> <outcome>` when the slice has an outcome.
pub fn reader_title(n: usize, m: usize, outcome: &str) -> String {
    format!("{n}/{m} {}", outcome.trim())
}

/// The change request one slice wants. The plan holds all of it; the forge is its projection.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub slice: String,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// `None`: not managed (left as the forge has it)
    pub assignees: Option<Vec<String>>,
    pub reviewers: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
    /// Position in its chain: `n` of `m`, and the branch of the slice above it.
    pub n: usize,
    pub m: usize,
    pub above: Option<String>,
}

/// Every slice's PR in order, and the chains (indexes into `list`, bottom to top).
#[derive(Debug, Clone, PartialEq)]
pub struct Wants {
    pub list: Vec<Want>,
    pub chains: Vec<Vec<usize>>,
}

/// What every slice wants: each slice is based on the PR below it (or the base branch); a slice
/// whose `base` is the base branch starts its own chain. The fridge is never a PR. Titles and
/// bodies are the plan's; `cake serve pr` replaces them with the derived ones.
pub fn wants(cut: &Cut) -> Result<Wants> {
    let trunk = cut.meta.base.clone().unwrap_or_else(|| "main".to_string());
    // the branch a PR on the base goes into: `[meta] trunk`, else the base itself
    let branch = cut.meta.trunk.clone().unwrap_or_else(|| trunk.clone());
    let mut out = Vec::new();
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for (i, s) in cut.slices.iter().enumerate() {
        let parent: Option<&str> = match s.base.as_deref() {
            Some(b) if b == trunk || b == branch || b == "main" => None,
            Some(b) => Some(b),
            None if i > 0 => Some(cut.slices[i - 1].id.as_str()),
            None => None,
        };
        let base = match parent {
            Some(p) => {
                if !cut.slices[..i].iter().any(|x| x.id == p) {
                    bail!("{}: base {p} is not an earlier slice", s.id);
                }
                head_of(cut, p)
            }
            None => branch.clone(),
        };
        match parent {
            None => chains.push(vec![i]),
            Some(p) => {
                let Some(chain) = chains
                    .iter_mut()
                    .find(|c| c.last().is_some_and(|&j| cut.slices[j].id == p))
                else {
                    bail!(
                        "{}: stacks are linear; {p} already has a slice on top of it",
                        s.id
                    );
                };
                chain.push(i);
            }
        }
        out.push(Want {
            slice: s.id.clone(),
            head: head_of(cut, &s.id),
            base,
            title: s.title.clone(),
            body: s.body.clone().unwrap_or_default(),
            draft: s.draft.unwrap_or(false),
            assignees: s.assignees.clone(),
            reviewers: s.reviewers.clone(),
            labels: s.labels.clone(),
            n: 1,
            m: 1,
            above: None,
        });
    }
    for c in &chains {
        for (k, &i) in c.iter().enumerate() {
            out[i].n = k + 1;
            out[i].m = c.len();
            out[i].above = c.get(k + 1).map(|&j| head_of(cut, &cut.slices[j].id));
        }
    }
    Ok(Wants { list: out, chains })
}

/// `body` split before a footer an app appended: the last `<!-- NAME:footer -->` whose
/// `<!-- /NAME:footer -->` closes the body (on toolpath, codesmith's; golden
/// `toolpath/pulls-head-pr-01-convo-breakdowns.json`). No footer: (`body`, "").
pub fn app_footer(body: &str) -> (&str, &str) {
    let end = body.trim_end();
    let Some(close) = end.rfind("<!-- /") else {
        return (body, "");
    };
    let Some(name) = end[close + 6..]
        .strip_suffix(":footer -->")
        .filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
    else {
        return (body, "");
    };
    match end.rfind(&format!("<!-- {name}:footer -->")) {
        Some(open) => (&body[..open], &body[open..]),
        None => (body, ""),
    }
}
