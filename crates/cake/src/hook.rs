//! `cake hook pre-tool-use`: a log of the git, gh and jj WRITE verbs an agent runs by hand, so the places
//! where cake is not yet the interface can be counted. It warns nobody and refuses nothing: it reads
//! one Claude Code `PreToolUse` event (JSON on stdin), and for a `Bash` tool call appends one line per
//! write verb found in the command to a log. It prints nothing and always exits 0, whatever it is fed:
//! a hook that fails would stand between an agent and its shell.
//!
//! The log line names the tool and the verb words only (`git push`, `gh pr create`, `gh api POST`,
//! `jj git push`), never the arguments: a command line can carry a token.
//!
//! Reads are not in that log: `git status`, `git log`, `git fetch`, `gh pr view`, `gh api` with no method and
//! no field, `jj log`. The `gh` calls that read GitHub go to a second log, `gh-reads.jsonl` beside the first,
//! in the same shape (`gh pr view`, `gh pr checks watch`, `gh api GET`): each spends the account's hourly
//! limits, which every session shares, and this is how the raw readers are counted. The command is read as text, not run: a verb reached through a variable, an alias
//! or a script file is not seen. That is the limit of a log; it is not a guard.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

/// One write verb found in a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Write {
    /// `git`, `gh` or `jj`
    pub tool: String,
    /// the verb words, e.g. `push`, `pr create`, `api POST`, `git push`
    pub verb: String,
}

fn w(tool: &str, verb: &str) -> Write {
    Write {
        tool: tool.to_string(),
        verb: verb.to_string(),
    }
}

/// The simple commands of a shell line, each as its words: split at `;`, `&`, `|`, newlines,
/// parentheses, braces and backticks outside quotes; quotes group and are removed; a backslash keeps the
/// next character. Enough to find a program and its first words; it is not a shell.
pub fn simple_commands(line: &str) -> Vec<Vec<String>> {
    let mut all = vec![];
    let mut words: Vec<String> = vec![];
    let mut word = String::new();
    let mut has_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    word.push(c);
                }
            }
            Some(_) => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        word.push(n);
                    }
                } else {
                    word.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_word = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        if n != '\n' {
                            word.push(n);
                            has_word = true;
                        }
                    }
                }
                ' ' | '\t' => {
                    if has_word || !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                        has_word = false;
                    }
                }
                ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}' | '`' => {
                    if has_word || !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                        has_word = false;
                    }
                    if !words.is_empty() {
                        all.push(std::mem::take(&mut words));
                    }
                }
                _ => word.push(c),
            },
        }
    }
    if has_word || !word.is_empty() {
        words.push(word);
    }
    if !words.is_empty() {
        all.push(words);
    }
    all
}

fn is_assignment(t: &str) -> bool {
    match t.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// The words after the program and its global options: options are skipped, with the value of each one
/// in `valued` (given as its own word).
fn after_globals<'a>(words: &'a [String], valued: &[&str]) -> &'a [String] {
    let mut i = 0;
    while i < words.len() && words[i].starts_with('-') {
        i += if valued.contains(&words[i].as_str()) { 2 } else { 1 };
    }
    words.get(i..).unwrap_or(&[])
}

/// The first word that is not an option.
fn positional(words: &[String]) -> Option<&str> {
    words
        .iter()
        .map(String::as_str)
        .find(|t| !t.starts_with('-'))
}

fn git_write(rest: &[String]) -> Option<Write> {
    let rest = after_globals(
        rest,
        &[
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--config-env",
        ],
    );
    let sub = rest.first()?.as_str();
    let args = &rest[1..];
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(&a.as_str()));
    let writes = match sub {
        "add" | "am" | "apply" | "checkout" | "cherry-pick" | "clean" | "commit" | "merge"
        | "mv" | "pull" | "push" | "rebase" | "reset" | "restore" | "revert" | "rm" | "switch"
        | "update-ref" => true,
        // listing forms are reads; naming a branch or tag, or a delete/move/copy/force flag, is a write
        "branch" | "tag" => {
            !has(&[
                "-l",
                "--list",
                "--show-current",
                "--contains",
                "--no-contains",
                "--merged",
                "--no-merged",
                "--points-at",
            ]) && (positional(args).is_some()
                || has(&[
                    "-d", "-D", "-m", "-M", "-c", "-C", "-f", "--delete", "--move", "--copy",
                    "--force",
                ]))
        }
        "stash" => !matches!(positional(args), Some("list" | "show")),
        "worktree" => !matches!(positional(args), None | Some("list")),
        "remote" => matches!(
            positional(args),
            Some(
                "add"
                    | "remove"
                    | "rm"
                    | "rename"
                    | "set-url"
                    | "set-head"
                    | "set-branches"
                    | "prune"
            )
        ),
        _ => false,
    };
    writes.then(|| w("git", sub))
}

fn gh_write(rest: &[String]) -> Option<Write> {
    let rest = after_globals(rest, &["-R", "--repo"]);
    let group = rest.first()?.as_str();
    let args = &rest[1..];
    if group == "api" {
        // a method other than GET, or any field or body (gh then sends POST), is a write
        let mut method: Option<String> = None;
        let mut body = false;
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            match a {
                "-X" | "--method" => {
                    method = args.get(i + 1).map(|m| m.to_ascii_uppercase());
                    i += 1;
                }
                "-f" | "-F" | "--field" | "--raw-field" | "--input" => body = true,
                // a field joined to its value: `-ftitle=x`, `-Fbody=@f`
                _ if (a.starts_with("-f") || a.starts_with("-F")) && a.len() > 2 => body = true,
                _ => {
                    if let Some(m) = a.strip_prefix("--method=") {
                        method = Some(m.to_ascii_uppercase());
                    } else if let Some(m) = a.strip_prefix("-X").filter(|m| !m.is_empty()) {
                        method = Some(m.to_ascii_uppercase());
                    } else if a.starts_with("--field=")
                        || a.starts_with("--raw-field=")
                        || a.starts_with("--input=")
                    {
                        body = true;
                    }
                }
            }
            i += 1;
        }
        return match method.as_deref() {
            Some("GET" | "HEAD") => None,
            Some(m @ ("POST" | "PUT" | "PATCH" | "DELETE")) => Some(w("gh", &format!("api {m}"))),
            // not an HTTP method cake knows: the word itself stays out of the log
            Some(_) => Some(w("gh", "api other")),
            None if body => Some(w("gh", "api POST")),
            None => None,
        };
    }
    let verb = positional(args)?;
    let writes = matches!(
        verb,
        "add"
            | "archive"
            | "cancel"
            | "close"
            | "comment"
            | "create"
            | "delete"
            | "disable"
            | "edit"
            | "enable"
            | "fork"
            | "lock"
            | "merge"
            | "pin"
            | "ready"
            | "remove"
            | "rename"
            | "reopen"
            | "rerun"
            | "revert"
            | "review"
            | "run"
            | "set"
            | "sync"
            | "transfer"
            | "unarchive"
            | "unlock"
            | "unpin"
            | "update-branch"
            | "upload"
    );
    writes.then(|| w("gh", &format!("{group} {verb}")))
}

fn jj_write(rest: &[String]) -> Option<Write> {
    let rest = after_globals(
        rest,
        &[
            "-R",
            "--repository",
            "--at-op",
            "--at-operation",
            "--color",
            "--config",
            "--config-file",
        ],
    );
    let sub = rest.first()?.as_str();
    let args = &rest[1..];
    let next = positional(args);
    match sub {
        // reads
        "log" | "show" | "diff" | "status" | "st" | "evolog" | "interdiff" | "root" | "help"
        | "version" | "util" | "config" => None,
        // groups: the listing and showing forms are reads
        // only a known verb word is logged; any other word (it may be an argument) is `other`
        "bookmark" | "branch" | "tag" | "op" | "operation" | "workspace" | "file" => match next {
            None | Some("list" | "log" | "show" | "root" | "diff" | "annotate" | "search") => None,
            Some(
                n @ ("abandon" | "add" | "chmod" | "create" | "delete" | "forget" | "move"
                | "rename" | "restore" | "revert" | "set" | "track" | "undo" | "untrack"
                | "update-stale"),
            ) => Some(w("jj", &format!("{sub} {n}"))),
            Some(_) => Some(w("jj", &format!("{sub} other"))),
        },
        "git" => match next {
            Some(n @ ("push" | "clone" | "init" | "import" | "export" | "colocation")) => {
                Some(w("jj", &format!("git {n}")))
            }
            Some("remote") => {
                let after: Vec<&str> = args
                    .iter()
                    .map(String::as_str)
                    .filter(|t| !t.starts_with('-'))
                    .collect();
                match after.get(1) {
                    None | Some(&"list") => None,
                    Some(&(n @ ("add" | "remove" | "rename" | "set-url"))) => {
                        Some(w("jj", &format!("git remote {n}")))
                    }
                    Some(_) => Some(w("jj", "git remote other")),
                }
            }
            _ => None,
        },
        // the verbs that change the repository, by name
        "abandon" | "absorb" | "backout" | "bisect" | "commit" | "describe" | "desc"
        | "duplicate" | "edit" | "fix" | "init" | "new" | "next" | "parallelize" | "prev"
        | "rebase" | "resolve" | "restore" | "revert" | "sign" | "simplify-parents" | "split"
        | "squash" | "undo" | "redo" | "unsign" | "unsquash" => Some(w("jj", sub)),
        // anything else is taken for a write, but the word itself (it may be the value of an option
        // this does not know) stays out of the log
        _ => Some(w("jj", "other")),
    }
}

/// A `gh` call that reads GitHub: any call [`gh_write`] does not take for a write, in a group
/// that asks GitHub something, with a verb from a fixed list of read verbs (`pr view`,
/// `pr checks`, `run list`, `api GET`). A verb not on the list is not logged here at all: it may
/// be a write the write list does not know, and a read that is missed only makes the count a
/// lower bound. `--watch` is named, because a watch is a poll: `pr checks watch`.
///
/// `gh api graphql` with a query is not here: gh sends it as a POST, so it is already in the
/// write log as `api POST`, and this cannot tell a query from a mutation.
fn gh_read(rest: &[String]) -> Option<Write> {
    if gh_write(rest).is_some() {
        return None;
    }
    let rest = after_globals(rest, &["-R", "--repo"]);
    let group = rest.first()?.as_str();
    let args = &rest[1..];
    match group {
        "api" => Some(w("gh", "api GET")),
        "status" => Some(w("gh", "status")),
        "pr" | "issue" | "run" | "repo" | "release" | "workflow" | "search" | "cache" | "label"
        | "ruleset" | "gist" | "project" => {
            let verb = match positional(args) {
                Some(
                    v @ ("view" | "list" | "checks" | "status" | "diff" | "watch" | "download"
                    | "checkout" | "code" | "commits" | "issues" | "prs" | "repos"),
                ) => v,
                // `gh label clone` copies labels into a repository: a write
                Some("clone") if matches!(group, "repo" | "gist") => "clone",
                _ => return None,
            };
            let watch = if verb != "watch" && args.iter().any(|a| a == "--watch") {
                " watch"
            } else {
                ""
            };
            Some(w("gh", &format!("{group} {verb}{watch}")))
        }
        _ => None,
    }
}

/// The git, gh and jj write verbs in a shell command line, in order.
pub fn writes(command: &str) -> Vec<Write> {
    let mut found = vec![];
    collect(command, 0, false, &mut found);
    found
}

/// The `gh` calls in a shell command line that read GitHub ([`gh_read`]), in order. Each is at
/// least one request against the account's hourly limits, which every session shares.
pub fn gh_reads(command: &str) -> Vec<Write> {
    let mut found = vec![];
    collect(command, 0, true, &mut found);
    found
}

/// `reads`: collect the gh reads; else the git, gh and jj writes.
fn collect(command: &str, depth: usize, reads: bool, found: &mut Vec<Write>) {
    for words in simple_commands(command) {
        // past the assignments and the wrappers in front of the program
        let mut i = 0;
        loop {
            let Some(t) = words.get(i) else { break };
            let name = t.rsplit('/').next().unwrap_or(t);
            // shell keywords in front of a command (`while gh pr checks ...; do`, `if ! gh ...`)
            // and the programs that run the rest of the line as a command
            let wrapper = matches!(
                name,
                "sudo" | "env" | "command" | "exec" | "time" | "nohup" | "nice" | "timeout"
                    | "watch" | "xargs" | "while" | "until" | "if" | "elif" | "then" | "else"
                    | "do" | "!"
            );
            if is_assignment(t) {
                i += 1;
            } else if wrapper {
                i += 1;
                // the wrapper's own options and their numbers (`nice -n 10`)
                while words.get(i).is_some_and(|t| {
                    t.starts_with('-') || t.chars().all(|c| c.is_ascii_digit()) || is_assignment(t)
                }) {
                    i += 1;
                }
                // `timeout 30s gh ...`: its duration
                if name == "timeout"
                    && words.get(i).is_some_and(|t| {
                        t.starts_with(|c: char| c.is_ascii_digit())
                            && t.trim_end_matches(['s', 'm', 'h', 'd']).parse::<f64>().is_ok()
                    })
                {
                    i += 1;
                }
            } else {
                break;
            }
        }
        let Some(prog) = words.get(i) else { continue };
        let rest = &words[i + 1..];
        match prog.rsplit('/').next().unwrap_or(prog) {
            "git" if !reads => found.extend(git_write(rest)),
            "gh" if reads => found.extend(gh_read(rest)),
            "gh" => found.extend(gh_write(rest)),
            "jj" if !reads => found.extend(jj_write(rest)),
            // `sh -c '<line>'`: the line is read the same way
            "sh" | "bash" | "zsh" | "dash" if depth < 3 => {
                if let Some(p) = rest.iter().position(|t| t == "-c") {
                    if let Some(inner) = rest.get(p + 1) {
                        collect(inner, depth + 1, reads, found);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Where the log goes without `--log`: `$XDG_STATE_HOME/cake/vcs-writes.jsonl` (`~/.local/state`
/// without the variable).
pub fn default_log() -> Option<PathBuf> {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local/state"),
    };
    Some(state.join("cake/vcs-writes.jsonl"))
}

/// Where the gh reads go without `--reads-log`: `gh-reads.jsonl` beside the write log, wherever
/// that is (the default, or `--log`'s file).
pub fn reads_log_beside(log: &std::path::Path) -> PathBuf {
    log.with_file_name("gh-reads.jsonl")
}

/// The log lines for one `PreToolUse` event: one JSON object per write verb of a `Bash` call, none
/// for anything else (another tool, no command, JSON that does not parse).
pub fn lines(event: &str, ts: u64) -> Vec<String> {
    lines_of(event, ts, writes)
}

/// The same for the gh reads of a `Bash` call ([`gh_reads`]).
pub fn read_lines(event: &str, ts: u64) -> Vec<String> {
    lines_of(event, ts, gh_reads)
}

fn lines_of(event: &str, ts: u64, verbs: fn(&str) -> Vec<Write>) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(event) else {
        return vec![];
    };
    if v["tool_name"].as_str() != Some("Bash") {
        return vec![];
    }
    let Some(command) = v["tool_input"]["command"].as_str() else {
        return vec![];
    };
    verbs(command)
        .into_iter()
        .map(|x| {
            serde_json::json!({
                "ts": ts,
                "tool": x.tool,
                "verb": x.verb,
                "cwd": v["cwd"].as_str(),
                "session": v["session_id"].as_str(),
            })
            .to_string()
        })
        .collect()
}

/// Append `lines` to `log` (its directory is made). Errors are the caller's to drop.
pub fn append(log: &Path, lines: &[String]) -> std::io::Result<()> {
    use std::io::Write as _;
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)?;
    // one write per event, so two hooks appending at once do not interleave within a line
    f.write_all((lines.join("\n") + "\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{gh_reads, lines, read_lines, simple_commands, writes};

    fn verbs(c: &str) -> Vec<String> {
        writes(c)
            .into_iter()
            .map(|x| format!("{} {}", x.tool, x.verb))
            .collect()
    }

    #[test]
    fn a_line_splits_into_simple_commands() {
        assert_eq!(
            simple_commands("cd x && git  push -q; echo 'a; b' | cat"),
            vec![
                vec!["cd", "x"],
                vec!["git", "push", "-q"],
                vec!["echo", "a; b"],
                vec!["cat"],
            ]
        );
        assert_eq!(
            simple_commands("a \"b c\"\\ d ''"),
            vec![vec!["a", "b c d", ""]]
        );
        assert_eq!(simple_commands("x=$(git rev-parse HEAD)"), vec![
            vec!["x=$"],
            vec!["git", "rev-parse", "HEAD"],
        ]);
    }

    #[test]
    fn git_writes_are_found_and_reads_are_not() {
        assert_eq!(verbs("git push origin main"), ["git push"]);
        assert_eq!(verbs("git -C /x -c a=b commit -m 'm; git push'"), ["git commit"]);
        assert_eq!(
            verbs("git add -A && git commit -qm x && git push"),
            ["git add", "git commit", "git push"]
        );
        assert_eq!(verbs("FOO=1 nice -n 10 /usr/bin/git rebase main"), ["git rebase"]);
        assert_eq!(verbs("git branch -D old"), ["git branch"]);
        assert_eq!(verbs("git branch new"), ["git branch"]);
        assert_eq!(verbs("git tag v1"), ["git tag"]);
        assert_eq!(verbs("git stash"), ["git stash"]);
        assert_eq!(verbs("git stash pop"), ["git stash"]);
        assert_eq!(verbs("git worktree add ../x"), ["git worktree"]);
        assert_eq!(verbs("git remote set-url origin u"), ["git remote"]);
        for read in [
            "git status",
            "git log --oneline -3",
            "git diff HEAD~1",
            "git fetch origin",
            "git branch",
            "git branch -a",
            "git branch --list 'wip/*'",
            "git branch --show-current",
            "git tag -l",
            "git stash list",
            "git worktree list",
            "git remote -v",
            "git remote get-url origin",
            "git rev-parse HEAD",
            "git",
            "echo git push",
            "gitk push",
        ] {
            assert!(verbs(read).is_empty(), "{read}: {:?}", verbs(read));
        }
    }

    #[test]
    fn gh_writes_are_found_and_reads_are_not() {
        assert_eq!(verbs("gh pr create --draft --title t"), ["gh pr create"]);
        assert_eq!(verbs("gh pr merge 12 --squash"), ["gh pr merge"]);
        assert_eq!(verbs("gh -R o/r issue comment 3 -b hi"), ["gh issue comment"]);
        assert_eq!(verbs("gh workflow run closure --ref main"), ["gh workflow run"]);
        assert_eq!(verbs("gh api -X DELETE repos/o/r/git/refs/heads/x"), ["gh api DELETE"]);
        assert_eq!(verbs("gh api --method=patch repos/o/r/pulls/1"), ["gh api PATCH"]);
        assert_eq!(verbs("gh api repos/o/r/labels -f name=x"), ["gh api POST"]);
        for read in [
            "gh pr view 12",
            "gh pr list --state open",
            "gh pr checks 12",
            "gh pr diff 12",
            "gh run list --limit 3",
            "gh run view 5 --log-failed",
            "gh api repos/o/r/pulls",
            "gh api -X GET repos/o/r/pulls -f state=open",
            "gh repo view o/r",
            "gh auth status",
        ] {
            assert!(verbs(read).is_empty(), "{read}: {:?}", verbs(read));
        }
    }

    #[test]
    fn jj_writes_are_found_and_reads_are_not() {
        assert_eq!(verbs("jj new main"), ["jj new"]);
        assert_eq!(verbs("jj describe -m x"), ["jj describe"]);
        assert_eq!(verbs("jj -R /x git push --bookmark b"), ["jj git push"]);
        assert_eq!(verbs("jj bookmark set b -r @"), ["jj bookmark set"]);
        assert_eq!(verbs("jj op restore abc"), ["jj op restore"]);
        assert_eq!(verbs("jj git remote add o u"), ["jj git remote add"]);
        // a word this does not know is never copied into the log
        assert_eq!(verbs("jj --config-toml k=SECRET log"), ["jj other"]);
        assert_eq!(verbs("jj file -r SECRET show x"), ["jj file other"]);
        assert_eq!(verbs("gh api -X SECRET repos/o/r"), ["gh api other"]);
        for read in [
            "jj log -r @",
            "jj st",
            "jj diff",
            "jj show @-",
            "jj bookmark list",
            "jj op log",
            "jj git fetch",
            "jj git remote list",
            "jj file show x",
        ] {
            assert!(verbs(read).is_empty(), "{read}: {:?}", verbs(read));
        }
    }

    #[test]
    fn a_shell_dash_c_line_is_read_too() {
        assert_eq!(verbs("bash -c 'cd x && git push'"), ["git push"]);
        assert_eq!(verbs("sh -c \"gh pr merge 3\""), ["gh pr merge"]);
        assert_eq!(verbs("echo $(git commit -m x)"), ["git commit"]);
    }

    #[test]
    fn only_a_bash_event_gives_lines_and_arguments_stay_out() {
        let e = r#"{"session_id":"s1","cwd":"/w","tool_name":"Bash","tool_input":{"command":"git push https://user:SECRET@host/x main && gh pr create -t T"}}"#;
        let got = lines(e, 7);
        assert_eq!(
            got,
            [
                r#"{"cwd":"/w","session":"s1","tool":"git","ts":7,"verb":"push"}"#,
                r#"{"cwd":"/w","session":"s1","tool":"gh","ts":7,"verb":"pr create"}"#,
            ]
        );
        assert!(!got.join("").contains("SECRET"));
        assert!(lines(r#"{"tool_name":"Read","tool_input":{"file_path":"git push"}}"#, 7).is_empty());
        assert!(lines(r#"{"tool_name":"Bash","tool_input":{"command":"git status"}}"#, 7).is_empty());
        assert!(lines(r#"{"tool_name":"Bash"}"#, 7).is_empty());
        assert!(lines("not json", 7).is_empty());
        assert!(lines("", 7).is_empty());
    }

    fn reads(c: &str) -> Vec<String> {
        gh_reads(c).into_iter().map(|x| format!("{} {}", x.tool, x.verb)).collect()
    }

    /// A gh call that asks GitHub something is a read, named by words from fixed lists only.
    #[test]
    fn gh_reads_are_named_by_group_and_verb_and_a_watch_is_said() {
        assert_eq!(reads("gh pr view 3 --json state"), ["gh pr view"]);
        assert_eq!(reads("gh pr checks 3 --watch --interval 30"), ["gh pr checks watch"]);
        assert_eq!(reads("gh run watch 9 && gh run list"), ["gh run watch", "gh run list"]);
        assert_eq!(reads("gh api repos/o/r/pulls/3"), ["gh api GET"]);
        assert_eq!(reads("gh -R o/r pr list; gh search code x"), ["gh pr list", "gh search code"]);
        assert_eq!(reads("sh -c 'gh pr view 3'"), ["gh pr view"]);
        // a poll behind a shell keyword or a program that runs the rest of the line
        assert_eq!(
            reads("while ! gh pr checks 3; do sleep 30; done"),
            ["gh pr checks"]
        );
        assert_eq!(reads("until gh run view 9; do :; done"), ["gh run view"]);
        assert_eq!(reads("if gh pr view 3; then echo y; fi"), ["gh pr view"]);
        assert_eq!(reads("timeout 30s gh pr checks 3 --watch"), ["gh pr checks watch"]);
        assert_eq!(reads("watch -n 30 gh pr view 3"), ["gh pr view"]);
        assert_eq!(reads("echo 3 | xargs -n1 gh pr view"), ["gh pr view"]);
        assert_eq!(reads("gh repo clone o/r"), ["gh repo clone"]);
    }

    /// Writes, other tools and gh groups that ask GitHub nothing are not reads.
    #[test]
    fn a_gh_write_or_a_local_gh_group_or_another_tool_is_no_read() {
        for c in [
            "gh pr merge 3",
            "gh api -X POST repos/o/r/pulls",
            "gh api graphql -f query=x",
            "gh auth status",
            "gh config get editor",
            // a verb not on the read list may be a write the write list does not know: never a read
            "gh pr secret-word",
            "gh project item-add 1",
            "gh release delete-asset v1 x",
            "gh label clone o/other",
            // a field joined to its value makes gh send POST
            "gh api repos/o/r/issues -ftitle=x",
            "git fetch && jj log",
            "echo gh pr view",
        ] {
            assert!(reads(c).is_empty(), "{c}: {:?}", reads(c));
        }
        // and a read is no write
        assert!(writes("gh pr view 3 && gh api repos/o/r").is_empty());
    }

    #[test]
    fn a_read_line_has_the_shape_of_a_write_line() {
        let e = serde_json::json!({
            "session_id": "s1", "cwd": "/w", "tool_name": "Bash",
            "tool_input": {"command": "gh pr checks 3 --watch"},
        })
        .to_string();
        assert_eq!(
            read_lines(&e, 7),
            [r#"{"cwd":"/w","session":"s1","tool":"gh","ts":7,"verb":"pr checks watch"}"#]
        );
        assert!(lines(&e, 7).is_empty());
    }
}
