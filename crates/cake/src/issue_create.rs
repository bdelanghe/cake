//! `cake issue create <owner>/<repo> --title TEXT --why TEXT [--body-file FILE] [--label NAME]
//! [--github gh] [--log FILE] [--apply]`: one new issue in a named repository, with a title, at
//! most a body and one label, and nothing else set: no assignee, no milestone, no project. Dry
//! by default; `--apply` opens it.
//!
//! Every read fails closed: an answer that is not exactly the one expected (a status, a field
//! that is missing or of another type) is a refusal, and nothing is sent. A label is never made
//! here: one the repository does not hold is refused, because GitHub would make it on the way.
//! Each issue is logged before it is asked for and again after, in a JSON-lines file; when the
//! first line cannot be written, nothing is sent.
//!
//! The verb does not look for an issue with the same title: asking twice opens two. It checks
//! no signature. Whether the issue may be opened is decided before this verb is run.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::cli::flags;

pub(crate) const USAGE: &str = "usage: cake issue create <owner>/<repo> --title TEXT --why TEXT [--body-file FILE] [--label NAME] [--github gh] [--log FILE] [--apply]";

/// The longest title GitHub keeps.
const TITLE_MAX: usize = 256;
/// The longest body GitHub keeps.
const BODY_MAX: usize = 65536;

/// What the command line asks for.
pub(crate) struct Asked {
    pub owner: String,
    pub name: String,
    pub title: String,
    pub body: Option<String>,
    pub label: Option<String>,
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

/// A repository name: letters, digits, `.`, `_` and `-`, 1 to 100 long, no leading `.` or `-`.
fn is_name(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !s.starts_with('.')
        && !s.starts_with('-')
}

/// A label this verb will name in a request path as written: letters, digits, `.`, `_`, `-`
/// 1 to 50 long. A label with any other character is not for this verb. No `:`: gh's api
/// command reads `:name` in a path as a placeholder to fill from the git folder it runs in.
fn is_label(s: &str) -> bool {
    (1..=50).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && s.chars().any(|c| c != '.')
}

/// Text that may be sent: nothing in it that cake's redaction would take out (a URL's
/// userinfo).
fn sendable(text: &str, what: &str) -> Result<()> {
    if cake_core::seal::redact(text) != text {
        bail!("{what} holds a URL with a credential in it; nothing was sent");
    }
    Ok(())
}

/// `args` is the whole command line after `cake`: `issue create <owner>/<repo> <flags>`.
pub(crate) fn parse(args: &[String]) -> Result<Asked> {
    let Some(full) = args.get(2).filter(|a| !a.starts_with('-')) else {
        bail!("the repository is not named; nothing was done. {USAGE}");
    };
    let f = flags(
        args,
        3,
        &["--title", "--why", "--body-file", "--label", "--github", "--log"],
        &["--apply"],
        USAGE,
    )?;
    let Some((owner, name)) = full.split_once('/') else {
        bail!("`{full}` is not <owner>/<repo>; nothing was done. {USAGE}");
    };
    if !is_owner(owner) || !is_name(name) {
        bail!("`{full}` is not an <owner>/<repo> GitHub would hold; nothing was done. {USAGE}");
    }
    let Some(title) = f.get("--title").map(str::trim).filter(|t| !t.is_empty()) else {
        bail!("--title is needed; nothing was done. {USAGE}");
    };
    if title.chars().count() > TITLE_MAX || title.chars().any(char::is_control) {
        bail!("--title is one line of at most {TITLE_MAX} characters; nothing was done. {USAGE}");
    }
    let Some(why) = f.get("--why").map(str::trim).filter(|w| !w.is_empty()) else {
        bail!("--why is needed: the log says why each issue was opened; nothing was done. {USAGE}");
    };
    let label = match f.get("--label") {
        Some(l) if is_label(l) => Some(l.to_string()),
        Some(l) => bail!(
            "`{l}` is not a label this verb names: letters, digits, `.`, `_`, and `-` only; nothing was done. {USAGE}"
        ),
        None => None,
    };
    let body = match f.get("--body-file") {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("--body-file {path} could not be read ({e}); nothing was done"))?;
            if text.trim().is_empty() {
                bail!("--body-file {path} is empty; nothing was done");
            }
            if text.chars().count() > BODY_MAX {
                bail!("--body-file {path} is longer than {BODY_MAX} characters; nothing was done");
            }
            Some(text)
        }
        None => None,
    };
    Ok(Asked {
        owner: owner.to_string(),
        name: name.to_string(),
        title: title.to_string(),
        body,
        label,
        why: why.to_string(),
        github: f.get("--github").map(String::from),
        log: f.get("--log").map(String::from),
        apply: f.has("--apply"),
    })
}

/// The one request that opens the issue, and who asks.
pub(crate) struct Plan {
    /// the login gh is signed in as
    pub by: String,
    /// `<owner>/<repo>` as GitHub writes it
    pub full_name: String,
    pub path: String,
    pub body: Value,
    /// the label as the repository writes it
    pub label: Option<String>,
}

/// One request, answered now: a hub's stale answer is refused, never read as GitHub's.
fn ask(github: &str, method: &str, path: &str, body: Value) -> Result<(u16, Value)> {
    cake_gh::client::Client::ambient(github)
        .require_fresh()
        .send(&cake_gh::Request {
            method: method.into(),
            path: path.to_string(),
            body,
            slice: None,
        })
}

fn get(github: &str, path: &str) -> Result<(u16, Value)> {
    ask(github, "GET", path, Value::Null)
}

/// A string field that must be there and not empty.
fn text<'a>(v: &'a Value, key: &str, of: &str) -> Result<&'a str> {
    match v[key].as_str() {
        Some(s) if !s.is_empty() => Ok(s),
        _ => bail!("{of} named no {key}; nothing was sent"),
    }
}

/// A true-or-false field that must be there.
fn flag(v: &Value, key: &str, of: &str) -> Result<bool> {
    match v[key].as_bool() {
        Some(b) => Ok(b),
        None => bail!("{of} did not say `{key}`; nothing was sent"),
    }
}

/// Read who asks, that the repository takes issues, and that the label is there. Sends nothing
/// that writes.
pub(crate) fn check(github: &str, a: &Asked) -> Result<Plan> {
    sendable(&a.title, "--title")?;
    if let Some(b) = &a.body {
        sendable(b, "--body-file")?;
    }
    let (status, me) = get(github, "/user")?;
    if status != 200 {
        bail!("GET /user -> {status}: who is asking could not be read; nothing was sent");
    }
    let by = text(&me, "login", "GET /user")?.to_string();

    let asked = format!("{}/{}", a.owner, a.name);
    let repo_path = format!("/repos/{asked}");
    let (status, repo) = get(github, &repo_path)?;
    if status != 200 {
        bail!("GET {repo_path} -> {status}: the repository could not be read; nothing was sent");
    }
    let full_name = text(&repo, "full_name", &format!("GET {repo_path}"))?.to_string();
    if !full_name.eq_ignore_ascii_case(&asked) {
        bail!("GET {repo_path} answered for {full_name}, not {asked}: it was renamed or moved; nothing was sent");
    }
    if flag(&repo, "archived", &format!("GET {repo_path}"))? {
        bail!("{full_name} is archived; nothing was sent");
    }
    if !flag(&repo, "has_issues", &format!("GET {repo_path}"))? {
        bail!("{full_name} has its issues turned off; nothing was sent");
    }

    let label = match &a.label {
        Some(l) => {
            let label_path = format!("/repos/{full_name}/labels/{l}");
            let (status, held) = get(github, &label_path)?;
            match status {
                200 => {}
                404 => bail!(
                    "{full_name} has no label `{l}`, and this verb makes none; nothing was sent"
                ),
                s => bail!("GET {label_path} -> {s}: the label could not be read; nothing was sent"),
            }
            let name = text(&held, "name", &format!("GET {label_path}"))?;
            if !name.eq_ignore_ascii_case(l) {
                bail!("GET {label_path} answered for the label `{name}`, not `{l}`; nothing was sent");
            }
            Some(name.to_string())
        }
        None => None,
    };

    // the title, and the body and the label when given, and nothing else
    let mut body = json!({ "title": a.title });
    if let Some(b) = &a.body {
        body["body"] = json!(b);
    }
    if let Some(l) = &label {
        body["labels"] = json!([l]);
    }
    Ok(Plan {
        by,
        path: format!("/repos/{full_name}/issues"),
        full_name,
        body,
        label,
    })
}

/// Send the one request and hold GitHub's answer to what was asked. Returns the issue's number
/// and page. An answer that is not a 201 for an open issue with this title and label is an
/// error that says an issue may be open all the same.
pub(crate) fn create(github: &str, p: &Plan) -> Result<(u64, String)> {
    let unsure = format!(
        "an issue may or may not be open in {} now: read its issues before asking again",
        p.full_name
    );
    let (status, v) = ask(github, "POST", &p.path, p.body.clone())
        .map_err(|e| anyhow::anyhow!("POST {} did not answer ({e:#}); {unsure}", p.path))?;
    if status != 201 {
        let said = v["message"].as_str().unwrap_or("no message");
        bail!("POST {} -> {status} ({said}); {unsure}", p.path);
    }
    let Some(number) = v["number"].as_u64().filter(|n| *n > 0) else {
        bail!("POST {} -> 201, but the answer named no number; {unsure}", p.path);
    };
    let at = format!("{}#{number}", p.full_name);
    let Some(page) = v["html_url"].as_str().filter(|u| !u.is_empty()) else {
        bail!(
            "POST {} -> 201 and {at} may be open, but the answer named no html_url; {unsure}",
            p.path
        );
    };
    let own = format!("https://github.com/{}/issues/{number}", p.full_name);
    if !page.eq_ignore_ascii_case(&own) {
        bail!(
            "POST {} -> 201 and {at} may be open, but the answer's link is not {own}; {unsure}",
            p.path
        );
    }
    if v["title"] != p.body["title"] {
        bail!(
            "POST {} -> 201 and {at} may be open ({page}), but its title is {}, not {}; {unsure}",
            p.path,
            v["title"],
            p.body["title"]
        );
    }
    if v["state"].as_str() != Some("open") {
        bail!(
            "POST {} -> 201 for {at} ({page}), but its state is {}, not open; {unsure}",
            p.path,
            v["state"]
        );
    }
    if let Some(l) = &p.label {
        let held = v["labels"]
            .as_array()
            .is_some_and(|ls| ls.iter().any(|x| x["name"].as_str() == Some(l.as_str())));
        if !held {
            bail!(
                "POST {} -> 201 and {at} may be open ({page}), but it does not carry the label `{l}`; {unsure}",
                p.path
            );
        }
    }
    Ok((number, page.to_string()))
}

/// One log line: who, what, why and which step (`asking`, `created` or `failed`).
fn entry(a: &Asked, p: &Plan, at: u64, step: &str, more: Value) -> String {
    json!({
        "at": at,
        "verb": "issue create",
        "repo": p.full_name,
        "title": a.title,
        "label": p.label,
        "by": p.by,
        "why": a.why,
        "step": step,
        "more": more,
    })
    .to_string()
}

/// The log without `--log`: `$XDG_STATE_HOME/cake/issue-create.jsonl`, else under the account's
/// own `~/.local/state`.
fn default_log() -> Result<std::path::PathBuf> {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => std::path::PathBuf::from(s),
        None => crate::cli::account_home()?.join(".local/state"),
    };
    Ok(state.join("cake/issue-create.jsonl"))
}

/// The verb. `append` writes one line to the log file (main.rs's redacting writer).
pub(crate) fn run(args: &[String], append: &dyn Fn(&str, &str) -> Result<()>) -> Result<()> {
    let a = parse(args)?;
    let github = cake_gh::client::land_base(a.github.as_deref())?;
    let plan = check(&github, &a)?;
    let what = format!(
        "an issue in {}, as {}: POST {} title {}{}{}",
        plan.full_name,
        plan.by,
        plan.path,
        plan.body["title"],
        match &a.body {
            Some(b) => format!(", a body of {} characters", b.chars().count()),
            None => ", no body".to_string(),
        },
        match &plan.label {
            Some(l) => format!(", label `{l}`"),
            None => ", no label".to_string(),
        }
    );
    if !a.apply {
        cake_core::redacted_println!("would open {what}");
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
        Ok((number, page)) => {
            append(log, &entry(&a, &plan, at, "created", json!({ "number": number, "html_url": page })))
                .map_err(|e| anyhow::anyhow!("{}#{number} was opened ({page}), but the log {log} could not be written: {e:#}", plan.full_name))?;
            cake_core::redacted_println!("opened {}#{number}: {page}", plan.full_name);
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
    use super::{is_label, is_name, is_owner, parse};

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn names_that_would_change_a_request_path_are_refused() {
        for ok in ["bdelanghe", "bounded-systems", "A1"] {
            assert!(is_owner(ok), "{ok}");
        }
        for bad in ["", "-a", "a-", "a--b", "a.b", "a/b", "a b"] {
            assert!(!is_owner(bad), "{bad}");
        }
        for ok in ["hanko", "gh-octo", "a.b_c"] {
            assert!(is_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".github", "-x", "a/b", "a b", "a?b", "a#b"] {
            assert!(!is_name(bad), "{bad}");
        }
        for ok in ["claimed", "standing-claim", "v1.2_x"] {
            assert!(is_label(ok), "{ok}");
        }
        for bad in ["", "kind:bug", ":owner", "good first issue", "a/b", "a?b", "a#b", "a%20b", "é"] {
            assert!(!is_label(bad), "{bad}");
        }
    }

    #[test]
    fn apply_is_only_a_word_of_its_own_and_the_title_is_one_line() {
        let a = parse(&words("issue create o/n --title t --why trial")).unwrap();
        assert!(!a.apply && a.label.is_none() && a.body.is_none());
        let a = parse(&words("issue create o/n --title t --why trial --label claimed --apply")).unwrap();
        assert!(a.apply && a.label.as_deref() == Some("claimed"));
        for bad in [
            "issue create o/n --title --apply --why x",
            "issue create o/n --title t --why --apply",
            "issue create o/n --title t --why x --label --apply",
            "issue create o/n --title t --why x --apply --apply",
            "issue create o/n --title t --why x --assignee me",
            "issue create o/n --why x",
            "issue create o/n --title t",
            "issue create o --title t --why x",
            "issue create --title t --why x",
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad}");
        }
        let two_lines = vec!["issue", "create", "o/n", "--title", "a\nb", "--why", "x"];
        let two_lines: Vec<String> = two_lines.into_iter().map(String::from).collect();
        assert!(parse(&two_lines).is_err());
    }
}
