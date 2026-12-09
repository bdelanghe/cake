//! A pull request that is ready for review has readers. An order that changes one says so, on a line
//! of its own above what it does. The state is the dry run's (`ready`), so nobody types it; an order's
//! hash already covers it, because a pull request that goes draft or ready changes the requests.

use super::{Target, Targets, Value, comment, run};
use anyhow::Result;

/// The slices of `t` among `slices` whose pull request is ready for review now, with its number.
fn ready(cake: &str, t: &Target, slices: &[String]) -> Result<Vec<(String, u64)>> {
    let mut a = t.serve_args(&t.repo);
    for s in slices {
        a.extend(["--only".to_string(), s.clone()]);
    }
    a.extend(["--dry-run", "--json"].map(String::from));
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let v: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    let list = v["ready"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("the dry run did not say which pull requests are ready"))?;
    Ok(list
        .iter()
        .filter_map(|r| Some((r["slice"].as_str()?.to_string(), r["pr"].as_u64()?)))
        .filter(|(s, _)| slices.contains(s))
        .collect())
}

/// The slice of `repo` a shown push line is of: `# <repo> <slice>: branch …, origin has …`.
fn slice_of<'a>(repo: &str, line: &'a str) -> Option<&'a str> {
    let rest = line.strip_prefix(&format!("# {repo} "))?;
    let (slice, _) = rest.split_once(": branch ")?;
    // a slice id is one word: a pull request title that holds ": branch " (`# repo 3-x: title "Fix:
    // branch naming"`) puts spaces in what comes before it, so it is never taken for a slice
    (!slice.is_empty() && !slice.contains(char::is_whitespace)).then_some(slice)
}

#[cfg(test)]
mod tests {
    use super::slice_of;

    #[test]
    fn a_push_line_names_its_slice() {
        let l = "# o/r 3-x: branch stack/3-x, origin has abc";
        assert_eq!(slice_of("o/r", l), Some("3-x"));
    }

    #[test]
    fn a_title_holding_branch_is_not_a_slice() {
        let l = "# o/r 3-x: title becomes \"Fix: branch naming\"";
        assert_eq!(slice_of("o/r", l), None);
        let l = "# o/r 3-x: title \"Fix: branch naming\"";
        assert_eq!(slice_of("o/r", l), None);
    }
}

/// The call-outs to put in: (the line each goes after, its text).
fn found(repo: &str, lines: &[String], ready: &[(String, u64)]) -> Vec<(usize, String)> {
    let mut out = vec![];
    for (i, l) in lines.iter().enumerate() {
        let Some((slice, pr)) =
            slice_of(repo, l).and_then(|s| ready.iter().find(|(id, _)| id == s))
        else {
            continue;
        };
        let nothing = format!("# {repo} {slice}: changes nothing on its pull request");
        if l.ends_with(": unchanged") && lines.get(i + 1) == Some(&nothing) {
            continue;
        }
        let pr_is = format!("{repo} {slice}: ALREADY READY FOR REVIEW: #{pr} is not a draft, and this changes it");
        out.push((i, comment(&pr_is)));
    }
    out
}

/// The listing with a call-out under the push line of every slice whose pull request is ready and
/// changes. A repository whose state cannot be read keeps no order line.
pub fn call_out(
    cake: &str,
    targets: &Targets,
    mut lines: Vec<String>,
    mut all: bool,
) -> (Vec<String>, bool) {
    for t in &targets.targets {
        let slices: Vec<String> = lines
            .iter()
            .filter_map(|l| slice_of(&t.repo, l).map(String::from))
            .collect();
        if slices.is_empty() {
            continue;
        }
        match ready(cake, t, &slices) {
            Ok(r) => {
                for (i, text) in found(&t.repo, &lines, &r).into_iter().rev() {
                    lines.insert(i + 1, text);
                }
            }
            Err(e) => {
                lines.retain(|l| !l.starts_with(&format!("cake serve {} ", t.repo)));
                let why = format!("{}: no order: which pull requests are ready is not known: {e:#}", t.repo);
                lines.push(comment(&why));
                all = false;
            }
        }
    }
    (lines, all)
}
