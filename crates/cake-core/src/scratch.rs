//! Owned build scratch: one owner per scratch directory, dropped when the owner ends.
//!
//! A run (an Activity) claims a directory under a scratch root. The directory carries an ownership marker,
//! [`MARKER`], naming the Activity and the process that owns it (boot id, pid and the pid's start time, so a
//! reused pid is not mistaken for the owner). The scratch is a [`tempfile::TempDir`]: it is removed when the
//! [`Scratch`] value is dropped, on success, on error and on unwind, like a Rust value leaving scope.
//!
//! A process killed outright (SIGKILL, the OOM killer, a lost box) runs no destructor. [`sweep`] finds that
//! scratch afterwards: a directory whose marker names an owner that is gone. It is dry unless asked to apply,
//! and it never touches a directory without a marker, a marker it cannot read, or an owner it cannot check.
//!
//! What must outlive its run is moved out explicitly (a kept log, a pinned store path, a bounded shared cache
//! with an owner of its own); nothing outlives it by being left behind.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// The ownership marker's file name, inside each scratch directory.
pub const MARKER: &str = ".cake-owner";

/// Who owns a scratch directory: the Activity and the process that performs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub activity: String,
    pub boot: String,
    pub pid: u32,
    pub start: String,
}

impl Owner {
    /// The current process, performing `activity`.
    pub fn this_process(activity: &str) -> Owner {
        let pid = std::process::id();
        Owner {
            activity: activity.to_owned(),
            boot: boot_id().unwrap_or_else(|| "unknown".into()),
            pid,
            start: start_time(pid).unwrap_or_else(|| "unknown".into()),
        }
    }

    fn render(&self) -> String {
        format!(
            "activity={}\nboot={}\npid={}\nstart={}\n",
            self.activity, self.boot, self.pid, self.start
        )
    }

    fn parse(text: &str) -> Option<Owner> {
        let field = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        Some(Owner {
            activity: field("activity")?,
            boot: field("boot")?,
            pid: field("pid")?.parse().ok()?,
            start: field("start")?,
        })
    }

    /// Whether the owner is known to be gone. `None` when this machine cannot tell (no `/proc`, or a marker
    /// written without a boot id or start time): such scratch is never swept.
    pub fn gone(&self) -> Option<bool> {
        if self.boot == "unknown" || self.start == "unknown" {
            return None;
        }
        let boot = boot_id()?;
        if boot != self.boot {
            return Some(true);
        }
        Some(start_time(self.pid).as_deref() != Some(self.start.as_str()))
    }
}

fn boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Field 22 of `/proc/<pid>/stat`, the process start time in clock ticks since boot.
fn start_time(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // the command name (field 2) is in parentheses and may hold spaces; fields after it start at 3
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19).map(str::to_owned)
}

/// One run's scratch: a directory under the scratch root, owned by one Activity, removed on drop.
#[derive(Debug)]
pub struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    /// Claim a fresh directory `<root>/<prefix>XXXXXX` for `owner` and write its marker.
    pub fn claim(root: &Path, prefix: &str, owner: &Owner) -> Result<Scratch> {
        fs::create_dir_all(root)
            .with_context(|| format!("create scratch root {}", root.display()))?;
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(root)
            .with_context(|| format!("claim scratch under {}", root.display()))?;
        fs::write(dir.path().join(MARKER), owner.render()).context("write scratch owner marker")?;
        Ok(Scratch { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A named subdirectory of this scratch (a work tree, a cargo target, a Bazel output base), created empty.
    pub fn sub(&self, name: &str) -> Result<PathBuf> {
        let path = self.dir.path().join(name);
        fs::create_dir_all(&path).with_context(|| format!("create {}", path.display()))?;
        Ok(path)
    }
}

/// A scratch directory found by [`sweep`] whose owner is gone.
#[derive(Debug, PartialEq, Eq)]
pub struct Orphan {
    pub path: PathBuf,
    pub owner: Owner,
    pub removed: bool,
}

/// List the scratch directories directly under `root` whose marker names an owner that is gone; with `apply`,
/// remove them. Unmarked directories, unreadable markers and owners that cannot be checked are left alone.
pub fn sweep(root: &Path, apply: bool) -> Result<Vec<Orphan>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("read scratch root {}", root.display()));
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        // a symlink is never followed into or removed: only real directories are scratch
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        let Ok(text) = fs::read_to_string(path.join(MARKER)) else {
            continue;
        };
        let Some(owner) = Owner::parse(&text) else {
            continue;
        };
        if owner.gone() != Some(true) {
            continue;
        }
        let mut removed = false;
        if apply {
            ensure!(
                path.starts_with(root),
                "scratch {} is outside its root",
                path.display()
            );
            fs::remove_dir_all(&path).with_context(|| format!("remove {}", path.display()))?;
            removed = true;
        }
        found.push(Orphan {
            path,
            owner,
            removed,
        });
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// The lease file inside a shared directory: which run holds it now.
pub const LEASE: &str = ".cake-lease";

/// A run's exclusive hold on a long-lived shared directory (a warm cache owned by an Operation, not by any one
/// run). The directory outlives the run; the lease does not: it is removed on drop. A lease whose holder is gone
/// (killed, rebooted) is taken over; a live or uncheckable holder refuses the claim.
#[derive(Debug)]
pub struct Lease {
    file: PathBuf,
}

impl Lease {
    pub fn claim(dir: &Path, owner: &Owner) -> Result<Lease> {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let file = dir.join(LEASE);
        let create = || {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)
        };
        let mut handle = match create() {
            Ok(handle) => handle,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let held = fs::read_to_string(&file).unwrap_or_default();
                match Owner::parse(&held) {
                    Some(holder) if holder.gone() == Some(true) => {
                        fs::remove_file(&file).context("drop a gone holder's lease")?;
                        create().with_context(|| format!("take over {}", file.display()))?
                    }
                    Some(holder) => anyhow::bail!(
                        "{} is held by {} (pid {}); one run at a time",
                        dir.display(),
                        holder.activity,
                        holder.pid
                    ),
                    None => anyhow::bail!(
                        "{} has an unreadable lease; look at it by hand",
                        file.display()
                    ),
                }
            }
            Err(err) => return Err(err).with_context(|| format!("claim {}", file.display())),
        };
        use std::io::Write;
        handle.write_all(owner.render().as_bytes())?;
        Ok(Lease { file })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}

/// Bytes under `path`, not following symlinks.
pub fn size(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        total += size(&entry?.path())?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_owner_known() -> bool {
        Owner::this_process("probe").gone().is_some()
    }

    #[test]
    fn scratch_is_marked_with_its_owner_and_dropped_with_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let owner = Owner::this_process("cake-box-job/t1");
        let path = {
            let scratch = Scratch::claim(root.path(), "t1-", &owner)?;
            let target = scratch.sub("target")?;
            fs::write(target.join("big"), b"x")?;
            let marker = fs::read_to_string(scratch.path().join(MARKER))?;
            assert_eq!(Owner::parse(&marker), Some(owner.clone()));
            scratch.path().to_owned()
        };
        assert!(!path.exists(), "scratch outlived its owner");
        Ok(())
    }

    #[test]
    fn scratch_is_dropped_on_error_too() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut seen = None;
        let mut run = || -> Result<()> {
            let scratch = Scratch::claim(root.path(), "t2-", &Owner::this_process("t2"))?;
            seen = Some(scratch.path().to_owned());
            anyhow::bail!("the run failed")
        };
        assert!(run().is_err());
        assert!(!seen.context("claimed")?.exists());
        Ok(())
    }

    #[test]
    fn sweep_is_dry_by_default_and_reaps_only_marked_scratch_of_gone_owners() -> Result<()> {
        let root = tempfile::tempdir()?;
        let r = root.path();
        // a live owner: this test's own process
        let live = Scratch::claim(r, "live-", &Owner::this_process("live"))?;
        // unmarked, a broken marker, and an owner that cannot be checked: never touched
        fs::create_dir(r.join("unmarked"))?;
        fs::create_dir(r.join("broken"))?;
        fs::write(r.join("broken").join(MARKER), "activity=x\n")?;
        fs::create_dir(r.join("unknown"))?;
        let unknown = Owner {
            start: "unknown".into(),
            ..Owner::this_process("unknown")
        };
        fs::write(r.join("unknown").join(MARKER), unknown.render())?;

        if !live_owner_known() {
            // no /proc here: nothing can be shown gone, so nothing is listed
            assert!(sweep(r, false)?.is_empty());
            return Ok(());
        }
        // gone owners: a pid that cannot exist, and a reused pid (this process, a different start time)
        let me = Owner::this_process("me");
        for (name, owner) in [
            (
                "dead",
                Owner {
                    pid: i32::MAX as u32,
                    ..me.clone()
                },
            ),
            (
                "reused",
                Owner {
                    start: "0".into(),
                    ..me.clone()
                },
            ),
            (
                "rebooted",
                Owner {
                    boot: "another-boot".into(),
                    ..me.clone()
                },
            ),
        ] {
            fs::create_dir(r.join(name))?;
            fs::write(r.join(name).join(MARKER), owner.render())?;
        }

        let dry = sweep(r, false)?;
        let names: Vec<String> = dry
            .iter()
            .map(|o| o.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect::<Option<_>>()
            .context("named")?;
        assert_eq!(names, ["dead", "rebooted", "reused"]);
        assert!(dry.iter().all(|o| !o.removed && o.path.exists()));

        let applied = sweep(r, true)?;
        assert_eq!(applied.len(), 3);
        assert!(applied.iter().all(|o| o.removed && !o.path.exists()));
        for kept in ["unmarked", "broken", "unknown"] {
            assert!(r.join(kept).exists(), "{kept} was touched");
        }
        assert!(live.path().exists());
        assert!(sweep(r, false)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_lease_is_exclusive_dropped_with_its_run_and_taken_over_from_a_gone_holder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let shared = dir.path().join("warm");
        {
            let _held = Lease::claim(&shared, &Owner::this_process("run-1"))?;
            let err = Lease::claim(&shared, &Owner::this_process("run-2")).unwrap_err();
            assert!(format!("{err:#}").contains("held by run-1"), "{err:#}");
        }
        assert!(!shared.join(LEASE).exists(), "the lease outlived its run");
        // the shared directory itself is not the run's to drop
        assert!(shared.is_dir());

        fs::write(shared.join(LEASE), "garbage")?;
        assert!(Lease::claim(&shared, &Owner::this_process("run-3")).is_err());
        if live_owner_known() {
            let gone = Owner {
                start: "0".into(),
                ..Owner::this_process("killed")
            };
            fs::write(shared.join(LEASE), gone.render())?;
            let _taken = Lease::claim(&shared, &Owner::this_process("run-4"))?;
            let text = fs::read_to_string(shared.join(LEASE))?;
            assert!(text.starts_with("activity=run-4\n"), "{text}");
        }
        Ok(())
    }

    #[test]
    fn size_counts_files_and_does_not_follow_symlinks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let d = dir.path();
        fs::create_dir(d.join("a"))?;
        fs::write(d.join("a").join("f"), [0u8; 100])?;
        fs::write(d.join("g"), [0u8; 23])?;
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("big"), [0u8; 4096])?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), d.join("link"))?;
        let link = fs::symlink_metadata(d.join("link"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(size(d)?, 123 + link);
        Ok(())
    }

    #[test]
    fn sweep_of_a_missing_root_finds_nothing() -> Result<()> {
        let root = tempfile::tempdir()?;
        assert!(sweep(&root.path().join("none"), true)?.is_empty());
        Ok(())
    }
}
