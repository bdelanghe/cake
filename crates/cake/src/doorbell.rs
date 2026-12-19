//! The CI doorbell: `cake land` waits for an event on the head it pinned, not on a clock.
//!
//! hooks-edge (bdelanghe/home `programs/hooks-edge/pull.ts`, `Doorbell`) serves a unix socket,
//! `~/.local/state/hooks-edge/ci.sock` (0600: this user's processes only). A client sends one line,
//! `{"repo":"<owner/repo>","sha":"<40 hex>"}`; the edge answers `{"ok":true}` and then writes one
//! typed, content-free line per CI event on that head (a workflow run or check suite requested,
//! started or completed). The line is a doorbell, never a verdict: on each one the land reads the
//! head's check runs from GitHub again and judges them as before.
//!
//! Subscribe BEFORE the first read: an event between the read and the subscription would be lost.
//! With no doorbell (hooks-edge not running here, another host), or when it hangs up, the wait
//! falls back to reading every 20 seconds and says so once.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// hooks-edge's socket under `home` (the account's, from the password database: never `$HOME`).
/// A `test-signers` build may name another (`CAKE_CI_DOORBELL`), and has none under
/// `CAKE_LAND_POLL_MS` unless named, so a test never waits on a real edge; the packaged build
/// reads neither.
pub fn path(home: &std::path::Path) -> Option<PathBuf> {
    if let Some(p) = crate::test_env("CAKE_CI_DOORBELL") {
        return Some(PathBuf::from(p));
    }
    if crate::test_env("CAKE_LAND_POLL_MS").is_some() {
        return None;
    }
    Some(home.join(".local/state/hooks-edge/ci.sock"))
}

pub struct Doorbell {
    r: BufReader<UnixStream>,
    line: String,
}

impl Doorbell {
    /// Subscribe to `repo`'s head `sha`; `Err` says why there is no doorbell.
    pub fn subscribe(path: &std::path::Path, repo: &str, sha: &str) -> Result<Doorbell, String> {
        let mut s = UnixStream::connect(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ask = serde_json::json!({ "repo": repo, "sha": sha }).to_string() + "\n";
        s.write_all(ask.as_bytes())
            .map_err(|e| format!("subscribe: {e}"))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| format!("subscribe: {e}"))?;
        let mut d = Doorbell {
            r: BufReader::new(s),
            line: String::new(),
        };
        match d.next(Duration::from_secs(10)) {
            Some(l)
                if serde_json::from_str::<serde_json::Value>(&l)
                    .is_ok_and(|v| v["ok"] == serde_json::Value::Bool(true)) =>
            {
                Ok(d)
            }
            Some(l) => Err(format!("refused: {}", l.trim())),
            None => Err("no answer to the subscription".to_string()),
        }
    }

    /// The next whole line within `wait`, or `None` (nothing came, or the edge hung up: see
    /// [`Doorbell::open`]).
    fn next(&mut self, wait: Duration) -> Option<String> {
        let _ = self
            .r
            .get_ref()
            .set_read_timeout(Some(wait.max(Duration::from_millis(1))));
        match self.r.read_line(&mut self.line) {
            Ok(0) => {
                self.line.clear();
                self.line.push('\0'); // hung up: never a whole line again
                None
            }
            Ok(_) if self.line.ends_with('\n') => Some(std::mem::take(&mut self.line)),
            // a part of a line stays in `line` for the next read
            _ => None,
        }
    }

    /// Still connected.
    pub fn open(&self) -> bool {
        !self.line.starts_with('\0')
    }

    /// Wait at most `secs` for the next event on the head; the seconds waited (at least 1).
    pub fn wait(&mut self, secs: u64) -> u64 {
        let t = Instant::now();
        let _ = self.next(Duration::from_secs(secs));
        let ms = t.elapsed().as_millis() as u64;
        ms.div_ceil(1000).clamp(1, secs.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn a_subscription_is_answered_and_each_event_ends_the_wait_early() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ci.sock");
        let l = UnixListener::bind(&p).unwrap();
        let edge = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut ask = String::new();
            BufReader::new(s.try_clone().unwrap())
                .read_line(&mut ask)
                .unwrap();
            assert!(ask.contains("\"sha\":\"aaaa"), "{ask}");
            s.write_all(b"{\"ok\":true}\n{\"v\":1,\"kind\":\"workflow_run\"}\n")
                .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            // hangs up
        });
        let mut b = Doorbell::subscribe(&p, "o/r", &"a".repeat(40)).unwrap();
        // the event already sent: no wait past a second
        assert_eq!(b.wait(30), 1);
        assert!(b.open());
        edge.join().unwrap();
        // the edge hung up: the wait returns, and the doorbell says it is closed
        b.wait(30);
        assert!(!b.open());
    }

    #[test]
    fn a_refused_subscription_or_no_socket_is_no_doorbell() {
        let d = tempfile::tempdir().unwrap();
        assert!(Doorbell::subscribe(&d.path().join("none.sock"), "o/r", "x").is_err());
        let p = d.path().join("ci.sock");
        let l = UnixListener::bind(&p).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut ask = String::new();
            BufReader::new(s.try_clone().unwrap())
                .read_line(&mut ask)
                .unwrap();
            s.write_all(b"{\"ok\":false,\"why\":\"bad sha\"}\n")
                .unwrap();
        });
        let e = Doorbell::subscribe(&p, "o/r", "x").err().unwrap();
        assert!(e.contains("refused"), "{e}");
    }
}
