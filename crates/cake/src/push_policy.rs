//! Whose signature a push by `cake stand --push` needs (`policy/push.toml`, compiled in).
//!
//! A table of rules matched by owner (`empathic`) or by one repository (`empathic/some-repo`),
//! case ignored. The most specific rule wins: a repository's own rule over its owner's. A rule
//! says `signature = "required"` (the unsigned push is refused, and the refusal names the rule) or
//! `"none"`. A repository no rule matches needs no signature. The policy fails closed: text that
//! does not parse, an unknown field, a match that is not an owner or owner/repo, a match named
//! twice, or a required rule with no signers is an error, and the push is refused.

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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// an owner or owner/repo, lowercased once parsed
    #[serde(rename = "match")]
    pub matches: String,
    pub signature: Signature,
    #[serde(default)]
    pub signers: Vec<String>,
}

impl Rule {
    pub fn required(&self) -> bool {
        self.signature == Signature::Required
    }

    /// How a refusal names the rule: `push policy rule "empathic" (signature required from bobby)`.
    pub fn describe(&self) -> String {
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
        let u = url.to_ascii_lowercase();
        let exact: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.matches.contains('/') && names_repo(&u, &r.matches))
            .collect();
        if let Some(r) = exact.iter().find(|r| r.required()) {
            return Some(r);
        }
        self.rules.iter().filter(|r| r.required()).find(|r| {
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
    use super::{Policy, Signature};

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
        ] {
            assert!(Policy::parse(bad).is_err(), "{bad:?} parsed");
        }
    }
}
