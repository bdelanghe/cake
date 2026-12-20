//! Run records: `cake land --queue` / `--prs` writes one JSON file per run, and `cake runs` lists
//! them, so a person can check in on a run without owning it.
//!
//! The record is one shape, shared with the shell landing scripts (`runs.sh` reads either):
//! `$RUNS_DIR` (default `~/.local/state/runs`), a file `<UTC stamp YYYYMMDDTHHMMSSZ>-cake-land.json`,
//! version 1. The file is claimed when the run starts (a new file only, so a second run in the
//! same second gets `...-cake-land-2.json`, then `-3`), then rewritten whole and atomically
//! (`<file>.tmp.<pid>`, then a rename) at each step and when it ends, mode 0644: anyone may read
//! it, only the run writes it. Beside its pid it holds the pid's start time (`pid_start`), so a
//! pid the system gave again to another process is never taken for the run.
//!
//! An `--apply` run also holds an exclusive lock on `<runs dir>/<owner>+<name>.lock` until its end
//! is written, so two runs on one repo that start together cannot both get past the live-run
//! check. (`+` is in no owner's or repository's name, so two repos never share a lock.)
//!
//! A record that cannot be written never stops the run, and neither does a repo lock that cannot
//! be made: each is said once on stderr, and the run goes on (the state directory's own lock still
//! keeps it to one run there). Only a lock another run holds refuses a run. `cake runs` reads only
//! the records (and the last line of a run's log when it has one): no GitHub call, nothing written.
//!
//! A run that is killed by a signal is not caught (cake has no signal handler to hang this on);
//! its record stays "running" with a pid that is gone, and `cake runs` marks it stale.

use std::cell::{Cell, RefCell};
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::os::unix::process::CommandExt;
use std::process::Stdio;

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// The phases a record says a run is in.
pub const READING: &str = "reading";
pub const SIGNING: &str = "signing";
pub const PUSHED: &str = "pushed";
pub const WAITING_CHECKS: &str = "waiting checks";
pub const WAITING_MERGE: &str = "waiting merge";
pub const LANDED: &str = "landed";
pub const SKIPPED: &str = "skipped";
pub const CHECKED_DRY: &str = "checked (dry)";

/// `$RUNS_DIR`, else `$HOME/.local/state/runs`.
pub fn runs_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("RUNS_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".local/state/runs"))
}

/// How a detached run is told its id and its log file by the process that started it, which
/// claimed both the record's name and the log's under that id.
const ENV_ID: &str = "CAKE_RUN_ID";

/// What a `--detach`ed re-run of cake takes from the invoking process: where state lives (`HOME`,
/// `XDG_STATE_HOME`, `USER`, `RUNS_DIR`), the settings cake itself reads (`CAKE_*`, `CHITIN_STATE_DIR`,
/// `SSH_AUTH_SOCK`) and `PATH` (read by test builds' tool lookup only; the packaged binary uses
/// baked store paths). `CAKE_RUN_ID` and `CAKE_RUN_LOG` are set after, not passed.
const DETACH_PASS: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "XDG_STATE_HOME",
    "RUNS_DIR",
    "SSH_AUTH_SOCK",
    "CHITIN_STATE_DIR",
    "CAKE_CHITIN",
    "CAKE_GH",
    "CAKE_GITHUB",
    "CAKE_LAND_REMOTE",
    "CAKE_LAND_POLL_MS",
    "CAKE_GATE_TIMEOUT",
    "CAKE_TARGETS",
    "CAKE_MIRRORS",
    "CAKE_NAMES_DIR",
    "CAKE_HEAD_BAKERS",
    "CAKE_VOID_APPROVALS",
    "CAKE_PAGE_BUDGET_PRINT",
    "CAKE_CAST_GALLERY",
    "CAKE_CI_DOORBELL",
];
const ENV_LOG: &str = "CAKE_RUN_LOG";

/// What a `test-signers` build's detached child also takes: the throwaway pinned key and its
/// signing program (read only by such a build, `approvers.rs`) and the test's own git settings
/// (`pinned_tools::git_env` lets them through in test builds only). A packaged build has none of
/// this list: its detached child gets `DETACH_PASS` alone, and `GH_TOKEN` is still left behind.
#[cfg(feature = "test-signers")]
const DETACH_PASS_TESTS: &[&str] = &[
    "CAKE_TEST_GIT_SIGNER",
    "CAKE_TEST_GIT_SIGNING_PROGRAM",
    "GIT_CONFIG_GLOBAL",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];
#[cfg(not(feature = "test-signers"))]
const DETACH_PASS_TESTS: &[&str] = &[];

/// `<UTC stamp YYYYMMDDTHHMMSSZ>-cake-land`: the id of a run that starts now.
fn new_id() -> String {
    let started = crate::land_prs::utc(crate::land_prs::now());
    let stamp: String = started.chars().filter(|c| *c != '-' && *c != ':').collect();
    format!("{stamp}-cake-land")
}

/// Claim `<dir>/<id><ext>` as a new file (create_new, mode 0644); when another run has it,
/// `<id>-2<ext>`, then `-3`, and so on. Returns the id claimed, the path and the open file.
fn claim(dir: &Path, id: &str, ext: &str) -> std::io::Result<(String, PathBuf, std::fs::File)> {
    let mut n = 1u32;
    loop {
        let this = if n == 1 {
            id.to_string()
        } else {
            format!("{id}-{n}")
        };
        let path = dir.join(format!("{this}{ext}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&path)
        {
            Ok(f) => return Ok((this, path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Claim `<dir>/<id>.json` and `<logs>/<id>.out` under one id, both as new files (mode 0644):
/// when either name is taken, `<id>-2`, then `-3`, and so on. Returns the id claimed, the
/// record's path, the log's path and the open log. The record is left empty for the run to write.
fn claim_pair(
    dir: &Path,
    logs: &Path,
    id: &str,
) -> std::io::Result<(String, PathBuf, PathBuf, std::fs::File)> {
    let new = |p: &Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(p)
    };
    for n in 1..1000u32 {
        let this = if n == 1 {
            id.to_string()
        } else {
            format!("{id}-{n}")
        };
        let record = dir.join(format!("{this}.json"));
        match new(&record) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        let out = logs.join(format!("{this}.out"));
        match new(&out) {
            Ok(f) => return Ok((this, record, out, f)),
            Err(e) => {
                let _ = std::fs::remove_file(&record);
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("{id}: every name up to {id}-999 is taken"),
    ))
}

/// Who runs this: the passwd name of the real uid (read in-process, no `id` run off PATH), else
/// `$USER`, else the numeric uid.
fn owner_name() -> String {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    passwd_name(uid)
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| uid.to_string())
}

/// The login name the passwd database gives `uid`, via `getpwuid_r`.
fn passwd_name(uid: libc::uid_t) -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 4096];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: pwd, buf and out outlive the call; buf's length is passed; the name is copied out
    // before any of them drop.
    let rc = unsafe {
        libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr().cast(), buf.len(), &mut out)
    };
    if rc != 0 || out.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }
        .to_string_lossy()
        .into_owned();
    Some(name).filter(|s| !s.is_empty())
}

/// The terminal on stdin, named as ps names it (`ttys003`, `pts/3`); `None` without one.
fn tty_name() -> Option<String> {
    if !std::io::stdin().is_terminal() {
        return None;
    }
    // SAFETY: ttyname returns null or a C string that lives until its next call; it is copied at
    // once, and no other thread calls it
    let p = unsafe { libc::ttyname(0) };
    if p.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned();
    Some(name.strip_prefix("/dev/").unwrap_or(&name).to_string())
}

/// When `pid` started, as the operating system says it: on Linux field 22 of `/proc/<pid>/stat`
/// (clock ticks since boot), on macOS `proc_pidinfo`'s start (seconds.microseconds); `None` when
/// it cannot tell. A pid that was given again to another process has another start time, so a
/// pid and its start time name one process.
#[cfg(target_os = "linux")]
fn start_time(pid: i32) -> Option<String> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // the program's name, in parentheses, may hold spaces and ')': the fields follow the last
    // ')', from field 3 (the state) on, so field 22 is the 20th
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(String::from)
}

#[cfg(target_os = "macos")]
fn start_time(pid: i32) -> Option<String> {
    // SAFETY: proc_bsdinfo is plain data, and all zeroes is a value of it
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is one proc_bsdinfo, of the size given
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast::<libc::c_void>(),
            size,
        )
    };
    (n == size).then(|| format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_time(_pid: i32) -> Option<String> {
    None
}

/// The whole command line `pid` runs, its words joined by spaces: on Linux `/proc/<pid>/cmdline`
/// (no program is started), elsewhere `/bin/ps -ww -o command=`; `None` when it cannot tell.
#[cfg(target_os = "linux")]
fn command_of(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    let raw = raw.strip_suffix(&[0u8]).unwrap_or(&raw[..]);
    let words: Vec<String> = raw
        .split(|b| *b == 0)
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect();
    Some(words.join(" "))
}

#[cfg(not(target_os = "linux"))]
fn command_of(pid: u32) -> Option<String> {
    let o = cake_core::pinned_tools::sealed_ps()
        .ok()?
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// Does `pid` exist? `kill(pid, 0)` sends nothing. Only ESRCH is gone: a pid that belongs to
/// another user (EPERM), or any other failure, counts as there.
fn pid_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Is `pid` still the run that wrote a record? The pid must exist (`kill(pid, 0)`). Since pids
/// are reused, its start time must then be `started` (the record's `pid_start`).
/// A record without one (a landing script's), or a pid whose start time cannot be read, is held
/// to its command instead: the pid's whole command line must be the record's `command`. When
/// that cannot be read either, the run counts as live.
pub fn alive(pid: u32, command: &str, started: Option<&str>) -> bool {
    alive_by(pid, command, started, &Procs { exists: pid_exists, start_time, command_of })
}

/// What `alive` asks the machine about a pid: whether it exists, when it started, what it runs.
/// Tests hand it a process table of their own instead of the live one.
struct Procs {
    exists: fn(i32) -> bool,
    start_time: fn(i32) -> Option<String>,
    command_of: fn(u32) -> Option<String>,
}

fn alive_by(pid: u32, command: &str, started: Option<&str>, procs: &Procs) -> bool {
    let Ok(p) = i32::try_from(pid) else {
        return false;
    };
    if !(procs.exists)(p) {
        return false;
    }
    if let Some(recorded) = started.filter(|s| !s.is_empty())
        && let Some(now) = (procs.start_time)(p)
    {
        return now == recorded;
    }
    match (procs.command_of)(pid) {
        Some(running) => {
            let command = command.trim();
            !command.is_empty() && running.trim() == command
        }
        // the pid ended between the two looks, or its command line cannot be read
        None => (procs.exists)(p),
    }
}

/// [`alive`] for a record: its `pid`, `command` and `pid_start`.
fn record_alive(v: &Value) -> bool {
    let pid = u32::try_from(v["pid"].as_u64().unwrap_or(0)).unwrap_or(0);
    pid > 0 && alive(pid, v["command"].as_str().unwrap_or(""), v["pid_start"].as_str())
}

struct Fields {
    id: String,
    command: String,
    /// when this process started ([`start_time`]), so a reused pid is not taken for this run
    pid_start: Option<String>,
    tty: String,
    owner: String,
    mode: &'static str,
    started: String,
    repo: String,
    log: Option<String>,
    total: usize,
    current: Option<String>,
    phase: &'static str,
    landed: usize,
    skipped: usize,
    state: &'static str,
    /// why it stopped: git's, gh's and GitHub's words among it, so held redacted
    reason: Option<cake_core::seal::Redacted>,
    exit_code: Option<i32>,
}

impl Fields {
    /// The record as it is written: every string in it [`cake_core::seal::redact`]ed (the
    /// command line, the repository, the reason), so no URL's userinfo is ever persisted.
    fn json(&self) -> Value {
        let mut v = json!({
            "version": 1,
            "id": self.id,
            "kind": "cake-land",
            "command": self.command,
            "pid": std::process::id(),
            "pid_start": self.pid_start,
            "tty": self.tty,
            "owner": self.owner,
            "mode": self.mode,
            "log": self.log,
            "repo": self.repo,
            "started": self.started,
            "last_update": crate::land_prs::utc(crate::land_prs::now()),
            "total": self.total,
            "current": self.current,
            "phase": self.phase,
            "landed": self.landed,
            "skipped": self.skipped,
            "state": self.state,
            "reason": self.reason,
            "exit_code": self.exit_code,
        });
        cake_core::seal::redact_json(&mut v);
        v
    }
}

/// The record of one run. Nothing is written until [`Recorder::begin`], so a command that is
/// refused for its words leaves no record (a detached run's record was claimed for it before it
/// started: one refused that early ends it in [`Recorder::finish`], with why).
pub struct Recorder {
    /// the record's path: `<id>.json`, until [`Recorder::begin`] claims the one it writes
    file: RefCell<Option<PathBuf>>,
    /// a detached run: the process that started it claimed the record's file for it
    claimed: bool,
    f: RefCell<Fields>,
    begun: Cell<bool>,
    warned: Cell<bool>,
    /// why the run stopped, when it ended without an error (a pull request stopped)
    hint: RefCell<Option<String>>,
    /// the repo's lock, held until the run's end is written
    lock: RefCell<Option<RepoLock>>,
}

impl Recorder {
    pub fn new(apply: bool) -> Recorder {
        let started = crate::land_prs::utc(crate::land_prs::now());
        // a detached run is told its id and log by the process that started it, which claimed
        // the record's file and the log under that id: the record is written there, as printed
        let given = std::env::var(ENV_ID).ok().filter(|i| !i.is_empty());
        let log = std::env::var(ENV_LOG).ok().filter(|l| !l.is_empty());
        // and nothing this run starts is told the same: a cake land it ran would write this record
        // SAFETY: this is the start of cake land, which has started no other thread, so no thread
        // reads the environment meanwhile
        unsafe {
            std::env::remove_var(ENV_ID);
            std::env::remove_var(ENV_LOG);
        }
        let claimed = given.is_some();
        let id = given.unwrap_or_else(new_id);
        let pid = std::process::id();
        Recorder {
            file: RefCell::new(runs_dir().map(|d| d.join(format!("{id}.json")))),
            claimed,
            f: RefCell::new(Fields {
                id,
                command: std::env::args().collect::<Vec<_>>().join(" "),
                pid_start: i32::try_from(pid).ok().and_then(start_time),
                tty: tty_name().unwrap_or_else(|| "none".to_string()),
                owner: Some(owner_name())
                    .filter(|o| !o.is_empty())
                    .unwrap_or_else(|| "unknown".to_string()),
                mode: if apply { "apply" } else { "dry" },
                started,
                repo: String::new(),
                log,
                total: 0,
                current: None,
                phase: READING,
                landed: 0,
                skipped: 0,
                state: "running",
                reason: None,
                exit_code: None,
            }),
            begun: Cell::new(false),
            warned: Cell::new(false),
            hint: RefCell::new(None),
            lock: RefCell::new(None),
        }
    }

    /// Hold the repo's lock until the run's end is written ([`Recorder::finish`]), so no run that
    /// starts meanwhile reads this record as running and is refused.
    pub fn hold(&self, lock: Option<RepoLock>) {
        *self.lock.borrow_mut() = lock;
    }

    /// The queue is known: the first write.
    pub fn begin(&self, repo: &str, total: usize) {
        {
            let mut f = self.f.borrow_mut();
            f.repo = repo.to_string();
            f.total = total;
        }
        self.begun.set(true);
        if !self.claimed {
            self.claim_file();
        }
        let file = self.file.borrow().clone();
        if self.write()
            && let Some(file) = file
        {
            cake_core::redacted_eprintln!("run record: {}", file.display());
        }
    }

    /// Claim the record's file, so no other run writes the same one: `<id>.json`, else
    /// `<id>-2.json` and so on, and the id follows the name. A file that cannot be claimed is
    /// left to the first write, which says why once.
    fn claim_file(&self) {
        let Some(dir) = runs_dir() else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let id = self.f.borrow().id.clone();
        if let Ok((id, path, mut f)) = claim(&dir, &id, ".json") {
            self.f.borrow_mut().id = id;
            // the claimed file holds the record at once: a run killed now leaves a record, not
            // an empty file
            let _ = f.write_all(self.f.borrow().json().to_string().as_bytes());
            *self.file.borrow_mut() = Some(path);
        }
    }

    /// The run is at pull request `n`, in `phase`.
    pub fn at(&self, n: u64, phase: &'static str) {
        {
            let mut f = self.f.borrow_mut();
            let current = format!("{}#{n}", f.repo);
            f.current = Some(current);
            f.phase = phase;
        }
        self.write();
    }

    pub fn phase(&self, phase: &'static str) {
        self.f.borrow_mut().phase = phase;
        self.write();
    }

    /// Rewrite the record as it is: a wait that is still going says so in `last_update`.
    pub fn touch(&self) {
        self.write();
    }

    pub fn landed(&self) {
        {
            let mut f = self.f.borrow_mut();
            f.landed += 1;
            f.phase = LANDED;
        }
        self.write();
    }

    pub fn skipped(&self) {
        {
            let mut f = self.f.borrow_mut();
            f.skipped += 1;
            f.phase = SKIPPED;
        }
        self.write();
    }

    /// Why the run did not do all it was asked, for a run that ends without an error.
    pub fn hint(&self, why: String) {
        self.hint.borrow_mut().get_or_insert(why);
    }

    /// The run ended: `done` on success, `stopped` on a bail or a pull request that did not land.
    /// Then the repo's lock is let go. A run refused before it began writes nothing, unless it is
    /// a detached run, whose record was claimed for it: that one says why there.
    pub fn finish(&self, result: &Result<bool>) {
        if self.claimed {
            self.begun.set(true);
        }
        if self.begun.get() {
            self.end(result);
        }
        drop(self.lock.borrow_mut().take());
    }

    fn end(&self, result: &Result<bool>) {
        {
            let mut f = self.f.borrow_mut();
            match result {
                Ok(true) => {
                    f.state = "done";
                    f.exit_code = Some(0);
                }
                Ok(false) => {
                    f.state = "stopped";
                    f.exit_code = Some(1);
                    f.reason = Some(cake_core::seal::Redacted::new(self.hint.borrow().clone().unwrap_or_else(|| {
                        "a pull request stopped, conflicted or was not reached".to_string()
                    })));
                }
                Err(e) => {
                    f.state = "stopped";
                    f.exit_code = Some(1);
                    f.reason = Some(cake_core::seal::Redacted::new(format!("{e:#}")));
                }
            }
        }
        self.write();
    }

    /// Rewrite the whole file. A failure is said once and changes nothing.
    fn write(&self) -> bool {
        if !self.begun.get() {
            return false;
        }
        let Some(file) = self.file.borrow().clone() else {
            self.warn("neither RUNS_DIR nor HOME is set");
            return false;
        };
        let text = self.f.borrow().json().to_string();
        match write_atomic(&file, &text) {
            Ok(()) => true,
            Err(e) => {
                self.warn(&format!("{}: {e:#}", file.display()));
                false
            }
        }
    }

    fn warn(&self, why: &str) {
        if !self.warned.replace(true) {
            cake_core::redacted_eprintln!("the run record is not written ({why}); the run goes on");
        }
    }
}

/// `<file>.tmp.<pid>`, then a rename over `file`; mode 0644.
fn write_atomic(file: &Path, text: &str) -> Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let name = file.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let tmp = dir.join(format!("{name}.tmp.{}", std::process::id()));
    let put = || -> Result<()> {
        let mut t = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o644)
            .open(&tmp)?;
        t.write_all(text.as_bytes())?;
        // the umask may have cut the mode of a file made just now
        t.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        drop(t);
        std::fs::rename(&tmp, file)?;
        Ok(())
    };
    put().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ---------------------------------------------------------------- cake runs

/// The last line of a log that says something: a run ends with `log: <path>`, which the record
/// already gives.
fn last_log_line(log: &str) -> Option<String> {
    let text = read_tail(Path::new(log)).ok()?;
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.contains(" log: ") && !l.starts_with("log: "))
        .map(|l| l.trim().to_string())
}

/// How much of a log's end is read: enough for 40 lines, never the whole of a long log.
const TAIL_BYTES: u64 = 64 * 1024;

/// The end of a file: at most its last [`TAIL_BYTES`], from the start of a line, as text (bytes
/// that are not UTF-8, as git or gh may write, are shown as U+FFFD).
fn read_tail(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let from = f.metadata()?.len().saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(from))?;
    let mut bytes = vec![];
    f.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // read from the middle of a line: that line is cut, so it is left out
    Ok(match text.find('\n') {
        Some(i) if from > 0 => text[i + 1..].to_string(),
        _ => text,
    })
}

/// One plain line for one record. `alive` says whether the record's pid is still its run.
pub fn line(v: &Value, alive: &dyn Fn(&Value) -> bool) -> String {
    let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let count = |k: &str| v[k].as_u64().unwrap_or(0);
    let pid = u32::try_from(v["pid"].as_u64().unwrap_or(0)).unwrap_or(0);
    let mut state = v["state"].as_str().unwrap_or("unknown").to_string();
    if state == "running" && !alive(v) {
        state = format!("stale (pid {pid} is gone, or is another process now; last said running)");
    }
    let mut s = format!("{}: {state}, {}", text("id"), text("mode"));
    if let Some(c) = v["current"].as_str() {
        s.push_str(&format!(", at {c}"));
    }
    s.push_str(&format!(
        ", {} landed, {} skipped of {}, updated {}",
        count("landed"),
        count("skipped"),
        count("total"),
        text("last_update")
    ));
    if let Some(r) = v["reason"].as_str() {
        s.push_str(&format!(". Reason: {r}"));
    }
    if let Some(l) = v["log"].as_str().and_then(last_log_line) {
        s.push_str(&format!(". Last log line: {l}"));
    }
    s
}

/// `cake runs`: every record in the runs directory, newest first. Read-only.
pub fn list() -> Result<()> {
    let Some(dir) = runs_dir() else {
        anyhow::bail!("neither RUNS_DIR nor HOME is set: there is no runs directory to read");
    };
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    if files.is_empty() {
        crate::cli::out(&format!("no runs recorded in {}\n", dir.display()));
        return Ok(());
    }
    // the names start with a UTC stamp: by name is by time
    files.sort();
    files.reverse();
    for f in files {
        let text = std::fs::read_to_string(&f).ok();
        let v = text
            .as_deref()
            .and_then(|t| serde_json::from_str::<Value>(t).ok());
        let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        match v {
            Some(v) => crate::cli::out(&format!("{}\n", line(&v, &record_alive))),
            // claimed by `--detach` for its run, which has not written it (yet)
            None if text.as_deref() == Some("") => crate::cli::out(&format!(
                "{name}: claimed for a detached run, no record written in it (yet)\n"
            )),
            None => crate::cli::out(&format!("{name}: unreadable record\n")),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the runner pattern

/// Runs in the child between fork and exec: a new session, so no terminal's hangup reaches it.
/// The child leads its own session and process group, so `cake runs stop` can signal the group.
fn make_session() -> std::io::Result<()> {
    if unsafe { libc::setsid() } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// An `--apply` run of cake land on `repo` that is live now, other than this one: its record
/// says running, and its pid is still that run ([`alive`]). A dry run's record is not one: it
/// lands nothing. Returns its id and pid.
pub fn live_run(repo: &str) -> Option<(String, u32)> {
    let dir = runs_dir()?;
    let me = std::process::id();
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if !p.extension().is_some_and(|x| x == "json") {
            continue;
        }
        let Some(v) = std::fs::read_to_string(&p)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        if v["state"] != "running" || v["repo"] != repo || v["mode"] == "dry" {
            continue;
        }
        let pid = u32::try_from(v["pid"].as_u64().unwrap_or(0)).unwrap_or(0);
        // a record with this process's own pid is an older run's (a pid given again, as in a
        // fresh container), never another live run
        if pid != me && record_alive(&v) {
            let id = v["id"].as_str().unwrap_or("unknown").to_string();
            return Some((id, pid));
        }
    }
    None
}

fn refusal(repo: &str, id: &str, pid: u32) -> anyhow::Error {
    anyhow::anyhow!(
        "refused: run {id} (pid {pid}) is already landing on {repo}. Check: cake runs   Stop: cake runs stop {id}; nothing was done"
    )
}

/// One live run per repo: a second is refused, naming the first (by its record).
pub fn refuse_if_live(repo: &str) -> Result<()> {
    if let Some((id, pid)) = live_run(repo) {
        return Err(refusal(repo, &id, pid));
    }
    Ok(())
}

/// The repo's lock: an exclusive lock the operating system holds on
/// `<runs dir>/<owner>+<name>.lock` while this file is open, let go however the run ends.
pub struct RepoLock(#[allow(dead_code)] std::fs::File);

/// `<dir>/<owner>+<name>.lock`. GitHub allows no `+` in an owner's name or a repository's, so no
/// two repos share a lock (with `-`, `a-b/c` and `a/b-c` would).
fn lock_path(dir: &Path, repo: &str) -> PathBuf {
    dir.join(format!("{}.lock", repo.replace('/', "+")))
}

/// Take the repo's lock, for as long as the returned value lives. Held by another run: refused,
/// naming that run when its record says who it is. `None`, and the run goes on, when there is no
/// runs directory or the lock cannot be made there (said once on stderr): as with the record, a
/// runs directory that cannot be written never stops a run, and the state directory's own lock
/// still keeps runs there to one at a time.
pub fn lock_repo(repo: &str) -> Result<Option<RepoLock>> {
    let Some(dir) = runs_dir() else {
        return Ok(None);
    };
    let path = lock_path(&dir, repo);
    let not_made = |e: std::io::Error| {
        cake_core::redacted_eprintln!(
            "the repo lock {} is not taken ({e}); the run goes on, one at a time only in its state directory",
            path.display()
        );
    };
    let opened = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .open(&path)
    });
    let f = match opened {
        Ok(f) => f,
        Err(e) => {
            not_made(e);
            return Ok(None);
        }
    };
    match f.try_lock() {
        Ok(()) => Ok(Some(RepoLock(f))),
        Err(std::fs::TryLockError::WouldBlock) => Err(match live_run(repo) {
            Some((id, pid)) => refusal(repo, &id, pid),
            None => anyhow::anyhow!(
                "refused: another cake land run holds {} (its record is not written yet). Check: cake runs; nothing was done",
                path.display()
            ),
        }),
        Err(std::fs::TryLockError::Error(e)) => {
            not_made(e);
            Ok(None)
        }
    }
}

/// `--detach`: start this same command again, without `--detach`, in a session of its own with
/// stdin from /dev/null and its output in `<runs dir>/logs/<id>.out`. The record's name
/// `<runs dir>/<id>.json` and the log's are claimed here, as new files under one id (`<id>-2` and
/// so on when either is taken), and the new process is told that id and that log through the
/// environment: it writes its record in the file claimed for it, so the id printed here is the
/// record's. This waits (up to two seconds) until the run is past its locks (its record names a
/// pull request) or has ended. A run that ended without a record did not start, and one whose
/// record says it stopped is said with its reason: both exit 1.
pub fn start_detached() -> Result<()> {
    let Some(dir) = runs_dir() else {
        anyhow::bail!("neither RUNS_DIR nor HOME is set: a detached run has no place for its log");
    };
    let logs = dir.join("logs");
    std::fs::create_dir_all(&logs).with_context(|| format!("create {}", logs.display()))?;
    let (id, record, out, log) = claim_pair(&dir, &logs, &new_id())
        .with_context(|| format!("claim a record and a log in {}", dir.display()))?;
    // a run that never wrote in its claimed record leaves no empty file behind
    let unclaim = || {
        if std::fs::metadata(&record).is_ok_and(|m| m.len() == 0) {
            let _ = std::fs::remove_file(&record);
        }
    };
    let err = log.try_clone().context("duplicate the log handle")?;
    let exe = std::env::current_exe().context("find this cake program")?;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--detach")
        .collect();
    // The detached run is this cake again (`cake_self`), its environment cleared and only
    // `DETACH_PASS` copied in; `GH_TOKEN` and the rest of the caller's environment stay behind.
    let pass: Vec<&str> = DETACH_PASS.iter().chain(DETACH_PASS_TESTS).copied().collect();
    let mut cmd = cake_core::pinned_tools::cake_self(&pass)?;
    cmd.args(&args)
        .env(ENV_ID, &id)
        .env(ENV_LOG, &out)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    // SAFETY: make_session calls only setsid, which is safe between fork and exec.
    unsafe { cmd.pre_exec(make_session) };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            unclaim();
            return Err(e).with_context(|| format!("start {}", exe.display()));
        }
    };
    let pid = child.id();
    // wait (at most two seconds) until the run is past its locks or has ended; the record is
    // read after the exit is looked for, so the end a run wrote before it exited is seen
    let read = || {
        std::fs::read_to_string(&record)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    };
    let mut v = None;
    let mut exited = false;
    for _ in 0..40 {
        exited = matches!(child.try_wait(), Ok(Some(_)));
        v = read();
        let past_locks = v
            .as_ref()
            .is_some_and(|v: &Value| v["state"] != "running" || v["current"].is_string());
        if exited || past_locks {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Some(v) = v else {
        if exited {
            unclaim();
            anyhow::bail!("{id} did not start (see {})", out.display());
        }
        crate::cli::out(&format!(
            "started {id} (pid {pid}, detached); its record is not written yet. Log: {}. Check: cake runs   Tail: cake runs tail {id}   Stop: cake runs stop {id}\n",
            out.display()
        ));
        return Ok(());
    };
    if v["state"] == "stopped" {
        anyhow::bail!(
            "{id} stopped at once: {} (see {})",
            v["reason"].as_str().unwrap_or("no reason given"),
            out.display()
        );
    }
    crate::cli::out(&format!(
        "started {id} (pid {pid}, detached). Log: {}. Check: cake runs   Tail: cake runs tail {id}   Stop: cake runs stop {id}\n",
        out.display()
    ));
    Ok(())
}

/// The record named by `want`: its id, or its pid. A pid can be in several records (pids are
/// reused): the running one is taken, then the newest. Returns its path and its contents.
fn find_record(want: &str) -> Result<(PathBuf, Value)> {
    let Some(dir) = runs_dir() else {
        anyhow::bail!("neither RUNS_DIR nor HOME is set: there is no runs directory to read");
    };
    // an id names a file in the runs directory, never a path out of it
    if want.is_empty() || want.contains('/') || want.starts_with('.') {
        anyhow::bail!("no run {want} in {}", dir.display());
    }
    let read = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    };
    let named = dir.join(format!("{want}.json"));
    if let Some(v) = read(&named) {
        return Ok((named, v));
    }
    let mut best: Option<(bool, PathBuf, Value)> = None;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json")
                && let Some(v) = read(&p)
                && v["pid"].to_string() == want
            {
                // the names start with a UTC stamp: the greater name is the newer run
                let running = v["state"] == "running";
                if best
                    .as_ref()
                    .is_none_or(|(r, b, _)| (running, &p) > (*r, b))
                {
                    best = Some((running, p, v));
                }
            }
        }
    }
    match best {
        Some((_, p, v)) => Ok((p, v)),
        None => anyhow::bail!("no run {want} in {}", dir.display()),
    }
}

/// `cake runs tail <id>`: the record's line, then the last 40 lines of its log. A detached run
/// with no record (not written yet, or it never started) still has `logs/<id>.out`, which is
/// shown alone. Read-only.
pub fn tail(want: &str) -> Result<()> {
    let (_, v) = match find_record(want) {
        Ok(found) => found,
        Err(e) => {
            if let Some(dir) = runs_dir()
                && !want.contains('/')
            {
                let log = dir.join("logs").join(format!("{want}.out"));
                if log.is_file() {
                    crate::cli::out(&format!("{want}: no record (yet); its log follows\n"));
                    print_tail(&log);
                    return Ok(());
                }
            }
            return Err(e);
        }
    };
    crate::cli::out(&format!("{}\n", line(&v, &record_alive)));
    // only a detached run has a log file; no other run's log is guessed at by its id
    match v["log"].as_str() {
        Some(l) => print_tail(Path::new(l)),
        None => crate::cli::out(&format!(
            "run {} has no log file: it ran in the foreground, and its output went where it was started\n",
            v["id"].as_str().unwrap_or(want)
        )),
    }
    Ok(())
}

/// The last 40 lines of `log`, or that there is none.
fn print_tail(log: &Path) {
    match read_tail(log) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let from = lines.len().saturating_sub(40);
            crate::cli::out(&format!("log {}, last {} lines:\n", log.display(), lines.len() - from));
            for l in &lines[from..] {
                crate::cli::out(&format!("{l}\n"));
            }
        }
        Err(_) => crate::cli::out(&format!("no log at {}\n", log.display())),
    }
}

/// `cake runs stop <id>`: SIGTERM to the run's process group, only for its owner and only while
/// its pid is alive. It changes no record: the run writes its own.
pub fn stop(want: &str) -> Result<()> {
    let (_, v) = find_record(want)?;
    let id = v["id"].as_str().unwrap_or(want).to_string();
    let owner = v["owner"].as_str().unwrap_or("");
    let me = owner_name();
    if owner.is_empty() || owner != me {
        anyhow::bail!(
            "refused: run {id} belongs to {}, not {me}",
            if owner.is_empty() { "nobody known" } else { owner }
        );
    }
    let state = v["state"].as_str().unwrap_or("unknown");
    if state != "running" {
        crate::cli::out(&format!("run {id} is not running ({state}); nothing to stop\n"));
        return Ok(());
    }
    // a pid of 1 or less would signal init, this process group or every process: never sent
    let pid = match v["pid"].as_u64().map(i32::try_from) {
        Some(Ok(p)) if p > 1 => p,
        _ => anyhow::bail!(
            "refused: run {id} names pid {}, which is not one a run can have; nothing was sent",
            v["pid"]
        ),
    };
    if !record_alive(&v) {
        crate::cli::out(&format!(
            "run {id} is stale: its pid {pid} is gone, or is another process now; nothing to stop\n"
        ));
        return Ok(());
    }
    // a run that leads its own process group gets the whole group; one that shares its
    // terminal's group gets only itself, so the signal does not reach the terminal's other jobs
    // (getpgid says -1 when it cannot tell: the pid alone)
    let pgid = unsafe { libc::getpgid(pid) };
    let (target, what) = if pgid > 1 && pgid == pid {
        (-pid, format!("process group {pid}"))
    } else {
        (
            pid,
            format!("pid {pid} (it shares a process group with its terminal, so only it gets the signal)"),
        )
    };
    if unsafe { libc::kill(target, libc::SIGTERM) } == -1 {
        return Err(std::io::Error::last_os_error()).context(format!("signal {what}"));
    }
    crate::cli::out(&format!("sent TERM to {what} of run {id}. Check: cake runs\n"));
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_owner_is_named_from_the_uid_without_running_id() {
        let uid = unsafe { libc::getuid() };
        assert!(!owner_name().is_empty());
        if let Some(n) = passwd_name(uid) {
            assert_eq!(owner_name(), n);
        }
        // a uid nobody has names nothing, and the caller falls back
        assert_eq!(passwd_name(libc::uid_t::MAX - 1), None);
    }

    use super::*;

    /// A run that stops on an error naming a URL with its userinfo, or with a hint that does, or
    /// whose command line or repository holds one: the record on disk shows none of it.
    #[test]
    fn a_stopped_runs_record_never_holds_a_urls_userinfo() {
        let url = "https://user:secret@h.invalid/o/r.git";
        let d = tempfile::tempdir().unwrap();
        let fields = || Fields {
            id: "t".into(),
            command: format!("cake land --github {url}"),
            pid_start: None,
            tty: "none".into(),
            owner: "t".into(),
            mode: "dry",
            started: "t".into(),
            repo: url.into(),
            log: None,
            total: 1,
            current: Some(format!("#1 from {url}")),
            phase: READING,
            landed: 0,
            skipped: 0,
            state: "running",
            reason: None,
            exit_code: None,
        };
        let ends: [(&str, Option<String>, Result<bool>); 2] = [
            ("err", None, Err(anyhow::anyhow!("git fetch {url}: could not read"))),
            ("hint", Some(format!("#1 stopped: {url} refused")), Ok(false)),
        ];
        for (name, hint, result) in ends {
            let file = d.path().join(format!("{name}.json"));
            let r = Recorder {
                file: RefCell::new(Some(file.clone())),
                claimed: false,
                f: RefCell::new(fields()),
                begun: Cell::new(true),
                warned: Cell::new(false),
                hint: RefCell::new(hint),
                lock: RefCell::new(None),
            };
            r.finish(&result);
            let kept = std::fs::read_to_string(&file).unwrap();
            assert!(!kept.contains("secret"), "{name}: {kept}");
            assert!(kept.contains("h.invalid/o/r.git") && kept.contains("\"stopped\""), "{name}: {kept}");
            let shown = format!("{:?} {}", r.f.borrow().reason, r.f.borrow().json());
            assert!(!shown.contains("secret"), "{name}: {shown}");
        }
    }

    /// A pid is the run only while its start time is the one recorded: the same pid with another
    /// start time (a pid given again, as in a fresh container) is not, whatever it runs.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_pid_is_the_run_only_while_its_start_time_is_the_recorded_one() {
        let me = std::process::id();
        let started = start_time(i32::try_from(me).unwrap()).expect("this process's start time");
        assert!(alive(me, "", Some(&started)));
        assert!(!alive(me, "", Some("0")), "{started}");
        // a start time read twice is the same
        assert_eq!(start_time(i32::try_from(me).unwrap()), Some(started));
    }

    /// A record with no start time (a landing script's) is held to its whole command line: a
    /// part of the command a pid runs now is not it.
    #[test]
    fn a_record_with_no_start_time_needs_the_whole_command_line() {
        // a process table of the test's own: pid 4242 exists, started at "t1", runs `cake land --queue q.toml`
        let table = Procs {
            exists: |p| p == 4242,
            start_time: |_| Some("t1".into()),
            command_of: |_| Some("cake land --queue q.toml".into()),
        };
        let command = "cake land --queue q.toml";
        assert!(alive_by(4242, command, None, &table));
        assert!(!alive_by(4242, "cake land --queue q.tom", None, &table), "a part of it");
        assert!(!alive_by(4242, "cake land --queue q.toml --one-at-a-time", None, &table));
        assert!(!alive_by(4242, "", None, &table), "no command to hold it to");
        assert!(!alive_by(4243, command, None, &table), "no such pid");
    }

    /// A pid given again to another process: with a recorded start time the start time decides,
    /// without one the command line does. Neither reads the live process table.
    #[test]
    fn a_pid_given_again_is_not_the_run() {
        let table = Procs {
            exists: |p| p == 4242,
            start_time: |_| Some("t2".into()),
            command_of: |_| Some("sleep 600".into()),
        };
        let command = "cake land --queue q.toml";
        // started at another time than the record's
        assert!(!alive_by(4242, command, Some("t1"), &table));
        assert!(alive_by(4242, command, Some("t2"), &table));
        // a record with no start time, and a pid that runs another command
        assert!(!alive_by(4242, command, None, &table));
        assert!(!alive_by(4242, command, Some(""), &table));
        // a start time that cannot be read falls back to the command line
        let unreadable = Procs { start_time: |_| None, ..table };
        assert!(!alive_by(4242, command, Some("t1"), &unreadable));
    }

    /// Only when neither the start time nor the command line can be read does a pid that exists
    /// count as live.
    #[test]
    fn a_pid_that_exists_and_cannot_be_read_counts_as_live() {
        let table = Procs {
            exists: |p| p == 4242,
            start_time: |_| None,
            command_of: |_| None,
        };
        assert!(alive_by(4242, "cake land", Some("t1"), &table));
        assert!(alive_by(4242, "cake land", None, &table));
        assert!(!alive_by(4243, "cake land", None, &table));
    }

    #[test]
    fn two_repos_never_share_a_lock() {
        let d = Path::new("/runs");
        assert_ne!(lock_path(d, "a-b/c"), lock_path(d, "a/b-c"));
        assert_eq!(lock_path(d, "o/r"), Path::new("/runs/o+r.lock"));
    }

    /// A log is read from its end, and bytes that are not UTF-8 do not hide it.
    #[test]
    fn a_log_with_bytes_that_are_not_utf8_is_still_read_from_its_end() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("x.out");
        let mut bytes = b"first\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'a', TAIL_BYTES as usize));
        bytes.extend(b"\nbad \xff byte\nlast line\n");
        std::fs::write(&log, &bytes).unwrap();
        let text = read_tail(&log).unwrap();
        assert!(!text.contains("first") && !text.starts_with('a'), "{} bytes", text.len());
        assert!(text.ends_with("bad \u{fffd} byte\nlast line\n"), "{text:?}");
        assert_eq!(last_log_line(&log.to_string_lossy()).as_deref(), Some("last line"));
    }
}
