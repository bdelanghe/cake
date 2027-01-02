//! The patch queue: finished heads wait in a bare repository of their own until cake pushes
//! them to GitHub, one at a time.
//!
//! A lane pushes a head to `refs/queue/<lane>/<topic>` of the queue's bare repository. That
//! push needs no GitHub credential: the queue is not GitHub. `<topic>` is the branch the head is
//! for. The rules, held by the repository's own hooks ([`refusal`]):
//! - only `refs/queue/<lane>/<topic>` is taken;
//! - a queued ref is never deleted by a push;
//! - a queued ref moves only as a fast-forward: nothing is forced, here or later;
//! - a topic belongs to the lane that queued it first, until it lands;
//! - a topic is never a trunk and never a wip (`wip/*`, which `cake stand` rewrites).
//!
//! The log is the truth. `queue.jsonl`, beside the refs, gets one line per thing that happened
//! to a queued head ([`Entry`]): queued, held, pushed, refused, landed. The listing ([`rows`]) is
//! derived from the refs and the log, and reads nothing else.
//!
//! This module pushes nothing to GitHub. The drain is a separate verb.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where pending heads live.
pub const QUEUE: &str = "refs/queue/";

/// Whether `verb` names `cake queue`'s push verb. Only the name is read here: the push itself
/// is built by `trunk::queue_push_args`, like every other push cake runs.
pub fn is_push_verb(verb: &str) -> bool {
    verb == crate::trunk::PUSH_VERB
}

/// A queued ref's two names: whose it is and the branch it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub lane: String,
    pub topic: String,
}

/// Reads `refs/queue/<lane>/<topic>`. A lane is lowercase letters, digits and `-`; a topic is
/// whatever follows, slashes included. The error says what was wrong with the name.
pub fn parse(name: &str) -> Result<Queued, String> {
    let Some(rest) = name.strip_prefix(QUEUE) else {
        return Err(format!(
            "only {QUEUE}<lane>/<topic> is taken here, not {name}"
        ));
    };
    let Some((lane, topic)) = rest.split_once('/') else {
        return Err(format!("{name} has a lane and no topic"));
    };
    let lane_ok = !lane.is_empty()
        && lane
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !lane_ok {
        return Err(format!(
            "the lane `{lane}` is not lowercase letters, digits and `-`"
        ));
    }
    if topic.is_empty() || topic.ends_with('/') {
        return Err(format!("{name} has no topic"));
    }
    Ok(Queued {
        lane: lane.to_string(),
        topic: topic.to_string(),
    })
}

/// One ref a push asks to move, as git hands it to a receive hook: `<old> <new> <ref>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub old: String,
    pub new: String,
    pub name: String,
}

/// The updates on a receive hook's standard input.
pub fn updates(stdin: &str) -> Result<Vec<Update>> {
    let mut out = Vec::new();
    for line in stdin.lines().filter(|l| !l.trim().is_empty()) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [old, new, name] = parts.as_slice() else {
            bail!("not a receive line (`<old> <new> <ref>`): {line}");
        };
        out.push(Update {
            old: old.to_string(),
            new: new.to_string(),
            name: name.to_string(),
        });
    }
    Ok(out)
}

/// Git's name for "no commit": all zeros.
pub fn is_zero(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b == b'0')
}

/// Why this update is refused, or `None` when the queue takes it. `queued` is every ref the
/// queue holds now, `trunks` the branch names no topic may take, and `fast_forward(old, new)`
/// says whether `new` contains `old`.
pub fn refusal(
    u: &Update,
    queued: &[String],
    trunks: &[&str],
    fast_forward: impl Fn(&str, &str) -> bool,
) -> Option<String> {
    let q = match parse(&u.name) {
        Ok(q) => q,
        Err(why) => return Some(why),
    };
    if is_zero(&u.new) {
        return Some("a queued ref is never deleted by a push".to_string());
    }
    if trunks.contains(&q.topic.as_str()) {
        return Some(format!(
            "`{}` is a trunk: a trunk moves only by a landing",
            q.topic
        ));
    }
    if q.topic.starts_with("wip/") {
        return Some(format!(
            "`{}` is a wip: `cake stand` rewrites a wip, and the queue never forces",
            q.topic
        ));
    }
    let owner = queued
        .iter()
        .filter_map(|name| parse(name).ok())
        .find(|other| other.topic == q.topic && other.lane != q.lane);
    if let Some(other) = owner {
        return Some(format!(
            "the topic `{}` is queued by the lane `{}` until it lands",
            q.topic, other.lane
        ));
    }
    if !is_zero(&u.old) && !fast_forward(&u.old, &u.new) {
        return Some(format!(
            "{} is not a fast-forward of the queued head {}: nothing is forced",
            u.new, u.old
        ));
    }
    None
}

/// The options a push carried (`git push -o key=value`), as git hands them to a hook: a count
/// in `GIT_PUSH_OPTION_COUNT` and each option in `GIT_PUSH_OPTION_<n>`. `var` reads one variable.
pub fn push_option(var: impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    let count: usize = var("GIT_PUSH_OPTION_COUNT")?.trim().parse().ok()?;
    (0..count)
        .filter_map(|n| var(&format!("GIT_PUSH_OPTION_{n}")))
        .filter_map(|o| {
            let (k, v) = o.split_once('=')?;
            (k == key && !v.is_empty()).then(|| v.to_string())
        })
        .next_back()
}

/// One line of `queue.jsonl`: one thing that happened to one queued head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix seconds.
    pub at: u64,
    /// `queued`, `held`, `pushed`, `refused` or `landed`.
    pub activity: String,
    pub lane: String,
    pub topic: String,
    /// The head this line is about.
    pub head: String,
    /// The head the ref held before, when it held one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// The branch the lane says the head is based on. A claim: nothing checks it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The seat the pusher says it is. A claim: nothing proves it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The log of the queue at `dir`.
pub fn log_file(dir: &Path) -> PathBuf {
    dir.join("queue.jsonl")
}

/// Adds one line to the log. Lines are only ever added.
pub fn append(dir: &Path, e: &Entry) -> Result<()> {
    let file = log_file(dir);
    let mut line = serde_json::to_string(e)?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .with_context(|| format!("append to {}", file.display()))
}

/// Every line of the log, oldest first. No log yet is no lines; a line that does not parse is
/// an error, never skipped.
pub fn entries(dir: &Path) -> Result<Vec<Entry>> {
    let file = log_file(dir);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let e: Entry = serde_json::from_str(line)
            .with_context(|| format!("{} line {}", file.display(), n + 1))?;
        out.push(e);
    }
    Ok(out)
}

/// One pending head, as the listing shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub lane: String,
    pub topic: String,
    pub head: String,
    /// `None` when the log has no line for this head: the base is not known.
    pub base: Option<String>,
    pub queued_at: Option<u64>,
    /// The last thing the log says happened to this head; `queued` when it says nothing.
    pub state: String,
    pub why: Option<String>,
    pub by: Option<String>,
}

/// The listing: one row per queued ref, in ref order. `refs` is `(name, head)`. A ref whose name
/// is not a queue name is left out. Each row's state is the last log line about that very head.
pub fn rows(refs: &[(String, String)], log: &[Entry]) -> Vec<Row> {
    let mut out = Vec::new();
    for (name, head) in refs {
        let Ok(q) = parse(name) else {
            continue;
        };
        let about: Vec<&Entry> = log
            .iter()
            .filter(|e| e.lane == q.lane && e.topic == q.topic && &e.head == head)
            .collect();
        let queued = about.iter().find(|e| e.activity == "queued");
        let last = about.last();
        out.push(Row {
            lane: q.lane,
            topic: q.topic,
            head: head.clone(),
            base: queued.and_then(|e| e.base.clone()),
            queued_at: queued.map(|e| e.at),
            state: last.map_or_else(|| "queued".to_string(), |e| e.activity.clone()),
            why: last.and_then(|e| e.why.clone()),
            by: queued.and_then(|e| e.by.clone()),
        });
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("start git {args:?}"))?;
    if !o.status.success() {
        bail!(
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Every queued ref of the repository at `dir`, as `(name, head)`, in name order.
pub fn refs(dir: &Path) -> Result<Vec<(String, String)>> {
    let text = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/queue",
        ],
    )?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(name, head)| (name.to_string(), head.to_string()))
        .collect())
}

/// Whether `new` contains `old` in the repository at `dir`. Any failure is "no".
pub fn fast_forward(dir: &Path, old: &str, new: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["merge-base", "--is-ancestor", old, new])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Makes the queue's bare repository at `dir`, or sets up one that is there: it refuses
/// deletes and forced updates by its own configuration, takes push options, and runs `cake`
/// (the program at this path) as its receive hooks. Nothing in an existing repository is removed.
pub fn init(dir: &Path, cake: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    git(dir, &["init", "--quiet", "--bare", "."])?;
    for (key, value) in [
        ("receive.denyDeletes", "true"),
        ("receive.denyNonFastForwards", "true"),
        ("receive.advertisePushOptions", "true"),
    ] {
        git(dir, &["config", key, value])?;
    }
    let hooks = dir.join("hooks");
    std::fs::create_dir_all(&hooks).with_context(|| format!("create {}", hooks.display()))?;
    for (hook, step) in [("pre-receive", "check"), ("post-receive", "log")] {
        let file = hooks.join(hook);
        let script = format!(
            "#!/bin/sh\n# written by `cake queue init`\nexec '{}' queue receive {step}\n",
            cake.display().to_string().replace('\'', "'\\''")
        );
        std::fs::write(&file, script).with_context(|| format!("write {}", file.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("make {} runnable", file.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn update(old: &str, new: &str, name: &str) -> Update {
        Update {
            old: old.to_string(),
            new: new.to_string(),
            name: name.to_string(),
        }
    }

    fn entry(activity: &str, lane: &str, topic: &str, head: &str) -> Entry {
        Entry {
            at: 7,
            activity: activity.to_string(),
            lane: lane.to_string(),
            topic: topic.to_string(),
            head: head.to_string(),
            old: None,
            base: Some("main".to_string()),
            by: Some("work-cake".to_string()),
            why: None,
        }
    }

    #[test]
    fn a_queue_name_is_a_lane_and_a_topic_that_may_hold_slashes() {
        let q = parse("refs/queue/cake/fix/one-thing").unwrap();
        assert_eq!((q.lane.as_str(), q.topic.as_str()), ("cake", "fix/one-thing"));
        assert!(parse("refs/heads/main").is_err());
        assert!(parse("refs/queue/cake").is_err());
        assert!(parse("refs/queue/cake/").is_err());
        assert!(parse("refs/queue/Cake/x").is_err());
        assert!(parse("refs/queue//x").is_err());
    }

    #[test]
    fn a_new_head_and_a_fast_forward_are_taken() {
        let never = |_: &str, _: &str| false;
        let always = |_: &str, _: &str| true;
        let new = update(ZERO, A, "refs/queue/cake/x");
        assert_eq!(refusal(&new, &[], &["main"], never), None);
        let own = vec!["refs/queue/cake/x".to_string()];
        let forward = update(A, B, "refs/queue/cake/x");
        assert_eq!(refusal(&forward, &own, &["main"], always), None);
    }

    #[test]
    fn everything_else_is_refused_with_its_reason() {
        let always = |_: &str, _: &str| true;
        let never = |_: &str, _: &str| false;
        let why = |u: &Update, queued: &[String]| refusal(u, queued, &["main"], always).unwrap();
        assert!(why(&update(ZERO, A, "refs/heads/x"), &[]).contains("only refs/queue/"));
        assert!(why(&update(A, ZERO, "refs/queue/cake/x"), &[]).contains("never deleted"));
        assert!(why(&update(ZERO, A, "refs/queue/cake/main"), &[]).contains("trunk"));
        assert!(why(&update(ZERO, A, "refs/queue/cake/wip/x"), &[]).contains("wip"));
        let theirs = vec!["refs/queue/home/x".to_string()];
        assert!(why(&update(ZERO, A, "refs/queue/cake/x"), &theirs).contains("the lane `home`"));
        let rewound = refusal(&update(A, B, "refs/queue/cake/x"), &[], &["main"], never);
        assert!(rewound.unwrap().contains("not a fast-forward"));
    }

    #[test]
    fn receive_lines_and_push_options_are_read_as_git_hands_them() {
        let got = updates(&format!("{ZERO} {A} refs/queue/cake/x\n\n")).unwrap();
        assert_eq!(got, vec![update(ZERO, A, "refs/queue/cake/x")]);
        assert!(updates("one two").is_err());
        let var = |k: &str| match k {
            "GIT_PUSH_OPTION_COUNT" => Some("2".to_string()),
            "GIT_PUSH_OPTION_0" => Some("base=main".to_string()),
            "GIT_PUSH_OPTION_1" => Some("seat=work-cake".to_string()),
            _ => None,
        };
        assert_eq!(push_option(var, "base"), Some("main".to_string()));
        assert_eq!(push_option(var, "seat"), Some("work-cake".to_string()));
        assert_eq!(push_option(var, "other"), None);
        assert_eq!(push_option(|_| None, "base"), None);
    }

    #[test]
    fn the_log_round_trips_and_a_row_shows_the_last_word_on_its_own_head() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(entries(d.path()).unwrap(), vec![]);
        let mut held = entry("held", "cake", "x", A);
        held.why = Some("a sign is pending".to_string());
        let log = vec![entry("queued", "cake", "x", A), held];
        for e in &log {
            append(d.path(), e).unwrap();
        }
        assert_eq!(entries(d.path()).unwrap(), log);
        let refs = vec![
            ("refs/queue/cake/x".to_string(), A.to_string()),
            ("refs/queue/cake/y".to_string(), B.to_string()),
        ];
        let got = rows(&refs, &log);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].state, "held");
        assert_eq!(got[0].why.as_deref(), Some("a sign is pending"));
        assert_eq!(got[0].base.as_deref(), Some("main"));
        assert_eq!(got[0].queued_at, Some(7));
        // a head the log says nothing about: queued, base not known
        assert_eq!(got[1].state, "queued");
        assert_eq!(got[1].base, None);
    }
}
