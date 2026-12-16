use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use gix::bstr::ByteSlice;
use gix::{
    ObjectId,
    objs::WriteTo,
    refs::transaction::{PreviousValue, RefEdit},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub batter: String,
    pub expected_base: String,
    pub sources: Vec<Source>,
    pub skip: Vec<Skip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    #[serde(rename = "ref")]
    reference: String,
    paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skip {
    #[serde(rename = "ref")]
    reference: String,
    reason: String,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    pub batter: String,
    pub base: String,
    pub paths: Vec<String>,
    pub tree: String,
    pub commit: Option<String>,
    pub sources: Vec<(String, String)>,
}

pub(crate) fn checked_out(repo: &gix::Repository) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut include = |worktree: gix::Repository| -> Result<()> {
        if !worktree.is_bare()
            && let Some(head) = worktree.head_name()?
        {
            names.insert(head.as_bstr().to_str()?.to_owned());
        }
        Ok(())
    };
    include(repo.main_repo()?)?;
    for worktree in repo.worktrees()? {
        include(worktree.into_repo_with_possibly_inaccessible_worktree()?)?;
    }
    Ok(names)
}

pub fn run(
    repo: &gix::Repository,
    recipe: Recipe,
    destination: Option<&gix::Repository>,
    apply: bool,
) -> Result<Report> {
    let batter = recipe.batter;
    ensure!(
        batter.starts_with("refs/heads/") && batter != "refs/heads/main",
        "batter must name a local branch other than main"
    );
    let base: ObjectId = recipe
        .expected_base
        .parse::<gix::ObjectId>()
        .map_err(|e| e.into_error())?;
    let current = tip(repo, &batter)?;
    let retry = current != base && destination.is_some();
    ensure!(
        current == base || retry,
        "{batter} holds {current}, expected {base}"
    );
    if let Some(dest) = destination {
        ensure!(
            dest.is_bare()
                && dest.common_dir().canonicalize()? != repo.common_dir().canonicalize()?,
            "push requires a separate bare Git repository"
        );
        ensure!(
            !checked_out(dest)?.contains(&batter),
            "destination has {batter} checked out"
        );
        let remote = tip(dest, &batter)?;
        ensure!(
            remote == base || retry && remote == current,
            "destination {batter} holds {remote}, expected {base}"
        );
    }
    let tree = repo.find_commit(base)?.tree()?;
    let mut editor = tree.edit()?;
    let mut paths = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut sources = Vec::new();

    for skip in recipe.skip {
        ensure!(
            !skip.reason.trim().is_empty() && seen.insert(skip.reference.clone()),
            "a skipped ref needs one nonempty reason: {}",
            skip.reference
        );
        sources.push((skip.reference, format!("skipped ({})", skip.reason)));
    }
    for source in recipe.sources {
        ensure!(
            seen.insert(source.reference.clone()),
            "duplicate source {}",
            source.reference
        );
        ensure!(
            !source.paths.is_empty(),
            "{} has no paths",
            source.reference
        );
        let from = repo
            .find_reference(&source.reference)?
            .peel_to_commit()?
            .tree()?;
        let mut carried = false;
        for path in source.paths {
            ensure!(
                path.split('/').all(|part| !matches!(part, "" | "." | "..")),
                "expected a repository-relative file path: {path}"
            );
            let entry = from
                .lookup_entry_by_path(&path)?
                .with_context(|| format!("{} has no {path}", source.reference))?;
            ensure!(!entry.mode().is_tree(), "{path}: select individual files");
            let value = (entry.mode(), entry.id().detach());
            if let Some(old) = paths.insert(path.clone(), value) {
                ensure!(old == value, "sources disagree on {path}");
            }
            for (i, _) in path.match_indices('/') {
                let prefix = &path[..i];
                ensure!(
                    !paths.contains_key(prefix)
                        && tree
                            .lookup_entry_by_path(prefix)?
                            .is_none_or(|e| e.mode().is_tree()),
                    "file/directory conflict at {prefix}"
                );
            }
            ensure!(
                !paths
                    .keys()
                    .any(|p| p.strip_prefix(&path).is_some_and(|s| s.starts_with('/'))),
                "file/directory conflict at {path}"
            );
            let existing = tree.lookup_entry_by_path(&path)?;
            ensure!(
                !existing.as_ref().is_some_and(|e| e.mode().is_tree()),
                "file/directory conflict at {path}"
            );
            if existing.is_none_or(|e| (e.mode(), e.id().detach()) != value) {
                editor.upsert(path.as_str(), entry.mode().kind(), entry.id())?;
                carried = true;
            }
        }
        sources.push((
            source.reference,
            if carried {
                "carried"
            } else {
                "already-in-batter"
            }
            .into(),
        ));
    }

    let tree = if apply && !retry {
        editor.write()?.detach()
    } else {
        editor.detach().write(|tree| -> Result<ObjectId> {
            let mut bytes = Vec::new();
            tree.write_to(&mut bytes)?;
            Ok(
                gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Tree, &bytes)
                    .map_err(|e| e.into_error())?,
            )
        })?
    };

    if retry {
        let result = repo.find_commit(current)?;
        ensure!(
            result.parent_ids().map(|id| id.detach()).eq([base])
                && result.tree_id().map_err(|e| e.into_error())?.detach() == tree
                && result.message_raw().map_err(|e| e.into_error())?.as_bytes()
                    == b"Absorb selected paths into the batter\n",
            "{batter} moved from {base} to {current}"
        );
    }
    let commit = if apply && retry {
        Some(current.to_string())
    } else if apply {
        if checked_out(repo)?.contains(&batter) {
            bail!("{batter} is checked out in a worktree");
        }
        let author = repo.author().context("configure the Git author first")??;
        let committer = repo
            .committer()
            .context("configure the Git committer first")??;
        let commit = repo
            .write_object(gix::objs::Commit {
                tree,
                parents: [base].into_iter().collect(),
                author: author.into(),
                committer: committer.into(),
                encoding: None,
                message: "Absorb selected paths into the batter\n".into(),
                extra_headers: Default::default(),
            })?
            .detach();
        repo.edit_reference(RefEdit::update(
            batter.as_str().try_into()?,
            commit,
            PreviousValue::MustExistAndMatch(gix::refs::Target::Object(base)),
            "cake batter absorb",
        ))?;
        Some(commit.to_string())
    } else {
        None
    };
    if let (Some(dest), Some(id)) = (destination, &commit) {
        let id = id.parse::<ObjectId>().map_err(|e| e.into_error())?;
        if tip(dest, &batter)? != id {
            let object = repo.find_object(id)?;
            copy_tree(repo, dest, tree)?;
            let written =
                dest.write_object(object.into_commit().decode().map_err(|e| e.into_error())?)?;
            ensure!(
                written.detach() == id,
                "destination commit differs from {id}"
            );
            dest.edit_reference(RefEdit::update(
                batter.as_str().try_into()?,
                id,
                PreviousValue::MustExistAndMatch(gix::refs::Target::Object(base)),
                "cake batter absorb",
            ))?;
        }
    }
    Ok(Report {
        batter,
        base: base.to_string(),
        paths: paths.into_keys().collect(),
        tree: tree.to_string(),
        commit,
        sources,
    })
}

fn tip(repo: &gix::Repository, name: &str) -> Result<ObjectId> {
    match repo.find_reference(name)?.target() {
        gix::refs::TargetRef::Object(id) => Ok(id.to_owned()),
        _ => bail!("{name} must be a direct ref"),
    }
}

fn copy_tree(source: &gix::Repository, dest: &gix::Repository, id: ObjectId) -> Result<()> {
    if dest.try_find_object(id)?.is_some() {
        return Ok(());
    }
    let tree = source.find_tree(id)?;
    for entry in tree.iter() {
        let entry = entry.map_err(|e| e.into_error())?;
        let id = entry.id().detach();
        if entry.mode().is_tree() {
            copy_tree(source, dest, id)?;
        } else if entry.mode().kind() != gix::object::tree::EntryKind::Commit
            && dest.try_find_object(id)?.is_none()
        {
            dest.write_blob(source.find_blob(id)?.data.as_slice())?;
        }
    }
    dest.write_object(tree.decode().map_err(|e| e.into_error())?)?;
    Ok(())
}
