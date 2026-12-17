//! One persistent bare repository per GitHub repository. Only an explicit fetch updates refs.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};
use gix::credentials::{helper::Action, protocol};
use gix::objs::{self, ObjectRef, Write};
use gix::refs::transaction::{PreviousValue, RefEdit};
use gix::remote::{Direction, fetch::Tags};
use gix::sec::identity::Account;
use gix::{ObjectId, Repository, Url};

use crate::pinref;

const HEADS: &str = "refs/heads/";
const NAMESPACES: [&str; 2] = [HEADS, pinref::NS];

type Source = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid GitHub repository name: {0}/{1}")]
    InvalidName(String, String),
    #[error("set CAKE_MIRRORS or HOME to locate the mirror")]
    MissingRoot,
    #[error("mirror origins must use HTTPS or an absolute local file:// URL")]
    UnsupportedUrl,
    #[error("expected a full-history bare repository at {0}")]
    NotFullBare(PathBuf),
    #[error("mirror at {0} is already configured for a different origin")]
    DifferentOrigin(PathBuf),
    #[error("expected a commit at ref {0}")]
    NotCommit(BString),
    #[error("mirror filesystem: {0}")]
    Io(#[from] std::io::Error),
    #[error("mirror git operation: {0}")]
    Git(#[source] Source),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A ref name, its previous target (or None on creation), and its new target.
pub type RefChange = (BString, Option<ObjectId>, ObjectId);

fn git<T, E: Into<Source>>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|err| Error::Git(err.into()))
}

fn root() -> Option<PathBuf> {
    std::env::var_os("CAKE_MIRRORS")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .or_else(|| gix::path::env::home_dir().map(|home| home.join(".local/state/cake/mirrors")))
}

/// Resolve the mirror path for a GitHub owner and repository. The arguments use GitHub slugs.
pub fn path(owner: &str, repo: &str) -> PathBuf {
    under(
        root().unwrap_or_else(|| PathBuf::from("~/.local/state/cake/mirrors")),
        owner,
        repo,
    )
}

fn under(root: PathBuf, owner: &str, repo: &str) -> PathBuf {
    root.join(owner.to_ascii_lowercase())
        .join(format!("{}.git", repo.to_ascii_lowercase()))
}

fn checked_path(owner: &str, repo: &str) -> Result<PathBuf> {
    let valid = |name: &str| {
        !matches!(name, "" | "." | "..")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    };
    if !valid(owner) || !valid(repo) {
        return Err(Error::InvalidName(owner.into(), repo.into()));
    }
    root()
        .map(|root| under(root, owner, repo))
        .ok_or(Error::MissingRoot)
}

fn parse_url(url: &str) -> Result<(Url, Option<Account>)> {
    let mut parsed = gix::url::parse(url).map_err(|_| Error::UnsupportedUrl)?;
    match parsed.scheme {
        gix::url::Scheme::Https if url.starts_with("https://") => {
            let credentials = match (parsed.user.take(), parsed.password.take()) {
                (Some(username), Some(password)) => Some(Account {
                    username,
                    password,
                    oauth_refresh_token: None,
                }),
                (None, None) => None,
                _ => return Err(Error::UnsupportedUrl),
            };
            Ok((parsed, credentials))
        }
        gix::url::Scheme::File
            if url.starts_with("file://")
                && parsed.host.is_none()
                && parsed.user.is_none()
                && parsed.password.is_none()
                && gix::path::from_bstr(parsed.path.as_bstr()).is_absolute() =>
        {
            Ok((parsed, None))
        }
        _ => Err(Error::UnsupportedUrl),
    }
}

/// Create the bare mirror and configure its origin if needed. This performs no fetch.
pub fn ensure(owner: &str, repo: &str, url: &str) -> Result<PathBuf> {
    let path = checked_path(owner, repo)?;
    let (url, _) = parse_url(url)?;
    let _lock = lock(&path)?;
    ensure_at(&path, &url)?;
    Ok(path)
}

/// Fetch heads and pins on demand, preserving full history. Missing upstream refs stay in the mirror.
///
/// HTTPS userinfo, when supplied, is used only for authentication to that URL during this call.
/// The on-disk origin URL never contains the supplied userinfo.
pub fn fetch(owner: &str, repo: &str, url: &str) -> Result<Vec<RefChange>> {
    let (url, credentials) = parse_url(url)?;
    fetch_at(&checked_path(owner, repo)?, &url, credentials)
}

/// [`fetch`] into the mirror at `path`, for a caller that owns its location (`cake box fetch`).
pub fn fetch_into(path: &Path, url: &str) -> Result<Vec<RefChange>> {
    let (url, credentials) = parse_url(url)?;
    fetch_at(path, &url, credentials)
}

fn lock(path: &Path) -> Result<File> {
    fs::create_dir_all(path.parent().expect("mirror path has a parent"))?;
    // Keep the lock file in place so all fetches lock the same inode, even across processes.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("git.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn open_bare(path: &Path) -> Result<Repository> {
    let repo = git(gix::open_opts(
        path,
        gix::open::Options::default().permissions(gix::open::Permissions::isolated()),
    ))?;
    if !repo.is_bare() || repo.is_shallow() {
        return Err(Error::NotFullBare(path.to_owned()));
    }
    Ok(repo)
}

fn remote<'a>(repo: &'a Repository, url: &Url) -> Result<gix::Remote<'a>> {
    let remote = git(repo.remote_at_without_url_rewrite(url.clone()))?;
    let specs = NAMESPACES.map(|ns| format!("+{ns}*:{ns}*"));
    Ok(
        git(remote.with_refspecs(specs.iter().map(|s| s.as_str()), Direction::Fetch))?
            .with_fetch_tags(Tags::None),
    )
}

fn ensure_at(path: &Path, url: &Url) -> Result<Repository> {
    if !path.try_exists()? {
        // Publish the initialized repository and its config together.
        let temp = tempfile::tempdir_in(path.parent().expect("mirror path has a parent"))?;
        let staged = temp.path().join("mirror.git");
        git(gix::init_bare(&staged))?;
        let repo = open_bare(&staged)?;
        let config_path = repo.git_dir().join("config");
        let mut config = git(gix::config::File::from_path_no_includes(
            config_path.clone(),
            gix::config::Source::Local,
        ))?;
        git(remote(&repo, url)?.save_as_to("origin", &mut config))?;
        git(config.set_raw_value("clone.rejectShallow", "true"))?;
        config.write_to(&mut File::create(config_path)?)?;
        fs::rename(staged, path)?;
    }

    let repo = open_bare(path)?;
    let origin = git(repo.find_remote("origin"))?;
    if origin.url(Direction::Fetch) != Some(url) {
        return Err(Error::DifferentOrigin(path.to_owned()));
    }
    Ok(repo)
}

fn fetch_at(path: &Path, url: &Url, credentials: Option<Account>) -> Result<Vec<RefChange>> {
    let _lock = lock(path)?;
    let repo = ensure_at(path, url)?;
    let before = refs(&repo)?;

    if url.scheme == gix::url::Scheme::File {
        fetch_file(
            &repo,
            &open_bare(&gix::path::from_bstr(url.path.as_bstr()))?,
            &before,
        )?;
    } else {
        let remote = remote(&repo, url)?;
        let origin_url = url.to_bstring();
        let connection = git(remote.connect(Direction::Fetch))?.with_credentials(|action| {
            // Never consult an external helper, and only answer a challenge for this origin.
            match (action, &credentials) {
                (Action::Get(context), Some(identity))
                    if context.url.as_ref() == Some(&origin_url) =>
                {
                    Ok(Some(protocol::Outcome {
                        identity: identity.clone(),
                        next: context.into(),
                    }))
                }
                _ => Ok(None),
            }
        });
        let fetch = git(connection.prepare_fetch(gix::progress::Discard, Default::default()))?;
        git(fetch.receive(gix::progress::Discard, &AtomicBool::new(false)))?;
    }

    Ok(refs(&repo)?
        .into_iter()
        .filter_map(|(name, new)| {
            let old = before.get(&name).copied();
            (old != Some(new)).then_some((name, old, new))
        })
        .collect())
}

fn refs(repo: &Repository) -> Result<BTreeMap<BString, ObjectId>> {
    let refs = git(repo.references())?;
    let mut targets = BTreeMap::new();
    for prefix in NAMESPACES {
        for reference in git(git(refs.prefixed(prefix))?.peeled())? {
            let reference = git(reference)?;
            targets.insert(
                reference.name().as_bstr().to_owned(),
                reference.id().detach(),
            );
        }
    }
    Ok(targets)
}

// Gitoxide's file transport starts git-upload-pack. Read local refs and objects directly instead.
fn fetch_file(
    repo: &Repository,
    origin: &Repository,
    before: &BTreeMap<BString, ObjectId>,
) -> Result<()> {
    let mut edits = Vec::new();
    for (name, id) in refs(origin)? {
        if before.get(&name) == Some(&id) {
            continue;
        }
        let tip = git(origin.find_object(id))?;
        if tip.kind != objs::Kind::Commit {
            return Err(Error::NotCommit(name));
        }
        copy_reachable(repo, origin, id)?;
        edits.push(RefEdit::update(
            git(gix::refs::FullName::try_from(name))?,
            id,
            PreviousValue::Any,
            "cake mirror fetch",
        ));
    }
    git(repo.edit_references_as(edits, None))?;
    Ok(())
}

fn copy_reachable(repo: &Repository, origin: &Repository, tip: ObjectId) -> Result<()> {
    let mut pending = vec![(tip, false)];
    while let Some((id, children_copied)) = pending.pop() {
        if repo.has_object(id) {
            continue;
        }
        let object = git(origin.find_object(id))?;
        if children_copied || object.kind == objs::Kind::Blob {
            git(repo.objects.write_buf(object.kind, &object.data))?;
            continue;
        }

        // Write parents and tree entries first. On retry, every object already in the mirror
        // can be skipped with its descendants, even if the previous fetch was interrupted.
        pending.push((id, true));
        match git(ObjectRef::from_bytes(
            &object.data,
            object.kind,
            origin.object_hash(),
        ))? {
            ObjectRef::Commit(commit) => {
                pending.extend(
                    commit
                        .parents()
                        .chain(std::iter::once(commit.tree()))
                        .map(|id| (id, false)),
                );
            }
            ObjectRef::Tree(tree) => {
                pending.extend(
                    tree.entries
                        .into_iter()
                        .filter(|entry| !entry.mode.is_commit())
                        .map(|entry| (entry.oid.to_owned(), false)),
                );
            }
            _ => return Err(Error::NotCommit(id.to_string().into())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Cake test",
                "-c",
                "user.email=cake@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn https_mirror_persists_only_the_origin_url() {
        let temp = tempfile::tempdir().unwrap();
        let mirror = temp.path().join("mirror.git");
        let (url, credentials) =
            parse_url("https://x-access-token:fixture-secret@github.com/example/cake.git").unwrap();
        assert_eq!(credentials.unwrap().password, "fixture-secret");
        ensure_at(&mirror, &url).unwrap();
        assert_eq!(
            command(&mirror, &["config", "--get", "remote.origin.url"]),
            "https://github.com/example/cake.git"
        );
    }

    #[test]
    fn file_mirror_fetches_history_heads_and_pins_and_reports_only_ref_changes() {
        let temp = tempfile::tempdir().unwrap();
        let origin = temp.path().join("origin.git");
        let work = temp.path().join("work");
        let mirror = under(temp.path().join("mirrors"), "Example", "Cake");
        fs::create_dir(&origin).unwrap();
        fs::create_dir(&work).unwrap();
        command(&origin, &["init", "--bare"]);
        command(&work, &["init", "-b", "main"]);
        fs::write(work.join("content"), "first").unwrap();
        command(&work, &["add", "content"]);
        command(&work, &["commit", "-m", "first"]);
        let first = command(&work, &["rev-parse", "HEAD"]);
        fs::write(work.join("content"), "second").unwrap();
        command(&work, &["commit", "-am", "second"]);
        let second = command(&work, &["rev-parse", "HEAD"]);

        // Keep a commit reachable only through a pin, independent of the watched branches.
        command(&work, &["switch", "--detach", &first]);
        command(&work, &["commit", "--allow-empty", "-m", "pinned"]);
        let pinned = command(&work, &["rev-parse", "HEAD"]);
        let pin = pinref::name(&pinned);
        command(&work, &["update-ref", &pin, &pinned]);
        command(&work, &["tag", "ignore-me", &second]);
        command(&work, &["branch", "stable", &first]);
        let url = format!("file://{}", origin.display());
        // origin takes the work's refs by fetching them: the trunk guard owns every push
        let from = work.display().to_string();
        let pin_spec = format!("{pin}:{pin}");
        command(
            &origin,
            &["fetch", &from, "main:main", "stable:stable", &pin_spec, "--tags"],
        );

        let (parsed, _) = parse_url(&url).unwrap();
        let initial = fetch_at(&mirror, &parsed, None).unwrap();
        let id = |hex: &str| ObjectId::from_hex(hex.as_bytes()).unwrap();
        assert_eq!(
            initial,
            [
                (pin.into(), None, id(&pinned)),
                ("refs/heads/main".into(), None, id(&second)),
                ("refs/heads/stable".into(), None, id(&first)),
            ]
        );
        assert_eq!(
            command(&mirror, &["rev-parse", "--is-bare-repository"]),
            "true"
        );
        assert_eq!(
            command(&mirror, &["rev-parse", "--is-shallow-repository"]),
            "false"
        );
        assert_eq!(
            command(&mirror, &["rev-list", "--count", "refs/heads/main"]),
            "2"
        );
        assert_eq!(
            command(&mirror, &["show", &format!("{first}:content")]),
            "first"
        );
        assert_eq!(
            command(&mirror, &["for-each-ref", "refs/tags/", "refs/remotes/"]),
            ""
        );
        assert_eq!(
            command(&mirror, &["config", "--get-all", "remote.origin.fetch"]),
            "+refs/heads/*:refs/heads/*\n+refs/cake/pins/*:refs/cake/pins/*"
        );

        command(&work, &["switch", "main"]);
        command(&work, &["commit", "--allow-empty", "-m", "third"]);
        let third = command(&work, &["rev-parse", "HEAD"]);
        command(&origin, &["fetch", &from, "main:main"]);
        assert_eq!(
            fetch_at(&mirror, &parsed, None).unwrap(),
            [("refs/heads/main".into(), Some(id(&second)), id(&third))]
        );
        assert!(fetch_at(&mirror, &parsed, None).unwrap().is_empty());
    }
}
