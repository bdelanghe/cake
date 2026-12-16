//! Read the refs of the same remote Git would contact, through cake-gh for GitHub URLs.

use anyhow::Result;
use cake_gh::client::Client;

use crate::wip_push::exact_github_name;

pub(crate) struct RemoteRefs<'a, G> {
    pub(crate) remote: &'a str,
    github: Option<(Client, String)>,
    git: G,
}

impl<'a, G: Fn(&[&str]) -> Result<String>> RemoteRefs<'a, G> {
    pub(crate) fn new(remote: &'a str, github: &str, git: G) -> Self {
        // get-url expands insteadOf. If the argument is not a configured remote, Git can read it
        // as a URL or path directly.
        let url = git(&["remote", "get-url", "--", remote]);
        let github = exact_github_name(url.as_deref().unwrap_or(remote))
            .map(|repo| (Client::ambient(github).require_fresh(), repo));
        Self {
            remote,
            github,
            git,
        }
    }

    pub(crate) fn branch(&self, branch: &str) -> Result<Option<String>> {
        let [tip] = self.read([&format!("refs/heads/{branch}")])?;
        Ok(tip)
    }

    pub(crate) fn read<const N: usize>(&self, names: [&str; N]) -> Result<[Option<String>; N]> {
        if let Some((client, repo)) = &self.github {
            let mut tips = std::array::from_fn(|_| None);
            for (tip, name) in tips.iter_mut().zip(names) {
                *tip = cake_gh::git_data::ref_commit(client, repo, name)?;
            }
            return Ok(tips);
        }
        let mut args = vec!["ls-remote", "--", self.remote];
        args.extend(names);
        let output = (self.git)(&args)?;
        Ok(names.map(|name| {
            output.lines().find_map(|line| {
                let (sha, found) = line.split_once('\t')?;
                (found == name).then(|| sha.to_string())
            })
        }))
    }

    pub(crate) fn default_branch(&self) -> Result<Option<String>> {
        if let Some((client, repo)) = &self.github {
            return client.default_branch(repo).map(Some);
        }
        let output = (self.git)(&["ls-remote", "--symref", "--", self.remote, "HEAD"])?;
        Ok(output.lines().find_map(|line| {
            let (branch, name) = line.strip_prefix("ref: refs/heads/")?.split_once('\t')?;
            (name == "HEAD").then(|| branch.to_string())
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    use cake_gh::Fake;
    use tokio::runtime::Runtime;

    pub(crate) const REPO: &str = "example/cake-ref-fixture";

    /// A clone with a GitHub URL, whose Git transport cannot succeed, plus the fake API.
    pub(crate) struct Fixture {
        dir: tempfile::TempDir,
        pub(crate) sha: String,
        pub(crate) github: String,
        _runtime: Runtime,
    }

    impl Fixture {
        pub(crate) fn new(seed: impl FnOnce(&mut Fake, &str)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            git(path, &["init", "-q", "-b", "main"]);
            git(path, &["config", "core.sshCommand", "false"]);
            git(path, &["config", "user.name", "Test"]);
            git(path, &["config", "user.email", "test@example.com"]);
            git(
                path,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "base",
                ],
            );
            git(
                path,
                &[
                    "remote",
                    "add",
                    "origin",
                    &format!("git@github.com:{REPO}.git"),
                ],
            );
            let sha = git(path, &["rev-parse", "HEAD"]);

            let mut fake = Fake::default();
            seed(&mut fake, &sha);
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let github = format!("http://{}", listener.local_addr().unwrap());
            runtime.spawn(cake_gh::fakehub::serve(
                listener,
                Arc::new(Mutex::new(fake)),
            ));
            Self {
                dir,
                sha,
                github,
                _runtime: runtime,
            }
        }

        pub(crate) fn path(&self) -> &Path {
            self.dir.path()
        }

        pub(crate) fn git(&self, args: &[&str]) -> String {
            git(self.path(), args)
        }
    }

    fn git(path: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }
}
