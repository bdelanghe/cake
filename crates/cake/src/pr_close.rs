//! `cake pr close <owner>/<repo>#<number> --head SHA --why TEXT [--comment TEXT] [--github gh]
//! [--log FILE] [--apply]`: close one open pull request without merging it, and nothing else: no
//! branch deleted, no label. Dry by default; `--apply` closes it.
//!
//! With `--comment`, one comment is posted on the pull request first, and the close is asked for
//! only once GitHub has answered that the comment is there. A comment that fails means nothing is
//! closed. The comment is the readers' word; `--why` is the log's.
//!
//! The close is pinned to a head: `--head` is the full commit the caller read the pull request
//! at, and a pull request whose head is another commit by now is refused. Every read fails
//! closed: an answer that is not exactly the one expected (a status, a field that is missing or
//! of another type) is a refusal, and nothing is sent. Each close is logged before it is asked
//! for and again after, in a JSON-lines file; when the first line cannot be written, nothing is
//! sent.
//!
//! The verb checks no signature and reads no queue. Whether the pull request may be closed is
//! decided before this verb is run.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::cli::flags;

pub(crate) const USAGE: &str = "usage: cake pr close <owner>/<repo>#<number> --head SHA --why TEXT [--comment TEXT] [--github gh] [--log FILE] [--apply]";

/// What the command line asks for.
pub(crate) struct Asked {
    pub owner: String,
    pub name: String,
    pub number: u64,
    pub head: String,
    pub why: String,
    /// the comment posted before the close, if one is asked for
    pub comment: Option<String>,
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

/// A repository name: letters, digits, `.`, `_` and `-`, 1 to 100 long, no leading `.` or `-`.
fn is_name(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !s.starts_with('.')
        && !s.starts_with('-')
}

/// A pull request's number as written: digits alone, no sign, no leading zero, above zero.
fn number(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `args` is the whole command line after `cake`: `pr close <owner>/<repo>#<number> <flags>`.
pub(crate) fn parse(args: &[String]) -> Result<Asked> {
    let Some(which) = args.get(2).filter(|a| !a.starts_with('-')) else {
        bail!("the pull request is not named; nothing was done. {USAGE}");
    };
    let f = flags(
        args,
        3,
        &["--head", "--why", "--comment", "--github", "--log"],
        &["--apply"],
        USAGE,
    )?;
    let named = which
        .split_once('#')
        .and_then(|(full, n)| Some((full.split_once('/')?, number(n)?)));
    let Some(((owner, name), n)) = named else {
        bail!("`{which}` is not <owner>/<repo>#<number>; nothing was done. {USAGE}");
    };
    if !is_owner(owner) || !is_name(name) {
        bail!("`{which}` does not name an <owner>/<repo> GitHub would hold; nothing was done. {USAGE}");
    }
    let Some(head) = f.get("--head") else {
        bail!("--head is needed: the full commit the pull request was read at; nothing was done. {USAGE}");
    };
    if !cake_core::seal::is_full_id(head) {
        bail!("--head is a full commit id, forty lowercase hex digits; nothing was done. {USAGE}");
    }
    let Some(why) = f.get("--why").map(str::trim).filter(|w| !w.is_empty()) else {
        bail!("--why is needed: the log says why each pull request was closed; nothing was done. {USAGE}");
    };
    let comment = match f.get("--comment") {
        None => None,
        Some(c) if c.trim().is_empty() => {
            bail!("--comment is given with no text; nothing was done. {USAGE}")
        }
        Some(c) => Some(c.to_string()),
    };
    Ok(Asked {
        owner: owner.to_string(),
        name: name.to_string(),
        number: n,
        head: head.to_string(),
        why: why.to_string(),
        comment,
        github: f.get("--github").map(String::from),
        log: f.get("--log").map(String::from),
        apply: f.has("--apply"),
    })
}

/// The one request that closes the pull request, and who asks.
pub(crate) struct Plan {
    /// the login gh is signed in as
    pub by: String,
    /// `<owner>/<repo>` as GitHub writes it
    pub full_name: String,
    pub number: u64,
    pub path: String,
    pub body: Value,
    /// the pull request's title, for the dry run and the log
    pub title: String,
    /// with `--comment`: the comment's request path and body, sent before the close
    pub comment: Option<(String, Value)>,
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

/// Read who asks and the pull request: open, in this repository, and at `--head`. Sends nothing
/// that writes.
pub(crate) fn check(github: &str, a: &Asked) -> Result<Plan> {
    let (status, me) = get(github, "/user")?;
    if status != 200 {
        bail!("GET /user -> {status}: who is asking could not be read; nothing was sent");
    }
    let by = text(&me, "login", "GET /user")?.to_string();

    let asked = format!("{}/{}", a.owner, a.name);
    let path = format!("/repos/{asked}/pulls/{}", a.number);
    let of = format!("GET {path}");
    let (status, pr) = get(github, &path)?;
    if status != 200 {
        bail!("{of} -> {status}: the pull request could not be read; nothing was sent");
    }
    if pr["number"].as_u64() != Some(a.number) {
        bail!("{of} answered for number {}, not {}; nothing was sent", pr["number"], a.number);
    }
    let full_name = text(&pr["base"]["repo"], "full_name", &format!("{of}, in its base repository,"))?.to_string();
    if !full_name.eq_ignore_ascii_case(&asked) {
        bail!("{of} answered for {full_name}, not {asked}: it was renamed or moved; nothing was sent");
    }
    let at = format!("{full_name}#{}", a.number);
    match text(&pr, "state", &of)? {
        "open" => {}
        "closed" if pr["merged"].as_bool() == Some(true) => bail!("{at} is merged already; nothing was sent"),
        "closed" => bail!("{at} is closed already; nothing was sent"),
        other => bail!("{at} is `{other}`, not open; nothing was sent"),
    }
    let head = text(&pr["head"], "sha", &format!("{of}, for its head,"))?;
    if head != a.head {
        bail!("{at} is at {head}, not at --head {}: it moved since it was read; nothing was sent", a.head);
    }
    let title = text(&pr, "title", &of)?.to_string();
    Ok(Plan {
        by,
        number: a.number,
        // the state, and nothing else
        path: format!("/repos/{full_name}/pulls/{}", a.number),
        // a pull request's comments are its issue's
        comment: a.comment.as_ref().map(|c| {
            (format!("/repos/{full_name}/issues/{}/comments", a.number), json!({ "body": c }))
        }),
        full_name,
        body: json!({ "state": "closed" }),
        title,
    })
}

/// Send the one request and hold GitHub's answer to what was asked. Returns the pull request's
/// page. An answer that is not a 200 for this pull request, closed and not merged, is an error
/// that says it may be closed all the same.
pub(crate) fn close(github: &str, p: &Plan) -> Result<String> {
    let at = format!("{}#{}", p.full_name, p.number);
    let unsure = format!("{at} may or may not be closed now: read it before asking again");
    let (status, v) = cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: "PATCH".into(),
            path: p.path.clone(),
            body: p.body.clone(),
            slice: None,
        },
    )
    .map_err(|e| anyhow::anyhow!("PATCH {} did not answer ({e:#}); {unsure}", p.path))?;
    if status != 200 {
        let said = v["message"].as_str().unwrap_or("no message");
        bail!("PATCH {} -> {status} ({said}); {unsure}", p.path);
    }
    if v["number"].as_u64() != Some(p.number) {
        bail!("PATCH {} -> 200, but for number {}, not {}; {unsure}", p.path, v["number"], p.number);
    }
    if v["state"].as_str() != Some("closed") {
        bail!("PATCH {} -> 200, but {at}'s state is {}, not closed", p.path, v["state"]);
    }
    if v["merged"].as_bool() != Some(false) {
        bail!("PATCH {} -> 200 and {at} is closed, but its `merged` is {}, not false", p.path, v["merged"]);
    }
    match v["html_url"].as_str() {
        Some(u) if !u.is_empty() => Ok(u.to_string()),
        _ => bail!("PATCH {} -> 200 and {at} is closed, but the answer named no html_url", p.path),
    }
}

/// Post the one comment and hold GitHub's answer to what was asked. Returns the comment's page.
/// An answer that is not a 201 with this body, on this pull request, is an error that says the
/// comment may be there all the same and that nothing was closed.
pub(crate) fn comment(github: &str, p: &Plan, path: &str, body: &Value) -> Result<String> {
    let at = format!("{}#{}", p.full_name, p.number);
    let unsure = format!(
        "{at} may or may not have the comment now, and it was not closed: read it before asking again"
    );
    let (status, v) = cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: "POST".into(),
            path: path.to_string(),
            body: body.clone(),
            slice: None,
        },
    )
    .map_err(|e| anyhow::anyhow!("POST {path} did not answer ({e:#}); {unsure}"))?;
    if status != 201 {
        let said = v["message"].as_str().unwrap_or("no message");
        bail!("POST {path} -> {status} ({said}); {unsure}");
    }
    if v["body"] != body["body"] {
        bail!("POST {path} -> 201, but the comment's body is not the one sent; {unsure}");
    }
    // the issue a comment is on is named only by its API link
    let on = format!("/repos/{}/issues/{}", p.full_name, p.number);
    match v["issue_url"].as_str() {
        Some(u)
            if u
                .strip_prefix("https://api.github.com")
                .is_some_and(|rest| rest.eq_ignore_ascii_case(&on)) => {}
        _ => bail!("POST {path} -> 201, but for {}, not {at}; {unsure}", v["issue_url"]),
    }
    match v["html_url"].as_str() {
        Some(u) if !u.is_empty() => Ok(u.to_string()),
        _ => bail!("POST {path} -> 201, but the answer named no html_url; {unsure}"),
    }
}

/// One log line: who, what, why and which step (`asking`, `commented`, `closed` or `failed`).
fn entry(a: &Asked, p: &Plan, at: u64, step: &str, more: Value) -> String {
    json!({
        "at": at,
        "verb": "pr close",
        "repo": p.full_name,
        "number": p.number,
        "head": a.head,
        "title": p.title,
        "by": p.by,
        "why": a.why,
        "step": step,
        "more": more,
    })
    .to_string()
}

/// The log without `--log`: `$XDG_STATE_HOME/cake/pr-close.jsonl`, else under the account's own
/// `~/.local/state`.
fn default_log() -> Result<std::path::PathBuf> {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => std::path::PathBuf::from(s),
        None => crate::cli::account_home()?.join(".local/state"),
    };
    Ok(state.join("cake/pr-close.jsonl"))
}

/// The verb. `append` writes one line to the log file (main.rs's redacting writer).
pub(crate) fn run(args: &[String], append: &dyn Fn(&str, &str) -> Result<()>) -> Result<()> {
    let a = parse(args)?;
    let github = cake_gh::client::land_base(a.github.as_deref())?;
    let plan = check(&github, &a)?;
    let what = format!(
        "{}#{} ({}) at {}, as {}: PATCH {} {}",
        plan.full_name,
        plan.number,
        plan.title,
        a.head,
        plan.by,
        plan.path,
        plan.body
    );
    if !a.apply {
        if let Some((path, body)) = &plan.comment {
            cake_core::redacted_println!("would comment first: POST {path} {body}");
        }
        cake_core::redacted_println!("would close {what}");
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
    let mut said = Value::Null;
    if let Some((path, body)) = &plan.comment {
        match comment(&github, &plan, path, body) {
            Ok(page) => {
                said = Value::String(page.clone());
                append(log, &entry(&a, &plan, at, "commented", json!({ "comment_url": page })))
                    .map_err(|e| anyhow::anyhow!("{}#{} has the comment ({page}) and was not closed: the log {log} could not be written: {e:#}", plan.full_name, plan.number))?;
                cake_core::redacted_println!("commented on {}#{}: {page}", plan.full_name, plan.number);
            }
            Err(e) => {
                let _ = append(log, &entry(&a, &plan, at, "failed", json!({ "error": format!("{e:#}") })));
                return Err(e);
            }
        }
    }
    match close(&github, &plan) {
        Ok(page) => {
            append(log, &entry(&a, &plan, at, "closed", json!({ "html_url": page, "comment_url": said })))
                .map_err(|e| anyhow::anyhow!("{}#{} was closed ({page}), but the log {log} could not be written: {e:#}", plan.full_name, plan.number))?;
            cake_core::redacted_println!("closed {}#{}, not merged: {page}", plan.full_name, plan.number);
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
    use super::{number, parse};

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_number_is_digits_alone() {
        assert_eq!(number("451"), Some(451));
        for bad in ["", "0", "007", "+3", "-3", "3x", "3/4", "3?x", " 3"] {
            assert_eq!(number(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_head_is_a_full_commit_and_apply_is_only_a_word_of_its_own() {
        let a = parse(&words(&format!("pr close o/n#7 --head {HEAD} --why superseded"))).unwrap();
        assert!(!a.apply && a.number == 7 && a.owner == "o" && a.name == "n");
        let a = parse(&words(&format!("pr close o/n#7 --head {HEAD} --why superseded --apply"))).unwrap();
        assert!(a.apply && a.comment.is_none());
        let a = parse(&words(&format!("pr close o/n#7 --head {HEAD} --why superseded --comment bye"))).unwrap();
        assert!(!a.apply && a.comment.as_deref() == Some("bye"));
        for bad in [
            format!("pr close o/n#7 --head 0123456 --why x"),
            format!("pr close o/n#7 --head {} --why x", HEAD.to_uppercase()),
            "pr close o/n#7 --why x".to_string(),
            format!("pr close o/n#7 --head {HEAD}"),
            format!("pr close o/n#7 --head {HEAD} --why --apply"),
            format!("pr close o/n#7 --head --apply --why x"),
            format!("pr close o/n#7 --head {HEAD} --why x --apply --apply"),
            format!("pr close o/n#7 --head {HEAD} --why x --comment"),
            format!("pr close o/n#7 --head {HEAD} --why x --comment --apply"),
            format!("pr close o/n#7 --head {HEAD} --why x --delete-branch"),
            format!("pr close o/n --head {HEAD} --why x"),
            format!("pr close n#7 --head {HEAD} --why x"),
            format!("pr close o/n#0 --head {HEAD} --why x"),
            format!("pr close o/n#7/x --head {HEAD} --why x"),
            format!("pr close --head {HEAD} --why x"),
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad}");
        }
    }
}
