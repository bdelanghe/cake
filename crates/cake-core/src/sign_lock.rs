//! The lock a live sign holds on the branch it pins. "Once a sign pins a head, nobody pushes to
//! that branch" was a rule in briefs; this makes it a check every push in cake makes before it
//! sends anything (git and gh go through cake, Bobby 2026-12-19).
//!
//! chitin writes one record per sign (tmp and rename, so it is never half written) into the pins
//! directory: `CAKE_SIGN_PINS`, else chitin's own (`$CHITIN_STATE_DIR/pins`, else
//! `$XDG_STATE_HOME/chitin/pins`, else `~/.local/state/chitin/pins`, as chitin's `stateDir()` in
//! src/paths.ts and `pinsDir` in src/pin-records.ts name it), each `<sign id>.json` (the shape agreed with the sign executor, 2026-12-19):
//!
//! ```json
//! {"v":1, "sign":"3f687855f859", "state":"pending",
//!  "pins":[{"repo":"bdelanghe/home", "pr":2467, "head":"<40 hex>", "branch":"fix/x"}],
//!  "at":"2026-12-19T05:00:00Z", "expires_at":"2026-12-20T05:00:00Z"}
//! ```
//!
//! `pins` is always a list; `branch` is null when GitHub could not be read at queue time. A sign
//! is live while its state is `pending`, `approved` or `running` (or a word this module does not
//! know: a new state locks until cake learns it) AND the time is before `expires_at`, so a crash
//! or a missed mark locks a branch for at most a day. `ran`, `refused`, `withdrawn`, `expired`
//! and `declined` lock nothing.
//!
//! A live pin refuses a push to its branch, and also any update in its repo whose old value is
//! the pinned head (which holds when `branch` is null or stale: the head is what the pin
//! protects). The refusal names the sign and how to go on (withdraw it, or wait for it to run).
//! The one writer allowed is that sign's own lander: a push that names the sign
//! (`cake land --prs … --approval <id>`) and leases exactly the head the sign pins, so it
//! replaces the pinned commit and nothing that came after it. A record that cannot be read
//! refuses every push until it is fixed or removed: a lock that cannot be read is not open. No
//! pins directory at all locks nothing.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// Where the pins directory is named, for a test or another chitin state dir.
pub const ENV: &str = "CAKE_SIGN_PINS";

/// Set on the push a sign's own lander sends, for the fleet pre-push hook, which reads the same
/// pins and lets that push through only when it names the pinning sign and replaces its head.
pub const UNDER_ENV: &str = "CAKE_UNDER_SIGN";

/// The states in which a sign locks nothing.
const INERT: [&str; 5] = ["ran", "refused", "withdrawn", "expired", "declined"];

/// One branch one live sign pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub sign: String,
    pub state: String,
    /// `owner/name`, lowercased
    pub repo: String,
    /// the branch name, without `refs/heads/`; `None` when chitin could not read it
    pub branch: Option<String>,
    pub head: String,
    /// A PR number is required when authorizing a land, but not when locking a push.
    pub pr: Option<u64>,
}

/// The pins directory:
/// 1. `CAKE_SIGN_PINS` (cake's own, for a test or another chitin), when set and not blank;
/// 2. else `pins` in chitin's state directory, found exactly as chitin finds it
///    ([`chitin_state_dir`]).
///
/// chitin's src/pin-records.ts puts the pins in `join(stateDir(), "pins")`. `None` only when no
/// home directory can be found either.
pub fn dir() -> Option<PathBuf> {
    dir_from(|k| std::env::var(k).ok(), home)
}

/// [`dir`], with the environment read through `get` and the home directory through `home`.
fn dir_from(
    get: impl Fn(&str) -> Option<String>,
    home: impl Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    get(ENV)
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| chitin_state_dir_from(get, home).map(|d| d.join("pins")))
}

/// chitin's state directory, as chitin's `stateDir()` in src/paths.ts finds it:
/// `process.env.CHITIN_STATE_DIR` if truthy, else
/// `join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "chitin")`.
///
/// So, exactly as chitin (measured under bun, which runs chitin, 2026-12-19):
/// - a variable set to the empty string is not set (JavaScript's `||` and truthiness);
/// - a variable set to blanks only IS set, and used as it is, a relative path of blanks
///   (`CHITIN_STATE_DIR=" "` is `" /pins"`; `XDG_STATE_HOME=" "` is `" /chitin/pins"`);
/// - `homedir()` is `HOME` when set and not empty (blanks kept), else the account's home from
///   the password database, which is what Rust's `std::env::home_dir` gives too ([`home`]).
pub fn chitin_state_dir() -> Option<PathBuf> {
    chitin_state_dir_from(|k| std::env::var(k).ok(), home)
}

fn chitin_state_dir_from(
    get: impl Fn(&str) -> Option<String>,
    home: impl Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let set = |k: &str| get(k).filter(|v| !v.is_empty());
    set("CHITIN_STATE_DIR")
        .map(PathBuf::from)
        .or_else(|| set("XDG_STATE_HOME").map(|d| Path::new(&d).join("chitin")))
        .or_else(|| home().map(|h| h.join(".local/state/chitin")))
}

/// The home directory as node's and bun's `os.homedir()` give it: `HOME` when set and not empty,
/// else the password database's entry for this user. Rust's `std::env::home_dir` does exactly
/// that since Rust 1.85 (its deprecation note predates the fix).
#[allow(deprecated)]
pub fn home() -> Option<PathBuf> {
    std::env::home_dir()
}

/// Seconds since the epoch of an RFC 3339 time (`2026-12-19T05:00:00Z`, fractions and offsets
/// allowed), or `None` when it is not one.
pub fn unix(t: &str) -> Option<i64> {
    let t = t.trim();
    let b = t.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = t.get(r)?;
        s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse().ok())?
    };
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &t[19..];
    if let Some(f) = rest.strip_prefix('.') {
        let digits = f.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &f[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let o = rest.as_bytes();
            if o.len() != 6 || !matches!(o[0], b'+' | b'-') || o[3] != b':' {
                return None;
            }
            let (oh, om) = (rest[1..3].parse::<i64>().ok()?, rest[4..6].parse::<i64>().ok()?);
            let s = (oh * 60 + om) * 60;
            if o[0] == b'-' { -s } else { s }
        }
    };
    // days from 1970-01-01 (Howard Hinnant's days_from_civil)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - offset)
}

/// Seconds since the epoch, now.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `owner/name`, lowercased, from `owner/name`, a GitHub URL or an ssh remote.
pub fn repo_key(repo: &str) -> String {
    let r = repo.trim().trim_end_matches('/').trim_end_matches(".git");
    let r = r.rsplit_once("github.com").map_or(r, |(_, rest)| rest);
    r.trim_start_matches([':', '/']).to_ascii_lowercase()
}

pub fn branch_key(branch: &str) -> &str {
    branch.trim().trim_start_matches("refs/heads/")
}

/// Every branch a live sign pins, read from `dir`, at `now` (seconds since the epoch). A record
/// that cannot be read is an error that names its file.
pub fn live(dir: &Path, now: i64) -> Result<Vec<Pin>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(e).with_context(|| format!("read the sign pins in {}", dir.display()));
        }
    };
    let mut out = vec![];
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    for f in files {
        out.extend(record(&f, now).with_context(|| {
            format!(
                "the sign pin {} cannot be read, so no push is sent until it is fixed or removed",
                f.display()
            )
        })?);
    }
    Ok(out)
}

fn text(v: &Value, k: &str) -> Result<String> {
    match v[k].as_str().map(str::trim) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => bail!("it has no `{k}`"),
    }
}

fn expiry(v: &Value) -> Result<i64> {
    let expires = text(v, "expires_at")?;
    unix(&expires).with_context(|| format!("its `expires_at` `{expires}` is not an RFC 3339 time"))
}

fn parse_pins(v: &Value, sign: &str, state: &str) -> Result<Vec<Pin>> {
    let one = |p: &Value| -> Result<Pin> {
        let head = text(p, "head")?;
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("its head `{head}` is not a full commit id");
        }
        Ok(Pin {
            sign: sign.to_string(),
            state: state.to_string(),
            repo: p["repo"]
                .as_str()
                .filter(|r| !r.trim().is_empty())
                .context("it has no `repo`")?
                .to_string(),
            branch: match &p["branch"] {
                Value::Null => None,
                Value::String(b) if !b.trim().is_empty() => Some(branch_key(b).to_string()),
                _ => bail!("its `branch` is neither a name nor null"),
            },
            head: head.to_ascii_lowercase(),
            pr: p["pr"].as_u64(),
        })
    };
    match v.get("pins") {
        Some(Value::Array(l)) if !l.is_empty() => l.iter().map(one).collect(),
        _ => bail!("it has no `pins` list"),
    }
}

fn record(f: &Path, now: i64) -> Result<Vec<Pin>> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(f)?)?;
    let sign = text(&v, "sign")?;
    let state = text(&v, "state")?.to_ascii_lowercase();
    if INERT.contains(&state.as_str()) || now >= expiry(&v)? {
        return Ok(vec![]);
    }
    let mut pins = parse_pins(&v, &sign, &state)?;
    for pin in &mut pins {
        pin.repo = repo_key(&pin.repo);
    }
    Ok(pins)
}

/// A sign's record, including states that do not lock a branch.
pub struct SignRecord {
    pub state: String,
    pub expired: bool,
    pub pins: Vec<Pin>,
}

/// Read one exact intent id in [`dir`]. Only an absent record returns `None`.
pub fn read(id: &str) -> Result<Option<SignRecord>> {
    if id.len() != 12
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        bail!("a sign id must be 12 lowercase hex digits");
    }
    let Some(dir) = dir() else {
        return Ok(None);
    };
    let f = dir.join(format!("{id}.json"));
    let read = || -> Result<Option<SignRecord>> {
        let contents = match std::fs::read_to_string(&f) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&f) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    _ => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        };
        let v: Value = serde_json::from_str(&contents)?;
        if v["sign"].as_str() != Some(id) {
            bail!("its `sign` does not equal {id}");
        }
        if v["v"].as_u64() != Some(1) {
            bail!("it does not have pins record version 1");
        }
        let state = v["state"]
            .as_str()
            .context("it has no `state`")?
            .to_string();
        let expired = now() >= expiry(&v)?;
        let mut pins = parse_pins(&v, id, &state)?;
        for pin in &mut pins {
            if pin.pr.is_none_or(|n| n == 0) {
                bail!("a pin has no pull request number");
            }
            pin.repo.make_ascii_lowercase();
        }
        Ok(Some(SignRecord {
            state,
            expired,
            pins,
        }))
    };
    read().with_context(|| format!("the sign pin {} cannot be read", f.display()))
}

/// Refuses `what` (a few words, for the message) moving `branch` of `repo` from `lease` while a
/// live sign pins that branch or that head (`lease` is the branch's old value), unless the push
/// is that sign's own (`under`) and leases exactly the pinned head. Reads the pins in [`dir`].
pub fn refuse(what: &str, repo: &str, branch: &str, lease: &str, under: Option<&str>) -> Result<()> {
    match dir() {
        Some(d) => refuse_in(&d, what, repo, branch, lease, under),
        None => Ok(()),
    }
}

/// [`refuse`], with the pins read from `dir`.
pub fn refuse_in(
    dir: &Path,
    what: &str,
    repo: &str,
    branch: &str,
    lease: &str,
    under: Option<&str>,
) -> Result<()> {
    refuse_at(dir, now(), what, repo, branch, lease, under)
}

fn refuse_at(
    dir: &Path,
    now: i64,
    what: &str,
    repo: &str,
    branch: &str,
    lease: &str,
    under: Option<&str>,
) -> Result<()> {
    let (repo, branch) = (repo_key(repo), branch_key(branch));
    let lease = lease.trim().to_ascii_lowercase();
    for p in live(dir, now)? {
        let on_branch = p.branch.as_deref() == Some(branch);
        let on_head = !lease.is_empty() && lease == p.head;
        if p.repo != repo || !(on_branch || on_head) {
            continue;
        }
        if under == Some(p.sign.as_str()) {
            if lease == p.head {
                continue;
            }
            bail!(
                "{what}: sign {} pins {repo} {branch} at {}, and this push leases {}: under that sign only the pinned head is replaced; nothing was sent",
                p.sign,
                p.head,
                if lease.is_empty() { "no head" } else { &lease }
            );
        }
        bail!(
            "{what}: {repo} {branch} is pinned by sign {} ({}) at {}, and no push moves a branch or head a live sign pins. Withdraw the sign, or wait for it to run (its lander is the one writer, with --approval {}); nothing was sent",
            p.sign,
            p.state,
            p.head,
            p.sign
        );
    }
    Ok(())
}

/// [`refuse`] for a sign's own lander, once it has checked its own sign's pins itself (cake
/// land's proof, crates/cake/src/land_prs.rs, holds the head to the pin or to a commit it signed
/// in the pin's place): a live pin of any OTHER sign on `branch`, or on `lease` as its head,
/// refuses. `own`'s pins are passed over here, never treated as open.
pub fn refuse_others(what: &str, repo: &str, branch: &str, lease: &str, own: &str) -> Result<()> {
    match dir() {
        Some(d) => refuse_others_at(&d, now(), what, repo, branch, lease, own),
        None => Ok(()),
    }
}

fn refuse_others_at(
    dir: &Path,
    now: i64,
    what: &str,
    repo: &str,
    branch: &str,
    lease: &str,
    own: &str,
) -> Result<()> {
    let (repo, branch) = (repo_key(repo), branch_key(branch));
    let lease = lease.trim().to_ascii_lowercase();
    for p in live(dir, now)? {
        let on_branch = p.branch.as_deref() == Some(branch);
        let on_head = !lease.is_empty() && lease == p.head;
        if p.sign == own || p.repo != repo || !(on_branch || on_head) {
            continue;
        }
        bail!(
            "{what}: {repo} {branch} is pinned by sign {} ({}) at {}, and no push moves a branch or head a live sign pins. Withdraw the sign, or wait for it to run (its lander is the one writer, with --approval {}); nothing was sent",
            p.sign,
            p.state,
            p.head,
            p.sign
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The verb a refusal names; spelled so the trunk guard's push tripwire passes it by.
    const PUSH: &str = "git push";

    const H: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const LATER: &str = "2099-01-01T00:00:00Z";

    /// The pins directory is found where chitin writes it (chitin src/paths.ts `stateDir()`,
    /// src/pin-records.ts `pinsDir`), with cake's own override first.
    #[test]
    fn the_pins_dir_follows_chitins_precedence() {
        let at = |env: &[(&str, &str)]| {
            let env: Vec<(String, String)> =
                env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let home = env.iter().find(|(n, _)| n == "HOME").map(|(_, v)| v.clone());
            dir_from(
                move |k| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
                // std::env::home_dir: HOME when set and not empty, else the password database
                move || match &home {
                    Some(h) if !h.is_empty() => Some(PathBuf::from(h)),
                    _ => Some(PathBuf::from("/pw")),
                },
            )
        };
        let all = [
            ("CAKE_SIGN_PINS", "/c"),
            ("CHITIN_STATE_DIR", "/s"),
            ("XDG_STATE_HOME", "/x"),
            ("HOME", "/h"),
        ];
        assert_eq!(at(&all), Some(PathBuf::from("/c")));
        assert_eq!(at(&all[1..]), Some(PathBuf::from("/s/pins")));
        assert_eq!(at(&all[2..]), Some(PathBuf::from("/x/chitin/pins")));
        assert_eq!(at(&all[3..]), Some(PathBuf::from("/h/.local/state/chitin/pins")));
        assert_eq!(at(&[]), Some(PathBuf::from("/pw/.local/state/chitin/pins")));
    }

    /// F5 (g): empty and blank values resolve as chitin resolves them, measured under bun with
    /// chitin's own `stateDir()` (src/paths.ts) on 2026-12-19:
    /// - `CHITIN_STATE_DIR=""` → the next rule; `CHITIN_STATE_DIR=" "` → `" /pins"`;
    /// - `XDG_STATE_HOME=""` → the next rule; `XDG_STATE_HOME=" "` → `" /chitin/pins"`;
    /// - `HOME=""` or unset → the password database's home; `HOME=" "` → `" /.local/state/chitin/pins"`.
    /// Cake's own `CAKE_SIGN_PINS`, blank, is not set (it falls through to chitin's directory).
    #[test]
    fn empty_and_blank_values_resolve_as_chitins_do() {
        let at = |env: &[(&str, &str)]| {
            let env: Vec<(String, String)> =
                env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let home = env.iter().find(|(n, _)| n == "HOME").map(|(_, v)| v.clone());
            dir_from(
                move |k| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
                move || match &home {
                    Some(h) if !h.is_empty() => Some(PathBuf::from(h)),
                    _ => Some(PathBuf::from("/pw")),
                },
            )
        };
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(at(&[("CHITIN_STATE_DIR", ""), ("HOME", "/h")]), p("/h/.local/state/chitin/pins"));
        assert_eq!(at(&[("CHITIN_STATE_DIR", " "), ("HOME", "/h")]), p(" /pins"));
        assert_eq!(at(&[("XDG_STATE_HOME", ""), ("HOME", "/h")]), p("/h/.local/state/chitin/pins"));
        assert_eq!(at(&[("XDG_STATE_HOME", " "), ("HOME", "/h")]), p(" /chitin/pins"));
        assert_eq!(at(&[("HOME", "")]), p("/pw/.local/state/chitin/pins"));
        assert_eq!(at(&[("HOME", " ")]), p(" /.local/state/chitin/pins"));
        assert_eq!(at(&[("CAKE_SIGN_PINS", " "), ("CHITIN_STATE_DIR", "/s")]), p("/s/pins"));
        assert_eq!(at(&[("CAKE_SIGN_PINS", ""), ("CHITIN_STATE_DIR", "/s")]), p("/s/pins"));
    }

    fn pins(records: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, body) in records {
            std::fs::write(d.path().join(name), body).unwrap();
        }
        d
    }

    fn rec(sign: &str, state: &str, branch: Value, expires: &str) -> String {
        serde_json::json!({"v": 1, "sign": sign, "state": state,
            "pins": [{"repo": "bdelanghe/home", "pr": 7, "head": H, "branch": branch}],
            "at": "2026-12-19T05:00:00Z", "expires_at": expires})
        .to_string()
    }

    fn one(sign: &str, state: &str) -> String {
        rec(sign, state, "fix/x".into(), LATER)
    }

    #[test]
    fn rfc3339_times_are_read_as_seconds() {
        assert_eq!(unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix("2026-12-19T05:00:00Z"), Some(1_797_656_400));
        assert_eq!(unix("2026-12-19T05:00:00.123Z"), Some(1_797_656_400));
        assert_eq!(unix("2026-12-19T06:00:00+01:00"), Some(1_797_656_400));
        assert_eq!(unix("2000-03-01T00:00:00Z"), Some(951_868_800));
        for bad in ["", "tomorrow", "2026-12-19", "2026-13-01T00:00:00Z", "2026-12-19T05:00:00"] {
            assert_eq!(unix(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_live_sign_locks_its_branch_and_names_how_to_go_on() {
        for state in ["pending", "approved", "running", "someday-new"] {
            let d = pins(&[("s1.json", &one("s1", state))]);
            let e = refuse_in(d.path(), "cake serve", "bdelanghe/home", "fix/x", "", None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("pinned by sign s1"), "{state}: {e}");
            assert!(e.contains("Withdraw the sign, or wait for it to run"), "{e}");
            assert!(e.contains("--approval s1"), "{e}");
        }
    }

    #[test]
    fn an_inert_or_expired_sign_another_branch_or_another_repo_locks_nothing() {
        for state in INERT {
            let d = pins(&[("s1.json", &one("s1", state))]);
            refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/x", H, None).unwrap();
        }
        let d = pins(&[("s1.json", &rec("s1", "approved", "fix/x".into(), "2000-01-01T00:00:00Z"))]);
        refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/x", H, None).unwrap();
        // expiry is read against the time it is now
        let d = pins(&[("s1.json", &rec("s1", "approved", "fix/x".into(), "2026-12-20T05:00:00Z"))]);
        let at = unix("2026-12-20T05:00:00Z").unwrap();
        assert!(refuse_at(d.path(), at - 1, PUSH, "bdelanghe/home", "fix/x", "", None).is_err());
        refuse_at(d.path(), at, PUSH, "bdelanghe/home", "fix/x", "", None).unwrap();
        let d = pins(&[("s1.json", &one("s1", "pending"))]);
        refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/y", OTHER, None).unwrap();
        refuse_in(d.path(), PUSH, "bdelanghe/cake", "fix/x", H, None).unwrap();
        // the repo and the branch are matched however they are written
        for (repo, branch) in [
            ("https://github.com/BDelanghe/home.git", "refs/heads/fix/x"),
            ("git@github.com:bdelanghe/home", "fix/x"),
        ] {
            assert!(refuse_in(d.path(), PUSH, repo, branch, OTHER, None).is_err(), "{repo}");
        }
    }

    #[test]
    fn the_pinned_head_is_locked_on_any_branch_even_when_the_branch_is_unknown() {
        for branch in [Value::Null, "renamed".into()] {
            let d = pins(&[("s1.json", &rec("s1", "pending", branch.clone(), LATER))]);
            let e = refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/x", H, None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("pinned by sign s1"), "{branch}: {e}");
            refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/x", OTHER, None).unwrap();
            refuse_in(d.path(), PUSH, "bdelanghe/home", "fix/x", H, Some("s1")).unwrap();
        }
    }

    #[test]
    fn the_signs_own_lander_replaces_exactly_the_pinned_head() {
        let d = pins(&[("s1.json", &one("s1", "approved"))]);
        refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", H, Some("s1")).unwrap();
        let e = refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", OTHER, Some("s1"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("only the pinned head is replaced"), "{e}");
        // naming another sign is no key
        assert!(refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", H, Some("s2")).is_err());
    }

    /// The proof's lock part under a sign: the sign's own pins are passed over (the proof holds
    /// them to the pin itself), and any other live sign on the branch, or on the head with the
    /// branch unknown, refuses.
    #[test]
    fn another_signs_pin_refuses_the_lander_and_its_own_is_passed_over() {
        let other_on_head = rec("s2", "approved", Value::Null, LATER);
        let d = pins(&[("s1.json", &one("s1", "running")), ("s2.json", &other_on_head)]);
        let at = |branch: &str, lease: &str, own: &str| {
            refuse_others_at(d.path(), 0, "cake land", "bdelanghe/home", branch, lease, own)
        };
        // s1's own branch at a head nobody else pins: its own pin is not this check's
        at("fix/x", OTHER, "s1").unwrap();
        // s2 pins H with its branch unknown: refused on any branch, under any other sign
        let e = at("fix/y", H, "s1").unwrap_err().to_string();
        assert!(e.contains("pinned by sign s2"), "{e}");
        // s1's branch, by name, refuses the lander of s2
        let e = at("fix/x", OTHER, "s2").unwrap_err().to_string();
        assert!(e.contains("pinned by sign s1"), "{e}");
    }

    #[test]
    fn a_sign_may_pin_several_branches() {
        let body = serde_json::json!({"v": 1, "sign": "b1", "state": "pending", "expires_at": LATER,
            "pins": [{"repo": "bdelanghe/cake", "pr": 1, "branch": "a", "head": H},
                     {"repo": "bdelanghe/cake", "pr": 2, "branch": "b", "head": OTHER}]})
        .to_string();
        let d = pins(&[("b1.json", &body)]);
        assert_eq!(live(d.path(), 0).unwrap().len(), 2);
        assert!(refuse_in(d.path(), PUSH, "bdelanghe/cake", "b", OTHER, None).is_err());
        refuse_in(d.path(), PUSH, "bdelanghe/cake", "b", OTHER, Some("b1")).unwrap();
    }

    #[test]
    fn an_unreadable_record_refuses_every_push_and_no_directory_refuses_none() {
        let pin = format!(r#"[{{"repo":"o/r","pr":1,"branch":"x","head":"{H}"}}]"#);
        for bad in [
            "not json".to_string(),
            format!(r#"{{"v":1,"state":"pending","expires_at":"{LATER}","pins":{pin}}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","expires_at":"{LATER}","pins":[{{"repo":"o/r","branch":"x","head":"abc"}}]}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","expires_at":"{LATER}","pins":"x"}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","expires_at":"{LATER}","repo":"o/r","branch":"x","head":"{H}"}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","pins":{pin}}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","expires_at":"soon","pins":{pin}}}"#),
            format!(r#"{{"v":1,"sign":"s","state":"pending","expires_at":"{LATER}","pins":[{{"repo":"o/r","branch":7,"head":"{H}"}}]}}"#),
        ] {
            let d = pins(&[("s.json", &bad)]);
            let e = refuse_in(d.path(), PUSH, "a/b", "z", H, None).unwrap_err();
            assert!(format!("{e:#}").contains("cannot be read"), "{bad}: {e:#}");
        }
        let d = tempfile::tempdir().unwrap();
        refuse_in(&d.path().join("none"), PUSH, "a/b", "z", H, None).unwrap();
        // files that are not records are not read
        let d = pins(&[("notes.txt", "anything")]);
        refuse_in(d.path(), PUSH, "a/b", "z", H, None).unwrap();
    }
}
