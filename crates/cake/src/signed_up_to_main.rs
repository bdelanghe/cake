//! `up-to-main <name>...`: bring Empathic cakes up to their main through the deploy pipeline that
//! already runs on this machine, ordered over chitin and answered on the same conversation.
//!
//! cake does not build, pin or switch anything here. The targets file's `[up_to_main]` table names
//! two files of that pipeline (in the fleet: empathic-pin-sync's, programs/empathic-pin-sync.nix in
//! bdelanghe/home): `trigger`, which the pipeline watches (a write starts a run: stand the wip on
//! main, build, open the pin bump PR), and `pipeline`, the JSON it rewrites at the end of every run
//! (one row per cake: main, wip, stood, built = the pin on home's main, deployed = what runs).
//!
//! The order writes the trigger and answers with each named cake's row as it is now. It is then
//! kept, pending, in the state directory. Each later pass (cake-serve's loop also wakes when
//! `pipeline` is rewritten) answers a cake again only when its row changed, and stops following it
//! once what runs is its stood wip, or after `FOLLOW_SECONDS`. Nothing is polled.
//!
//! No signature is asked for and none is needed: the order only starts a run that opens pull
//! requests. A bump that needs a signature to land is named in the reply, for a land run.
//! The senders gate is signed-serve's own `senders` list (default bobby alone).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long an order is followed before its last answer.
pub const FOLLOW_SECONDS: u64 = 48 * 3600;

/// At most this many cakes in one order.
pub const MAX_NAMES: usize = 8;

/// The targets file's `[up_to_main]` table.
#[derive(Clone, Debug, Deserialize)]
pub struct UpToMain {
    /// the file the pipeline watches; written to start a run
    pub trigger: PathBuf,
    /// the pipeline's JSON (`cakes`: one row per cake), rewritten at the end of every run
    pub pipeline: PathBuf,
}

/// A cake's name as an order may give it: its pin's name or its repository's name.
pub fn is_name(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && !s.starts_with(['-', '.'])
        && s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
}

/// One order being followed.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Pending {
    /// the chitin seat that ordered it; answers go to it
    pub from: String,
    /// the order's message id, named in every answer
    pub id: String,
    /// seconds since the epoch when it was ordered
    pub since: u64,
    /// cake name -> the last line answered for it
    pub follow: Vec<(String, String)>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn pending_path(state: &Path) -> PathBuf {
    state.join("up-to-main.json")
}

fn load(state: &Path) -> Vec<Pending> {
    std::fs::read_to_string(pending_path(state))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(state: &Path, p: &[Pending]) -> Result<()> {
    let path = pending_path(state);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(p)?)?;
    std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

fn cakes(pipeline: &Path) -> Result<Vec<Value>> {
    let raw = std::fs::read_to_string(pipeline)
        .with_context(|| format!("reading the pipeline {}", pipeline.display()))?;
    let v: Value = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not JSON", pipeline.display()))?;
    Ok(v["cakes"].as_array().cloned().unwrap_or_default())
}

/// The row for `name`: the cake whose pin is `name`, else whose repository is `<owner>/<name>`.
fn row<'a>(cakes: &'a [Value], name: &str) -> Option<&'a Value> {
    cakes.iter().find(|c| c["pin"].as_str() == Some(name)).or_else(|| {
        cakes.iter().find(|c| {
            c["repo"]
                .as_str()
                .and_then(|r| r.rsplit_once('/'))
                .is_some_and(|(_, n)| n == name)
        })
    })
}

fn short(v: &Value) -> String {
    v.as_str().map_or("-".to_string(), |s| s.chars().take(8).collect())
}

/// Whether what runs is the cake's stood wip (its wip when it has not been stood).
fn settled(c: &Value) -> bool {
    let target = c["stood"].as_str().or(c["wip"].as_str());
    c["pin"].is_null() || (target.is_some() && c["deployed"].as_str() == target)
}

/// One line for one cake: its revs, then where it is and what happens next.
pub fn line(name: &str, c: Option<&Value>) -> String {
    let Some(c) = c else {
        return format!("{name}: not in the pipeline; nothing to do");
    };
    let Some(pin) = c["pin"].as_str() else {
        return format!(
            "{name}: no pin in home yet, so the pipeline does not build it; nothing to do"
        );
    };
    let target = if c["stood"].is_null() { &c["wip"] } else { &c["stood"] };
    let revs = format!(
        "main {} wip {} stood {} built {} deployed {}",
        short(&c["main"]),
        short(&c["wip"]),
        short(&c["stood"]),
        short(&c["built"]),
        short(&c["deployed"])
    );
    let at = if settled(c) {
        "up to main: what runs is the stood wip".to_string()
    } else if !target.is_null() && c["built"] == *target {
        "pinned on home's main; waiting for the switch".to_string()
    } else {
        format!(
            "behind: the pipeline builds {} and opens fleet/chore/bump-{pin}-{}*; a bump that needs a signature goes to a land run",
            short(target),
            short(target)
        )
    };
    format!("{name}: {revs}: {at}")
}

/// The repository of each cake an order names, for the delegated path, which admits the order only
/// when its delegation covers every one of them. A name with no row, or a row with no repository,
/// is an error: nothing is there for the delegation to cover.
pub fn repos(cfg: Option<&UpToMain>, names: &[String]) -> Result<Vec<String>> {
    let Some(cfg) = cfg else {
        bail!("up-to-main is not configured on this seat (no [up_to_main] in its targets file)");
    };
    if names.is_empty() {
        bail!("an up-to-main order names no cake");
    }
    let cakes = cakes(&cfg.pipeline)?;
    names
        .iter()
        .map(|n| {
            row(&cakes, n)
                .and_then(|c| c["repo"].as_str())
                .map(str::to_string)
                .with_context(|| format!("{n}: not a cake of the pipeline, so no repository the delegation could cover"))
        })
        .collect()
}

/// Carry out an order: write the trigger, answer each cake's row, follow the ones that move.
pub fn order(
    cfg: Option<&UpToMain>,
    state: &Path,
    id: &str,
    from: &str,
    names: &[String],
) -> Vec<String> {
    let Some(cfg) = cfg else {
        return vec![
            "up-to-main: not configured on this seat (no [up_to_main] in its targets file); nothing was done".to_string(),
        ];
    };
    let cakes = match cakes(&cfg.pipeline) {
        Ok(c) => c,
        Err(e) => return vec![format!("up-to-main: nothing was done: {e:#}")],
    };
    let mut follow = vec![];
    let mut lines = vec![];
    for n in names {
        let c = row(&cakes, n);
        let l = line(n, c);
        if c.is_some_and(|c| !settled(c)) {
            follow.push((n.clone(), l.clone()));
        }
        lines.push(l);
    }
    if follow.is_empty() {
        lines.insert(0, "up-to-main: nothing to start".to_string());
        return lines;
    }
    let started = std::fs::write(
        &cfg.trigger,
        format!("up-to-main {} {id} {}\n", names.join(" "), now()),
    );
    if let Err(e) = started {
        lines.insert(
            0,
            format!(
                "up-to-main: nothing was started: writing {}: {e}",
                cfg.trigger.display()
            ),
        );
        return lines;
    }
    let mut p = load(state);
    p.push(Pending {
        from: from.to_string(),
        id: id.to_string(),
        since: now(),
        follow: follow.clone(),
    });
    if let Err(e) = save(state, &p) {
        lines.push(format!("up-to-main: the run started, but it will not be followed: {e:#}"));
    }
    let names: Vec<&str> = follow.iter().map(|(n, _)| n.as_str()).collect();
    lines.insert(
        0,
        format!(
            "up-to-main: started the pipeline for {}; I answer again on this conversation when a row moves",
            names.join(", ")
        ),
    );
    lines
}

/// Answers due now for the orders being followed: (seat, lines) for each order with a cake whose
/// row changed, settled, or ran out of time. Settled and expired cakes stop being followed.
pub fn follow_up(cfg: Option<&UpToMain>, state: &Path) -> Vec<(String, Vec<String>)> {
    let Some(cfg) = cfg else { return vec![] };
    let mut pending = load(state);
    if pending.is_empty() {
        return vec![];
    }
    let Ok(cakes) = cakes(&cfg.pipeline) else {
        return vec![];
    };
    let t = now();
    let mut out = vec![];
    for p in &mut pending {
        let expired = t.saturating_sub(p.since) > FOLLOW_SECONDS;
        let mut lines = vec![];
        p.follow.retain_mut(|(n, last)| {
            let c = row(&cakes, n);
            let l = line(n, c);
            let done = c.is_none_or(settled);
            if l != *last {
                lines.push(l.clone());
                *last = l;
            } else if expired {
                lines.push(format!("{l} (no longer followed)"));
            }
            !done && !expired
        });
        if !lines.is_empty() {
            lines.insert(0, format!("up-to-main ({}):", p.id));
            out.push((p.from.clone(), lines));
        }
    }
    pending.retain(|p| !p.follow.is_empty());
    let _ = save(state, &pending);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pipeline(dir: &Path, deployed: &str) -> UpToMain {
        let p = json!({"cakes": [
            {"repo": "empathic/clax", "pin": "clax", "main": "m".repeat(40), "wip": "w".repeat(40), "stood": null,
             "built": "b".repeat(40), "deployed": deployed},
            {"repo": "empathic/facto", "pin": null, "main": "m".repeat(40), "wip": "w".repeat(40), "stood": null,
             "built": null, "deployed": null},
        ]});
        std::fs::write(dir.join("pipeline.json"), p.to_string()).unwrap();
        UpToMain {
            trigger: dir.join("trigger"),
            pipeline: dir.join("pipeline.json"),
        }
    }

    #[test]
    fn parses() {
        use super::super::{Order, parse};
        assert_eq!(
            parse("up-to-main facto planar clax"),
            Some(Order::UpToMain {
                names: vec!["facto".into(), "planar".into(), "clax".into()]
            })
        );
        assert_eq!(parse("up-to-main"), None);
        assert_eq!(parse("up-to-main Clax"), None);
        assert_eq!(parse("up-to-main a b c d e f g h i"), None);
    }

    #[test]
    fn names() {
        assert!(is_name("clax") && is_name("planar-cli"));
        assert!(!is_name("Clax") && !is_name("-x") && !is_name("a/b") && !is_name(""));
    }

    #[test]
    fn not_configured_does_nothing() {
        let d = tempfile::tempdir().unwrap();
        let r = order(None, d.path(), "m1", "bobby", &["clax".into()]);
        assert!(r[0].contains("not configured"));
        assert!(!d.path().join("up-to-main.json").exists());
    }

    #[test]
    fn starts_follows_and_settles() {
        let d = tempfile::tempdir().unwrap();
        let cfg = pipeline(d.path(), &"b".repeat(40));
        let names = vec!["clax".to_string(), "facto".into(), "galaxy".into()];
        let r = order(Some(&cfg), d.path(), "m1", "bobby", &names);
        assert!(r[0].starts_with("up-to-main: started the pipeline for clax;"), "{r:?}");
        assert!(r.iter().any(|l| l.starts_with("clax:") && l.contains("behind") && l.contains("fleet/chore/bump-clax-wwwwwwww")));
        assert!(r.iter().any(|l| l.starts_with("facto: no pin in home yet")));
        assert!(r.iter().any(|l| l.starts_with("galaxy: not in the pipeline")));
        assert!(std::fs::read_to_string(&cfg.trigger).unwrap().starts_with("up-to-main clax facto galaxy m1 "));

        // the pipeline rewrote nothing that moves: no answer
        assert!(follow_up(Some(&cfg), d.path()).is_empty());

        // landed: one answer, still followed
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg.pipeline).unwrap()).unwrap();
        v["cakes"][0]["built"] = json!("w".repeat(40));
        std::fs::write(&cfg.pipeline, v.to_string()).unwrap();
        let a = follow_up(Some(&cfg), d.path());
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, "bobby");
        assert!(a[0].1[1].contains("waiting for the switch"), "{a:?}");
        assert_eq!(load(d.path()).len(), 1);

        // switched: the last answer, and the order is no longer followed
        v["cakes"][0]["deployed"] = json!("w".repeat(40));
        std::fs::write(&cfg.pipeline, v.to_string()).unwrap();
        let a = follow_up(Some(&cfg), d.path());
        assert!(a[0].1[1].contains("up to main"), "{a:?}");
        assert!(load(d.path()).is_empty());
    }

    #[test]
    fn nothing_to_start_writes_no_trigger() {
        let d = tempfile::tempdir().unwrap();
        let cfg = pipeline(d.path(), &"b".repeat(40));
        let r = order(Some(&cfg), d.path(), "m1", "bobby", &["facto".into()]);
        assert_eq!(r[0], "up-to-main: nothing to start");
        assert!(!cfg.trigger.exists());
    }
}
