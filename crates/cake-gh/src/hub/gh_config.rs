//! `cake hub gh-config`: a gh config directory whose one job is to send gh's calls to the hub.
//!
//! gh 2.98 sends every request over a unix socket when its config sets `http_unix_socket`, so gh
//! run with `GH_CONFIG_DIR` at a directory whose `config.yml` names the hub's socket calls GitHub
//! through the hub. The directory holds no token and nothing copied from the user's own gh
//! config: the hub drops the caller's token and sets its own. Which callers use the directory is
//! their own setting; nothing here changes one.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_yaml::{Mapping, Value};

use super::{SPEND_PATH, private_dir};

/// The file gh reads its settings from, in `GH_CONFIG_DIR`.
pub const CONFIG: &str = "config.yml";

/// The setting that sends gh's requests over a unix socket.
pub const SOCKET_KEY: &str = "http_unix_socket";

/// gh keeps its sign-ins here; a directory that has one is a real gh config, not the hub's.
const HOSTS: &str = "hosts.yml";

/// Keys that hold a token, at any depth. The hub's gh config holds none.
const TOKEN_KEYS: [&str; 2] = ["oauth_token", "token"];

/// How long `--check` waits for the hub to take its request and answer.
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
}

impl Plan {
    /// Whether writing would change what gh does: the file is missing or names another socket.
    /// A file that already names this socket is left alone, comments and all.
    pub fn changes(&self) -> bool {
        self.was.as_deref() != Some(self.socket.as_str())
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
/// is not absolute or not UTF-8, a directory with gh sign-ins in it (`hosts.yml`), and a
/// `config.yml` that [`render`] cannot keep.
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
    let file = dir.join(CONFIG);
    let before = match std::fs::read_to_string(&file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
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
    })
}

/// Write what `plan` says, when it [changes](Plan::changes) anything: the directory is made 0700
/// (an existing one must be this user's and closed to others), and the file is written 0600 to a
/// temp file beside it and renamed over `config.yml`. Whether anything was written.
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
    let tmp = dir.join(format!(".{CONFIG}.cake-{}.tmp", std::process::id()));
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
    Ok(true)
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
        "ok: gh run with GH_CONFIG_DIR={} goes through {socket}, where a hub answers (GET {SPEND_PATH}: 200, JSON)",
        dir.display()
    ))
}

/// Whether a cake hub answers on `socket`: `GET /_cake/spend` must come back 200 with a JSON
/// body. The hub answers that path itself and never forwards it, so the probe costs no GitHub
/// call.
pub fn probe(socket: &Path, timeout: Duration) -> Result<()> {
    let mut s = UnixStream::connect(socket).map_err(|e| {
        anyhow!(
            "nothing answers there ({e}); is the hub running? (`cake hub proxy --socket {}`)",
            socket.display()
        )
    })?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let req = format!(
        "GET {SPEND_PATH} HTTP/1.1\r\nHost: api.github.com\r\nUser-Agent: cake-hub-gh-config-check\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).context("sending it the check")?;
    let head = read_head(&mut s).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            anyhow!("it took no answer within {} seconds", timeout.as_secs())
        }
        _ => anyhow!("reading its answer: {e}"),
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
    use std::os::unix::fs::PermissionsExt;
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
    fn apply_refuses_a_dir_open_to_others_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("gh");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = plan(&d, Path::new(SOCK)).unwrap();
        let e = format!("{:#}", apply(&p).unwrap_err());
        assert!(e.contains("open to group or others"), "{e}");
        assert!(!d.join(CONFIG).exists());
        assert_eq!(mode(&d), 0o755);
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
}
