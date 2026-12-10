//! Key-run leases: how a run under the owner's key (`cake land`, `signed-serve`, the landing
//! scripts) tells the hub that its GitHub calls may spend the reserve.
//!
//! A lease is a file in the hub's lease directory (`key-runs` beside the socket) named by the
//! holder's pid, made when the run starts and removed when it ends ([`hold`] does both; a shell
//! script can `echo $$ > "$dir/$$"` and remove it on exit). A socket caller is a key run when its
//! own pid or one of its ancestors' holds a lease: gh started by a landing run's shell counts.
//!
//! A lease counts only while it is younger than [`LEASE_MAX`] (by its file's modification time),
//! so a lease a crashed run left behind cannot make a later process that is given the same pid a
//! key run for long; a run longer than that touches its file again. The hub never writes here.
//!
//! This is a declaration, not a lock: any process of this user can write the directory (it is
//! made `0700`, so no other user can). Keeping sessions out of it is the held enforcement step,
//! with their GitHub token and network.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a lease counts after its file was last written.
pub const LEASE_MAX: Duration = Duration::from_secs(12 * 3600);

/// How far up the process tree a caller's ancestors are looked at.
const DEPTH: usize = 64;

/// The lease directory beside the socket: `key-runs`.
pub fn default_leases(socket: &Path) -> PathBuf {
    socket.with_file_name("key-runs")
}

/// Does `dir` hold a lease for exactly `pid`, written within [`LEASE_MAX`] of `now`?
fn holds(dir: &Path, pid: i32, now: SystemTime) -> bool {
    let Ok(meta) = std::fs::metadata(dir.join(pid.to_string())) else {
        return false;
    };
    let fresh = match meta.modified() {
        // a time ahead of the clock is a lease just written
        Ok(m) => now.duration_since(m).unwrap_or_default() <= LEASE_MAX,
        Err(_) => false,
    };
    meta.is_file() && fresh
}

/// Is `pid`, or one of its ancestors, holding a lease in `dir`? Process 1 (init or launchd)
/// never counts: everything descends from it.
pub fn held(dir: &Path, pid: i32) -> bool {
    let now = SystemTime::now();
    let mut p = pid;
    for _ in 0..DEPTH {
        if p <= 1 {
            return false;
        }
        if holds(dir, p, now) {
            return true;
        }
        match parent(p) {
            Some(up) if up != p => p = up,
            _ => return false,
        }
    }
    false
}

/// The parent of process `pid`: the field after the state in `/proc/<pid>/stat` on Linux (read
/// after the last `)`, since the process name may hold spaces and parentheses).
#[cfg(target_os = "linux")]
pub fn parent(pid: i32) -> Option<i32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The parent of process `pid`: libproc's `PROC_PIDTBSDINFO` on macOS.
#[cfg(target_os = "macos")]
pub fn parent(pid: i32) -> Option<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info` and returns how many it wrote
    // (0 or less when the pid is gone or not ours to read).
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
    if n != size {
        return None;
    }
    // SAFETY: all of `info` was written (and it started zeroed, a valid value for this C struct)
    let info = unsafe { info.assume_init() };
    i32::try_from(info.pbi_ppid).ok()
}

/// No way to read a parent here: only the caller's own pid is looked at.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn parent(_pid: i32) -> Option<i32> {
    None
}

/// A lease this process holds: its file is removed when this is dropped.
#[derive(Debug)]
pub struct Lease {
    path: PathBuf,
}

impl Lease {
    /// The lease's file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Take a lease in `dir` (made `0700` if missing) for this process, for as long as the returned
/// [`Lease`] lives.
pub fn hold(dir: &Path) -> std::io::Result<Lease> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let pid = std::process::id();
    let path = dir.join(pid.to_string());
    std::fs::write(&path, format!("{pid}\n"))?;
    Ok(Lease { path })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> i32 {
        std::process::id() as i32
    }

    #[test]
    fn a_held_lease_counts_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let leases = dir.path().join("key-runs");
        assert!(!held(&leases, me()), "no directory, no lease");
        let lease = hold(&leases).unwrap();
        assert_eq!(lease.path(), leases.join(me().to_string()));
        assert!(held(&leases, me()));
        drop(lease);
        assert!(!held(&leases, me()));
    }

    #[test]
    fn an_ancestors_lease_counts_for_its_descendants() {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return;
        }
        let up = std::os::unix::process::parent_id() as i32;
        assert_eq!(parent(me()), Some(up));
        let dir = tempfile::tempdir().unwrap();
        if up > 1 {
            std::fs::write(dir.path().join(up.to_string()), "").unwrap();
            assert!(held(dir.path(), me()), "the test runner's lease covers this test");
        }
    }

    #[test]
    fn an_old_lease_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(dir.path().join(me().to_string())).unwrap();
        f.set_modified(SystemTime::now() - LEASE_MAX - Duration::from_secs(60)).unwrap();
        assert!(!held(dir.path(), me()));
        f.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
        assert!(held(dir.path(), me()));
    }

    #[test]
    fn the_lease_directory_lives_beside_the_socket() {
        assert_eq!(
            default_leases(Path::new("/st/cake-hub/github.sock")),
            PathBuf::from("/st/cake-hub/key-runs")
        );
    }
}
