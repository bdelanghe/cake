//! The patch queue: finished heads wait in a bare repository of their own until cake pushes
//! them to GitHub, one at a time.
//!
//! A lane pushes a head to `refs/queue/<lane>/<topic>` of the queue's bare repository. That
//! push needs no GitHub credential: the queue is not GitHub. `<topic>` is the branch the head is
//! for. The rules, held by the repository's own hooks ([`refusal`]):
//! - only `refs/queue/<lane>/<topic>` is taken;
//! - a queued ref is never deleted by a push;
//! - a queued ref holds a commit, by its whole id: never a tag, a tree or a blob;
//! - a queued ref moves only as a fast-forward: nothing is forced, here or later;
//! - a topic belongs to the lane that queued it first, until it lands: the lane's claim
//!   ([`claim`]) is made before git moves the ref, and only one lane can make it, so two pushes
//!   at once cannot both take a topic;
//! - a topic is never a trunk and never a wip (`wip/*`, which `cake stand` rewrites).
//!
//! The hooks run from the repository's own `hooks` directory: `init` sets `core.hooksPath`
//! there, so a hooks path set for the user or the machine does not replace them, and
//! [`in_force`] says when the rules no longer hold. The repository also holds a mark ([`MARK`]),
//! which a pusher asks for before it sends anything: the place says it is a queue, not its name.
//!
//! The log is the truth. `queue.jsonl`, beside the refs, gets one line per thing that happened
//! to a queued head ([`Entry`]): queued, held, pushed, refused, landed. The listing ([`rows`]) is
//! derived from the refs and the log, and reads nothing else. A queued head the log has no line
//! for (the log step failed after git took the ref) is listed as [`UNLOGGED`], never as queued,
//! and a ref that is not a queue name as [`MISNAMED`]: nothing is left out.
//!
//! This module pushes nothing to GitHub. The drain is a separate verb.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where pending heads live.
pub const QUEUE: &str = "refs/queue/";

/// The ref that says "this repository is a cake queue". `cake queue init` makes it, the receive
/// check lets no push move it, and `cake queue push` sends nothing to a place without it. A
/// name, an alias or a rewritten URL cannot stand in for it: the place itself must hold the ref.
pub const MARK: &str = "refs/cake/queue";

/// The state of a queued head the log has no line for.
pub const UNLOGGED: &str = "unlogged";

/// The state of a ref under `refs/queue` whose name is not a queue name.
pub const MISNAMED: &str = "misnamed";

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
/// says whether `new` contains `old`. `kind(id)` is the type of the object `id` names, `None`
/// when it cannot be told: a queued ref holds a commit, so a tag (which would be peeled for the
/// fast-forward check), a tree and a blob are refused, on creation and on every move.
pub fn refusal(
    u: &Update,
    queued: &[String],
    trunks: &[&str],
    fast_forward: impl Fn(&str, &str) -> bool,
    kind: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let q = match parse(&u.name) {
        Ok(q) => q,
        Err(why) => return Some(why),
    };
    if is_zero(&u.new) {
        return Some("a queued ref is never deleted by a push".to_string());
    }
    if kind(&u.new).as_deref() != Some("commit") {
        return Some(format!(
            "{} is not a commit: a queued ref holds a commit, never a tag or another object",
            u.new
        ));
    }
    if !is_zero(&u.old) && kind(&u.old).as_deref() != Some("commit") {
        return Some(format!(
            "the queued head {} is not a commit: nothing moves from it",
            u.old
        ));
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
    /// The last thing the log says happened to this head; [`UNLOGGED`] when it says nothing.
    pub state: String,
    pub why: Option<String>,
    pub by: Option<String>,
}

/// The listing: one row per ref under `refs/queue`, in ref order. `refs` is `(name, head)`.
/// Nothing is left out. A ref whose name is not a queue name is shown as [`MISNAMED`], under
/// its whole name. Each row's state is the last log line about that very head; a head the log
/// says nothing about is [`UNLOGGED`], never `queued`: git took it and nothing recorded it.
pub fn rows(refs: &[(String, String)], log: &[Entry]) -> Vec<Row> {
    let mut out = Vec::new();
    for (name, head) in refs {
        let q = match parse(name) {
            Ok(q) => q,
            Err(why) => {
                out.push(Row {
                    lane: String::new(),
                    topic: name.clone(),
                    head: head.clone(),
                    base: None,
                    queued_at: None,
                    state: MISNAMED.to_string(),
                    why: Some(format!("{why}: no receive check took this ref")),
                    by: None,
                });
                continue;
            }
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
            state: last.map_or_else(|| UNLOGGED.to_string(), |e| e.activity.clone()),
            why: match last {
                Some(e) => e.why.clone(),
                None => Some(
                    "the log has no line for this head: git took it and nothing recorded it"
                        .to_string(),
                ),
            },
            by: queued.and_then(|e| e.by.clone()),
        });
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = crate::pinned_tools::git_command()?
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
    String::from_utf8(o.stdout).map_err(|_| {
        anyhow::anyhow!("git {args:?} in {}: its output is not UTF-8", dir.display())
    })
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
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((name, head)) = line.split_once(' ') else {
            bail!("not a ref line from git for-each-ref: {line}");
        };
        out.push((name.to_string(), head.to_string()));
    }
    Ok(out)
}

/// Whether `id` is a whole object id as git writes one: 40 or 64 lowercase hex digits. Nothing
/// else is handed to git as an object here, so a name such as `v1^{commit}` is never peeled.
pub fn is_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The type of the object `id` in the repository at `dir`: `commit`, `tag`, `tree` or `blob`.
/// `None` when `id` is not a whole object id, or git cannot tell.
pub fn object_type(dir: &Path, id: &str) -> Option<String> {
    if !is_id(id) {
        return None;
    }
    let o = crate::pinned_tools::git_command()
        .ok()?
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "-t", id])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    Some(String::from_utf8(o.stdout).ok()?.trim().to_string())
}

/// Whether the commit `new` contains the commit `old` in the repository at `dir`. Both are
/// whole object ids. Any failure is "no".
pub fn fast_forward(dir: &Path, old: &str, new: &str) -> bool {
    is_id(old)
        && is_id(new)
        && crate::pinned_tools::git_command().is_ok_and(|mut git| {
            git.arg("-C")
                .arg(dir)
                .args(["merge-base", "--is-ancestor", old, new])
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

/// The two receive hooks and the step of `cake queue receive` each one runs.
const RECEIVE: [(&str, &str); 2] = [("pre-receive", "check"), ("post-receive", "log")];

/// The settings a queue stands on, in its own configuration. `core.hooksPath` is among them:
/// a hooks path set for the user or the machine would otherwise replace the receive hooks, and
/// with them every rule.
fn settings(hooks: &Path) -> Result<Vec<(&'static str, String)>> {
    let Some(hooks) = hooks.to_str() else {
        bail!("{} is not UTF-8: git's configuration cannot name it", hooks.display());
    };
    Ok(vec![
        ("receive.denyDeletes", "true".to_string()),
        ("receive.denyNonFastForwards", "true".to_string()),
        ("receive.advertisePushOptions", "true".to_string()),
        ("core.hooksPath", hooks.to_string()),
    ])
}

/// Makes the queue's bare repository at `dir`, or sets up one that is there: it refuses
/// deletes and forced updates by its own configuration, takes push options, runs `cake` (the
/// program at this path) as its receive hooks from its own `hooks` directory whatever hooks
/// path is set elsewhere, and holds the mark ([`MARK`]). Nothing in an existing repository is
/// removed. It ends by checking that the rules are in force ([`in_force`]).
pub fn init(dir: &Path, cake: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    git(dir, &["init", "--quiet", "--bare", "."])?;
    let dir = &dir
        .canonicalize()
        .with_context(|| format!("find {}", dir.display()))?;
    let hooks = dir.join("hooks");
    std::fs::create_dir_all(&hooks).with_context(|| format!("create {}", hooks.display()))?;
    for (hook, step) in RECEIVE {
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
    for (key, value) in settings(&hooks)? {
        git(dir, &["config", key, value.as_str()])?;
    }
    // the mark is the empty tree, which git makes from nothing
    let tree = git(dir, &["hash-object", "-w", "-t", "tree", "/dev/null"])?;
    git(dir, &["update-ref", MARK, tree.trim()])?;
    in_force(dir)
}

/// Whether the queue at `dir` holds its rules now: each setting has the value `init` gave it,
/// as git reads it from every configuration file, both receive hooks are there, runnable, and
/// run `cake queue receive`, and the mark is there. The error says which one does not hold.
pub fn in_force(dir: &Path) -> Result<()> {
    let dir = &dir
        .canonicalize()
        .with_context(|| format!("find {}", dir.display()))?;
    let hooks = dir.join("hooks");
    for (key, want) in settings(&hooks)? {
        let got = git(dir, &["config", "--get", key]).unwrap_or_default();
        if got.trim() != want {
            bail!(
                "the queue at {} does not hold its rules: {key} is `{}`, not `{want}`. Run `cake queue init` again",
                dir.display(),
                got.trim()
            );
        }
    }
    for (hook, step) in RECEIVE {
        let file = hooks.join(hook);
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("the queue's {hook} hook: read {}", file.display()))?;
        if !text.contains(&format!(" queue receive {step}\n")) {
            bail!("{} does not run `cake queue receive {step}`. Run `cake queue init` again", file.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file)
                .with_context(|| format!("read {}", file.display()))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                bail!("{} is not runnable. Run `cake queue init` again", file.display());
            }
        }
    }
    git(dir, &["rev-parse", "--verify", "--quiet", MARK])
        .with_context(|| format!("the queue at {} has no mark ({MARK})", dir.display()))?;
    Ok(())
}

/// What became of a lane's claim on a topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The topic was free, and is this lane's now.
    New,
    /// This lane held it already.
    Held,
    /// Another lane holds it: its name.
    Other(String),
}

fn claim_file(dir: &Path, topic: &str) -> PathBuf {
    let mut name = String::new();
    for b in topic.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            name.push(b as char);
        } else {
            name.push_str(&format!("%{b:02X}"));
        }
    }
    dir.join("claims").join(name)
}

/// Claims `q.topic` for `q.lane` in the queue at `dir`: one file per topic under `claims/`,
/// holding the lane's name. The receive check runs before git moves a ref, so two pushes at
/// once would each find the topic free among the refs; the claim is what only one of them
/// gets. It is written whole beside its place and then linked into it, and a link is made only
/// when nothing is there: no two lanes get it, and it is never seen half written. A claim
/// outlives a push git then fails: the topic stays that lane's, which errs to the closed side.
pub fn claim(dir: &Path, q: &Queued) -> Result<Claim> {
    let file = claim_file(dir, &q.topic);
    let claims = dir.join("claims");
    std::fs::create_dir_all(&claims).with_context(|| format!("create {}", claims.display()))?;
    let draft = claims.join(format!(".draft-{}-{}", std::process::id(), q.lane));
    std::fs::write(&draft, format!("{}\n", q.lane))
        .with_context(|| format!("write {}", draft.display()))?;
    let linked = std::fs::hard_link(&draft, &file);
    std::fs::remove_file(&draft).with_context(|| format!("remove {}", draft.display()))?;
    match linked {
        Ok(()) => Ok(Claim::New),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let holder = std::fs::read_to_string(&file)
                .with_context(|| format!("read {}", file.display()))?;
            match holder.trim() {
                "" => bail!("{} names no lane: the claim cannot be read", file.display()),
                lane if lane == q.lane => Ok(Claim::Held),
                lane => Ok(Claim::Other(lane.to_string())),
            }
        }
        Err(e) => Err(e).with_context(|| format!("claim {}", file.display())),
    }
}

/// Gives back a claim `q.lane` holds. Only for a claim made by a push that was then refused.
pub fn release(dir: &Path, q: &Queued) -> Result<()> {
    let file = claim_file(dir, &q.topic);
    let holder =
        std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    if holder.trim() != q.lane {
        bail!("{} is not the lane `{}`'s claim", file.display(), q.lane);
    }
    std::fs::remove_file(&file).with_context(|| format!("remove {}", file.display()))
}

/// The host a git URL names, in lowercase: `https://user@Host:22/x` and `user@host:x` both
/// name `host`. `None` for a path.
pub fn host(url: &str) -> Option<String> {
    let authority = match url.split_once("://") {
        Some((_, rest)) => rest.split(['/', '?', '#']).next().unwrap_or(""),
        None => {
            // `[user@]host:path`. A slash before the first colon makes it a path
            let (before, _) = url.split_once(':')?;
            if before.contains('/') {
                return None;
            }
            before
        }
    };
    let host = authority.rsplit('@').next().unwrap_or("");
    // without a port, and without the brackets of an address
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether `url` is GitHub: its host is `github.com` or under it, or the text names it at all.
/// This reads a URL, never a name: `cake queue push` hands it the URL git resolves a
/// destination to, and asks the place itself for the mark besides.
pub fn is_github(url: &str) -> bool {
    let named = host(url).is_some_and(|h| h == "github.com" || h.ends_with(".github.com"));
    named || url.to_ascii_lowercase().contains("github.com")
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
        assert_eq!(refusal(&new, &[], &["main"], never, commit), None);
        let own = vec!["refs/queue/cake/x".to_string()];
        let forward = update(A, B, "refs/queue/cake/x");
        assert_eq!(refusal(&forward, &own, &["main"], always, commit), None);
    }

    #[test]
    fn everything_else_is_refused_with_its_reason() {
        let always = |_: &str, _: &str| true;
        let never = |_: &str, _: &str| false;
        let why =
            |u: &Update, queued: &[String]| refusal(u, queued, &["main"], always, commit).unwrap();
        assert!(why(&update(ZERO, A, "refs/heads/x"), &[]).contains("only refs/queue/"));
        assert!(why(&update(A, ZERO, "refs/queue/cake/x"), &[]).contains("never deleted"));
        assert!(why(&update(ZERO, A, "refs/queue/cake/main"), &[]).contains("trunk"));
        assert!(why(&update(ZERO, A, "refs/queue/cake/wip/x"), &[]).contains("wip"));
        let theirs = vec!["refs/queue/home/x".to_string()];
        assert!(why(&update(ZERO, A, "refs/queue/cake/x"), &theirs).contains("the lane `home`"));
        let rewound = refusal(&update(A, B, "refs/queue/cake/x"), &[], &["main"], never, commit);
        assert!(rewound.unwrap().contains("not a fast-forward"));
        // a tag, a tree, or an object git cannot name is not a commit, new or queued
        for kind in [Some("tag"), Some("tree"), Some("blob"), None] {
            let of = |_: &str| kind.map(str::to_string);
            let made = refusal(&update(ZERO, A, "refs/queue/cake/x"), &[], &["main"], always, of);
            assert!(made.unwrap().contains("is not a commit"), "{kind:?}");
        }
        let from_tag = |id: &str| Some(if id == A { "tag" } else { "commit" }.to_string());
        let moved = refusal(&update(A, B, "refs/queue/cake/x"), &[], &["main"], always, from_tag);
        assert!(moved.unwrap().contains("the queued head"));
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
        // a head the log says nothing about is unlogged, never queued, and says why
        assert_eq!(got[1].state, UNLOGGED);
        assert!(got[1].why.as_deref().unwrap().contains("no line"));
        assert_eq!(got[1].queued_at, None);
        assert_eq!(got[1].base, None);
    }

    fn commit(_: &str) -> Option<String> {
        Some("commit".to_string())
    }

    #[test]
    fn a_ref_that_is_not_a_queue_name_is_listed_as_misnamed() {
        let refs = vec![("refs/queue/solo".to_string(), A.to_string())];
        let got = rows(&refs, &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, MISNAMED);
        assert_eq!(got[0].topic, "refs/queue/solo");
    }

    #[test]
    fn only_a_whole_object_id_is_an_id() {
        assert!(is_id(A));
        assert!(is_id(&A.repeat(2)[..64]));
        let capitals = "A".repeat(40);
        for not in ["", "HEAD", "v1^{commit}", &A[..39], "-x", capitals.as_str()] {
            assert!(!is_id(not), "{not}");
        }
        let d = tempfile::tempdir().unwrap();
        assert_eq!(object_type(d.path(), "HEAD"), None);
        assert!(!fast_forward(d.path(), "HEAD", A));
    }

    #[test]
    fn a_topic_is_claimed_once_and_by_one_lane() {
        let d = tempfile::tempdir().unwrap();
        let q = |lane: &str, topic: &str| Queued {
            lane: lane.to_string(),
            topic: topic.to_string(),
        };
        assert_eq!(claim(d.path(), &q("cake", "fix/one")).unwrap(), Claim::New);
        assert_eq!(claim(d.path(), &q("cake", "fix/one")).unwrap(), Claim::Held);
        let other = claim(d.path(), &q("home", "fix/one")).unwrap();
        assert_eq!(other, Claim::Other("cake".to_string()));
        // a topic that differs only in what a file name cannot hold is another topic
        assert_eq!(claim(d.path(), &q("home", "fix_one")).unwrap(), Claim::New);
        // only the holder gives a claim back, and then the topic is free
        assert!(release(d.path(), &q("home", "fix/one")).is_err());
        release(d.path(), &q("cake", "fix/one")).unwrap();
        assert_eq!(claim(d.path(), &q("home", "fix/one")).unwrap(), Claim::New);
        // no draft is left behind
        let left: Vec<_> = std::fs::read_dir(d.path().join("claims")).unwrap().collect();
        assert_eq!(left.len(), 2);
    }

    #[test]
    fn github_is_told_by_the_host_a_url_names() {
        for (url, want) in [
            ("https://github.com/o/r.git", Some("github.com")),
            ("ssh://git@GitHub.com:22/o/r", Some("github.com")),
            ("git@ssh.github.com:o/r.git", Some("ssh.github.com")),
            ("https://[::1]:8080/x", Some("::1")),
            ("queue.example:/srv/queue.git", Some("queue.example")),
            ("/srv/queue.git", None),
            ("./a:b", None),
            ("file:///srv/queue.git", None),
        ] {
            assert_eq!(host(url).as_deref(), want, "{url}");
        }
        assert!(is_github("https://github.com/o/r.git"));
        assert!(is_github("git@ssh.github.com:o/r.git"));
        assert!(is_github("https://proxy.example/github.com/o/r"));
        assert!(!is_github("queue.example:/srv/queue.git"));
        assert!(!is_github("/srv/queue.git"));
    }
}
