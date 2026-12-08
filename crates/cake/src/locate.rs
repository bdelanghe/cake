//! `cake where`: for the directory you are in, is it served, where is its plan, what is its wip, and what
//! is the next command. Read-only: it reads refs, the remote's address, the targets files and the plan;
//! it writes nothing, fetches nothing and sends nothing.
//!
//! "Served" means a targets file (the `[[wip]]` format `cake watch` and `cake serve ui` read) names this
//! repository: either this directory is the serving clone itself, or the same repository is served from
//! another clone. The targets files are `--targets FILE` (repeatable), else `$CAKE_TARGETS`, else
//! `$XDG_STATE_HOME/cake-serve/ui/targets.toml` (`~/.local/state` without the variable) when it exists.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::watch::Targets;

/// One `[[wip]]` of a targets file that names this repository.
#[derive(Debug, Serialize)]
pub struct Served {
    /// the targets file that names it
    pub targets: String,
    pub repo: String,
    pub branch: String,
    pub clone: String,
    /// the cake's directory there: `plan.toml`, `cake.lock`, `cake.pins`
    pub dir: String,
    /// this directory is the serving clone itself (else: the same repository, served from `clone`)
    pub here: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    /// the checkout's top directory
    pub directory: String,
    /// `owner/name` from the `origin` remote's address, when it has one that names a host
    pub repository: Option<String>,
    /// the branch the checkout is on (`None`: a detached HEAD)
    pub branch: Option<String>,
    /// the targets files that were read
    pub targets: Vec<String>,
    pub served: Vec<Served>,
    /// the GitHub account cake acts as for the repository, when a targets file declares one
    /// (identity.rs); `None`: gh's own active account, or the caller's `GH_TOKEN`, decides
    pub github: Option<crate::identity::Declared>,
    /// a `GH_TOKEN` (or `GITHUB_TOKEN`) is set where this ran; cake does not need one
    pub gh_token_set: bool,
    /// the plan file, absolute
    pub plan: Option<String>,
    /// the wip branch: the checkout's branch, unless that is the plan's trunk
    pub wip: Option<String>,
    /// the ref the plan's base resolves to here (`origin/<base>` when the checkout has it, else `<base>`)
    pub base: Option<String>,
    /// whether the wip already contains the base's tip (`None`: no wip, or the base does not resolve)
    pub on_base: Option<bool>,
    /// the next command, as one line to run from `directory`
    pub next: String,
    /// why that command
    pub why: String,
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `owner/name` from a remote address that names a host: `https://host/owner/name(.git)`,
/// `ssh://git@host/owner/name`, `git@host:owner/name`. A path on this machine (or `file://`) has no owner.
pub fn slug(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix(".git").unwrap_or(u);
    if u.starts_with("file://") {
        return None;
    }
    let path = match u.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => {
            let (host, path) = u.split_once(':')?;
            if host.is_empty() || host.contains('/') {
                return None;
            }
            path
        }
    };
    let mut parts = path.rsplit('/');
    let name = parts.next()?;
    let owner = parts.next()?;
    if name.is_empty() || owner.is_empty() {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// The targets files to read when none is given: `$CAKE_TARGETS`, else the serving job's own file when
/// it exists.
pub fn default_targets() -> Vec<PathBuf> {
    if let Some(t) = std::env::var_os("CAKE_TARGETS").filter(|t| !t.is_empty()) {
        return vec![PathBuf::from(t)];
    }
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None => match std::env::var_os("HOME") {
            Some(h) => PathBuf::from(h).join(".local/state"),
            None => return vec![],
        },
    };
    let f = state.join("cake-serve/ui/targets.toml");
    if f.is_file() { vec![f] } else { vec![] }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A word safe to paste into a shell as it is, else single-quoted.
fn quoted(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@=,".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// What `cake where` says for the checkout `repo` is in. `targets` are the files to read; one that
/// cannot be read or parsed is an error (a wrong answer about being served is worse than none).
pub fn report(repo: &Path, targets: &[PathBuf]) -> Result<Report> {
    let Some(top) = git(repo, &["rev-parse", "--show-toplevel"]) else {
        bail!("{}: not in a git checkout", repo.display());
    };
    let top = PathBuf::from(top);
    let repository = git(&top, &["remote", "get-url", "origin"]).and_then(|u| slug(&u));
    let branch = git(&top, &["symbolic-ref", "-q", "--short", "HEAD"]);

    let mut served = vec![];
    for f in targets {
        let text = std::fs::read_to_string(f)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let t: Targets = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        for w in t.wips {
            let here = same_dir(&w.clone, &top);
            if here || repository.as_deref() == Some(w.repo.as_str()) {
                served.push(Served {
                    targets: f.display().to_string(),
                    repo: w.repo,
                    branch: w.branch,
                    clone: w.clone.display().to_string(),
                    dir: w.dir.display().to_string(),
                    here,
                });
            }
        }
    }
    // the serving clone first, then the targets for the branch the checkout is on
    served.sort_by_key(|s| (!s.here, Some(&s.branch) != branch.as_ref()));
    // the account: declared for the repository origin names, else for the one served from here
    let github = match repository.as_deref().or(served.first().map(|s| s.repo.as_str())) {
        Some(r) => crate::identity::declared(r, targets)?,
        None => None,
    };
    let gh_token_set = ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|t| !t.is_empty()));

    // the plan: the serving cake's (for this branch, or for this very clone), else the one in the tree
    let mut candidates: Vec<PathBuf> = served
        .iter()
        .filter(|s| s.here || Some(&s.branch) == branch.as_ref())
        .map(|s| Path::new(&s.dir).join("plan.toml"))
        .collect();
    candidates.push(top.join("cake/live/pr.toml"));
    candidates.push(top.join("cake/slice/cut.toml"));
    candidates.push(top.join("cake/slice/pr.toml"));
    let plan = candidates.into_iter().find(|p| p.is_file());

    // the plan's base and trunk (the trunk is never the wip)
    let cut = match &plan {
        Some(p) => Some(
            cake_core::cut::Cut::parse(&std::fs::read_to_string(p)?)
                .map_err(|e| anyhow::anyhow!("plan {}: {e}", p.display()))?,
        ),
        None => None,
    };
    let base_name = cut
        .as_ref()
        .and_then(|c| c.meta.base.clone())
        .unwrap_or_else(|| "main".to_string());
    let trunk = cut
        .as_ref()
        .and_then(|c| c.meta.trunk.clone())
        .unwrap_or_else(|| {
            base_name
                .strip_prefix("origin/")
                .unwrap_or(&base_name)
                .to_string()
        });
    let wip = branch.clone().filter(|b| *b != trunk);
    let base_refs = if base_name.starts_with("origin/") {
        vec![base_name.clone()]
    } else {
        vec![format!("origin/{base_name}"), base_name.clone()]
    };
    let base = base_refs.into_iter().find(|r| {
        git(
            &top,
            &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
        )
        .is_some()
    });
    let on_base = match (&wip, &base) {
        (Some(w), Some(b)) => Some(
            git(
                &top,
                &["merge-base", "--is-ancestor", b, &format!("refs/heads/{w}")],
            )
            .is_some(),
        ),
        _ => None,
    };

    // a plan inside the checkout is named from its top; one outside (a serving cake's) by its full path
    let plan_arg = plan.as_ref().map(|p| {
        let shown = p.strip_prefix(&top).unwrap_or(p.as_path());
        quoted(&shown.display().to_string())
    });
    let (next, why) = match (&wip, &plan_arg, &base, on_base) {
        (None, _, _, _) => match &branch {
            Some(b) => (
                "cake where".to_string(),
                format!(
                    "the checkout is on {b}, the trunk: a cake is cut from a wip branch; switch to it and ask again"
                ),
            ),
            None => (
                "cake where".to_string(),
                "the checkout is on no branch: a cake is cut from a wip branch; switch to it and ask again"
                    .to_string(),
            ),
        },
        (Some(w), None, _, _) => (
            format!("cake plan --wip {}", quoted(w)),
            "no cut yet: this prints a draft (one slice per top-level directory) to save as cake/slice/cut.toml"
                .to_string(),
        ),
        (Some(w), Some(p), None, _) => (
            format!("cake stand --fetch --wip {} --plan {p}", quoted(w)),
            format!(
                "the plan's base {base_name} is not a ref here: this fetches origin and reports where the wip stands (a dry run)"
            ),
        ),
        (Some(w), Some(p), Some(b), Some(false)) => (
            format!("cake stand --wip {} --plan {p}", quoted(w)),
            format!(
                "the wip does not contain {b}: this reports what moving it onto {b} would do (a dry run; --apply moves it)"
            ),
        ),
        (Some(w), Some(p), Some(b), _) => (
            format!("cake show --wip {} --plan {p}", quoted(w)),
            format!("the wip is on {b}: this shows every slice with its hunks, and whether the cake is iced"),
        ),
    };

    Ok(Report {
        directory: top.display().to_string(),
        repository,
        branch,
        targets: targets.iter().map(|f| f.display().to_string()).collect(),
        served,
        github,
        gh_token_set,
        plan: plan.map(|p| p.display().to_string()),
        wip,
        base,
        on_base,
        next,
        why,
    })
}

impl Report {
    /// One fact per line, `label: value`; the last two lines are the next command and why.
    pub fn text(&self) -> String {
        let mut s = format!("directory: {}\n", self.directory);
        s += &format!(
            "repository: {}\n",
            self.repository
                .as_deref()
                .unwrap_or("unknown (no origin remote that names a host)")
        );
        s += &format!(
            "branch: {}\n",
            self.branch.as_deref().unwrap_or("none (detached HEAD)")
        );
        if self.targets.is_empty() {
            s += "served: unknown (no targets file: pass --targets FILE or set CAKE_TARGETS)\n";
        } else if self.served.is_empty() {
            s += &format!(
                "served: no (not named in {})\n",
                self.targets.join(", ")
            );
        }
        for v in &self.served {
            let from = if v.here {
                "from this directory".to_string()
            } else {
                format!("from another clone, {}", v.clone)
            };
            s += &format!(
                "served: yes, {} {} {from}; its cake is in {} (targets {})\n",
                v.repo, v.branch, v.dir, v.targets
            );
        }
        s += &match (&self.github, self.gh_token_set) {
            (Some(g), false) => format!(
                "github account: {}, token from {} (declared by {})\n",
                g.account,
                g.store(),
                g.by
            ),
            (Some(g), true) => format!(
                "github account: {}, token from {} (declared by {}); GH_TOKEN is set here and is not needed: cake refuses to send unless it is {}'s\n",
                g.account,
                g.store(),
                g.by,
                g.account
            ),
            (None, false) => "github account: not declared (gh's active account decides; declare gh_user in a targets file)\n".to_string(),
            (None, true) => "github account: not declared (the GH_TOKEN set here decides; declare gh_user in a targets file)\n".to_string(),
        };
        s += &format!("plan: {}\n", self.plan.as_deref().unwrap_or("none"));
        s += &match (&self.wip, &self.base, self.on_base) {
            (None, _, _) => "wip: none\n".to_string(),
            (Some(w), Some(b), Some(true)) => format!("wip: {w}, on {b}\n"),
            (Some(w), Some(b), _) => format!("wip: {w}, not on {b}\n"),
            (Some(w), None, _) => format!("wip: {w}\n"),
        };
        s += &format!("next: {}\n", self.next);
        s += &format!("why: {}\n", self.why);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::{quoted, slug};

    #[test]
    fn a_remote_address_gives_owner_and_name() {
        for u in [
            "https://github.com/bdelanghe/cake.git",
            "https://github.com/bdelanghe/cake",
            "https://github.com/bdelanghe/cake/",
            "ssh://git@github.com/bdelanghe/cake.git",
            "git@github.com:bdelanghe/cake.git",
            "git@github.com:bdelanghe/cake",
        ] {
            assert_eq!(slug(u).as_deref(), Some("bdelanghe/cake"), "{u}");
        }
    }

    #[test]
    fn a_path_on_this_machine_has_no_owner() {
        for u in [
            "/tmp/x/origin.git",
            "../origin.git",
            "file:///tmp/x/origin.git",
            "origin.git",
            "https://github.com/cake",
        ] {
            assert_eq!(slug(u), None, "{u}");
        }
    }

    #[test]
    fn only_a_plain_word_goes_unquoted() {
        assert_eq!(quoted("wip/bdelanghe"), "wip/bdelanghe");
        assert_eq!(quoted("cake/live/pr.toml"), "cake/live/pr.toml");
        assert_eq!(quoted("a b"), "'a b'");
        assert_eq!(quoted("it's"), "'it'\\''s'");
        assert_eq!(quoted(""), "''");
    }
}
