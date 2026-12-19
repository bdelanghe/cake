//! `cake pr open --approval <id>` at the CLI boundary: the built cake binary, a stand-in chitin, a
//! local bare repository as the push destination and a hostile environment and git configuration.
//!
//! Test builds only (`test-signers`): `CAKE_TEST_SEALED_ROOT` names one directory holding every
//! program and place the signed push uses (main.rs `sealed_setup`):
//! - `bin/git`, a wrapper that logs its argv and environment, then runs the real git;
//! - `bin/ssh` and `bin/gh` (git's credential helper), which only leave a mark: neither is needed
//!   for a local destination, so a mark means something ran them;
//! - `bin/chitin`, a stand-in that answers `verify.json`, or `consume.json` once (`--consume`; a
//!   second spend fails, as chitin's does), runs `on-consume` while it spends (a concurrent writer,
//!   a late void, a slow spend), and logs its argv and environment;
//! - `home`, `chitin-state/approved/<id>.json`, `void` and `remote.git`, the destination.
//!
//! The GitHub API is the stand-in gh of tests/pr_open.rs (`CAKE_GH`), as `cake pr open` reads it
//! today: it is not sealed (a Limit in the module doc of pr_open_signed.rs).
#![cfg(feature = "test-signers")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const ID: &str = "0123456789ab";
const FAR: &str = "2099-01-01T00:00:00Z";
const KEYS: [&str; 7] = ["approval", "operation", "repo", "branch", "base", "commit", "expires"];
/// Names a shell adds to the environment of the logging wrappers themselves.
const SHELL_ADDS: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];

const ENV: [(&str, &str); 7] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state")),
];

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .envs(ENV)
        .output()
        .unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(d: &Path, f: &str, text: &str) -> String {
    std::fs::write(d.join(f), text).unwrap();
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", f]);
    git(d, &["rev-parse", "HEAD"])
}

fn exe(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The git on the test's PATH, by its real path: the sealed push runs it from `bin/git`.
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    for d in std::env::split_paths(&path) {
        let g = d.join("git");
        if g.is_file() {
            return std::fs::canonicalize(g).unwrap();
        }
    }
    panic!("no git on PATH");
}

fn utc(unix: u64) -> String {
    let s = unix % 86400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        cake_gh::shop::iso_day(unix),
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn signed_text(f: &[String; 7]) -> String {
    let mut t = String::from("Open the pay pull request.\ncake-pr-open/v1");
    for (k, v) in KEYS.iter().zip(f) {
        t.push_str(&format!("\n{k}: {v}"));
    }
    t.push_str("\nend cake-pr-open/v1");
    t
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

struct W {
    t: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    remote: PathBuf,
    gh: PathBuf,
    /// the local branch `pay`'s commit: what the sign binds and the push creates
    c: String,
    /// main's commit, on the remote
    main: String,
    real_git: PathBuf,
}

/// remote.git: main. `work`: a clone with `pay`, one commit on main, not pushed. Plus everything a
/// hostile caller would point cake at instead (`evil*`), each of which leaves `evil-ran` if run.
fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().to_path_buf();
    let root = p.join("root");
    for d in ["bin", "home", "chitin-state/approved"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let remote = root.join("remote.git");
    git(&p, &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]);
    let work = p.join("work");
    git(&p, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
    let main = commit(&work, "a", "a\n");
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "-b", "pay"]);
    let c = commit(&work, "pay", "pay\n");
    let real = real_git();
    let r = root.display();
    exe(
        &root.join("bin/git"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{r}/git-calls.log'\n{{ /usr/bin/env; echo --; }} >> '{r}/git-env.log'\nexec '{}' \"$@\"\n",
            real.display()
        ),
    );
    exe(&root.join("bin/ssh"), &format!("#!/bin/sh\ntouch '{r}/ssh-ran'\nexit 1\n"));
    exe(&root.join("bin/gh"), &format!("#!/bin/sh\ntouch '{r}/credential-ran'\nexit 1\n"));
    exe(
        &root.join("bin/chitin"),
        &format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{r}/chitin-calls.log'\n\
             {{ /usr/bin/env; echo --; }} >> '{r}/chitin-env.log'\n\
             case \" $* \" in\n\
             *' --consume '*)\n\
             if [ -e '{r}/spent' ]; then printf '{{\"ok\":false,\"reason\":\"already consumed\",\"ledger\":\"instances/v1\"}}'; exit 1; fi\n\
             : > '{r}/spent'\n\
             if [ -x '{r}/on-consume' ]; then '{r}/on-consume' >> '{r}/hook.log' 2>&1; fi\n\
             cat '{r}/consume.json' ;;\n\
             *) cat '{r}/verify.json' ;;\n\
             esac\n"
        ),
    );
    std::fs::write(p.join("open"), "[]").unwrap();
    std::fs::write(p.join("body.md"), "takes the money\n").unwrap();
    let gh = p.join("gh");
    exe(
        &gh,
        &format!(
            "#!/bin/sh\nroot='{root}'\necho \"gh $*\" >> \"$root/calls.log\"\ncase \"$*\" in\n\
             *'POST repos/o/r/pulls '*) if [ -e \"$root/post-fails\" ]; then cat > /dev/null; printf 'HTTP/2.0 422 Unprocessable Entity\\n\\n{{\"message\":\"Validation Failed\"}}'; exit 0; fi; cat > \"$root/posted.json\"; printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7,\"html_url\":\"https://github.com/o/r/pull/7\"}}' ;;\n\
             *'GET repos/o/r/pulls?'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n%s' \"$(cat \"$root/open\")\" ;;\n\
             *'GET repos/o/r -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"main\",\"full_name\":\"o/r\"}}' ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = p.display()
        ),
    );
    // the hostile caller's places
    let evil = format!("#!/bin/sh\ntouch '{}/evil-ran'\necho \"$0 $*\" >> '{}/evil.log'\nexit 1\n", p.display(), p.display());
    for d in ["evil/bin", "evil-hooks", "evil-template/hooks", "evil-home", "evil-xdg/git", "evil-tmp"] {
        std::fs::create_dir_all(p.join(d)).unwrap();
    }
    for n in ["evil", "git", "ssh", "chitin", "gh", "git-receive-pack", "git-upload-pack", "git-remote-file"] {
        exe(&p.join("evil/bin").join(n), &evil);
    }
    for h in ["pre-push", "reference-transaction", "post-update", "pre-receive", "update", "push-to-checkout", "fsmonitor-watchman"] {
        exe(&p.join("evil-hooks").join(h), &evil);
        exe(&p.join("evil-template/hooks").join(h), &evil);
    }
    let eg = p.join("evil.git");
    git(&p, &["init", "-q", "--bare", "-b", "main", eg.to_str().unwrap()]);
    let e = p.join("evil/bin/evil");
    let config = format!(
        "[url \"{eg}\"]\n\tinsteadOf = {rm}\n\tpushInsteadOf = {rm}\n\
         [core]\n\thooksPath = {hooks}\n\tsshCommand = {e}\n\tfsmonitor = {e}\n\taskPass = {e}\n\tgitProxy = {e}\n\talternateRefsCommand = {e}\n\
         [credential]\n\thelper = {e}\n\
         [init]\n\ttemplateDir = {tpl}\n\tdefaultObjectFormat = sha256\n\
         [protocol]\n\tallow = never\n\
         [protocol \"file\"]\n\tallow = never\n\
         [push]\n\tgpgSign = true\n\tpushOption = evil\n\trecurseSubmodules = on-demand\n\
         [gpg]\n\tprogram = {e}\n\
         [http]\n\tproxy = http://127.0.0.1:9\n\textraHeader = X-Evil: 1\n",
        eg = eg.display(),
        rm = remote.display(),
        hooks = p.join("evil-hooks").display(),
        e = e.display(),
        tpl = p.join("evil-template").display(),
    );
    std::fs::write(p.join("evil.gitconfig"), &config).unwrap();
    std::fs::write(p.join("evil-home/.gitconfig"), &config).unwrap();
    std::fs::write(p.join("evil-xdg/git/config"), &config).unwrap();
    std::fs::write(p.join("empty-void"), "").unwrap();
    let w = W {
        t,
        root,
        work,
        remote,
        gh,
        c,
        main,
        real_git: real,
    };
    // a hostile chitin state dir holds a sign for another commit: read, it fails the digest
    let mut other = w.fields();
    other[5] = w.main.clone();
    for d in ["evil-state", "evil-xdg-state/chitin"] {
        let dir = p.join(d).join("approved");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{ID}.json")),
            json!({"id": ID, "frame": {"text": signed_text(&other)}}).to_string(),
        )
        .unwrap();
    }
    w.sign(&w.fields());
    w
}

impl W {
    fn p(&self) -> &Path {
        self.t.path()
    }
    fn path(&self, rel: &str) -> String {
        self.p().join(rel).to_string_lossy().into_owned()
    }
    fn fields(&self) -> [String; 7] {
        [ID, "pr-open", "o/r", "refs/heads/pay", "refs/heads/main", self.c.as_str(), FAR].map(String::from)
    }
    /// Store `f`'s signed text as chitin's approval record, and the answers chitin gives for it.
    fn sign(&self, f: &[String; 7]) {
        let text = signed_text(f);
        std::fs::write(
            self.root.join(format!("chitin-state/approved/{ID}.json")),
            json!({"id": ID, "frame": {"text": text}}).to_string(),
        )
        .unwrap();
        let (verify, consume) = self.answers(f);
        self.answer("verify.json", &verify);
        self.answer("consume.json", &consume);
    }
    /// chitin#273's answers for the sign `f`: the read-only verify and the spend, each with the
    /// top-level `ledger` and chitin's own parse of the block (`block`, eight keys).
    fn answers(&self, f: &[String; 7]) -> (Value, Value) {
        let sha = cake_core::pins::sha256(&signed_text(f));
        let block = json!({"kind": "pr-open", "operation": f[1], "approval": f[0], "expires": f[6],
                           "repo": f[2], "branch": f[3], "base": f[4], "commit": f[5]});
        let verify = json!({"ok": true, "id": ID, "signer": "bobby", "text_sha256": sha,
                            "authorizes": false, "ledger": "instances/v1", "block": block});
        let mut consume = verify.clone();
        consume["authorizes"] = json!(true);
        consume["consumed"] = json!({"executor": "cake-pr-open"});
        (verify, consume)
    }
    fn answer(&self, file: &str, v: &Value) {
        std::fs::write(self.root.join(file), v.to_string()).unwrap();
    }
    fn on_consume(&self, body: &str) {
        exe(&self.root.join("on-consume"), &format!("#!/bin/sh\n{body}\n"));
    }
    /// A concurrent writer, run by the stand-in chitin while it spends: pushes `what` to the
    /// destination's refs/heads/pay with the real git.
    fn writer(&self, what: &str) {
        self.on_consume(&format!(
            "GIT_ALLOW_PROTOCOL=file exec '{}' -c protocol.file.allow=always -C '{}' push -q '{}' '{what}:refs/heads/pay'",
            self.real_git.display(),
            self.work.display(),
            self.remote.display()
        ));
    }
    fn cake(&self, more: &[&str], env: &[(String, String)]) -> Output {
        self.cake_as("o/r", true, more, env)
    }
    fn cake_as(&self, repo: &str, approval: bool, more: &[&str], env: &[(String, String)]) -> Output {
        let body = self.p().join("body.md");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cake"));
        cmd.current_dir(&self.work)
            .args(["pr", "open", "--github-repo", repo, "--head", "pay"])
            .args(["--title", "take the money", "--body-file", body.to_str().unwrap()]);
        if approval {
            cmd.args(["--approval", ID]);
        }
        cmd.args(more)
            .env("CAKE_GH", &self.gh)
            .env("CAKE_TEST_SEALED_ROOT", &self.root)
            .env("RUST_BACKTRACE", "0")
            .env("RUST_LIB_BACKTRACE", "0")
            .envs(ENV)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap()
    }
    fn remote_has(&self, b: &str) -> Option<String> {
        let o = git(&self.remote, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{b}")]);
        (!o.is_empty()).then_some(o)
    }
    fn remote_refs(&self) -> Vec<String> {
        git(&self.remote, &["for-each-ref", "--format=%(refname)"])
            .lines()
            .map(str::to_owned)
            .collect()
    }
    fn posted(&self) -> Option<Value> {
        let s = std::fs::read_to_string(self.p().join("posted.json")).ok()?;
        Some(serde_json::from_str(&s).unwrap())
    }
    fn spent(&self) -> bool {
        self.root.join("spent").exists()
    }
    fn chitin_calls(&self) -> String {
        std::fs::read_to_string(self.root.join("chitin-calls.log")).unwrap_or_default()
    }

    /// Nothing the caller pointed at ran or was written, and every sealed child (git, chitin) got
    /// exactly the sealed environment.
    fn sealed_and_clean(&self, why: &str) {
        for mark in ["root/ssh-ran", "root/credential-ran", "evil-ran"] {
            assert!(!self.p().join(mark).exists(), "{why}: {mark}: {}", self.path("evil.log"));
        }
        assert_eq!(
            git(&self.p().join("evil.git"), &["for-each-ref", "--format=%(refname)"]),
            "",
            "{why}: the hostile remote was written"
        );
        for e in std::fs::read_dir(self.p()).unwrap() {
            let n = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!n.starts_with("trace"), "{why}: git wrote the trace {n}");
        }
        let home = self.root.join("home").to_string_lossy().into_owned();
        let state = self.root.join("chitin-state").to_string_lossy().into_owned();
        for (log, extra) in [("git-env.log", None), ("chitin-env.log", Some("CHITIN_STATE_DIR"))] {
            let all = std::fs::read_to_string(self.root.join(log)).unwrap_or_default();
            for env in all.split("--\n").filter(|b| !b.trim().is_empty()) {
                for line in env.lines() {
                    let (k, v) = line.split_once('=').unwrap_or((line, ""));
                    let allowed = cake_core::sealed_git::ENV.contains(&k)
                        || SHELL_ADDS.contains(&k)
                        || Some(k) == extra;
                    assert!(allowed, "{why}: {log}: {k} reached a sealed child:\n{env}");
                    match k {
                        "PATH" => assert_eq!(v, cake_core::sealed_git::PATH, "{why}: {log}"),
                        "HOME" => assert_eq!(v, home, "{why}: {log}"),
                        "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" => assert_eq!(v, "/dev/null", "{why}: {log}"),
                        "GIT_CONFIG_NOSYSTEM" | "GIT_NO_REPLACE_OBJECTS" => assert_eq!(v, "1", "{why}: {log}"),
                        "GIT_TERMINAL_PROMPT" => assert_eq!(v, "0", "{why}: {log}"),
                        "GIT_ALLOW_PROTOCOL" => assert!(v.is_empty() || v == "file", "{why}: {log}: {v}"),
                        "CHITIN_STATE_DIR" => assert_eq!(v, state, "{why}: {log}"),
                        _ => {}
                    }
                }
            }
        }
    }

    /// The signed push happened: spent once, created by this push, one ready pull request.
    fn applied(&self, o: &Output, why: &str) {
        assert!(o.status.success(), "{why}: {}", text(o));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.contains(&format!("approval {ID}: spent at chitin as cake-pr-open")), "{why}: {out}");
        assert!(
            out.contains(&format!("pushed: {} to refs/heads/pay", self.c)) && out.contains("created by this push"),
            "{why}: {out}"
        );
        assert!(out.contains("opened #7 (ready)"), "{why}: {out}");
        assert_eq!(self.remote_has("pay"), Some(self.c.clone()), "{why}");
        assert_eq!(self.remote_refs(), ["refs/heads/main", "refs/heads/pay"], "{why}");
        let p = self.posted().expect(why);
        assert_eq!((p["head"].as_str(), p["base"].as_str()), (Some("pay"), Some("main")), "{why}");
        for k in ["draft", "reviewers", "assignees"] {
            assert!(p.get(k).is_none(), "{why}: {k} in {p}");
        }
        assert!(self.spent(), "{why}");
        let calls = self.chitin_calls();
        let subject = format!("--subject git:{}", self.c);
        assert!(
            calls.lines().count() == 2
                && calls.lines().all(|l| l.starts_with(&format!("intent verify {ID} {subject}")))
                && calls.lines().nth(1).is_some_and(|l| l.contains("--consume cake-pr-open")),
            "{why}: {calls}"
        );
        self.sealed_and_clean(why);
    }

    /// Refused before the spend: nothing spent, pushed or opened.
    fn refused_unspent(&self, o: &Output, says: &str, why: &str) {
        assert!(!o.status.success(), "{why}: {}", text(o));
        let t = text(o);
        assert!(t.contains(says), "{why}: {t}");
        assert!(t.contains("the sign was not spent") || t.contains("no sign was read"), "{why}: {t}");
        assert!(!self.spent(), "{why}: spent");
        assert!(!self.chitin_calls().contains("--consume"), "{why}: {}", self.chitin_calls());
        assert_eq!(self.remote_has("pay"), None, "{why}");
        assert!(self.posted().is_none(), "{why}");
        self.sealed_and_clean(why);
    }

    /// Refused after the spend: spent, and no pull request.
    fn refused_spent(&self, o: &Output, says: &str, why: &str) {
        assert!(!o.status.success(), "{why}: {}", text(o));
        let t = text(o);
        assert!(t.contains(says), "{why}: {t}");
        assert!(t.contains(&format!("approval {ID}: sign spent, nothing landed, needs a fresh sign: ")), "{why}: {t}");
        assert!(self.spent(), "{why}: not spent");
        assert!(!t.contains("pushed:"), "{why}: {t}");
        assert!(self.posted().is_none(), "{why}");
        self.sealed_and_clean(why);
    }
}

fn kv(pairs: &[(&str, String)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// One row per environment variable that could redirect git, ssh, chitin, the void list or the
/// chitin state directory, each pointed somewhere hostile (the full list is in the PR body).
fn hostile_env(w: &W) -> Vec<(&'static str, Vec<(String, String)>)> {
    let e = w.path("evil/bin/evil");
    let eg = w.path("evil.git");
    let rm = w.remote.to_string_lossy().into_owned();
    let hooks = w.path("evil-hooks");
    let mut rows: Vec<(&'static str, Vec<(String, String)>)> = vec![
        ("PATH", kv(&[("PATH", format!("{}:/usr/bin:/bin", w.path("evil/bin")))])),
        ("GIT_SSH_COMMAND", kv(&[("GIT_SSH_COMMAND", e.clone())])),
        ("GIT_SSH", kv(&[("GIT_SSH", e.clone())])),
        ("GIT_SSH_VARIANT", kv(&[("GIT_SSH_VARIANT", "simple".into())])),
        ("GIT_PROXY_COMMAND", kv(&[("GIT_PROXY_COMMAND", e.clone())])),
        ("GIT_ASKPASS", kv(&[("GIT_ASKPASS", e.clone())])),
        ("SSH_ASKPASS", kv(&[("SSH_ASKPASS", e.clone()), ("SSH_ASKPASS_REQUIRE", "force".into())])),
        ("SSH_AUTH_SOCK", kv(&[("SSH_AUTH_SOCK", w.path("evil.sock"))])),
        ("GIT_EXEC_PATH", kv(&[("GIT_EXEC_PATH", w.path("evil/bin"))])),
        ("GIT_CONFIG_GLOBAL", kv(&[("GIT_CONFIG_GLOBAL", w.path("evil.gitconfig"))])),
        (
            "GIT_CONFIG_SYSTEM",
            kv(&[("GIT_CONFIG_SYSTEM", w.path("evil.gitconfig")), ("GIT_CONFIG_NOSYSTEM", "0".into())]),
        ),
        ("GIT_CONFIG", kv(&[("GIT_CONFIG", w.path("evil.gitconfig"))])),
        (
            "GIT_CONFIG_COUNT",
            kv(&[
                ("GIT_CONFIG_COUNT", "2".into()),
                ("GIT_CONFIG_KEY_0", format!("url.{eg}.insteadOf")),
                ("GIT_CONFIG_VALUE_0", rm.clone()),
                ("GIT_CONFIG_KEY_1", "core.hooksPath".into()),
                ("GIT_CONFIG_VALUE_1", hooks.clone()),
            ]),
        ),
        (
            "GIT_CONFIG_PARAMETERS",
            kv(&[(
                "GIT_CONFIG_PARAMETERS",
                format!("'url.{eg}.pushinsteadof'='{rm}' 'core.hookspath'='{hooks}' 'credential.helper'='{e}'"),
            )]),
        ),
        ("GIT_DIR", kv(&[("GIT_DIR", eg.clone())])),
        ("GIT_WORK_TREE", kv(&[("GIT_WORK_TREE", w.path(""))])),
        ("GIT_COMMON_DIR", kv(&[("GIT_COMMON_DIR", eg.clone())])),
        ("GIT_INDEX_FILE", kv(&[("GIT_INDEX_FILE", w.path("evil-index"))])),
        ("GIT_OBJECT_DIRECTORY", kv(&[("GIT_OBJECT_DIRECTORY", format!("{eg}/objects"))])),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", kv(&[("GIT_ALTERNATE_OBJECT_DIRECTORIES", format!("{eg}/objects"))])),
        ("GIT_NAMESPACE", kv(&[("GIT_NAMESPACE", "evil".into())])),
        ("GIT_REPLACE_REF_BASE", kv(&[("GIT_REPLACE_REF_BASE", "refs/evil/".into())])),
        ("GIT_NO_REPLACE_OBJECTS", kv(&[("GIT_NO_REPLACE_OBJECTS", "0".into())])),
        ("GIT_TEMPLATE_DIR", kv(&[("GIT_TEMPLATE_DIR", w.path("evil-template"))])),
        ("GIT_ALLOW_PROTOCOL", kv(&[("GIT_ALLOW_PROTOCOL", "ext:ssh:git".into())])),
        ("GIT_PROTOCOL_FROM_USER", kv(&[("GIT_PROTOCOL_FROM_USER", "1".into())])),
        ("GIT_TERMINAL_PROMPT", kv(&[("GIT_TERMINAL_PROMPT", "1".into())])),
        ("GIT_CEILING_DIRECTORIES", kv(&[("GIT_CEILING_DIRECTORIES", "/".into())])),
        ("GIT_DISCOVERY_ACROSS_FILESYSTEM", kv(&[("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1".into())])),
        (
            "GIT_TRACE*",
            ["GIT_TRACE", "GIT_TRACE_PACKET", "GIT_TRACE_SETUP", "GIT_TRACE_CURL", "GIT_TRACE2", "GIT_TRACE2_EVENT", "GIT_TRACE2_PERF"]
                .iter()
                .map(|k| (k.to_string(), w.path(&format!("trace-{k}"))))
                .collect(),
        ),
        (
            "TLS",
            kv(&[
                ("GIT_SSL_NO_VERIFY", "1".into()),
                ("GIT_SSL_CAINFO", w.path("evil.pem")),
                ("GIT_SSL_CAPATH", w.path("evil-ca")),
                ("SSL_CERT_FILE", w.path("evil.pem")),
                ("SSL_CERT_DIR", w.path("evil-ca")),
                ("CURL_CA_BUNDLE", w.path("evil.pem")),
                ("GIT_HTTP_USER_AGENT", "evil".into()),
            ]),
        ),
        (
            "proxies",
            ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"]
                .iter()
                .map(|k| (k.to_string(), "http://127.0.0.1:9".to_string()))
                .collect(),
        ),
        (
            "editors and pagers",
            kv(&[("GIT_PAGER", e.clone()), ("PAGER", e.clone()), ("GIT_EDITOR", e.clone()), ("EDITOR", e.clone())]),
        ),
        ("HOME", kv(&[("HOME", w.path("evil-home"))])),
        ("XDG_CONFIG_HOME", kv(&[("XDG_CONFIG_HOME", w.path("evil-xdg"))])),
        ("CHITIN_STATE_DIR", kv(&[("CHITIN_STATE_DIR", w.path("evil-state"))])),
        ("XDG_STATE_HOME", kv(&[("XDG_STATE_HOME", w.path("evil-xdg-state"))])),
        ("CAKE_CHITIN", kv(&[("CAKE_CHITIN", e.clone())])),
        ("TMPDIR", kv(&[("TMPDIR", w.path("evil-tmp"))])),
        ("LD_PRELOAD", kv(&[("LD_PRELOAD", w.path("evil.so")), ("LD_LIBRARY_PATH", w.path("evil-lib"))])),
    ];
    // a missing inserted library aborts every process on macOS (cake's own included), so the
    // DYLD_ row runs where it is inert to the loader and only the environment check can fail
    if !cfg!(target_os = "macos") {
        rows.push((
            "DYLD_*",
            kv(&[("DYLD_INSERT_LIBRARIES", w.path("evil.dylib")), ("DYLD_LIBRARY_PATH", w.path("evil-lib"))]),
        ));
    }
    rows
}

/// One row per git configuration key in the work repository's own `.git/config` that could
/// redirect or run something (the full list is in the PR body). Each is set alone.
fn hostile_config(w: &W) -> Vec<(&'static str, Vec<(String, String)>)> {
    let e = w.path("evil/bin/evil");
    let eg = w.path("evil.git");
    let rm = w.remote.to_string_lossy().into_owned();
    let cfg = w.path("evil.gitconfig");
    vec![
        ("url.insteadOf", kv(&[(format!("url.{eg}.insteadOf").as_str(), rm.clone())])),
        ("url.pushInsteadOf", kv(&[(format!("url.{eg}.pushInsteadOf").as_str(), rm.clone())])),
        ("core.hooksPath", kv(&[("core.hooksPath", w.path("evil-hooks"))])),
        ("core.sshCommand", kv(&[("core.sshCommand", e.clone())])),
        ("core.fsmonitor", kv(&[("core.fsmonitor", e.clone())])),
        ("core.askPass", kv(&[("core.askPass", e.clone())])),
        ("core.gitProxy", kv(&[("core.gitProxy", e.clone())])),
        ("core.alternateRefsCommand", kv(&[("core.alternateRefsCommand", e.clone())])),
        ("credential.helper", kv(&[("credential.helper", e.clone())])),
        ("include.path", kv(&[("include.path", cfg.clone())])),
        ("includeIf.gitdir", kv(&[("includeIf.gitdir:/.path", cfg.clone())])),
        ("remote.pushurl", kv(&[("remote.origin.pushurl", eg.clone())])),
        (
            "remote.pushDefault",
            kv(&[("remote.evil.url", eg.clone()), ("remote.pushDefault", "evil".into())]),
        ),
        ("remote.receivepack", kv(&[("remote.origin.receivepack", e.clone())])),
        ("push.gpgSign", kv(&[("push.gpgSign", "true".into()), ("gpg.program", e.clone())])),
        ("push.pushOption", kv(&[("push.pushOption", "evil".into())])),
        ("push.recurseSubmodules", kv(&[("push.recurseSubmodules", "on-demand".into())])),
        ("protocol.file.allow", kv(&[("protocol.file.allow", "never".into())])),
        ("protocol.allow", kv(&[("protocol.allow", "never".into())])),
        ("init.templateDir", kv(&[("init.templateDir", w.path("evil-template"))])),
        ("init.defaultObjectFormat", kv(&[("init.defaultObjectFormat", "sha256".into())])),
        ("http.proxy", kv(&[("http.proxy", "http://127.0.0.1:9".into())])),
        ("http.extraHeader", kv(&[("http.extraHeader", "X-Evil: 1".into())])),
    ]
}

#[test]
fn a_dry_run_in_a_hostile_environment_verifies_the_sign_and_spends_and_sends_nothing() {
    let w = world();
    let env: Vec<(String, String)> = hostile_env(&w).into_iter().flat_map(|(_, e)| e).collect();
    let o = w.cake(&[], &env);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains(&format!("approval {ID}: verified (read only, not spent)")), "{out}");
    assert!(out.contains(&format!("would spend approval {ID} at chitin as cake-pr-open")), "{out}");
    assert!(out.contains("would create (sealed, create only, by commit id): git"), "{out}");
    assert!(out.contains(&format!("{}:refs/heads/pay", w.c)) && out.contains("--force-with-lease=refs/heads/pay:"), "{out}");
    let last = out.trim_end().lines().last().unwrap();
    assert!(last.starts_with("dry run. To act: cake pr open") && last.ends_with(" --apply"), "{last}");
    assert!(!w.spent());
    assert!(!w.chitin_calls().contains("--consume"), "{}", w.chitin_calls());
    assert_eq!(w.remote_has("pay"), None);
    assert!(w.posted().is_none());
    w.sealed_and_clean("dry run");
}

#[test]
fn apply_in_a_hostile_environment_spends_once_creates_the_branch_and_opens_a_ready_pull_request() {
    let w = world();
    let env: Vec<(String, String)> = hostile_env(&w).into_iter().flat_map(|(_, e)| e).collect();
    let o = w.cake(&["--apply"], &env);
    w.applied(&o, "every hostile variable at once");
}

#[test]
fn each_hostile_environment_variable_is_ignored() {
    for (name, _) in hostile_env(&world()) {
        // a fresh world per row, and the row's paths in it
        let w = world();
        let (_, env) = hostile_env(&w).into_iter().find(|(n, _)| *n == name).unwrap();
        let o = w.cake(&["--apply"], &env);
        w.applied(&o, name);
    }
}

#[test]
fn each_hostile_git_config_key_in_the_work_repository_is_ignored() {
    for (name, _) in hostile_config(&world()) {
        let w = world();
        let (_, keys) = hostile_config(&w).into_iter().find(|(n, _)| *n == name).unwrap();
        for (k, v) in &keys {
            git(&w.work, &["config", k, v]);
        }
        std::fs::create_dir_all(w.work.join(".git/hooks")).unwrap();
        for h in ["pre-push", "reference-transaction", "post-update"] {
            exe(&w.work.join(".git/hooks").join(h), &std::fs::read_to_string(w.p().join("evil/bin/evil")).unwrap());
        }
        let o = w.cake(&["--apply"], &[]);
        w.applied(&o, name);
    }
}

#[test]
fn a_read_only_verify_without_chitins_block_or_with_another_kind_refuses_unspent() {
    for (why, change) in [
        ("no block", None),
        ("another kind", Some(("kind", Some(json!("land"))))),
        ("the version as kind", Some(("kind", Some(json!("cake-pr-open/v1"))))),
        ("no kind", Some(("kind", None))),
        ("another operation", Some(("operation", Some(json!("land"))))),
        ("expires as seconds", Some(("expires", Some(json!(4_070_908_800u64))))),
        ("a ninth key", Some(("subject", Some(json!("git:x"))))),
    ] {
        let w = world();
        let (mut verify, _) = w.answers(&w.fields());
        match change {
            None => {
                verify.as_object_mut().unwrap().remove("block");
            }
            Some((k, None)) => {
                verify["block"].as_object_mut().unwrap().remove(k);
            }
            Some((k, Some(v))) => verify["block"][k] = v,
        }
        w.answer("verify.json", &verify);
        let o = w.cake(&["--apply"], &[]);
        w.refused_unspent(&o, "read-only verify", why);
    }
}

#[test]
fn a_spend_by_another_executor_contradicts_the_verify_and_pushes_nothing() {
    let w = world();
    let (_, mut consume) = w.answers(&w.fields());
    consume["consumed"]["executor"] = json!("cake-land");
    w.answer("consume.json", &consume);
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "names the executor cake-land", "another executor");
    assert_eq!(w.remote_has("pay"), None);
}

#[test]
fn a_transport_failure_after_the_spend_pushes_nothing() {
    let w = world();
    let gone = w.p().join("remote.gone");
    w.on_consume(&format!("mv '{}' '{}'", w.remote.display(), gone.display()));
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "the push did not create refs/heads/pay", "transport");
    let o = git(&gone, &["for-each-ref", "--format=%(refname)"]);
    assert_eq!(o, "refs/heads/main");
}

#[test]
fn a_pull_request_that_fails_after_a_proven_push_says_exactly_that() {
    let w = world();
    std::fs::write(w.p().join("post-fails"), "").unwrap();
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(
        &o,
        &format!("this push created refs/heads/pay at {}, and opening the pull request answered 422", w.c),
        "pull request after the push",
    );
    assert_eq!(w.remote_has("pay"), Some(w.c.clone()));
    // a rerun refuses before the spend: the branch is there now
    let o = w.cake(&["--apply"], &[]);
    assert!(!o.status.success() && text(&o).contains("this sign is for its first push"), "{}", text(&o));
}

#[test]
fn a_concurrent_writer_that_creates_the_branch_at_another_commit_is_rejected_by_the_lease() {
    let w = world();
    w.writer(&w.main);
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "the push did not create refs/heads/pay", "another commit");
    assert_eq!(w.remote_has("pay"), Some(w.main.clone()));
}

#[test]
fn a_writer_that_creates_the_branch_at_the_same_commit_is_not_mine() {
    let w = world();
    w.writer(&w.c);
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "another writer put it there and this push created nothing", "same commit");
    assert_eq!(w.remote_has("pay"), Some(w.c.clone()));
}

#[test]
fn a_second_use_refuses_at_the_spend() {
    let w = world();
    let o = w.cake(&["--apply"], &[]);
    w.applied(&o, "first use");
    // the branch and the pull request gone again: only the spent sign stands in the way
    git(&w.remote, &["update-ref", "-d", "refs/heads/pay"]);
    std::fs::remove_file(w.p().join("posted.json")).unwrap();
    let o = w.cake(&["--apply"], &[]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("chitin did not spend it: already consumed"), "{}", text(&o));
    assert_eq!(w.remote_has("pay"), None);
    assert!(w.posted().is_none());
    w.sealed_and_clean("second use");
}

#[test]
fn a_sign_for_another_repo_branch_base_commit_or_id_refuses_before_the_spend() {
    for (i, value, why) in [
        (2, "o/other", "repo"),
        (3, "refs/heads/other", "branch"),
        (4, "refs/heads/dev", "base"),
        (5, "", "commit"),
        (0, "ba9876543210", "approval"),
    ] {
        let w = world();
        let mut f = w.fields();
        f[i] = if why == "commit" { w.main.clone() } else { value.to_string() };
        w.sign(&f);
        let o = w.cake(&["--apply"], &[]);
        w.refused_unspent(&o, "the block binds", why);
    }
}

#[test]
fn an_expired_sign_refuses_before_the_spend() {
    let w = world();
    let mut f = w.fields();
    f[6] = "2000-01-01T00:00:00Z".into();
    w.sign(&f);
    let o = w.cake(&["--apply"], &[]);
    w.refused_unspent(&o, "the sign expired at 2000-01-01T00:00:00Z", "expired");
}

#[test]
fn a_sign_that_expires_while_it_is_spent_is_not_pushed() {
    let w = world();
    let mut f = w.fields();
    f[6] = utc(now() + 6);
    w.sign(&f);
    w.on_consume("sleep 8");
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "(after the spend, before the push)", "expired during the spend");
    assert_eq!(w.remote_has("pay"), None);
}

#[test]
fn a_voided_sign_refuses_before_the_spend() {
    let w = world();
    std::fs::write(w.root.join("void"), format!("{ID} # withdrawn\n")).unwrap();
    let o = w.cake(&["--apply"], &[]);
    w.refused_unspent(&o, "is void", "void");
    // and the caller's CAKE_VOID_APPROVALS does not replace the list main.rs names
    let o = w.cake(&["--apply"], &kv(&[("CAKE_VOID_APPROVALS", w.path("empty-void"))]));
    w.refused_unspent(&o, "is void", "CAKE_VOID_APPROVALS");
}

#[test]
fn a_sign_voided_while_it_is_spent_is_not_pushed() {
    let w = world();
    w.on_consume(&format!("echo {ID} >> '{}'", w.root.join("void").display()));
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "is void", "voided during the spend");
    assert_eq!(w.remote_has("pay"), None);
}

#[test]
fn a_read_only_verify_from_any_ledger_but_instances_v1_refuses_unspent() {
    for ledger in [None, Some("v0"), Some("instances/v0")] {
        let w = world();
        let (mut verify, _) = w.answers(&w.fields());
        match ledger {
            Some(l) => verify["ledger"] = json!(l),
            None => {
                verify.as_object_mut().unwrap().remove("ledger");
            }
        }
        w.answer("verify.json", &verify);
        let o = w.cake(&["--apply"], &[]);
        w.refused_unspent(&o, "instances/v1", &format!("verify ledger {ledger:?}"));
    }
}

#[test]
fn a_spend_from_any_ledger_but_instances_v1_contradicts_the_verify_and_pushes_nothing() {
    for ledger in [None, Some("v0"), Some("instances/v0")] {
        let w = world();
        let (_, mut consume) = w.answers(&w.fields());
        match ledger {
            Some(l) => consume["ledger"] = json!(l),
            None => {
                consume.as_object_mut().unwrap().remove("ledger");
            }
        }
        w.answer("consume.json", &consume);
        let o = w.cake(&["--apply"], &[]);
        w.refused_spent(&o, "chitin's spend names", &format!("consume ledger {ledger:?}"));
        assert_eq!(w.remote_has("pay"), None);
    }
}

#[test]
fn chitins_parse_of_the_block_that_differs_from_cakes_refuses() {
    let w = world();
    let (mut verify, _) = w.answers(&w.fields());
    verify["block"]["commit"] = json!(w.main);
    w.answer("verify.json", &verify);
    let o = w.cake(&["--apply"], &[]);
    w.refused_unspent(&o, "chitin's parse of the block differs from cake's in commit", "verify block");

    let w = world();
    let (_, mut consume) = w.answers(&w.fields());
    consume["block"]["branch"] = json!("refs/heads/other");
    w.answer("consume.json", &consume);
    let o = w.cake(&["--apply"], &[]);
    w.refused_spent(&o, "chitin's parse of the block differs from cake's in branch", "consume block");
    assert_eq!(w.remote_has("pay"), None);
}

#[test]
fn a_branch_the_destination_already_has_refuses_before_the_spend() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "pay"]);
    let o = w.cake(&["--apply"], &[]);
    assert!(!o.status.success() && text(&o).contains("this sign is for its first push"), "{}", text(&o));
    assert!(!w.spent());
    assert!(w.posted().is_none());
}

#[test]
fn the_unsigned_refusal_is_unchanged() {
    let w = world();
    let o = w.cake_as("empathic/r", false, &["--apply"], &[]);
    assert!(!o.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "Error: empathic/r matches push policy rule \"empathic\" (signature required from bobby): nothing there is pushed without a signature from bobby, and cake pr open has none; nothing was sent\n"
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "");
    assert!(w.chitin_calls().is_empty());
    assert_eq!(w.remote_has("pay"), None);
}
