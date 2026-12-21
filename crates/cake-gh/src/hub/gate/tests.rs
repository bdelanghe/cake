//! The gate's tests, in a file of their own: `gate.rs` declares this module under
//! `#[cfg(test)]`, so nothing here is built into cake. The paths below are writes the gate must
//! refuse (a merge, a ref written through the API); cake-core's ref-write tripwire names this
//! file as a test-only site, and `gate.rs` itself stays unnamed, so a ref write there still trips it.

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
