//! Key-run leases: how a run under the owner's key tells the hub that its GitHub calls may spend
//! the reserve.
//!
//! A lease is a file in the hub's lease directory (`key-runs` beside the socket) named by the
//! holder's pid. [`hold`] makes one for as long as the returned [`Lease`] lives; a shell script
//! can `echo $$ > "$dir/$$"` and remove it on exit. Nothing in cake takes a lease yet: `cake land`
//! and `signed-serve` do not call [`hold`], so today the only key run on the socket is a script
//! that writes its own file. A socket caller is a key run when its own pid or one of its
//! ancestors' holds a lease: gh started by a landing run's shell counts.
//!
//! A lease is believed only when all of these hold:
//! - the directory is a directory (not a symlink) owned by the hub's user and writable by no one
//!   else; any other is ignored, with one warning on stderr;
//! - the lease is a regular file (not a symlink) owned by the hub's user;
//! - it was written (its modification time) within [`LEASE_MAX`] before now, and not more than
//!   [`SKEW`] after now: a time ahead of the clock is a clock step or a copied file, not a fresh
//!   lease;
//! - the process that has that pid now started no later than [`START_SLACK`] after the lease was
//!   written. A process that started after its lease file cannot have written it: it is a later
//!   process given the pid of a run that died without removing its file (SIGKILL, or an exit
//!   that skips `Drop`). It is skipped, and the walk goes on to its parent. A process whose start
//!   time cannot be read is not believed.
//!
//! A run longer than [`LEASE_MAX`] has to touch its file again; [`Lease`] does not do it. The hub
//! never writes here.
//!
//! This is a declaration, not a lock: any process of this user can write the directory (no other
//! user can). Keeping sessions out of it is the held enforcement step, with their GitHub token and
//! network.

use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// How long a lease counts after its file was last written.
pub const LEASE_MAX: Duration = Duration::from_secs(12 * 3600);

/// How far a lease's time may be ahead of the clock and still count.
pub const SKEW: Duration = Duration::from_secs(5);

/// How far a holder's start may be after its lease was written and still count: start times are
/// read to the tick, but on Linux against a boot time read to the second, and moved by any clock
/// step since boot.
pub const START_SLACK: Duration = Duration::from_secs(60);

/// How far up the process tree a caller's ancestors are looked at.
const DEPTH: usize = 64;

/// The lease directory beside the socket: `key-runs`.
pub fn default_leases(socket: &Path) -> PathBuf {
    socket.with_file_name("key-runs")
}

/// A process, as much as the lease walk needs of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    /// its parent's pid
    pub ppid: i32,
    /// when it started
    pub start: SystemTime,
}

/// The hub's effective user id.
fn euid() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail
    unsafe { libc::geteuid() }
}

/// Whether an untrusted lease directory was already warned about.
static WARNED: AtomicBool = AtomicBool::new(false);

/// Is `dir` a lease directory to believe: a directory (not a symlink), owned by this user, not
/// writable by group or others? A missing one is not, and is no warning; any other is warned about
/// once.
fn trusted(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    let ok = meta.is_dir() && meta.uid() == euid() && meta.mode() & 0o022 == 0;
    if !ok && !WARNED.swap(true, Ordering::Relaxed) {
        cake_core::redacted_eprintln!(
            "cake hub: ignoring the lease directory {}: it must be a directory (not a symlink) owned by this user and writable by no one else",
            dir.display()
        );
    }
    ok
}

/// The time rule of one lease: written at `written`, by a holder that started at `start`, looked
/// at `now`. Young enough, not ahead of the clock, and not older than its holder.
fn fresh(written: SystemTime, start: SystemTime, now: SystemTime) -> bool {
    let not_ahead = written <= now + SKEW;
    // a time a little ahead of the clock (within SKEW) is a lease just written
    let young = now.duration_since(written).map_or(true, |age| age <= LEASE_MAX);
    let holder = start <= written + START_SLACK;
    not_ahead && young && holder
}

/// Does `dir` hold a lease for exactly `pid`, a process that started at `start`, that counts at
/// `now`?
fn holds(dir: &Path, pid: i32, start: SystemTime, now: SystemTime) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir.join(pid.to_string())) else {
        return false;
    };
    if !meta.is_file() || meta.uid() != euid() {
        return false;
    }
    meta.modified().is_ok_and(|written| fresh(written, start, now))
}

/// Is `pid`, or one of its ancestors, holding a lease in `dir`? Process 1 (init or launchd)
/// never counts: everything descends from it.
pub fn held(dir: &Path, pid: i32) -> bool {
    if !trusted(dir) {
        return false;
    }
    let now = SystemTime::now();
    let mut p = pid;
    for _ in 0..DEPTH {
        if p <= 1 {
            return false;
        }
        let Some(info) = proc_info(p) else {
            return false;
        };
        if holds(dir, p, info.start, now) {
            return true;
        }
        if info.ppid == p {
            return false;
        }
        p = info.ppid;
    }
    false
}

/// The parent of process `pid`.
pub fn parent(pid: i32) -> Option<i32> {
    proc_info(pid).map(|p| p.ppid)
}

/// Process `pid` from `/proc/<pid>/stat` on Linux: the parent is the field after the state, the
/// start is field 22 (clock ticks after boot) plus `btime` from `/proc/stat`. The fields are read
/// after the last `)`, as bytes, since the process name may hold spaces, parentheses and bytes
/// that are not UTF-8.
#[cfg(target_os = "linux")]
pub fn proc_info(pid: i32) -> Option<Proc> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.iter().rposition(|b| *b == b')')? + 1..];
    let fields: Vec<&str> = std::str::from_utf8(after).ok()?.split_whitespace().collect();
    // fields[0] is field 3 (the state): the parent is field 4, the start field 22
    let ppid = fields.get(1)?.parse().ok()?;
    let ticks: u64 = fields.get(19)?.parse().ok()?;
    // SAFETY: sysconf reads one configuration value; it takes no pointers
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|h| *h > 0)?;
    let boot = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse::<u64>()
        .ok()?;
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(boot) + Duration::from_millis(ticks * 1000 / hz);
    Some(Proc { ppid, start })
}

/// Process `pid` from libproc's `PROC_PIDTBSDINFO` on macOS: its parent and its start time.
#[cfg(target_os = "macos")]
pub fn proc_info(pid: i32) -> Option<Proc> {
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
    let start = SystemTime::UNIX_EPOCH
        + Duration::from_secs(info.pbi_start_tvsec)
        + Duration::from_micros(info.pbi_start_tvusec);
    Some(Proc {
        ppid: i32::try_from(info.pbi_ppid).ok()?,
        start,
    })
}

/// No way to read a process here: no lease is believed.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn proc_info(_pid: i32) -> Option<Proc> {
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
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn me() -> i32 {
        std::process::id() as i32
    }

    fn lease_at(dir: &Path, pid: i32, written: SystemTime) {
        let f = std::fs::File::create(dir.join(pid.to_string())).unwrap();
        f.set_modified(written).unwrap();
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
        lease_at(dir.path(), me(), SystemTime::now() - LEASE_MAX - Duration::from_secs(60));
        assert!(!held(dir.path(), me()));
        lease_at(dir.path(), me(), SystemTime::now());
        assert!(held(dir.path(), me()));
    }

    #[test]
    fn a_lease_older_than_the_process_with_its_pid_was_left_by_another() {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return;
        }
        // this process stands for a later one given a dead run's pid: the run's lease was written
        // two hours ago, well inside LEASE_MAX, and before this process started
        let started = proc_info(me()).unwrap().start;
        assert!(started <= SystemTime::now() + SKEW, "{started:?}");
        let dir = tempfile::tempdir().unwrap();
        lease_at(dir.path(), me(), started - Duration::from_secs(2 * 3600));
        assert!(!held(dir.path(), me()), "a reused pid is not the holder");
        lease_at(dir.path(), me(), SystemTime::now());
        assert!(held(dir.path(), me()));

        // the rule itself, on fixed times
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_000_000);
        let now = t + Duration::from_secs(3600);
        assert!(fresh(t, t - Duration::from_secs(10), now), "written after its holder started");
        assert!(fresh(t, t + Duration::from_secs(30), now), "a start read late, within the slack");
        assert!(!fresh(t, t + Duration::from_secs(600), now), "its holder started after it");
    }

    #[test]
    fn a_lease_from_the_future_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        lease_at(dir.path(), me(), SystemTime::now() + Duration::from_secs(3600));
        assert!(!held(dir.path(), me()));
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_000_000);
        let start = t - Duration::from_secs(60);
        assert!(fresh(t + Duration::from_secs(2), start, t), "a little ahead: just written");
        assert!(!fresh(t + Duration::from_secs(3600), start, t), "an hour ahead");
    }

    #[test]
    fn a_lease_directory_others_can_write_or_a_symlink_is_not_believed() {
        let dir = tempfile::tempdir().unwrap();
        let leases = dir.path().join("key-runs");
        std::fs::create_dir(&leases).unwrap();
        lease_at(&leases, me(), SystemTime::now());
        std::fs::set_permissions(&leases, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!held(&leases, me()), "world-writable");
        std::fs::set_permissions(&leases, std::fs::Permissions::from_mode(0o720)).unwrap();
        assert!(!held(&leases, me()), "group-writable");
        std::fs::set_permissions(&leases, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(held(&leases, me()));

        // the directory as a symlink to a good one
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(&leases, &link).unwrap();
        assert!(!held(&link, me()), "a symlinked directory");

        // a lease that is a symlink to a file written often never ages out: not believed
        let target = dir.path().join("spend.jsonl");
        std::fs::write(&target, "").unwrap();
        std::fs::remove_file(leases.join(me().to_string())).unwrap();
        std::os::unix::fs::symlink(&target, leases.join(me().to_string())).unwrap();
        assert!(!held(&leases, me()), "a symlinked lease");
    }

    #[test]
    fn the_lease_directory_lives_beside_the_socket() {
        assert_eq!(
            default_leases(Path::new("/st/cake-hub/github.sock")),
            PathBuf::from("/st/cake-hub/key-runs")
        );
    }
}
