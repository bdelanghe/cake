//! Asking for a fresh shop snapshot, without reading GitHub here.
//!
//! The shop window and the page of what needs Bobby read `<dir>/shop-<owner>.json`, which only
//! `cake shop --out` writes (the host runs it in a loop that holds the GitHub token). A snapshot
//! read every 15 minutes is stale right after a push: the page then says a wip is hundreds of
//! commits behind when GitHub already shows it level. So whatever changes what GitHub shows,
//! and whoever opens a page on an old snapshot, leaves a marker beside the snapshot,
//! `shop-<owner>.json.want`. The host loop refreshes an owner whose marker is there on its next
//! tick, and takes the marker away when it starts. Nothing here makes a network call: leaving a
//! marker is one empty file.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// A page opened on a snapshot younger than this asks for nothing, so reloading a page can never
/// drive GitHub reads. Five minutes, not one: a page fetched every minute (a tab left open, a
/// projector reading /attention) kept every owner on a one-minute read, about 40 GraphQL calls
/// each, which spent most of the shared hourly GraphQL budget on its own. A verb that changes
/// GitHub still asks at once ([`AskOnExit`]); only a page waits.
pub const FLOOR: Duration = Duration::from_secs(300);

fn marker(dir: &Path, owner: &str) -> std::path::PathBuf {
    dir.join(format!("shop-{owner}.json.want"))
}

/// Asks for a fresh snapshot of `owner`: leaves `<dir>/shop-<owner>.json.want`.
pub fn ask(dir: &Path, owner: &str) -> std::io::Result<()> {
    std::fs::write(marker(dir, owner), b"")
}

/// The owner a shop snapshot's file name is for: `shop-<owner>.json`, where the owner is a GitHub
/// login (letters, digits, hyphens, and the underscore of an enterprise managed user). Anything
/// else in the folder (the targets file, a `shop-o.json.want` marker, a half-written
/// `shop-o.json.tmp123`) is not a snapshot.
pub fn snapshot_owner(file: &str) -> Option<String> {
    let owner = file.strip_prefix("shop-")?.strip_suffix(".json")?;
    let login = !owner.is_empty() && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    login.then(|| owner.to_string())
}

/// Asks for every owner that already has a snapshot in `dir`. Errors are dropped: a marker that
/// could not be left only means the loop's own interval refreshes it.
pub fn ask_all(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(owner) = name.to_str().and_then(snapshot_owner) else {
            continue;
        };
        let _ = ask(dir, &owner);
    }
}

/// For a page request: asks for `owner` when its snapshot is older than [`FLOOR`] and no ask is
/// waiting yet. A missing snapshot asks for nothing (the loop writes a missing one anyway).
/// `None` when the snapshot is missing or younger than [`FLOOR`]; else its age, and `true` when a
/// fresh snapshot has been asked for, now or before. An ask says only that one was made: whether
/// a fresh snapshot comes is up to the host loop.
pub fn ask_if_old(dir: &Path, owner: &str, now: SystemTime) -> Option<(Duration, bool)> {
    let at = std::fs::metadata(dir.join(format!("shop-{owner}.json"))).and_then(|m| m.modified()).ok()?;
    let age = now.duration_since(at).unwrap_or_default();
    if age < FLOOR {
        return None;
    }
    Some((age, marker(dir, owner).exists() || ask(dir, owner).is_ok()))
}

/// Where `cake serve ui` and the host loop keep the shop snapshots: `$XDG_STATE_HOME`, else
/// `$HOME/.local/state`, then `cake-serve/ui`. Not the default targets file's folder: a cake that
/// `cake watch` starts gets the watch's own targets file as `$CAKE_TARGETS`, which has no
/// snapshot beside it.
pub fn state_dir() -> Option<std::path::PathBuf> {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => std::path::PathBuf::from(s),
        None => std::path::PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?).join(".local/state"),
    };
    Some(state.join("cake-serve/ui"))
}

/// Leaves a marker for every owner with a snapshot when a verb that changes what GitHub shows
/// ends: a stand that was applied or pushed (`--all` included), a served slice, a landing, a
/// watch pass. Runs on drop, so every way out of the verb (an error included: a push that
/// failed half way may still have moved a branch) asks. Only owners that already have a
/// snapshot in [`state_dir`] are asked for; with none, as in CI, nothing is written.
pub struct AskOnExit(bool);

impl AskOnExit {
    /// `verb`: the verb after its aliases are resolved; `args`: every argument, the verb first.
    pub fn for_verb(verb: Option<&str>, args: &[String]) -> AskOnExit {
        let has = |f: &str| args.iter().any(|a| a == f);
        let asks = match verb {
            Some("stand") => has("--apply") || has("--push"),
            Some("land") => has("--apply"),
            Some("watch") => true,
            Some("serve") => args.get(1).map(String::as_str) == Some("pr") && !has("--dry-run"),
            _ => false,
        };
        AskOnExit(asks)
    }
}

impl Drop for AskOnExit {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        if let Some(dir) = state_dir() {
            ask_all(&dir);
        }
    }
}
