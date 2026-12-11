//! `cake hub gh-config`: a gh config directory whose one job is to send gh's calls to the hub.
//!
//! gh 2.98 sends every request over a unix socket when its config sets `http_unix_socket`, so gh
//! run with `GH_CONFIG_DIR` at a directory whose `config.yml` names the hub's socket calls GitHub
//! through the hub. The directory holds no token and nothing copied from the user's own gh
//! config: the hub drops the caller's token and sets its own. Which callers use the directory is
//! their own setting; nothing here changes one.

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_yaml::{Mapping, Value};

use super::{SPEND_PATH, check_private_dir, my_uid, private_dir};

/// The file gh reads its settings from, in `GH_CONFIG_DIR`.
pub const CONFIG: &str = "config.yml";

/// The setting that sends gh's requests over a unix socket.
pub const SOCKET_KEY: &str = "http_unix_socket";

/// gh keeps its sign-ins here; a directory that has one is a real gh config, not the hub's.
const HOSTS: &str = "hosts.yml";

/// Keys that hold a token, at any depth. The hub's gh config holds none.
const TOKEN_KEYS: [&str; 2] = ["oauth_token", "token"];

/// How long `--check` waits, in all, for the hub to take the connection and the request and to
/// answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// The most of an answer's head `--check` reads.
const MAX_HEAD: usize = 64 * 1024;

/// What `--apply` would write: `config.yml` in the directory, with the socket set and every other
/// key the file already had kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// `<dir>/config.yml`
    pub file: PathBuf,
    /// the socket the file is to name
    pub socket: String,
    /// the whole file as it would be written
    pub text: String,
    /// whether there is a file now
    pub exists: bool,
    /// the other top-level keys of the file there now, kept as they are
    pub kept: Vec<String>,
    /// the socket the file names now, if it names one
    pub was: Option<String>,
    /// whether the file there now is something other than this user's own plain file, closed to
    /// group and others (0600 or tighter): a link, another user's, or open; writing replaces it
    pub loose: bool,
}

impl Plan {
    /// Whether there is anything to write: the file is missing, names another socket, or is
    /// [loose](Plan::loose). A private file that already names this socket is left alone,
    /// comments and all.
    pub fn changes(&self) -> bool {
        self.loose || self.was.as_deref() != Some(self.socket.as_str())
    }
}

/// The file's text with [`SOCKET_KEY`] set to `socket`, from `existing` (none: no file yet). An
/// existing file must be a YAML mapping (or empty) and hold no token; its other keys are kept in
/// their order (YAML comments are not: the text is written anew). Also the other top-level keys
/// it kept, and the socket it named before.
pub fn render(existing: Option<&str>, socket: &str) -> Result<(String, Vec<String>, Option<String>)> {
    let mut map = match existing {
        None => Mapping::new(),
        Some(t) if t.trim().is_empty() => Mapping::new(),
        Some(t) => match serde_yaml::from_str::<Value>(t).context("it is not YAML")? {
            Value::Null => Mapping::new(),
            Value::Mapping(m) => m,
            _ => bail!("it is not a YAML mapping of settings"),
        },
    };
    if mapping_holds_token(&map) {
        bail!(
            "it holds a token (an `oauth_token` or `token` key); the hub's gh config holds none, so give the hub a directory of its own"
        );
    }
    let was = map.get(SOCKET_KEY).and_then(Value::as_str).map(str::to_string);
    let kept = map
        .iter()
        .filter_map(|(k, _)| k.as_str())
        .filter(|k| *k != SOCKET_KEY)
        .map(str::to_string)
        .collect();
    map.insert(Value::String(SOCKET_KEY.into()), Value::String(socket.into()));
    let text = serde_yaml::to_string(&Value::Mapping(map)).context("writing the settings as YAML")?;
    Ok((text, kept, was))
}

fn is_token_key(k: &Value) -> bool {
    k.as_str().is_some_and(|k| TOKEN_KEYS.contains(&k))
}

fn mapping_holds_token(m: &Mapping) -> bool {
    m.iter().any(|(k, v)| is_token_key(k) || holds_token(v))
}

fn holds_token(v: &Value) -> bool {
    match v {
        Value::Mapping(m) => mapping_holds_token(m),
        Value::Sequence(s) => s.iter().any(holds_token),
        Value::Tagged(t) => holds_token(&t.value),
        _ => false,
    }
}

/// What writing `dir`'s config to name `socket` would do. Reads only. Refuses a socket path that
/// is not absolute or not UTF-8, a directory with gh sign-ins in it (`hosts.yml`), an existing
/// directory that [`apply`] would refuse (another user's, or open to group or others), and a
/// `config.yml` that [`render`] cannot keep. So a dry run refuses what `--apply` would, and a file
/// that already names the socket is checked too.
pub fn plan(dir: &Path, socket: &Path) -> Result<Plan> {
    let Some(s) = socket.to_str() else {
        bail!("the socket path {} is not UTF-8, so gh's config cannot name it", socket.display());
    };
    if !socket.is_absolute() {
        bail!("the socket path {s} is not absolute; gh would look for it from wherever it runs");
    }
    if std::fs::symlink_metadata(dir.join(HOSTS)).is_ok() {
        bail!(
            "{} holds {HOSTS}: it is a gh config with sign-ins (your own?), and the hub's gh config holds no token. Give the hub a directory of its own; nothing was written",
            dir.display()
        );
    }
    match std::fs::metadata(dir) {
        Ok(_) => check_private_dir(dir)
            .with_context(|| format!("not touching {}; nothing was written", dir.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    }
    let file = dir.join(CONFIG);
    let before = match std::fs::read_to_string(&file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let loose = match std::fs::symlink_metadata(&file) {
        Ok(m) => !m.file_type().is_file() || m.uid() != my_uid() || m.mode() & 0o077 != 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let (text, kept, was) =
        render(before.as_deref(), s).with_context(|| format!("not touching {}", file.display()))?;
    Ok(Plan {
        file,
        socket: s.to_string(),
        text,
        exists: before.is_some(),
        kept,
        was,
        loose,
    })
}

/// Write what `plan` says, when it [changes](Plan::changes) anything: the directory is made 0700
/// (an existing one must be this user's and closed to others), and the file is written 0600 to a
/// temp file beside it and renamed over `config.yml`, and the directory is synced so the rename
/// lasts. Temp files a run that died left behind are cleared first. Whether anything was written.
pub fn apply(plan: &Plan) -> Result<bool> {
    if !plan.changes() {
        return Ok(false);
    }
    let dir = plan
        .file
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("{} is in no directory", plan.file.display()))?;
    private_dir(dir).with_context(|| format!("making {}", dir.display()))?;
    clear_stale_temps(dir);
    let tmp = dir.join(format!("{TMP_PREFIX}{}{TMP_SUFFIX}", std::process::id()));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing {}", tmp.display()));
        }
        _ => {}
    }
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(plan.text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &plan.file)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", plan.file.display()));
    }
    // the rename lives in the directory: synced, it survives a crash
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {} after writing {CONFIG}", dir.display()))?;
    Ok(true)
}

/// Temp files [`apply`] writes beside `config.yml`: `.config.yml.cake-<pid>.tmp`.
const TMP_PREFIX: &str = ".config.yml.cake-";
const TMP_SUFFIX: &str = ".tmp";

/// A temp file this old was left by a run that died between writing and renaming it; a live run
/// renames its own within moments, so one younger is left to it.
const STALE_TEMP: Duration = Duration::from_secs(60);

/// Remove temp files earlier runs left in `dir` (plain files of this user's older than
/// [`STALE_TEMP`]). Best effort: what cannot be read or removed stays.
fn clear_stale_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = name.strip_prefix(TMP_PREFIX).and_then(|r| r.strip_suffix(TMP_SUFFIX)) else {
            continue;
        };
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        let old = m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= STALE_TEMP);
        if m.file_type().is_file() && m.uid() == my_uid() && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The socket `dir`'s `config.yml` sends gh to, and whether a hub answers there: one line saying
/// so, or why not.
pub fn check(dir: &Path, timeout: Duration) -> Result<String> {
    let file = dir.join(CONFIG);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "{} has no {CONFIG}, so gh run with it goes straight to GitHub (`cake hub gh-config --dir {} --apply` writes it)",
            dir.display(),
            dir.display()
        ),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let socket = if text.trim().is_empty() {
        None
    } else {
        match serde_yaml::from_str::<Value>(&text) {
            Ok(Value::Mapping(m)) => m.get(SOCKET_KEY).and_then(Value::as_str).map(str::to_string),
            Ok(Value::Null) => None,
            Ok(_) => bail!("{} is not a YAML mapping of settings", file.display()),
            Err(e) => bail!("{} is not YAML: {e}", file.display()),
        }
    };
    let Some(socket) = socket else {
        bail!("{} sets no {SOCKET_KEY}, so gh run with it goes straight to GitHub", file.display());
    };
    probe(Path::new(&socket), timeout).with_context(|| format!("{} sends gh to {socket}", file.display()))?;
    Ok(format!(
        "ok: gh run with GH_CONFIG_DIR={} goes through {socket}, where something answers like a cake hub (GET {SPEND_PATH}: 200, JSON); that is all this checks, not which hub it is or whose",
        dir.display()
    ))
}

/// Whether something answers on `socket` like a cake hub: `GET /_cake/spend` must come back 200
/// with a JSON body. The hub answers that path itself and never forwards it, so the probe costs
/// no GitHub call. It proves no more than that answer: any local server that gave it would pass.
/// Connecting, sending and reading the answer's head all fit in one `timeout`.
pub fn probe(socket: &Path, timeout: Duration) -> Result<()> {
    let until = Instant::now() + timeout;
    let late = |e: &std::io::Error| {
        matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    };
    let s = connect_by(socket, until).map_err(|e| {
        if late(&e) {
            anyhow!("it took no connection within {timeout:?}: a wedged hub, or not a hub")
        } else {
            anyhow!(
                "nothing answers there ({e}); is the hub running? (`cake hub proxy --socket {}`)",
                socket.display()
            )
        }
    })?;
    let req = format!(
        "GET {SPEND_PATH} HTTP/1.1\r\nHost: api.github.com\r\nUser-Agent: cake-hub-gh-config-check\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    let mut by = ByDeadline { s: &s, until };
    by.write_all(req.as_bytes()).map_err(|e| {
        if late(&e) {
            anyhow!("it took no request within {timeout:?}")
        } else {
            anyhow!("sending it the check: {e}")
        }
    })?;
    let head = read_head(&mut by).map_err(|e| {
        if late(&e) {
            anyhow!("it gave no answer within {timeout:?}")
        } else {
            anyhow!("reading its answer: {e}")
        }
    })?;
    let status = head.lines().next().unwrap_or("").trim().to_string();
    let mut words = status.split_whitespace();
    if !words.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
        bail!("what answers there does not speak HTTP/1.1 (it said {status:?}), so it is not a cake hub");
    }
    if words.next() != Some("200") {
        bail!("it answers GET {SPEND_PATH} with {status:?}, not 200, so it is not a cake hub (or an older one)");
    }
    let json = head.lines().skip(1).any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("content-type") && v.trim().to_ascii_lowercase().starts_with("application/json")
        })
    });
    if !json {
        bail!("it answers GET {SPEND_PATH} with something other than JSON, so it is not a cake hub");
    }
    Ok(())
}

/// Connect to `socket`, giving up at `until`. std's connect has no timeout and can block (on
/// Linux, a listener whose queue is full), so it runs on a thread of its own; one that gives up
/// leaves that thread to end when the connect does.
fn connect_by(socket: &Path, until: Instant) -> std::io::Result<UnixStream> {
    let (tx, rx) = std::sync::mpsc::channel();
    let p = socket.to_path_buf();
    std::thread::Builder::new()
        .name("cake-hub-check-connect".into())
        .spawn(move || {
            let _ = tx.send(UnixStream::connect(p));
        })?;
    rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// A socket read from and written to against one deadline: each call waits at most what is left
/// of it, so an answer that trickles in cannot stretch the check.
struct ByDeadline<'a> {
    s: &'a UnixStream,
    until: Instant,
}

impl ByDeadline<'_> {
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for ByDeadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.s.set_read_timeout(Some(self.left()?))?;
        let mut s = self.s;
        s.read(buf)
    }
}

impl Write for ByDeadline<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.s.set_write_timeout(Some(self.left()?))?;
        let mut s = self.s;
        s.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An answer's head: what comes before the first blank line (or all of it, when the other end
/// closes first), at most [`MAX_HEAD`] bytes.
fn read_head(s: &mut impl Read) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.truncate(i);
            break;
        }
        if buf.len() > MAX_HEAD {
            break;
        }
        match s.read(&mut chunk)? {
            0 => break,
            n => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    const SOCK: &str = "/st/cake-hub/github.sock";
    const SOCK_KEY_LINE: &str = "http_unix_socket: /st/cake-hub/github.sock";

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_new_config_holds_the_socket_and_nothing_else() {
        let (text, kept, was) = render(None, SOCK).unwrap();
        assert_eq!(text, format!("{SOCK_KEY_LINE}\n"));
        assert!(kept.is_empty() && was.is_none());
        let (blank, _, _) = render(Some("  \n"), SOCK).unwrap();
        assert_eq!(blank, text, "an empty file is a new one");
    }

    #[test]
    fn other_keys_are_kept_in_order_and_an_old_socket_is_replaced() {
        let old = "git_protocol: ssh\nhttp_unix_socket: /old/github.sock\neditor: vim\naliases:\n  co: pr checkout\n";
        let (text, kept, was) = render(Some(old), SOCK).unwrap();
        assert_eq!(kept, ["git_protocol", "editor", "aliases"]);
        assert_eq!(was.as_deref(), Some("/old/github.sock"));
        let Value::Mapping(m) = serde_yaml::from_str::<Value>(&text).unwrap() else {
            panic!("{text}")
        };
        let keys: Vec<&str> = m.iter().filter_map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["git_protocol", "http_unix_socket", "editor", "aliases"], "{text}");
        assert_eq!(m.get(SOCKET_KEY).and_then(Value::as_str), Some(SOCK));
        assert_eq!(m.get("editor").and_then(Value::as_str), Some("vim"));
        assert_eq!(
            m.get("aliases").and_then(|a| a.get("co")).and_then(Value::as_str),
            Some("pr checkout")
        );
    }

    #[test]
    fn a_file_that_is_not_settings_or_holds_a_token_is_refused() {
        let e = render(Some("- a\n- b\n"), SOCK).unwrap_err().to_string();
        assert!(e.contains("not a YAML mapping"), "{e}");
        assert!(render(Some("a: [unclosed\n"), SOCK).is_err(), "not YAML");
        let e = render(Some("hosts:\n  github.com:\n    oauth_token: gho_x\n"), SOCK)
            .unwrap_err()
            .to_string();
        assert!(e.contains("holds a token"), "{e}");
        assert!(render(Some("token: x\n"), SOCK).is_err());
        assert!(render(Some("hosts:\n  github.com:\n    user: me\n"), SOCK).is_ok(), "a host without a token");
    }

    #[test]
    fn the_plan_reads_only_and_refuses_a_relative_socket_and_a_signed_in_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("gh");
        let p = plan(&d, Path::new(SOCK)).unwrap();
        assert!(!p.exists && p.changes());
        assert_eq!(p.file, d.join(CONFIG));
        assert!(!d.exists(), "a plan makes nothing");

        let e = plan(&d, Path::new("github.sock")).unwrap_err().to_string();
        assert!(e.contains("not absolute"), "{e}");

        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join(HOSTS), "github.com:\n  user: me\n").unwrap();
        let e = plan(&d, Path::new(SOCK)).unwrap_err().to_string();
        assert!(e.contains("holds hosts.yml"), "{e}");
    }

    #[test]
    fn apply_writes_0600_in_a_0700_dir_and_leaves_a_file_already_so_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("a/gh");
        let p = plan(&d, Path::new(SOCK)).unwrap();
        assert!(apply(&p).unwrap());
        assert_eq!(std::fs::read_to_string(d.join(CONFIG)).unwrap(), format!("{SOCK_KEY_LINE}\n"));
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&d.join(CONFIG)), 0o600);
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from(CONFIG)], "no temp file left");

        // already so: nothing written, the comment stays
        let commented = format!("# mine\n{SOCK_KEY_LINE}\n");
        std::fs::write(d.join(CONFIG), &commented).unwrap();
        std::fs::set_permissions(d.join(CONFIG), std::fs::Permissions::from_mode(0o600)).unwrap();
        let again = plan(&d, Path::new(SOCK)).unwrap();
        assert!(!again.changes());
        assert!(!apply(&again).unwrap());
        assert_eq!(std::fs::read_to_string(d.join(CONFIG)).unwrap(), commented);

        // another socket: rewritten, other keys kept, an open mode tightened by the new file
        std::fs::write(d.join(CONFIG), "editor: vim\nhttp_unix_socket: /old.sock\n").unwrap();
        std::fs::set_permissions(d.join(CONFIG), std::fs::Permissions::from_mode(0o644)).unwrap();
        let moved = plan(&d, Path::new(SOCK)).unwrap();
        assert_eq!(moved.was.as_deref(), Some("/old.sock"));
        assert!(apply(&moved).unwrap());
        assert_eq!(
            std::fs::read_to_string(d.join(CONFIG)).unwrap(),
            format!("editor: vim\n{SOCK_KEY_LINE}\n")
        );
        assert_eq!(mode(&d.join(CONFIG)), 0o600);
    }

    #[test]
    fn apply_clears_a_temp_file_a_dead_run_left_and_leaves_a_fresh_one_to_its_run() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("gh");
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        let stale = d.join(format!("{TMP_PREFIX}1{TMP_SUFFIX}"));
        let fresh = d.join(format!("{TMP_PREFIX}2{TMP_SUFFIX}"));
        let other = d.join(format!("{TMP_PREFIX}x{TMP_SUFFIX}"));
        for f in [&stale, &fresh, &other] {
            std::fs::write(f, "half").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - 2 * STALE_TEMP;
        for f in [&stale, &other] {
            std::fs::File::options().write(true).open(f).unwrap().set_modified(long_ago).unwrap();
        }
        assert!(apply(&plan(&d, Path::new(SOCK)).unwrap()).unwrap());
        assert!(!stale.exists(), "left by a run that died: cleared");
        assert!(fresh.exists(), "maybe a run still writing: left to it");
        assert!(other.exists(), "not a name apply writes: not ours to clear");
        assert_eq!(std::fs::read_to_string(d.join(CONFIG)).unwrap(), format!("{SOCK_KEY_LINE}\n"));
    }

    #[test]
    fn the_plan_refuses_a_dir_open_to_others_as_apply_would_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("gh");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = format!("{:#}", plan(&d, Path::new(SOCK)).unwrap_err());
        assert!(e.contains("open to group or others") && e.contains("nothing was written"), "{e}");
        assert!(!d.join(CONFIG).exists());
        assert_eq!(mode(&d), 0o755);

        // a file that already names the socket is no way around it
        std::fs::write(d.join(CONFIG), format!("{SOCK_KEY_LINE}\n")).unwrap();
        let e = format!("{:#}", plan(&d, Path::new(SOCK)).unwrap_err());
        assert!(e.contains("open to group or others"), "{e}");

        // and a plan made while the dir was still private is refused by apply all the same
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_file(d.join(CONFIG)).unwrap();
        let p = plan(&d, Path::new(SOCK)).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = format!("{:#}", apply(&p).unwrap_err());
        assert!(e.contains("open to group or others"), "{e}");
        assert!(!d.join(CONFIG).exists());
    }

    #[test]
    fn a_file_that_names_the_socket_but_is_open_to_others_or_a_link_is_rewritten_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("gh");
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        let f = d.join(CONFIG);
        std::fs::write(&f, format!("{SOCK_KEY_LINE}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let p = plan(&d, Path::new(SOCK)).unwrap();
        assert!(p.loose && p.changes(), "{p:?}");
        assert_eq!(p.was.as_deref(), Some(SOCK));
        assert!(apply(&p).unwrap());
        assert_eq!(mode(&f), 0o600);
        assert!(!plan(&d, Path::new(SOCK)).unwrap().changes(), "now private and so: left alone");

        // a link to a file elsewhere: replaced by a file of its own, the target untouched
        let elsewhere = tmp.path().join("elsewhere.yml");
        std::fs::write(&elsewhere, format!("{SOCK_KEY_LINE}\n")).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &f).unwrap();
        let p = plan(&d, Path::new(SOCK)).unwrap();
        assert!(p.loose && p.changes(), "{p:?}");
        assert!(apply(&p).unwrap());
        assert!(std::fs::symlink_metadata(&f).unwrap().file_type().is_file());
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), format!("{SOCK_KEY_LINE}\n"));
    }

    /// A one-call server on `socket` that answers `answer` and hands back what it was sent.
    fn answering(socket: &Path, answer: &'static str) -> std::thread::JoinHandle<String> {
        let l = UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let head = read_head(&mut s).unwrap();
            s.write_all(answer.as_bytes()).unwrap();
            head
        })
    }

    fn config_at(socket: &Path) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(CONFIG), format!("{SOCKET_KEY}: {}\n", socket.display())).unwrap();
        d
    }

    #[test]
    fn check_says_ok_only_when_a_hub_answers_its_spend_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("h.sock");
        let d = config_at(&sock);
        let server = answering(
            &sock,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 3\r\n\r\n{}\n",
        );
        let line = check(d.path(), CHECK_TIMEOUT).unwrap();
        assert!(line.starts_with("ok: "), "{line}");
        assert!(line.contains(&sock.display().to_string()), "{line}");
        let sent = server.join().unwrap();
        assert!(sent.starts_with("GET /_cake/spend HTTP/1.1\r\n"), "{sent}");
        assert!(!sent.to_ascii_lowercase().contains("authorization"), "the check sends no token: {sent}");
    }

    #[test]
    fn check_says_why_not_for_each_way_it_can_be_off() {
        let tmp = tempfile::tempdir().unwrap();
        // no config
        let e = check(tmp.path(), CHECK_TIMEOUT).unwrap_err().to_string();
        assert!(e.contains("has no config.yml"), "{e}");
        // a config without the key
        std::fs::write(tmp.path().join(CONFIG), "editor: vim\n").unwrap();
        let e = check(tmp.path(), CHECK_TIMEOUT).unwrap_err().to_string();
        assert!(e.contains("sets no http_unix_socket"), "{e}");
        // nothing listening
        let gone = config_at(&tmp.path().join("gone.sock"));
        let e = format!("{:#}", check(gone.path(), CHECK_TIMEOUT).unwrap_err());
        assert!(e.contains("nothing answers there"), "{e}");
        // something else listening
        let other = tmp.path().join("other.sock");
        let d = config_at(&other);
        let server = answering(&other, "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
        let e = format!("{:#}", check(d.path(), CHECK_TIMEOUT).unwrap_err());
        assert!(e.contains("not 200"), "{e}");
        server.join().unwrap();
        let plain = tmp.path().join("plain.sock");
        let d = config_at(&plain);
        let server = answering(&plain, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\r\n<p>hi");
        let e = format!("{:#}", check(d.path(), CHECK_TIMEOUT).unwrap_err());
        assert!(e.contains("other than JSON"), "{e}");
        server.join().unwrap();
    }

    #[test]
    fn the_ok_line_says_it_checks_only_that_the_path_answers_like_a_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("h.sock");
        let d = config_at(&sock);
        let server = answering(&sock, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{}");
        let line = check(d.path(), CHECK_TIMEOUT).unwrap();
        assert!(line.contains("answers like a cake hub") && line.contains("not which hub it is or whose"), "{line}");
        server.join().unwrap();
    }

    #[test]
    fn check_gives_up_on_an_answer_that_trickles_in_at_one_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("slow.sock");
        let d = config_at(&sock);
        let l = UnixListener::bind(&sock).unwrap();
        // a byte every 50ms, never a whole head: each read alone is quick, the answer never done
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = read_head(&mut s);
            for _ in 0..200 {
                if s.write_all(b"H").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = Instant::now();
        let e = format!("{:#}", check(d.path(), Duration::from_millis(400)).unwrap_err());
        assert!(e.contains("gave no answer within 400ms"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        server.join().unwrap();
    }

    /// Linux blocks a connect to a listener whose queue is full; the check gives up on it.
    #[cfg(target_os = "linux")]
    #[test]
    fn check_gives_up_on_a_socket_that_takes_no_connection() {
        use std::os::fd::AsRawFd;
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("full.sock");
        let l = UnixListener::bind(&sock).unwrap();
        // a queue of none, then filled: the next connect blocks
        // SAFETY: listen() again on a socket this test owns, only to shrink its queue
        assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 0) }, 0);
        let mut queued = Vec::new();
        // a full second for each, so a slow runner does not end the fill early; only the last one waits it out
        while let Ok(s) = connect_by(&sock, Instant::now() + Duration::from_secs(1)) {
            queued.push(s);
            assert!(queued.len() < 16, "the queue never filled");
        }
        let d = config_at(&sock);
        let started = Instant::now();
        let e = format!("{:#}", check(d.path(), Duration::from_millis(300)).unwrap_err());
        assert!(e.contains("took no connection within 300ms"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        drop(l);
    }
}
