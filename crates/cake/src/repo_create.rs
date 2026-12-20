//! `cake repo create <owner>/<name> --private|--public --why TEXT [--github gh] [--log FILE] [--apply]`:
//! one new, empty repository on GitHub under a named owner, and nothing else set: no
//! description, no settings, no ruleset, no first commit. Dry by default; `--apply` creates it.
//!
//! Every read fails closed: an answer that is not exactly the one expected (a status, a field
//! that is missing or of another type) is a refusal, and nothing is sent. The visibility is
//! never a default: exactly one of `--private` and `--public` is given. Each creation is
//! logged before it is asked for and again after, in a JSON-lines file; when the first line
//! cannot be written, nothing is sent.
//!
//! The verb checks no signature. Whether a repository may be created, and whether it may be
//! public, is decided before this verb is run.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::cli::flags;

pub(crate) const USAGE: &str = "usage: cake repo create <owner>/<name> --private|--public --why TEXT [--github gh] [--log FILE] [--apply]";

/// What the command line asks for.
pub(crate) struct Asked {
    pub owner: String,
    pub name: String,
    pub private: bool,
    pub why: String,
    pub github: Option<String>,
    pub log: Option<String>,
    pub apply: bool,
}

/// An owner as GitHub writes one: letters, digits and single hyphens, 1 to 39 long.
fn is_owner(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
}

/// A repository name GitHub keeps as given: letters, digits, `.`, `_` and `-`, 1 to 100 long,
/// not `.` or `..`, no leading `.` or `-`, and no `.git` ending (GitHub drops it).
fn is_name(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !s.starts_with('.')
        && !s.starts_with('-')
        && !s.to_ascii_lowercase().ends_with(".git")
}

/// `args` is the whole command line after `cake`: `repo create <owner>/<name> <flags>`.
pub(crate) fn parse(args: &[String]) -> Result<Asked> {
    let Some(full) = args.get(2).filter(|a| !a.starts_with('-')) else {
        bail!("the repository to create is not named; nothing was done. {USAGE}");
    };
    let f = flags(
        args,
        3,
        &["--why", "--github", "--log"],
        &["--private", "--public", "--apply"],
        USAGE,
    )?;
    let Some((owner, name)) = full.split_once('/') else {
        bail!("`{full}` is not <owner>/<name>; nothing was done. {USAGE}");
    };
    if !is_owner(owner) || !is_name(name) {
        bail!("`{full}` is not an <owner>/<name> GitHub keeps as written; nothing was done. {USAGE}");
    }
    let private = match (f.has("--private"), f.has("--public")) {
        (true, false) => true,
        (false, true) => false,
        _ => bail!("give exactly one of --private and --public; nothing was done. {USAGE}"),
    };
    let Some(why) = f.get("--why").map(str::trim).filter(|w| !w.is_empty()) else {
        bail!("--why is needed: the log says why each repository was created; nothing was done. {USAGE}");
    };
    Ok(Asked {
        owner: owner.to_string(),
        name: name.to_string(),
        private,
        why: why.to_string(),
        github: f.get("--github").map(String::from),
        log: f.get("--log").map(String::from),
        apply: f.has("--apply"),
    })
}

/// The one request that creates the repository, and who asks.
pub(crate) struct Plan {
    /// the login gh is signed in as
    pub by: String,
    /// `<owner>/<name>`, the owner as GitHub writes it
    pub full_name: String,
    pub path: String,
    pub body: Value,
    pub private: bool,
}

fn get(github: &str, path: &str) -> Result<(u16, Value)> {
    cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: "GET".into(),
            path: path.to_string(),
            body: Value::Null,
            slice: None,
        },
    )
}

/// A string field that must be there and not empty.
fn text<'a>(v: &'a Value, key: &str, of: &str) -> Result<&'a str> {
    match v[key].as_str() {
        Some(s) if !s.is_empty() => Ok(s),
        _ => bail!("{of} named no {key}; nothing was sent"),
    }
}

/// Read who asks, what the owner is, and that the name is free. Sends nothing that writes.
pub(crate) fn check(github: &str, a: &Asked) -> Result<Plan> {
    let (status, me) = get(github, "/user")?;
    if status != 200 {
        bail!("GET /user -> {status}: who is asking could not be read; nothing was sent");
    }
    let by = text(&me, "login", "GET /user")?.to_string();

    let owner_path = format!("/users/{}", a.owner);
    let (status, owner) = get(github, &owner_path)?;
    if status != 200 {
        bail!("GET {owner_path} -> {status}: the owner could not be read; nothing was sent");
    }
    let login = text(&owner, "login", &format!("GET {owner_path}"))?;
    if !login.eq_ignore_ascii_case(&a.owner) {
        bail!("GET {owner_path} answered for {login}, not {}; nothing was sent", a.owner);
    }
    let path = match text(&owner, "type", &format!("GET {owner_path}"))? {
        "Organization" => format!("/orgs/{login}/repos"),
        "User" if login.eq_ignore_ascii_case(&by) => "/user/repos".to_string(),
        "User" => bail!(
            "{login} is a user, and gh is signed in as {by}: a user's repository is created by that user alone; nothing was sent"
        ),
        other => bail!("{login} is a {other}, neither a user nor an organization; nothing was sent"),
    };

    let full_name = format!("{login}/{}", a.name);
    let repo_path = format!("/repos/{full_name}");
    let (status, _) = get(github, &repo_path)?;
    match status {
        404 => {}
        200 => bail!("{full_name} already exists; nothing was sent"),
        s => bail!("GET {repo_path} -> {s}: whether {full_name} exists could not be read; nothing was sent"),
    }
    Ok(Plan {
        by,
        full_name,
        path,
        // the name and the visibility, and nothing else
        body: json!({ "name": a.name, "private": a.private }),
        private: a.private,
    })
}

/// Send the one request and hold GitHub's answer to what was asked. Returns the repository's
/// page. An answer that is not a 201 for this name and this visibility is an error that says a
/// repository may exist all the same.
pub(crate) fn create(github: &str, p: &Plan) -> Result<String> {
    let unsure = format!(
        "{} may or may not exist now: read it before asking again",
        p.full_name
    );
    let (status, v) = cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: "POST".into(),
            path: p.path.clone(),
            body: p.body.clone(),
            slice: None,
        },
    )
    .map_err(|e| anyhow::anyhow!("POST {} did not answer ({e:#}); {unsure}", p.path))?;
    if status != 201 {
        let said = v["message"].as_str().unwrap_or("no message");
        bail!("POST {} -> {status} ({said}); {unsure}", p.path);
    }
    if v["full_name"].as_str() != Some(p.full_name.as_str()) {
        bail!(
            "POST {} -> 201, but for {}, not {}; a repository was created under another name",
            p.path,
            v["full_name"],
            p.full_name
        );
    }
    if v["private"].as_bool() != Some(p.private) {
        bail!(
            "POST {} -> 201 and {} exists, but its `private` is {}, not {}; set it right by hand",
            p.path,
            p.full_name,
            v["private"],
            p.private
        );
    }
    match v["html_url"].as_str() {
        Some(u) if !u.is_empty() => Ok(u.to_string()),
        _ => bail!("POST {} -> 201 and {} exists, but the answer named no html_url", p.path, p.full_name),
    }
}

fn visibility(private: bool) -> &'static str {
    if private { "private" } else { "public" }
}

/// One log line: who, what, why and which step (`asking`, `created` or `failed`).
fn entry(a: &Asked, p: &Plan, at: u64, step: &str, more: Value) -> String {
    json!({
        "at": at,
        "verb": "repo create",
        "repo": p.full_name,
        "visibility": visibility(p.private),
        "by": p.by,
        "why": a.why,
        "step": step,
        "more": more,
    })
    .to_string()
}

/// The log without `--log`: `$XDG_STATE_HOME/cake/repo-create.jsonl`, else under the account's
/// own `~/.local/state`.
fn default_log() -> Result<std::path::PathBuf> {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => std::path::PathBuf::from(s),
        None => crate::cli::account_home()?.join(".local/state"),
    };
    Ok(state.join("cake/repo-create.jsonl"))
}

/// The verb. `append` writes one line to the log file (main.rs's redacting writer).
pub(crate) fn run(args: &[String], append: &dyn Fn(&str, &str) -> Result<()>) -> Result<()> {
    let a = parse(args)?;
    let github = cake_gh::client::land_base(a.github.as_deref())?;
    let plan = check(&github, &a)?;
    let what = format!(
        "{} ({}), as {}: POST {} {}",
        plan.full_name,
        visibility(plan.private),
        plan.by,
        plan.path,
        plan.body
    );
    if !a.apply {
        cake_core::redacted_println!("would create {what}");
        cake_core::redacted_println!("dry run. To act: add --apply");
        return Ok(());
    }
    let log = match &a.log {
        Some(l) => std::path::PathBuf::from(l),
        None => default_log()?,
    };
    if let Some(dir) = log.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| anyhow::anyhow!("the log's folder {} could not be made ({e}); nothing was sent", dir.display()))?;
    }
    let Some(log) = log.to_str() else {
        bail!("the log's path is not text; nothing was sent");
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    append(log, &entry(&a, &plan, at, "asking", Value::Null))
        .map_err(|e| anyhow::anyhow!("the log {log} could not be written ({e:#}); nothing was sent"))?;
    match create(&github, &plan) {
        Ok(page) => {
            append(log, &entry(&a, &plan, at, "created", json!({ "html_url": page })))
                .map_err(|e| anyhow::anyhow!("{} was created ({page}), but the log {log} could not be written: {e:#}", plan.full_name))?;
            cake_core::redacted_println!("created {} ({}): {page}", plan.full_name, visibility(plan.private));
            cake_core::redacted_println!("logged in {log}");
            Ok(())
        }
        Err(e) => {
            let _ = append(log, &entry(&a, &plan, at, "failed", json!({ "error": format!("{e:#}") })));
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_name, is_owner, parse};

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn names_github_would_rewrite_or_refuse_are_refused() {
        for ok in ["bdelanghe", "bounded-systems", "a", "A1"] {
            assert!(is_owner(ok), "{ok}");
        }
        for bad in ["", "-a", "a-", "a--b", "a.b", "a_b", "a/b", "a b"] {
            assert!(!is_owner(bad), "{bad}");
        }
        for ok in ["review-gate", "gh-octo", "a.b_c", "x"] {
            assert!(is_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".github", "-x", "x.git", "x.GIT", "a/b", "a b", "a?b"] {
            assert!(!is_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_visibility_is_never_a_default_and_apply_is_only_a_word_of_its_own() {
        let a = parse(&words("repo create o/n --private --why trial")).unwrap();
        assert!(a.private && !a.apply);
        let a = parse(&words("repo create o/n --public --why trial --apply")).unwrap();
        assert!(!a.private && a.apply);
        for bad in [
            "repo create o/n --why trial",
            "repo create o/n --private --public --why trial",
            "repo create o/n --private",
            "repo create o/n --private --why --apply",
            "repo create o/n --private --log --apply --why x",
            "repo create --private --why x",
            "repo create o --private --why x",
            "repo create o/n/x --private --why x",
            "repo create o/n --private --why x --force",
            "repo create o/n --private --why x extra",
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad}");
        }
        // a value that only looks like the word: not an apply
        let a = parse(&words("repo create o/n --private --why apply")).unwrap();
        assert!(!a.apply);
    }
}
