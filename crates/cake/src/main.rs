use std::path::PathBuf;

use anyhow::{Result, bail};
use cake_core::{
    cut::Cut,
    lock,
    resolve::{Problem, resolve},
    tree,
};
use serde_json::json;

/// Write to stdout; a closed pipe (`cake list | head`) ends the verb quietly, as other tools do.
fn out(s: &str) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    if let Err(e) = o.write_all(s.as_bytes()).and_then(|()| o.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        panic!("failed printing to stdout: {e}");
    }
}

// Shadow the std macros for this file so every line goes through `out`.
macro_rules! println {
    ($($a:tt)*) => { out(&format!("{}\n", format_args!($($a)*))) };
}
macro_rules! print {
    ($($a:tt)*) => { out(&format!($($a)*)) };
}

const USAGE: &str = "usage: cake <verb> [--repo R] [--base B] [--wip W] [--plan cake/slice/pr.toml] [--out DIR] [--json]
  slice   derive each slice's patch and tree from the plan into --out (default cake-out)
  ice     the slices plus the fridge make exactly the wip commit: every hunk in one place, tree identical (iced, or not iced); writes --lock (default cake.lock)
  ice --check   read-only, the CI gate: writes nothing, fails unless the cake is iced and cake.lock matches
  crumbs  explain why a cake is not iced: the hunks no slice claims
  fridge  list the hunks held back in the fridge with the plan's reason
  list    every hunk with its id
  plan    draft a cut file from the wip: one slice per top-level directory, iced as written
  show    the whole cake: every owner with its hunks, and whether it is iced
  move <path#id> <owner|fridge>   send one hunk elsewhere; re-ices, and leaves the plan alone if it would not be iced
every verb takes --json: one JSON value on stdout (the same data the text shows); the exit status is unchanged";

fn arg(args: &[String], flag: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let as_json = args.iter().any(|a| a == "--json");
    let repo = PathBuf::from(arg(&args, "--repo", "."));
    let wip = arg(&args, "--wip", "HEAD");
    let plan = arg(&args, "--plan", "cake/slice/pr.toml");
    let load = || -> Result<Cut> { Cut::parse(&std::fs::read_to_string(&plan)?) };
    let base_of = |c: &Cut| arg(&args, "--base", c.meta.base.as_deref().unwrap_or("main"));
    let show = |v: serde_json::Value| println!("{v}");
    // the clock: --now <unix seconds> (tests, reproducible output) or the system time
    let ts: u64 = match args.iter().position(|a| a == "--now") {
        Some(i) => args
            .get(i + 1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("--now takes unix seconds"))?,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    };
    let lock_file = arg(&args, "--lock", "cake.lock");
    let prev_lock = || -> Option<lock::Lock> {
        std::fs::read_to_string(&lock_file)
            .ok()
            .and_then(|t| lock::Lock::parse(&t).ok())
    };
    match args.first().map(String::as_str) {
        Some("ice") => {
            let text = std::fs::read_to_string(&plan)?;
            let cut = Cut::parse(&text)?;
            let base = base_of(&cut);
            let check = args.iter().any(|a| a == "--check");
            let lock_path = arg(&args, "--lock", "cake.lock");
            let now = match lock::ice(&repo, &base, &wip, &text, &cut) {
                Ok(l) => l,
                Err(why) => {
                    if as_json {
                        show(json!({"iced": false, "reasons": why, "written": false}));
                    } else {
                        for x in &why {
                            eprintln!("{x}");
                        }
                    }
                    bail!("not iced: {} problem(s) (see `cake crumbs`)", why.len());
                }
            };
            if check {
                let disk = std::fs::read_to_string(&lock_path)
                    .map_err(|e| anyhow::anyhow!("not iced: no {lock_path} ({e})"))
                    .and_then(|t| lock::Lock::parse(&t));
                let why = match disk {
                    Ok(d) => lock::stale(&d, &now),
                    Err(e) => vec![e.to_string()],
                };
                if !why.is_empty() {
                    if as_json {
                        show(json!({"iced": false, "reasons": why, "written": false}));
                    } else {
                        for x in &why {
                            eprintln!("{x}");
                        }
                    }
                    bail!("not iced: {lock_path} is stale or missing (run `cake ice` to re-ice)");
                }
            } else {
                // a slice keeps the age it had in the last lock; a new one starts now
                let mut stamped = now.clone();
                lock::stamp(&mut stamped, prev_lock().as_ref(), ts);
                std::fs::write(&lock_path, stamped.to_toml())?;
            }
            if as_json {
                show(json!({
                    "iced": true,
                    "written": !check,
                    "lock": lock_path,
                    "steps": now.steps,
                    "final_tree": now.final_tree,
                }));
            } else {
                println!(
                    "iced: {} steps (slices + fridge); tree identical to {wip}; {lock_path} {}",
                    now.steps.len(),
                    if check { "matches" } else { "written" }
                );
            }
        }
        Some("crumbs") => {
            let cut = load()?;
            let us = tree::units(&repo, &base_of(&cut), &wip)?;
            let probs = resolve(&us, &cut).err().unwrap_or_default();
            let crumbs: Vec<String> = probs
                .iter()
                .filter(|p| matches!(p, Problem::Unassigned { .. }))
                .map(|c| c.to_string())
                .collect();
            if as_json {
                show(json!({ "crumbs": crumbs }));
            } else {
                for c in &crumbs {
                    println!("{c}");
                }
            }
            if !crumbs.is_empty() {
                bail!("{} crumb(s)", crumbs.len());
            }
            if !as_json {
                println!("no crumbs");
            }
        }
        Some("fridge") => {
            let cut = load()?;
            if as_json {
                show(json!({"why": cut.fridge.why, "take": cut.fridge.take}));
            } else {
                println!(
                    "why: {}",
                    cut.fridge.why.as_deref().unwrap_or("(none given)")
                );
                for t in &cut.fridge.take {
                    println!("{t}");
                }
            }
        }
        Some("slice") => {
            let cut = load()?;
            let out = PathBuf::from(arg(&args, "--out", "cake-out"));
            let made = tree::slice(&repo, &base_of(&cut), &wip, &cut, &out)?;
            if as_json {
                show(json!(
                    made.iter()
                        .map(|(o, t)| json!({"owner": o, "tree": t}))
                        .collect::<Vec<_>>()
                ));
            } else {
                for (id, tree) in &made {
                    println!("{id}\t{tree}");
                }
            }
        }
        Some("list") => {
            let hunks: Vec<_> = tree::units(&repo, &arg(&args, "--base", "main"), &wip)?
                .into_iter()
                .map(|u| {
                    let first = u
                        .body
                        .lines()
                        .nth(1)
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .collect::<String>();
                    (u.path, u.id, first)
                })
                .collect();
            if as_json {
                show(json!(
                    hunks
                        .iter()
                        .map(|(p, i, f)| json!({"path": p, "id": i, "first": f}))
                        .collect::<Vec<_>>()
                ));
            } else {
                for (p, i, f) in &hunks {
                    println!("{p}#{i}\t{f}");
                }
            }
        }
        Some("serve") if args.get(1).map(String::as_str) == Some("pr") => {
            let text = std::fs::read_to_string(&plan)?;
            let cut = Cut::parse(&text)?;
            let gh_repo = arg(&args, "--github-repo", "");
            if gh_repo.is_empty() {
                bail!("usage: cake serve pr --github-repo owner/name --dry-run");
            }
            // only an iced cake is served
            if let Err(why) = lock::ice(&repo, &base_of(&cut), &wip, &text, &cut) {
                for x in &why {
                    eprintln!("{x}");
                }
                bail!("not iced: {} problem(s); not serving", why.len());
            }
            let requests = cake_gh::plan_pr(&cut, &gh_repo)?;
            let dry = args.iter().any(|a| a == "--dry-run");
            let url = arg(&args, "--github", "");
            if !dry && url.is_empty() {
                bail!(
                    "serve pr needs --dry-run (print the requests) or --github http://127.0.0.1:PORT (a local fakehub); the real GitHub client is not built"
                );
            }
            if !dry {
                let made = cake_gh::client::run_plan(&url, &requests)?;
                if as_json {
                    show(json!({"iced": true, "served": made
                        .iter()
                        .map(|(s, n)| json!({"slice": s, "pr": n}))
                        .collect::<Vec<_>>(), "github": url}));
                } else {
                    for (s, n) in &made {
                        println!("{s} -> PR #{n}");
                    }
                }
                return Ok(());
            }
            if as_json {
                show(json!({"iced": true, "dry_run": true, "requests": requests}));
            } else {
                for r in &requests {
                    println!("{} {}\n  {}", r.method, r.path, r.body);
                }
            }
        }
        Some("plan") => {
            let us = tree::units(&repo, &arg(&args, "--base", "main"), &wip)?;
            let text = cake_core::plan::draft(&us);
            if as_json {
                show(json!({ "plan": text }));
            } else {
                print!("{text}");
            }
        }
        Some("show") => {
            let text = std::fs::read_to_string(&plan)?;
            let cut = Cut::parse(&text)?;
            let shelf = cake_core::shelf::report(&cut, prev_lock().as_ref(), ts)?;
            // --foryou / --fridge need only the plan and the lock: no diff
            if args.iter().any(|a| a == "--foryou") {
                if as_json {
                    show(json!({ "foryou": shelf.foryou }));
                } else if shelf.foryou.is_empty() {
                    println!("nothing is stale");
                } else {
                    for f in &shelf.foryou {
                        println!("{}  [{}]", f.line, f.choices.join(" / "));
                    }
                }
                return Ok(());
            }
            if args.iter().any(|a| a == "--fridge") {
                if as_json {
                    show(json!({ "fridge": shelf.fridge, "take": cut.fridge.take }));
                } else {
                    let f = shelf.fridge.as_ref();
                    println!(
                        "fridge: {}",
                        f.and_then(|f| f.why.as_deref())
                            .unwrap_or("(no reason given)")
                    );
                    for t in &cut.fridge.take {
                        println!("  {t}");
                    }
                    if let Some(r) = f.and_then(|f| f.review.as_ref()) {
                        println!(
                            "  in the fridge {} days{}",
                            r.age_days,
                            if r.still_want {
                                ": still want this?"
                            } else {
                                ""
                            }
                        );
                    }
                }
                return Ok(());
            }
            // one diff and one resolve for the owners and for the iced check
            let us = tree::units(&repo, &base_of(&cut), &wip)?;
            let resolved = resolve(&us, &cut);
            let (shown, iced) = match &resolved {
                Ok(owned) => (
                    Ok(cake_core::plan::owners_of(&us, owned, &cut)),
                    lock::ice_with(&repo, &base_of(&cut), &wip, &text, &cut, &us, owned).err(),
                ),
                Err(p) => (
                    Err(p.iter().map(|x| x.to_string()).collect::<Vec<_>>()),
                    None,
                ),
            };
            match (&shown, as_json) {
                (Ok(owners), true) => show(
                    json!({"iced": iced.is_none(), "reasons": iced.unwrap_or_default(), "owners": owners, "shelf": shelf}),
                ),
                (Err(why), true) => show(json!({"iced": false, "reasons": why, "owners": []})),
                (Ok(owners), false) => {
                    for o in owners {
                        println!("{} ({} hunks)", o.owner, o.hunks.len());
                        for h in &o.hunks {
                            println!("  {}#{}", h.path, h.id);
                        }
                    }
                    println!("{}", if iced.is_none() { "iced" } else { "not iced" });
                    for f in &shelf.foryou {
                        println!("stale: {}  [{}]", f.line, f.choices.join(" / "));
                    }
                }
                (Err(why), false) => {
                    for x in why {
                        eprintln!("{x}");
                    }
                    println!("not iced");
                }
            }
            if shown.is_err() {
                bail!("not iced (see `cake crumbs`)");
            }
        }
        Some("move") => {
            let (sel, owner) = match (args.get(1), args.get(2)) {
                (Some(s), Some(o)) if !s.starts_with("--") && !o.starts_with("--") => (s, o),
                _ => bail!("usage: cake move <path#id> <owner|fridge>"),
            };
            let text = std::fs::read_to_string(&plan)?;
            let moved = cake_core::plan::move_hunk(&text, sel, owner)?;
            let cut = Cut::parse(&moved)?;
            let now = lock::ice(&repo, &base_of(&cut), &wip, &moved, &cut).map_err(|why| {
                anyhow::anyhow!(
                    "not iced after the move, plan left unchanged: {}",
                    why.join("; ")
                )
            })?;
            std::fs::write(&plan, &moved)?;
            let mut stamped = now.clone();
            lock::stamp(&mut stamped, prev_lock().as_ref(), ts);
            std::fs::write(&lock_file, stamped.to_toml())?;
            if as_json {
                show(json!({"iced": true, "moved": sel, "to": owner, "steps": now.steps}));
            } else {
                println!("moved {sel} to {owner}; iced, cake.lock written");
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
