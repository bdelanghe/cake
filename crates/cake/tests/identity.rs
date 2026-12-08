//! The GitHub account cake acts as (identity.rs), end to end: a targets file declares it, a
//! stand-in `gh` holds a keyring token per login and answers `GET /user` by the token it is given,
//! and every API call it gets is logged with that token. Nothing reaches GitHub.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PLAN: &str =
    "[[slice]]\nid='pr/1'\ntitle='one'\ntake=['a.txt']\n[fridge]\ntake=[]\n";

struct World {
    _d: tempfile::TempDir,
    root: PathBuf,
    gh: PathBuf,
    log: PathBuf,
    targets: PathBuf,
}

/// A plan, a targets file that declares `dana` for `acme`, and a gh whose keyring has `dana` and
/// `mallory`. A token `tok-<login>-…` is that login's; any other is nobody's.
fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    std::fs::write(root.join("plan.toml"), PLAN).unwrap();
    let (gh, log, targets) = (
        root.join("gh"),
        root.join("gh.log"),
        root.join("targets.toml"),
    );
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
"auth token")
  case "$6" in dana|mallory) echo "tok-$6-keyring";; *) exit 1;; esac;;
"api user")
  case "$GH_TOKEN" in tok-dana-*) echo dana;; tok-mallory-*) echo mallory;; *) exit 1;; esac;;
*)
  cat > /dev/null
  echo "[$GH_TOKEN] $*" >> '{}'
  printf 'HTTP/2.0 200 OK\n\n[]';;
esac
"#,
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(&targets, "[[bakehouse]]\nowner = \"acme\"\ngh_user = \"dana\"\n").unwrap();
    World {
        _d: d,
        root,
        gh,
        log,
        targets,
    }
}

/// `cake fetch` for `repo`, with the caller's `GH_TOKEN` as given (none: unset).
fn fetch(w: &World, repo: &str, gh_token: Option<&str>) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(&w.root)
        .env("CAKE_GH", &w.gh)
        .env("CAKE_TARGETS", &w.targets)
        .env("HOME", w.root.join("home"))
        .env("XDG_STATE_HOME", w.root.join("state"))
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .args(["fetch", "--plan", "plan.toml", "--github-repo", repo]);
    if let Some(t) = gh_token {
        c.env("GH_TOKEN", t);
    }
    c.output().unwrap()
}

fn calls(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_declared_account_is_acted_as_with_no_token_in_the_callers_environment() {
    let w = world();
    let o = fetch(&w, "acme/lamp", None);
    assert!(o.status.success(), "{}", said(&o));
    // every request carried dana's keyring token
    let log = calls(&w.log);
    assert!(!log.is_empty());
    assert!(
        log.lines().all(|l| l.starts_with("[tok-dana-keyring] api -X GET repos/acme/lamp/")),
        "{log}"
    );
    // it says who it acts as and why, and no token is printed
    let said = said(&o);
    assert!(
        said.contains("github: acme/lamp as dana ([[bakehouse]] owner = \"acme\" in ")
            && said.contains("token from gh's keyring"),
        "{said}"
    );
    assert!(!said.contains("tok-"), "{said}");
}

#[test]
fn a_callers_token_of_another_account_is_refused_and_nothing_is_sent() {
    let w = world();
    let o = fetch(&w, "acme/lamp", Some("tok-mallory-env"));
    assert!(!o.status.success());
    let said = said(&o);
    assert!(
        said.contains("GH_TOKEN is set and acts as mallory")
            && said.contains("acme/lamp is declared to act as dana")
            && said.contains("nothing was sent"),
        "{said}"
    );
    assert!(!said.contains("tok-"), "{said}");
    assert_eq!(calls(&w.log), "");
    // one GitHub will not name is refused the same way
    let o = fetch(&w, "acme/lamp", Some("opaque"));
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("does not say whose it is"));
    assert_eq!(calls(&w.log), "");
}

#[test]
fn a_callers_token_of_the_declared_account_is_named_and_the_stores_token_is_used() {
    let w = world();
    let o = fetch(&w, "acme/lamp", Some("tok-dana-env"));
    assert!(o.status.success(), "{}", said(&o));
    let said = said(&o);
    assert!(
        said.contains("GH_TOKEN is set and is dana's, the declared account"),
        "{said}"
    );
    assert!(!said.contains("tok-"), "{said}");
    let log = calls(&w.log);
    assert!(log.lines().all(|l| l.starts_with("[tok-dana-keyring] ")), "{log}");
}

#[test]
fn a_repository_with_no_declared_account_is_left_to_gh() {
    let w = world();
    // another owner: the caller's token (here mallory's) goes through untouched, nothing is said
    let o = fetch(&w, "elsewhere/lamp", Some("tok-mallory-env"));
    assert!(o.status.success(), "{}", said(&o));
    assert!(!said(&o).contains("github:"), "{}", said(&o));
    let log = calls(&w.log);
    assert!(log.lines().all(|l| l.starts_with("[tok-mallory-env] ")), "{log}");
}

#[test]
fn a_declared_account_gh_is_not_logged_in_as_stops_the_run() {
    let w = world();
    std::fs::write(&w.targets, "[[wip]]\nrepo = \"acme/lamp\"\ngh_user = \"nobody\"\n").unwrap();
    let o = fetch(&w, "acme/lamp", None);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no token for nobody") && err.contains("nothing was sent"), "{err}");
    assert_eq!(calls(&w.log), "");
}
