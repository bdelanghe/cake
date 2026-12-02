//! `signed-orders --queue`: each order is queued for Bobby's signature with the `#` lines printed above
//! it as chitin's `--effect`, so what he reads beside it is the listing and nobody types it. The effect
//! is unsigned: he signs the order line alone, whose hash covers the commits and requests the `#` lines
//! are rendered from, not their text. chitin cuts a longer effect (to end in `...`) and still queues it.
//! An order that does not fit is refused, and then no order of the run is queued. Signs nothing.

use super::{Result, bail, run};
use std::path::Path;

/// chitin's `BRIEF_MAX`, in characters: longer text is cut.
const ASK_MAX: usize = 120;
const EFFECT_MAX: usize = 300;

const WHY: &str = "cake sends nothing unsigned: cake signed-serve carries out only this exact order, and refuses it if the commits or requests its hash covers have changed since.";
const UNDO_HOW: &str = "a replaced branch can be pushed back at the commit named and a pull request edited or closed; whoever was notified stays notified";

/// One order, with what it does: the `#` lines above it, up to the order before.
struct Queued {
    order: String,
    effect: String,
}

fn queued(lines: &[String]) -> Vec<Queued> {
    let (mut out, mut does): (Vec<Queued>, Vec<&str>) = (vec![], vec![]);
    for l in lines {
        match l.strip_prefix("# ") {
            Some(does_this) => does.push(does_this),
            None => out.push(Queued {
                order: l.clone(),
                effect: std::mem::take(&mut does).join("; "),
            }),
        }
    }
    out
}

/// What Bobby is asked: the order without its hash.
fn ask(order: &str) -> &str {
    order.rsplit_once(" plan ").map_or(order, |(what, _)| what)
}

fn fits(q: &Queued) -> Result<()> {
    let one = |what: &str, text: &str, max: usize| {
        let n = text.chars().count();
        if text.is_empty() || n > max {
            bail!(
                "{}: its {what} is {n} characters and chitin shows 1 to {max}: nothing was queued, so no shortened list is read in its place",
                q.order
            );
        }
        Ok(())
    };
    one("ask", ask(&q.order), ASK_MAX)?;
    one("effect", &q.effect, EFFECT_MAX)
}

/// Queue every order of the listing to `to`, for `bobby` to sign. Returns what chitin answered.
pub fn queue(chitin: &str, to: &str, lines: &[String]) -> Result<Vec<String>> {
    let all = queued(lines);
    for q in &all {
        fits(q)?;
    }
    let mut said = vec![];
    for q in &all {
        let args = [
            "say", "--as", "bobby", "--queue", "--ask", ask(&q.order), "--why", WHY, "--effect", &q.effect,
            "--undo", "partly", "--undo-how", UNDO_HOW, to, &q.order,
        ];
        match run(Path::new("."), chitin, &args) {
            Ok(answer) => said.push(answer.trim().to_string()),
            Err(e) if said.is_empty() => return Err(e),
            Err(e) => bail!("queued before this failed: {}: {e:#}", said.join("; ")),
        }
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_takes_only_the_lines_between_it_and_the_order_before() {
        let l = ["# o/r a: one", "# o/r a: two", "cake serve o/r a plan x", "# o/r b: three", "cake serve o/r b plan y"];
        let q = queued(&l.map(String::from));
        let got: Vec<(&str, &str)> = q.iter().map(|q| (q.order.as_str(), q.effect.as_str())).collect();
        assert_eq!(
            got,
            [
                ("cake serve o/r a plan x", "o/r a: one; o/r a: two"),
                ("cake serve o/r b plan y", "o/r b: three"),
            ]
        );
        assert_eq!(ask(&q[0].order), "cake serve o/r a");
    }

    #[test]
    fn an_effect_of_300_characters_fits_and_one_more_or_none_does_not() {
        let q = |n: usize| Queued { order: "cake serve o/r a plan x".into(), effect: "é".repeat(n) };
        assert!(fits(&q(300)).is_ok());
        assert!(fits(&q(301)).is_err());
        assert!(fits(&q(0)).is_err());
        assert!(WHY.chars().count() <= 300 && UNDO_HOW.chars().count() <= 200);
    }
}
