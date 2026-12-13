//! One attention card as a tree of typed nodes. The page, `/api/attention` and the screen
//! reader's accessibility tree are three renderings of the same [`Card`]: every element on the
//! card is one node with a stable id and a role, and no words are on the card that are not a
//! node's text.
//!
//! The words come from a closed set of [`Shape`]s, each a few facts (a count, a branch, what the
//! last stand left), never a sentence composed for the screen. Each card is held to a budget by
//! construction: a title of 1 to [`TITLE_WORDS`] words, a line of state of at most
//! [`STATE_WORDS`] words, and exactly one action.

use serde_json::{Value, json};
use std::time::Duration;

/// The most words a card's title may have.
pub(crate) const TITLE_WORDS: usize = 3;
/// The most words a card's line of state may have (and its age badge).
pub(crate) const STATE_WORDS: usize = 6;

/// What the last stand of a wip left, as far as a card says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stand {
    /// no stand has spoken since the snapshot: standing it is fleet work, and it is pending
    Pending,
    /// cake stood it in its clone, and the push waits for his signed order
    WaitsSignature,
    /// cake stood it in its clone, and the push was refused
    PushRefused,
    /// cake could not stand it, or could not finish
    Stuck,
}

/// What needs him, as facts. Every card is one of these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// rule 1: other wip branches where one belongs
    OtherWips,
    /// rule 2: the wip is `n` commits behind `base` (0 when no count is known)
    Behind { n: u64, base: String, stand: Stand },
    /// rule 3: pull requests open, and no plan in the repository
    NoPlan,
    /// rule 3: a plan with no slices
    EmptyPlan,
    /// rule 4: `n` slices on the counter, waiting only for his key
    Counter(u64),
    /// rule 5: `n` slices cut and never served
    Loose(u64),
}

impl Shape {
    /// The shape's name in a node id: stable whatever the counts are.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Shape::OtherWips => "other-wips",
            Shape::Behind { .. } => "behind",
            Shape::NoPlan => "no-plan",
            Shape::EmptyPlan => "empty-plan",
            Shape::Counter(_) => "counter",
            Shape::Loose(_) => "loose",
        }
    }

    /// The card's one line of state.
    pub(crate) fn line(&self) -> String {
        match self {
            Shape::OtherWips => "Other wip branches".to_string(),
            Shape::Behind { n: 0, base, .. } => format!("Behind {base}"),
            Shape::Behind { n, base, stand: Stand::Pending } => format!("{n} behind {base}, pending"),
            Shape::Behind { n, base, .. } => format!("{n} behind {base}"),
            Shape::NoPlan => "No plan in the repository".to_string(),
            Shape::EmptyPlan => "The plan has no slices".to_string(),
            Shape::Counter(n) => format!("{n} on the counter"),
            Shape::Loose(n) => format!("{n} cut, never served"),
        }
    }

    /// The words of the card's one action.
    pub(crate) fn act(&self) -> &'static str {
        match self {
            Shape::OtherWips => "Fold the wips",
            Shape::Behind { stand: Stand::WaitsSignature, .. } => "Sign to push",
            Shape::Behind { stand: Stand::PushRefused, .. } => "See why the push failed",
            Shape::Behind { .. } | Shape::EmptyPlan => "Open the cake",
            Shape::NoPlan => "Commit the plan",
            Shape::Counter(_) => "Land with your key",
            Shape::Loose(_) => "Serve it",
        }
    }

    /// Every shape, each at its longest: the budget test reads these.
    #[cfg(test)]
    pub(crate) fn every() -> Vec<Shape> {
        let base = "its default branch".to_string();
        let mut v = vec![Shape::OtherWips, Shape::NoPlan, Shape::EmptyPlan, Shape::Counter(u64::MAX), Shape::Loose(u64::MAX)];
        for stand in [Stand::Pending, Stand::WaitsSignature, Stand::PushRefused, Stand::Stuck] {
            for n in [0, u64::MAX] {
                v.push(Shape::Behind { n, base: base.clone(), stand });
            }
        }
        v
    }
}

/// What a node is on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// the drawing: decoration, hidden from a screen reader
    Art,
    /// the title: what it is about
    Subject,
    /// the one line of state
    State,
    /// how old the reading is
    Freshness,
    /// the one action
    Action,
}

impl Role {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Role::Art => "art",
            Role::Subject => "subject",
            Role::State => "state",
            Role::Freshness => "freshness",
            Role::Action => "action",
        }
    }
}

/// One element of a card: its id, what it is, and its words (none for the drawing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    pub(crate) id: String,
    pub(crate) role: Role,
    pub(crate) text: String,
}

impl Node {
    fn json(&self) -> Value {
        json!({ "id": self.id, "role": self.role.word(), "text": self.text })
    }
}

/// One card: what needs him, as nodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Card {
    /// `need/<repo>/<shape>`: the same for the same need whatever its counts are
    pub(crate) id: String,
    pub(crate) art: Node,
    pub(crate) subject: Node,
    pub(crate) state: Node,
    pub(crate) freshness: Option<Node>,
    pub(crate) action: Node,
    /// where the action leads
    pub(crate) href: String,
}

impl Card {
    /// The card of `shape` for the cake `name` of `repo`, its action leading to `href`;
    /// `age` is how old the baker's reading is and whether a fresh one was asked for, when old.
    pub(crate) fn new(repo: &str, name: &str, href: &str, shape: &Shape, age: Option<(Duration, bool)>) -> Card {
        let id = format!("need/{repo}/{}", shape.kind());
        let owner = repo.split('/').next().unwrap_or(repo);
        let node = |role: Role, text: String| Node { id: format!("{id}/{}", role.word()), role, text };
        Card {
            art: node(Role::Art, String::new()),
            subject: node(Role::Subject, name.to_string()),
            state: node(Role::State, shape.line()),
            freshness: age.map(|(age, asked)| Node {
                id: format!("shop/{owner}/freshness"),
                role: Role::Freshness,
                text: freshness(age, asked),
            }),
            action: node(Role::Action, shape.act().to_string()),
            href: href.to_string(),
            id,
        }
    }

    /// What breaks the card's budget, one sentence each: empty when it keeps it.
    pub(crate) fn over_budget(&self) -> Vec<String> {
        let words = |n: &Node| n.text.split_whitespace().count();
        let mut v = vec![];
        let t = words(&self.subject);
        if !(1..=TITLE_WORDS).contains(&t) {
            v.push(format!("{}: a title of {t} words, not 1 to {TITLE_WORDS}", self.subject.id));
        }
        for n in [Some(&self.state), self.freshness.as_ref()].into_iter().flatten() {
            let w = words(n);
            if w == 0 || w > STATE_WORDS {
                v.push(format!("{}: {w} words, not 1 to {STATE_WORDS}", n.id));
            }
        }
        if words(&self.action) == 0 {
            v.push(format!("{}: an action with no words", self.action.id));
        }
        v
    }

    /// The card as `/api/attention` gives it: the same ids and words as the page.
    pub(crate) fn json(&self) -> Value {
        json!({
            "id": self.id,
            "art": self.art.json(),
            "subject": self.subject.json(),
            "state": self.state.json(),
            "freshness": self.freshness.as_ref().map(Node::json),
            "action": { "id": self.action.id, "role": self.action.role.word(), "text": self.action.text, "href": self.href },
        })
    }
}

/// The age badge's words: `2 hours old`, `, refreshing` when a fresh reading was asked for.
pub(crate) fn freshness(age: Duration, asked: bool) -> String {
    let mins = age.as_secs() / 60;
    let old = if mins < 120 { super::count(mins, "minute") } else { super::count(mins / 60, "hour") };
    format!("{old} old{}", if asked { ", refreshing" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_keeps_the_budget_at_its_longest() {
        let ages = [None, Some((Duration::from_secs(u64::MAX / 2), true)), Some((Duration::from_secs(119 * 60), true))];
        for shape in Shape::every() {
            for age in ages {
                let card = Card::new("someone/a-long-repository-name", "a-long-repository-name", "/c/x", &shape, age);
                assert!(card.over_budget().is_empty(), "{shape:?}: {:?}", card.over_budget());
            }
        }
    }

    #[test]
    fn every_shape_is_read_by_the_budget_test() {
        let mut kinds: Vec<&str> = Shape::every().iter().map(Shape::kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        // a new shape is named here, in `kind`, and in `every`, or this fails
        let mut want = vec!["other-wips", "behind", "no-plan", "empty-plan", "counter", "loose"];
        want.sort_unstable();
        assert_eq!(kinds, want);
    }

    #[test]
    fn a_title_of_four_words_breaks_the_budget() {
        let card = Card::new("o/r", "one two three four", "/c/o/r", &Shape::OtherWips, None);
        assert_eq!(card.over_budget(), vec!["need/o/r/other-wips/subject: a title of 4 words, not 1 to 3".to_string()]);
    }

    #[test]
    fn ids_name_the_need_not_its_counts() {
        let a = Card::new("o/r", "r", "/c/o/r", &Shape::Counter(1), None);
        let b = Card::new("o/r", "r", "/c/o/r", &Shape::Counter(7), Some((Duration::from_secs(600), false)));
        assert_eq!(a.state.id, b.state.id);
        assert_eq!(a.state.id, "need/o/r/counter/state");
        assert_eq!(b.freshness.unwrap().id, "shop/o/freshness");
    }
}
