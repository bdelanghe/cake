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

/// A checkout whose origin is acme/lamp at GitHub by ssh, and a stand-in `git` first on PATH: a
/// `fetch` is not run but logged, with the token it was given, the address it would reach and
/// what git's credential lookup for github.com answers in that environment; anything else is git.
fn checkout(w: &World, owner_repo: &str) -> (PathBuf, PathBuf, PathBuf) {
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .expect("git on PATH");
    let (repo, bin, log) = (w.root.join("repo"), w.root.join("bin"), w.root.join("git.log"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    for a in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", &format!("git@github.com:{owner_repo}.git")],
    ] {
        assert!(Command::new(&real).current_dir(&repo).args(a).status().unwrap().success());
    }
    std::fs::write(
        bin.join("git"),
        format!(
            r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = fetch ]; then
    {{
      echo "token=$CAKE_GIT_TOKEN prompt=$GIT_TERMINAL_PROMPT"
      '{real}' "$1" "$2" ls-remote --get-url origin
      test -z "$CAKE_GIT_TOKEN" || printf 'protocol=https\nhost=github.com\n\n' | '{real}' credential fill 2>&1
    }} >> '{log}'
    exit 0
  fi
done
exec '{real}' "$@"
"#,
            real = real.display(),
            log = log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    (repo, bin, log)
}

/// `cake stand --fetch` in that checkout, with the caller's `GH_TOKEN` as given.
fn stand_fetch(w: &World, repo: &Path, bin: &Path, gh_token: Option<&str>) -> Output {
    let mut path = vec![bin.to_path_buf()];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(repo)
        .env("PATH", std::env::join_paths(path).unwrap())
        .env("CAKE_GH", &w.gh)
        .env("CAKE_TARGETS", &w.targets)
        .env("HOME", w.root.join("home"))
        .env("XDG_STATE_HOME", w.root.join("state"))
        // no git configuration of the machine's or the user's: only what cake gives
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", w.root.join("xdg"))
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .args(["stand", "--fetch", "--plan"])
        .arg(w.root.join("plan.toml"));
    if let Some(t) = gh_token {
        c.env("GH_TOKEN", t);
    }
    c.output().unwrap()
}

#[test]
fn git_fetches_as_the_declared_account_over_https_with_the_token_cake_got() {
    let w = world();
    let (repo, bin, log) = checkout(&w, "acme/lamp");
    let o = stand_fetch(&w, &repo, &bin, None);
    let (said, log) = (said(&o), calls(&log));
    // git was given dana's keyring token, would reach GitHub over https though origin is ssh,
    // and git's own credential lookup answers with that token; it may not prompt
    assert!(log.contains("token=tok-dana-keyring prompt=0\n"), "{log}\n{said}");
    assert!(log.contains("https://github.com/acme/lamp.git\n"), "{log}");
    assert!(
        log.contains("username=x-access-token\n") && log.contains("password=tok-dana-keyring\n"),
        "{log}"
    );
    // cake says who, and prints no token
    assert!(
        said.contains("github: acme/lamp as dana (") && said.contains("git fetches and pushes as it too"),
        "{said}"
    );
    assert!(!said.contains("tok-"), "{said}");
}

#[test]
fn git_is_not_run_with_a_callers_token_of_another_account() {
    let w = world();
    let (repo, bin, log) = checkout(&w, "acme/lamp");
    let o = stand_fetch(&w, &repo, &bin, Some("tok-mallory-env"));
    let said = said(&o);
    assert!(!o.status.success(), "{said}");
    assert!(said.contains("GH_TOKEN is set and acts as mallory"), "{said}");
    assert_eq!(calls(&log), "", "no fetch ran");
    assert!(!said.contains("tok-"), "{said}");
}

#[test]
fn git_for_a_repository_with_no_declared_account_is_left_as_it_is_set_up() {
    let w = world();
    let (repo, bin, log) = checkout(&w, "other/thing");
    let o = stand_fetch(&w, &repo, &bin, None);
    let log = calls(&log);
    // no token, no rewrite: the ssh address and git's own helpers stand
    assert!(log.contains("token= prompt=\n"), "{log}\n{}", said(&o));
    assert!(log.contains("git@github.com:other/thing.git\n"), "{log}");
    assert!(!log.contains("tok-") && !said(&o).contains("github: "), "{log}");
}
