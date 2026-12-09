//! A slice keeps its branch, and so its PR, when its number in the plan changes. `[meta] branch`
//! may hold `{n}`, the slice's place in the plan: a slice added or taken out before it would rename
//! its branch and open a second PR. So before anything is baked, each slice with no `head` of its
//! own whose branch is on the remote under another number gets that branch as its `head`.

use anyhow::{Result, bail};
use cake_core::cut::Cut;

/// The plan `text` with a `head` line for each slice whose branch is in `branches` (the remote's
/// branch names) under another number; `None` when no slice needs one. Refuses when a slice has
/// several branches: which one is its PR's is for the plan to say.
pub fn keep(text: &str, branches: &[String]) -> Result<Option<String>> {
    let cut = Cut::parse(text)?;
    let Some(template) = cut.meta.branch.as_deref().filter(|t| t.contains("{n}")) else {
        return Ok(None);
    };
    let mut heads: Vec<(String, String)> = vec![];
    for (i, s) in cut.slices.iter().enumerate().filter(|(_, s)| s.head.is_none()) {
        let now = cake_gh::head_of(&cut, &s.id);
        // the same name with any number in the template's place
        let (before, _) = template.split_once("{n}").expect("the template has {n}");
        let Some(rest) = now
            .strip_prefix(before)
            .and_then(|b| b.strip_prefix(&(i + 1).to_string()))
        else {
            continue;
        };
        let mine: Vec<&String> = branches
            .iter()
            .filter(|b| {
                b.strip_prefix(before)
                    .and_then(|b| b.strip_suffix(rest))
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
            .collect();
        match mine.as_slice() {
            [] => {}
            [b] if **b == now => {}
            [b] => heads.push((s.id.clone(), b.to_string())),
            many => bail!(
                "{}: several branches are this slice's ({}); nothing sent until the plan's `head` names one",
                s.id,
                many.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", ")
            ),
        }
    }
    if heads.is_empty() {
        return Ok(None);
    }
    // a line after the slice's id, so the plan keeps its comments
    let mut out = String::new();
    let mut in_slice = false;
    for line in text.lines() {
        out += line;
        out.push('\n');
        let t = line.trim();
        if t.starts_with('[') {
            in_slice = t == "[[slice]]";
        }
        if in_slice
            && t.starts_with("id")
            && let Ok(v) = t.parse::<toml::Table>()
            && let Some(id) = v.get("id").and_then(|x| x.as_str())
            && let Some((_, h)) = heads.iter().find(|(s, _)| s == id)
        {
            out += &format!("head = {}\n", toml::Value::String(h.clone()));
        }
    }
    let kept = Cut::parse(&out)?;
    for (s, h) in &heads {
        if cake_gh::head_of(&kept, s) != *h {
            bail!("{s}: its branch {h} could not be kept in the plan; nothing sent");
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "# a comment\n[meta]\nbranch='stack/{n}-{slug}'\n[[slice]]\nid='new'\ntitle='New'\n[[slice]]\nid = 'old-one' # kept\ntitle='Old'\n[fridge]\ntake=[]\n";

    fn b(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_renumbered_slice_keeps_its_branch_and_the_plan_its_comments() {
        let p = keep(PLAN, &b(&["stack/1-oldone", "stack/7-other", "main"])).unwrap().unwrap();
        let c = Cut::parse(&p).unwrap();
        assert_eq!(cake_gh::head_of(&c, "old-one"), "stack/1-oldone");
        assert_eq!(cake_gh::head_of(&c, "new"), "stack/1-new");
        assert!(p.starts_with("# a comment\n") && p.contains("# kept"));
        // said once
        assert_eq!(keep(&p, &b(&["stack/1-oldone"])).unwrap(), None);
    }

    #[test]
    fn nothing_changes_for_a_branch_in_place_a_new_slice_or_a_template_with_no_number() {
        assert_eq!(keep(PLAN, &b(&["stack/2-oldone"])).unwrap(), None);
        // another slice's name that only ends alike, and one with no number
        assert_eq!(keep(PLAN, &b(&["stack/1-x-oldone", "stack/-oldone"])).unwrap(), None);
        let p = PLAN.replace("{n}-", "");
        assert_eq!(keep(&p, &b(&["stack/1-oldone"])).unwrap(), None);
    }

    #[test]
    fn a_slice_with_several_branches_is_refused_until_the_plan_names_its_head() {
        let two = b(&["stack/1-oldone", "stack/2-oldone"]);
        let e = keep(PLAN, &two).unwrap_err().to_string();
        assert!(e.contains("stack/1-oldone, stack/2-oldone"), "{e}");
        let p = PLAN.replace("title='Old'", "head='stack/2-oldone'\ntitle='Old'");
        assert_eq!(keep(&p, &two).unwrap(), None);
    }
}
