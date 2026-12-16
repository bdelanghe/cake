use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
    sync::atomic::AtomicBool,
};

use anyhow::{Context, Result, ensure};
use gix::{
    ObjectId,
    bstr::ByteSlice,
    refs::transaction::{PreviousValue, RefEdit},
};

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Branch {
    pub name: String,
    pub tip: String,
    pub reason: &'static str,
    pub eligible: bool,
}

pub struct Proof {
    history: BTreeSet<ObjectId>,
    bundled: BTreeSet<ObjectId>,
}

impl Proof {
    pub fn new(repo: &gix::Repository, batter: &str, bundle: Option<&Path>) -> Result<Self> {
        let mut history = BTreeSet::new();
        for name in ["refs/heads/main", batter] {
            if let Some(mut reference) = repo.try_find_reference(name)? {
                let commit = reference.peel_to_commit()?;
                for item in commit.ancestors().all()? {
                    history.insert(item?.id);
                }
            }
        }
        ensure!(!history.is_empty(), "no local main or batter to compare");
        let bundled = bundle
            .map(|p| verified_bundle(repo, p))
            .transpose()?
            .unwrap_or_default();
        Ok(Self { history, bundled })
    }

    pub fn classify(&self, name: String, tip: ObjectId, keep: Option<&'static str>) -> Branch {
        let (eligible, reason) = if let Some(reason) = keep {
            (false, reason)
        } else if self.history.contains(&tip) {
            (true, "ancestor of main or batter")
        } else if self.bundled.contains(&tip) {
            (true, "tip in verified backup bundle")
        } else {
            (false, "tip has no ancestry or bundle proof")
        };
        Branch {
            name,
            tip: tip.to_string(),
            eligible,
            reason,
        }
    }
}

fn verified_bundle(repo: &gix::Repository, path: &Path) -> Result<BTreeSet<ObjectId>> {
    let mut file =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    let mut line = String::new();
    file.read_line(&mut line)?;
    let v3 = line == "# v3 git bundle\n";
    ensure!(
        v3 || line == "# v2 git bundle\n",
        "invalid Git bundle header"
    );
    let mut tips = BTreeSet::new();
    let mut prerequisites = BTreeSet::new();
    loop {
        line.clear();
        ensure!(file.read_line(&mut line)? > 0, "truncated bundle header");
        if line == "\n" {
            break;
        }
        if v3 && line == "@object-format=sha1\n" {
            continue;
        }
        let (id, name) = line
            .trim_end()
            .split_once(' ')
            .context("invalid bundle header entry")?;
        let sha: ObjectId = id
            .trim_start_matches('-')
            .parse::<gix::ObjectId>()
            .map_err(|e| e.into_error())?;
        if id.starts_with('-') {
            repo.find_commit(sha)
                .with_context(|| format!("missing bundle prerequisite {sha}"))?;
            prerequisites.insert(sha);
        } else {
            let _: gix::refs::FullName = name.try_into()?;
            tips.insert(sha);
        }
    }

    let scratch = tempfile::tempdir()?;
    let backup = gix::init_bare(scratch.path())?;
    let lookup = (!prerequisites.is_empty()).then(|| repo.objects.clone());
    let mut progress = gix::progress::Discard;
    let pack = gix_pack::Bundle::write_to_directory(
        &mut file,
        Some(&scratch.path().join("objects/pack")),
        &mut progress,
        &AtomicBool::new(false),
        lookup,
        repo.object_hash(),
        gix_pack::bundle::write::Options {
            thread_limit: Some(2),
            ..Default::default()
        },
    )
    .map_err(|e| e.into_error())?
    .to_bundle()
    .context("bundle pack has no index")?
    .map_err(|e| e.into_error())?;
    ensure!(file.fill_buf()?.is_empty(), "trailing data in bundle");
    for &tip in &tips {
        ensure!(
            pack.index.lookup(tip).is_some(),
            "bundle does not store advertised tip {tip}"
        );
        backup.find_object(tip)?;
    }
    Ok(tips)
}

pub fn local(
    repo: &gix::Repository,
    proof: &Proof,
    owner_email: &str,
    wip: &str,
    open: &BTreeSet<String>,
    apply: bool,
) -> Result<Vec<Branch>> {
    let checked_out = crate::absorb::checked_out(repo)?;
    let mut report = Vec::new();
    let mut deletes = Vec::new();
    for reference in repo.references()?.local_branches()? {
        let reference = reference?;
        let full = reference.name().as_bstr().to_str()?;
        let name = full
            .strip_prefix("refs/heads/")
            .context("expected local branch")?;
        let gix::refs::TargetRef::Object(tip) = reference.target() else {
            continue;
        };
        let commit = repo.find_commit(tip)?;
        let keep = if checked_out.contains(full) {
            Some("checked out in a worktree")
        } else if name == "main" || name == wip {
            Some("main or wip")
        } else if open.contains(name) {
            Some("open pull request")
        } else if commit
            .decode()
            .map_err(|e| e.into_error())?
            .committer()
            .map_err(|e| e.into_error())?
            .email
            .as_bytes()
            != owner_email.as_bytes()
        {
            Some("tip committer differs from owner")
        } else {
            None
        };
        let row = proof.classify(name.into(), tip.to_owned(), keep);
        if apply && row.eligible {
            deletes.push(RefEdit::delete(
                full.try_into()?,
                PreviousValue::MustExistAndMatch(gix::refs::Target::Object(tip.to_owned())),
            ));
        }
        report.push(row);
    }

    if !deletes.is_empty() {
        ensure!(
            crate::absorb::checked_out(repo)? == checked_out,
            "worktree branches changed during planning"
        );
        repo.edit_references(deletes)?;
    }
    report.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(report)
}
