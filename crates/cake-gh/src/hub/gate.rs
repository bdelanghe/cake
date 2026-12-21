//! The owner gate: the hub keeps its REST API writes to some owners to opening a pull request.
//!
//! The hub sends every call under its own token (bdelanghe's), which is an admin of more owners
//! than cake's push policy lets cake write to. For each owner or owner/repo whose push policy rule
//! has an `allow` list (cake's `policy/push.toml`, passed in by `cake hub proxy`), a write is let
//! through only when it is `POST /repos/<owner>/<repo>/pulls`, opening a pull request. Every other
//! write there is refused with a 403 and never sent: a merge (`PUT .../pulls/N/merge`), a branch
//! or ref written through the API (`.../git/refs`), settings (`PATCH /repos/<owner>/<repo>`),
//! rules, protection, hooks, keys, secrets, collaborators, issues, labels, and anything under
//! `/orgs/<owner>`. Reads (GET, HEAD) go on, as `cake pr open` needs them.
//!
//! Fail closed where the path cannot be read as one owner: with any gate set, a write whose path
//! holds a `%` (an encoded name), an empty segment (`//`) or a `..`, or that names a repository
//! by number (`/repositories/<id>/...`), is refused for every owner, since it cannot be shown not
//! to reach a gated one. So is a write that names its target owner in the body, not the path:
//! `POST /repos/<o>/<r>/transfer` (new_owner), `.../forks` (organization) and `.../generate`
//! (owner), for any `<o>`.
//!
//! Not covered, sent as before:
//! - `POST /graphql`. A GraphQL mutation names its target by node id, not by owner, so this gate
//!   cannot tell a gated owner's merge from any other.
//! - `/teams/<id>/repos/<owner>/...`: a team found by number, not by its org's name.
//! - `/organizations/<id>/...`: an org found by number.
//! - `/user/memberships/orgs/<owner>`: the token's own membership in the org.
//!
//! The gate keeps callers apart from no one: any process of the hub's uid (and root) may call it.
//! Git transport (a push) never goes through the hub; cake's own verbs refuse it by the same
//! policy.

use http::{Method, StatusCode};

/// The last segment of `/repos/<o>/<r>/<act>` writes whose body names the owner they write into.
const BODY_OWNER: [&str; 3] = ["transfer", "forks", "generate"];

/// The owners and owner/repo names whose writes are kept to opening a pull request.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    /// lowercased: `owner` or `owner/repo`
    limited: Vec<String>,
}

impl Gate {
    pub fn new<I: IntoIterator<Item = String>>(limited: I) -> Gate {
        Gate {
            limited: limited
                .into_iter()
                .map(|m| m.trim().to_ascii_lowercase())
                .filter(|m| !m.is_empty())
                .collect(),
        }
    }

    /// The names this gate keeps, as `describe` says them.
    pub fn limited(&self) -> &[String] {
        &self.limited
    }

    fn gated(&self, owner: &str, repo: Option<&str>) -> bool {
        self.limited.iter().any(|m| match m.split_once('/') {
            None => m == owner,
            Some((o, r)) => o == owner && repo == Some(r),
        })
    }

    /// Lets `method path` through, or the hub's refusal for it: see the module's rules.
    pub fn check(&self, method: &Method, path: &str) -> Result<(), (StatusCode, String)> {
        if self.limited.is_empty() || *method == Method::GET || *method == Method::HEAD {
            return Ok(());
        }
        let p = path.to_ascii_lowercase();
        let rest = p.strip_prefix('/').unwrap_or(&p);
        let segs: Vec<&str> = rest.split('/').collect();
        let unreadable = p.contains('%')
            || segs.iter().any(|s| s.is_empty() || *s == "..")
            || segs.first() == Some(&"repositories");
        if unreadable {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "cake hub: {method} {path} is refused: its path cannot be read as one owner, and writes to {} are kept to opening a pull request; nothing was sent\n",
                    self.limited.join(", ")
                ),
            ));
        }
        // a call whose body names the owner it writes into (a transfer's new_owner, a fork's
        // organization, a template's owner): the path cannot say it is not a gated owner, so
        // while a gate is set it is refused for every owner
        if let ["repos", _, _, act] = segs.as_slice() {
            if BODY_OWNER.contains(act) {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "cake hub: {method} {path} is refused: its body may name {} as the owner it writes into, and writes there are kept to opening a pull request; nothing was sent\n",
                        self.limited.join(", ")
                    ),
                ));
            }
        }
        let owner = match segs.as_slice() {
            ["repos", owner, repo, ..] if self.gated(owner, Some(*repo)) => *owner,
            ["orgs", owner, ..] if self.gated(owner, None) => *owner,
            _ => return Ok(()),
        };
        if *method == Method::POST && segs.len() == 4 && segs[3] == "pulls" {
            return Ok(());
        }
        Err((
            StatusCode::FORBIDDEN,
            format!(
                "cake hub: {method} {path} is refused: {owner} is kept by cake's push policy to opening a pull request (POST /repos/{owner}/<repo>/pulls); no merge, settings or admin call is sent there; nothing was sent\n"
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::Gate;
    use http::{Method, StatusCode};

    fn bs() -> Gate {
        Gate::new(["Bounded-Systems".to_string()])
    }

    fn ok(g: &Gate, m: Method, p: &str) -> bool {
        g.check(&m, p).is_ok()
    }

    #[test]
    fn a_gated_owner_may_open_a_pull_request_and_read() {
        let g = bs();
        assert!(ok(&g, Method::POST, "/repos/bounded-systems/site/pulls"));
        assert!(ok(&g, Method::POST, "/repos/Bounded-Systems/.github/pulls"));
        for p in [
            "/repos/bounded-systems/site",
            "/repos/bounded-systems/site/pulls?state=open&head=bounded-systems:x",
            "/repos/bounded-systems/site/branches/main",
            "/orgs/bounded-systems/repos",
        ] {
            assert!(ok(&g, Method::GET, p), "{p}");
            assert!(ok(&g, Method::HEAD, p), "{p}");
        }
    }

    #[test]
    fn every_other_write_to_a_gated_owner_is_refused() {
        let g = bs();
        for (m, p) in [
            // merge
            (Method::PUT, "/repos/bounded-systems/site/pulls/7/merge"),
            // a pull request edited (closed, retargeted) or its auto-merge
            (Method::PATCH, "/repos/bounded-systems/site/pulls/7"),
            // a ref written through the API: a push past git, forced or not
            (Method::POST, "/repos/bounded-systems/site/git/refs"),
            (Method::PATCH, "/repos/bounded-systems/site/git/refs/heads/main"),
            (Method::DELETE, "/repos/bounded-systems/site/git/refs/heads/x"),
            // settings and admin
            (Method::PATCH, "/repos/bounded-systems/site"),
            (Method::DELETE, "/repos/bounded-systems/site"),
            (Method::PUT, "/repos/bounded-systems/site/branches/main/protection"),
            (Method::POST, "/repos/bounded-systems/site/rulesets"),
            (Method::POST, "/repos/bounded-systems/site/hooks"),
            (Method::POST, "/repos/bounded-systems/site/keys"),
            (Method::PUT, "/repos/bounded-systems/site/actions/secrets/X"),
            (Method::PUT, "/repos/bounded-systems/site/collaborators/someone"),
            (Method::POST, "/repos/bounded-systems/site/transfer"),
            // issues, labels, comments: not one of the two acts
            (Method::POST, "/repos/bounded-systems/site/issues"),
            (Method::POST, "/repos/bounded-systems/site/labels"),
            // the org
            (Method::POST, "/orgs/bounded-systems/repos"),
            (Method::PATCH, "/orgs/bounded-systems"),
            (Method::PUT, "/orgs/bounded-systems/memberships/someone"),
            // case and a trailing slash change nothing
            (Method::PUT, "/repos/BOUNDED-SYSTEMS/site/pulls/7/merge"),
            (Method::POST, "/repos/bounded-systems/site/pulls/"),
            (Method::POST, "/repos/bounded-systems/site/pulls/7/reviews"),
        ] {
            let e = g.check(&m, p).expect_err(p);
            assert_eq!(e.0, StatusCode::FORBIDDEN, "{m} {p}");
            assert!(e.1.contains("nothing was sent"), "{}", e.1);
        }
    }

    #[test]
    fn a_write_whose_owner_cannot_be_read_is_refused_while_a_gate_is_set() {
        let g = bs();
        for p in [
            "/repos/%62ounded-systems/site/pulls/7/merge",
            "/repos//bounded-systems/site/pulls/7/merge",
            "/repos/x/../bounded-systems/site",
            "/repositories/123/pulls/7/merge",
        ] {
            assert!(!ok(&g, Method::PUT, p), "{p}");
        }
        // a write that names its owner in the body, from any owner's repository
        for p in ["/repos/bdelanghe/site/transfer", "/repos/bdelanghe/site/forks", "/repos/bdelanghe/tmpl/generate"] {
            assert!(!ok(&g, Method::POST, p), "{p}");
        }
        assert!(ok(&g, Method::GET, "/repos/bdelanghe/site/forks"));
        // with no gate, nothing changes
        let none = Gate::new(Vec::<String>::new());
        assert!(ok(&none, Method::POST, "/repos/bdelanghe/site/transfer"));
        assert!(ok(&none, Method::PUT, "/repositories/123/pulls/7/merge"));
        assert!(ok(&none, Method::PUT, "/repos/bounded-systems/site/pulls/7/merge"));
    }

    #[test]
    fn other_owners_and_graphql_are_as_they_were() {
        let g = bs();
        for (m, p) in [
            (Method::PUT, "/repos/bdelanghe/cake/pulls/7/merge"),
            (Method::PATCH, "/repos/bdelanghe/cake"),
            (Method::POST, "/repos/bounded-systemsx/r/git/refs"),
            (Method::POST, "/orgs/empathic/repos"),
            (Method::POST, "/graphql"),
        ] {
            assert!(ok(&g, m.clone(), p), "{m} {p}");
        }
    }

    #[test]
    fn a_repository_gate_keeps_that_repository_only() {
        let g = Gate::new(["acme/shut".to_string()]);
        assert!(!ok(&g, Method::PUT, "/repos/acme/shut/pulls/1/merge"));
        assert!(ok(&g, Method::POST, "/repos/acme/shut/pulls"));
        assert!(ok(&g, Method::PUT, "/repos/acme/open/pulls/1/merge"));
        assert!(ok(&g, Method::PATCH, "/orgs/acme"));
    }
}
