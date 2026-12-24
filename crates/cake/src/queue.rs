//! `cake queue`: the patch queue's verbs (cake-core queue.rs holds the rules).
//!
//! - `cake queue init --dir D [--cake PROGRAM]`: make the queue's bare repository, with the
//!   receive hooks that hold its rules.
//! - `cake queue receive check|log [--dir D]`: what those hooks run. `check` refuses a push the
//!   rules do not take; `log` adds one `queued` line per ref once git has taken the push.
//! - `cake queue push --to URL --lane L --topic T [--base B] [--seat S] [--repo R] [--apply]`:
//!   a lane queues its HEAD. A plain push to the queue, never to GitHub, with no force and no
//!   lease. A dry run unless `--apply`.
//! - `cake queue list --dir D [--json]`: every pending head, from the refs and the log.
//!
//! Nothing here talks to GitHub, signs, or deletes a ref.

use anyhow::{bail, Context, Result};
use cake_core::queue;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "usage: cake queue init --dir D [--cake PROGRAM] | cake queue receive check|log [--dir D] | cake queue push --to URL --lane L --topic T [--base main] [--seat S] [--repo R] [--apply] | cake queue list --dir D [--json]";

fn now() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

/// A flag that must be given, with a value.
fn needed(args: &[String], flag: &str) -> Result<String> {
    crate::valued(args, flag)?;
    let v = crate::arg(args, flag, "");
    if v.is_empty() {
        bail!("{flag} is needed. {USAGE}");
    }
    Ok(v)
}

fn receive(step: &str, dir: &Path) -> Result<()> {
    let mut stdin = String::new();
    std::io::stdin()
        .read_to_string(&mut stdin)
        .context("read the receive lines")?;
    let ups = queue::updates(&stdin)?;
    match step {
        "check" => {
            let mut queued: Vec<String> =
                queue::refs(dir)?.into_iter().map(|(name, _)| name).collect();
            let mut refused = 0;
            for u in &ups {
                let forward = |old: &str, new: &str| queue::fast_forward(dir, old, new);
                match queue::refusal(u, &queued, cake_core::trunk::ALWAYS, forward) {
                    Some(why) => {
                        refused += 1;
                        eprintln!("refused: {}: {why}", u.name);
                    }
                    // a later ref of the same push meets this one as already queued
                    None => queued.push(u.name.clone()),
                }
            }
            if refused > 0 {
                bail!(
                    "{refused} of {} refs refused; nothing was queued",
                    ups.len()
                );
            }
        }
        "log" => {
            let var = |k: &str| std::env::var(k).ok();
            for u in &ups {
                let Ok(q) = queue::parse(&u.name) else {
                    continue;
                };
                queue::append(
                    dir,
                    &queue::Entry {
                        at: now()?,
                        activity: "queued".to_string(),
                        lane: q.lane,
                        topic: q.topic,
                        head: u.new.clone(),
                        old: (!queue::is_zero(&u.old)).then(|| u.old.clone()),
                        base: queue::push_option(var, "base"),
                        by: queue::push_option(var, "seat"),
                        why: None,
                    },
                )?;
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

fn push(args: &[String]) -> Result<()> {
    let to = needed(args, "--to")?;
    let lane = needed(args, "--lane")?;
    let topic = needed(args, "--topic")?;
    crate::valued(args, "--base")?;
    crate::valued(args, "--seat")?;
    let base = crate::arg(args, "--base", "main");
    let seat = match crate::arg(args, "--seat", "") {
        s if s.is_empty() => std::env::var("CHITIN_TITLE").unwrap_or_default(),
        s => s,
    };
    let repo = PathBuf::from(crate::arg(args, "--repo", "."));
    if to.to_ascii_lowercase().contains("github.com") {
        bail!("{to} is GitHub: a lane queues to the queue, and only the drain pushes to GitHub; nothing was done");
    }
    let rev = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .context("start git rev-parse")?;
    if !rev.status.success() {
        bail!(
            "no HEAD commit in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&rev.stderr).trim()
        );
    }
    let head = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    let name = format!("{}{lane}/{topic}", queue::QUEUE);
    // the queue's own rules that need no look at the queue, checked before anything is sent
    let update = queue::Update {
        old: "0".to_string(),
        new: head.clone(),
        name: name.clone(),
    };
    if let Some(why) = queue::refusal(&update, &[], cake_core::trunk::ALWAYS, |_, _| true) {
        bail!("{why}; nothing was done");
    }
    let mut options = vec![format!("base={base}")];
    if !seat.is_empty() {
        options.push(format!("seat={seat}"));
    }
    // the push itself is built by the trunk guard, like every other push cake runs
    let mut argv = vec!["-C".to_string(), repo.display().to_string()];
    argv.extend(cake_core::trunk::queue_push_args(
        "cake queue push",
        &to,
        &head,
        &name,
        &options,
    )?);
    if !args.iter().any(|a| a == "--apply") {
        println!("would push: git {}", argv.join(" "));
        println!("dry run. To act: add --apply");
        return Ok(());
    }
    let status = Command::new("git")
        .args(&argv)
        .status()
        .context("start git push")?;
    if !status.success() {
        bail!("the queue did not take {name} at {head} ({status}); nothing was forced");
    }
    println!("queued {lane}/{topic} at {head} (base {base})");
    Ok(())
}

pub fn run(args: &[String], as_json: bool) -> Result<()> {
    match args.get(1).map(String::as_str) {
        Some("init") => {
            let dir = PathBuf::from(needed(args, "--dir")?);
            crate::valued(args, "--cake")?;
            let cake = match crate::arg(args, "--cake", "") {
                c if c.is_empty() => std::env::current_exe().context("find this program")?,
                c => PathBuf::from(c),
            };
            queue::init(&dir, &cake)?;
            println!("the queue at {} is ready", dir.display());
        }
        Some("receive") => {
            crate::valued(args, "--dir")?;
            let dir = PathBuf::from(crate::arg(args, "--dir", "."));
            receive(args.get(2).map_or("", String::as_str), &dir)?;
        }
        Some(v) if queue::is_push_verb(v) => push(args)?,
        Some("list") => {
            let dir = PathBuf::from(needed(args, "--dir")?);
            let rows = queue::rows(&queue::refs(&dir)?, &queue::entries(&dir)?);
            if as_json {
                println!("{}", serde_json::to_string(&rows)?);
            } else if rows.is_empty() {
                println!("nothing is queued");
            } else {
                for r in &rows {
                    let base = r.base.as_deref().unwrap_or("not known");
                    let why = r.why.as_deref().map_or(String::new(), |w| format!(": {w}"));
                    println!(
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
