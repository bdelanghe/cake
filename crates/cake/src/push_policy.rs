//! Whose signature a push by `cake stand --push` needs (`policy/push.toml`, compiled in).
//!
//! A table of rules matched by owner (`empathic`) or by one repository (`empathic/some-repo`),
//! case ignored. The most specific rule wins: a repository's own rule over its owner's. A rule
//! says `signature = "required"` (the unsigned push is refused, and the refusal names the rule) or
//! `"none"`. A repository no rule matches needs no signature. The policy fails closed: text that
//! does not parse, an unknown field, a match that is not an owner or owner/repo, a match named
//! twice, or a required rule with no signers is an error, and the push is refused.
//!
//! A rule may also say `allow = [...]`: then cake does, for what it matches, only the acts named
//! there ([`Act`]: `push-branch`, a plain push of a branch that is not the trunk, `cake pr push`;
//! `pr-open`, opening a pull request, `cake pr open`), and refuses every other verb that writes
//! to it ([`refuse`]): a leased or forced push (`cake stand --push`, `cake watch`), a land, a
//! restack. A rule with no `allow` limits nothing beyond its signature. An unknown act fails
//! closed like any unknown field, and a rule that requires a signature takes no `allow`. The hub
//! keeps the same owners' REST writes to opening a pull request (cake-gh `hub::gate`).

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const POLICY: &str = include_str!("../policy/push.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Signature {
    Required,
    None,
}

/// What a rule's `allow` may name: the only acts cake does where that rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Act {
    /// a plain push (no force, no lease) of a branch that is not the trunk: `cake pr push`
    PushBranch,
    /// opening a ready pull request: `cake pr open` (which pushes its branch, so it needs
    /// `push-branch` as well)
    PrOpen,
}

impl Act {
    pub fn name(self) -> &'static str {
        match self {
            Act::PushBranch => "push-branch",
            Act::PrOpen => "pr-open",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// an owner or owner/repo, lowercased once parsed
    #[serde(rename = "match")]
    pub matches: String,
    pub signature: Signature,
    #[serde(default)]
    pub signers: Vec<String>,
    /// the only acts cake does where this rule matches; `None`: no such limit
    #[serde(default)]
    pub allow: Option<Vec<Act>>,
}

impl Rule {
    pub fn required(&self) -> bool {
        self.signature == Signature::Required
    }

    /// Whether cake may do `act` where this rule matches: always, with no `allow`; with one, only
    /// an act it names. `None` is a verb that is no [`Act`] (a leased push, a land, a restack),
    /// which an `allow` never lets through.
    pub fn allows(&self, act: Option<Act>) -> bool {
        match &self.allow {
            None => true,
            Some(acts) => act.is_some_and(|a| acts.contains(&a)),
        }
    }

    /// How a refusal names the rule: `push policy rule "empathic" (signature required from bobby)`,
    /// `push policy rule "acme" (no signature; allows only push-branch, pr-open)`.
    pub fn describe(&self) -> String {
        let base = self.describe_signature();
        match &self.allow {
            None => base,
            Some(acts) => {
                let names: Vec<&str> = acts.iter().map(|a| a.name()).collect();
                let only = if names.is_empty() { "nothing".to_string() } else { names.join(", ") };
                format!("{}; allows only {only})", base.trim_end_matches(')'))
            }
        }
    }

    fn describe_signature(&self) -> String {
        match self.signature {
            Signature::Required => format!(
                "push policy rule {:?} (signature required from {})",
                self.matches,
                self.signers.join(" or ")
            ),
            Signature::None => format!("push policy rule {:?} (no signature)", self.matches),
        }
    }

    /// The signers, as a refusal says them: `bobby`, `bobby or alex`.
    pub fn who(&self) -> String {
        self.signers.join(" or ")
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    rule: Vec<Rule>,
}

#[derive(Debug, Clone)]
pub struct Policy {
    rules: Vec<Rule>,
}

impl Policy {
    pub fn compiled() -> Result<Policy> {
        Policy::parse(POLICY)
    }

    /// `text`, or the compiled policy when there is none.
    pub fn load(text: Option<&str>) -> Result<Policy> {
        Policy::parse(text.unwrap_or(POLICY))
    }

    /// Fails closed: anything it cannot read as the table above is an error.
    pub fn parse(text: &str) -> Result<Policy> {
        let f: File = toml::from_str(text).context("policy/push.toml")?;
        let mut seen = BTreeSet::new();
        let mut rules = Vec::with_capacity(f.rule.len());
        for mut r in f.rule {
            let m = r.matches.trim().to_ascii_lowercase();
            let parts: Vec<&str> = m.split('/').collect();
            if parts.len() > 2 || parts.iter().any(|p| p.is_empty()) {
                bail!(
                    "policy/push.toml: rule match {:?} is not an owner or owner/repo",
                    r.matches
                );
            }
            if !seen.insert(m.clone()) {
                bail!("policy/push.toml: rule match {m:?} is named twice");
            }
            if r.required() && r.signers.iter().all(|s| s.trim().is_empty()) {
                bail!("policy/push.toml: rule {m:?} requires a signature and names no signers");
            }
            if r.required() && r.allow.is_some() {
                bail!("policy/push.toml: rule {m:?} requires a signature and also says allow; a signed push is the signer's, so a rule takes one or the other");
            }
            r.matches = m;
            rules.push(r);
        }
        Ok(Policy { rules })
    }

    /// The rule for one owner/repo name: the repository's own rule, else its owner's.
    pub fn rule_for(&self, name: &str) -> Option<&Rule> {
        let n = name.trim().to_ascii_lowercase();
        let owner = n.split('/').next().unwrap_or("");
        self.rules
            .iter()
            .find(|r| r.matches == n)
            .or_else(|| self.rules.iter().find(|r| r.matches == owner))
    }

    /// The rule that requires a signature for `name`, if the rule that matches it does.
    pub fn required_for(&self, name: &str) -> Option<&Rule> {
        self.rule_for(name).filter(|r| r.required())
    }

    /// The rule that requires a signature for a remote URL. A repository rule the URL names
    /// exactly (`.../owner/repo`, `.../owner/repo.git`, `...:owner/repo`) decides for its owner;
    /// otherwise any required rule whose owner (`owner/`) or repository appears in the URL, case
    /// ignored, counts: a URL cake cannot read as one repository still refuses.
    pub fn required_in_url(&self, url: &str) -> Option<&Rule> {
        self.in_url(url, Rule::required)
    }

    /// The rule that refuses `act` for `name`, if the rule that matches it has an `allow` that
    /// does not name it ([`Rule::allows`]).
    pub fn refuses_for(&self, name: &str, act: Option<Act>) -> Option<&Rule> {
        self.rule_for(name).filter(|r| !r.allows(act))
    }

    /// The rule that refuses `act` for a remote URL, read as [`Policy::required_in_url`] reads it.
    pub fn refuses_in_url(&self, url: &str, act: Option<Act>) -> Option<&Rule> {
        self.in_url(url, |r| !r.allows(act))
    }

    /// The owners and owner/repo names whose rule has an `allow`: what the hub's gate keeps to
    /// opening a pull request (cake-gh `hub::gate`).
    pub fn limited(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter(|r| r.allow.is_some())
            .map(|r| r.matches.clone())
            .collect()
    }

    /// The first rule `hit` picks for a remote URL: a repository rule the URL names exactly
    /// decides for its owner; otherwise any rule `hit` picks whose owner (`owner/`) or repository
    /// appears in the URL, case ignored.
    fn in_url(&self, url: &str, hit: impl Fn(&Rule) -> bool) -> Option<&Rule> {
        let u = url.to_ascii_lowercase();
        let exact: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.matches.contains('/') && names_repo(&u, &r.matches))
            .collect();
        if let Some(r) = exact.iter().find(|r| hit(**r)) {
            return Some(r);
        }
        self.rules.iter().filter(|r| hit(*r)).find(|r| {
            if r.matches.contains('/') {
                u.contains(&r.matches)
            } else {
                // an owner whose repository the URL names exactly has that rule's answer
                u.contains(&format!("{}/", r.matches))
                    && !exact.iter().any(|e| e.matches.split('/').next() == Some(&r.matches))
            }
        })
    }
}

/// Refuses `verb` unless the rule that matches each of `names` (owner/repo names: the one given,
/// the one the remote's URL names, the one GitHub answers), and any rule the remote's `url` names,
/// allows `act` ([`Rule::allows`]; `None`: the verb is no [`Act`]). The refusal names the rule.
pub fn refuse(
    verb: &str,
    policy: &Policy,
    names: &[&str],
    url: Option<&str>,
    act: Option<Act>,
) -> Result<()> {
    let hit = names
        .iter()
        .find_map(|n| policy.refuses_for(n, act).map(|r| (n.to_string(), r)))
        .or_else(|| url.and_then(|u| policy.refuses_in_url(u, act).map(|r| (u.to_string(), r))));
    if let Some((at, r)) = hit {
        let what = match act {
            Some(a) => format!("{} is not one of the acts it allows", a.name()),
            None => "it is none of the acts it allows (a leased or forced push, a land or a restack never is)".to_string(),
        };
        bail!(
            "{at} matches {}: cake {verb} is refused there, as {what}; nothing was sent",
            r.describe()
        );
    }
    Ok(())
}

/// `u` names repository `m` exactly: after a `/` or `:`, and followed by nothing, `/` or `.git`.
fn names_repo(u: &str, m: &str) -> bool {
    u.match_indices(m).any(|(i, _)| {
        let after = &u[i + m.len()..];
        matches!(u[..i].chars().last(), Some('/' | ':'))
            && (after.is_empty()
                || after.starts_with('/')
                || after == ".git"
                || after.starts_with(".git/"))
    })
}

#[cfg(test)]
mod tests {
    use super::{Act, Policy, Signature};

    const TWO: &str = r#"
[[rule]]
match = "Acme"
signature = "required"
signers = ["bobby"]

[[rule]]
match = "acme/open"
signature = "none"
"#;

    #[test]
    fn the_compiled_policy_requires_bobby_for_empathic() {
        let p = Policy::compiled().unwrap();
        let r = p.required_for("Empathic/R").unwrap();
        assert_eq!(r.signers, ["bobby"]);
        assert_eq!(
            r.describe(),
            r#"push policy rule "empathic" (signature required from bobby)"#
        );
        assert!(p.required_for("bdelanghe/cake").is_none());
        assert!(p.required_in_url("git@github.com:empathic/r.git").is_some());
        assert!(p.required_in_url("https://github.com/bdelanghe/cake").is_none());
    }

    #[test]
    fn the_most_specific_rule_wins() {
        let p = Policy::parse(TWO).unwrap();
        assert!(p.required_for("acme/r").is_some());
        assert_eq!(p.rule_for("acme/open").unwrap().signature, Signature::None);
        assert!(p.required_for("acme/open").is_none());
        assert!(p.required_in_url("https://github.com/acme/open.git").is_none());
        assert!(p.required_in_url("git@github.com:acme/open").is_none());
        assert!(p.required_in_url("https://github.com/acme/openly").is_some());
        assert!(p.required_in_url("/srv/mirrors/acme/r").is_some());
    }

    #[test]
    fn an_unreadable_policy_fails_closed() {
        for bad in [
            "not toml [[",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"maybe\"\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"required\"\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"required\"\nsigners = [\"bobby\"]\nwho = 1\n",
            "[[rule]]\nmatch = \"a/b/c\"\nsignature = \"none\"\n",
            "[[rule]]\nmatch = \"\"\nsignature = \"none\"\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\n[[rule]]\nmatch = \"ACME\"\nsignature = \"none\"\n",
            // an act cake does not know, in any spelling, fails closed
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\nallow = [\"merge\"]\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\nallow = [\"force-push\"]\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\nallow = [\"PR-OPEN\"]\n",
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\nallow = \"pr-open\"\n",
            // a required rule takes no allow
            "[[rule]]\nmatch = \"acme\"\nsignature = \"required\"\nsigners = [\"bobby\"]\nallow = [\"pr-open\"]\n",
        ] {
            assert!(Policy::parse(bad).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn the_compiled_policy_lets_bounded_systems_push_a_branch_and_open_a_pull_request_only() {
        let p = Policy::compiled().unwrap();
        for name in ["bounded-systems/site", "Bounded-Systems/.github"] {
            assert!(p.required_for(name).is_none(), "{name} needs no signature");
            assert!(p.refuses_for(name, Some(Act::PushBranch)).is_none(), "{name}");
            assert!(p.refuses_for(name, Some(Act::PrOpen)).is_none(), "{name}");
            // a leased or forced push, a land, a restack: every verb that is no act
            let r = p.refuses_for(name, None).expect(name);
            assert_eq!(
                r.describe(),
                r#"push policy rule "bounded-systems" (no signature; allows only push-branch, pr-open)"#
            );
        }
        assert!(p.refuses_in_url("git@github.com:bounded-systems/site.git", None).is_some());
        assert!(p.refuses_in_url("https://github.com/bounded-systems/site", Some(Act::PrOpen)).is_none());
        assert_eq!(p.limited(), ["bounded-systems"]);
        // every other owner is as it was: no limit
        for name in ["bdelanghe/cake", "empathic/clax", "bounded-systemsx/r"] {
            assert!(p.refuses_for(name, None).is_none(), "{name}");
        }
        assert!(p.refuses_in_url("https://github.com/bdelanghe/cake", None).is_none());
    }

    #[test]
    fn an_allow_list_refuses_every_act_it_does_not_name() {
        let p = Policy::parse(
            "[[rule]]\nmatch = \"acme\"\nsignature = \"none\"\nallow = [\"push-branch\"]\n\
             [[rule]]\nmatch = \"acme/shut\"\nsignature = \"none\"\nallow = []\n",
        )
        .unwrap();
        assert!(p.refuses_for("acme/r", Some(Act::PushBranch)).is_none());
        assert!(p.refuses_for("acme/r", Some(Act::PrOpen)).is_some());
        assert!(p.refuses_for("acme/r", None).is_some());
        for act in [Some(Act::PushBranch), Some(Act::PrOpen), None] {
            assert!(p.refuses_for("acme/shut", act).is_some(), "{act:?}");
        }
        let e = super::refuse("pr open", &p, &["acme/r"], None, Some(Act::PrOpen))
            .unwrap_err()
            .to_string();
        assert!(e.contains(r#"push policy rule "acme" (no signature; allows only push-branch)"#), "{e}");
        assert!(e.contains("pr-open is not one of the acts it allows"), "{e}");
        assert!(e.ends_with("nothing was sent"), "{e}");
        let e = super::refuse("stand --push", &p, &["x/y"], Some("/srv/mirrors/acme/r"), None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("cake stand --push is refused there"), "{e}");
        assert!(super::refuse("pr push", &p, &["acme/r"], None, Some(Act::PushBranch)).is_ok());
    }
}
