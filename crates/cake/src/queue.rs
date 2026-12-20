//! `cake queue`: the patch queue's verbs (cake-core queue.rs holds the rules).
//!
//! - `cake queue init --dir D [--cake PROGRAM]`: make the queue's bare repository, with the
//!   receive hooks that hold its rules, its own hooks path, and its mark.
//! - `cake queue receive check|log [--dir D]`: what those hooks run. `check` refuses a push the
//!   rules do not take and claims each topic for its lane; `log` adds one `queued` line per ref
//!   once git has taken the push.
//! - `cake queue push --to PLACE --lane L --topic T [--base B] [--seat S] [--repo R] [--apply]`:
//!   a lane queues its HEAD. A plain push to the queue, never to GitHub, with no force and no
//!   lease. The place is resolved by git first, and must hold the queue's mark. A dry run
//!   unless `--apply`.
//! - `cake queue list --dir D [--json]`: every ref under `refs/queue`, from the refs and the log.
//!
//! Every flag is read by [`flags`]: a word is a flag only where a flag may stand, so a value is
//! never taken for `--apply`. Nothing here talks to GitHub, signs, or deletes a ref.

use anyhow::{bail, Context, Result};
use cake_core::queue;
use std::io::Read;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: cake queue init --dir D [--cake PROGRAM] | cake queue receive check|log [--dir D] | cake queue push --to PLACE --lane L --topic T [--base main] [--seat S] [--repo R] [--apply] | cake queue list --dir D [--json]";

fn now() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

/// The flags of one verb, each read once and in its place.
struct Flags {
    values: Vec<(String, String)>,
    bare: Vec<String>,
}

impl Flags {
    fn get(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == flag)
            .map(|(_, v)| v.as_str())
    }

    /// A flag that must be given.
    fn need(&self, flag: &str) -> Result<String> {
        match self.get(flag) {
            Some(v) => Ok(v.to_string()),
            None => bail!("{flag} is needed; nothing was done. {USAGE}"),
        }
    }

    fn has(&self, flag: &str) -> bool {
        self.bare.iter().any(|b| b == flag)
    }
}

/// Reads `args[from..]` as flags and nothing else. A flag in `valued` takes the next word as
/// its value, and that word is then not a flag: `--topic --apply` is a `--topic` without a
/// value, never an `--apply`. A value is not empty and does not start with `--`. A flag in
/// `bare` stands alone. A flag given twice, and any other word, is an error.
fn flags(args: &[String], from: usize, valued: &[&str], bare: &[&str]) -> Result<Flags> {
    let mut out = Flags {
        values: Vec::new(),
        bare: Vec::new(),
    };
    let mut i = from;
    while i < args.len() {
        let a = args[i].as_str();
        if valued.contains(&a) {
            let value = args
                .get(i + 1)
                .filter(|v| !v.is_empty() && !v.starts_with("--"));
            let Some(value) = value else {
                bail!("{a} is given without a value; nothing was done. {USAGE}");
            };
            if out.get(a).is_some() {
                bail!("{a} is given twice; nothing was done. {USAGE}");
            }
            out.values.push((a.to_string(), value.clone()));
            i += 2;
        } else if bare.contains(&a) {
            if out.has(a) {
                bail!("{a} is given twice; nothing was done. {USAGE}");
            }
            out.bare.push(a.to_string());
            i += 1;
        } else {
            bail!("`{a}` is not a flag of this verb; nothing was done. {USAGE}");
        }
    }
    Ok(out)
}

fn receive(step: &str, dir: &Path) -> Result<()> {
    let mut stdin = String::new();
    std::io::stdin()
        .read_to_string(&mut stdin)
        .context("read the receive lines")?;
    let ups = queue::updates(&stdin)?;
    match step {
        "check" => {
            // a queue that no longer holds its rules takes nothing
            queue::in_force(dir)?;
            let mut queued: Vec<String> =
                queue::refs(dir)?.into_iter().map(|(name, _)| name).collect();
            let mut refused = 0;
            let mut taken = Vec::new();
            for u in &ups {
                let forward = |old: &str, new: &str| queue::fast_forward(dir, old, new);
                let kind = |id: &str| queue::object_type(dir, id);
                match queue::refusal(u, &queued, cake_core::trunk::ALWAYS, forward, kind) {
                    Some(why) => {
                        refused += 1;
                        cake_core::redacted_eprintln!("refused: {}: {why}", u.name);
                    }
                    // a later ref of the same push meets this one as already queued
                    None => {
                        queued.push(u.name.clone());
                        match queue::parse(&u.name) {
                            Ok(q) => taken.push(q),
                            Err(why) => {
                                refused += 1;
                                cake_core::redacted_eprintln!("refused: {}: {why}", u.name);
                            }
                        }
                    }
                }
            }
            // the refs alone cannot tell two pushes at once apart: each topic is claimed, and
            // a claim is given to one lane only. Nothing is claimed for a push already refused
            let mut made = Vec::new();
            if refused == 0 {
                for q in &taken {
                    match queue::claim(dir, q) {
                        Ok(queue::Claim::New) => made.push(q),
                        Ok(queue::Claim::Held) => {}
                        Ok(queue::Claim::Other(lane)) => {
                            refused += 1;
                            cake_core::redacted_eprintln!(
                                "refused: {}{}/{}: the topic `{}` is queued by the lane `{lane}` until it lands",
                                queue::QUEUE, q.lane, q.topic, q.topic
                            );
                        }
                        Err(e) => {
                            refused += 1;
                            cake_core::redacted_eprintln!(
                                "refused: {}{}/{}: its claim could not be made: {e:#}",
                                queue::QUEUE, q.lane, q.topic
                            );
                        }
                    }
                }
            }
            if refused > 0 {
                // a claim this refused push made is given back; one that cannot be is said
                for q in made {
                    if let Err(e) = queue::release(dir, q) {
                        cake_core::redacted_eprintln!("the claim on `{}` stays with `{}`: {e:#}", q.topic, q.lane);
                    }
                }
                bail!(
                    "{refused} of {} refs refused; nothing was queued",
                    ups.len()
                );
            }
        }
        "log" => {
            let var = |k: &str| std::env::var(k).ok();
            let at = now()?;
            // git has taken every ref by now. Each one is tried, and one that is not logged is
            // said here and shows as unlogged in the listing: it is never passed over in silence
            let mut failed = 0;
            for u in &ups {
                let logged = queue::parse(&u.name)
                    .map_err(|why| anyhow::anyhow!(why))
                    .and_then(|q| {
                        queue::append(
                            dir,
                            &queue::Entry {
                                at,
                                activity: "queued".to_string(),
                                lane: q.lane,
                                topic: q.topic,
                                head: u.new.clone(),
                                old: (!queue::is_zero(&u.old)).then(|| u.old.clone()),
                                base: queue::push_option(var, "base"),
                                by: queue::push_option(var, "seat"),
                                why: None,
                            },
                        )
                    });
                if let Err(e) = logged {
                    failed += 1;
                    cake_core::redacted_eprintln!("not logged: {} at {}: {e:#}", u.name, u.new);
                }
            }
            if failed > 0 {
                bail!(
                    "{failed} of {} refs were taken and not logged; the listing shows them as {}",
                    ups.len(),
                    queue::UNLOGGED
                );
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

/// Runs `git -C repo <args>` and hands back how it ended and what it printed.
fn git(repo: &Path, args: &[&str]) -> Result<(Option<i32>, String, String)> {
    let o = cake_core::pinned_tools::git_command()?
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .with_context(|| format!("start git {args:?}"))?;
    let out = String::from_utf8(o.stdout)
        .map_err(|_| anyhow::anyhow!("git {args:?}: its output is not UTF-8"))?;
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    Ok((o.status.code(), out, err))
}

/// Every value `git config --null <args>` prints. Git ends with 1 when there is none; any
/// other failure is an error.
fn config(repo: &Path, args: &[&str]) -> Result<Vec<String>> {
    let mut argv = vec!["config", "--null"];
    argv.extend(args);
    match git(repo, &argv)? {
        (Some(0), out, _) => Ok(out
            .split('\0')
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect()),
        (Some(1), _, _) => Ok(Vec::new()),
        (_, _, err) => bail!("git {argv:?}: {err}; nothing was done"),
    }
}

/// The one URL git reads from for `place`, a remote's name or a URL: `git ls-remote --get-url`,
/// which follows a remote's name and every `url.*.insteadOf` rewrite.
fn read_url(repo: &Path, place: &str) -> Result<String> {
    let (code, out, err) = git(repo, &["ls-remote", "--get-url", place])?;
    let url = out.trim();
    if code != Some(0) || url.is_empty() || url.lines().count() != 1 {
        bail!("git could not say where `{place}` is: {err}; nothing was done");
    }
    Ok(url.to_string())
}

/// The URL a push to `to` is sent to: the place itself, as git resolves it, never a name for
/// it. `to` may be a remote's name or a URL that `url.*.insteadOf` rewrites; what comes back
/// is the URL behind both, and it is one that git reads from and pushes to alike and rewrites
/// no further. So the checks that follow, and the push, all meet the same place:
///
/// - no rewrite applies to it again (`git ls-remote --get-url` gives it back unchanged);
/// - no `url.*.pushInsteadOf` applies to it, which would send pushes elsewhere than reads;
/// - no remote is named like it, whose `url` or `pushurl` would stand in for it.
///
/// Anything else is refused, with what to give instead.
fn destination(repo: &Path, to: &str) -> Result<String> {
    if to.starts_with('-') {
        bail!("`{to}` is not a place to queue to; nothing was done");
    }
    let url = read_url(repo, to)?;
    if url.starts_with('-') {
        bail!("`{to}` resolves to `{url}`, which is not a place to queue to; nothing was done");
    }
    let again = read_url(repo, &url)?;
    if again != url {
        bail!("`{to}` resolves to {url}, which git rewrites again to {again}: give the queue's own URL; nothing was done");
    }
    // `key\nvalue` for each rule
    for rule in config(repo, &["--get-regexp", r"^url\..*\.pushinsteadof$"])? {
        let (key, prefix) = rule.split_once('\n').unwrap_or((rule.as_str(), ""));
        if prefix.is_empty() || url.starts_with(prefix) {
            bail!("{key} rewrites a push to {url}: its pushes would go elsewhere than its reads; nothing was done");
        }
    }
    for key in ["url", "pushurl"] {
        let named = config(repo, &["--get-all", &format!("remote.{url}.{key}")])?;
        if !named.is_empty() {
            bail!("a remote is named `{url}` and has a {key}: a push to it would go elsewhere; nothing was done");
        }
    }
    Ok(url)
}

fn push(args: &[String]) -> Result<()> {
    let f = flags(
        args,
        2,
        &["--to", "--lane", "--topic", "--base", "--seat", "--repo"],
        &["--apply"],
    )?;
    let to = f.need("--to")?;
    let lane = f.need("--lane")?;
    let topic = f.need("--topic")?;
    let base = f.get("--base").unwrap_or("main").to_string();
    let seat = match f.get("--seat") {
        Some(s) => s.to_string(),
        None => std::env::var("CHITIN_TITLE").unwrap_or_default(),
    };
    let repo = PathBuf::from(f.get("--repo").unwrap_or("."));
    if queue::is_github(&to) {
        bail!("{to} is GitHub: a lane queues to the queue, and only the drain pushes to GitHub; nothing was done");
    }
    let (code, out, err) = git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if code != Some(0) {
        bail!("no HEAD commit in {}: {err}", repo.display());
    }
    let head = out.trim().to_string();
    let name = format!("{}{lane}/{topic}", queue::QUEUE);
    // the queue's own rules that need no look at the queue, checked before anything is sent.
    // HEAD^{commit} is a commit by git's own word
    let update = queue::Update {
        old: "0".to_string(),
        new: head.clone(),
        name: name.clone(),
    };
    let forward = |_: &str, _: &str| true;
    let kind = |_: &str| Some("commit".to_string());
    if let Some(why) = queue::refusal(&update, &[], cake_core::trunk::ALWAYS, forward, kind) {
        bail!("{why}; nothing was done");
    }
    // where the push really goes, whatever name or rewrite `--to` went through
    let url = destination(&repo, &to)?;
    if queue::is_github(&url) {
        bail!("{to} is GitHub ({url}): a lane queues to the queue, and only the drain pushes to GitHub; nothing was done");
    }
    // and the place itself must say it is a queue: a name cannot say it for it
    let (code, out, err) = git(&repo, &["ls-remote", "--", &url, queue::MARK])?;
    if code != Some(0) {
        bail!("{url} could not be read: {err}; nothing was done");
    }
    let marked = out
        .lines()
        .any(|l| l.split_once('\t').is_some_and(|(_, r)| r == queue::MARK));
    if !marked {
        bail!(
            "{url} is not a cake queue (it has no {}); nothing was done",
            queue::MARK
        );
    }
    let mut options = vec![format!("base={base}")];
    if !seat.is_empty() {
        options.push(format!("seat={seat}"));
    }
    // the push itself is built by the trunk guard, like every other push cake runs
    let mut argv = vec!["-C".to_string(), repo.display().to_string()];
    argv.extend(cake_core::trunk::queue_push_args(
        "cake queue push",
        &url,
        &head,
        &name,
        &options,
    )?);
    if !f.has("--apply") {
        cake_core::redacted_println!("would push: git {}", argv.join(" "));
        cake_core::redacted_println!("dry run. To act: add --apply");
        return Ok(());
    }
    let mut child = cake_core::pinned_tools::git_command()?;
    child.args(&argv);
    let status = cake_core::seal::status_redacted(&mut child).context("start git push")?;
    if !status.success() {
        bail!("the queue did not take {name} at {head} ({status}); nothing was forced");
    }
    cake_core::redacted_println!("queued {lane}/{topic} at {head} (base {base})");
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    match args.get(1).map(String::as_str) {
        Some("init") => {
            let f = flags(args, 2, &["--dir", "--cake"], &[])?;
            let dir = PathBuf::from(f.need("--dir")?);
            let cake = match f.get("--cake") {
                Some(c) => PathBuf::from(c),
                None => std::env::current_exe().context("find this program")?,
            };
            queue::init(&dir, &cake)?;
            cake_core::redacted_println!("the queue at {} is ready", dir.display());
        }
        Some("receive") => {
            let f = flags(args, 3, &["--dir"], &[])?;
            let dir = PathBuf::from(f.get("--dir").unwrap_or("."));
            receive(args.get(2).map_or("", String::as_str), &dir)?;
        }
        Some(v) if queue::is_push_verb(v) => push(args)?,
        Some("list") => {
            let f = flags(args, 2, &["--dir"], &["--json"])?;
            let dir = PathBuf::from(f.need("--dir")?);
            // a queue that does not hold its rules is said to be so, not listed as if it did
            queue::in_force(&dir)?;
            let rows = queue::rows(&queue::refs(&dir)?, &queue::entries(&dir)?);
            if f.has("--json") {
                cake_core::redacted_println!("{}", serde_json::to_string(&rows)?);
            } else if rows.is_empty() {
                cake_core::redacted_println!("nothing is queued");
            } else {
                for r in &rows {
                    let base = r.base.as_deref().unwrap_or("not known");
                    let why = r.why.as_deref().map_or(String::new(), |w| format!(": {w}"));
                    cake_core::redacted_println!(
                        "{} {} at {} (base {base}): {}{why}",
                        r.lane, r.topic, r.head, r.state
                    );
                }
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
